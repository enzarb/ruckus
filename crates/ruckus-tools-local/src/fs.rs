use std::path::{Component, Path, PathBuf};

use async_trait::async_trait;
use globset::Glob;
use ignore::WalkBuilder;
use regex::Regex;
use ruckus_core::{Result, RuckusError, Tool, ToolContext, ToolDefinition, ToolOutput};
use serde_json::{Value, json};

use crate::LocalToolsConfig;
use crate::hashline::{HashEditOp, apply_hash_edits, format_hashed_lines, line_hash};

pub(crate) fn resolve_path(
    workspace_root: &Path,
    requested: &str,
    allow_outside: bool,
) -> Result<PathBuf> {
    let req_path = Path::new(requested);
    let joined = if req_path.is_absolute() {
        req_path.to_path_buf()
    } else {
        workspace_root.join(req_path)
    };

    let normalized = normalize_lexical(&joined);
    if !allow_outside {
        let root_norm = std::fs::canonicalize(workspace_root)
            .unwrap_or_else(|_| normalize_lexical(workspace_root));
        let candidate_check = if normalized.exists() {
            std::fs::canonicalize(&normalized).unwrap_or_else(|_| normalized.clone())
        } else {
            // Canonicalize deepest existing ancestor to prevent symlink escapes
            let mut ancestor = normalized.as_path();
            let mut suffix = Vec::new();
            while !ancestor.exists() {
                if let Some(name) = ancestor.file_name() {
                    suffix.push(name.to_os_string());
                }
                match ancestor.parent() {
                    Some(p) => ancestor = p,
                    None => break,
                }
            }
            let mut base = std::fs::canonicalize(ancestor).unwrap_or_else(|_| ancestor.to_path_buf());
            for seg in suffix.into_iter().rev() {
                base.push(seg);
            }
            base
        };
        if !candidate_check.starts_with(&root_norm) {
            return Err(RuckusError::Tool {
                tool: "fs".to_string(),
                message: format!(
                    "path '{}' resolves outside workspace root '{}'",
                    requested,
                    root_norm.display()
                ),
            });
        }
    }

    Ok(normalized)
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

pub struct ReadFileTool {
    config: LocalToolsConfig,
}

impl ReadFileTool {
    pub fn new(config: LocalToolsConfig) -> Self {
        Self { config }
    }
}

#[async_trait]
impl Tool for ReadFileTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "read_file".to_string(),
            description: "Read a file from the workspace with line numbers and 4-char content hashes (`line:hash| text`) suitable for hashedit.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Path relative to workspace root (or absolute within workspace)" },
                    "start_line": { "type": "integer", "minimum": 1, "description": "1-based start line (default 1)" },
                    "end_line": { "type": "integer", "minimum": 1, "description": "1-based inclusive end line" },
                    "include_hashes": { "type": "boolean", "description": "Include line hashes (default true)" }
                },
                "required": ["path"]
            }),
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput> {
        let path_str = args
            .get("path")
            .and_then(|v| v.as_str())
            .ok_or_else(|| RuckusError::Tool {
                tool: "read_file".to_string(),
                message: "missing 'path'".to_string(),
            })?;
        let path = resolve_path(
            &ctx.workspace_root,
            path_str,
            self.config.allow_outside_workspace,
        )?;
        let content = tokio::fs::read_to_string(&path).await?;
        let start = args
            .get("start_line")
            .and_then(|v| v.as_u64())
            .unwrap_or(1) as usize;
        let requested_end = args.get("end_line").and_then(|v| v.as_u64()).map(|n| n as usize);
        let max_end = start.saturating_add(self.config.max_read_lines.saturating_sub(1));
        let end = requested_end.map(|e| e.min(max_end)).or(Some(max_end));
        let include_hashes = args
            .get("include_hashes")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);

        let body = if include_hashes {
            format_hashed_lines(&content, start, end)
        } else {
            let lines: Vec<&str> = content.lines().collect();
            let s = start.saturating_sub(1).min(lines.len());
            let e = end.unwrap_or(lines.len()).min(lines.len());
            lines[s..e]
                .iter()
                .enumerate()
                .map(|(i, l)| format!("{}: {l}", s + i + 1))
                .collect::<Vec<_>>()
                .join("\n")
        };

        let total_lines = content.lines().count();
        Ok(ToolOutput::ok_with_metadata(
            body,
            json!({ "path": path_str, "total_lines": total_lines }),
        ))
    }
}

pub struct WriteFileTool {
    config: LocalToolsConfig,
}

impl WriteFileTool {
    pub fn new(config: LocalToolsConfig) -> Self {
        Self { config }
    }
}

#[async_trait]
impl Tool for WriteFileTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "write_file".to_string(),
            description: "Create a new file, overwrite an existing file, or append to a file.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "File path" },
                    "content": { "type": "string", "description": "Content to write" },
                    "append": { "type": "boolean", "description": "Append instead of overwriting (default false)" },
                    "overwrite": { "type": "boolean", "description": "Allow overwriting an existing file (default true)" }
                },
                "required": ["path", "content"]
            }),
        }
    }

    fn requires_approval(&self, _args: &Value) -> bool {
        self.config.require_write_approval
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput> {
        let path_str = args
            .get("path")
            .and_then(|v| v.as_str())
            .ok_or_else(|| RuckusError::Tool {
                tool: "write_file".to_string(),
                message: "missing 'path'".to_string(),
            })?;
        let content = args
            .get("content")
            .and_then(|v| v.as_str())
            .ok_or_else(|| RuckusError::Tool {
                tool: "write_file".to_string(),
                message: "missing 'content'".to_string(),
            })?;
        let append = args.get("append").and_then(|v| v.as_bool()).unwrap_or(false);
        let overwrite = args
            .get("overwrite")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);

        let path = resolve_path(
            &ctx.workspace_root,
            path_str,
            self.config.allow_outside_workspace,
        )?;

        if path.exists() && !append && !overwrite {
            return Ok(ToolOutput::err(format!(
                "File '{path_str}' already exists and overwrite=false"
            )));
        }

        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }

        if append {
            use tokio::io::AsyncWriteExt;
            let mut file = tokio::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .await?;
            file.write_all(content.as_bytes()).await?;
        } else {
            tokio::fs::write(&path, content).await?;
        }

        Ok(ToolOutput::ok(format!(
            "Wrote {} bytes to '{}'",
            content.len(),
            path_str
        )))
    }
}

pub struct HashEditTool {
    config: LocalToolsConfig,
}

impl HashEditTool {
    pub fn new(config: LocalToolsConfig) -> Self {
        Self { config }
    }
}

#[async_trait]
impl Tool for HashEditTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "hashedit".to_string(),
            description: "Atomically edit a file using line numbers and 4-char content hashes returned by read_file. Rejects stale edits if any line hash mismatches.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Path to the file to edit" },
                    "edits": {
                        "type": "array",
                        "description": "Batch of atomic hash-anchored operations",
                        "items": {
                            "type": "object",
                            "properties": {
                                "op": { "type": "string", "enum": ["replace", "insert_after", "insert_before", "delete"] },
                                "start_line": { "type": "integer", "minimum": 1 },
                                "start_hash": { "type": "string" },
                                "end_line": { "type": "integer", "minimum": 1 },
                                "end_hash": { "type": "string" },
                                "line": { "type": "integer", "minimum": 1 },
                                "hash": { "type": "string" },
                                "replacement": { "type": "string" },
                                "content": { "type": "string" }
                            },
                            "required": ["op"]
                        }
                    }
                },
                "required": ["path", "edits"]
            }),
        }
    }

    fn requires_approval(&self, _args: &Value) -> bool {
        self.config.require_write_approval
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput> {
        let path_str = args
            .get("path")
            .and_then(|v| v.as_str())
            .ok_or_else(|| RuckusError::Tool {
                tool: "hashedit".to_string(),
                message: "missing 'path'".to_string(),
            })?;
        let edits_val = args.get("edits").cloned().ok_or_else(|| RuckusError::Tool {
            tool: "hashedit".to_string(),
            message: "missing 'edits'".to_string(),
        })?;
        let ops: Vec<HashEditOp> = serde_json::from_value(edits_val).map_err(|e| RuckusError::Tool {
            tool: "hashedit".to_string(),
            message: format!("invalid edits payload: {e}"),
        })?;

        let path = resolve_path(
            &ctx.workspace_root,
            path_str,
            self.config.allow_outside_workspace,
        )?;
        let current = tokio::fs::read_to_string(&path).await?;
        let updated = match apply_hash_edits(&current, &ops) {
            Ok(text) => text,
            Err(e) => return Ok(ToolOutput::err(e.to_string())),
        };

        tokio::fs::write(&path, &updated).await?;
        let preview = format_hashed_lines(&updated, 1, Some(100));
        Ok(ToolOutput::ok_with_metadata(
            format!("Applied {} edit(s) to '{path_str}'.\n\nUpdated preview:\n{preview}", ops.len()),
            json!({ "path": path_str, "edits_applied": ops.len() }),
        ))
    }
}

pub struct ListDirTool {
    config: LocalToolsConfig,
}

impl ListDirTool {
    pub fn new(config: LocalToolsConfig) -> Self {
        Self { config }
    }
}

#[async_trait]
impl Tool for ListDirTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "list_dir".to_string(),
            description: "List files and directories under a path (respecting .gitignore).".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Directory path (default '.')" },
                    "max_depth": { "type": "integer", "minimum": 1, "description": "Max traversal depth (default 2)" }
                }
            }),
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput> {
        let path_str = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
        let max_depth = args.get("max_depth").and_then(|v| v.as_u64()).unwrap_or(2) as usize;
        let root = resolve_path(
            &ctx.workspace_root,
            path_str,
            self.config.allow_outside_workspace,
        )?;

        let mut entries = Vec::new();
        for dent in WalkBuilder::new(&root)
            .max_depth(Some(max_depth))
            .sort_by_file_path(|a, b| a.cmp(b))
            .build()
            .flatten()
        {
            if dent.path() == root {
                continue;
            }
            let rel = dent.path().strip_prefix(&root).unwrap_or(dent.path());
            let suffix = if dent.file_type().is_some_and(|ft| ft.is_dir()) {
                "/"
            } else {
                ""
            };
            entries.push(format!("{}{}", rel.display(), suffix));
            if entries.len() >= 500 {
                entries.push("... (truncated at 500 entries)".to_string());
                break;
            }
        }
        Ok(ToolOutput::ok(entries.join("\n")))
    }
}

pub struct GlobTool {
    config: LocalToolsConfig,
}

impl GlobTool {
    pub fn new(config: LocalToolsConfig) -> Self {
        Self { config }
    }
}

#[async_trait]
impl Tool for GlobTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "glob".to_string(),
            description: "Find files matching a glob pattern in the workspace (respecting .gitignore).".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "pattern": { "type": "string", "description": "Glob pattern such as '**/*.rs'" },
                    "path": { "type": "string", "description": "Base directory (default '.')" }
                },
                "required": ["pattern"]
            }),
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput> {
        let pattern = args
            .get("pattern")
            .and_then(|v| v.as_str())
            .ok_or_else(|| RuckusError::Tool {
                tool: "glob".to_string(),
                message: "missing 'pattern'".to_string(),
            })?;
        let base_str = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
        let base = resolve_path(
            &ctx.workspace_root,
            base_str,
            self.config.allow_outside_workspace,
        )?;

        let matcher = Glob::new(pattern)
            .map_err(|e| RuckusError::Tool {
                tool: "glob".to_string(),
                message: format!("invalid glob '{pattern}': {e}"),
            })?
            .compile_matcher();

        let mut matches = Vec::new();
        for dent in WalkBuilder::new(&base).build().flatten() {
            if dent.file_type().is_some_and(|ft| ft.is_file()) {
                let rel = dent.path().strip_prefix(&base).unwrap_or(dent.path());
                if matcher.is_match(rel) {
                    matches.push(rel.display().to_string());
                    if matches.len() >= 300 {
                        break;
                    }
                }
            }
        }
        matches.sort();
        Ok(ToolOutput::ok(matches.join("\n")))
    }
}

pub struct GrepTool {
    config: LocalToolsConfig,
}

impl GrepTool {
    pub fn new(config: LocalToolsConfig) -> Self {
        Self { config }
    }
}

#[async_trait]
impl Tool for GrepTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "grep".to_string(),
            description: "Search file contents with a regular expression. Returns `path:line:hash| line` matches.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "pattern": { "type": "string", "description": "Regex pattern to search for" },
                    "path": { "type": "string", "description": "Directory or file to search (default '.')" },
                    "max_matches": { "type": "integer", "minimum": 1, "description": "Max matches to return (default 100)" }
                },
                "required": ["pattern"]
            }),
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput> {
        let pattern = args
            .get("pattern")
            .and_then(|v| v.as_str())
            .ok_or_else(|| RuckusError::Tool {
                tool: "grep".to_string(),
                message: "missing 'pattern'".to_string(),
            })?;
        let base_str = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
        let max_matches = args
            .get("max_matches")
            .and_then(|v| v.as_u64())
            .unwrap_or(100) as usize;
        let base = resolve_path(
            &ctx.workspace_root,
            base_str,
            self.config.allow_outside_workspace,
        )?;

        let re = Regex::new(pattern).map_err(|e| RuckusError::Tool {
            tool: "grep".to_string(),
            message: format!("invalid regex '{pattern}': {e}"),
        })?;

        let mut results = Vec::new();
        for dent in WalkBuilder::new(&base).build().flatten() {
            if !dent.file_type().is_some_and(|ft| ft.is_file()) {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(dent.path()) else {
                continue;
            };
            let rel = dent
                .path()
                .strip_prefix(&ctx.workspace_root)
                .unwrap_or(dent.path());
            for (idx, line) in text.lines().enumerate() {
                if re.is_match(line) {
                    let h = line_hash(line);
                    results.push(format!("{}:{}:{h}| {line}", rel.display(), idx + 1));
                    if results.len() >= max_matches {
                        return Ok(ToolOutput::ok(results.join("\n")));
                    }
                }
            }
        }
        Ok(ToolOutput::ok(results.join("\n")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::broadcast;
    use tokio_util::sync::CancellationToken;

    fn test_ctx(root: PathBuf) -> ToolContext {
        let (tx, _) = broadcast::channel(16);
        ToolContext {
            session_id: "s1".to_string(),
            agent_id: "a1".to_string(),
            workspace_root: root,
            event_tx: tx,
            cancel_token: CancellationToken::new(),
        }
    }

    #[tokio::test]
    async fn write_read_and_hashedit_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = test_ctx(dir.path().to_path_buf());
        let cfg = LocalToolsConfig::default();

        let write = WriteFileTool::new(cfg.clone());
        let read = ReadFileTool::new(cfg.clone());
        let edit = HashEditTool::new(cfg);

        write
            .execute(
                json!({"path": "hello.txt", "content": "one\ntwo\nthree\n"}),
                &ctx,
            )
            .await
            .unwrap();

        let read_out = read.execute(json!({"path": "hello.txt"}), &ctx).await.unwrap();
        assert!(!read_out.is_error);
        let h2 = line_hash("two");
        assert!(read_out.content.contains(&format!("2:{h2}| two")));

        let edit_out = edit
            .execute(
                json!({
                    "path": "hello.txt",
                    "edits": [
                        {
                            "op": "replace",
                            "start_line": 2,
                            "start_hash": h2,
                            "replacement": "TWO"
                        }
                    ]
                }),
                &ctx,
            )
            .await
            .unwrap();
        assert!(!edit_out.is_error);

        let disk = std::fs::read_to_string(dir.path().join("hello.txt")).unwrap();
        assert_eq!(disk, "one\nTWO\nthree\n");
    }

    #[tokio::test]
    async fn blocks_workspace_escape() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = test_ctx(dir.path().to_path_buf());
        let read = ReadFileTool::new(LocalToolsConfig::default());
        let res = read.execute(json!({"path": "../../etc/passwd"}), &ctx).await;
        assert!(res.is_err());
    }
}
