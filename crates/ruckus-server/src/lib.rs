pub mod auth;
pub mod config;
pub mod hub;
pub mod routes;
pub mod store;

use std::sync::Arc;

use axum::Router;

use crate::auth::AuthService;
use crate::config::ServerConfig;
use crate::hub::AgentHub;
use crate::routes::{AppState, build_router};
use crate::store::{MemoryStore, PostgresStore, ServerStore};

pub async fn build_app(config: ServerConfig) -> anyhow::Result<(Router, AppState)> {
    let store: Arc<dyn ServerStore> = match &config.database_url {
        Some(url) => {
            tracing::info!("Connecting to PostgreSQL database...");
            Arc::new(PostgresStore::connect(url).await?)
        }
        None => {
            tracing::warn!("DATABASE_URL not set; using ephemeral in-memory store");
            Arc::new(MemoryStore::new())
        }
    };
    Ok(build_app_with_store(config, store))
}

pub fn build_app_with_store(config: ServerConfig, store: Arc<dyn ServerStore>) -> (Router, AppState) {
    let auth = Arc::new(AuthService::new(config, store.clone()));
    let hub = AgentHub::new(store.clone());
    let state = AppState { auth, hub, store };
    let router = build_router(state.clone());
    (router, state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::{SinkExt, StreamExt};
    use ruckus_a2a::LocalAgentA2aHandler;
    use ruckus_acp::{AcpAgentAdapter, UplinkConfig, connect_uplink};
    use ruckus_core::{Agent, MockLlmProvider, MockResponse, ToolRegistry};
    use serde_json::json;
    use tokio_tungstenite::tungstenite::Message;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_util::sync::CancellationToken;

    #[tokio::test]
    async fn device_flow_uplink_acp_and_a2a_end_to_end() {
        let store: Arc<dyn ServerStore> = Arc::new(MemoryStore::new());
        let cfg = ServerConfig {
            public_base_url: "http://127.0.0.1".to_string(),
            ..Default::default()
        };
        let (app, state) = build_app_with_store(cfg, store.clone());

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let http = reqwest::Client::new();
        let base = format!("http://{addr}");

        // 1. Simulate OIDC-logged-in user in store + session cookie
        let user = store
            .upsert_user("oidc-sub-1", Some("alice@example.com"), "Alice", None)
            .await
            .unwrap();
        let session_cookie = state
            .auth
            .create_session_cookie_for_user(&user.id)
            .await
            .unwrap();

        // 2. CLI starts RFC 8628 device flow
        let start_resp: serde_json::Value = http
            .post(format!("{base}/auth/device/code"))
            .json(&json!({ "client_name": "test-cli" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let device_code = start_resp["device_code"].as_str().unwrap().to_string();
        let user_code = start_resp["user_code"].as_str().unwrap().to_string();

        // 3. Before approval, polling returns authorization_pending
        let pending = http
            .post(format!("{base}/auth/device/token"))
            .json(&json!({ "device_code": device_code }))
            .send()
            .await
            .unwrap();
        assert_eq!(pending.status(), reqwest::StatusCode::BAD_REQUEST);

        // 4. User approves device flow in Web UI using OIDC session cookie
        let approve = http
            .post(format!("{base}/api/v1/auth/device/{user_code}/approve"))
            .header("Cookie", format!("ruckus_session={session_cookie}"))
            .send()
            .await
            .unwrap();
        assert!(approve.status().is_success());

        // 5. CLI polls again and gets Bearer token
        let token_resp: serde_json::Value = http
            .post(format!("{base}/auth/device/token"))
            .json(&json!({ "device_code": device_code }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let bearer = token_resp["access_token"].as_str().unwrap().to_string();
        assert!(bearer.starts_with("rks_"));

        // 6. Local agent connects outbound to /ws/agent with that Bearer token
        let mock = Arc::new(MockLlmProvider::new([
            MockResponse::text("Hello from remote ACP agent!"),
            MockResponse::text("Hello from remote A2A gateway!"),
        ]));
        let agent = Arc::new(Agent::simple(mock, Arc::new(ToolRegistry::new())));
        let agent_id = agent.config().agent_id.clone();
        let adapter = AcpAgentAdapter::new(agent.clone(), None, None);
        let a2a_handler = Arc::new(LocalAgentA2aHandler::new(agent, format!("{base}/a2a/{agent_id}/v1")));

        let cancel = CancellationToken::new();
        let uplink_cancel = cancel.clone();
        let uplink_cfg = UplinkConfig {
            server_ws_url: format!("ws://{addr}/ws/agent"),
            bearer_token: bearer.clone(),
            model: "mock-model".to_string(),
            reconnect_delay_secs: 5,
        };
        tokio::spawn(async move {
            let _ = connect_uplink(uplink_cfg, adapter, a2a_handler, uplink_cancel).await;
        });

        // Wait until agent registers online
        for _ in 0..40 {
            if state.hub.is_online(&agent_id) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(state.hub.is_online(&agent_id));

        // 7. Web client connects over WebSocket to /ws/client/{agent_id} using session cookie and sends ACP prompt
        let mut ws_req = format!("ws://{addr}/ws/client/{agent_id}")
            .into_client_request()
            .unwrap();
        ws_req.headers_mut().insert(
            "Cookie",
            format!("ruckus_session={session_cookie}").parse().unwrap(),
        );
        let (mut ws, _) = tokio_tungstenite::connect_async(ws_req).await.unwrap();

        ws.send(Message::Text(
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "session/new",
                "params": {}
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();

        let sess_msg = ws.next().await.unwrap().unwrap();
        let sess_val: serde_json::Value = serde_json::from_str(sess_msg.to_text().unwrap()).unwrap();
        let session_id = sess_val["result"]["sessionId"].as_str().unwrap().to_string();

        ws.send(Message::Text(
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "session/prompt",
                "params": {
                    "sessionId": session_id,
                    "prompt": [{ "type": "text", "text": "Say hi" }]
                }
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();

        let mut got_text = false;
        while let Some(Ok(Message::Text(txt))) = ws.next().await {
            let v: serde_json::Value = serde_json::from_str(&txt).unwrap();
            if v.pointer("/params/update/content/text").and_then(|x| x.as_str())
                == Some("Hello from remote ACP agent!")
            {
                got_text = true;
            }
            if v.get("id") == Some(&json!(2)) {
                break;
            }
        }
        assert!(got_text);

        // 8. External app invokes the agent through A2A JSON-RPC gateway using Bearer token
        let a2a_resp: serde_json::Value = http
            .post(format!("{base}/a2a/{agent_id}/v1"))
            .bearer_auth(&bearer)
            .json(&json!({
                "jsonrpc": "2.0",
                "id": "a2a-1",
                "method": "SendMessage",
                "params": {
                    "message": {
                        "role": "user",
                        "parts": [{ "kind": "text", "text": "Hello A2A" }]
                    }
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            a2a_resp["result"]["status"]["message"]["parts"][0]["text"],
            "Hello from remote A2A gateway!"
        );

        cancel.cancel();
    }
}
