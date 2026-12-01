//! Transcript messages kept independently of Slint and ACP wire types.

use super::ids::{MessageId, TurnId};
use serde::{Deserialize, Serialize};

/// What a transcript entry represents. Streaming updates in later tasks merge
/// into an entry through its stable [`MessageId`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageKind {
    User,
    Agent,
    Thinking,
    Plan,
    Tool,
    Compacted,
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

/// One reconciled entry from an adapter's replayed session history. The
/// controller builds these from ACP updates without depending on wire types.
/// Tool updates keep unspecified fields optional so replay merges by tool-call
/// identity without inventing a title or status.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HistoryEntry {
    Text {
        kind: MessageKind,
        stream_id: Option<String>,
        text: String,
    },
    Tool {
        stream_id: String,
        text: Option<String>,
        title: Option<String>,
        status: Option<ToolStatus>,
    },
}

impl HistoryEntry {
    #[must_use]
    pub fn text(kind: MessageKind, stream_id: Option<String>, text: impl Into<String>) -> Self {
        Self::Text {
            kind,
            stream_id,
            text: text.into(),
        }
    }

    #[must_use]
    pub fn tool(
        stream_id: String,
        text: Option<String>,
        title: Option<String>,
        status: Option<ToolStatus>,
    ) -> Self {
        Self::Tool {
            stream_id,
            text,
            title,
            status,
        }
    }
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
