use ruckus_a2a::AgentCard;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AcpRequest {
    pub jsonrpc: String,
    pub id: Value,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AcpError {
    pub code: i32,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AcpResponse {
    pub jsonrpc: String,
    pub id: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<AcpError>,
}

impl AcpResponse {
    pub fn ok(id: Value, result: Value) -> Self {
        Self {
            jsonrpc: "2.0".to_string(),
            id,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(id: Value, code: i32, message: impl Into<String>) -> Self {
        Self {
            jsonrpc: "2.0".to_string(),
            id,
            result: None,
            error: Some(AcpError {
                code,
                message: message.into(),
                data: None,
            }),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AcpNotification {
    pub jsonrpc: String,
    pub method: String,
    pub params: Value,
}

impl AcpNotification {
    pub fn new(method: impl Into<String>, params: Value) -> Self {
        Self {
            jsonrpc: "2.0".to_string(),
            method: method.into(),
            params,
        }
    }
}

/// Union of JSON-RPC 2.0 frames used over ACP stdio and WebSocket transports.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum AcpMessage {
    Request(AcpRequest),
    Response(AcpResponse),
    Notification(AcpNotification),
}

/// Multiplexed control/data frames exchanged on the `/ws/agent` WebSocket uplink
/// between a local/remote `ruckus` agent and `ruckus-server`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UplinkFrame {
    Register {
        agent_id: String,
        name: String,
        workspace: String,
        model: String,
        agent_card: AgentCard,
    },
    Registered {
        agent_id: String,
        server_version: String,
    },
    Heartbeat,
    HeartbeatAck,
    /// ACP JSON-RPC payload routed from a web/remote client to the agent.
    AcpFromClient {
        client_id: String,
        payload: Value,
    },
    /// ACP JSON-RPC response, notification, or permission request from the agent to a client.
    AcpToClient {
        client_id: String,
        payload: Value,
    },
    /// Server-forwarded A2A JSON-RPC request addressed to this agent.
    A2aRequest {
        request_id: String,
        payload: Value,
    },
    /// Agent's A2A JSON-RPC response returned to `ruckus-server`.
    A2aResponse {
        request_id: String,
        payload: Value,
    },
    Error {
        message: String,
    },
}
