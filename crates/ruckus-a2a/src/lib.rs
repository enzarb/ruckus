pub mod client;
pub mod server;
pub mod types;

pub use client::{A2aClient, register_a2a_tools};
pub use server::{A2aTaskHandler, LocalAgentA2aHandler, a2a_router};
pub use types::{
    A2aMessage, AgentCapabilities, AgentCard, AgentSkill, Artifact, JsonRpcError, JsonRpcRequest,
    JsonRpcResponse, Part, SendMessageParams, SupportedInterface, Task, TaskIdParams, TaskState,
    TaskStatus,
};
