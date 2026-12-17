use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Notify, broadcast};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::agent::{Agent, AgentConfig};
use crate::error::{Result, RuckusError};
use crate::llm::LlmProvider;
use crate::session::InMemorySessionStore;
use crate::tool::{PermissionHandler, Tool, ToolContext, ToolDefinition, ToolOutput, ToolRegistry};
use crate::types::AgentEvent;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentState {
    Running,
    Idle,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SubagentKind {
    Local,
    RemoteA2a { url: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentInfo {
    pub id: String,
    pub parent_id: String,
    pub session_id: String,
    pub name: String,
    pub role: String,
    pub task: String,
    pub kind: SubagentKind,
    pub state: SubagentState,
    pub last_output: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentMailboxMessage {
    pub id: String,
    pub from_agent_id: String,
    pub to_agent_id: String,
    pub content: String,
    pub created_at: DateTime<Utc>,
}

/// Shared inter-agent message bus enabling parent <-> subagent <-> sibling messaging.
#[derive(Default)]
pub struct AgentBus {
    inboxes: RwLock<HashMap<String, VecDeque<AgentMailboxMessage>>>,
    history: RwLock<Vec<AgentMailboxMessage>>,
}

impl AgentBus {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn send(
        &self,
        from_agent_id: impl Into<String>,
        to_agent_id: impl Into<String>,
        content: impl Into<String>,
    ) -> AgentMailboxMessage {
        let msg = AgentMailboxMessage {
            id: Uuid::new_v4().to_string(),
            from_agent_id: from_agent_id.into(),
            to_agent_id: to_agent_id.into(),
            content: content.into(),
            created_at: Utc::now(),
        };
        self.inboxes
            .write()
            .unwrap()
            .entry(msg.to_agent_id.clone())
            .or_default()
            .push_back(msg.clone());
        self.history.write().unwrap().push(msg.clone());
        msg
    }

    pub fn drain_inbox(&self, agent_id: &str) -> Vec<AgentMailboxMessage> {
        let mut map = self.inboxes.write().unwrap();
        map.get_mut(agent_id)
            .map(|q| q.drain(..).collect())
            .unwrap_or_default()
    }

    pub fn history(&self) -> Vec<AgentMailboxMessage> {
        self.history.read().unwrap().clone()
    }
}

/// Extension trait allowing `SubagentManager` to delegate tasks to remote A2A agents.
#[async_trait]
pub trait RemoteAgentDispatcher: Send + Sync {
    async fn send_task(&self, remote_url: &str, message: &str) -> Result<String>;
}

struct SubagentHandle {
    info: SubagentInfo,
    cancel: CancellationToken,
    notify: Arc<Notify>,
    local_agent: Option<Arc<Agent>>,
}

pub struct SubagentManager {
    llm: Arc<dyn LlmProvider>,
    base_tools: Arc<ToolRegistry>,
    permissions: Arc<dyn PermissionHandler>,
    workspace_root: PathBuf,
    event_tx: broadcast::Sender<AgentEvent>,
    bus: Arc<AgentBus>,
    remote_dispatcher: RwLock<Option<Arc<dyn RemoteAgentDispatcher>>>,
    handles: RwLock<HashMap<String, SubagentHandle>>,
}

impl SubagentManager {
    pub fn new(
        llm: Arc<dyn LlmProvider>,
        base_tools: Arc<ToolRegistry>,
        permissions: Arc<dyn PermissionHandler>,
        workspace_root: PathBuf,
        event_tx: broadcast::Sender<AgentEvent>,
    ) -> Arc<Self> {
        Arc::new(Self {
            llm,
            base_tools,
            permissions,
            workspace_root,
            event_tx,
            bus: Arc::new(AgentBus::new()),
            remote_dispatcher: RwLock::new(None),
            handles: RwLock::new(HashMap::new()),
        })
    }

    pub fn set_remote_dispatcher(&self, dispatcher: Arc<dyn RemoteAgentDispatcher>) {
        *self.remote_dispatcher.write().unwrap() = Some(dispatcher);
    }

    pub fn bus(&self) -> Arc<AgentBus> {
        self.bus.clone()
    }

    pub fn list(&self) -> Vec<SubagentInfo> {
        let mut items: Vec<SubagentInfo> = self
            .handles
            .read()
            .unwrap()
            .values()
            .map(|h| h.info.clone())
            .collect();
        items.sort_by(|a, b| a.created_at.cmp(&b.created_at));
        items
    }

    pub fn get(&self, subagent_id: &str) -> Option<SubagentInfo> {
        self.handles
            .read()
            .unwrap()
            .get(subagent_id)
            .map(|h| h.info.clone())
    }

    pub async fn spawn_local(
        self: &Arc<Self>,
        parent_session_id: String,
        parent_agent_id: String,
        name: String,
        role: String,
        task: String,
        allowed_tools: Option<Vec<String>>,
    ) -> Result<SubagentInfo> {
        let subagent_id = Uuid::new_v4().to_string();
        let sub_session_id = Uuid::new_v4().to_string();
        let cancel = CancellationToken::new();
        let notify = Arc::new(Notify::new());

        let child_tools = match allowed_tools {
            Some(list) => Arc::new(self.base_tools.filtered(&list)),
            None => Arc::new(self.base_tools.clone_all()),
        };

        // Also allow the subagent to read/send messages on the shared bus.
        child_tools.register(SendAgentMessageTool {
            manager: self.clone(),
        });
        child_tools.register(ReadAgentMessagesTool {
            manager: self.clone(),
        });

        let system_prompt = format!(
            "You are subagent '{name}' (id: {subagent_id}) with role '{role}', spawned by parent agent '{parent_agent_id}'.\n\
             Complete your assigned task thoroughly and return a clear, concise report.\n\
             You can message your parent ('{parent_agent_id}') or sibling agents using send_agent_message and check incoming messages with read_agent_messages."
        );

        let child_agent = Arc::new(Agent::with_event_channel(
            AgentConfig {
                agent_id: subagent_id.clone(),
                name: name.clone(),
                role: role.clone(),
                system_prompt,
                max_turns: 20,
                workspace_root: self.workspace_root.clone(),
            },
            self.llm.clone(),
            child_tools,
            self.permissions.clone(),
            Arc::new(InMemorySessionStore::new()),
            self.event_tx.clone(),
        ));

        let now = Utc::now();
        let info = SubagentInfo {
            id: subagent_id.clone(),
            parent_id: parent_agent_id.clone(),
            session_id: sub_session_id.clone(),
            name: name.clone(),
            role: role.clone(),
            task: task.clone(),
            kind: SubagentKind::Local,
            state: SubagentState::Running,
            last_output: None,
            created_at: now,
            updated_at: now,
        };

        self.handles.write().unwrap().insert(
            subagent_id.clone(),
            SubagentHandle {
                info: info.clone(),
                cancel: cancel.clone(),
                notify: notify.clone(),
                local_agent: Some(child_agent.clone()),
            },
        );

        let _ = self.event_tx.send(AgentEvent::SubagentSpawned {
            session_id: parent_session_id.clone(),
            parent_agent_id: parent_agent_id.clone(),
            subagent_id: subagent_id.clone(),
            name,
            role,
            task: task.clone(),
            remote_url: None,
        });

        let manager = self.clone();
        tokio::spawn(async move {
            let outcome = child_agent.prompt(&sub_session_id, task, cancel).await;
            let (new_state, summary) = match outcome {
                Ok(o) => {
                    manager.bus.send(&subagent_id, &parent_agent_id, &o.final_text);
                    let _ = manager.event_tx.send(AgentEvent::SubagentMessage {
                        session_id: parent_session_id.clone(),
                        from_agent_id: subagent_id.clone(),
                        to_agent_id: parent_agent_id.clone(),
                        content: o.final_text.clone(),
                    });
                    (SubagentState::Completed, Some(o.final_text))
                }
                Err(RuckusError::Cancelled) => {
                    (SubagentState::Cancelled, Some("Cancelled".to_string()))
                }
                Err(e) => (SubagentState::Failed, Some(format!("Failed: {e}"))),
            };

            if let Some(h) = manager.handles.write().unwrap().get_mut(&subagent_id) {
                h.info.state = new_state.clone();
                h.info.last_output = summary.clone();
                h.info.updated_at = Utc::now();
            }
            let _ = manager.event_tx.send(AgentEvent::SubagentStatusChanged {
                session_id: parent_session_id,
                parent_agent_id,
                subagent_id,
                status: format!("{new_state:?}").to_lowercase(),
                summary,
            });
            notify.notify_waiters();
        });

        Ok(info)
    }

    pub async fn spawn_remote_a2a(
        self: &Arc<Self>,
        parent_session_id: String,
        parent_agent_id: String,
        name: String,
        role: String,
        remote_url: String,
        task: String,
    ) -> Result<SubagentInfo> {
        let dispatcher = self
            .remote_dispatcher
            .read()
            .unwrap()
            .clone()
            .ok_or_else(|| {
                RuckusError::Subagent("No remote A2A dispatcher configured".to_string())
            })?;

        let subagent_id = Uuid::new_v4().to_string();
        let cancel = CancellationToken::new();
        let notify = Arc::new(Notify::new());
        let now = Utc::now();

        let info = SubagentInfo {
            id: subagent_id.clone(),
            parent_id: parent_agent_id.clone(),
            session_id: parent_session_id.clone(),
            name: name.clone(),
            role: role.clone(),
            task: task.clone(),
            kind: SubagentKind::RemoteA2a {
                url: remote_url.clone(),
            },
            state: SubagentState::Running,
            last_output: None,
            created_at: now,
            updated_at: now,
        };

        self.handles.write().unwrap().insert(
            subagent_id.clone(),
            SubagentHandle {
                info: info.clone(),
                cancel: cancel.clone(),
                notify: notify.clone(),
                local_agent: None,
            },
        );

        let _ = self.event_tx.send(AgentEvent::SubagentSpawned {
            session_id: parent_session_id.clone(),
            parent_agent_id: parent_agent_id.clone(),
            subagent_id: subagent_id.clone(),
            name,
            role,
            task: task.clone(),
            remote_url: Some(remote_url.clone()),
        });

        let manager = self.clone();
        tokio::spawn(async move {
            let res = tokio::select! {
                _ = cancel.cancelled() => Err(RuckusError::Cancelled),
                out = dispatcher.send_task(&remote_url, &task) => out,
            };
            let (new_state, summary) = match res {
                Ok(text) => {
                    manager.bus.send(&subagent_id, &parent_agent_id, &text);
                    let _ = manager.event_tx.send(AgentEvent::SubagentMessage {
                        session_id: parent_session_id.clone(),
                        from_agent_id: subagent_id.clone(),
                        to_agent_id: parent_agent_id.clone(),
                        content: text.clone(),
                    });
                    (SubagentState::Completed, Some(text))
                }
                Err(RuckusError::Cancelled) => {
                    (SubagentState::Cancelled, Some("Cancelled".to_string()))
                }
                Err(e) => (SubagentState::Failed, Some(format!("A2A error: {e}"))),
            };

            if let Some(h) = manager.handles.write().unwrap().get_mut(&subagent_id) {
                h.info.state = new_state.clone();
                h.info.last_output = summary.clone();
                h.info.updated_at = Utc::now();
            }
            let _ = manager.event_tx.send(AgentEvent::SubagentStatusChanged {
                session_id: parent_session_id,
                parent_agent_id,
                subagent_id,
                status: format!("{new_state:?}").to_lowercase(),
                summary,
            });
            notify.notify_waiters();
        });

        Ok(info)
    }

    pub async fn send_message(
        self: &Arc<Self>,
        session_id: &str,
        from_agent_id: &str,
        to_agent_id: &str,
        content: String,
    ) -> Result<String> {
        let msg = self.bus.send(from_agent_id, to_agent_id, &content);
        let _ = self.event_tx.send(AgentEvent::SubagentMessage {
            session_id: session_id.to_string(),
            from_agent_id: from_agent_id.to_string(),
            to_agent_id: to_agent_id.to_string(),
            content: content.clone(),
        });

        // If the target is a local subagent that is currently Completed/Idle, wake it up with a follow-up turn.
        let wake_target = {
            let mut handles = self.handles.write().unwrap();
            if let Some(h) = handles.get_mut(to_agent_id) {
                if matches!(h.info.state, SubagentState::Completed | SubagentState::Idle)
                    && let Some(agent) = h.local_agent.clone()
                {
                    h.info.state = SubagentState::Running;
                    h.info.updated_at = Utc::now();
                    Some((agent, h.info.session_id.clone(), h.cancel.clone(), h.notify.clone(), h.info.parent_id.clone()))
                } else {
                    None
                }
            } else {
                None
            }
        };

        if let Some((child_agent, sub_session_id, cancel, notify, parent_id)) = wake_target {
            let manager = self.clone();
            let target_id = to_agent_id.to_string();
            let sess = session_id.to_string();
            let prompt_msg = format!("Message from agent '{from_agent_id}': {content}");
            tokio::spawn(async move {
                let outcome = child_agent.prompt(&sub_session_id, prompt_msg, cancel).await;
                let (state, summary) = match outcome {
                    Ok(o) => {
                        manager.bus.send(&target_id, &parent_id, &o.final_text);
                        (SubagentState::Completed, Some(o.final_text))
                    }
                    Err(RuckusError::Cancelled) => {
                        (SubagentState::Cancelled, Some("Cancelled".to_string()))
                    }
                    Err(e) => (SubagentState::Failed, Some(format!("Failed: {e}"))),
                };
                if let Some(h) = manager.handles.write().unwrap().get_mut(&target_id) {
                    h.info.state = state.clone();
                    h.info.last_output = summary.clone();
                    h.info.updated_at = Utc::now();
                }
                let _ = manager.event_tx.send(AgentEvent::SubagentStatusChanged {
                    session_id: sess,
                    parent_agent_id: parent_id,
                    subagent_id: target_id,
                    status: format!("{state:?}").to_lowercase(),
                    summary,
                });
                notify.notify_waiters();
            });
        }

        Ok(msg.id)
    }

    pub async fn wait(&self, subagent_id: &str) -> Result<SubagentInfo> {
        loop {
            let notify = {
                let handles = self.handles.read().unwrap();
                let handle = handles.get(subagent_id).ok_or_else(|| {
                    RuckusError::Subagent(format!("Subagent '{subagent_id}' not found"))
                })?;
                if handle.info.state != SubagentState::Running {
                    return Ok(handle.info.clone());
                }
                handle.notify.clone()
            };
            notify.notified().await;
        }
    }

    pub fn cancel(&self, subagent_id: &str) -> Result<()> {
        let handles = self.handles.read().unwrap();
        let handle = handles.get(subagent_id).ok_or_else(|| {
            RuckusError::Subagent(format!("Subagent '{subagent_id}' not found"))
        })?;
        handle.cancel.cancel();
        Ok(())
    }
}

pub fn register_subagent_tools(registry: &ToolRegistry, manager: Arc<SubagentManager>) {
    registry.register(SpawnSubagentTool {
        manager: manager.clone(),
    });
    registry.register(SendAgentMessageTool {
        manager: manager.clone(),
    });
    registry.register(ReadAgentMessagesTool {
        manager: manager.clone(),
    });
    registry.register(ListSubagentsTool {
        manager: manager.clone(),
    });
    registry.register(WaitSubagentTool {
        manager: manager.clone(),
    });
    registry.register(CancelSubagentTool { manager });
}

struct SpawnSubagentTool {
    manager: Arc<SubagentManager>,
}

#[async_trait]
impl Tool for SpawnSubagentTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "spawn_subagent".to_string(),
            description: "Spawn a local subagent (or delegate to a remote A2A agent if remote_url is provided) to execute a task asynchronously.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Short name for the subagent" },
                    "role": { "type": "string", "description": "Role/specialty of the subagent" },
                    "task": { "type": "string", "description": "Detailed task description" },
                    "allowed_tools": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional allowlist of tool names for a local subagent"
                    },
                    "remote_url": {
                        "type": "string",
                        "description": "Optional remote A2A agent URL; if set, delegates over A2A protocol"
                    }
                },
                "required": ["name", "role", "task"]
            }),
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput> {
        let name = args
            .get("name")
            .and_then(|v| v.as_str())
            .ok_or_else(|| RuckusError::Tool {
                tool: "spawn_subagent".to_string(),
                message: "missing 'name'".to_string(),
            })?
            .to_string();
        let role = args
            .get("role")
            .and_then(|v| v.as_str())
            .ok_or_else(|| RuckusError::Tool {
                tool: "spawn_subagent".to_string(),
                message: "missing 'role'".to_string(),
            })?
            .to_string();
        let task = args
            .get("task")
            .and_then(|v| v.as_str())
            .ok_or_else(|| RuckusError::Tool {
                tool: "spawn_subagent".to_string(),
                message: "missing 'task'".to_string(),
            })?
            .to_string();

        let info = if let Some(remote_url) = args.get("remote_url").and_then(|v| v.as_str()) {
            self.manager
                .spawn_remote_a2a(
                    ctx.session_id.clone(),
                    ctx.agent_id.clone(),
                    name,
                    role,
                    remote_url.to_string(),
                    task,
                )
                .await?
        } else {
            let allowed_tools = args
                .get("allowed_tools")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str().map(str::to_string))
                        .collect()
                });
            self.manager
                .spawn_local(
                    ctx.session_id.clone(),
                    ctx.agent_id.clone(),
                    name,
                    role,
                    task,
                    allowed_tools,
                )
                .await?
        };

        Ok(ToolOutput::ok(serde_json::to_string_pretty(&info)?))
    }
}

struct SendAgentMessageTool {
    manager: Arc<SubagentManager>,
}

#[async_trait]
impl Tool for SendAgentMessageTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "send_agent_message".to_string(),
            description: "Send a coordination message to another agent or subagent by ID.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "to_agent_id": { "type": "string", "description": "Recipient agent/subagent ID" },
                    "content": { "type": "string", "description": "Message body" }
                },
                "required": ["to_agent_id", "content"]
            }),
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput> {
        let to = args
            .get("to_agent_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| RuckusError::Tool {
                tool: "send_agent_message".to_string(),
                message: "missing 'to_agent_id'".to_string(),
            })?;
        let content = args
            .get("content")
            .and_then(|v| v.as_str())
            .ok_or_else(|| RuckusError::Tool {
                tool: "send_agent_message".to_string(),
                message: "missing 'content'".to_string(),
            })?
            .to_string();

        let id = self
            .manager
            .send_message(&ctx.session_id, &ctx.agent_id, to, content)
            .await?;
        Ok(ToolOutput::ok(json!({ "delivered": true, "message_id": id }).to_string()))
    }
}

struct ReadAgentMessagesTool {
    manager: Arc<SubagentManager>,
}

#[async_trait]
impl Tool for ReadAgentMessagesTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "read_agent_messages".to_string(),
            description: "Read and drain pending coordination messages sent to this agent.".to_string(),
            parameters: json!({ "type": "object", "properties": {} }),
        }
    }

    async fn execute(&self, _args: Value, ctx: &ToolContext) -> Result<ToolOutput> {
        let msgs = self.manager.bus().drain_inbox(&ctx.agent_id);
        Ok(ToolOutput::ok(serde_json::to_string_pretty(&msgs)?))
    }
}

struct ListSubagentsTool {
    manager: Arc<SubagentManager>,
}

#[async_trait]
impl Tool for ListSubagentsTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "list_subagents".to_string(),
            description: "List all spawned local and remote subagents and their current status.".to_string(),
            parameters: json!({ "type": "object", "properties": {} }),
        }
    }

    async fn execute(&self, _args: Value, _ctx: &ToolContext) -> Result<ToolOutput> {
        let list = self.manager.list();
        Ok(ToolOutput::ok(serde_json::to_string_pretty(&list)?))
    }
}

struct WaitSubagentTool {
    manager: Arc<SubagentManager>,
}

#[async_trait]
impl Tool for WaitSubagentTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "wait_subagent".to_string(),
            description: "Wait for a subagent to finish its current task and return its result.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "subagent_id": { "type": "string", "description": "ID of the subagent to wait for" }
                },
                "required": ["subagent_id"]
            }),
        }
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> Result<ToolOutput> {
        let id = args
            .get("subagent_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| RuckusError::Tool {
                tool: "wait_subagent".to_string(),
                message: "missing 'subagent_id'".to_string(),
            })?;
        let info = self.manager.wait(id).await?;
        Ok(ToolOutput::ok(serde_json::to_string_pretty(&info)?))
    }
}

struct CancelSubagentTool {
    manager: Arc<SubagentManager>,
}

#[async_trait]
impl Tool for CancelSubagentTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "cancel_subagent".to_string(),
            description: "Cancel a running subagent.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "subagent_id": { "type": "string", "description": "ID of the subagent to cancel" }
                },
                "required": ["subagent_id"]
            }),
        }
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> Result<ToolOutput> {
        let id = args
            .get("subagent_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| RuckusError::Tool {
                tool: "cancel_subagent".to_string(),
                message: "missing 'subagent_id'".to_string(),
            })?;
        self.manager.cancel(id)?;
        Ok(ToolOutput::ok(json!({ "cancelled": true, "subagent_id": id }).to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::{MockLlmProvider, MockResponse};
    use crate::tool::AutoApproveHandler;

    #[tokio::test]
    async fn spawns_waits_and_exchanges_messages_with_subagent() {
        let mock = Arc::new(MockLlmProvider::new([
            MockResponse::text("Research complete: found 3 modules."),
            MockResponse::text("Follow-up acknowledged."),
        ]));
        let tools = Arc::new(ToolRegistry::new());
        let (tx, _) = broadcast::channel(64);
        let mgr = SubagentManager::new(
            mock,
            tools,
            Arc::new(AutoApproveHandler),
            PathBuf::from("."),
            tx,
        );

        let info = mgr
            .spawn_local(
                "sess-1".to_string(),
                "parent-1".to_string(),
                "researcher".to_string(),
                "Codebase Researcher".to_string(),
                "Find modules".to_string(),
                None,
            )
            .await
            .unwrap();

        let done = mgr.wait(&info.id).await.unwrap();
        assert_eq!(done.state, SubagentState::Completed);
        assert_eq!(
            done.last_output.as_deref(),
            Some("Research complete: found 3 modules.")
        );

        let parent_msgs = mgr.bus().drain_inbox("parent-1");
        assert_eq!(parent_msgs.len(), 1);
        assert_eq!(parent_msgs[0].content, "Research complete: found 3 modules.");

        // Follow-up message wakes subagent for another turn
        mgr.send_message("sess-1", "parent-1", &info.id, "Check tests too".to_string())
            .await
            .unwrap();
        let done2 = mgr.wait(&info.id).await.unwrap();
        assert_eq!(done2.state, SubagentState::Completed);
        assert_eq!(done2.last_output.as_deref(), Some("Follow-up acknowledged."));
    }
}
