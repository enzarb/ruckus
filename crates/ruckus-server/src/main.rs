use std::time::Duration;

use ruckus_server::build_app;
use ruckus_server::config::ServerConfig;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    if std::env::args().any(|a| a == "--healthcheck") {
        return run_healthcheck().await;
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("info,ruckus_server=debug")),
        )
        .init();

    let config = ServerConfig::from_env()?;
    let addr = config.listen_addr;
    let (router, _state) = build_app(config).await?;

    tracing::info!("ruckus-server listening on http://{addr}");
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, router).await?;
    Ok(())
}

async fn run_healthcheck() -> anyhow::Result<()> {
    let port = std::env::var("LISTEN_ADDR")
        .ok()
        .and_then(|s| s.parse::<std::net::SocketAddr>().ok())
        .map(|a| a.port())
        .unwrap_or(8080);
    let url = format!("http://127.0.0.1:{port}/healthz");
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(2))
        .build()?;
    let resp = client.get(&url).send().await?;
    if !resp.status().is_success() {
        anyhow::bail!("healthcheck failed with HTTP {}", resp.status());
    }
    Ok(())
}
