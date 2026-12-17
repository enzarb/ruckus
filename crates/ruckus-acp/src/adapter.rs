use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use ruckus_core::{
    Agent, AgentEvent, PermissionDecision, PermissionHandler, PermissionRequest, SubagentManager,
};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::protocol::{AcpMessage, AcpNotification, AcpRequest, AcpResponse};

/// Bridges `ruckus_core::PermissionHandler` to ACP `session/request_permission` requests.
#[derive(Default)]
pub struct AcpPermissionBridge {
    outbound: RwLock<Option<mpsc::UnboundedSender<Value>>>,
    pending: RwLock<HashMap<String, oneshot::Sender<PermissionDecision>>>,
    fallback_allow: bool,
}

impl AcpPermissionBridge {
    pub fn new(fallback_allow: bool) -> Arc<Self> {
        Arc::new(Self {
            outbound: RwLock::new(None),
            pending: RwLock::new(HashMap::new()),
            fallback_allow,
        })
    }

    pub fn attach_sender(&self, tx: mpsc::UnboundedSender<Value>) {
        *self.outbound.write().unwrap() = Some(tx);
    }

    pub fn resolve_response(&self, id: &str, result: Option<Value>) -> bool {
        let tx = self.pending.write().unwrap().remove(id);
        let Some(tx) = tx else {
            return false;
        };
        let decision = match result {
            Some(val) => {
                let outcome = val
                    .pointer("/outcome/outcome")
                    .or_else(|| val.get("outcome"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("cancelled");
                let option_id = val
                    .pointer("/outcome/optionId")
                    .or_else(|| val.get("optionId"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if outcome == "selected" && option_id.starts_with("allow") {
                    PermissionDecision::Allow
                } else if val.get("approved").and_then(|v| v.as_bool()) == Some(true) {
                    PermissionDecision::Allow
                } else {
                    PermissionDecision::Deny(Some("Denied via ACP client".to_string()))
                }
            }
            None => PermissionDecision::Deny(Some("Permission cancelled".to_string())),
        };
        let _ = tx.send(decision);
        true
    }
}

#[async_trait]
impl PermissionHandler for AcpPermissionBridge {
    async fn check(&self, req: PermissionRequest) -> PermissionDecision {
        let sender = self.outbound.read().unwrap().clone();
        let Some(tx) = sender else {
            return if self.fallback_allow {
                PermissionDecision::Allow
            } else {
                PermissionDecision::Deny(Some("No ACP client attached".to_string()))
            };
        };

        let rpc_id = format!("perm-{}", req.request_id);
        let (resp_tx, resp_rx) = oneshot::channel();
        self.pending
            .write()
            .unwrap()
            .insert(rpc_id.clone(), resp_tx);

        let rpc_req = AcpRequest {
            jsonrpc: "2.0".to_string(),
            id: Value::String(rpc_id.clone()),
            method: "session/request_permission".to_string(),
            params: json!({
                "sessionId": req.session_id,
                "toolCall": {
                    "toolCallId": req.request_id,
                    "title": req.description,
                    "kind": req.tool_name,
                    "rawInput": req.arguments,
                },
                "options": [
                    { "optionId": "allow_once", "name": "Allow once", "kind": "allow_once" },
                    { "optionId": "reject_once", "name": "Deny", "kind": "reject_once" }
                ]
            }),
        };

        if tx.send(serde_json::to_value(rpc_req).unwrap()).is_err() {
            self.pending.write().unwrap().remove(&rpc_id);
            return PermissionDecision::Deny(Some("ACP client disconnected".to_string()));
        }

        match resp_rx.await {
            Ok(decision) => decision,
            Err(_) => PermissionDecision::Deny(Some("Permission channel closed".to_string())),
        }
    }
}

/// Adapts a `ruckus_core::Agent` to the Agent Client Protocol (ACP) JSON-RPC 2.0 interface.
pub struct AcpAgentAdapter {
    agent: Arc<Agent>,
    subagents: Option<Arc<SubagentManager>>,
    permission_bridge: Option<Arc<AcpPermissionBridge>>,
    active_cancels: RwLock<HashMap<String, CancellationToken>>,
}

impl AcpAgentAdapter {
    pub fn new(
        agent: Arc<Agent>,
        subagents: Option<Arc<SubagentManager>>,
        permission_bridge: Option<Arc<AcpPermissionBridge>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            agent,
            subagents,
            permission_bridge,
            active_cancels: RwLock::new(HashMap::new()),
        })
    }

    pub fn agent(&self) -> &Arc<Agent> {
        &self.agent
    }

    /// Handle a single inbound ACP JSON-RPC value and emit responses/notifications on `out_tx`.
    pub async fn handle_message(
        self: &Arc<Self>,
        raw: Value,
        out_tx: mpsc::UnboundedSender<Value>,
    ) {
        if let Some(bridge) = &self.permission_bridge {
            bridge.attach_sender(out_tx.clone());
        }

        let msg: AcpMessage = match serde_json::from_value(raw) {
            Ok(m) => m,
            Err(e) => {
                let err = AcpResponse::err(Value::Null, -32700, format!("Parse error: {e}"));
                let _ = out_tx.send(serde_json::to_value(err).unwrap());
                return;
            }
        };

        match msg {
            AcpMessage::Response(resp) => {
                if let Some(bridge) = &self.permission_bridge
                    && let Some(id_str) = resp.id.as_str()
                {
                    bridge.resolve_response(id_str, resp.result);
                }
            }
            AcpMessage::Notification(notif) => {
                if notif.method == "session/cancel"
                    && let Some(sid) = notif.params.get("sessionId").and_then(|v| v.as_str())
                    && let Some(tok) = self.active_cancels.read().unwrap().get(sid)
                {
                    tok.cancel();
                }
            }
            AcpMessage::Request(req) => {
                self.handle_request(req, out_tx).await;
            }
        }
    }

    async fn handle_request(
        self: &Arc<Self>,
        req: AcpRequest,
        out_tx: mpsc::UnboundedSender<Value>,
    ) {
        match req.method.as_str() {
            "initialize" => {
                let version = req
                    .params
                    .get("protocolVersion")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(1);
                let resp = AcpResponse::ok(
                    req.id,
                    json!({
                        "protocolVersion": version,
                        "agentInfo": {
                            "name": self.agent.config().name,
                            "version": env!("CARGO_PKG_VERSION"),
                        },
                        "agentCapabilities": {
                            "loadSession": true,
                            "promptCapabilities": {
                                "image": false,
                                "audio": false,
                                "embeddedContext": true
                            }
                        },
                        "authMethods": []
                    }),
                );
                let _ = out_tx.send(serde_json::to_value(resp).unwrap());
            }
            "session/new" => match self.agent.create_session().await {
                Ok(session) => {
                    let resp = AcpResponse::ok(req.id, json!({ "sessionId": session.id }));
                    let _ = out_tx.send(serde_json::to_value(resp).unwrap());
                }
                Err(e) => {
                    let resp = AcpResponse::err(req.id, -32000, e.to_string());
                    let _ = out_tx.send(serde_json::to_value(resp).unwrap());
                }
            },
            "session/load" => {
                let Some(session_id) = req.params.get("sessionId").and_then(|v| v.as_str()) else {
                    let _ = out_tx.send(
                        serde_json::to_value(AcpResponse::err(
                            req.id,
                            -32602,
                            "missing 'sessionId'",
                        ))
                        .unwrap(),
                    );
                    return;
                };
                match self.agent.get_or_create_session(session_id).await {
                    Ok(session) => {
                        for m in &session.messages {
                            let update_type = match m.role {
                                ruckus_core::Role::User => "user_message_chunk",
                                _ => "agent_message_chunk",
                            };
                            if !m.content.is_empty() {
                                let notif = AcpNotification::new(
                                    "session/update",
                                    json!({
                                        "sessionId": session.id,
                                        "update": {
                                            "sessionUpdate": update_type,
                                            "content": { "type": "text", "text": m.content }
                                        }
                                    }),
                                );
                                let _ = out_tx.send(serde_json::to_value(notif).unwrap());
                            }
                        }
                        let resp = AcpResponse::ok(req.id, json!({ "sessionId": session.id }));
                        let _ = out_tx.send(serde_json::to_value(resp).unwrap());
                    }
                    Err(e) => {
                        let resp = AcpResponse::err(req.id, -32000, e.to_string());
                        let _ = out_tx.send(serde_json::to_value(resp).unwrap());
                    }
                }
            }
            "session/prompt" => {
                let Some(session_id) = req
                    .params
                    .get("sessionId")
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
                else {
                    let _ = out_tx.send(
                        serde_json::to_value(AcpResponse::err(
                            req.id,
                            -32602,
                            "missing 'sessionId'",
                        ))
                        .unwrap(),
                    );
                    return;
                };
                let prompt_text = extract_prompt_text(&req.params);
                let adapter = self.clone();
                let req_id = req.id;

                tokio::spawn(async move {
                    let cancel = CancellationToken::new();
                    adapter
                        .active_cancels
                        .write()
                        .unwrap()
                        .insert(session_id.clone(), cancel.clone());

                    let mut rx = adapter.agent.subscribe();
                    let out_stream = out_tx.clone();
                    let filter_session = session_id.clone();

                    let forward_task = tokio::spawn(async move {
                        while let Ok(ev) = rx.recv().await {
                            if let Some(notif) = event_to_acp_notification(&filter_session, ev) {
                                let _ = out_stream.send(serde_json::to_value(notif).unwrap());
                            }
                        }
                    });

                    let result = adapter.agent.prompt(&session_id, prompt_text, cancel).await;
                    adapter.active_cancels.write().unwrap().remove(&session_id);

                    // Give broadcast receiver a brief moment to flush remaining events
                    tokio::task::yield_now().await;
                    forward_task.abort();

                    let resp = match result {
                        Ok(outcome) => AcpResponse::ok(
                            req_id,
                            json!({
                                "stopReason": "end_turn",
                                "usage": outcome.usage,
                            }),
                        ),
                        Err(ruckus_core::RuckusError::Cancelled) => {
                            AcpResponse::ok(req_id, json!({ "stopReason": "cancelled" }))
                        }
                        Err(e) => AcpResponse::err(req_id, -32000, e.to_string()),
                    };
                    let _ = out_tx.send(serde_json::to_value(resp).unwrap());
                });
            }
            "session/cancel" => {
                if let Some(sid) = req.params.get("sessionId").and_then(|v| v.as_str())
                    && let Some(tok) = self.active_cancels.read().unwrap().get(sid)
                {
                    tok.cancel();
                }
                let _ = out_tx.send(serde_json::to_value(AcpResponse::ok(req.id, json!({}))).unwrap());
            }
            "ruckus/subagents" => {
                let list = self
                    .subagents
                    .as_ref()
                    .map(|m| m.list())
                    .unwrap_or_default();
                let _ = out_tx.send(
                    serde_json::to_value(AcpResponse::ok(
                        req.id,
                        json!({ "subagents": list }),
                    ))
                    .unwrap(),
                );
            }
            other => {
                let resp = AcpResponse::err(req.id, -32601, format!("Method not found: {other}"));
                let _ = out_tx.send(serde_json::to_value(resp).unwrap());
            }
        }
    }
}

fn extract_prompt_text(params: &Value) -> String {
    if let Some(prompt_arr) = params.get("prompt").and_then(|v| v.as_array()) {
        let chunks: Vec<&str> = prompt_arr
            .iter()
            .filter_map(|block| {
                block
                    .get("text")
                    .and_then(|v| v.as_str())
                    .or_else(|| block.pointer("/resource/text").and_then(|v| v.as_str()))
            })
            .collect();
        if !chunks.is_empty() {
            return chunks.join("\n");
        }
    }
    params
        .get("text")
        .or_else(|| params.get("prompt"))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string()
}

fn event_to_acp_notification(session_id: &str, event: AgentEvent) -> Option<AcpNotification> {
    let update = match event {
        AgentEvent::TextDelta {
            session_id: sid,
            delta,
            ..
        } if sid == session_id => json!({
            "sessionUpdate": "agent_message_chunk",
            "content": { "type": "text", "text": delta }
        }),
        AgentEvent::ReasoningDelta {
            session_id: sid,
            delta,
            ..
        } if sid == session_id => json!({
            "sessionUpdate": "agent_thought_chunk",
            "content": { "type": "text", "text": delta }
        }),
        AgentEvent::ToolCallStarted {
            session_id: sid,
            call_id,
            name,
            arguments,
            ..
        } if sid == session_id => json!({
            "sessionUpdate": "tool_call",
            "toolCallId": call_id,
            "title": name,
            "kind": name,
            "status": "in_progress",
            "rawInput": arguments
        }),
        AgentEvent::ToolCallFinished {
            session_id: sid,
            call_id,
            name,
            output,
            is_error,
            ..
        } if sid == session_id => json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": call_id,
            "title": name,
            "status": if is_error { "failed" } else { "completed" },
            "content": [{ "type": "content", "content": { "type": "text", "text": output } }]
        }),
        AgentEvent::SubagentSpawned {
            session_id: sid,
            parent_agent_id,
            subagent_id,
            name,
            role,
            task,
            remote_url,
        } if sid == session_id => json!({
            "sessionUpdate": "subagent_spawned",
            "parentAgentId": parent_agent_id,
            "subagentId": subagent_id,
            "name": name,
            "role": role,
            "task": task,
            "remoteUrl": remote_url
        }),
        AgentEvent::SubagentStatusChanged {
            session_id: sid,
            parent_agent_id,
            subagent_id,
            status,
            summary,
        } if sid == session_id => json!({
            "sessionUpdate": "subagent_status_changed",
            "parentAgentId": parent_agent_id,
            "subagentId": subagent_id,
            "status": status,
            "summary": summary
        }),
        AgentEvent::SubagentMessage {
            session_id: sid,
            from_agent_id,
            to_agent_id,
            content,
        } if sid == session_id => json!({
            "sessionUpdate": "subagent_message",
            "fromAgentId": from_agent_id,
            "toAgentId": to_agent_id,
            "content": content
        }),
        _ => return None,
    };

    Some(AcpNotification::new(
        "session/update",
        json!({
            "sessionId": session_id,
            "update": update
        }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ruckus_core::{MockLlmProvider, MockResponse, ToolRegistry};

    #[tokio::test]
    async fn acp_initialize_new_and_prompt_roundtrip() {
        let mock = Arc::new(MockLlmProvider::new([MockResponse::text("Hello over ACP!")]));
        let agent = Arc::new(Agent::simple(mock, Arc::new(ToolRegistry::new())));
        let adapter = AcpAgentAdapter::new(agent, None, None);

        let (tx, mut rx) = mpsc::unbounded_channel();

        adapter
            .handle_message(
                json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "initialize",
                    "params": { "protocolVersion": 1 }
                }),
                tx.clone(),
            )
            .await;
        let init_resp = rx.recv().await.unwrap();
        assert_eq!(init_resp["result"]["protocolVersion"], 1);

        adapter
            .handle_message(
                json!({
                    "jsonrpc": "2.0",
                    "id": 2,
                    "method": "session/new",
                    "params": {}
                }),
                tx.clone(),
            )
            .await;
        let sess_resp = rx.recv().await.unwrap();
        let session_id = sess_resp["result"]["sessionId"].as_str().unwrap().to_string();

        adapter
            .handle_message(
                json!({
                    "jsonrpc": "2.0",
                    "id": 3,
                    "method": "session/prompt",
                    "params": {
                        "sessionId": session_id,
                        "prompt": [{ "type": "text", "text": "Hi!" }]
                    }
                }),
                tx.clone(),
            )
            .await;

        let mut saw_chunk = false;
        let mut saw_end = false;
        while let Some(msg) = rx.recv().await {
            if msg.get("method").and_then(|v| v.as_str()) == Some("session/update")
                && msg.pointer("/params/update/content/text").and_then(|v| v.as_str())
                    == Some("Hello over ACP!")
            {
                saw_chunk = true;
            }
            if msg.get("id") == Some(&json!(3)) {
                assert_eq!(msg["result"]["stopReason"], "end_turn");
                saw_end = true;
                break;
            }
        }
        assert!(saw_chunk);
        assert!(saw_end);
    }
}
