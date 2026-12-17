pub mod fs;
pub mod hashline;
pub mod shell;

use ruckus_core::ToolRegistry;
use serde::{Deserialize, Serialize};

pub use fs::{GlobTool, GrepTool, HashEditTool, ListDirTool, ReadFileTool, WriteFileTool};
pub use hashline::{HashEditError, HashEditOp, apply_hash_edits, format_hashed_lines, line_hash};
pub use shell::ShellTool;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalToolsConfig {
    pub allow_outside_workspace: bool,
    pub require_write_approval: bool,
    pub require_shell_approval: bool,
    pub default_shell_timeout_secs: u64,
    pub max_read_lines: usize,
}

impl Default for LocalToolsConfig {
    fn default() -> Self {
        Self {
            allow_outside_workspace: false,
            require_write_approval: false,
            require_shell_approval: true,
            default_shell_timeout_secs: 60,
            max_read_lines: 500,
        }
    }
}

pub fn register_local_tools(registry: &ToolRegistry, config: LocalToolsConfig) {
    registry.register(ReadFileTool::new(config.clone()));
    registry.register(WriteFileTool::new(config.clone()));
    registry.register(HashEditTool::new(config.clone()));
    registry.register(ListDirTool::new(config.clone()));
    registry.register(GlobTool::new(config.clone()));
    registry.register(GrepTool::new(config.clone()));
    registry.register(ShellTool::new(config));
}
