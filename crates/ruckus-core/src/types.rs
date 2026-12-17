use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub id: String,
    pub role: Role,
    #[serde(default)]
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCall>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub created_at: DateTime<Utc>,
}

impl Message {
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            role: Role::System,
            content: content.into(),
            reasoning: None,
            tool_calls: Vec::new(),
            tool_call_id: None,
            name: None,
            created_at: Utc::now(),
        }
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            role: Role::User,
            content: content.into(),
            reasoning: None,
            tool_calls: Vec::new(),
            tool_call_id: None,
            name: None,
            created_at: Utc::now(),
        }
    }

    pub fn assistant(content: impl Into<String>, tool_calls: Vec<ToolCall>) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            role: Role::Assistant,
            content: content.into(),
            reasoning: None,
            tool_calls,
            tool_call_id: None,
            name: None,
            created_at: Utc::now(),
        }
    }

    pub fn assistant_with_reasoning(
        content: impl Into<String>,
        reasoning: Option<String>,
        tool_calls: Vec<ToolCall>,
    ) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            role: Role::Assistant,
            content: content.into(),
            reasoning: reasoning.filter(|r| !r.is_empty()),
            tool_calls,
            tool_call_id: None,
            name: None,
            created_at: Utc::now(),
        }
    }

    pub fn tool_result(
        tool_call_id: impl Into<String>,
        name: impl Into<String>,
        content: impl Into<String>,
    ) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            role: Role::Tool,
            content: content.into(),
            reasoning: None,
            tool_calls: Vec::new(),
            tool_call_id: Some(tool_call_id.into()),
            name: Some(name.into()),
            created_at: Utc::now(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
}

impl Usage {
    pub fn add_assign(&mut self, other: Usage) {
        self.prompt_tokens += other.prompt_tokens;
        self.completion_tokens += other.completion_tokens;
        self.total_tokens += other.total_tokens;
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentEvent {
    TurnStarted {
        session_id: String,
        agent_id: String,
        turn: usize,
    },
    TextDelta {
        session_id: String,
        agent_id: String,
        delta: String,
    },
    ReasoningDelta {
        session_id: String,
        agent_id: String,
        delta: String,
    },
    ToolCallStarted {
        session_id: String,
        agent_id: String,
        call_id: String,
        name: String,
        arguments: Value,
    },
    ToolCallFinished {
        session_id: String,
        agent_id: String,
        call_id: String,
        name: String,
        output: String,
        is_error: bool,
    },
    PermissionRequested {
        session_id: String,
        agent_id: String,
        request_id: String,
        tool_name: String,
        description: String,
        arguments: Value,
    },
    PermissionResolved {
        session_id: String,
        agent_id: String,
        request_id: String,
        approved: bool,
    },
    SubagentSpawned {
        session_id: String,
        parent_agent_id: String,
        subagent_id: String,
        name: String,
        role: String,
        task: String,
        remote_url: Option<String>,
    },
    SubagentStatusChanged {
        session_id: String,
        parent_agent_id: String,
        subagent_id: String,
        status: String,
        summary: Option<String>,
    },
    SubagentMessage {
        session_id: String,
        from_agent_id: String,
        to_agent_id: String,
        content: String,
    },
    TurnFinished {
        session_id: String,
        agent_id: String,
        usage: Usage,
        final_text: String,
    },
    Error {
        session_id: String,
        agent_id: String,
        message: String,
    },
}
