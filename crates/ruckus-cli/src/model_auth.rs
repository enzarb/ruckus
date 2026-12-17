//! `ruckus auth`: whether a model is usable, and storing an endpoint and API key for one.
//!
//! Separate from `ruckus login`, which signs in to a ruckus-server for remote control.

use std::io::{self, BufRead, IsTerminal, Write};
use std::path::Path;

use anyhow::{Context, bail};
use futures_util::StreamExt;
use ruckus_core::llm::{CompletionRequest, LlmEvent, LlmProvider};
use ruckus_core::{Message, OpenAiCompatProvider};
use serde::Serialize;

use crate::auth;
use crate::config::{LlmProfileConfig, RuckusConfig, global_config_path, load_config, store_llm_profile};

#[derive(Debug, Serialize)]
pub struct AuthStatus {
    /// A model profile resolves and has a key, or its endpoint is marked `no_auth`.
    pub usable: bool,
    pub profile: Option<String>,
    pub model: Option<String>,
    pub endpoint_host: Option<String>,
    /// Why it isn't usable. Never contains a key.
    pub reason: Option<String>,
    /// With `--check`: whether the model answered a request.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answers: Option<bool>,
    /// Signed in to a ruckus-server. Says nothing about the model.
    pub remote: bool,
}

/// Work out the status from configuration alone: nothing is sent over the network.
pub fn status(
    workspace: &Path,
    explicit: Option<&Path>,
    profile: Option<&str>,
    trust_project: bool,
) -> AuthStatus {
    let mut out = AuthStatus {
        usable: false,
        profile: profile.map(str::to_string),
        model: None,
        endpoint_host: None,
        reason: None,
        answers: None,
        remote: false,
    };
    // Only the outermost message is shown: a TOML error's source can quote the line with a key.
    let cfg = match load_config(workspace, explicit, profile, trust_project) {
        Ok((cfg, _)) => cfg,
        Err(e) => {
            out.reason = Some(e.to_string());
            return out;
        }
    };
    out.remote = cfg.server.token.is_some()
        || cfg
            .server
            .url
            .as_deref()
            .is_some_and(|u| auth::load_token(u).is_some())
        || (cfg.server.url.is_none() && auth::has_any_token());
    describe(&cfg, profile, &mut out);
    out
}

/// Ask the model for one word. A failure makes the status not usable.
pub async fn check(
    out: &mut AuthStatus,
    workspace: &Path,
    explicit: Option<&Path>,
    profile: Option<&str>,
    trust_project: bool,
) {
    if !out.usable {
        return;
    }
    let llm = load_config(workspace, explicit, profile, trust_project)
        .and_then(|(cfg, _)| cfg.resolve_llm_profile(profile));
    let result = match llm {
        Ok(llm) => {
            let key = llm.api_key.clone().unwrap_or_default();
            ask_once(llm).await.map_err(|e| {
                let text = e.to_string();
                if key.is_empty() { text } else { text.replace(&key, "***") }
            })
        }
        Err(e) => Err(e.to_string()),
    };
    out.answers = Some(result.is_ok());
    if let Err(reason) = result {
        out.usable = false;
        out.reason = Some(reason);
    }
}

async fn ask_once(llm: LlmProfileConfig) -> anyhow::Result<()> {
    let mut config = llm.into_core();
    config.idle_timeout_secs = 60;
    config.retry_for_secs = 0;
    let provider = OpenAiCompatProvider::new(config)?;
    let mut stream = provider
        .complete_stream(CompletionRequest {
            messages: vec![Message::user("Reply with: ok")],
            tools: Vec::new(),
            temperature: None,
            max_tokens: Some(16),
        })
        .await?;
    while let Some(event) = stream.next().await {
        if matches!(event?, LlmEvent::TextDelta(_) | LlmEvent::ReasoningDelta(_)) {
            return Ok(());
        }
    }
    bail!("The model sent an empty answer")
}

fn describe(cfg: &RuckusConfig, profile: Option<&str>, out: &mut AuthStatus) {
    let name = profile.unwrap_or(&cfg.agent.default_llm).to_string();
    out.profile = Some(name.clone());
    let llm = match cfg.resolve_llm_profile(profile) {
        Ok(llm) => llm,
        Err(e) => {
            out.reason = Some(e.to_string());
            return;
        }
    };
    out.model = Some(llm.model.clone());
    out.endpoint_host = url::Url::parse(&llm.base_url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string));
    if out.endpoint_host.is_none() {
        out.reason = Some(format!("profile '{name}' has no valid base_url"));
    } else if llm.model.trim().is_empty() {
        out.reason = Some(format!("profile '{name}' has no model"));
    } else if llm.has_credentials() {
        out.usable = true;
    } else if name == crate::config::MYLLM_PROFILE {
        out.reason = Some(
            "MYLLM_API_KEY is not set: myllm is not turned on for this sandbox".to_string(),
        );
    } else {
        out.reason = Some(format!(
            "profile '{name}' has no API key (run `ruckus auth login`)"
        ));
    }
}

pub fn print_status(status: &AuthStatus, json: bool) -> anyhow::Result<()> {
    if json {
        println!("{}", serde_json::to_string(status)?);
        return Ok(());
    }
    let shown = |v: &Option<String>| v.clone().unwrap_or_else(|| "-".to_string());
    println!("usable:   {}", if status.usable { "yes" } else { "no" });
    println!("profile:  {}", shown(&status.profile));
    println!("model:    {}", shown(&status.model));
    println!("endpoint: {}", shown(&status.endpoint_host));
    println!(
        "remote:   {}",
        if status.remote { "signed in" } else { "not signed in" }
    );
    if let Some(answers) = status.answers {
        println!("answers:  {}", if answers { "yes" } else { "no" });
    }
    if let Some(reason) = &status.reason {
        println!("reason:   {reason}");
    }
    Ok(())
}

pub struct LoginOptions<'a> {
    pub profile: Option<&'a str>,
    pub base_url: Option<&'a str>,
    pub model: Option<&'a str>,
    /// Read the key from stdin instead of prompting.
    pub api_key_stdin: bool,
    pub no_auth: bool,
}

/// Ask for an endpoint, model and API key, and save them as the default profile.
pub fn login(opts: LoginOptions<'_>) -> anyhow::Result<()> {
    let path = global_config_path().context("Could not determine user config directory")?;
    let name = opts.profile.unwrap_or("default");
    if name == crate::config::MYLLM_PROFILE {
        bail!("The built-in 'myllm' profile takes its key from MYLLM_API_KEY; use another profile name");
    }
    let interactive = io::stdin().is_terminal() && !opts.api_key_stdin;
    let defaults = LlmProfileConfig::default();

    let base_url = match opts.base_url {
        Some(u) => u.to_string(),
        None if interactive => ask("API base URL", &defaults.base_url)?,
        None => defaults.base_url.clone(),
    };
    let parsed = url::Url::parse(&base_url).context("The base URL is not valid")?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        bail!("The base URL must start with http:// or https://");
    }
    let model = match opts.model {
        Some(m) => m.to_string(),
        None if interactive => ask("Model", &defaults.model)?,
        None => defaults.model.clone(),
    };

    let key = if opts.no_auth {
        None
    } else {
        let raw = if opts.api_key_stdin {
            let mut line = String::new();
            io::stdin().lock().read_line(&mut line)?;
            line
        } else if interactive {
            rpassword::prompt_password("API key (hidden): ")?
        } else {
            bail!("No terminal to ask for the API key: pass --api-key-stdin or --no-auth");
        };
        let key = raw.trim().to_string();
        if key.is_empty() {
            bail!("No API key given (use --no-auth if the endpoint needs none)");
        }
        Some(key)
    };

    store_llm_profile(&path, name, &base_url, &model, key.as_deref())?;
    println!("Saved profile '{name}' to {}", path.display());
    Ok(())
}

fn ask(label: &str, default: &str) -> anyhow::Result<String> {
    eprint!("{label} [{default}]: ");
    io::stderr().flush()?;
    let mut line = String::new();
    if io::stdin().lock().read_line(&mut line)? == 0 {
        bail!("Cancelled");
    }
    let line = line.trim();
    Ok(if line.is_empty() { default } else { line }.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status_of(toml: &str) -> (AuthStatus, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, toml).unwrap();
        (status(dir.path(), Some(&path), None, false), dir)
    }

    #[test]
    fn a_key_or_no_auth_makes_a_profile_usable() {
        let (s, _d) = status_of(
            "[llms.default]\nbase_url = \"https://api.example.com/v1\"\nmodel = \"m\"\napi_key = \"sk-hidden\"\n",
        );
        assert!(s.usable, "{s:?}");
        assert_eq!(s.endpoint_host.as_deref(), Some("api.example.com"));
        assert!(!serde_json::to_string(&s).unwrap().contains("sk-hidden"));

        let (s, _d) = status_of(
            "[llms.default]\nbase_url = \"http://127.0.0.1:11434/v1\"\nmodel = \"m\"\nno_auth = true\n",
        );
        assert!(s.usable, "{s:?}");
    }

    #[test]
    fn a_missing_key_or_variable_is_not_usable() {
        let (s, _d) = status_of("[llms.default]\nmodel = \"m\"\n");
        assert!(!s.usable);
        assert!(s.reason.unwrap().contains("no API key"));

        let (s, _d) = status_of(
            "[llms.default]\nmodel = \"m\"\napi_key = \"${RUCKUS_TEST_SURELY_UNSET}\"\n",
        );
        assert!(!s.usable);
        assert!(s.reason.unwrap().contains("RUCKUS_TEST_SURELY_UNSET"));
    }

    #[test]
    fn a_broken_file_does_not_leak_its_contents() {
        let (s, _d) = status_of("[llms.default]\napi_key = \"sk-leaky\" oops\n");
        assert!(!s.usable);
        assert!(!serde_json::to_string(&s).unwrap().contains("sk-leaky"));
    }
}
