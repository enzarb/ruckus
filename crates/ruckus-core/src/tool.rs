use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

use crate::error::{Result, RuckusError};
use crate::types::AgentEvent;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolOutput {
    pub content: String,
    pub is_error: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
}

impl ToolOutput {
    pub fn ok(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: false,
            metadata: None,
        }
    }

    pub fn ok_with_metadata(content: impl Into<String>, metadata: Value) -> Self {
        Self {
            content: content.into(),
            is_error: false,
            metadata: Some(metadata),
        }
    }

    pub fn err(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: true,
            metadata: None,
        }
    }
}

#[derive(Clone)]
pub struct ToolContext {
    pub session_id: String,
    pub agent_id: String,
    pub workspace_root: PathBuf,
    pub event_tx: broadcast::Sender<AgentEvent>,
    pub cancel_token: CancellationToken,
}

#[async_trait]
pub trait Tool: Send + Sync {
    fn definition(&self) -> ToolDefinition;

    fn requires_approval(&self, _args: &Value) -> bool {
        false
    }

    fn approval_description(&self, args: &Value) -> String {
        format!("Execute tool '{}' with arguments: {}", self.definition().name, args)
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput>;
}

#[derive(Default)]
pub struct ToolRegistry {
    tools: RwLock<BTreeMap<String, Arc<dyn Tool>>>,
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register<T: Tool + 'static>(&self, tool: T) {
        let def = tool.definition();
        self.tools.write().unwrap().insert(def.name, Arc::new(tool));
    }

    pub fn register_arc(&self, tool: Arc<dyn Tool>) {
        let def = tool.definition();
        self.tools.write().unwrap().insert(def.name, tool);
    }

    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.tools.read().unwrap().get(name).cloned()
    }

    pub fn remove(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.tools.write().unwrap().remove(name)
    }

    pub fn definitions(&self) -> Vec<ToolDefinition> {
        self.tools
            .read()
            .unwrap()
            .values()
            .map(|t| t.definition())
            .collect()
    }

    pub fn filtered(&self, allowed: &[String]) -> ToolRegistry {
        let map = self.tools.read().unwrap();
        let next = ToolRegistry::new();
        for name in allowed {
            if let Some(tool) = map.get(name) {
                next.register_arc(tool.clone());
            }
        }
        next
    }

    pub fn clone_all(&self) -> ToolRegistry {
        let map = self.tools.read().unwrap();
        let next = ToolRegistry::new();
        for tool in map.values() {
            next.register_arc(tool.clone());
        }
        next
    }

    pub async fn execute(&self, name: &str, args: Value, ctx: &ToolContext) -> Result<ToolOutput> {
        let tool = self
            .get(name)
            .ok_or_else(|| RuckusError::ToolNotFound(name.to_string()))?;
        tool.execute(args, ctx).await
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionDecision {
    Allow,
    Deny(Option<String>),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PermissionRequest {
    pub request_id: String,
    pub session_id: String,
    pub agent_id: String,
    pub tool_name: String,
    pub description: String,
    pub arguments: Value,
}

#[async_trait]
pub trait PermissionHandler: Send + Sync {
    async fn check(&self, req: PermissionRequest) -> PermissionDecision;
}

pub struct AutoApproveHandler;

#[async_trait]
impl PermissionHandler for AutoApproveHandler {
    async fn check(&self, _req: PermissionRequest) -> PermissionDecision {
        PermissionDecision::Allow
    }
}

pub struct AutoDenyHandler;

#[async_trait]
impl PermissionHandler for AutoDenyHandler {
    async fn check(&self, req: PermissionRequest) -> PermissionDecision {
        PermissionDecision::Deny(Some(format!(
            "tool '{}' denied by policy",
            req.tool_name
        )))
    }
}
