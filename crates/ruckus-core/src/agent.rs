use std::path::PathBuf;
use std::sync::Arc;

use chrono::Utc;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::error::{Result, RuckusError};
use crate::llm::{CompletionRequest, LlmEvent, LlmProvider};
use crate::session::{InMemorySessionStore, Session, SessionStore};
use crate::tool::{
    AutoApproveHandler, PermissionDecision, PermissionHandler, PermissionRequest, ToolContext,
    ToolOutput, ToolRegistry,
};
use crate::types::{AgentEvent, Message, ToolCall, Usage};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentConfig {
    pub agent_id: String,
    pub name: String,
    pub role: String,
    pub system_prompt: String,
    pub max_turns: usize,
    pub workspace_root: PathBuf,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            agent_id: Uuid::new_v4().to_string(),
            name: "ruckus".to_string(),
            role: "coding-agent".to_string(),
            system_prompt: DEFAULT_SYSTEM_PROMPT.to_string(),
            max_turns: 32,
            workspace_root: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
        }
    }
}

pub const DEFAULT_SYSTEM_PROMPT: &str = "\
You are Ruckus, an expert coding agent.
Use the provided tools carefully to inspect files, edit code with hashedit, run commands, search the web, and coordinate with subagents when tasks can be delegated in parallel.
Always read files before editing so you have current line hashes for hashedit. Be concise and verify your changes.";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnOutcome {
    pub session_id: String,
    pub final_text: String,
    pub turns_used: usize,
    pub usage: Usage,
}

pub struct Agent {
    config: AgentConfig,
    llm: Arc<dyn LlmProvider>,
    tools: Arc<ToolRegistry>,
    permissions: Arc<dyn PermissionHandler>,
    sessions: Arc<dyn SessionStore>,
    event_tx: broadcast::Sender<AgentEvent>,
}

impl Agent {
    pub fn new(
        config: AgentConfig,
        llm: Arc<dyn LlmProvider>,
        tools: Arc<ToolRegistry>,
        permissions: Arc<dyn PermissionHandler>,
        sessions: Arc<dyn SessionStore>,
    ) -> Self {
        let (event_tx, _) = broadcast::channel(512);
        Self {
            config,
            llm,
            tools,
            permissions,
            sessions,
            event_tx,
        }
    }

    pub fn with_event_channel(
        config: AgentConfig,
        llm: Arc<dyn LlmProvider>,
        tools: Arc<ToolRegistry>,
        permissions: Arc<dyn PermissionHandler>,
        sessions: Arc<dyn SessionStore>,
        event_tx: broadcast::Sender<AgentEvent>,
    ) -> Self {
        Self {
            config,
            llm,
            tools,
            permissions,
            sessions,
            event_tx,
        }
    }

    pub fn simple(llm: Arc<dyn LlmProvider>, tools: Arc<ToolRegistry>) -> Self {
        Self::new(
            AgentConfig::default(),
            llm,
            tools,
            Arc::new(AutoApproveHandler),
            Arc::new(InMemorySessionStore::new()),
        )
    }

    pub fn config(&self) -> &AgentConfig {
        &self.config
    }

    pub fn llm(&self) -> Arc<dyn LlmProvider> {
        self.llm.clone()
    }

    pub fn tools(&self) -> Arc<ToolRegistry> {
        self.tools.clone()
    }

    pub fn permissions(&self) -> Arc<dyn PermissionHandler> {
        self.permissions.clone()
    }

    pub fn sessions(&self) -> Arc<dyn SessionStore> {
        self.sessions.clone()
    }

    pub fn event_sender(&self) -> broadcast::Sender<AgentEvent> {
        self.event_tx.clone()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<AgentEvent> {
        self.event_tx.subscribe()
    }

    pub async fn create_session(&self) -> Result<Session> {
        let session = Session::new(
            self.config.agent_id.clone(),
            self.config.system_prompt.clone(),
        );
        self.sessions.save(&session).await?;
        Ok(session)
    }

    pub async fn get_or_create_session(&self, session_id: &str) -> Result<Session> {
        if let Some(existing) = self.sessions.load(session_id).await? {
            return Ok(existing);
        }
        let session = Session::with_id(
            session_id,
            self.config.agent_id.clone(),
            self.config.system_prompt.clone(),
        );
        self.sessions.save(&session).await?;
        Ok(session)
    }

    pub async fn prompt(
        &self,
        session_id: &str,
        user_input: impl Into<String>,
        cancel_token: CancellationToken,
    ) -> Result<TurnOutcome> {
        let mut session = self.get_or_create_session(session_id).await?;
        let input = user_input.into();
        if session.title.is_none() {
            let title: String = input.chars().take(60).collect();
            session.title = Some(title);
        }
        session.messages.push(Message::user(input));
        session.updated_at = Utc::now();
        self.sessions.save(&session).await?;

        let mut total_usage = Usage::default();
        let tool_defs = self.tools.definitions();

        for turn in 1..=self.config.max_turns {
            if cancel_token.is_cancelled() {
                return Err(RuckusError::Cancelled);
            }

            let _ = self.event_tx.send(AgentEvent::TurnStarted {
                session_id: session.id.clone(),
                agent_id: self.config.agent_id.clone(),
                turn,
            });

            let request = CompletionRequest {
                messages: session.messages_for_llm(),
                tools: tool_defs.clone(),
                temperature: None,
                max_tokens: None,
            };

            let mut stream = tokio::select! {
                _ = cancel_token.cancelled() => return Err(RuckusError::Cancelled),
                stream = self.llm.complete_stream(request) => stream?,
            };
            let mut assistant_text = String::new();
            let mut assistant_reasoning = String::new();
            let mut tool_calls: Vec<ToolCall> = Vec::new();

            loop {
                tokio::select! {
                    _ = cancel_token.cancelled() => {
                        return Err(RuckusError::Cancelled);
                    }
                    item = stream.next() => {
                        match item {
                            Some(Ok(LlmEvent::TextDelta(delta))) => {
                                assistant_text.push_str(&delta);
                                let _ = self.event_tx.send(AgentEvent::TextDelta {
                                    session_id: session.id.clone(),
                                    agent_id: self.config.agent_id.clone(),
                                    delta,
                                });
                            }
                            Some(Ok(LlmEvent::ReasoningDelta(delta))) => {
                                assistant_reasoning.push_str(&delta);
                                let _ = self.event_tx.send(AgentEvent::ReasoningDelta {
                                    session_id: session.id.clone(),
                                    agent_id: self.config.agent_id.clone(),
                                    delta,
                                });
                            }
                            Some(Ok(LlmEvent::ToolCall(tc))) => {
                                tool_calls.push(tc);
                            }
                            Some(Ok(LlmEvent::Usage(u))) => {
                                total_usage.add_assign(u);
                            }
                            Some(Ok(LlmEvent::Done)) | None => break,
                            Some(Err(e)) => {
                                let _ = self.event_tx.send(AgentEvent::Error {
                                    session_id: session.id.clone(),
                                    agent_id: self.config.agent_id.clone(),
                                    message: e.to_string(),
                                });
                                return Err(e);
                            }
                        }
                    }
                }
            }

            session.messages.push(Message::assistant_with_reasoning(
                assistant_text.clone(),
                if assistant_reasoning.is_empty() {
                    None
                } else {
                    Some(assistant_reasoning)
                },
                tool_calls.clone(),
            ));
            session.updated_at = Utc::now();
            self.sessions.save(&session).await?;

            if tool_calls.is_empty() {
                let _ = self.event_tx.send(AgentEvent::TurnFinished {
                    session_id: session.id.clone(),
                    agent_id: self.config.agent_id.clone(),
                    usage: total_usage,
                    final_text: assistant_text.clone(),
                });
                return Ok(TurnOutcome {
                    session_id: session.id,
                    final_text: assistant_text,
                    turns_used: turn,
                    usage: total_usage,
                });
            }

            let ctx = ToolContext {
                session_id: session.id.clone(),
                agent_id: self.config.agent_id.clone(),
                workspace_root: self.config.workspace_root.clone(),
                event_tx: self.event_tx.clone(),
                cancel_token: cancel_token.clone(),
            };

            for tc in tool_calls {
                if cancel_token.is_cancelled() {
                    return Err(RuckusError::Cancelled);
                }

                let output = self.execute_tool_call(&tc, &ctx).await;
                let _ = self.event_tx.send(AgentEvent::ToolCallFinished {
                    session_id: session.id.clone(),
                    agent_id: self.config.agent_id.clone(),
                    call_id: tc.id.clone(),
                    name: tc.name.clone(),
                    output: output.content.clone(),
                    is_error: output.is_error,
                });

                session
                    .messages
                    .push(Message::tool_result(tc.id, tc.name, output.content));
                session.updated_at = Utc::now();
            }
            self.sessions.save(&session).await?;
        }

        Err(RuckusError::MaxTurnsExceeded(self.config.max_turns))
    }

    async fn execute_tool_call(&self, tc: &ToolCall, ctx: &ToolContext) -> ToolOutput {
        let Some(tool) = self.tools.get(&tc.name) else {
            return ToolOutput::err(format!("Unknown tool '{}'", tc.name));
        };

        let _ = self.event_tx.send(AgentEvent::ToolCallStarted {
            session_id: ctx.session_id.clone(),
            agent_id: self.config.agent_id.clone(),
            call_id: tc.id.clone(),
            name: tc.name.clone(),
            arguments: tc.arguments.clone(),
        });

        if tool.requires_approval(&tc.arguments) {
            let request_id = Uuid::new_v4().to_string();
            let description = tool.approval_description(&tc.arguments);
            let _ = self.event_tx.send(AgentEvent::PermissionRequested {
                session_id: ctx.session_id.clone(),
                agent_id: self.config.agent_id.clone(),
                request_id: request_id.clone(),
                tool_name: tc.name.clone(),
                description: description.clone(),
                arguments: tc.arguments.clone(),
            });

            let decision = self
                .permissions
                .check(PermissionRequest {
                    request_id: request_id.clone(),
                    session_id: ctx.session_id.clone(),
                    agent_id: self.config.agent_id.clone(),
                    tool_name: tc.name.clone(),
                    description,
                    arguments: tc.arguments.clone(),
                })
                .await;

            let approved = matches!(decision, PermissionDecision::Allow);
            let _ = self.event_tx.send(AgentEvent::PermissionResolved {
                session_id: ctx.session_id.clone(),
                agent_id: self.config.agent_id.clone(),
                request_id,
                approved,
            });

            if let PermissionDecision::Deny(reason) = decision {
                return ToolOutput::err(format!(
                    "Permission denied for '{}': {}",
                    tc.name,
                    reason.unwrap_or_else(|| "denied by user/policy".to_string())
                ));
            }
        }

        match tool.execute(tc.arguments.clone(), ctx).await {
            Ok(out) => out,
            Err(e) => ToolOutput::err(format!("Tool '{}' error: {e}", tc.name)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::{MockLlmProvider, MockResponse};
    use serde_json::json;

    struct EchoTool;

    #[async_trait::async_trait]
    impl crate::tool::Tool for EchoTool {
        fn definition(&self) -> crate::tool::ToolDefinition {
            crate::tool::ToolDefinition {
                name: "echo".to_string(),
                description: "Echoes a string".to_string(),
                parameters: json!({
                    "type": "object",
                    "properties": { "text": { "type": "string" } },
                    "required": ["text"]
                }),
            }
        }

        async fn execute(&self, args: serde_json::Value, _ctx: &ToolContext) -> Result<ToolOutput> {
            let text = args
                .get("text")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            Ok(ToolOutput::ok(format!("ECHO:{text}")))
        }
    }

    #[tokio::test]
    async fn runs_tool_loop_to_completion() {
        let mock = Arc::new(MockLlmProvider::new([
            MockResponse::with_tool_calls(
                "Let me echo that.",
                vec![ToolCall {
                    id: "tc_1".to_string(),
                    name: "echo".to_string(),
                    arguments: json!({ "text": "hello" }),
                }],
            ),
            MockResponse::text("The echo tool returned ECHO:hello."),
        ]));

        let registry = Arc::new(ToolRegistry::new());
        registry.register(EchoTool);

        let agent = Agent::simple(mock, registry);
        let session = agent.create_session().await.unwrap();
        let outcome = agent
            .prompt(&session.id, "Echo hello", CancellationToken::new())
            .await
            .unwrap();

        assert_eq!(outcome.turns_used, 2);
        assert_eq!(outcome.final_text, "The echo tool returned ECHO:hello.");
    }
}
