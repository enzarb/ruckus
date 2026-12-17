use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::http::{HeaderMap, StatusCode};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{Duration as ChronoDuration, Utc};
use jsonwebtoken::jwk::JwkSet;
use jsonwebtoken::{DecodingKey, Validation, decode, decode_header};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::RwLock;
use uuid::Uuid;

use crate::config::{OidcConfig, ServerConfig};
use crate::store::{
    ApiTokenRecord, AuthSessionRecord, DeviceCodeRecord, OidcStateRecord, ServerStore, UserRecord,
};

#[derive(Debug, Clone)]
pub struct AuthPrincipal {
    pub user: UserRecord,
    pub method: AuthMethod,
    pub scopes: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthMethod {
    SessionCookie,
    ApiToken,
    OidcJwt,
    DevBypass,
}

#[derive(Debug, Clone, Deserialize)]
pub struct OidcDiscovery {
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub jwks_uri: String,
    #[serde(default)]
    pub userinfo_endpoint: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct OidcTokenResponse {
    pub access_token: String,
    #[serde(default)]
    pub id_token: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct OidcClaims {
    pub sub: String,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub preferred_username: Option<String>,
    #[serde(default)]
    pub picture: Option<String>,
    #[serde(default)]
    pub nonce: Option<String>,
}

struct CachedOidc {
    discovery: OidcDiscovery,
    jwks: JwkSet,
    fetched_at: Instant,
}

pub struct AuthService {
    config: ServerConfig,
    store: Arc<dyn ServerStore>,
    http: reqwest::Client,
    oidc_cache: RwLock<Option<CachedOidc>>,
}

impl AuthService {
    pub fn new(config: ServerConfig, store: Arc<dyn ServerStore>) -> Self {
        Self {
            config,
            store,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(15))
                .build()
                .expect("reqwest client"),
            oidc_cache: RwLock::new(None),
        }
    }

    pub fn config(&self) -> &ServerConfig {
        &self.config
    }

    pub fn store(&self) -> &Arc<dyn ServerStore> {
        &self.store
    }

    pub fn oidc_enabled(&self) -> bool {
        self.config.oidc.is_some()
    }

    pub async fn oidc_metadata(&self) -> anyhow::Result<(OidcConfig, OidcDiscovery, JwkSet)> {
        let cfg = self
            .config
            .oidc
            .clone()
            .ok_or_else(|| anyhow::anyhow!("OIDC is not configured"))?;

        {
            let guard = self.oidc_cache.read().await;
            if let Some(cached) = guard.as_ref()
                && cached.fetched_at.elapsed() < Duration::from_secs(300)
            {
                return Ok((cfg, cached.discovery.clone(), cached.jwks.clone()));
            }
        }

        let disc_url = cfg.discovery_url.clone().unwrap_or_else(|| {
            let base = cfg.internal_url.as_deref().unwrap_or(&cfg.issuer_url);
            format!("{base}/.well-known/openid-configuration")
        });
        let mut discovery: OidcDiscovery = self
            .http
            .get(&disc_url)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;

        if let Some(jwks_override) = &cfg.jwks_uri {
            discovery.jwks_uri = jwks_override.clone();
        } else if let Some(internal) = &cfg.internal_url
            && let Some(suffix) = discovery.jwks_uri.strip_prefix(&cfg.issuer_url)
        {
            discovery.jwks_uri = format!("{internal}{suffix}");
        }

        if let Some(token_override) = &cfg.token_endpoint {
            discovery.token_endpoint = token_override.clone();
        } else if let Some(internal) = &cfg.internal_url
            && let Some(suffix) = discovery.token_endpoint.strip_prefix(&cfg.issuer_url)
        {
            discovery.token_endpoint = format!("{internal}{suffix}");
        }

        let jwks: JwkSet = self
            .http
            .get(&discovery.jwks_uri)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;

        let mut guard = self.oidc_cache.write().await;
        *guard = Some(CachedOidc {
            discovery: discovery.clone(),
            jwks: jwks.clone(),
            fetched_at: Instant::now(),
        });
        Ok((cfg, discovery, jwks))
    }

    pub async fn start_oidc_login(&self, return_to: &str) -> anyhow::Result<String> {
        let (cfg, disc, _) = self.oidc_metadata().await?;
        let state = random_token(24);
        let nonce = random_token(24);
        let pkce_verifier = random_token(32);
        let pkce_challenge = pkce_s256(&pkce_verifier);

        let safe_return = if return_to.starts_with('/') && !return_to.starts_with("//") {
            return_to.to_string()
        } else {
            "/".to_string()
        };

        self.store
            .save_oidc_state(&OidcStateRecord {
                state: state.clone(),
                nonce: nonce.clone(),
                pkce_verifier,
                return_to: safe_return,
                expires_at: Utc::now() + ChronoDuration::minutes(10),
            })
            .await?;

        let mut auth_url = url::Url::parse(&disc.authorization_endpoint)?;
        auth_url
            .query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", &cfg.client_id)
            .append_pair("redirect_uri", &cfg.redirect_uri)
            .append_pair("scope", &cfg.scopes)
            .append_pair("state", &state)
            .append_pair("nonce", &nonce)
            .append_pair("code_challenge", &pkce_challenge)
            .append_pair("code_challenge_method", "S256");

        Ok(auth_url.to_string())
    }

    pub async fn finish_oidc_callback(
        &self,
        code: &str,
        state: &str,
    ) -> anyhow::Result<(String, String)> {
        let saved = self
            .store
            .take_oidc_state(state)
            .await?
            .ok_or_else(|| anyhow::anyhow!("Invalid or expired OIDC state"))?;

        let (cfg, disc, jwks) = self.oidc_metadata().await?;
        let mut form = vec![
            ("grant_type", "authorization_code".to_string()),
            ("code", code.to_string()),
            ("redirect_uri", cfg.redirect_uri.clone()),
            ("client_id", cfg.client_id.clone()),
            ("code_verifier", saved.pkce_verifier),
        ];
        if let Some(secret) = &cfg.client_secret {
            form.push(("client_secret", secret.clone()));
        }

        let resp = self
            .http
            .post(&disc.token_endpoint)
            .form(&form)
            .send()
            .await?;
        if !resp.status().is_success() {
            let body = resp.text().await.unwrap_or_default();
            anyhow::bail!("OIDC token exchange failed: {body}");
        }
        let tokens: OidcTokenResponse = resp.json().await?;
        let id_token = tokens
            .id_token
            .ok_or_else(|| anyhow::anyhow!("OIDC provider did not return id_token"))?;

        let claims = verify_jwt_with_jwks(&id_token, &jwks, &disc.issuer, Some(&cfg.client_id))?;
        if claims.nonce.as_deref() != Some(saved.nonce.as_str()) {
            anyhow::bail!("OIDC nonce mismatch");
        }

        let display_name = claims
            .name
            .or(claims.preferred_username)
            .or_else(|| claims.email.clone())
            .unwrap_or_else(|| claims.sub.clone());

        let user = self
            .store
            .upsert_user(
                &claims.sub,
                claims.email.as_deref(),
                &display_name,
                claims.picture.as_deref(),
            )
            .await?;
        let cookie_val = self.create_session_cookie_for_user(&user.id).await?;
        Ok((cookie_val, saved.return_to))
    }

    pub async fn create_session_cookie_for_user(&self, user_id: &str) -> anyhow::Result<String> {
        let raw = random_token(32);
        let hash = sha256_hex(&raw);
        let now = Utc::now();
        self.store
            .create_auth_session(&AuthSessionRecord {
                id: Uuid::new_v4().to_string(),
                user_id: user_id.to_string(),
                token_hash: hash,
                expires_at: now + ChronoDuration::seconds(self.config.session_ttl_secs),
                created_at: now,
            })
            .await?;
        Ok(raw)
    }

    pub fn format_set_cookie(&self, raw_token: &str) -> String {
        let secure = if self.config.session_cookie_secure {
            "; Secure"
        } else {
            ""
        };
        format!(
            "{}={}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}{}",
            self.config.session_cookie_name, raw_token, self.config.session_ttl_secs, secure
        )
    }

    pub fn format_clear_cookie(&self) -> String {
        format!(
            "{}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0",
            self.config.session_cookie_name
        )
    }

    pub async fn mint_api_token(
        &self,
        user_id: &str,
        name: &str,
        scopes: &str,
        expires_in_days: Option<i64>,
    ) -> anyhow::Result<(String, ApiTokenRecord)> {
        let raw = format!("rks_{}", random_token(32));
        let prefix: String = raw.chars().take(12).collect();
        let hash = sha256_hex(&raw);
        let now = Utc::now();
        let rec = ApiTokenRecord {
            id: Uuid::new_v4().to_string(),
            user_id: user_id.to_string(),
            name: name.to_string(),
            token_prefix: prefix,
            token_hash: hash,
            scopes: scopes.to_string(),
            last_used_at: None,
            expires_at: expires_in_days.map(|d| now + ChronoDuration::days(d)),
            revoked_at: None,
            created_at: now,
        };
        self.store.create_api_token(&rec).await?;
        Ok((raw, rec))
    }

    pub async fn start_device_flow(
        &self,
        client_name: String,
        scopes: String,
    ) -> anyhow::Result<DeviceAuthStartResponse> {
        let device_code = random_token(32);
        let user_code = generate_user_code();
        let now = Utc::now();
        let ttl = self.config.device_code_ttl_secs;
        let rec = DeviceCodeRecord {
            device_code_hash: sha256_hex(&device_code),
            user_code: user_code.clone(),
            client_name,
            scopes,
            status: "pending".to_string(),
            user_id: None,
            issued_token_plain: None,
            interval_secs: 5,
            expires_at: now + ChronoDuration::seconds(ttl),
            created_at: now,
        };
        self.store.create_device_code(&rec).await?;

        let verification_uri = format!("{}/device", self.config.public_base_url);
        let verification_uri_complete = format!("{verification_uri}?user_code={user_code}");

        Ok(DeviceAuthStartResponse {
            device_code,
            user_code,
            verification_uri,
            verification_uri_complete,
            expires_in: ttl,
            interval: 5,
        })
    }

    pub async fn poll_device_token(
        &self,
        device_code: &str,
    ) -> anyhow::Result<std::result::Result<DeviceTokenIssued, &'static str>> {
        let hash = sha256_hex(device_code);
        let Some(rec) = self.store.get_device_code_by_hash(&hash).await? else {
            return Ok(Err("expired_token"));
        };
        if rec.expires_at <= Utc::now() {
            return Ok(Err("expired_token"));
        }
        match rec.status.as_str() {
            "pending" => Ok(Err("authorization_pending")),
            "denied" => Ok(Err("access_denied")),
            "consumed" => Ok(Err("expired_token")),
            "approved" => {
                let token = rec
                    .issued_token_plain
                    .ok_or_else(|| anyhow::anyhow!("approved device code missing token"))?;
                self.store.consume_device_code(&hash).await?;
                Ok(Ok(DeviceTokenIssued {
                    access_token: token,
                    token_type: "Bearer".to_string(),
                    scope: rec.scopes,
                }))
            }
            _ => Ok(Err("expired_token")),
        }
    }

    pub async fn approve_device(
        &self,
        user_code: &str,
        user: &UserRecord,
    ) -> anyhow::Result<bool> {
        let normalized = normalize_user_code(user_code);
        let Some(rec) = self.store.get_device_code_by_user_code(&normalized).await? else {
            return Ok(false);
        };
        if rec.status != "pending" || rec.expires_at <= Utc::now() {
            return Ok(false);
        }
        let label = format!("CLI ({})", rec.client_name);
        let (plain, _) = self
            .mint_api_token(&user.id, &label, &rec.scopes, Some(90))
            .await?;
        self.store
            .approve_device_code(&normalized, &user.id, &plain)
            .await
    }

    pub async fn authenticate_headers(
        &self,
        headers: &HeaderMap,
    ) -> std::result::Result<AuthPrincipal, StatusCode> {
        // 1. Check Authorization: Bearer <token>
        if let Some(auth_hdr) = headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            && let Some(bearer) = auth_hdr.strip_prefix("Bearer ").map(str::trim)
            && !bearer.is_empty()
        {
            if bearer.starts_with("rks_") {
                let hash = sha256_hex(bearer);
                if let Ok(Some((tok, user))) = self.store.lookup_api_token(&hash).await {
                    return Ok(AuthPrincipal {
                        user,
                        method: AuthMethod::ApiToken,
                        scopes: tok.scopes.split_whitespace().map(str::to_string).collect(),
                    });
                }
                return Err(StatusCode::UNAUTHORIZED);
            }

            // Otherwise treat Bearer token as an OIDC JWT and verify via IdP JWKS
            if let Ok((cfg, disc, jwks)) = self.oidc_metadata().await
                && let Ok(claims) = verify_jwt_with_jwks(
                    bearer,
                    &jwks,
                    &disc.issuer,
                    cfg.audience.as_deref().or(Some(cfg.client_id.as_str())),
                )
            {
                let name = claims
                    .name
                    .or(claims.preferred_username)
                    .or_else(|| claims.email.clone())
                    .unwrap_or_else(|| claims.sub.clone());
                if let Ok(user) = self
                    .store
                    .upsert_user(
                        &claims.sub,
                        claims.email.as_deref(),
                        &name,
                        claims.picture.as_deref(),
                    )
                    .await
                {
                    return Ok(AuthPrincipal {
                        user,
                        method: AuthMethod::OidcJwt,
                        scopes: vec![
                            "agent:connect".to_string(),
                            "api:read".to_string(),
                            "api:write".to_string(),
                            "a2a:invoke".to_string(),
                        ],
                    });
                }
            }
            return Err(StatusCode::UNAUTHORIZED);
        }

        // 2. Check HttpOnly session cookie
        if let Some(raw_cookie) = extract_cookie(headers, &self.config.session_cookie_name) {
            let hash = sha256_hex(&raw_cookie);
            if let Ok(Some(user)) = self.store.get_user_by_session_hash(&hash).await {
                return Ok(AuthPrincipal {
                    user,
                    method: AuthMethod::SessionCookie,
                    scopes: vec![
                        "agent:connect".to_string(),
                        "api:read".to_string(),
                        "api:write".to_string(),
                        "a2a:invoke".to_string(),
                    ],
                });
            }
        }

        // 3. Explicit dev-only fallback (disabled by default)
        if self.config.allow_insecure_dev_auth
            && let Ok(user) = self
                .store
                .upsert_user(
                    "dev-local-user",
                    Some("dev@localhost"),
                    "Local Developer",
                    None,
                )
                .await
        {
            return Ok(AuthPrincipal {
                user,
                method: AuthMethod::DevBypass,
                scopes: vec![
                    "agent:connect".to_string(),
                    "api:read".to_string(),
                    "api:write".to_string(),
                    "a2a:invoke".to_string(),
                ],
            });
        }

        Err(StatusCode::UNAUTHORIZED)
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DeviceAuthStartResponse {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub verification_uri_complete: String,
    pub expires_in: i64,
    pub interval: i32,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DeviceTokenIssued {
    pub access_token: String,
    pub token_type: String,
    pub scope: String,
}

pub fn sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    hex::encode(hasher.finalize())
}

pub fn random_token(num_bytes: usize) -> String {
    let mut bytes = vec![0u8; num_bytes];
    rand::rng().fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

fn pkce_s256(verifier: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(verifier.as_bytes());
    URL_SAFE_NO_PAD.encode(hasher.finalize())
}

fn generate_user_code() -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let mut raw = [0u8; 8];
    rand::rng().fill_bytes(&mut raw);
    let chars: Vec<char> = raw
        .iter()
        .map(|b| ALPHABET[(*b as usize) % ALPHABET.len()] as char)
        .collect();
    format!(
        "{}-{}",
        chars[..4].iter().collect::<String>(),
        chars[4..].iter().collect::<String>()
    )
}

pub fn normalize_user_code(input: &str) -> String {
    let cleaned: String = input
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if cleaned.len() == 8 {
        format!("{}-{}", &cleaned[..4], &cleaned[4..])
    } else {
        input.trim().to_ascii_uppercase()
    }
}

pub fn extract_cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    let cookie_hdr = headers.get(axum::http::header::COOKIE)?.to_str().ok()?;
    for part in cookie_hdr.split(';') {
        let trimmed = part.trim();
        if let Some((k, v)) = trimmed.split_once('=')
            && k.trim() == name
        {
            return Some(v.trim().to_string());
        }
    }
    None
}

fn verify_jwt_with_jwks(
    token: &str,
    jwks: &JwkSet,
    expected_issuer: &str,
    expected_audience: Option<&str>,
) -> anyhow::Result<OidcClaims> {
    let header = decode_header(token)?;
    let jwk = match &header.kid {
        Some(kid) => jwks
            .find(kid)
            .ok_or_else(|| anyhow::anyhow!("JWK kid '{kid}' not found"))?,
        None => jwks
            .keys
            .first()
            .ok_or_else(|| anyhow::anyhow!("JWKS contains no keys"))?,
    };
    let decoding_key = DecodingKey::from_jwk(jwk)?;
    let mut validation = Validation::new(header.alg);
    validation.set_issuer(&[expected_issuer]);
    if let Some(aud) = expected_audience {
        validation.set_audience(&[aud]);
    } else {
        validation.validate_aud = false;
    }
    let data = decode::<OidcClaims>(token, &decoding_key, &validation)?;
    Ok(data.claims)
}
