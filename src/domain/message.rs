//! Transcript messages kept independently of Slint and ACP wire types.

use super::{
    Attachment,
    ids::{MessageId, ThreadId, TurnId},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// A PNG screenshot kept with its prompt through queuing and persistence.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Screenshot(Arc<str>);

impl Screenshot {
    // Leave room for base64 expansion, prompt text and ACP framing.
    pub(crate) const MAX_TOTAL_ENCODED_LEN: usize = 6 * 1024 * 1024;
    pub(crate) const MAX_ENCODED_LEN: usize = 4 * 1024 * 1024;

    pub fn from_png(bytes: &[u8]) -> Self {
        Self(STANDARD.encode(bytes).into())
    }

    pub(crate) fn from_base64(data: String) -> Self {
        Self(data.into())
    }

    pub(crate) fn base64(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Screenshot {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Screenshot")
            .field("encoded_len", &self.0.len())
            .finish()
    }
}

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_input: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_output: Option<String>,
}

/// Host-authenticated provenance for a prompt or transcript record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MessageOrigin {
    User,
    Host,
    Agent {
        thread: ThreadId,
        title: String,
        role: Option<String>,
        agent: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerDirection {
    Incoming,
    Outgoing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerStatus {
    Queued,
    Delivered,
    Dropped,
}

/// Stable receipt shared by the sender and recipient records for a peer send.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerMessage {
    pub id: String,
    pub direction: PeerDirection,
    pub recipient_thread: ThreadId,
    pub status: PeerStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<TurnId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// A durable, non-scheduling notice about a peer delivery outcome.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerNotice {
    pub sender_thread: ThreadId,
    pub recipient_thread: ThreadId,
    pub reason: String,
    pub count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after_ms: Option<u64>,
    /// Host wall-clock time is persisted so coalescing survives reconnects.
    #[serde(default)]
    pub started_at_ms: u64,
}

/// Fields supplied by a tool create/update notification. Absent fields leave
/// the existing tool state untouched.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolUpdate {
    pub title: Option<String>,
    pub status: Option<ToolStatus>,
    pub text: Option<String>,
    pub raw_input: Option<String>,
    pub raw_output: Option<String>,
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub screenshots: Vec<Screenshot>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<Attachment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<ToolState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_id: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub host: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<MessageOrigin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer: Option<PeerMessage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_notice: Option<PeerNotice>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_hops: Option<u8>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub peer_chain: Vec<ThreadId>,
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
        screenshots: Vec<Screenshot>,
    },
    Tool {
        stream_id: String,
        text: Option<String>,
        title: Option<String>,
        status: Option<ToolStatus>,
        raw_input: Option<String>,
        raw_output: Option<String>,
    },
}

impl HistoryEntry {
    #[must_use]
    pub fn text(kind: MessageKind, stream_id: Option<String>, text: impl Into<String>) -> Self {
        Self::Text {
            kind,
            stream_id,
            text: text.into(),
            screenshots: Vec::new(),
        }
    }

    #[must_use]
    pub fn tool(stream_id: impl Into<String>, update: ToolUpdate) -> Self {
        Self::Tool {
            stream_id: stream_id.into(),
            text: update.text,
            title: update.title,
            status: update.status,
            raw_input: update.raw_input,
            raw_output: update.raw_output,
        }
    }
}

/// Starts every line of a subagent reply inside a host notice, so the reply
/// can neither imitate a host line nor fill the owner's transcript.
pub(crate) const REPLY_QUOTE: &str = "  > ";

/// A host notice as the chat shows it, without the quoted replies. They stay
/// readable in their own chats.
pub(crate) fn host_notice_text(text: &str) -> String {
    text.split('\n')
        .filter(|line| !line.starts_with(REPLY_QUOTE.trim_end()))
        .collect::<Vec<_>>()
        .join("\n")
}

impl Message {
    pub(crate) fn images(&self) -> impl Iterator<Item = &Screenshot> {
        self.attachments
            .iter()
            .filter_map(Attachment::image)
            .chain(&self.screenshots)
    }

    pub(crate) fn has_content(&self) -> bool {
        !self.text.trim().is_empty() || !self.screenshots.is_empty()
    }

    #[must_use]
    pub fn new(id: MessageId, turn: Option<TurnId>, kind: MessageKind, text: String) -> Self {
        Self {
            id,
            turn,
            kind,
            text,
            screenshots: Vec::new(),
            attachments: Vec::new(),
            tool: None,
            stream_id: None,
            host: false,
            origin: None,
            peer: None,
            peer_notice: None,
            peer_hops: None,
            peer_chain: Vec::new(),
        }
    }

    #[must_use]
    pub fn user(id: MessageId, turn: TurnId, text: String) -> Self {
        Self::new(id, Some(turn), MessageKind::User, text)
    }
}
