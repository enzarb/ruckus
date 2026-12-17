use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use chrono::Utc;
use ruckus_a2a::AgentCard;
use ruckus_acp::UplinkFrame;
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

use crate::store::{AgentRecord, ServerStore, SessionEventRecord, SubagentEdgeRecord};

pub struct ConnectedAgent {
    pub agent_id: String,
    pub owner_user_id: String,
    pub name: String,
    pub workspace: String,
    pub model: String,
    pub agent_card: AgentCard,
    pub tx: mpsc::UnboundedSender<UplinkFrame>,
}

/// Manages live WebSocket connections from agents and routes ACP + A2A traffic.
pub struct AgentHub {
    store: Arc<dyn ServerStore>,
    agents: RwLock<HashMap<String, ConnectedAgent>>,
    clients: RwLock<HashMap<String, mpsc::UnboundedSender<Value>>>,
    pending_a2a: RwLock<HashMap<String, oneshot::Sender<Value>>>,
}

impl AgentHub {
    pub fn new(store: Arc<dyn ServerStore>) -> Arc<Self> {
        Arc::new(Self {
            store,
            agents: RwLock::new(HashMap::new()),
            clients: RwLock::new(HashMap::new()),
            pending_a2a: RwLock::new(HashMap::new()),
        })
    }

    pub async fn register_agent(
        &self,
        owner_user_id: String,
        agent_id: String,
        name: String,
        workspace: String,
        model: String,
        agent_card: AgentCard,
        tx: mpsc::UnboundedSender<UplinkFrame>,
    ) -> anyhow::Result<()> {
        let card_json = serde_json::to_value(&agent_card)?;
        let now = Utc::now();
        self.store
            .upsert_agent(&AgentRecord {
                id: agent_id.clone(),
                owner_user_id: owner_user_id.clone(),
                name: name.clone(),
                workspace: workspace.clone(),
                model: model.clone(),
                agent_card: card_json,
                status: "online".to_string(),
                last_seen_at: now,
                created_at: now,
            })
            .await?;

        self.agents.write().unwrap().insert(
            agent_id.clone(),
            ConnectedAgent {
                agent_id,
                owner_user_id,
                name,
                workspace,
                model,
                agent_card,
                tx,
            },
        );
        Ok(())
    }

    pub async fn unregister_agent(&self, agent_id: &str) {
        self.agents.write().unwrap().remove(agent_id);
        let _ = self.store.set_agent_status(agent_id, "offline").await;
    }

    pub fn is_online(&self, agent_id: &str) -> bool {
        self.agents.read().unwrap().contains_key(agent_id)
    }

    pub fn get_agent_card(&self, agent_id: &str) -> Option<AgentCard> {
        self.agents
            .read()
            .unwrap()
            .get(agent_id)
            .map(|a| a.agent_card.clone())
    }

    pub fn attach_client(&self, client_id: String, tx: mpsc::UnboundedSender<Value>) {
        self.clients.write().unwrap().insert(client_id, tx);
    }

    pub fn detach_client(&self, client_id: &str) {
        self.clients.write().unwrap().remove(client_id);
    }

    pub fn send_acp_to_agent(
        &self,
        agent_id: &str,
        client_id: String,
        payload: Value,
    ) -> anyhow::Result<()> {
        let tx = self
            .agents
            .read()
            .unwrap()
            .get(agent_id)
            .map(|a| a.tx.clone())
            .ok_or_else(|| anyhow::anyhow!("Agent '{agent_id}' is not connected"))?;
        tx.send(UplinkFrame::AcpFromClient { client_id, payload })
            .map_err(|_| anyhow::anyhow!("Agent uplink channel closed"))?;
        Ok(())
    }

    pub async fn handle_acp_from_agent(&self, agent_id: &str, client_id: &str, payload: Value) {
        // Persist session/update events & subagent graph transitions in Postgres
        if payload.get("method").and_then(|v| v.as_str()) == Some("session/update")
            && let Some(session_id) = payload.pointer("/params/sessionId").and_then(|v| v.as_str())
        {
            let update_type = payload
                .pointer("/params/update/sessionUpdate")
                .and_then(|v| v.as_str())
                .unwrap_or("update")
                .to_string();

            let _ = self
                .store
                .append_session_event(&SessionEventRecord {
                    id: Uuid::new_v4().to_string(),
                    session_id: session_id.to_string(),
                    agent_id: agent_id.to_string(),
                    event_type: update_type.clone(),
                    payload: payload.clone(),
                    created_at: Utc::now(),
                })
                .await;

            if update_type == "subagent_spawned" {
                let u = payload.pointer("/params/update").unwrap();
                if let (Some(parent), Some(sub), Some(name), Some(role)) = (
                    u.get("parentAgentId").and_then(|v| v.as_str()),
                    u.get("subagentId").and_then(|v| v.as_str()),
                    u.get("name").and_then(|v| v.as_str()),
                    u.get("role").and_then(|v| v.as_str()),
                ) {
                    let _ = self
                        .store
                        .upsert_subagent_edge(&SubagentEdgeRecord {
                            id: Uuid::new_v4().to_string(),
                            session_id: session_id.to_string(),
                            parent_agent_id: parent.to_string(),
                            subagent_id: sub.to_string(),
                            name: name.to_string(),
                            role: role.to_string(),
                            status: "running".to_string(),
                            remote_url: u
                                .get("remoteUrl")
                                .and_then(|v| v.as_str())
                                .map(str::to_string),
                            updated_at: Utc::now(),
                        })
                        .await;
                }
            } else if update_type == "subagent_status_changed" {
                let u = payload.pointer("/params/update").unwrap();
                if let (Some(parent), Some(sub), Some(status)) = (
                    u.get("parentAgentId").and_then(|v| v.as_str()),
                    u.get("subagentId").and_then(|v| v.as_str()),
                    u.get("status").and_then(|v| v.as_str()),
                ) {
                    let _ = self
                        .store
                        .upsert_subagent_edge(&SubagentEdgeRecord {
                            id: Uuid::new_v4().to_string(),
                            session_id: session_id.to_string(),
                            parent_agent_id: parent.to_string(),
                            subagent_id: sub.to_string(),
                            name: sub.to_string(),
                            role: "subagent".to_string(),
                            status: status.to_string(),
                            remote_url: None,
                            updated_at: Utc::now(),
                        })
                        .await;
                }
            }
        }

        if let Some(tx) = self.clients.read().unwrap().get(client_id).cloned() {
            let _ = tx.send(payload);
        }
    }

    pub async fn send_a2a_request(&self, agent_id: &str, payload: Value) -> anyhow::Result<Value> {
        let tx = self
            .agents
            .read()
            .unwrap()
            .get(agent_id)
            .map(|a| a.tx.clone())
            .ok_or_else(|| anyhow::anyhow!("Agent '{agent_id}' is offline"))?;

        let request_id = Uuid::new_v4().to_string();
        let (resp_tx, resp_rx) = oneshot::channel();
        self.pending_a2a
            .write()
            .unwrap()
            .insert(request_id.clone(), resp_tx);

        if tx
            .send(UplinkFrame::A2aRequest {
                request_id: request_id.clone(),
                payload,
            })
            .is_err()
        {
            self.pending_a2a.write().unwrap().remove(&request_id);
            anyhow::bail!("Agent uplink closed");
        }

        match tokio::time::timeout(Duration::from_secs(120), resp_rx).await {
            Ok(Ok(val)) => Ok(val),
            Ok(Err(_)) => anyhow::bail!("A2A response channel dropped"),
            Err(_) => {
                self.pending_a2a.write().unwrap().remove(&request_id);
                anyhow::bail!("A2A request timed out")
            }
        }
    }

    pub fn resolve_a2a_response(&self, request_id: &str, payload: Value) {
        if let Some(tx) = self.pending_a2a.write().unwrap().remove(request_id) {
            let _ = tx.send(payload);
        }
    }
}
