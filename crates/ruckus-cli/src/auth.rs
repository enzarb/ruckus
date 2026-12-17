use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::paths;

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct CredentialsFile {
    pub servers: HashMap<String, ServerCredential>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerCredential {
    pub server_url: String,
    pub access_token: String,
}

fn creds_path() -> anyhow::Result<PathBuf> {
    let base = paths::config_dir()
        .ok_or_else(|| anyhow::anyhow!("Could not determine user config directory"))?;
    Ok(base.join("credentials.json"))
}

/// Whether a token for any ruckus-server is saved.
pub fn has_any_token() -> bool {
    creds_path()
        .ok()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|raw| serde_json::from_str::<CredentialsFile>(&raw).ok())
        .is_some_and(|file| !file.servers.is_empty())
}

pub fn load_token(server_url: &str) -> Option<String> {
    let normalized = server_url.trim_end_matches('/');
    let path = creds_path().ok()?;
    let raw = std::fs::read_to_string(path).ok()?;
    let file: CredentialsFile = serde_json::from_str(&raw).ok()?;
    file.servers
        .get(normalized)
        .map(|c| c.access_token.clone())
}

pub fn save_token(server_url: &str, token: &str) -> anyhow::Result<PathBuf> {
    let normalized = server_url.trim_end_matches('/').to_string();
    let path = creds_path()?;
    let _lock = paths::lock_for(&path)?;
    let mut file: CredentialsFile = std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    file.servers.insert(
        normalized.clone(),
        ServerCredential {
            server_url: normalized,
            access_token: token.to_string(),
        },
    );
    let json = serde_json::to_string_pretty(&file)?;
    paths::write_atomic(&path, json.as_bytes(), true)?;
    Ok(path)
}

#[derive(Debug, Deserialize)]
struct DeviceStartResp {
    device_code: String,
    user_code: String,
    verification_uri: String,
    verification_uri_complete: String,
    expires_in: u64,
    interval: u64,
}

#[derive(Debug, Deserialize)]
struct DeviceTokenSuccess {
    access_token: String,
}

#[derive(Debug, Deserialize)]
struct DeviceTokenError {
    error: String,
}

/// Interactive RFC 8628 device authorization flow against `ruckus-server`.
pub async fn run_device_login(server_url: &str, client_name: &str) -> anyhow::Result<String> {
    let base = server_url.trim_end_matches('/');
    let http = reqwest::Client::new();

    let start: DeviceStartResp = http
        .post(format!("{base}/auth/device/code"))
        .json(&json!({ "client_name": client_name }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;

    eprintln!("\n=== Ruckus Device Authentication ===");
    eprintln!("1. Open this URL in your browser:");
    eprintln!("   {}", start.verification_uri_complete);
    eprintln!("   (or visit {} and enter code: {})", start.verification_uri, start.user_code);
    eprintln!("2. Sign in via OIDC and approve this CLI session.");
    eprintln!("Waiting for approval (expires in {}s)...\n", start.expires_in);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(start.expires_in);
    let poll_interval = Duration::from_secs(start.interval.max(2));

    while tokio::time::Instant::now() < deadline {
        tokio::time::sleep(poll_interval).await;
        let resp = http
            .post(format!("{base}/auth/device/token"))
            .json(&json!({ "device_code": start.device_code }))
            .send()
            .await?;

        if resp.status().is_success() {
            let tok: DeviceTokenSuccess = resp.json().await?;
            let saved = save_token(base, &tok.access_token)?;
            eprintln!("Authenticated! Credentials saved to {}", saved.display());
            return Ok(tok.access_token);
        }

        let err_body: DeviceTokenError = resp.json().await.unwrap_or(DeviceTokenError {
            error: "unknown_error".to_string(),
        });
        match err_body.error.as_str() {
            "authorization_pending" | "slow_down" => continue,
            "access_denied" => anyhow::bail!("Device authorization was denied by user"),
            "expired_token" => anyhow::bail!("Device code expired; please run `ruckus login` again"),
            other => anyhow::bail!("Device authentication failed: {other}"),
        }
    }

    anyhow::bail!("Timed out waiting for device approval")
}
