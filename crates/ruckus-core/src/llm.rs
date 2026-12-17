use std::collections::{BTreeMap, HashMap, VecDeque};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_util::{Stream, StreamExt};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::{Result, RuckusError};
use crate::qwen::{
    InlineTagParser, ThinkingConfig, ThinkingWireMode, ToolCallFormat,
    format_assistant_message_qwen, format_qwen_tools_system_block, format_tool_response_qwen,
};
use crate::tool::ToolDefinition;
use crate::types::{Message, Role, ToolCall, Usage};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmConfig {
    pub base_url: String,
    pub api_key: Option<String>,
    pub model: String,
    /// Give up when the endpoint sends nothing for this long; 0 waits forever. It covers loading
    /// the model before the first token, but not the length of an answer that keeps streaming.
    #[serde(default = "default_idle_timeout_secs")]
    pub idle_timeout_secs: u64,
    /// Keep retrying for this long while the endpoint is unavailable: it can't be reached, or
    /// answers 429, 502, 503 or 504. 0 fails at once.
    #[serde(default = "default_retry_for_secs")]
    pub retry_for_secs: u64,
    /// Also retry a 404, for a gateway that answers it while a model restarts.
    #[serde(default)]
    pub retry_not_found: bool,
    #[serde(default)]
    pub temperature: Option<f32>,
    #[serde(default)]
    pub max_tokens: Option<u32>,
    #[serde(default)]
    pub extra_headers: HashMap<String, String>,
    #[serde(default)]
    pub tool_call_format: ToolCallFormat,
    #[serde(default)]
    pub thinking: ThinkingConfig,
    #[serde(default)]
    pub extra_body: HashMap<String, Value>,
}

pub const fn default_idle_timeout_secs() -> u64 {
    300
}

pub const fn default_retry_for_secs() -> u64 {
    30
}

impl Default for LlmConfig {
    fn default() -> Self {
        Self {
            base_url: "https://api.openai.com/v1".to_string(),
            api_key: None,
            model: "gpt-4o".to_string(),
            idle_timeout_secs: default_idle_timeout_secs(),
            retry_for_secs: default_retry_for_secs(),
            retry_not_found: false,
            temperature: None,
            max_tokens: None,
            extra_headers: HashMap::new(),
            tool_call_format: ToolCallFormat::Auto,
            thinking: ThinkingConfig::default(),
            extra_body: HashMap::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct CompletionRequest {
    pub messages: Vec<Message>,
    pub tools: Vec<ToolDefinition>,
    pub temperature: Option<f32>,
    pub max_tokens: Option<u32>,
}

#[derive(Debug, Clone)]
pub enum LlmEvent {
    TextDelta(String),
    ReasoningDelta(String),
    ToolCall(ToolCall),
    Usage(Usage),
    Done,
}

pub type LlmEventStream = Pin<Box<dyn Stream<Item = Result<LlmEvent>> + Send>>;

#[async_trait]
pub trait LlmProvider: Send + Sync {
    fn model(&self) -> &str;
    async fn complete_stream(&self, request: CompletionRequest) -> Result<LlmEventStream>;
}

pub struct OpenAiCompatProvider {
    client: reqwest::Client,
    config: LlmConfig,
}

impl OpenAiCompatProvider {
    pub fn new(config: LlmConfig) -> Result<Self> {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        if let Some(key) = &config.api_key
            && !key.is_empty()
        {
            let val = HeaderValue::from_str(&format!("Bearer {key}"))
                .map_err(|e| RuckusError::Config(format!("invalid API key header: {e}")))?;
            headers.insert(AUTHORIZATION, val);
        }
        for (k, v) in &config.extra_headers {
            let name = HeaderName::from_bytes(k.as_bytes())
                .map_err(|e| RuckusError::Config(format!("invalid header name '{k}': {e}")))?;
            let val = HeaderValue::from_str(v)
                .map_err(|e| RuckusError::Config(format!("invalid header value for '{k}': {e}")))?;
            headers.insert(name, val);
        }

        let mut builder = reqwest::Client::builder()
            .default_headers(headers)
            .connect_timeout(Duration::from_secs(30));
        if config.idle_timeout_secs > 0 {
            builder = builder.read_timeout(Duration::from_secs(config.idle_timeout_secs));
        }
        let client = builder.build()?;
        Ok(Self { client, config })
    }

    fn endpoint(&self) -> String {
        let trimmed = self.config.base_url.trim_end_matches('/');
        if trimmed.ends_with("/chat/completions") {
            trimmed.to_string()
        } else {
            format!("{trimmed}/chat/completions")
        }
    }

    /// Send the request, waiting out an endpoint that is unavailable for a moment. Nothing has been
    /// streamed yet at this point, so a retry can't repeat output.
    async fn send(&self, payload: &Value) -> Result<reqwest::Response> {
        let started = Instant::now();
        let limit = Duration::from_secs(self.config.retry_for_secs);
        let mut delay = Duration::from_secs(1);
        loop {
            let sent = self.client.post(self.endpoint()).json(payload).send().await;
            let (error, transient) = match sent {
                Ok(resp) if resp.status().is_success() => return Ok(resp),
                Ok(resp) => {
                    let status = resp.status();
                    let body = resp.text().await.unwrap_or_default();
                    let transient = matches!(status.as_u16(), 429 | 502 | 503 | 504)
                        || (self.config.retry_not_found && status.as_u16() == 404);
                    let error = RuckusError::Llm(format!(
                        "HTTP {status} from OpenAI-compatible endpoint: {body}"
                    ));
                    (error, transient)
                }
                Err(e) => {
                    let transient = e.is_connect();
                    (request_error(e, self.config.idle_timeout_secs), transient)
                }
            };
            if !transient || self.config.retry_for_secs == 0 {
                return Err(error);
            }
            if started.elapsed() + delay > limit {
                return Err(RuckusError::Llm(format!(
                    "The model '{}' is not available, gave up after {} seconds: {error}",
                    self.config.model,
                    started.elapsed().as_secs()
                )));
            }
            tracing::warn!(
                "The model is not available, retrying for up to {} seconds: {error}",
                self.config.retry_for_secs
            );
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(Duration::from_secs(15));
        }
    }

    pub fn build_payload(&self, request: &CompletionRequest) -> Value {
        let fmt = self.config.tool_call_format;
        let include_reasoning = self.config.thinking.include_reasoning_in_history;

        let mut messages: Vec<Value> = if fmt.uses_prompt_tools() {
            let mut out = Vec::with_capacity(request.messages.len() + 1);
            let tools_block = format_qwen_tools_system_block(&request.tools, fmt);
            let mut injected_tools = false;

            for m in &request.messages {
                match m.role {
                    Role::System => {
                        let mut content = m.content.clone();
                        if !injected_tools && !tools_block.is_empty() {
                            content.push_str(&tools_block);
                            injected_tools = true;
                        }
                        out.push(json!({ "role": "system", "content": content }));
                    }
                    Role::User => out.push(json!({ "role": "user", "content": m.content })),
                    Role::Assistant => {
                        let content = format_assistant_message_qwen(m, fmt, include_reasoning);
                        out.push(json!({ "role": "assistant", "content": content }));
                    }
                    Role::Tool => {
                        out.push(format_tool_response_qwen(m));
                    }
                }
            }

            if !injected_tools && !tools_block.is_empty() {
                out.insert(0, json!({ "role": "system", "content": tools_block.trim() }));
            }
            out
        } else {
            request
                .messages
                .iter()
                .map(|m| match m.role {
                    Role::System => json!({ "role": "system", "content": m.content }),
                    Role::User => json!({ "role": "user", "content": m.content }),
                    Role::Assistant => {
                        let mut obj = json!({ "role": "assistant" });
                        let rendered_content = if include_reasoning
                            && let Some(r) = &m.reasoning
                            && !r.is_empty()
                        {
                            format!("<think>\n{r}\n</think>\n{}", m.content)
                        } else {
                            m.content.clone()
                        };
                        if !rendered_content.is_empty() || m.tool_calls.is_empty() {
                            obj["content"] = Value::String(rendered_content);
                        } else {
                            obj["content"] = Value::Null;
                        }
                        if !m.tool_calls.is_empty() {
                            obj["tool_calls"] = Value::Array(
                                m.tool_calls
                                    .iter()
                                    .map(|tc| {
                                        json!({
                                            "id": tc.id,
                                            "type": "function",
                                            "function": {
                                                "name": tc.name,
                                                "arguments": serde_json::to_string(&tc.arguments)
                                                    .unwrap_or_else(|_| "{}".to_string()),
                                            }
                                        })
                                    })
                                    .collect(),
                            );
                        }
                        obj
                    }
                    Role::Tool => {
                        let mut obj = json!({
                            "role": "tool",
                            "content": m.content,
                            "tool_call_id": m.tool_call_id.clone().unwrap_or_default(),
                        });
                        if let Some(name) = &m.name {
                            obj["name"] = Value::String(name.clone());
                        }
                        obj
                    }
                })
                .collect()
        };

        if messages.is_empty() {
            messages.push(json!({ "role": "user", "content": "" }));
        }

        let mut payload = json!({
            "model": self.config.model,
            "messages": messages,
            "stream": true,
            "stream_options": { "include_usage": true },
        });

        if !fmt.uses_prompt_tools() && !request.tools.is_empty() {
            let tools: Vec<Value> = request
                .tools
                .iter()
                .map(|t| {
                    json!({
                        "type": "function",
                        "function": {
                            "name": t.name,
                            "description": t.description,
                            "parameters": t.parameters,
                        }
                    })
                })
                .collect();
            payload["tools"] = Value::Array(tools);
        }

        if let Some(temp) = request.temperature.or(self.config.temperature) {
            payload["temperature"] = json!(temp);
        }
        if let Some(max_tokens) = request.max_tokens.or(self.config.max_tokens) {
            payload["max_tokens"] = json!(max_tokens);
        }

        if let Some(enabled) = self.config.thinking.enabled {
            match self.config.thinking.wire_mode {
                ThinkingWireMode::ChatTemplateKwargs => {
                    payload["chat_template_kwargs"] = json!({ "enable_thinking": enabled });
                }
                ThinkingWireMode::EnableThinking => {
                    payload["enable_thinking"] = json!(enabled);
                }
                ThinkingWireMode::Both => {
                    payload["enable_thinking"] = json!(enabled);
                    payload["chat_template_kwargs"] = json!({ "enable_thinking": enabled });
                }
            }
        }
        if let Some(budget) = self.config.thinking.budget_tokens {
            payload["thinking_budget"] = json!(budget);
        }

        if let Some(root) = payload.as_object_mut() {
            for (k, v) in &self.config.extra_body {
                if k == "chat_template_kwargs"
                    && let Some(existing) = root.get_mut(k).and_then(|e| e.as_object_mut())
                    && let Some(extra_map) = v.as_object()
                {
                    for (ek, ev) in extra_map {
                        existing.insert(ek.clone(), ev.clone());
                    }
                    continue;
                }
                root.insert(k.clone(), v.clone());
            }
        }

        payload
    }
}

#[async_trait]
impl LlmProvider for OpenAiCompatProvider {
    fn model(&self) -> &str {
        &self.config.model
    }

    async fn complete_stream(&self, request: CompletionRequest) -> Result<LlmEventStream> {
        let payload = self.build_payload(&request);
        let resp = self.send(&payload).await?;

        let parse_think = self.config.thinking.parse_inline_tags;
        let parse_inline_tools = self.config.tool_call_format.parse_inline_tool_calls();
        let tools_snapshot = request.tools;
        let idle_timeout_secs = self.config.idle_timeout_secs;

        let mut byte_stream = resp.bytes_stream();
        let (tx, rx) = tokio::sync::mpsc::channel::<Result<LlmEvent>>(64);

        tokio::spawn(async move {
            let mut parser =
                SseAccumulator::new(parse_think, parse_inline_tools, &tools_snapshot);
            // Bytes, because a chunk can end in the middle of a character.
            let mut buffer: Vec<u8> = Vec::new();

            while let Some(chunk_res) = byte_stream.next().await {
                match chunk_res {
                    Ok(bytes) => {
                        buffer.extend_from_slice(&bytes);
                        while let Some(pos) = buffer.iter().position(|b| *b == b'\n') {
                            let raw: Vec<u8> = buffer.drain(..=pos).collect();
                            let line = String::from_utf8_lossy(&raw);
                            for ev in parser.feed_line(line.trim_end_matches(['\r', '\n'])) {
                                if tx.send(ev).await.is_err() {
                                    return;
                                }
                            }
                        }
                    }
                    Err(e) => {
                        let _ = tx.send(Err(request_error(e, idle_timeout_secs))).await;
                        return;
                    }
                }
            }

            let rest = String::from_utf8_lossy(&buffer);
            if !rest.trim().is_empty() {
                for ev in parser.feed_line(rest.trim()) {
                    if tx.send(ev).await.is_err() {
                        return;
                    }
                }
            }

            for ev in parser.finish() {
                if tx.send(ev).await.is_err() {
                    return;
                }
            }
        });

        let stream = futures_util::stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|item| (item, rx))
        });
        Ok(Box::pin(stream))
    }
}

fn request_error(error: reqwest::Error, idle_timeout_secs: u64) -> RuckusError {
    if error.is_timeout() && !error.is_connect() {
        RuckusError::Llm(format!(
            "The model sent nothing for {idle_timeout_secs} seconds (idle_timeout_secs)"
        ))
    } else {
        RuckusError::Http(error)
    }
}

#[derive(Default)]
struct PendingToolCall {
    id: String,
    name: String,
    arguments: String,
}

pub struct SseAccumulator {
    tool_calls: BTreeMap<usize, PendingToolCall>,
    inline_parser: InlineTagParser,
    finished: bool,
}

impl Default for SseAccumulator {
    fn default() -> Self {
        Self::new(true, true, &[])
    }
}

impl SseAccumulator {
    pub fn new(parse_think: bool, parse_inline_tools: bool, tools: &[ToolDefinition]) -> Self {
        Self {
            tool_calls: BTreeMap::new(),
            inline_parser: InlineTagParser::new(parse_think, parse_inline_tools, tools),
            finished: false,
        }
    }

    pub fn feed_line(&mut self, line: &str) -> Vec<Result<LlmEvent>> {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with(':') {
            return Vec::new();
        }
        let Some(data) = trimmed.strip_prefix("data:") else {
            return Vec::new();
        };
        let data = data.trim();
        if data == "[DONE]" {
            return self.finish();
        }

        let parsed: Value = match serde_json::from_str(data) {
            Ok(v) => v,
            Err(e) => {
                return vec![Err(RuckusError::Llm(format!(
                    "failed to parse SSE chunk: {e} (raw: {data})"
                )))];
            }
        };

        let mut events = Vec::new();

        if let Some(err) = parsed.get("error") {
            let msg = err
                .get("message")
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .unwrap_or_else(|| err.to_string());
            events.push(Err(RuckusError::Llm(msg)));
            return events;
        }

        if let Some(usage) = parsed.get("usage").filter(|u| !u.is_null()) {
            let u = Usage {
                prompt_tokens: usage
                    .get("prompt_tokens")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0),
                completion_tokens: usage
                    .get("completion_tokens")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0),
                total_tokens: usage
                    .get("total_tokens")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0),
            };
            events.push(Ok(LlmEvent::Usage(u)));
        }

        if let Some(choices) = parsed.get("choices").and_then(|v| v.as_array()) {
            for choice in choices {
                if let Some(delta) = choice.get("delta") {
                    let reasoning = delta
                        .get("reasoning_content")
                        .or_else(|| delta.get("reasoning"))
                        .and_then(|v| v.as_str());
                    if let Some(r) = reasoning
                        && !r.is_empty()
                    {
                        events.push(Ok(LlmEvent::ReasoningDelta(r.to_string())));
                    }
                    if let Some(content) = delta.get("content").and_then(|v| v.as_str())
                        && !content.is_empty()
                    {
                        for ev in self.inline_parser.feed(content) {
                            events.push(Ok(ev));
                        }
                    }
                    if let Some(tcs) = delta.get("tool_calls").and_then(|v| v.as_array()) {
                        for tc in tcs {
                            let idx =
                                tc.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                            let entry = self.tool_calls.entry(idx).or_default();
                            if let Some(id) = tc.get("id").and_then(|v| v.as_str())
                                && !id.is_empty()
                            {
                                entry.id = id.to_string();
                            }
                            if let Some(func) = tc.get("function") {
                                if let Some(name) = func.get("name").and_then(|v| v.as_str())
                                    && !name.is_empty()
                                {
                                    entry.name.push_str(name);
                                }
                                if let Some(args) = func.get("arguments").and_then(|v| v.as_str()) {
                                    entry.arguments.push_str(args);
                                }
                            }
                        }
                    }
                }
            }
        }

        events
    }

    pub fn finish(&mut self) -> Vec<Result<LlmEvent>> {
        if self.finished {
            return Vec::new();
        }
        self.finished = true;
        let mut events: Vec<Result<LlmEvent>> =
            self.inline_parser.finish().into_iter().map(Ok).collect();

        let pending = std::mem::take(&mut self.tool_calls);
        for (idx, tc) in pending {
            let id = if tc.id.is_empty() {
                format!("call_{idx}")
            } else {
                tc.id
            };
            let arguments: Value = if tc.arguments.trim().is_empty() {
                json!({})
            } else {
                serde_json::from_str(&tc.arguments)
                    .unwrap_or_else(|_| json!({ "_raw": tc.arguments }))
            };
            events.push(Ok(LlmEvent::ToolCall(ToolCall {
                id,
                name: tc.name,
                arguments,
            })));
        }
        events.push(Ok(LlmEvent::Done));
        events
    }
}

/// Deterministic mock LLM provider for unit and integration tests.
#[derive(Debug, Clone)]
pub struct MockResponse {
    pub text: String,
    pub tool_calls: Vec<ToolCall>,
    pub usage: Usage,
}

impl MockResponse {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            tool_calls: Vec::new(),
            usage: Usage {
                prompt_tokens: 10,
                completion_tokens: 5,
                total_tokens: 15,
            },
        }
    }

    pub fn with_tool_calls(text: impl Into<String>, tool_calls: Vec<ToolCall>) -> Self {
        Self {
            text: text.into(),
            tool_calls,
            usage: Usage {
                prompt_tokens: 10,
                completion_tokens: 8,
                total_tokens: 18,
            },
        }
    }
}

pub struct MockLlmProvider {
    model: String,
    responses: Arc<Mutex<VecDeque<MockResponse>>>,
    seen_requests: Arc<Mutex<Vec<Vec<Message>>>>,
}

impl MockLlmProvider {
    pub fn new(responses: impl IntoIterator<Item = MockResponse>) -> Self {
        Self {
            model: "mock-model".to_string(),
            responses: Arc::new(Mutex::new(responses.into_iter().collect())),
            seen_requests: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn push_response(&self, resp: MockResponse) {
        self.responses.lock().unwrap().push_back(resp);
    }

    pub fn seen_requests(&self) -> Vec<Vec<Message>> {
        self.seen_requests.lock().unwrap().clone()
    }
}

#[async_trait]
impl LlmProvider for MockLlmProvider {
    fn model(&self) -> &str {
        &self.model
    }

    async fn complete_stream(&self, request: CompletionRequest) -> Result<LlmEventStream> {
        self.seen_requests.lock().unwrap().push(request.messages);
        let resp = self
            .responses
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| MockResponse::text("No more mock responses configured."));

        let mut events: Vec<Result<LlmEvent>> = Vec::new();
        if !resp.text.is_empty() {
            events.push(Ok(LlmEvent::TextDelta(resp.text)));
        }
        for tc in resp.tool_calls {
            events.push(Ok(LlmEvent::ToolCall(tc)));
        }
        events.push(Ok(LlmEvent::Usage(resp.usage)));
        events.push(Ok(LlmEvent::Done));

        Ok(Box::pin(futures_util::stream::iter(events)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sse_text_and_chunked_tool_calls() {
        let mut acc = SseAccumulator::default();
        let lines = [
            r#"data: {"choices":[{"delta":{"reasoning_content":"think"}}]}"#,
            r#"data: {"choices":[{"delta":{"content":"Hel"}}]}"#,
            r#"data: {"choices":[{"delta":{"content":"lo"}}]}"#,
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"read_","arguments":"{\"path\":"}}]}}]}"#,
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"name":"file","arguments":"\"a.rs\"}"}}]}}]}"#,
            r#"data: {"usage":{"prompt_tokens":12,"completion_tokens":7,"total_tokens":19},"choices":[]}"#,
            "data: [DONE]",
        ];

        let mut text = String::new();
        let mut reasoning = String::new();
        let mut tool_calls = Vec::new();
        let mut usage = Usage::default();
        let mut done = false;

        for line in lines {
            for ev in acc.feed_line(line) {
                match ev.unwrap() {
                    LlmEvent::TextDelta(d) => text.push_str(&d),
                    LlmEvent::ReasoningDelta(d) => reasoning.push_str(&d),
                    LlmEvent::ToolCall(tc) => tool_calls.push(tc),
                    LlmEvent::Usage(u) => usage = u,
                    LlmEvent::Done => done = true,
                }
            }
        }

        assert_eq!(reasoning, "think");
        assert_eq!(text, "Hello");
        assert_eq!(tool_calls.len(), 1);
        assert_eq!(tool_calls[0].id, "call_1");
        assert_eq!(tool_calls[0].name, "read_file");
        assert_eq!(tool_calls[0].arguments, json!({"path": "a.rs"}));
        assert_eq!(usage.total_tokens, 19);
        assert!(done);
    }

    #[test]
    fn parses_qwen_inline_think_and_xml_tool_call_over_sse() {
        let tools = vec![ToolDefinition {
            name: "read_file".to_string(),
            description: "Read file".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "start_line": { "type": "integer" }
                }
            }),
        }];
        let mut acc = SseAccumulator::new(true, true, &tools);
        let lines = [
            r#"data: {"choices":[{"delta":{"content":"<think>Inspect"}}]}"#,
            r#"data: {"choices":[{"delta":{"content":" Cargo</think>Checking.\n<tool_call>\n<function=read_file>\n"}}]}"#,
            r#"data: {"choices":[{"delta":{"content":"<parameter=path>Cargo.toml</parameter>\n<parameter=start_line>5</parameter>\n</function>\n</tool_call>"}}]}"#,
            "data: [DONE]",
        ];

        let mut text = String::new();
        let mut reasoning = String::new();
        let mut calls = Vec::new();

        for line in lines {
            for ev in acc.feed_line(line) {
                match ev.unwrap() {
                    LlmEvent::TextDelta(d) => text.push_str(&d),
                    LlmEvent::ReasoningDelta(d) => reasoning.push_str(&d),
                    LlmEvent::ToolCall(tc) => calls.push(tc),
                    _ => {}
                }
            }
        }

        assert_eq!(reasoning, "Inspect Cargo");
        assert_eq!(text.trim(), "Checking.");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "read_file");
        assert_eq!(calls[0].arguments, json!({ "path": "Cargo.toml", "start_line": 5 }));
    }

    #[test]
    fn builds_qwen_thinking_and_prompt_xml_payloads() {
        let cfg = LlmConfig {
            base_url: "http://127.0.0.1:8000/v1".to_string(),
            model: "Qwen/Qwen3-Coder-30B-A3B-Instruct".to_string(),
            tool_call_format: ToolCallFormat::QwenXml,
            thinking: ThinkingConfig {
                enabled: Some(true),
                budget_tokens: Some(4096),
                wire_mode: ThinkingWireMode::Both,
                parse_inline_tags: true,
                include_reasoning_in_history: false,
            },
            ..Default::default()
        };
        let provider = OpenAiCompatProvider::new(cfg).unwrap();
        let req = CompletionRequest {
            messages: vec![
                Message::system("You are Ruckus."),
                Message::user("Read Cargo.toml"),
                Message::assistant(
                    "",
                    vec![ToolCall {
                        id: "c1".to_string(),
                        name: "read_file".to_string(),
                        arguments: json!({ "path": "Cargo.toml" }),
                    }],
                ),
                Message::tool_result("c1", "read_file", "1:abcd| [workspace]"),
            ],
            tools: vec![ToolDefinition {
                name: "read_file".to_string(),
                description: "Read file".to_string(),
                parameters: json!({ "type": "object" }),
            }],
            temperature: None,
            max_tokens: None,
        };

        let payload = provider.build_payload(&req);
        assert_eq!(payload["chat_template_kwargs"]["enable_thinking"], true);
        assert_eq!(payload["enable_thinking"], true);
        assert_eq!(payload["thinking_budget"], 4096);
        assert!(payload.get("tools").is_none());
        assert!(
            payload["messages"][0]["content"]
                .as_str()
                .unwrap()
                .contains("<function=example_function_name>")
        );
        assert!(
            payload["messages"][2]["content"]
                .as_str()
                .unwrap()
                .contains("<function=read_file>")
        );
        assert_eq!(payload["messages"][3]["role"], "user");
        assert!(
            payload["messages"][3]["content"]
                .as_str()
                .unwrap()
                .contains("<tool_response>")
        );
    }

    /// Serve one HTTP response in the given pieces, pausing after each, and return its base URL.
    async fn serve(pieces: Vec<Vec<u8>>, pause: Duration) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 16384];
            let _ = socket.read(&mut request).await;
            for piece in pieces {
                let _ = socket.write_all(&piece).await;
                let _ = socket.flush().await;
                tokio::time::sleep(pause).await;
            }
        });
        url
    }

    async fn collect(base_url: String, idle_timeout_secs: u64) -> Result<String> {
        collect_with(LlmConfig {
            base_url,
            idle_timeout_secs,
            ..Default::default()
        })
        .await
    }

    async fn collect_with(config: LlmConfig) -> Result<String> {
        let provider = OpenAiCompatProvider::new(config)?;
        let mut stream = provider
            .complete_stream(CompletionRequest {
                messages: vec![Message::user("hi")],
                tools: vec![],
                temperature: None,
                max_tokens: None,
            })
            .await?;
        let mut text = String::new();
        while let Some(event) = stream.next().await {
            if let LlmEvent::TextDelta(delta) = event? {
                text.push_str(&delta);
            }
        }
        Ok(text)
    }

    const HEAD: &[u8] =
        b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n";

    /// Answer each connection with the next status line, then with one that streams "ok".
    async fn serve_after(failures: Vec<&'static str>) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let mut failures = failures.into_iter();
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = [0u8; 16384];
                let _ = socket.read(&mut request).await;
                let reply = match failures.next() {
                    Some(status) => format!(
                        "HTTP/1.1 {status}\r\ncontent-length: 4\r\nconnection: close\r\n\r\nnope"
                    )
                    .into_bytes(),
                    None => {
                        let ok = b"data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\n";
                        [HEAD, ok].concat()
                    }
                };
                let _ = socket.write_all(&reply).await;
            }
        });
        url
    }

    async fn ask(base_url: String, retry_for_secs: u64, retry_not_found: bool) -> Result<String> {
        collect_with(LlmConfig {
            base_url,
            retry_for_secs,
            retry_not_found,
            ..Default::default()
        })
        .await
    }

    #[tokio::test]
    async fn waits_out_a_restarting_model() {
        let url = serve_after(vec!["503 Service Unavailable"]).await;
        assert_eq!(ask(url, 10, false).await.unwrap(), "ok");
        let url = serve_after(vec!["404 Not Found"]).await;
        assert_eq!(ask(url, 10, true).await.unwrap(), "ok");
    }

    #[tokio::test]
    async fn gives_up_when_retrying_cannot_help() {
        // A wrong model name or key fails at once.
        for status in ["404 Not Found", "401 Unauthorized"] {
            let url = serve_after(vec![status]).await;
            let error = ask(url, 10, false).await.unwrap_err().to_string();
            assert!(error.contains(status), "{error}");
        }
        // An endpoint that stays away fails when the time is up.
        let url = serve_after(vec!["503 Service Unavailable"; 9]).await;
        let error = ask(url, 2, false).await.unwrap_err().to_string();
        assert!(error.contains("not available, gave up after 1 seconds"), "{error}");
    }

    #[tokio::test]
    async fn a_silent_model_times_out() {
        // Before the response starts.
        let url = serve(vec![vec![]], Duration::from_secs(30)).await;
        let error = collect(url, 1).await.unwrap_err().to_string();
        assert!(error.contains("sent nothing for 1 seconds"), "{error}");

        // In the middle of an answer.
        let first = b"data: {\"choices\":[{\"delta\":{\"content\":\"a\"}}]}\n\n".to_vec();
        let url = serve(vec![[HEAD, &first].concat()], Duration::from_secs(30)).await;
        let error = collect(url, 1).await.unwrap_err().to_string();
        assert!(error.contains("sent nothing for 1 seconds"), "{error}");
    }

    #[tokio::test]
    async fn a_slow_answer_that_keeps_streaming_is_not_cut_off() {
        let delta = b"data: {\"choices\":[{\"delta\":{\"content\":\"a\"}}]}\n\n".to_vec();
        let mut pieces = vec![HEAD.to_vec()];
        pieces.extend(std::iter::repeat_n(delta, 4));
        let url = serve(pieces, Duration::from_millis(400)).await;
        assert_eq!(collect(url, 1).await.unwrap(), "aaaa");
    }

    #[tokio::test]
    async fn characters_split_across_chunks_survive() {
        let body = "data: {\"choices\":[{\"delta\":{\"content\":\"héllo 🦀\"}}]}\n\n";
        let mut pieces = vec![HEAD.to_vec()];
        pieces.extend(body.as_bytes().chunks(1).map(<[u8]>::to_vec));
        let url = serve(pieces, Duration::from_millis(2)).await;
        assert_eq!(collect(url, 5).await.unwrap(), "héllo 🦀");
    }
}
