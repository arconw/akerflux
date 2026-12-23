//! Plain Rust chat state: stable IDs, threads, transcript, queue and turns.
//!
//! Nothing here depends on Slint or ACP wire types. Controllers perform
//! [`thread::TurnEffect`] values and fence stale results with [`TurnTicket`].

pub(crate) mod attachment;
mod ids;
mod message;
mod state;
mod thread;

pub use attachment::{Attachment, AttachmentContent};
pub use ids::{IdGenerator, MessageId, QueueEntryId, SegmentId, ThreadId, TurnId};
pub use message::{
    HistoryEntry, Message, MessageKind, MessageOrigin, PeerDirection, PeerMessage, PeerNotice,
    PeerStatus, Screenshot, ToolState, ToolStatus, ToolUpdate,
};
pub(crate) use message::{REPLY_QUOTE, host_notice_text};
pub use state::ChatState;
pub use thread::{
    ActiveTurn, Branch, CompletedTurn, ContextHandoff, FinishOutcome, FinishedTurn,
    HostPromptOutcome, QueueEntry, QueuedPeerMetadata, Segment, SendNowOutcome, SendOutcome,
    SessionIdentity, SteerAttempt, SteerRequest, StopOutcome, StoppedBy, Subagent, Thread,
    ThreadStatus, TurnEffect, TurnOutcome, TurnTicket,
};
