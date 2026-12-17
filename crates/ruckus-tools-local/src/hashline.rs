use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

/// Compute a deterministic 4-character lowercase hex hash for a single line.
pub fn line_hash(line: &str) -> String {
    let normalized = line.strip_suffix('\r').unwrap_or(line);
    let mut hasher = Sha256::new();
    hasher.update(normalized.as_bytes());
    let digest = hasher.finalize();
    hex::encode(&digest[..2])
}

/// Format file lines (1-indexed) with hash anchors: `12:a3f9| code`.
pub fn format_hashed_lines(content: &str, start_line: usize, end_line: Option<usize>) -> String {
    let lines: Vec<&str> = split_lines_preserving_empty(content);
    let total = lines.len();
    if total == 0 {
        return String::new();
    }

    let start = start_line.max(1);
    if start > total {
        return String::new();
    }
    let end = end_line.unwrap_or(total).min(total);
    if end < start {
        return String::new();
    }

    let mut out = String::new();
    for idx in (start - 1)..end {
        let line_no = idx + 1;
        let text = lines[idx];
        let hash = line_hash(text);
        out.push_str(&format!("{line_no}:{hash}| {text}\n"));
    }
    out
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum HashEditOp {
    Replace {
        start_line: usize,
        start_hash: String,
        #[serde(default)]
        end_line: Option<usize>,
        #[serde(default)]
        end_hash: Option<String>,
        replacement: String,
    },
    InsertAfter {
        line: usize,
        hash: String,
        content: String,
    },
    InsertBefore {
        line: usize,
        hash: String,
        content: String,
    },
    Delete {
        start_line: usize,
        start_hash: String,
        #[serde(default)]
        end_line: Option<usize>,
        #[serde(default)]
        end_hash: Option<String>,
    },
}

#[derive(Debug, Error)]
pub enum HashEditError {
    #[error("Line {line} is out of bounds (file has {total} lines)")]
    OutOfBounds { line: usize, total: usize },

    #[error("Invalid line range: start_line ({start}) > end_line ({end})")]
    InvalidRange { start: usize, end: usize },

    #[error("Hash mismatch at line {line}: expected '{expected}', found '{actual}'. Current context:\n{context}")]
    HashMismatch {
        line: usize,
        expected: String,
        actual: String,
        context: String,
    },

    #[error("Overlapping edits around lines {a_start}..={a_end} and {b_start}..={b_end}")]
    OverlappingEdits {
        a_start: usize,
        a_end: usize,
        b_start: usize,
        b_end: usize,
    },
}

#[derive(Debug)]
enum NormalizedOp {
    /// Replace inclusive 0-based range [start..=end] with `new_lines`.
    ReplaceRange {
        start: usize,
        end: usize,
        new_lines: Vec<String>,
    },
    /// Insert `new_lines` at 0-based index `idx` (before existing line `idx`).
    InsertAt {
        idx: usize,
        anchor_line: usize,
        new_lines: Vec<String>,
    },
}

impl NormalizedOp {
    fn sort_key(&self) -> (usize, u8) {
        match self {
            // Apply insertions after a line (idx = anchor+1) before replacements on anchor when sorting descending
            NormalizedOp::InsertAt { idx, .. } => (*idx, 1),
            NormalizedOp::ReplaceRange { start, .. } => (*start, 0),
        }
    }

    fn span(&self) -> (usize, usize) {
        match self {
            NormalizedOp::ReplaceRange { start, end, .. } => (*start, *end),
            NormalizedOp::InsertAt { anchor_line, .. } => (*anchor_line, *anchor_line),
        }
    }
}

pub fn apply_hash_edits(content: &str, ops: &[HashEditOp]) -> Result<String, HashEditError> {
    if ops.is_empty() {
        return Ok(content.to_string());
    }

    let line_ending = if content.contains("\r\n") { "\r\n" } else { "\n" };
    let had_trailing_newline = content.ends_with('\n');
    let mut lines: Vec<String> = split_lines_preserving_empty(content)
        .into_iter()
        .map(str::to_string)
        .collect();
    let total = lines.len();

    let verify_line = |line_no: usize, expected_hash: &str| -> Result<(), HashEditError> {
        if line_no == 0 || line_no > total {
            return Err(HashEditError::OutOfBounds {
                line: line_no,
                total,
            });
        }
        let actual = line_hash(&lines[line_no - 1]);
        if actual != expected_hash.to_ascii_lowercase() {
            let ctx_start = line_no.saturating_sub(2).max(1);
            let ctx_end = (line_no + 2).min(total);
            let context = format_hashed_lines(content, ctx_start, Some(ctx_end));
            return Err(HashEditError::HashMismatch {
                line: line_no,
                expected: expected_hash.to_string(),
                actual,
                context,
            });
        }
        Ok(())
    };

    let mut normalized = Vec::with_capacity(ops.len());
    for op in ops {
        match op {
            HashEditOp::Replace {
                start_line,
                start_hash,
                end_line,
                end_hash,
                replacement,
            } => {
                let end = end_line.unwrap_or(*start_line);
                if *start_line > end {
                    return Err(HashEditError::InvalidRange {
                        start: *start_line,
                        end,
                    });
                }
                verify_line(*start_line, start_hash)?;
                if end != *start_line {
                    if let Some(eh) = end_hash {
                        verify_line(end, eh)?;
                    } else if end > total {
                        return Err(HashEditError::OutOfBounds { line: end, total });
                    }
                }
                let new_lines = split_replacement_lines(replacement);
                normalized.push(NormalizedOp::ReplaceRange {
                    start: *start_line - 1,
                    end: end - 1,
                    new_lines,
                });
            }
            HashEditOp::Delete {
                start_line,
                start_hash,
                end_line,
                end_hash,
            } => {
                let end = end_line.unwrap_or(*start_line);
                if *start_line > end {
                    return Err(HashEditError::InvalidRange {
                        start: *start_line,
                        end,
                    });
                }
                verify_line(*start_line, start_hash)?;
                if end != *start_line {
                    if let Some(eh) = end_hash {
                        verify_line(end, eh)?;
                    } else if end > total {
                        return Err(HashEditError::OutOfBounds { line: end, total });
                    }
                }
                normalized.push(NormalizedOp::ReplaceRange {
                    start: *start_line - 1,
                    end: end - 1,
                    new_lines: Vec::new(),
                });
            }
            HashEditOp::InsertAfter {
                line,
                hash,
                content: inserted,
            } => {
                verify_line(*line, hash)?;
                normalized.push(NormalizedOp::InsertAt {
                    idx: *line,
                    anchor_line: *line - 1,
                    new_lines: split_replacement_lines(inserted),
                });
            }
            HashEditOp::InsertBefore {
                line,
                hash,
                content: inserted,
            } => {
                verify_line(*line, hash)?;
                normalized.push(NormalizedOp::InsertAt {
                    idx: *line - 1,
                    anchor_line: *line - 1,
                    new_lines: split_replacement_lines(inserted),
                });
            }
        }
    }

    // Check for overlapping ReplaceRange operations
    for i in 0..normalized.len() {
        for j in (i + 1)..normalized.len() {
            if let (
                NormalizedOp::ReplaceRange {
                    start: a_s,
                    end: a_e,
                    ..
                },
                NormalizedOp::ReplaceRange {
                    start: b_s,
                    end: b_e,
                    ..
                },
            ) = (&normalized[i], &normalized[j])
                && *a_s <= *b_e
                && *b_s <= *a_e
            {
                return Err(HashEditError::OverlappingEdits {
                    a_start: a_s + 1,
                    a_end: a_e + 1,
                    b_start: b_s + 1,
                    b_end: b_e + 1,
                });
            }
        }
    }

    // Sort descending so indices remain valid as we mutate `lines`
    normalized.sort_by(|a, b| b.sort_key().cmp(&a.sort_key()).then_with(|| b.span().cmp(&a.span())));

    for op in normalized {
        match op {
            NormalizedOp::ReplaceRange {
                start,
                end,
                new_lines,
            } => {
                lines.splice(start..=end, new_lines);
            }
            NormalizedOp::InsertAt { idx, new_lines, .. } => {
                lines.splice(idx..idx, new_lines);
            }
        }
    }

    if lines.is_empty() {
        return Ok(String::new());
    }

    let mut result = lines.join(line_ending);
    if had_trailing_newline {
        result.push_str(line_ending);
    }
    Ok(result)
}

fn split_lines_preserving_empty(content: &str) -> Vec<&str> {
    if content.is_empty() {
        return Vec::new();
    }
    let stripped = content
        .strip_suffix("\r\n")
        .or_else(|| content.strip_suffix('\n'))
        .unwrap_or(content);
    stripped
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect()
}

fn split_replacement_lines(text: &str) -> Vec<String> {
    if text.is_empty() {
        return vec![String::new()];
    }
    let stripped = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .unwrap_or(text);
    stripped
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l).to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaces_inserts_and_deletes_with_hash_verification() {
        let src = "fn main() {\n    let x = 1;\n    println!(\"{x}\");\n}\n";
        let h2 = line_hash("    let x = 1;");
        let h3 = line_hash("    println!(\"{x}\");");

        let updated = apply_hash_edits(
            src,
            &[
                HashEditOp::Replace {
                    start_line: 2,
                    start_hash: h2,
                    end_line: None,
                    end_hash: None,
                    replacement: "    let x = 42;".to_string(),
                },
                HashEditOp::InsertAfter {
                    line: 3,
                    hash: h3,
                    content: "    // done".to_string(),
                },
            ],
        )
        .unwrap();

        assert_eq!(
            updated,
            "fn main() {\n    let x = 42;\n    println!(\"{x}\");\n    // done\n}\n"
        );
    }

    #[test]
    fn rejects_stale_hash_with_context() {
        let src = "alpha\nbeta\ngamma\n";
        let err = apply_hash_edits(
            src,
            &[HashEditOp::Replace {
                start_line: 2,
                start_hash: "0000".to_string(),
                end_line: None,
                end_hash: None,
                replacement: "BETA".to_string(),
            }],
        )
        .unwrap_err();

        let msg = err.to_string();
        assert!(msg.contains("Hash mismatch at line 2"));
        assert!(msg.contains("beta"));
    }

    #[test]
    fn rejects_overlapping_edits() {
        let src = "a\nb\nc\nd\n";
        let err = apply_hash_edits(
            src,
            &[
                HashEditOp::Delete {
                    start_line: 1,
                    start_hash: line_hash("a"),
                    end_line: Some(3),
                    end_hash: Some(line_hash("c")),
                },
                HashEditOp::Replace {
                    start_line: 2,
                    start_hash: line_hash("b"),
                    end_line: None,
                    end_hash: None,
                    replacement: "B".to_string(),
                },
            ],
        )
        .unwrap_err();
        assert!(matches!(err, HashEditError::OverlappingEdits { .. }));
    }
}
