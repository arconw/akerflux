//! Plain Rust chat state: stable IDs, threads, transcript, queue and turns.
//!
//! Nothing here depends on Slint or ACP wire types. Controllers perform
//! [`thread::TurnEffect`] values and fence stale results with [`TurnTicket`].

mod ids;
mod message;
mod state;
mod thread;

pub use ids::{IdGenerator, MessageId, QueueEntryId, SegmentId, ThreadId, TurnId};
pub use message::{HistoryEntry, Message, MessageKind, ToolState, ToolStatus, ToolUpdate};
pub use state::ChatState;
pub use thread::{
    ActiveTurn, Branch, CompletedTurn, ContextHandoff, FinishOutcome, FinishedTurn, QueueEntry,
    Segment, SendNowOutcome, SendOutcome, StopOutcome, Thread, ThreadStatus, TurnEffect,
    TurnOutcome, TurnTicket,
};
