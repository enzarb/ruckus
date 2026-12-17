mod activity;
mod auth;
mod config;
mod model_auth;
mod paths;

use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Context;
use async_trait::async_trait;
use clap::{Parser, Subcommand};
use ruckus_a2a::{A2aClient, LocalAgentA2aHandler, register_a2a_tools};
use ruckus_acp::{AcpAgentAdapter, AcpPermissionBridge, UplinkConfig, connect_uplink, serve_stdio};
use ruckus_core::{
    Agent, AgentConfig, AgentEvent, AutoApproveHandler, InMemorySessionStore, LlmProvider,
    OpenAiCompatProvider, PermissionDecision, PermissionHandler, PermissionRequest,
    SubagentManager, SubagentState, ToolRegistry, register_subagent_tools,
};
use ruckus_tools_local::register_local_tools;
use ruckus_tools_web::register_web_tools;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::broadcast;
use tokio::sync::broadcast::error::RecvError;
use tokio_util::sync::CancellationToken;
use tracing_subscriber::EnvFilter;

use crate::activity::{Activity, ActivityReporter};
use crate::config::{
    RuckusConfig, default_template_toml, global_config_path, load_config, project_config_path,
    project_template_toml, set_dotted_key,
};

#[derive(Debug, Parser)]
#[command(name = "ruckus", version, about = "Ruckus coding agent CLI")]
struct Cli {
    /// Explicit path to a TOML config file (overrides global + project discovery)
    #[arg(long, global = true, env = "RUCKUS_CONFIG")]
    config: Option<PathBuf>,

    /// Named LLM profile from [llms.<name>] in config.toml
    #[arg(long, global = true, env = "RUCKUS_PROFILE")]
    profile: Option<String>,

    /// Override OpenAI-compatible API base URL
    #[arg(long, global = true)]
    base_url: Option<String>,

    /// Override API key for the OpenAI-compatible provider
    #[arg(long, global = true)]
    api_key: Option<String>,

    /// Override model name
    #[arg(long, global = true)]
    model: Option<String>,

    /// Workspace directory root
    #[arg(long, global = true, default_value = ".")]
    workspace: PathBuf,

    /// Override agent display name
    #[arg(long, global = true, env = "RUCKUS_AGENT_NAME")]
    name: Option<String>,

    /// Apply every setting in the workspace's ruckus.toml, including endpoints and approvals
    #[arg(long, global = true, default_value_t = false)]
    trust_project: bool,

    /// Auto-approve tool calls without interactive confirmation
    #[arg(long, global = true, default_value_t = false)]
    auto_approve: bool,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Start an interactive terminal chat session
    Chat,
    /// Execute a single prompt and exit
    Run {
        /// Prompt text, or `-` to read it from stdin. Put `--` before text that may start with `-`
        prompt: String,
        /// Never ask anything: tool calls that need approval are denied unless --auto-approve is set
        #[arg(long, default_value_t = false)]
        headless: bool,
    },
    /// Check or set up access to a model
    Auth {
        #[command(subcommand)]
        action: AuthAction,
    },
    /// Run as an Agent Client Protocol (ACP) agent over stdio
    Acp,
    /// Authenticate this CLI to a remote ruckus-server via RFC 8628 Device Flow
    Login {
        /// Base URL of ruckus-server (defaults to [server].url in config.toml)
        #[arg(long, env = "RUCKUS_SERVER_URL")]
        server: Option<String>,
    },
    /// Connect this workspace agent to a self-hosted ruckus-server over WebSocket
    Connect {
        /// Base URL of ruckus-server (defaults to [server].url in config.toml)
        #[arg(long, env = "RUCKUS_SERVER_URL")]
        server: Option<String>,
        /// Optional bearer token (defaults to [server].token, saved credentials, or device login)
        #[arg(long, env = "RUCKUS_TOKEN")]
        token: Option<String>,
    },
    /// Manage TOML configuration files (init, show, path, set, validate)
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
}

#[derive(Debug, Subcommand)]
enum AuthAction {
    /// Show whether the selected model is usable (exit 0) or not (exit 1)
    Status {
        /// Also send the model a short request; without this, nothing goes over the network
        #[arg(long, default_value_t = false)]
        check: bool,
        /// Print one line of JSON
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    /// Save an OpenAI-compatible endpoint, model and API key as the default profile
    Login {
        /// Read the API key from stdin instead of prompting for it
        #[arg(long, default_value_t = false)]
        api_key_stdin: bool,
        /// The endpoint needs no API key
        #[arg(long, default_value_t = false, conflicts_with = "api_key_stdin")]
        no_auth: bool,
    },
}

#[derive(Debug, Subcommand)]
enum ConfigAction {
    /// Write a documented starter config.toml with env var interpolation examples
    Init {
        /// Write ./ruckus.toml in the workspace instead of ~/.config/ruckus/config.toml
        #[arg(long, default_value_t = false)]
        project: bool,
        /// Overwrite an existing config file
        #[arg(long, default_value_t = false)]
        force: bool,
    },
    /// Print discovered config file paths and whether they exist
    Path,
    /// Print the merged, env-interpolated effective configuration
    Show {
        /// Do not redact API keys and tokens
        #[arg(long, default_value_t = false)]
        reveal_secrets: bool,
    },
    /// Validate TOML syntax and environment variable interpolation
    Validate,
    /// Set a dotted key (e.g. `llms.default.model` or `llms.default.api_key '${OPENAI_API_KEY}'`)
    Set {
        /// Dotted config key path
        key: String,
        /// Value to store verbatim (quotes preserved as TOML strings, booleans/numbers parsed)
        value: String,
        /// Write to ./ruckus.toml instead of ~/.config/ruckus/config.toml
        #[arg(long, default_value_t = false)]
        project: bool,
    },
}

struct TerminalPermissionHandler {
    activity: Arc<ActivityReporter>,
}

/// Denies what would need an answer, for runs with nobody to ask.
struct HeadlessPermissionHandler;

#[async_trait]
impl PermissionHandler for HeadlessPermissionHandler {
    async fn check(&self, _req: PermissionRequest) -> PermissionDecision {
        PermissionDecision::Deny(Some(
            "Approval is needed, and this is a headless run without --auto-approve".to_string(),
        ))
    }
}

#[async_trait]
impl PermissionHandler for TerminalPermissionHandler {
    async fn check(&self, req: PermissionRequest) -> PermissionDecision {
        let desc = req.description.clone();
        let tool = req.tool_name.clone();
        self.activity.set(Activity::Waiting);
        let approved = tokio::task::spawn_blocking(move || {
            eprint!("\n[Approval required] {tool}: {desc}\nAllow? [y/N]: ");
            let _ = io::stderr().flush();
            let mut input = String::new();
            if io::stdin().read_line(&mut input).is_ok() {
                matches!(input.trim().to_ascii_lowercase().as_str(), "y" | "yes")
            } else {
                false
            }
        })
        .await
        .unwrap_or(false);
        self.activity.set(Activity::Working);

        if approved {
            PermissionDecision::Allow
        } else {
            PermissionDecision::Deny(Some("Denied in terminal".to_string()))
        }
    }
}

fn build_agent(
    cli: &Cli,
    cfg: &RuckusConfig,
    permissions: Arc<dyn PermissionHandler>,
    a2a_bearer_override: Option<String>,
) -> anyhow::Result<(Arc<Agent>, Arc<SubagentManager>, String)> {
    let workspace_root =
        std::fs::canonicalize(&cli.workspace).unwrap_or_else(|_| cli.workspace.clone());
    let name = cli
        .name
        .clone()
        .or_else(|| cfg.agent.name.clone())
        .unwrap_or_else(|| {
            workspace_root
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("ruckus")
                .to_string()
        });

    let mut llm_profile = cfg.resolve_llm_profile(cli.profile.as_deref())?;
    if let Some(url) = &cli.base_url {
        llm_profile.base_url = url.clone();
    }
    if let Some(key) = &cli.api_key {
        llm_profile.api_key = Some(key.clone());
    }
    if let Some(model) = &cli.model {
        llm_profile.model = model.clone();
    }
    let active_model = llm_profile.model.clone();
    let llm: Arc<dyn LlmProvider> = Arc::new(OpenAiCompatProvider::new(llm_profile.into_core())?);

    let subagent_llm: Arc<dyn LlmProvider> = match &cfg.agent.subagent_llm {
        Some(sub_profile_name) => {
            let sub_prof = cfg.resolve_llm_profile(Some(sub_profile_name))?;
            Arc::new(OpenAiCompatProvider::new(sub_prof.into_core())?)
        }
        None => llm.clone(),
    };

    let tools = Arc::new(ToolRegistry::new());
    if cfg.tools.local.enabled {
        register_local_tools(&tools, cfg.tools.local.to_crate_config());
        for disabled in &cfg.tools.local.disabled {
            tools.remove(disabled);
        }
    }

    if cfg.tools.web.enabled {
        register_web_tools(&tools, cfg.tools.web.to_crate_config());
    }

    let a2a_token = a2a_bearer_override.or_else(|| cfg.tools.a2a.bearer_token.clone());
    let a2a_client = Arc::new(match a2a_token {
        Some(tok) => A2aClient::new().with_bearer_token(tok),
        None => A2aClient::new(),
    });
    if cfg.tools.a2a.enabled {
        register_a2a_tools(&tools, a2a_client.clone());
    }

    let (event_tx, _) = broadcast::channel(512);
    let subagents = SubagentManager::new(
        subagent_llm,
        tools.clone(),
        permissions.clone(),
        workspace_root.clone(),
        event_tx.clone(),
    );
    subagents.set_remote_dispatcher(a2a_client);
    if cfg.tools.subagents.enabled {
        register_subagent_tools(&tools, subagents.clone());
    }

    let mut system_prompt = cfg
        .agent
        .system_prompt
        .clone()
        .unwrap_or_else(|| ruckus_core::agent::DEFAULT_SYSTEM_PROMPT.to_string());
    if !cfg.tools.a2a.peers.is_empty() {
        system_prompt.push_str("\n\nConfigured A2A peer agents:\n");
        for (peer_name, peer_url) in &cfg.tools.a2a.peers {
            system_prompt.push_str(&format!("- {peer_name}: {peer_url}\n"));
        }
    }

    let config = AgentConfig {
        agent_id: uuid::Uuid::new_v4().to_string(),
        name,
        role: cfg.agent.role.clone(),
        system_prompt,
        max_turns: cfg.agent.max_turns,
        workspace_root,
    };

    let agent = Arc::new(Agent::with_event_channel(
        config,
        llm,
        tools,
        permissions,
        Arc::new(InMemorySessionStore::new()),
        event_tx,
    ));

    Ok((agent, subagents, active_model))
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    // Keep stdout clean for ACP JSON-RPC stdio mode; log to stderr only.
    tracing_subscriber::fmt()
        .with_writer(io::stderr)
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn")),
        )
        .init();

    if let Commands::Config { action } = &cli.command {
        return handle_config_cmd(&cli, action);
    }
    if let Commands::Auth { action } = &cli.command {
        return handle_auth_cmd(&cli, action).await;
    }

    let (cfg, _locs) = load_config(
        &cli.workspace,
        cli.config.as_deref(),
        cli.profile.as_deref(),
        cli.trust_project,
    )?;
    let effective_auto_approve = cli.auto_approve || cfg.agent.auto_approve;

    let activity = Arc::new(ActivityReporter::from_env());

    match &cli.command {
        Commands::Login { server } => {
            let server_url = server
                .clone()
                .or_else(|| cfg.server.url.clone())
                .context("Missing server URL (pass --server, set RUCKUS_SERVER_URL, or configure [server].url)")?;
            let client_name = cli
                .name
                .as_deref()
                .or(cfg.agent.name.as_deref())
                .unwrap_or("ruckus-cli");
            auth::run_device_login(&server_url, client_name).await?;
        }
        Commands::Run { prompt, headless } => {
            let prompt = if prompt == "-" {
                let mut text = String::new();
                io::stdin().read_to_string(&mut text)?;
                text
            } else {
                prompt.clone()
            };
            anyhow::ensure!(!prompt.trim().is_empty(), "The prompt is empty");
            let perms: Arc<dyn PermissionHandler> = if effective_auto_approve {
                Arc::new(AutoApproveHandler)
            } else if *headless {
                Arc::new(HeadlessPermissionHandler)
            } else {
                Arc::new(TerminalPermissionHandler {
                    activity: activity.clone(),
                })
            };
            let (agent, _subagents, _model) = build_agent(&cli, &cfg, perms, None)?;
            let session = agent.create_session().await?;
            let stop = CancellationToken::new();
            let printer = spawn_event_printer(agent.subscribe(), stop.clone());
            activity.set(Activity::Working);
            let result = agent
                .prompt(&session.id, prompt, CancellationToken::new())
                .await;
            // Let the printer write everything the turn produced before leaving.
            stop.cancel();
            let _ = printer.await;
            println!();
            activity.set(if result.is_ok() {
                Activity::Done
            } else {
                Activity::Failed
            });
            result?;
        }
        Commands::Chat => {
            let perms: Arc<dyn PermissionHandler> = if effective_auto_approve {
                Arc::new(AutoApproveHandler)
            } else {
                Arc::new(TerminalPermissionHandler {
                    activity: activity.clone(),
                })
            };
            let (agent, subagents, active_model) = build_agent(&cli, &cfg, perms, None)?;
            let session = agent.create_session().await?;
            eprintln!(
                "Ruckus interactive chat (model: {}, workspace: {}). Type /subagents or /exit.",
                active_model,
                agent.config().workspace_root.display()
            );

            let _printer = spawn_event_printer(agent.subscribe(), CancellationToken::new());
            let in_turn = Arc::new(AtomicBool::new(false));
            spawn_subagent_watcher(
                agent.subscribe(),
                subagents.clone(),
                in_turn.clone(),
                activity.clone(),
            );
            activity.set(Activity::Done);
            let stdin = BufReader::new(tokio::io::stdin());
            let mut lines = stdin.lines();
            loop {
                eprint!("\n> ");
                let _ = io::stderr().flush();
                let Some(line) = lines.next_line().await? else {
                    break;
                };
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if trimmed == "/exit" || trimmed == "/quit" {
                    break;
                }
                if trimmed == "/subagents" {
                    eprintln!(
                        "{}",
                        serde_json::to_string_pretty(&subagents.list()).unwrap_or_default()
                    );
                    continue;
                }
                in_turn.store(true, Ordering::SeqCst);
                activity.set(Activity::Working);
                let result = agent
                    .prompt(&session.id, trimmed.to_string(), CancellationToken::new())
                    .await;
                if let Err(e) = &result {
                    eprintln!("\n[error] {e}");
                }
                println!();
                in_turn.store(false, Ordering::SeqCst);
                if !subagents_running(&subagents) {
                    activity.set(if result.is_ok() {
                        Activity::Done
                    } else {
                        Activity::Failed
                    });
                }
            }
        }
        Commands::Acp => {
            let bridge = AcpPermissionBridge::new(effective_auto_approve);
            let perms: Arc<dyn PermissionHandler> = if effective_auto_approve {
                Arc::new(AutoApproveHandler)
            } else {
                bridge.clone()
            };
            let (agent, subagents, _model) = build_agent(&cli, &cfg, perms, None)?;
            let adapter = AcpAgentAdapter::new(agent, Some(subagents), Some(bridge));
            serve_stdio(adapter).await?;
        }
        Commands::Connect { server, token } => {
            let server_url = server
                .clone()
                .or_else(|| cfg.server.url.clone())
                .context("Missing server URL (pass --server, set RUCKUS_SERVER_URL, or configure [server].url)")?;
            let base = server_url.trim_end_matches('/');
            let bearer = match token
                .clone()
                .or_else(|| cfg.server.token.clone())
                .or_else(|| auth::load_token(base))
            {
                Some(t) => t,
                None => {
                    let client_name = cli
                        .name
                        .as_deref()
                        .or(cfg.agent.name.as_deref())
                        .unwrap_or("ruckus-agent");
                    auth::run_device_login(base, client_name).await?
                }
            };

            let bridge = AcpPermissionBridge::new(effective_auto_approve);
            let perms: Arc<dyn PermissionHandler> = if effective_auto_approve {
                Arc::new(AutoApproveHandler)
            } else {
                bridge.clone()
            };
            let (agent, subagents, active_model) =
                build_agent(&cli, &cfg, perms, Some(bearer.clone()))?;
            let agent_id = agent.config().agent_id.clone();
            let agent_name = agent.config().name.clone();
            let adapter = AcpAgentAdapter::new(agent.clone(), Some(subagents), Some(bridge));
            let a2a_handler = Arc::new(LocalAgentA2aHandler::new(
                agent,
                format!("{base}/a2a/{agent_id}/v1"),
            ));

            let ws_url = http_to_ws_uplink(base)?;
            eprintln!("Connecting agent '{agent_name}' ({agent_id}) to {ws_url}...");

            let cancel = CancellationToken::new();
            let ctrl_cancel = cancel.clone();
            tokio::spawn(async move {
                let _ = tokio::signal::ctrl_c().await;
                ctrl_cancel.cancel();
            });

            connect_uplink(
                UplinkConfig {
                    server_ws_url: ws_url,
                    bearer_token: bearer,
                    model: active_model,
                    reconnect_delay_secs: cfg.server.reconnect_delay_secs,
                },
                adapter,
                a2a_handler,
                cancel,
            )
            .await?;
        }
        Commands::Auth { .. } | Commands::Config { .. } => unreachable!(),
    }

    Ok(())
}

fn subagents_running(subagents: &SubagentManager) -> bool {
    subagents
        .list()
        .iter()
        .any(|s| s.state == SubagentState::Running)
}

/// Report idle once the last subagent that outlived its turn has finished.
fn spawn_subagent_watcher(
    mut rx: broadcast::Receiver<AgentEvent>,
    subagents: Arc<SubagentManager>,
    in_turn: Arc<AtomicBool>,
    activity: Arc<ActivityReporter>,
) {
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(AgentEvent::SubagentStatusChanged { .. }) | Err(RecvError::Lagged(_)) => {
                    if !in_turn.load(Ordering::SeqCst) && !subagents_running(&subagents) {
                        activity.set(Activity::Done);
                    }
                }
                Ok(_) => {}
                Err(RecvError::Closed) => break,
            }
        }
    });
}

async fn handle_auth_cmd(cli: &Cli, action: &AuthAction) -> anyhow::Result<()> {
    match action {
        AuthAction::Status { check, json } => {
            let mut status = model_auth::status(
                &cli.workspace,
                cli.config.as_deref(),
                cli.profile.as_deref(),
                cli.trust_project,
            );
            if *check {
                model_auth::check(
                    &mut status,
                    &cli.workspace,
                    cli.config.as_deref(),
                    cli.profile.as_deref(),
                    cli.trust_project,
                )
                .await;
            }
            model_auth::print_status(&status, *json)?;
            if !status.usable {
                std::process::exit(1);
            }
            Ok(())
        }
        AuthAction::Login {
            api_key_stdin,
            no_auth,
        } => model_auth::login(model_auth::LoginOptions {
            profile: cli.profile.as_deref(),
            base_url: cli.base_url.as_deref(),
            model: cli.model.as_deref(),
            api_key_stdin: *api_key_stdin,
            no_auth: *no_auth,
        }),
    }
}

fn handle_config_cmd(cli: &Cli, action: &ConfigAction) -> anyhow::Result<()> {
    match action {
        ConfigAction::Init { project, force } => {
            let target = if *project {
                project_config_path(&cli.workspace)
            } else {
                global_config_path()
                    .context("Could not determine user config directory")?
            };
            if target.exists() && !*force {
                anyhow::bail!(
                    "Config file already exists at '{}' (pass --force to overwrite)",
                    target.display()
                );
            }
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let template = if *project {
                project_template_toml()
            } else {
                default_template_toml()
            };
            paths::write_atomic(&target, template.as_bytes(), !*project)?;
            println!("Wrote starter configuration to {}", target.display());
            Ok(())
        }
        ConfigAction::Path => {
            if let Some(gp) = global_config_path() {
                println!(
                    "global:  {} ({})",
                    gp.display(),
                    if gp.exists() { "exists" } else { "not found" }
                );
            }
            let pp = project_config_path(&cli.workspace);
            println!(
                "project: {} ({})",
                pp.display(),
                if pp.exists() { "exists" } else { "not found" }
            );
            if let Some(exp) = &cli.config {
                println!(
                    "explicit: {} ({})",
                    exp.display(),
                    if exp.exists() { "exists" } else { "not found" }
                );
            }
            Ok(())
        }
        ConfigAction::Show { reveal_secrets } => {
            let (cfg, locs) = load_config(
                &cli.workspace,
                cli.config.as_deref(),
                cli.profile.as_deref(),
                cli.trust_project,
            )?;
            let display_cfg = if *reveal_secrets {
                cfg
            } else {
                cfg.redacted()
            };
            if locs.loaded_files.is_empty() {
                println!("# Loaded files: (none — using defaults)");
            } else {
                let paths: Vec<String> = locs
                    .loaded_files
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect();
                println!("# Loaded files: {}", paths.join(" -> "));
            }
            println!("{}", toml::to_string_pretty(&display_cfg)?);
            Ok(())
        }
        ConfigAction::Validate => {
            let (cfg, locs) = load_config(
                &cli.workspace,
                cli.config.as_deref(),
                cli.profile.as_deref(),
                cli.trust_project,
            )?;
            let active = cfg.resolve_llm_profile(cli.profile.as_deref())?;
            println!(
                "Configuration valid (loaded {} file(s); active model: '{}' at {}).",
                locs.loaded_files.len(),
                active.model,
                active.base_url
            );
            Ok(())
        }
        ConfigAction::Set {
            key,
            value,
            project,
        } => {
            let target = if let Some(exp) = &cli.config {
                exp.clone()
            } else if *project {
                project_config_path(&cli.workspace)
            } else {
                global_config_path()
                    .context("Could not determine user config directory")?
            };
            set_dotted_key(&target, key, value)?;
            println!("Updated {key} in {}", target.display());
            Ok(())
        }
    }
}

fn http_to_ws_uplink(base: &str) -> anyhow::Result<String> {
    let mut url = url::Url::parse(base)?;
    match url.scheme() {
        "http" => url
            .set_scheme("ws")
            .map_err(|_| anyhow::anyhow!("invalid ws scheme"))?,
        "https" => url
            .set_scheme("wss")
            .map_err(|_| anyhow::anyhow!("invalid wss scheme"))?,
        "ws" | "wss" => {}
        other => anyhow::bail!("Unsupported server URL scheme '{other}'"),
    }
    url.set_path("/ws/agent");
    Ok(url.to_string())
}

/// Print agent events until the channel closes, or until `stop` once everything queued is printed.
fn spawn_event_printer(
    mut rx: broadcast::Receiver<AgentEvent>,
    stop: CancellationToken,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut in_reasoning = false;
        loop {
            let ev = tokio::select! {
                biased;
                ev = rx.recv() => ev,
                _ = stop.cancelled() => break,
            };
            let ev = match ev {
                Ok(ev) => ev,
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => break,
            };
            match ev {
                AgentEvent::ReasoningDelta { delta, .. } => {
                    if !in_reasoning {
                        eprint!("\x1b[2m[thinking] ");
                        in_reasoning = true;
                    }
                    eprint!("{delta}");
                    let _ = io::stderr().flush();
                }
                AgentEvent::TextDelta { delta, .. } => {
                    if in_reasoning {
                        eprintln!("\x1b[0m");
                        in_reasoning = false;
                    }
                    print!("{delta}");
                    let _ = io::stdout().flush();
                }
                AgentEvent::ToolCallStarted { name, .. } => {
                    if in_reasoning {
                        eprintln!("\x1b[0m");
                        in_reasoning = false;
                    }
                    eprintln!("\n[tool -> {name}]");
                }
                AgentEvent::ToolCallFinished {
                    name, is_error, ..
                } => {
                    if is_error {
                        eprintln!("[tool ! {name} failed]");
                    }
                }
                AgentEvent::SubagentSpawned { name, role, .. } => {
                    eprintln!("\n[subagent spawned: {name} ({role})]");
                }
                AgentEvent::SubagentStatusChanged {
                    subagent_id,
                    status,
                    ..
                } => {
                    eprintln!("\n[subagent {subagent_id} -> {status}]");
                }
                AgentEvent::TurnFinished { .. } => {
                    if in_reasoning {
                        eprintln!("\x1b[0m");
                        in_reasoning = false;
                    }
                }
                _ => {}
            }
        }
    })
}
