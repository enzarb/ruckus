use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use ruckus_a2a::server::dispatch_a2a_jsonrpc;
use ruckus_a2a::{A2aTaskHandler, JsonRpcRequest};
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_util::sync::CancellationToken;

use crate::adapter::AcpAgentAdapter;
use crate::protocol::UplinkFrame;

#[derive(Debug, Clone)]
pub struct UplinkConfig {
    pub server_ws_url: String,
    pub bearer_token: String,
    pub model: String,
    pub reconnect_delay_secs: u64,
}

/// Maintain an outbound authenticated WebSocket connection from a local/remote agent
/// to `ruckus-server` (`/ws/agent`), multiplexing ACP client sessions and A2A requests.
pub async fn connect_uplink(
    config: UplinkConfig,
    adapter: Arc<AcpAgentAdapter>,
    a2a_handler: Arc<dyn A2aTaskHandler>,
    cancel: CancellationToken,
) -> ruckus_core::Result<()> {
    let mut delay = Duration::from_secs(1);
    let max_delay = Duration::from_secs(config.reconnect_delay_secs.max(5));

    loop {
        if cancel.is_cancelled() {
            return Ok(());
        }

        match run_once(&config, adapter.clone(), a2a_handler.clone(), cancel.clone()).await {
            Ok(()) => return Ok(()),
            Err(e) => {
                tracing::warn!("Uplink disconnected ({e}); reconnecting in {delay:?}");
                tokio::select! {
                    _ = cancel.cancelled() => return Ok(()),
                    _ = tokio::time::sleep(delay) => {}
                }
                delay = (delay * 2).min(max_delay);
            }
        }
    }
}

async fn run_once(
    config: &UplinkConfig,
    adapter: Arc<AcpAgentAdapter>,
    a2a_handler: Arc<dyn A2aTaskHandler>,
    cancel: CancellationToken,
) -> std::result::Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut req = config.server_ws_url.as_str().into_client_request()?;
    if !config.bearer_token.is_empty() {
        req.headers_mut().insert(
            "Authorization",
            format!("Bearer {}", config.bearer_token).parse()?,
        );
    }

    let (ws_stream, _) = tokio_tungstenite::connect_async(req).await?;
    let (mut ws_sink, mut ws_source) = ws_stream.split();
    let (frame_tx, mut frame_rx) = mpsc::unbounded_channel::<UplinkFrame>();

    let agent_cfg = adapter.agent().config();
    let register = UplinkFrame::Register {
        agent_id: agent_cfg.agent_id.clone(),
        name: agent_cfg.name.clone(),
        workspace: agent_cfg.workspace_root.display().to_string(),
        model: config.model.clone(),
        agent_card: a2a_handler.agent_card(),
    };
    let _ = frame_tx.send(register);

    let hb_tx = frame_tx.clone();
    let hb_cancel = cancel.clone();
    let hb_task = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(20));
        loop {
            tokio::select! {
                _ = hb_cancel.cancelled() => break,
                _ = interval.tick() => {
                    if hb_tx.send(UplinkFrame::Heartbeat).is_err() {
                        break;
                    }
                }
            }
        }
    });

    let write_task = tokio::spawn(async move {
        while let Some(frame) = frame_rx.recv().await {
            if let Ok(text) = serde_json::to_string(&frame)
                && ws_sink.send(Message::Text(text.into())).await.is_err()
            {
                break;
            }
        }
    });

    let read_res: std::result::Result<(), Box<dyn std::error::Error + Send + Sync>> = loop {
        tokio::select! {
            _ = cancel.cancelled() => break Ok(()),
            msg = ws_source.next() => {
                match msg {
                    Some(Ok(Message::Text(text))) => {
                        match serde_json::from_str::<UplinkFrame>(&text) {
                            Ok(UplinkFrame::AcpFromClient { client_id, payload }) => {
                                let (acp_out_tx, mut acp_out_rx) = mpsc::unbounded_channel::<Value>();
                                let uplink_tx = frame_tx.clone();
                                let cid = client_id.clone();
                                tokio::spawn(async move {
                                    while let Some(val) = acp_out_rx.recv().await {
                                        if uplink_tx
                                            .send(UplinkFrame::AcpToClient {
                                                client_id: cid.clone(),
                                                payload: val,
                                            })
                                            .is_err()
                                        {
                                            break;
                                        }
                                    }
                                });
                                adapter.handle_message(payload, acp_out_tx).await;
                            }
                            Ok(UplinkFrame::A2aRequest { request_id, payload }) => {
                                let handler = a2a_handler.clone();
                                let uplink_tx = frame_tx.clone();
                                tokio::spawn(async move {
                                    let response_val = match serde_json::from_value::<JsonRpcRequest>(payload) {
                                        Ok(rpc_req) => {
                                            let resp = dispatch_a2a_jsonrpc(&handler, rpc_req).await;
                                            serde_json::to_value(resp).unwrap()
                                        }
                                        Err(e) => {
                                            serde_json::to_value(ruckus_a2a::JsonRpcResponse::err(
                                                Value::Null,
                                                -32700,
                                                format!("Invalid A2A JSON-RPC: {e}"),
                                            ))
                                            .unwrap()
                                        }
                                    };
                                    let _ = uplink_tx.send(UplinkFrame::A2aResponse {
                                        request_id,
                                        payload: response_val,
                                    });
                                });
                            }
                            Ok(UplinkFrame::Registered { agent_id, server_version }) => {
                                tracing::info!(%agent_id, %server_version, "Connected to ruckus-server uplink");
                            }
                            Ok(UplinkFrame::Heartbeat) => {
                                let _ = frame_tx.send(UplinkFrame::HeartbeatAck);
                            }
                            Ok(UplinkFrame::HeartbeatAck) => {}
                            Ok(UplinkFrame::Error { message }) => {
                                tracing::error!("Server uplink error: {message}");
                            }
                            Ok(_) => {}
                            Err(e) => {
                                tracing::warn!("Malformed uplink frame: {e}");
                            }
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => {
                        break Err("WebSocket closed by server".into());
                    }
                    Some(Err(e)) => break Err(Box::new(e)),
                    _ => {}
                }
            }
        }
    };

    hb_task.abort();
    drop(frame_tx);
    write_task.abort();
    read_res
}
