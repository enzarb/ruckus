use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::llm::LlmEvent;
use crate::tool::ToolDefinition;
use crate::types::{Message, Role, ToolCall};

/// Controls how tool definitions are sent and how tool calls are parsed from model responses.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolCallFormat {
    /// Send OpenAI `tools` JSON and accept OpenAI `delta.tool_calls` AND inline Qwen
    /// `<tool_call>` blocks (both Hermes JSON and Qwen3-Coder XML).
    #[default]
    Auto,
    /// Strict OpenAI `tools` JSON and `delta.tool_calls` only.
    OpenAi,
    /// Prompt-level Qwen2.5 / Qwen3 Hermes JSON `<tool_call>{"name":...,"arguments":...}</tool_call>`
    /// and `<tool_response>...</tool_response>` formatting.
    QwenJson,
    /// Prompt-level Qwen3-Coder XML `<tool_call><function=...><parameter=...>...</parameter></function></tool_call>`
    /// and `<tool_response>...</tool_response>` formatting.
    QwenXml,
}

impl ToolCallFormat {
    pub fn parse_inline_tool_calls(self) -> bool {
        !matches!(self, Self::OpenAi)
    }

    pub fn uses_prompt_tools(self) -> bool {
        matches!(self, Self::QwenJson | Self::QwenXml)
    }
}

/// Controls how `thinking.enabled` is serialized into OpenAI-compatible request bodies.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThinkingWireMode {
    /// Sends `chat_template_kwargs: { enable_thinking: bool }` (vLLM, SGLang, llama.cpp).
    #[default]
    ChatTemplateKwargs,
    /// Sends top-level `enable_thinking: bool` (DashScope / Bailian / compatible gateways).
    EnableThinking,
    /// Sends both `chat_template_kwargs.enable_thinking` and top-level `enable_thinking`.
    Both,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ThinkingConfig {
    /// When `Some(true|false)`, sends thinking toggle parameters on the request.
    /// Leave `None` for strict OpenAI endpoints that reject extra parameters.
    pub enabled: Option<bool>,
    /// Optional thinking token budget (`thinking_budget` where supported).
    pub budget_tokens: Option<u32>,
    /// Wire encoding used when `enabled` is set.
    pub wire_mode: ThinkingWireMode,
    /// Parse inline `<think>...</think>` blocks inside `delta.content` into `ReasoningDelta`.
    pub parse_inline_tags: bool,
    /// Include prior assistant reasoning inside `<think>...</think>` when replaying message history.
    pub include_reasoning_in_history: bool,
}

impl Default for ThinkingConfig {
    fn default() -> Self {
        Self {
            enabled: None,
            budget_tokens: None,
            wire_mode: ThinkingWireMode::ChatTemplateKwargs,
            parse_inline_tags: true,
            include_reasoning_in_history: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParserState {
    Normal,
    InThink,
    InToolCall,
}

/// Streaming parser for inline `<think>...</think>` and `<tool_call>...</tool_call>` tags
/// (supporting both Qwen2.5/Qwen3 Hermes JSON and Qwen3-Coder `<function=><parameter=>` XML).
pub struct InlineTagParser {
    parse_think: bool,
    parse_tool_calls: bool,
    state: ParserState,
    buf: String,
    tool_buf: String,
    next_call_idx: usize,
    tool_schemas: HashMap<String, Value>,
}

const THINK_OPEN: &str = "<think>";
const THINK_CLOSE: &str = "</think>";
const TOOL_OPEN: &str = "<tool_call>";
const TOOL_CLOSE: &str = "</tool_call>";

impl InlineTagParser {
    pub fn new(
        parse_think: bool,
        parse_tool_calls: bool,
        tools: &[ToolDefinition],
    ) -> Self {
        let tool_schemas = tools
            .iter()
            .map(|t| (t.name.clone(), t.parameters.clone()))
            .collect();
        Self {
            parse_think,
            parse_tool_calls,
            state: ParserState::Normal,
            buf: String::new(),
            tool_buf: String::new(),
            next_call_idx: 0,
            tool_schemas,
        }
    }

    pub fn feed(&mut self, delta: &str) -> Vec<LlmEvent> {
        if !self.parse_think && !self.parse_tool_calls {
            return if delta.is_empty() {
                Vec::new()
            } else {
                vec![LlmEvent::TextDelta(delta.to_string())]
            };
        }

        self.buf.push_str(delta);
        let mut events = Vec::new();

        loop {
            match self.state {
                ParserState::Normal => {
                    let next_tag = self.find_earliest_open_tag();
                    if let Some((pos, tag, next_state)) = next_tag {
                        if pos > 0 {
                            let text = self.buf[..pos].to_string();
                            if !text.is_empty() {
                                events.push(LlmEvent::TextDelta(text));
                            }
                        }
                        self.buf.drain(..pos + tag.len());
                        self.state = next_state;
                        if next_state == ParserState::InToolCall {
                            self.tool_buf.clear();
                        }
                    } else {
                        // Emit everything except any trailing suffix that could be the start of a tag.
                        let keep = self.trailing_partial_open_len();
                        let emit_len = self.buf.len().saturating_sub(keep);
                        if emit_len > 0 {
                            let text: String = self.buf.drain(..emit_len).collect();
                            if !text.is_empty() {
                                events.push(LlmEvent::TextDelta(text));
                            }
                        }
                        break;
                    }
                }
                ParserState::InThink => {
                    if let Some(pos) = self.buf.find(THINK_CLOSE) {
                        if pos > 0 {
                            let thought = self.buf[..pos].to_string();
                            events.push(LlmEvent::ReasoningDelta(thought));
                        }
                        self.buf.drain(..pos + THINK_CLOSE.len());
                        self.state = ParserState::Normal;
                    } else {
                        let keep = trailing_partial_len(&self.buf, THINK_CLOSE);
                        let emit_len = self.buf.len().saturating_sub(keep);
                        if emit_len > 0 {
                            let thought: String = self.buf.drain(..emit_len).collect();
                            events.push(LlmEvent::ReasoningDelta(thought));
                        }
                        break;
                    }
                }
                ParserState::InToolCall => {
                    if let Some(pos) = self.buf.find(TOOL_CLOSE) {
                        self.tool_buf.push_str(&self.buf[..pos]);
                        self.buf.drain(..pos + TOOL_CLOSE.len());
                        let raw = std::mem::take(&mut self.tool_buf);
                        if let Some(tc) = self.parse_tool_call_body(&raw) {
                            events.push(LlmEvent::ToolCall(tc));
                        } else if !raw.trim().is_empty() {
                            // If malformed, pass through as text so nothing is silently lost.
                            events.push(LlmEvent::TextDelta(format!(
                                "{TOOL_OPEN}{raw}{TOOL_CLOSE}"
                            )));
                        }
                        self.state = ParserState::Normal;
                    } else {
                        let keep = trailing_partial_len(&self.buf, TOOL_CLOSE);
                        let emit_len = self.buf.len().saturating_sub(keep);
                        if emit_len > 0 {
                            let chunk: String = self.buf.drain(..emit_len).collect();
                            self.tool_buf.push_str(&chunk);
                        }
                        break;
                    }
                }
            }
        }

        events
    }

    pub fn finish(&mut self) -> Vec<LlmEvent> {
        let mut events = Vec::new();
        match self.state {
            ParserState::Normal => {
                if !self.buf.is_empty() {
                    events.push(LlmEvent::TextDelta(std::mem::take(&mut self.buf)));
                }
            }
            ParserState::InThink => {
                if !self.buf.is_empty() {
                    events.push(LlmEvent::ReasoningDelta(std::mem::take(&mut self.buf)));
                }
            }
            ParserState::InToolCall => {
                self.tool_buf.push_str(&std::mem::take(&mut self.buf));
                let raw = std::mem::take(&mut self.tool_buf);
                // Some models stop right before emitting </tool_call>; attempt to parse anyway.
                if let Some(tc) = self.parse_tool_call_body(&raw) {
                    events.push(LlmEvent::ToolCall(tc));
                } else if !raw.is_empty() {
                    events.push(LlmEvent::TextDelta(format!("{TOOL_OPEN}{raw}")));
                }
            }
        }
        self.state = ParserState::Normal;
        events
    }

    fn find_earliest_open_tag(&self) -> Option<(usize, &'static str, ParserState)> {
        let mut best: Option<(usize, &'static str, ParserState)> = None;
        if self.parse_think
            && let Some(pos) = self.buf.find(THINK_OPEN)
        {
            best = Some((pos, THINK_OPEN, ParserState::InThink));
        }
        if self.parse_tool_calls
            && let Some(pos) = self.buf.find(TOOL_OPEN)
            && best.is_none_or(|(bpos, _, _)| pos < bpos)
        {
            best = Some((pos, TOOL_OPEN, ParserState::InToolCall));
        }
        best
    }

    fn trailing_partial_open_len(&self) -> usize {
        let mut keep = 0;
        if self.parse_think {
            keep = keep.max(trailing_partial_len(&self.buf, THINK_OPEN));
        }
        if self.parse_tool_calls {
            keep = keep.max(trailing_partial_len(&self.buf, TOOL_OPEN));
        }
        keep
    }

    fn parse_tool_call_body(&mut self, body: &str) -> Option<ToolCall> {
        let trimmed = body.trim();
        if trimmed.is_empty() {
            return None;
        }
        let parsed = if trimmed.contains("<function=") {
            parse_qwen3_coder_xml(trimmed, &self.tool_schemas)
        } else {
            parse_qwen_hermes_json(trimmed)
        };

        parsed.map(|(name, arguments)| {
            let idx = self.next_call_idx;
            self.next_call_idx += 1;
            ToolCall {
                id: format!("qwen_call_{idx}"),
                name,
                arguments,
            }
        })
    }
}

/// Find the length of the longest suffix of `buf` that is a proper prefix of `tag`.
fn trailing_partial_len(buf: &str, tag: &str) -> usize {
    let max_len = buf.len().min(tag.len().saturating_sub(1));
    for len in (1..=max_len).rev() {
        let start = buf.len() - len;
        if buf.is_char_boundary(start) && tag.starts_with(&buf[start..]) {
            return len;
        }
    }
    0
}

/// Parse Qwen2.5 / Qwen3 Hermes JSON inside `<tool_call>...</tool_call>`:
/// `{"name": "read_file", "arguments": {"path": "Cargo.toml"}}`
pub fn parse_qwen_hermes_json(body: &str) -> Option<(String, Value)> {
    let trimmed = body.trim();
    // Strip optional ```json ... ``` fence some models emit inside <tool_call>
    let cleaned = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .map(|s| s.trim().strip_suffix("```").unwrap_or(s).trim())
        .unwrap_or(trimmed);

    let val: Value = serde_json::from_str(cleaned).ok()?;
    let name = val.get("name").and_then(|v| v.as_str())?.trim().to_string();
    if name.is_empty() {
        return None;
    }
    let raw_args = val
        .get("arguments")
        .or_else(|| val.get("parameters"))
        .cloned()
        .unwrap_or_else(|| json!({}));

    let arguments = match raw_args {
        Value::String(s) => serde_json::from_str(&s).unwrap_or_else(|_| json!({ "_raw": s })),
        other => other,
    };
    Some((name, arguments))
}

/// Parse Qwen3-Coder native XML format inside `<tool_call>...</tool_call>`:
/// ```xml
/// <function=read_file>
/// <parameter=path>
/// Cargo.toml
/// </parameter>
/// <parameter=start_line>
/// 1
/// </parameter>
/// </function>
/// ```
pub fn parse_qwen3_coder_xml(
    body: &str,
    tool_schemas: &HashMap<String, Value>,
) -> Option<(String, Value)> {
    let fn_start = body.find("<function=")?;
    let after_eq = &body[fn_start + "<function=".len()..];
    let gt_pos = after_eq.find('>')?;
    let fn_name = after_eq[..gt_pos].trim().to_string();
    if fn_name.is_empty() {
        return None;
    }

    let inner_start = fn_start + "<function=".len() + gt_pos + 1;
    let rest = &body[inner_start..];
    let inner = match rest.rfind("</function>") {
        Some(end) => &rest[..end],
        None => rest,
    };

    let param_schemas = tool_schemas
        .get(&fn_name)
        .and_then(|s| s.get("properties"))
        .and_then(|p| p.as_object());

    let mut args = Map::new();
    let mut cursor = inner;
    while let Some(p_start) = cursor.find("<parameter=") {
        let after_p = &cursor[p_start + "<parameter=".len()..];
        let Some(p_gt) = after_p.find('>') else {
            break;
        };
        let param_name = after_p[..p_gt].trim().to_string();
        let val_start = &after_p[p_gt + 1..];
        let (raw_val, consumed) = match val_start.find("</parameter>") {
            Some(end_idx) => (&val_start[..end_idx], end_idx + "</parameter>".len()),
            None => (val_start, val_start.len()),
        };

        // Per Qwen3-Coder's official parser: strip at most one leading and one trailing newline.
        let val_str = strip_single_edge_newlines(raw_val);
        let expected_type = param_schemas
            .and_then(|props| props.get(&param_name))
            .and_then(|prop| prop.get("type"))
            .and_then(|t| t.as_str());

        let coerced = coerce_xml_param_value(val_str, expected_type);
        args.insert(param_name, coerced);
        cursor = &val_start[consumed..];
    }

    Some((fn_name, Value::Object(args)))
}

fn strip_single_edge_newlines(s: &str) -> &str {
    let s = s
        .strip_prefix("\r\n")
        .or_else(|| s.strip_prefix('\n'))
        .unwrap_or(s);
    s.strip_suffix("\r\n")
        .or_else(|| s.strip_suffix('\n'))
        .unwrap_or(s)
}

fn coerce_xml_param_value(raw: &str, expected_type: Option<&str>) -> Value {
    match expected_type {
        Some("string") => Value::String(raw.to_string()),
        Some("integer") => raw
            .trim()
            .parse::<i64>()
            .map(|n| Value::Number(n.into()))
            .unwrap_or_else(|_| Value::String(raw.to_string())),
        Some("number") => raw
            .trim()
            .parse::<f64>()
            .ok()
            .and_then(serde_json::Number::from_f64)
            .map(Value::Number)
            .unwrap_or_else(|| Value::String(raw.to_string())),
        Some("boolean") => match raw.trim().to_ascii_lowercase().as_str() {
            "true" => Value::Bool(true),
            "false" => Value::Bool(false),
            _ => Value::String(raw.to_string()),
        },
        Some("array") | Some("object") => {
            serde_json::from_str(raw.trim()).unwrap_or_else(|_| Value::String(raw.to_string()))
        }
        _ => {
            let trimmed = raw.trim();
            if trimmed == "true" {
                Value::Bool(true)
            } else if trimmed == "false" {
                Value::Bool(false)
            } else if trimmed == "null" {
                Value::Null
            } else if (trimmed.starts_with('{') && trimmed.ends_with('}'))
                || (trimmed.starts_with('[') && trimmed.ends_with(']'))
            {
                serde_json::from_str(trimmed).unwrap_or_else(|_| Value::String(raw.to_string()))
            } else if let Ok(n) = trimmed.parse::<i64>() {
                Value::Number(n.into())
            } else {
                Value::String(raw.to_string())
            }
        }
    }
}

/// Build system-prompt tool instructions for prompt-level Qwen tool calling (`QwenJson` / `QwenXml`).
pub fn format_qwen_tools_system_block(tools: &[ToolDefinition], format: ToolCallFormat) -> String {
    if tools.is_empty() {
        return String::new();
    }
    match format {
        ToolCallFormat::QwenXml => {
            let mut out = String::from(
                "\n\n# Tools\n\nYou have access to the following functions:\n\n<tools>\n",
            );
            for t in tools {
                out.push_str("<function>\n");
                out.push_str(&format!("<name>{}</name>\n", t.name));
                out.push_str(&format!("<description>{}</description>\n", t.description));
                out.push_str(&format!(
                    "<parameters>{}</parameters>\n",
                    serde_json::to_string(&t.parameters).unwrap_or_else(|_| "{}".to_string())
                ));
                out.push_str("</function>\n");
            }
            out.push_str(
                "</tools>\n\nIf you choose to call a function ONLY reply in the following format:\n\
                 <tool_call>\n\
                 <function=example_function_name>\n\
                 <parameter=example_parameter_1>value_1</parameter>\n\
                 </function>\n\
                 </tool_call>\n",
            );
            out
        }
        ToolCallFormat::QwenJson => {
            let mut out = String::from(
                "\n\n# Tools\n\nYou may call one or more functions to assist with the user query.\n\
                 You are provided with function signatures within <tools></tools> XML tags:\n<tools>\n",
            );
            for t in tools {
                let schema = json!({
                    "type": "function",
                    "function": {
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.parameters,
                    }
                });
                out.push_str(&serde_json::to_string(&schema).unwrap_or_default());
                out.push('\n');
            }
            out.push_str(
                "</tools>\n\nFor each function call, return a json object with function name and arguments within <tool_call></tool_call> XML tags:\n\
                 <tool_call>\n\
                 {\"name\": \"<function-name>\", \"arguments\": <args-json-object>}\n\
                 </tool_call>\n",
            );
            out
        }
        ToolCallFormat::Auto | ToolCallFormat::OpenAi => String::new(),
    }
}

/// Format an assistant message's tool calls back into Qwen inline XML/JSON for prompt-mode history.
pub fn format_assistant_message_qwen(
    msg: &Message,
    format: ToolCallFormat,
    include_reasoning: bool,
) -> String {
    let mut out = String::new();
    if include_reasoning
        && let Some(r) = &msg.reasoning
        && !r.is_empty()
    {
        out.push_str("<think>\n");
        out.push_str(r);
        out.push_str("\n</think>\n");
    }
    if !msg.content.is_empty() {
        out.push_str(&msg.content);
    }
    for tc in &msg.tool_calls {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        match format {
            ToolCallFormat::QwenXml => {
                out.push_str("<tool_call>\n");
                out.push_str(&format!("<function={}>\n", tc.name));
                if let Some(obj) = tc.arguments.as_object() {
                    for (k, v) in obj {
                        let rendered = match v {
                            Value::String(s) => s.clone(),
                            other => serde_json::to_string(other).unwrap_or_default(),
                        };
                        out.push_str(&format!("<parameter={k}>\n{rendered}\n</parameter>\n"));
                    }
                }
                out.push_str("</function>\n</tool_call>");
            }
            _ => {
                let body = json!({
                    "name": tc.name,
                    "arguments": tc.arguments,
                });
                out.push_str("<tool_call>\n");
                out.push_str(&serde_json::to_string(&body).unwrap_or_default());
                out.push_str("\n</tool_call>");
            }
        }
    }
    out
}

/// Format a `Role::Tool` result message as Qwen's `<tool_response>...</tool_response>` block.
pub fn format_tool_response_qwen(msg: &Message) -> Value {
    let role = if msg.role == Role::Tool {
        "user"
    } else {
        "assistant"
    };
    let name = msg.name.as_deref().unwrap_or("tool");
    let body = format!(
        "<tool_response>\n{{\"name\": {name_json}, \"content\": {content_json}}}\n</tool_response>",
        name_json = serde_json::to_string(name).unwrap_or_else(|_| "\"tool\"".to_string()),
        content_json = serde_json::to_string(&msg.content).unwrap_or_else(|_| "\"\"".to_string()),
    );
    json!({ "role": role, "content": body })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_tools() -> Vec<ToolDefinition> {
        vec![
            ToolDefinition {
                name: "read_file".to_string(),
                description: "Read a file".to_string(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "start_line": { "type": "integer" },
                        "include_hashes": { "type": "boolean" }
                    },
                    "required": ["path"]
                }),
            },
            ToolDefinition {
                name: "hashedit".to_string(),
                description: "Edit a file".to_string(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "edits": { "type": "array" }
                    },
                    "required": ["path", "edits"]
                }),
            },
        ]
    }

    #[test]
    fn streams_think_and_hermes_json_tool_call_across_split_chunks() {
        let mut parser = InlineTagParser::new(true, true, &sample_tools());
        let stream = "<th|ink>Need to check Cargo.toml</thi|nk>Sure!\n<tool|_call>\n{\"name\": \"read_file\", \"arguments\": {\"path\": \"Cargo.toml\", \"start_line\": 1}}\n</tool_ca|ll>";

        let mut text = String::new();
        let mut thoughts = String::new();
        let mut calls = Vec::new();

        for chunk in stream.split('|') {
            for ev in parser.feed(chunk) {
                match ev {
                    LlmEvent::TextDelta(t) => text.push_str(&t),
                    LlmEvent::ReasoningDelta(r) => thoughts.push_str(&r),
                    LlmEvent::ToolCall(tc) => calls.push(tc),
                    _ => {}
                }
            }
        }
        for ev in parser.finish() {
            match ev {
                LlmEvent::TextDelta(t) => text.push_str(&t),
                LlmEvent::ReasoningDelta(r) => thoughts.push_str(&r),
                LlmEvent::ToolCall(tc) => calls.push(tc),
                _ => {}
            }
        }

        assert_eq!(thoughts, "Need to check Cargo.toml");
        assert_eq!(text.trim(), "Sure!");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "read_file");
        assert_eq!(
            calls[0].arguments,
            json!({ "path": "Cargo.toml", "start_line": 1 })
        );
    }

    #[test]
    fn parses_qwen3_coder_xml_tool_call_with_schema_coercion() {
        let mut parser = InlineTagParser::new(true, true, &sample_tools());
        let payload = "<think>Planning edit</think><tool_call>\n\
            <function=read_file>\n\
            <parameter=path>\n\
            src/main.rs\n\
            </parameter>\n\
            <parameter=start_line>\n\
            42\n\
            </parameter>\n\
            <parameter=include_hashes>\n\
            true\n\
            </parameter>\n\
            </function>\n\
            </tool_call>\n\
            <tool_call>\n\
            <function=hashedit>\n\
            <parameter=path>src/main.rs</parameter>\n\
            <parameter=edits>\n\
            [{\"op\":\"replace\",\"start_line\":42,\"start_hash\":\"a1b2\",\"replacement\":\"let x = 2;\"}]\n\
            </parameter>\n\
            </function>\n\
            </tool_call>";

        let mut thoughts = String::new();
        let mut calls = Vec::new();
        // Feed 3 bytes at a time to stress chunk boundaries
        for chunk in payload.as_bytes().chunks(3) {
            let s = std::str::from_utf8(chunk).unwrap();
            for ev in parser.feed(s) {
                match ev {
                    LlmEvent::ReasoningDelta(r) => thoughts.push_str(&r),
                    LlmEvent::ToolCall(tc) => calls.push(tc),
                    _ => {}
                }
            }
        }
        for ev in parser.finish() {
            if let LlmEvent::ToolCall(tc) = ev {
                calls.push(tc);
            }
        }

        assert_eq!(thoughts, "Planning edit");
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].name, "read_file");
        assert_eq!(
            calls[0].arguments,
            json!({
                "path": "src/main.rs",
                "start_line": 42,
                "include_hashes": true
            })
        );
        assert_eq!(calls[1].name, "hashedit");
        assert_eq!(calls[1].arguments["path"], "src/main.rs");
        assert!(calls[1].arguments["edits"].is_array());
        assert_eq!(calls[1].arguments["edits"][0]["start_line"], 42);
    }
}
