use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use ruckus_core::{
    RemoteAgentDispatcher, Result, RuckusError, Tool, ToolContext, ToolDefinition, ToolOutput,
    ToolRegistry,
};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::types::{
    A2aMessage, AgentCard, JsonRpcRequest, JsonRpcResponse, SendMessageParams, Task, TaskIdParams,
};

#[derive(Clone)]
pub struct A2aClient {
    http: reqwest::Client,
    bearer_token: Option<String>,
}

impl Default for A2aClient {
    fn default() -> Self {
        Self::new()
    }
}

impl A2aClient {
    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(120))
            .build()
            .expect("reqwest client");
        Self {
            http,
            bearer_token: None,
        }
    }

    pub fn with_bearer_token(mut self, token: impl Into<String>) -> Self {
        self.bearer_token = Some(token.into());
        self
    }

    fn apply_auth(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        if let Some(tok) = &self.bearer_token {
            req.bearer_auth(tok)
        } else {
            req
        }
    }

    pub async fn fetch_agent_card(&self, base_url: &str) -> Result<AgentCard> {
        let trimmed = base_url.trim_end_matches('/');
        for suffix in ["/.well-known/agent-card.json", "/.well-known/agent.json"] {
            let url = format!("{trimmed}{suffix}");
            let resp = self.apply_auth(self.http.get(&url)).send().await?;
            if resp.status().is_success() {
                let card: AgentCard = resp.json().await?;
                return Ok(card);
            }
        }
        Err(RuckusError::Subagent(format!(
            "Failed to discover A2A AgentCard at '{base_url}'"
        )))
    }

    pub async fn send_message(
        &self,
        endpoint_url: &str,
        message: A2aMessage,
        task_id: Option<String>,
        context_id: Option<String>,
    ) -> Result<Task> {
        let params = SendMessageParams {
            message,
            task_id,
            context_id,
        };
        let req = JsonRpcRequest {
            jsonrpc: "2.0".to_string(),
            id: Value::String(Uuid::new_v4().to_string()),
            method: "SendMessage".to_string(),
            params: serde_json::to_value(params)?,
        };
        let resp = self
            .apply_auth(self.http.post(endpoint_url))
            .json(&req)
            .send()
            .await?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(RuckusError::Subagent(format!(
                "A2A endpoint HTTP {status}: {body}"
            )));
        }

        let rpc: JsonRpcResponse = resp.json().await?;
        if let Some(err) = rpc.error {
            return Err(RuckusError::Subagent(format!(
                "A2A JSON-RPC error {}: {}",
                err.code, err.message
            )));
        }
        let result = rpc
            .result
            .ok_or_else(|| RuckusError::Subagent("A2A response missing result".to_string()))?;
        let task: Task = serde_json::from_value(result)?;
        Ok(task)
    }

    pub async fn get_task(&self, endpoint_url: &str, task_id: &str) -> Result<Task> {
        let req = JsonRpcRequest {
            jsonrpc: "2.0".to_string(),
            id: Value::String(Uuid::new_v4().to_string()),
            method: "GetTask".to_string(),
            params: serde_json::to_value(TaskIdParams {
                id: task_id.to_string(),
            })?,
        };
        let resp = self
            .apply_auth(self.http.post(endpoint_url))
            .json(&req)
            .send()
            .await?;
        let rpc: JsonRpcResponse = resp.json().await?;
        if let Some(err) = rpc.error {
            return Err(RuckusError::Subagent(format!(
                "A2A GetTask error {}: {}",
                err.code, err.message
            )));
        }
        let result = rpc
            .result
            .ok_or_else(|| RuckusError::Subagent("A2A GetTask missing result".to_string()))?;
        Ok(serde_json::from_value(result)?)
    }

    pub async fn cancel_task(&self, endpoint_url: &str, task_id: &str) -> Result<Task> {
        let req = JsonRpcRequest {
            jsonrpc: "2.0".to_string(),
            id: Value::String(Uuid::new_v4().to_string()),
            method: "CancelTask".to_string(),
            params: serde_json::to_value(TaskIdParams {
                id: task_id.to_string(),
            })?,
        };
        let resp = self
            .apply_auth(self.http.post(endpoint_url))
            .json(&req)
            .send()
            .await?;
        let rpc: JsonRpcResponse = resp.json().await?;
        if let Some(err) = rpc.error {
            return Err(RuckusError::Subagent(format!(
                "A2A CancelTask error {}: {}",
                err.code, err.message
            )));
        }
        let result = rpc
            .result
            .ok_or_else(|| RuckusError::Subagent("A2A CancelTask missing result".to_string()))?;
        Ok(serde_json::from_value(result)?)
    }
}

#[async_trait]
impl RemoteAgentDispatcher for A2aClient {
    async fn send_task(&self, remote_url: &str, message: &str) -> Result<String> {
        // Resolve JSON-RPC endpoint via AgentCard if a base URL was given.
        let endpoint = if remote_url.ends_with("/a2a/v1") || remote_url.ends_with("/v1") {
            remote_url.to_string()
        } else if let Ok(card) = self.fetch_agent_card(remote_url).await {
            card.jsonrpc_endpoint()
                .map(str::to_string)
                .unwrap_or_else(|| format!("{}/a2a/v1", remote_url.trim_end_matches('/')))
        } else {
            format!("{}/a2a/v1", remote_url.trim_end_matches('/'))
        };

        let task = self
            .send_message(&endpoint, A2aMessage::user_text(message), None, None)
            .await?;

        if let Some(msg) = &task.status.message {
            let text = msg.extract_text();
            if !text.is_empty() {
                return Ok(text);
            }
        }
        if let Some(artifact) = task.artifacts.last() {
            let joined = artifact
                .parts
                .iter()
                .filter_map(|p| match p {
                    crate::types::Part::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n");
            if !joined.is_empty() {
                return Ok(joined);
            }
        }
        Ok(serde_json::to_string_pretty(&task)?)
    }
}

pub fn register_a2a_tools(registry: &ToolRegistry, client: Arc<A2aClient>) {
    registry.register(DiscoverA2aAgentTool {
        client: client.clone(),
    });
    registry.register(CallA2aAgentTool { client });
}

struct DiscoverA2aAgentTool {
    client: Arc<A2aClient>,
}

#[async_trait]
impl Tool for DiscoverA2aAgentTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "discover_a2a_agent".to_string(),
            description: "Fetch a remote agent's A2A Agent Card (`/.well-known/agent-card.json`) to inspect its skills and endpoints.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "base_url": { "type": "string", "description": "Base URL of the remote A2A agent" }
                },
                "required": ["base_url"]
            }),
        }
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> Result<ToolOutput> {
        let base_url = args
            .get("base_url")
            .and_then(|v| v.as_str())
            .ok_or_else(|| RuckusError::Tool {
                tool: "discover_a2a_agent".to_string(),
                message: "missing 'base_url'".to_string(),
            })?;
        let card = self.client.fetch_agent_card(base_url).await?;
        Ok(ToolOutput::ok(serde_json::to_string_pretty(&card)?))
    }
}

struct CallA2aAgentTool {
    client: Arc<A2aClient>,
}

#[async_trait]
impl Tool for CallA2aAgentTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "call_a2a_agent".to_string(),
            description: "Send a synchronous A2A task message to another A2A-compatible agent and return its response.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "Remote A2A agent base URL or JSON-RPC endpoint" },
                    "message": { "type": "string", "description": "Instruction or question for the peer agent" }
                },
                "required": ["url", "message"]
            }),
        }
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> Result<ToolOutput> {
        let url = args
            .get("url")
            .and_then(|v| v.as_str())
            .ok_or_else(|| RuckusError::Tool {
                tool: "call_a2a_agent".to_string(),
                message: "missing 'url'".to_string(),
            })?;
        let message = args
            .get("message")
            .and_then(|v| v.as_str())
            .ok_or_else(|| RuckusError::Tool {
                tool: "call_a2a_agent".to_string(),
                message: "missing 'message'".to_string(),
            })?;
        let response = self.client.send_task(url, message).await?;
        Ok(ToolOutput::ok(response))
    }
}
