use std::net::SocketAddr;

#[derive(Debug, Clone)]
pub struct OidcConfig {
    pub issuer_url: String,
    pub internal_url: Option<String>,
    pub discovery_url: Option<String>,
    pub jwks_uri: Option<String>,
    pub token_endpoint: Option<String>,
    pub client_id: String,
    pub client_secret: Option<String>,
    pub redirect_uri: String,
    pub scopes: String,
    pub audience: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub listen_addr: SocketAddr,
    pub public_base_url: String,
    pub database_url: Option<String>,
    pub oidc: Option<OidcConfig>,
    pub session_cookie_name: String,
    pub session_cookie_secure: bool,
    pub session_ttl_secs: i64,
    pub device_code_ttl_secs: i64,
    pub allow_insecure_dev_auth: bool,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            listen_addr: "0.0.0.0:8080".parse().unwrap(),
            public_base_url: "http://localhost:5173".to_string(),
            database_url: None,
            oidc: None,
            session_cookie_name: "ruckus_session".to_string(),
            session_cookie_secure: false,
            session_ttl_secs: 7 * 24 * 3600,
            device_code_ttl_secs: 600,
            allow_insecure_dev_auth: false,
        }
    }
}

impl ServerConfig {
    pub fn from_env() -> anyhow::Result<Self> {
        let listen_addr: SocketAddr = std::env::var("LISTEN_ADDR")
            .unwrap_or_else(|_| "0.0.0.0:8080".to_string())
            .parse()?;
        let public_base_url = std::env::var("PUBLIC_BASE_URL")
            .unwrap_or_else(|_| "http://localhost:5173".to_string())
            .trim_end_matches('/')
            .to_string();

        // Support either DATABASE_URL or PGOP standard PG* secret env vars.
        let database_url = std::env::var("DATABASE_URL").ok().filter(|s| !s.is_empty()).or_else(
            || {
                let host = std::env::var("PGHOST").ok()?;
                let user = std::env::var("PGUSER").ok()?;
                let pass = std::env::var("PGPASSWORD").unwrap_or_default();
                let db = std::env::var("PGDATABASE").unwrap_or_else(|_| "ruckus".to_string());
                let port = std::env::var("PGPORT").unwrap_or_else(|_| "5432".to_string());
                let sslmode = std::env::var("PGSSLMODE").unwrap_or_else(|_| "prefer".to_string());
                Some(format!(
                    "postgres://{user}:{pass}@{host}:{port}/{db}?sslmode={sslmode}"
                ))
            },
        );

        let oidc = match (
            std::env::var("OIDC_ISSUER_URL")
                .or_else(|_| std::env::var("OIDC_ISSUER"))
                .ok()
                .filter(|s| !s.is_empty()),
            std::env::var("OIDC_CLIENT_ID").ok().filter(|s| !s.is_empty()),
        ) {
            (Some(issuer_url), Some(client_id)) => Some(OidcConfig {
                issuer_url: issuer_url.trim_end_matches('/').to_string(),
                internal_url: std::env::var("OIDC_INTERNAL_URL")
                    .ok()
                    .filter(|s| !s.is_empty())
                    .map(|s| s.trim_end_matches('/').to_string()),
                discovery_url: std::env::var("OIDC_DISCOVERY_URL")
                    .ok()
                    .filter(|s| !s.is_empty()),
                jwks_uri: std::env::var("OIDC_JWKS_URI")
                    .ok()
                    .filter(|s| !s.is_empty()),
                token_endpoint: std::env::var("OIDC_TOKEN_ENDPOINT")
                    .ok()
                    .filter(|s| !s.is_empty()),
                client_id,
                client_secret: std::env::var("OIDC_CLIENT_SECRET")
                    .ok()
                    .filter(|s| !s.is_empty()),
                redirect_uri: std::env::var("OIDC_REDIRECT_URI")
                    .unwrap_or_else(|_| format!("{public_base_url}/auth/callback")),
                scopes: std::env::var("OIDC_SCOPES")
                    .unwrap_or_else(|_| "openid profile email".to_string()),
                audience: std::env::var("OIDC_AUDIENCE").ok().filter(|s| !s.is_empty()),
            }),
            _ => None,
        };

        let session_cookie_name = std::env::var("SESSION_COOKIE_NAME")
            .unwrap_or_else(|_| "ruckus_session".to_string());
        let session_cookie_secure = std::env::var("SESSION_COOKIE_SECURE")
            .map(|v| matches!(v.as_str(), "1" | "true" | "TRUE" | "yes"))
            .unwrap_or_else(|_| public_base_url.starts_with("https://"));
        let session_ttl_secs = std::env::var("SESSION_TTL_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(7 * 24 * 3600);
        let device_code_ttl_secs = std::env::var("DEVICE_CODE_TTL_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(600);
        let allow_insecure_dev_auth = std::env::var("ALLOW_INSECURE_DEV_AUTH")
            .map(|v| matches!(v.as_str(), "1" | "true" | "TRUE" | "yes"))
            .unwrap_or(false);

        Ok(Self {
            listen_addr,
            public_base_url,
            database_url,
            oidc,
            session_cookie_name,
            session_cookie_secure,
            session_ttl_secs,
            device_code_ttl_secs,
            allow_insecure_dev_auth,
        })
    }
}
