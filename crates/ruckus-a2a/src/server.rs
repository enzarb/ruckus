use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use axum::extract::State;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
use ruckus_core::{Agent, Result, RuckusError};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::types::{
    A2aMessage, AgentCard, Artifact, JsonRpcRequest, JsonRpcResponse, Part, SendMessageParams,
    Task, TaskIdParams, TaskState, TaskStatus,
};

#[async_trait]
pub trait A2aTaskHandler: Send + Sync {
    fn agent_card(&self) -> AgentCard;
    async fn send_message(&self, params: SendMessageParams) -> Result<Task>;
    async fn get_task(&self, task_id: &str) -> Result<Task>;
    async fn cancel_task(&self, task_id: &str) -> Result<Task>;
}

struct TrackedTask {
    task: Task,
    cancel: CancellationToken,
}

/// Exposes any `ruckus_core::Agent` as a spec-compliant A2A v1.0 server handler.
pub struct LocalAgentA2aHandler {
    agent: Arc<Agent>,
    card: AgentCard,
    tasks: RwLock<HashMap<String, TrackedTask>>,
}

impl LocalAgentA2aHandler {
    pub fn new(agent: Arc<Agent>, endpoint_url: impl Into<String>) -> Self {
        let card = AgentCard::default_for_agent(agent.config().name.clone(), endpoint_url);
        Self {
            agent,
            card,
            tasks: RwLock::new(HashMap::new()),
        }
    }

    pub fn with_card(agent: Arc<Agent>, card: AgentCard) -> Self {
        Self {
            agent,
            card,
            tasks: RwLock::new(HashMap::new()),
        }
    }
}

#[async_trait]
impl A2aTaskHandler for LocalAgentA2aHandler {
    fn agent_card(&self) -> AgentCard {
        self.card.clone()
    }

    async fn send_message(&self, params: SendMessageParams) -> Result<Task> {
        let task_id = params
            .task_id
            .or_else(|| params.message.task_id.clone())
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        let context_id = params
            .context_id
            .or_else(|| params.message.context_id.clone())
            .unwrap_or_else(|| task_id.clone());

        let cancel = CancellationToken::new();
        let initial = Task {
            id: task_id.clone(),
            context_id: context_id.clone(),
            status: TaskStatus {
                state: TaskState::Working,
                message: None,
                timestamp: Utc::now(),
            },
            artifacts: Vec::new(),
            history: vec![params.message.clone()],
        };

        self.tasks.write().unwrap().insert(
            task_id.clone(),
            TrackedTask {
                task: initial,
                cancel: cancel.clone(),
            },
        );

        let prompt_text = params.message.extract_text();
        let outcome = self.agent.prompt(&context_id, prompt_text, cancel).await;

        let mut tasks = self.tasks.write().unwrap();
        let entry = tasks.get_mut(&task_id).unwrap();
        match outcome {
            Ok(out) => {
                let reply = A2aMessage::agent_text(out.final_text.clone());
                entry.task.status = TaskStatus {
                    state: TaskState::Completed,
                    message: Some(reply.clone()),
                    timestamp: Utc::now(),
                };
                entry.task.artifacts.push(Artifact {
                    artifact_id: Uuid::new_v4().to_string(),
                    name: Some("response".to_string()),
                    parts: vec![Part::text(out.final_text)],
                });
                entry.task.history.push(reply);
            }
            Err(RuckusError::Cancelled) => {
                entry.task.status = TaskStatus {
                    state: TaskState::Canceled,
                    message: Some(A2aMessage::agent_text("Task cancelled")),
                    timestamp: Utc::now(),
                };
            }
            Err(e) => {
                entry.task.status = TaskStatus {
                    state: TaskState::Failed,
                    message: Some(A2aMessage::agent_text(format!("Error: {e}"))),
                    timestamp: Utc::now(),
                };
            }
        }
        Ok(entry.task.clone())
    }

    async fn get_task(&self, task_id: &str) -> Result<Task> {
        self.tasks
            .read()
            .unwrap()
            .get(task_id)
            .map(|t| t.task.clone())
            .ok_or_else(|| RuckusError::Subagent(format!("Task '{task_id}' not found")))
    }

    async fn cancel_task(&self, task_id: &str) -> Result<Task> {
        let mut tasks = self.tasks.write().unwrap();
        let entry = tasks
            .get_mut(task_id)
            .ok_or_else(|| RuckusError::Subagent(format!("Task '{task_id}' not found")))?;
        entry.cancel.cancel();
        entry.task.status = TaskStatus {
            state: TaskState::Canceled,
            message: Some(A2aMessage::agent_text("Cancellation requested")),
            timestamp: Utc::now(),
        };
        Ok(entry.task.clone())
    }
}

/// Dispatch a single A2A JSON-RPC 2.0 request against an `A2aTaskHandler`.
pub async fn dispatch_a2a_jsonrpc(
    handler: &Arc<dyn A2aTaskHandler>,
    req: JsonRpcRequest,
) -> JsonRpcResponse {
    match req.method.as_str() {
        "SendMessage" | "message/send" | "tasks/send" => {
            match serde_json::from_value::<SendMessageParams>(req.params) {
                Ok(params) => match handler.send_message(params).await {
                    Ok(task) => JsonRpcResponse::ok(req.id, serde_json::to_value(task).unwrap()),
                    Err(e) => JsonRpcResponse::err(req.id, -32000, e.to_string()),
                },
                Err(e) => JsonRpcResponse::err(req.id, -32602, format!("Invalid params: {e}")),
            }
        }
        "GetTask" | "tasks/get" => match serde_json::from_value::<TaskIdParams>(req.params) {
            Ok(params) => match handler.get_task(&params.id).await {
                Ok(task) => JsonRpcResponse::ok(req.id, serde_json::to_value(task).unwrap()),
                Err(e) => JsonRpcResponse::err(req.id, -32001, e.to_string()),
            },
            Err(e) => JsonRpcResponse::err(req.id, -32602, format!("Invalid params: {e}")),
        },
        "CancelTask" | "tasks/cancel" => match serde_json::from_value::<TaskIdParams>(req.params) {
            Ok(params) => match handler.cancel_task(&params.id).await {
                Ok(task) => JsonRpcResponse::ok(req.id, serde_json::to_value(task).unwrap()),
                Err(e) => JsonRpcResponse::err(req.id, -32001, e.to_string()),
            },
            Err(e) => JsonRpcResponse::err(req.id, -32602, format!("Invalid params: {e}")),
        },
        "GetAgentCard" => {
            JsonRpcResponse::ok(req.id, serde_json::to_value(handler.agent_card()).unwrap())
        }
        other => JsonRpcResponse::err(req.id, -32601, format!("Method not found: {other}")),
    }
}

pub fn a2a_router(handler: Arc<dyn A2aTaskHandler>) -> Router {
    Router::new()
        .route("/.well-known/agent-card.json", get(get_agent_card))
        .route("/.well-known/agent.json", get(get_agent_card))
        .route("/a2a/v1", post(handle_rpc))
        .with_state(handler)
}

async fn get_agent_card(State(handler): State<Arc<dyn A2aTaskHandler>>) -> Json<AgentCard> {
    Json(handler.agent_card())
}

async fn handle_rpc(
    State(handler): State<Arc<dyn A2aTaskHandler>>,
    Json(req): Json<JsonRpcRequest>,
) -> Response {
    if matches!(
        req.method.as_str(),
        "SendStreamingMessage" | "message/stream" | "tasks/sendSubscribe"
    ) {
        let id = req.id.clone();
        let params: std::result::Result<SendMessageParams, _> = serde_json::from_value(req.params);
        let stream = async_stream_sse(handler, id, params);
        return Sse::new(stream)
            .keep_alive(KeepAlive::default())
            .into_response();
    }

    Json(dispatch_a2a_jsonrpc(&handler, req).await).into_response()
}

fn async_stream_sse(
    handler: Arc<dyn A2aTaskHandler>,
    id: Value,
    params: std::result::Result<SendMessageParams, serde_json::Error>,
) -> impl futures_util::Stream<Item = std::result::Result<Event, Infallible>> {
    let (tx, rx) = tokio::sync::mpsc::channel::<std::result::Result<Event, Infallible>>(8);
    tokio::spawn(async move {
        match params {
            Ok(p) => {
                let working = JsonRpcResponse::ok(
                    id.clone(),
                    json!({ "status": { "state": "working", "timestamp": Utc::now() } }),
                );
                let _ = tx
                    .send(Ok(Event::default().data(serde_json::to_string(&working).unwrap())))
                    .await;
                let final_resp = match handler.send_message(p).await {
                    Ok(task) => JsonRpcResponse::ok(id, serde_json::to_value(task).unwrap()),
                    Err(e) => JsonRpcResponse::err(id, -32000, e.to_string()),
                };
                let _ = tx
                    .send(Ok(Event::default().data(serde_json::to_string(&final_resp).unwrap())))
                    .await;
            }
            Err(e) => {
                let err_resp = JsonRpcResponse::err(id, -32602, format!("Invalid params: {e}"));
                let _ = tx
                    .send(Ok(Event::default().data(serde_json::to_string(&err_resp).unwrap())))
                    .await;
            }
        }
    });
    tokio_stream::wrappers::ReceiverStream::new(rx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ruckus_core::{MockLlmProvider, MockResponse, ToolRegistry};

    #[tokio::test]
    async fn local_agent_a2a_send_and_get_task() {
        let mock = Arc::new(MockLlmProvider::new([MockResponse::text("A2A Pong!")]));
        let agent = Arc::new(Agent::simple(mock, Arc::new(ToolRegistry::new())));
        let handler: Arc<dyn A2aTaskHandler> =
            Arc::new(LocalAgentA2aHandler::new(agent, "http://localhost:8080/a2a/v1"));

        let req = JsonRpcRequest {
            jsonrpc: "2.0".to_string(),
            id: json!(1),
            method: "SendMessage".to_string(),
            params: json!({
                "message": {
                    "role": "user",
                    "parts": [{ "kind": "text", "text": "Ping" }]
                }
            }),
        };

        let resp = dispatch_a2a_jsonrpc(&handler, req).await;
        assert!(resp.error.is_none());
        let task: Task = serde_json::from_value(resp.result.unwrap()).unwrap();
        assert_eq!(task.status.state, TaskState::Completed);
        assert_eq!(task.status.message.unwrap().extract_text(), "A2A Pong!");

        let fetched = handler.get_task(&task.id).await.unwrap();
        assert_eq!(fetched.id, task.id);
    }
}
