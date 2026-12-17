use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use ruckus_core::{LlmConfig, ThinkingConfig, ToolCallFormat};
use ruckus_tools_local::LocalToolsConfig;
use ruckus_tools_web::{WebFetchConfig, WebToolsConfig};
use serde::{Deserialize, Serialize};

use crate::paths;

pub const PROJECT_CONFIG_FILENAME: &str = "ruckus.toml";
/// Machine-wide defaults, below the user's own configuration.
const SYSTEM_CONFIG_PATH: &str = "/etc/ruckus/config.toml";

/// Built-in profile for the myllm gateway, present when `EZ_MYLLM_BASE_URL` is set (enzarb
/// sandboxes set it). It is the default model there until the user configures another.
pub const MYLLM_PROFILE: &str = "myllm";
const MYLLM_PROFILE_TOML: &str = r#"
[llms.myllm]
base_url = "${EZ_MYLLM_BASE_URL}"
api_key = "${MYLLM_API_KEY?}"
model = "${RUCKUS_MODEL:-inkling2:mini}"
"#;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct RuckusConfig {
    pub agent: AgentSection,
    /// Optional single default LLM shorthand `[llm]` (merged into `llms.default` if set).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm: Option<LlmProfileConfig>,
    /// Named LLM profiles under `[llms.<name>]`.
    #[serde(default)]
    pub llms: BTreeMap<String, LlmProfileConfig>,
    pub tools: ToolsSection,
    pub server: ServerSection,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentSection {
    pub name: Option<String>,
    pub role: String,
    pub system_prompt: Option<String>,
    pub max_turns: usize,
    pub auto_approve: bool,
    pub default_llm: String,
    pub subagent_llm: Option<String>,
}

impl Default for AgentSection {
    fn default() -> Self {
        Self {
            name: None,
            role: "coding-agent".to_string(),
            system_prompt: None,
            max_turns: 32,
            auto_approve: false,
            default_llm: "default".to_string(),
            subagent_llm: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LlmProfileConfig {
    pub base_url: String,
    pub api_key: Option<String>,
    /// The endpoint needs no API key.
    #[serde(default)]
    pub no_auth: bool,
    pub model: String,
    pub temperature: Option<f32>,
    pub max_tokens: Option<u32>,
    #[serde(default)]
    pub extra_headers: BTreeMap<String, String>,
    /// Tool-call wire/parsing format: `auto` (OpenAI + inline Qwen JSON/XML), `open_ai`, `qwen_json`, or `qwen_xml`.
    #[serde(default)]
    pub tool_call_format: ToolCallFormat,
    /// Thinking / reasoning controls (Qwen3 `enable_thinking`, `chat_template_kwargs`, `<think>` parsing).
    #[serde(default)]
    pub thinking: ThinkingConfig,
    /// Arbitrary extra JSON fields merged into the OpenAI-compatible request body.
    #[serde(default)]
    pub extra_body: BTreeMap<String, serde_json::Value>,
}

impl Default for LlmProfileConfig {
    fn default() -> Self {
        Self {
            base_url: "https://api.openai.com/v1".to_string(),
            api_key: None,
            no_auth: false,
            model: "gpt-4o".to_string(),
            temperature: None,
            max_tokens: None,
            extra_headers: BTreeMap::new(),
            tool_call_format: ToolCallFormat::Auto,
            thinking: ThinkingConfig::default(),
            extra_body: BTreeMap::new(),
        }
    }
}

impl LlmProfileConfig {
    /// Whether requests can be authenticated, as far as the configuration says.
    pub fn has_credentials(&self) -> bool {
        self.no_auth
            || self.api_key.as_deref().is_some_and(|k| !k.trim().is_empty())
            || self.extra_headers.iter().any(|(name, value)| {
                !value.trim().is_empty()
                    && ["authorization", "x-api-key", "api-key"]
                        .iter()
                        .any(|h| name.eq_ignore_ascii_case(h))
            })
    }

    pub fn into_core(self) -> LlmConfig {
        LlmConfig {
            base_url: self.base_url,
            api_key: non_empty(self.api_key),
            model: self.model,
            temperature: self.temperature,
            max_tokens: self.max_tokens,
            extra_headers: self.extra_headers.into_iter().collect(),
            tool_call_format: self.tool_call_format,
            thinking: self.thinking,
            extra_body: self.extra_body.into_iter().collect(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ToolsSection {
    pub local: LocalToolsSection,
    pub web: WebToolsSection,
    pub subagents: SubagentsToolSection,
    pub a2a: A2aToolsSection,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LocalToolsSection {
    pub enabled: bool,
    pub allow_outside_workspace: bool,
    pub require_write_approval: bool,
    pub require_shell_approval: bool,
    pub default_shell_timeout_secs: u64,
    pub max_read_lines: usize,
    #[serde(default)]
    pub disabled: Vec<String>,
}

impl Default for LocalToolsSection {
    fn default() -> Self {
        let d = LocalToolsConfig::default();
        Self {
            enabled: true,
            allow_outside_workspace: d.allow_outside_workspace,
            require_write_approval: d.require_write_approval,
            require_shell_approval: d.require_shell_approval,
            default_shell_timeout_secs: d.default_shell_timeout_secs,
            max_read_lines: d.max_read_lines,
            disabled: Vec::new(),
        }
    }
}

impl LocalToolsSection {
    pub fn to_crate_config(&self) -> LocalToolsConfig {
        LocalToolsConfig {
            allow_outside_workspace: self.allow_outside_workspace,
            require_write_approval: self.require_write_approval,
            require_shell_approval: self.require_shell_approval,
            default_shell_timeout_secs: self.default_shell_timeout_secs,
            max_read_lines: self.max_read_lines,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct WebToolsSection {
    pub enabled: bool,
    pub fetch: WebFetchSection,
    pub search: WebSearchSection,
}

impl Default for WebToolsSection {
    fn default() -> Self {
        Self {
            enabled: true,
            fetch: WebFetchSection::default(),
            search: WebSearchSection::default(),
        }
    }
}

impl WebToolsSection {
    pub fn to_crate_config(&self) -> WebToolsConfig {
        WebToolsConfig {
            fetch_enabled: self.enabled && self.fetch.enabled,
            search_enabled: self.enabled && self.search.enabled,
            fetch: WebFetchConfig {
                timeout_secs: self.fetch.timeout_secs,
                max_bytes: self.fetch.max_bytes,
                user_agent: self.fetch.user_agent.clone(),
                allow_private_ips: self.fetch.allow_private_ips,
            },
            provider_order: self.search.provider_order.clone(),
            brave_api_key: non_empty(self.search.brave_api_key.clone())
                .or_else(|| env_non_empty("BRAVE_API_KEY")),
            tavily_api_key: non_empty(self.search.tavily_api_key.clone())
                .or_else(|| env_non_empty("TAVILY_API_KEY")),
            searxng_base_url: non_empty(self.search.searxng_url.clone())
                .or_else(|| env_non_empty("SEARXNG_URL")),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct WebFetchSection {
    pub enabled: bool,
    pub timeout_secs: u64,
    pub max_bytes: usize,
    pub user_agent: String,
    pub allow_private_ips: bool,
}

impl Default for WebFetchSection {
    fn default() -> Self {
        let d = WebFetchConfig::default();
        Self {
            enabled: true,
            timeout_secs: d.timeout_secs,
            max_bytes: d.max_bytes,
            user_agent: d.user_agent,
            allow_private_ips: d.allow_private_ips,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct WebSearchSection {
    pub enabled: bool,
    pub provider_order: Vec<String>,
    pub tavily_api_key: Option<String>,
    pub brave_api_key: Option<String>,
    pub searxng_url: Option<String>,
}

impl Default for WebSearchSection {
    fn default() -> Self {
        Self {
            enabled: true,
            provider_order: vec![
                "tavily".to_string(),
                "brave".to_string(),
                "searxng".to_string(),
            ],
            tavily_api_key: None,
            brave_api_key: None,
            searxng_url: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SubagentsToolSection {
    pub enabled: bool,
}

impl Default for SubagentsToolSection {
    fn default() -> Self {
        Self { enabled: true }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct A2aToolsSection {
    pub enabled: bool,
    pub bearer_token: Option<String>,
    #[serde(default)]
    pub peers: BTreeMap<String, String>,
}

impl Default for A2aToolsSection {
    fn default() -> Self {
        Self {
            enabled: true,
            bearer_token: None,
            peers: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerSection {
    pub url: Option<String>,
    pub token: Option<String>,
    pub reconnect_delay_secs: u64,
}

impl Default for ServerSection {
    fn default() -> Self {
        Self {
            url: None,
            token: None,
            reconnect_delay_secs: 30,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ConfigLocations {
    pub loaded_files: Vec<PathBuf>,
}

pub fn global_config_path() -> Option<PathBuf> {
    paths::config_dir().map(|d| d.join("config.toml"))
}

pub fn project_config_path(workspace: &Path) -> PathBuf {
    workspace.join(PROJECT_CONFIG_FILENAME)
}

/// Load layered TOML configuration:
/// - If `explicit_path` is provided, loads that single file (erroring if missing).
/// - Otherwise deep-merges system (`/etc/ruckus/config.toml`), global
///   (`$RUCKUS_CONFIG_DIR/config.toml` or `~/.config/ruckus/config.toml`) and project (`<workspace>/ruckus.toml`).
/// Interpolates `${VAR}`, `${VAR:-default}`, `${VAR?}`, and `$$` on the active configuration and selected LLM profiles.
pub fn load_config(
    workspace: &Path,
    explicit_path: Option<&Path>,
    requested_profile: Option<&str>,
) -> anyhow::Result<(RuckusConfig, ConfigLocations)> {
    load_config_with_env(
        workspace,
        explicit_path,
        requested_profile,
        &|key| std::env::var(key).ok(),
    )
}

pub fn load_config_with_env(
    workspace: &Path,
    explicit_path: Option<&Path>,
    requested_profile: Option<&str>,
    env_lookup: &dyn Fn(&str) -> Option<String>,
) -> anyhow::Result<(RuckusConfig, ConfigLocations)> {
    let global_path = global_config_path();
    let project_path = project_config_path(workspace);
    let mut loaded_files = Vec::new();
    let mut merged = toml::Value::Table(toml::map::Map::new());
    let has_myllm = env_lookup("EZ_MYLLM_BASE_URL").is_some_and(|v| !v.trim().is_empty());
    if has_myllm {
        merge_toml(&mut merged, toml::from_str(MYLLM_PROFILE_TOML)?);
    }

    if let Some(path) = explicit_path {
        let raw = std::fs::read_to_string(path)
            .with_context(|| format!("Failed to read config file '{}'", path.display()))?;
        let val: toml::Value = toml::from_str(&raw)
            .with_context(|| format!("Failed to parse TOML in '{}'", path.display()))?;
        merge_toml(&mut merged, val);
        loaded_files.push(path.to_path_buf());
    } else {
        let system_path = Path::new(SYSTEM_CONFIG_PATH);
        if system_path.exists() {
            let raw = std::fs::read_to_string(system_path)
                .with_context(|| format!("Failed to read system config '{SYSTEM_CONFIG_PATH}'"))?;
            let val: toml::Value = toml::from_str(&raw)
                .with_context(|| format!("Failed to parse TOML in '{SYSTEM_CONFIG_PATH}'"))?;
            merge_toml(&mut merged, val);
            loaded_files.push(system_path.to_path_buf());
        }
        if let Some(gp) = &global_path
            && gp.exists()
        {
            let raw = std::fs::read_to_string(gp)
                .with_context(|| format!("Failed to read global config '{}'", gp.display()))?;
            let val: toml::Value = toml::from_str(&raw)
                .with_context(|| format!("Failed to parse TOML in '{}'", gp.display()))?;
            merge_toml(&mut merged, val);
            loaded_files.push(gp.clone());
        }
        if project_path.exists() {
            let raw = std::fs::read_to_string(&project_path)
                .with_context(|| format!("Failed to read project config '{}'", project_path.display()))?;
            let val: toml::Value = toml::from_str(&raw)
                .with_context(|| format!("Failed to parse TOML in '{}'", project_path.display()))?;
            merge_toml(&mut merged, val);
            loaded_files.push(project_path.clone());
        }
    }

    if has_myllm && !names_a_default_llm(&merged) {
        merge_toml(
            &mut merged,
            toml::from_str(&format!("[agent]\ndefault_llm = \"{MYLLM_PROFILE}\""))?,
        );
    }

    // Determine active LLM profile(s) before interpolating `[llms.*]` so unset secrets
    // in unused profiles do not fail interpolation.
    let active_default_llm = requested_profile
        .map(str::to_string)
        .or_else(|| {
            merged
                .get("agent")
                .and_then(|a| a.get("default_llm"))
                .and_then(|v| v.as_str())
                .map(|s| interpolate_string(s, "agent.default_llm", env_lookup))
                .transpose()
                .ok()
                .flatten()
        })
        .unwrap_or_else(|| "default".to_string());

    let active_subagent_llm = merged
        .get("agent")
        .and_then(|a| a.get("subagent_llm"))
        .and_then(|v| v.as_str())
        .and_then(|s| interpolate_string(s, "agent.subagent_llm", env_lookup).ok())
        .filter(|s| !s.is_empty());

    let mut active_profiles = vec![active_default_llm];
    if let Some(sub) = active_subagent_llm {
        active_profiles.push(sub);
    }

    interpolate_root_toml(&mut merged, &active_profiles, env_lookup)?;

    let mut cfg: RuckusConfig = merged
        .try_into()
        .context("Failed to deserialize Ruckus configuration")?;

    // Normalize empty strings from `${VAR?}` into `None` on optional fields.
    cfg.agent.name = non_empty(cfg.agent.name);
    cfg.agent.system_prompt = non_empty(cfg.agent.system_prompt);
    cfg.agent.subagent_llm = non_empty(cfg.agent.subagent_llm);
    cfg.tools.web.search.tavily_api_key = non_empty(cfg.tools.web.search.tavily_api_key);
    cfg.tools.web.search.brave_api_key = non_empty(cfg.tools.web.search.brave_api_key);
    cfg.tools.web.search.searxng_url = non_empty(cfg.tools.web.search.searxng_url);
    cfg.tools.a2a.bearer_token = non_empty(cfg.tools.a2a.bearer_token);
    cfg.server.url = non_empty(cfg.server.url);
    cfg.server.token = non_empty(cfg.server.token);

    if let Some(mut llm) = cfg.llm.take() {
        llm.api_key = non_empty(llm.api_key);
        cfg.llms.entry("default".to_string()).or_insert(llm);
    }
    for profile in cfg.llms.values_mut() {
        profile.api_key = non_empty(profile.api_key.clone());
    }

    Ok((
        cfg,
        ConfigLocations { loaded_files },
    ))
}

/// Whether the configuration files choose a default model themselves.
fn names_a_default_llm(merged: &toml::Value) -> bool {
    let has = |table: &str, key: &str| merged.get(table).and_then(|t| t.get(key)).is_some();
    has("agent", "default_llm") || has("llms", "default") || merged.get("llm").is_some()
}

impl RuckusConfig {
    /// Resolve the effective LLM profile by name, falling back to env vars and defaults.
    pub fn resolve_llm_profile(&self, profile_name: Option<&str>) -> anyhow::Result<LlmProfileConfig> {
        let name = profile_name.unwrap_or(&self.agent.default_llm);
        if let Some(found) = self.llms.get(name) {
            return Ok(found.clone());
        }
        // If user explicitly asked for a non-default profile that doesn't exist, fail clearly.
        if profile_name.is_some() || name != "default" {
            let available: Vec<&str> = self.llms.keys().map(String::as_str).collect();
            bail!(
                "LLM profile '{name}' not found in config (available: {})",
                if available.is_empty() {
                    "<none>".to_string()
                } else {
                    available.join(", ")
                }
            );
        }
        Ok(LlmProfileConfig {
            base_url: env_non_empty("OPENAI_BASE_URL")
                .unwrap_or_else(|| "https://api.openai.com/v1".to_string()),
            api_key: env_non_empty("OPENAI_API_KEY"),
            model: env_non_empty("RUCKUS_MODEL").unwrap_or_else(|| "gpt-4o".to_string()),
            ..Default::default()
        })
    }

    pub fn redacted(&self) -> Self {
        let mut copy = self.clone();
        for p in copy.llms.values_mut() {
            if p.api_key.is_some() {
                p.api_key = Some("***REDACTED***".to_string());
            }
            for (k, v) in p.extra_headers.iter_mut() {
                let lower = k.to_ascii_lowercase();
                if lower.contains("auth") || lower.contains("key") || lower.contains("token") {
                    *v = "***REDACTED***".to_string();
                }
            }
        }
        if copy.tools.web.search.tavily_api_key.is_some() {
            copy.tools.web.search.tavily_api_key = Some("***REDACTED***".to_string());
        }
        if copy.tools.web.search.brave_api_key.is_some() {
            copy.tools.web.search.brave_api_key = Some("***REDACTED***".to_string());
        }
        if copy.tools.a2a.bearer_token.is_some() {
            copy.tools.a2a.bearer_token = Some("***REDACTED***".to_string());
        }
        if copy.server.token.is_some() {
            copy.server.token = Some("***REDACTED***".to_string());
        }
        copy
    }
}

/// Deep-merge `overlay` into `base`. Tables merge recursively; scalars and arrays overwrite.
pub fn merge_toml(base: &mut toml::Value, overlay: toml::Value) {
    match (base, overlay) {
        (toml::Value::Table(base_map), toml::Value::Table(overlay_map)) => {
            for (k, v) in overlay_map {
                match base_map.get_mut(&k) {
                    Some(existing) => merge_toml(existing, v),
                    None => {
                        base_map.insert(k, v);
                    }
                }
            }
        }
        (slot, new_val) => *slot = new_val,
    }
}

fn interpolate_root_toml(
    root: &mut toml::Value,
    active_profiles: &[String],
    env_lookup: &dyn Fn(&str) -> Option<String>,
) -> anyhow::Result<()> {
    let Some(table) = root.as_table_mut() else {
        return Ok(());
    };
    for (k, v) in table.iter_mut() {
        if k == "llms"
            && let Some(llms_tbl) = v.as_table_mut()
        {
            for (profile_name, profile_val) in llms_tbl.iter_mut() {
                if active_profiles.iter().any(|p| p == profile_name) {
                    interpolate_value(profile_val, &format!("llms.{profile_name}"), env_lookup)?;
                }
            }
            continue;
        }
        interpolate_value(v, k, env_lookup)?;
    }
    Ok(())
}

fn interpolate_value(
    val: &mut toml::Value,
    path: &str,
    env_lookup: &dyn Fn(&str) -> Option<String>,
) -> anyhow::Result<()> {
    match val {
        toml::Value::String(s) => {
            *s = interpolate_string(s, path, env_lookup)?;
        }
        toml::Value::Array(items) => {
            for (i, item) in items.iter_mut().enumerate() {
                interpolate_value(item, &format!("{path}[{i}]"), env_lookup)?;
            }
        }
        toml::Value::Table(map) => {
            for (k, v) in map.iter_mut() {
                interpolate_value(v, &format!("{path}.{k}"), env_lookup)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Interpolate environment variables in a single string:
/// - `$$` -> literal `$`
/// - `${VAR}` -> required env var (errors if unset or empty)
/// - `${VAR:-default}` -> env var if set and non-empty, else `default`
/// - `${VAR?}` -> env var if set and non-empty, else `""` (becomes `None` for optional fields)
pub fn interpolate_string(
    input: &str,
    key_path: &str,
    env_lookup: &dyn Fn(&str) -> Option<String>,
) -> anyhow::Result<String> {
    let mut out = String::with_capacity(input.len());
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;

    while i < chars.len() {
        if chars[i] == '$' {
            if i + 1 < chars.len() && chars[i + 1] == '$' {
                out.push('$');
                i += 2;
                continue;
            }
            if i + 1 < chars.len() && chars[i + 1] == '{' {
                let start = i + 2;
                let mut end = start;
                while end < chars.len() && chars[end] != '}' {
                    end += 1;
                }
                if end >= chars.len() {
                    bail!("Unclosed '${{' interpolation in config key '{key_path}'");
                }
                let expr: String = chars[start..end].iter().collect();
                let resolved = eval_expr(&expr, key_path, env_lookup)?;
                out.push_str(&resolved);
                i = end + 1;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }

    Ok(out)
}

fn eval_expr(
    expr: &str,
    key_path: &str,
    env_lookup: &dyn Fn(&str) -> Option<String>,
) -> anyhow::Result<String> {
    if let Some((var, default_val)) = expr.split_once(":-") {
        let var = var.trim();
        validate_var_name(var, key_path)?;
        return Ok(match env_lookup(var) {
            Some(v) if !v.is_empty() => v,
            _ => default_val.to_string(),
        });
    }
    if let Some(var) = expr.strip_suffix('?') {
        let var = var.trim();
        validate_var_name(var, key_path)?;
        return Ok(env_lookup(var).unwrap_or_default());
    }
    let var = expr.trim();
    validate_var_name(var, key_path)?;
    match env_lookup(var) {
        Some(v) if !v.is_empty() => Ok(v),
        _ => bail!(
            "Missing required environment variable '{var}' referenced by config key '{key_path}' \
             (use '${{{var}:-default}}' for a fallback or '${{{var}?}}' if optional)"
        ),
    }
}

fn validate_var_name(var: &str, key_path: &str) -> anyhow::Result<()> {
    if var.is_empty()
        || !var
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        bail!("Invalid environment variable name '{var}' in config key '{key_path}'");
    }
    Ok(())
}

/// Set a dotted key (e.g. `llms.default.model` or `tools.local.require_shell_approval`) in a TOML file,
/// preserving `${VAR}` interpolation syntax verbatim on disk.
pub fn set_dotted_key(path: &Path, dotted_key: &str, raw_value: &str) -> anyhow::Result<()> {
    // The per-user file may hold keys and be shared; a project's file belongs to its repository.
    let per_user = global_config_path().as_deref() == Some(path);
    let _lock = per_user.then(|| paths::lock_for(path)).transpose()?;
    let mut root: toml::Value = if path.exists() {
        let raw = std::fs::read_to_string(path)?;
        toml::from_str(&raw)?
    } else {
        toml::Value::Table(toml::map::Map::new())
    };

    let parsed_val = parse_cli_toml_value(raw_value);
    let segments: Vec<&str> = dotted_key.split('.').filter(|s| !s.is_empty()).collect();
    if segments.is_empty() {
        bail!("Config key cannot be empty");
    }

    let mut cur = &mut root;
    for seg in &segments[..segments.len() - 1] {
        let tbl = cur
            .as_table_mut()
            .ok_or_else(|| anyhow::anyhow!("Parent path before '{seg}' is not a TOML table"))?;
        cur = tbl
            .entry((*seg).to_string())
            .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
    }
    let last = segments[segments.len() - 1];
    let tbl = cur
        .as_table_mut()
        .ok_or_else(|| anyhow::anyhow!("Target parent for '{last}' is not a TOML table"))?;
    tbl.insert(last.to_string(), parsed_val);

    paths::write_atomic(path, toml::to_string_pretty(&root)?.as_bytes(), per_user)?;
    Ok(())
}

/// Save an LLM profile in the per-user config file and make it the default. Values are stored
/// literally (a `$` is escaped), so a key is never taken for an interpolation.
pub fn store_llm_profile(
    path: &Path,
    name: &str,
    base_url: &str,
    model: &str,
    api_key: Option<&str>,
) -> anyhow::Result<()> {
    let _lock = paths::lock_for(path)?;
    let mut root = if path.exists() {
        let raw = std::fs::read_to_string(path)
            .with_context(|| format!("Failed to read '{}'", path.display()))?;
        toml::from_str(&raw)
            .with_context(|| format!("Failed to parse TOML in '{}'", path.display()))?
    } else {
        toml::Value::Table(toml::map::Map::new())
    };

    let literal = |s: &str| toml::Value::String(s.replace('$', "$$"));
    let mut profile = toml::map::Map::new();
    profile.insert("base_url".into(), literal(base_url));
    profile.insert("model".into(), literal(model));
    profile.insert("api_key".into(), literal(api_key.unwrap_or_default()));
    profile.insert("no_auth".into(), toml::Value::Boolean(api_key.is_none()));

    let nest = |key: &str, value: toml::Value| {
        let mut table = toml::map::Map::new();
        table.insert(key.to_string(), value);
        toml::Value::Table(table)
    };
    merge_toml(&mut root, nest("llms", nest(name, toml::Value::Table(profile))));
    merge_toml(&mut root, nest("agent", nest("default_llm", literal(name))));

    paths::write_atomic(path, toml::to_string_pretty(&root)?.as_bytes(), true)?;
    Ok(())
}

fn parse_cli_toml_value(raw: &str) -> toml::Value {
    if raw == "true" {
        return toml::Value::Boolean(true);
    }
    if raw == "false" {
        return toml::Value::Boolean(false);
    }
    if let Ok(i) = raw.parse::<i64>() {
        return toml::Value::Integer(i);
    }
    if raw.contains('.')
        && let Ok(f) = raw.parse::<f64>()
    {
        return toml::Value::Float(f);
    }
    if raw.starts_with('[')
        && let Ok(v) = toml::from_str::<toml::Value>(&format!("v = {raw}"))
        && let Some(inner) = v.get("v")
    {
        return inner.clone();
    }
    toml::Value::String(raw.to_string())
}

pub fn default_template_toml() -> &'static str {
    r#"# Ruckus Coding Agent Configuration
#
# Environment variable interpolation syntax:
#   ${VAR}          -> required (errors if unset or empty)
#   ${VAR:-default} -> fallback value if unset or empty
#   ${VAR?}         -> optional (becomes empty / unset if not defined)
#   $$              -> literal '$'

[agent]
# name = "my-project"
role = "coding-agent"
max_turns = 32
auto_approve = false
default_llm = "default"
# subagent_llm = "fast"

[llms.default]
base_url = "${OPENAI_BASE_URL:-https://api.openai.com/v1}"
api_key = "${OPENAI_API_KEY?}"
model = "${RUCKUS_MODEL:-gpt-4o}"
# temperature = 0.2
# max_tokens = 8192

# Example local Qwen3 (vLLM / Ollama / llama.cpp) with thinking enabled (`ruckus --profile qwen3 chat`)
[llms.qwen3]
base_url = "${QWEN_BASE_URL:-http://127.0.0.1:11434/v1}"
api_key = "${QWEN_API_KEY?}"
model = "qwen3:32b"
tool_call_format = "auto"

[llms.qwen3.thinking]
enabled = true
wire_mode = "chat_template_kwargs"
parse_inline_tags = true
include_reasoning_in_history = false

# Example Qwen3-Coder using native XML <function=...><parameter=...> tool calls (`ruckus --profile qwen3_coder chat`)
[llms.qwen3_coder]
base_url = "${QWEN_BASE_URL:-http://127.0.0.1:8000/v1}"
api_key = "${QWEN_API_KEY?}"
model = "Qwen/Qwen3-Coder-30B-A3B-Instruct"
tool_call_format = "qwen_xml"

[llms.qwen3_coder.thinking]
enabled = false
parse_inline_tags = true

# Example OpenRouter profile (`ruckus --profile openrouter chat`)
[llms.openrouter]
base_url = "https://openrouter.ai/api/v1"
api_key = "${OPENROUTER_API_KEY}"
model = "anthropic/claude-sonnet-4"

[tools.local]
enabled = true
allow_outside_workspace = false
require_write_approval = false
require_shell_approval = true
default_shell_timeout_secs = 60
max_read_lines = 500
# disabled = ["shell"]

[tools.web]
enabled = true

[tools.web.fetch]
enabled = true
timeout_secs = 20
max_bytes = 2097152
allow_private_ips = false

[tools.web.search]
enabled = true
provider_order = ["tavily", "brave", "searxng"]
tavily_api_key = "${TAVILY_API_KEY?}"
brave_api_key = "${BRAVE_API_KEY?}"
searxng_url = "${SEARXNG_URL?}"

[tools.subagents]
enabled = true

[tools.a2a]
enabled = true
bearer_token = "${RUCKUS_A2A_TOKEN?}"
# [tools.a2a.peers]
# reviewer = "https://ruckus.example.com/a2a/<agent-id>"

[server]
url = "${RUCKUS_SERVER_URL?}"
token = "${RUCKUS_TOKEN?}"
reconnect_delay_secs = 30
"#
}

fn non_empty(opt: Option<String>) -> Option<String> {
    opt.filter(|s| !s.trim().is_empty())
}

fn env_non_empty(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|s| !s.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn interpolates_required_fallback_optional_and_escaped_dollar() {
        let env: HashMap<&str, &str> = HashMap::from([("API_KEY", "sk-secret-123")]);
        let lookup = |k: &str| env.get(k).map(|s| (*s).to_string());

        assert_eq!(
            interpolate_string("Bearer ${API_KEY}", "k", &lookup).unwrap(),
            "Bearer sk-secret-123"
        );
        assert_eq!(
            interpolate_string("${BASE_URL:-https://api.openai.com/v1}", "k", &lookup).unwrap(),
            "https://api.openai.com/v1"
        );
        assert_eq!(
            interpolate_string("${OPTIONAL_KEY?}", "k", &lookup).unwrap(),
            ""
        );
        assert_eq!(
            interpolate_string("cost is $$5", "k", &lookup).unwrap(),
            "cost is $5"
        );

        let err = interpolate_string("${MISSING_REQUIRED}", "llms.default.api_key", &lookup)
            .unwrap_err();
        assert!(err.to_string().contains("MISSING_REQUIRED"));
        assert!(err.to_string().contains("llms.default.api_key"));
    }

    #[test]
    fn merges_layers_and_skips_unused_profile_interpolation() {
        let dir = tempfile::tempdir().unwrap();
        let proj = dir.path().join("ruckus.toml");
        std::fs::write(
            &proj,
            r#"
[agent]
default_llm = "local"
max_turns = 12

[llms.local]
base_url = "${LOCAL_URL:-http://127.0.0.1:11434/v1}"
model = "qwen2.5-coder"

[llms.unused_cloud]
base_url = "https://openrouter.ai/api/v1"
api_key = "${MUST_NOT_FAIL_WHEN_UNUSED}"
model = "claude"

[tools.local]
require_shell_approval = false
disabled = ["grep"]

[tools.web.search]
tavily_api_key = "${TAVILY_KEY?}"
"#,
        )
        .unwrap();

        let env: HashMap<&str, &str> = HashMap::new();
        let lookup = |k: &str| env.get(k).map(|s| (*s).to_string());

        let (cfg, _) = load_config_with_env(dir.path(), Some(&proj), None, &lookup).unwrap();
        assert_eq!(cfg.agent.max_turns, 12);
        assert!(!cfg.tools.local.require_shell_approval);
        assert_eq!(cfg.tools.local.disabled, vec!["grep"]);
        assert_eq!(cfg.tools.web.search.tavily_api_key, None);

        let llm = cfg.resolve_llm_profile(None).unwrap();
        assert_eq!(llm.base_url, "http://127.0.0.1:11434/v1");
        assert_eq!(llm.model, "qwen2.5-coder");

        // Selecting the cloud profile without the required env var SHOULD fail cleanly
        let err = load_config_with_env(dir.path(), Some(&proj), Some("unused_cloud"), &lookup)
            .unwrap_err();
        assert!(err.to_string().contains("MUST_NOT_FAIL_WHEN_UNUSED"));
    }

    #[test]
    fn myllm_is_the_default_only_until_the_user_picks_a_model() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let env: HashMap<&str, &str> = HashMap::from([
            ("EZ_MYLLM_BASE_URL", "http://gateway.test/v1"),
            ("MYLLM_API_KEY", "k"),
        ]);
        let lookup = |k: &str| env.get(k).map(|s| (*s).to_string());

        std::fs::write(&path, "").unwrap();
        let (cfg, _) = load_config_with_env(dir.path(), Some(&path), None, &lookup).unwrap();
        let llm = cfg.resolve_llm_profile(None).unwrap();
        assert_eq!(cfg.agent.default_llm, MYLLM_PROFILE);
        assert_eq!(llm.base_url, "http://gateway.test/v1");
        assert!(llm.has_credentials());

        store_llm_profile(&path, "default", "https://api.test/v1", "m", Some("a$b${X}")).unwrap();
        let (cfg, _) = load_config_with_env(dir.path(), Some(&path), None, &lookup).unwrap();
        let llm = cfg.resolve_llm_profile(None).unwrap();
        assert_eq!(llm.base_url, "https://api.test/v1");
        assert_eq!(llm.api_key.as_deref(), Some("a$b${X}"));

        // Without the gateway, nothing changes.
        std::fs::write(&path, "").unwrap();
        let (cfg, _) = load_config_with_env(dir.path(), Some(&path), None, &|_| None).unwrap();
        assert_eq!(cfg.agent.default_llm, "default");
        assert!(!cfg.llms.contains_key(MYLLM_PROFILE));
    }

    #[test]
    fn set_dotted_key_preserves_env_placeholders() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ruckus.toml");
        set_dotted_key(&path, "llms.default.api_key", "${OPENAI_API_KEY}").unwrap();
        set_dotted_key(&path, "tools.local.require_shell_approval", "false").unwrap();

        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains("${OPENAI_API_KEY}"));
        assert!(raw.contains("require_shell_approval = false"));
    }

    #[test]
    fn default_template_supports_qwen3_and_qwen3_coder_profiles() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ruckus.toml");
        std::fs::write(&path, default_template_toml()).unwrap();

        let env: HashMap<&str, &str> = HashMap::new();
        let lookup = |k: &str| env.get(k).map(|s| (*s).to_string());

        let (cfg, _) = load_config_with_env(dir.path(), Some(&path), Some("qwen3"), &lookup).unwrap();
        let q3 = cfg.resolve_llm_profile(Some("qwen3")).unwrap();
        assert_eq!(q3.tool_call_format, ToolCallFormat::Auto);
        assert_eq!(q3.thinking.enabled, Some(true));

        let (cfg2, _) =
            load_config_with_env(dir.path(), Some(&path), Some("qwen3_coder"), &lookup).unwrap();
        let q3c = cfg2.resolve_llm_profile(Some("qwen3_coder")).unwrap();
        assert_eq!(q3c.tool_call_format, ToolCallFormat::QwenXml);
        assert_eq!(q3c.thinking.enabled, Some(false));
    }
}
