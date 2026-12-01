//! Transcript messages kept independently of Slint and ACP wire types.

use super::ids::{MessageId, TurnId};
use serde::{Deserialize, Serialize};

/// What a transcript entry represents. Streaming updates in later tasks merge
/// into an entry through its stable [`MessageId`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageKind {
    User,
    Agent,
    Thinking,
    Plan,
    Tool,
    Error,
    Notice,
}

/// Lifecycle of a tool call rendered as a transcript entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    Running,
    Completed,
    Failed,
}

/// Tool-specific fields of a [`MessageKind::Tool`] entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolState {
    pub title: String,
    pub status: ToolStatus,
}

/// One transcript entry. `turn` is the turn that produced it; user prompts and
/// completed-turn anchors share that identity. `stream_id` is the adapter's
/// message or tool-call identity, used to merge deltas and reconcile tools.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub id: MessageId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<TurnId>,
    pub kind: MessageKind,
    #[serde(default)]
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<ToolState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_id: Option<String>,
}

impl Message {
    #[must_use]
    pub fn new(id: MessageId, turn: Option<TurnId>, kind: MessageKind, text: String) -> Self {
        Self {
            id,
            turn,
            kind,
            text,
            tool: None,
            stream_id: None,
        }
    }

    #[must_use]
    pub fn user(id: MessageId, turn: TurnId, text: String) -> Self {
        Self::new(id, Some(turn), MessageKind::User, text)
    }
}
