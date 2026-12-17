use std::sync::Arc;

use axum::extract::ws::{Message as WsMessage, WebSocket};
use axum::extract::{Path, Query, State, WebSocketUpgrade};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use chrono::Utc;
use futures_util::{SinkExt, StreamExt};
use ruckus_a2a::{A2aMessage, JsonRpcRequest, JsonRpcResponse};
use ruckus_acp::UplinkFrame;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tower_http::cors::CorsLayer;
use tower_http::trace::TraceLayer;
use uuid::Uuid;

use crate::auth::{AuthService, extract_cookie, normalize_user_code, sha256_hex};
use crate::hub::AgentHub;
use crate::store::{AgentSessionRecord, ServerStore};

#[derive(Clone)]
pub struct AppState {
    pub auth: Arc<AuthService>,
    pub hub: Arc<AgentHub>,
    pub store: Arc<dyn ServerStore>,
}

pub fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        // OIDC + Session Cookie Auth
        .route("/auth/login", get(auth_login))
        .route("/auth/callback", get(auth_callback))
        .route("/auth/logout", post(auth_logout))
        .route("/auth/me", get(auth_me))
        // RFC 8628 Device Flow (CLI -> Server)
        .route("/auth/device/code", post(device_start))
        .route("/auth/device/token", post(device_token))
        .route("/api/v1/auth/device/{user_code}", get(device_inspect))
        .route("/api/v1/auth/device/{user_code}/approve", post(device_approve))
        .route("/api/v1/auth/device/{user_code}/deny", post(device_deny))
        // Personal Access Tokens (PATs)
        .route("/api/v1/tokens", get(list_tokens).post(create_token))
        .route("/api/v1/tokens/{id}", delete(revoke_token))
        // Agents & Sessions REST API
        .route("/api/v1/agents", get(list_agents))
        .route("/api/v1/agents/{agent_id}", get(get_agent))
        .route(
            "/api/v1/agents/{agent_id}/sessions",
            get(list_agent_sessions).post(create_agent_session),
        )
        .route("/api/v1/agents/{agent_id}/prompt", post(prompt_agent_rest))
        .route("/api/v1/sessions/{session_id}/events", get(list_session_events))
        .route("/api/v1/sessions/{session_id}/subagents", get(list_session_subagents))
        // WebSocket Endpoints (Agent uplink + Client ACP bridge)
        .route("/ws/agent", get(ws_agent_uplink))
        .route("/ws/client/{agent_id}", get(ws_client_acp))
        // A2A Gateway for external apps & peer agents
        .route(
            "/a2a/{agent_id}/.well-known/agent-card.json",
            get(a2a_agent_card),
        )
        .route("/a2a/{agent_id}/.well-known/agent.json", get(a2a_agent_card))
        .route("/a2a/{agent_id}/v1", post(a2a_invoke))
        .layer(TraceLayer::new_for_http())
        .layer(CorsLayer::permissive())
        .with_state(state)
}

async fn healthz() -> Json<Value> {
    Json(json!({ "ok": true, "service": "ruckus-server", "version": env!("CARGO_PKG_VERSION") }))
}

#[derive(Deserialize)]
struct LoginQuery {
    #[serde(default)]
    return_to: Option<String>,
    #[serde(default)]
    redirect: Option<String>,
}

async fn auth_login(
    State(state): State<AppState>,
    Query(q): Query<LoginQuery>,
) -> Response {
    let return_to = q
        .redirect
        .as_deref()
        .or(q.return_to.as_deref())
        .unwrap_or("/");
    if !state.auth.oidc_enabled() {
        return (
            StatusCode::NOT_IMPLEMENTED,
            Json(json!({ "error": "OIDC is not configured (set OIDC_ISSUER_URL and OIDC_CLIENT_ID)" })),
        )
            .into_response();
    }
    match state.auth.start_oidc_login(return_to).await {
        Ok(url) => Redirect::temporary(&url).into_response(),
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "error": format!("Failed to initiate OIDC login: {e}") })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
struct CallbackQuery {
    code: String,
    state: String,
}

async fn auth_callback(
    State(state): State<AppState>,
    Query(q): Query<CallbackQuery>,
) -> Response {
    match state.auth.finish_oidc_callback(&q.code, &q.state).await {
        Ok((cookie_token, return_to)) => {
            let cookie = state.auth.format_set_cookie(&cookie_token);
            let mut resp = Redirect::temporary(&return_to).into_response();
            if let Ok(val) = HeaderValue::from_str(&cookie) {
                resp.headers_mut().append(header::SET_COOKIE, val);
            }
            resp
        }
        Err(e) => (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": format!("OIDC callback failed: {e}") })),
        )
            .into_response(),
    }
}

async fn auth_logout(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(raw) = extract_cookie(&headers, &state.auth.config().session_cookie_name) {
        let _ = state
            .store
            .delete_auth_session_by_hash(&sha256_hex(&raw))
            .await;
    }
    let mut resp = Json(json!({ "ok": true })).into_response();
    if let Ok(val) = HeaderValue::from_str(&state.auth.format_clear_cookie()) {
        resp.headers_mut().append(header::SET_COOKIE, val);
    }
    resp
}

async fn auth_me(State(state): State<AppState>, headers: HeaderMap) -> Response {
    match state.auth.authenticate_headers(&headers).await {
        Ok(principal) => Json(json!({
            "authenticated": true,
            "oidc_enabled": state.auth.oidc_enabled(),
            "user": principal.user,
            "scopes": principal.scopes,
        }))
        .into_response(),
        Err(_) => (
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "authenticated": false,
                "oidc_enabled": state.auth.oidc_enabled(),
            })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
struct DeviceStartReq {
    #[serde(default = "default_client_name")]
    client_name: String,
    #[serde(default = "default_scopes")]
    scope: String,
}

fn default_client_name() -> String {
    "ruckus-cli".to_string()
}

fn default_scopes() -> String {
    "agent:connect api:read api:write a2a:invoke".to_string()
}

async fn device_start(
    State(state): State<AppState>,
    Json(req): Json<DeviceStartReq>,
) -> Response {
    match state.auth.start_device_flow(req.client_name, req.scope).await {
        Ok(resp) => Json(resp).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
struct DeviceTokenReq {
    device_code: String,
}

async fn device_token(
    State(state): State<AppState>,
    Json(req): Json<DeviceTokenReq>,
) -> Response {
    match state.auth.poll_device_token(&req.device_code).await {
        Ok(Ok(issued)) => Json(issued).into_response(),
        Ok(Err(oauth_err)) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": oauth_err })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn device_inspect(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(user_code): Path<String>,
) -> Response {
    if let Err(code) = state.auth.authenticate_headers(&headers).await {
        return code.into_response();
    }
    let normalized = normalize_user_code(&user_code);
    match state.store.get_device_code_by_user_code(&normalized).await {
        Ok(Some(rec)) => Json(json!({
            "user_code": rec.user_code,
            "client_name": rec.client_name,
            "scopes": rec.scopes,
            "status": rec.status,
            "expires_at": rec.expires_at,
        }))
        .into_response(),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn device_approve(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(user_code): Path<String>,
) -> Response {
    let principal = match state.auth.authenticate_headers(&headers).await {
        Ok(p) => p,
        Err(code) => return code.into_response(),
    };
    match state.auth.approve_device(&user_code, &principal.user).await {
        Ok(true) => Json(json!({ "approved": true })).into_response(),
        Ok(false) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Device code invalid, expired, or already handled" })),
        )
            .into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn device_deny(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(user_code): Path<String>,
) -> Response {
    if let Err(code) = state.auth.authenticate_headers(&headers).await {
        return code.into_response();
    }
    let normalized = normalize_user_code(&user_code);
    match state.store.deny_device_code(&normalized).await {
        Ok(true) => Json(json!({ "denied": true })).into_response(),
        Ok(false) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn list_tokens(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let principal = match state.auth.authenticate_headers(&headers).await {
        Ok(p) => p,
        Err(code) => return code.into_response(),
    };
    match state.store.list_api_tokens(&principal.user.id).await {
        Ok(tokens) => Json(json!({ "tokens": tokens })).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

#[derive(Deserialize)]
struct CreateTokenReq {
    name: String,
    #[serde(default = "default_scopes")]
    scopes: String,
    #[serde(default)]
    expires_in_days: Option<i64>,
}

async fn create_token(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<CreateTokenReq>,
) -> Response {
    let principal = match state.auth.authenticate_headers(&headers).await {
        Ok(p) => p,
        Err(code) => return code.into_response(),
    };
    match state
        .auth
        .mint_api_token(
            &principal.user.id,
            &req.name,
            &req.scopes,
            req.expires_in_days,
        )
        .await
    {
        Ok((plain, record)) => (
            StatusCode::CREATED,
            Json(json!({ "token": plain, "record": record })),
        )
            .into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn revoke_token(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let principal = match state.auth.authenticate_headers(&headers).await {
        Ok(p) => p,
        Err(code) => return code.into_response(),
    };
    match state.store.revoke_api_token(&principal.user.id, &id).await {
        Ok(true) => Json(json!({ "revoked": true })).into_response(),
        Ok(false) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn list_agents(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let principal = match state.auth.authenticate_headers(&headers).await {
        Ok(p) => p,
        Err(code) => return code.into_response(),
    };
    match state.store.list_agents(&principal.user.id).await {
        Ok(mut agents) => {
            for a in &mut agents {
                a.status = if state.hub.is_online(&a.id) {
                    "online".to_string()
                } else {
                    "offline".to_string()
                };
            }
            Json(json!({ "agents": agents })).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn get_agent(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(agent_id): Path<String>,
) -> Response {
    let principal = match state.auth.authenticate_headers(&headers).await {
        Ok(p) => p,
        Err(code) => return code.into_response(),
    };
    match state.store.get_agent(&agent_id).await {
        Ok(Some(mut a)) if a.owner_user_id == principal.user.id => {
            a.status = if state.hub.is_online(&a.id) {
                "online".to_string()
            } else {
                "offline".to_string()
            };
            Json(a).into_response()
        }
        Ok(_) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn list_agent_sessions(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(agent_id): Path<String>,
) -> Response {
    let principal = match state.auth.authenticate_headers(&headers).await {
        Ok(p) => p,
        Err(code) => return code.into_response(),
    };
    let Ok(Some(agent)) = state.store.get_agent(&agent_id).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if agent.owner_user_id != principal.user.id {
        return StatusCode::FORBIDDEN.into_response();
    }
    match state.store.list_agent_sessions(&agent_id).await {
        Ok(sessions) => Json(json!({ "sessions": sessions })).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

#[derive(Deserialize)]
struct CreateSessionReq {
    #[serde(default)]
    title: Option<String>,
}

async fn create_agent_session(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(agent_id): Path<String>,
    Json(req): Json<CreateSessionReq>,
) -> Response {
    let principal = match state.auth.authenticate_headers(&headers).await {
        Ok(p) => p,
        Err(code) => return code.into_response(),
    };
    let Ok(Some(agent)) = state.store.get_agent(&agent_id).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if agent.owner_user_id != principal.user.id {
        return StatusCode::FORBIDDEN.into_response();
    }
    let now = Utc::now();
    let rec = AgentSessionRecord {
        id: Uuid::new_v4().to_string(),
        agent_id,
        owner_user_id: principal.user.id,
        title: req.title,
        created_at: now,
        updated_at: now,
    };
    if let Err(e) = state.store.upsert_agent_session(&rec).await {
        return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response();
    }
    (StatusCode::CREATED, Json(rec)).into_response()
}

#[derive(Deserialize)]
struct RestPromptReq {
    prompt: String,
    #[serde(default)]
    session_id: Option<String>,
}

/// Convenience REST API endpoint for external apps to prompt a connected agent via its A2A bridge.
async fn prompt_agent_rest(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(agent_id): Path<String>,
    Json(req): Json<RestPromptReq>,
) -> Response {
    let principal = match state.auth.authenticate_headers(&headers).await {
        Ok(p) => p,
        Err(code) => return code.into_response(),
    };
    let Ok(Some(agent)) = state.store.get_agent(&agent_id).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if agent.owner_user_id != principal.user.id {
        return StatusCode::FORBIDDEN.into_response();
    }
    let rpc = JsonRpcRequest {
        jsonrpc: "2.0".to_string(),
        id: Value::String(Uuid::new_v4().to_string()),
        method: "SendMessage".to_string(),
        params: json!({
            "message": A2aMessage::user_text(req.prompt),
            "contextId": req.session_id,
        }),
    };
    match state
        .hub
        .send_a2a_request(&agent_id, serde_json::to_value(rpc).unwrap())
        .await
    {
        Ok(val) => Json(val).into_response(),
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn list_session_events(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(session_id): Path<String>,
) -> Response {
    if let Err(code) = state.auth.authenticate_headers(&headers).await {
        return code.into_response();
    }
    match state.store.list_session_events(&session_id).await {
        Ok(events) => Json(json!({ "events": events })).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn list_session_subagents(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(session_id): Path<String>,
) -> Response {
    if let Err(code) = state.auth.authenticate_headers(&headers).await {
        return code.into_response();
    }
    match state.store.list_subagent_edges(&session_id).await {
        Ok(edges) => Json(json!({ "subagents": edges })).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn a2a_agent_card(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(agent_id): Path<String>,
) -> Response {
    let principal = match state.auth.authenticate_headers(&headers).await {
        Ok(p) => p,
        Err(code) => return code.into_response(),
    };
    let Ok(Some(agent)) = state.store.get_agent(&agent_id).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if agent.owner_user_id != principal.user.id {
        return StatusCode::FORBIDDEN.into_response();
    }
    if let Some(mut card) = state.hub.get_agent_card(&agent_id) {
        let public_ep = format!(
            "{}/a2a/{agent_id}/v1",
            state.auth.config().public_base_url
        );
        card.url = Some(public_ep.clone());
        if let Some(iface) = card.supported_interfaces.first_mut() {
            iface.url = public_ep;
        }
        return Json(card).into_response();
    }
    Json(agent.agent_card).into_response()
}

async fn a2a_invoke(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(agent_id): Path<String>,
    Json(req): Json<JsonRpcRequest>,
) -> Response {
    let principal = match state.auth.authenticate_headers(&headers).await {
        Ok(p) => p,
        Err(code) => return code.into_response(),
    };
    let Ok(Some(agent)) = state.store.get_agent(&agent_id).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if agent.owner_user_id != principal.user.id {
        return StatusCode::FORBIDDEN.into_response();
    }
    let req_id = req.id.clone();
    match state
        .hub
        .send_a2a_request(&agent_id, serde_json::to_value(req).unwrap())
        .await
    {
        Ok(val) => Json(val).into_response(),
        Err(e) => Json(JsonRpcResponse::err(req_id, -32000, e.to_string())).into_response(),
    }
}

async fn ws_agent_uplink(
    State(state): State<AppState>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    let principal = match state.auth.authenticate_headers(&headers).await {
        Ok(p) => p,
        Err(code) => return code.into_response(),
    };
    ws.on_upgrade(move |socket| handle_agent_ws(socket, state, principal.user.id))
}

async fn handle_agent_ws(socket: WebSocket, state: AppState, owner_user_id: String) {
    let (mut ws_sink, mut ws_source) = socket.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<UplinkFrame>();

    let writer = tokio::spawn(async move {
        while let Some(frame) = rx.recv().await {
            if let Ok(text) = serde_json::to_string(&frame)
                && ws_sink.send(WsMessage::Text(text.into())).await.is_err()
            {
                break;
            }
        }
    });

    let mut registered_agent_id: Option<String> = None;

    while let Some(Ok(msg)) = ws_source.next().await {
        let WsMessage::Text(text) = msg else {
            if matches!(msg, WsMessage::Close(_)) {
                break;
            }
            continue;
        };

        match serde_json::from_str::<UplinkFrame>(&text) {
            Ok(UplinkFrame::Register {
                agent_id,
                name,
                workspace,
                model,
                agent_card,
            }) => {
                if let Err(e) = state
                    .hub
                    .register_agent(
                        owner_user_id.clone(),
                        agent_id.clone(),
                        name,
                        workspace,
                        model,
                        agent_card,
                        tx.clone(),
                    )
                    .await
                {
                    let _ = tx.send(UplinkFrame::Error {
                        message: e.to_string(),
                    });
                    break;
                }
                registered_agent_id = Some(agent_id.clone());
                let _ = tx.send(UplinkFrame::Registered {
                    agent_id,
                    server_version: env!("CARGO_PKG_VERSION").to_string(),
                });
            }
            Ok(UplinkFrame::Heartbeat) => {
                let _ = tx.send(UplinkFrame::HeartbeatAck);
            }
            Ok(UplinkFrame::AcpToClient { client_id, payload }) => {
                if let Some(aid) = &registered_agent_id {
                    state
                        .hub
                        .handle_acp_from_agent(aid, &client_id, payload)
                        .await;
                }
            }
            Ok(UplinkFrame::A2aResponse {
                request_id,
                payload,
            }) => {
                state.hub.resolve_a2a_response(&request_id, payload);
            }
            _ => {}
        }
    }

    if let Some(aid) = registered_agent_id {
        state.hub.unregister_agent(&aid).await;
    }
    drop(tx);
    writer.abort();
}

async fn ws_client_acp(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(agent_id): Path<String>,
    ws: WebSocketUpgrade,
) -> Response {
    let principal = match state.auth.authenticate_headers(&headers).await {
        Ok(p) => p,
        Err(code) => return code.into_response(),
    };
    let Ok(Some(agent)) = state.store.get_agent(&agent_id).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if agent.owner_user_id != principal.user.id {
        return StatusCode::FORBIDDEN.into_response();
    }
    ws.on_upgrade(move |socket| handle_client_ws(socket, state, agent_id, principal.user.id))
}

async fn handle_client_ws(
    socket: WebSocket,
    state: AppState,
    agent_id: String,
    owner_user_id: String,
) {
    let (mut ws_sink, mut ws_source) = socket.split();
    let client_id = Uuid::new_v4().to_string();
    let (tx, mut rx) = mpsc::unbounded_channel::<Value>();
    state.hub.attach_client(client_id.clone(), tx);

    let writer = tokio::spawn(async move {
        while let Some(val) = rx.recv().await {
            if let Ok(text) = serde_json::to_string(&val)
                && ws_sink.send(WsMessage::Text(text.into())).await.is_err()
            {
                break;
            }
        }
    });

    while let Some(Ok(msg)) = ws_source.next().await {
        let WsMessage::Text(text) = msg else {
            if matches!(msg, WsMessage::Close(_)) {
                break;
            }
            continue;
        };
        if let Ok(val) = serde_json::from_str::<Value>(&text) {
            // Track new sessions initiated from ACP clients
            if val.get("method").and_then(|v| v.as_str()) == Some("session/prompt")
                && let Some(sid) = val.pointer("/params/sessionId").and_then(|v| v.as_str())
            {
                let title = val
                    .pointer("/params/prompt/0/text")
                    .or_else(|| val.pointer("/params/text"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.chars().take(60).collect::<String>());
                let now = Utc::now();
                let _ = state
                    .store
                    .upsert_agent_session(&AgentSessionRecord {
                        id: sid.to_string(),
                        agent_id: agent_id.clone(),
                        owner_user_id: owner_user_id.clone(),
                        title,
                        created_at: now,
                        updated_at: now,
                    })
                    .await;
            }

            if let Err(e) = state
                .hub
                .send_acp_to_agent(&agent_id, client_id.clone(), val)
            {
                let err = json!({
                    "jsonrpc": "2.0",
                    "id": null,
                    "error": { "code": -32002, "message": e.to_string() }
                });
                let _ = state.hub.handle_acp_from_agent(&agent_id, &client_id, err).await;
            }
        }
    }

    state.hub.detach_client(&client_id);
    writer.abort();
}
