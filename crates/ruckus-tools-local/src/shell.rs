use std::time::Duration;

use async_trait::async_trait;
use ruckus_core::{Result, RuckusError, Tool, ToolContext, ToolDefinition, ToolOutput};
use serde_json::{Value, json};
use tokio::process::Command;

use crate::LocalToolsConfig;
use crate::fs::resolve_path;

pub struct ShellTool {
    config: LocalToolsConfig,
}

impl ShellTool {
    pub fn new(config: LocalToolsConfig) -> Self {
        Self { config }
    }
}

#[async_trait]
impl Tool for ShellTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "shell".to_string(),
            description: "Execute a shell command in the workspace and capture stdout/stderr.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "command": { "type": "string", "description": "Shell command to run via sh -c" },
                    "cwd": { "type": "string", "description": "Working directory relative to workspace root" },
                    "timeout_secs": { "type": "integer", "minimum": 1, "maximum": 600 }
                },
                "required": ["command"]
            }),
        }
    }

    fn requires_approval(&self, _args: &Value) -> bool {
        self.config.require_shell_approval
    }

    fn approval_description(&self, args: &Value) -> String {
        let cmd = args
            .get("command")
            .and_then(|v| v.as_str())
            .unwrap_or("<missing>");
        format!("Run shell command: `{cmd}`")
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput> {
        let cmd_str = args
            .get("command")
            .and_then(|v| v.as_str())
            .ok_or_else(|| RuckusError::Tool {
                tool: "shell".to_string(),
                message: "missing 'command'".to_string(),
            })?;
        let cwd = match args.get("cwd").and_then(|v| v.as_str()) {
            Some(dir) => resolve_path(
                &ctx.workspace_root,
                dir,
                self.config.allow_outside_workspace,
            )?,
            None => ctx.workspace_root.clone(),
        };
        let timeout_secs = args
            .get("timeout_secs")
            .and_then(|v| v.as_u64())
            .unwrap_or(self.config.default_shell_timeout_secs);

        let fut = Command::new("sh")
            .arg("-c")
            .arg(cmd_str)
            .current_dir(cwd)
            .stdin(std::process::Stdio::null())
            .output();

        let output = tokio::select! {
            _ = ctx.cancel_token.cancelled() => return Err(RuckusError::Cancelled),
            res = tokio::time::timeout(Duration::from_secs(timeout_secs), fut) => {
                match res {
                    Ok(Ok(out)) => out,
                    Ok(Err(e)) => return Err(RuckusError::Io(e)),
                    Err(_) => return Ok(ToolOutput::err(format!("Command timed out after {timeout_secs}s"))),
                }
            }
        };

        let code = output.status.code().unwrap_or(-1);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let mut combined = format!("exit_code: {code}\n");
        if !stdout.is_empty() {
            combined.push_str("stdout:\n");
            combined.push_str(&truncate(&stdout, 32_000));
            combined.push('\n');
        }
        if !stderr.is_empty() {
            combined.push_str("stderr:\n");
            combined.push_str(&truncate(&stderr, 16_000));
            combined.push('\n');
        }

        if output.status.success() {
            Ok(ToolOutput::ok_with_metadata(
                combined,
                json!({ "exit_code": code }),
            ))
        } else {
            Ok(ToolOutput {
                content: combined,
                is_error: true,
                metadata: Some(json!({ "exit_code": code })),
            })
        }
    }
}

fn truncate(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...\n[truncated {} bytes]", &s[..end], s.len() - end)
}
