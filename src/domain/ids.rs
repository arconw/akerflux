//! Stable identities and the monotonic allocator persisted with the store.

use serde::{Deserialize, Serialize};
use std::fmt;

macro_rules! stable_id {
    ($name:ident, $prefix:literal) => {
        /// A stable identity that survives row reordering and reloads.
        #[derive(
            Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
        )]
        #[serde(transparent)]
        pub struct $name(u64);

        impl $name {
            #[must_use]
            pub const fn new(value: u64) -> Self {
                Self(value)
            }

            #[must_use]
            pub const fn get(self) -> u64 {
                self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(formatter, "{}{}", $prefix, self.0)
            }
        }
    };
}

stable_id!(ThreadId, "thread-");
stable_id!(SegmentId, "segment-");
stable_id!(MessageId, "message-");
stable_id!(TurnId, "turn-");
stable_id!(QueueEntryId, "queue-");

/// Allocates identities without ever reusing a value. The next value is saved
/// with the store, so deleting the newest row cannot resurrect its ID.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdGenerator {
    next: u64,
}

impl Default for IdGenerator {
    fn default() -> Self {
        Self { next: 1 }
    }
}

impl IdGenerator {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn allocate(&mut self) -> u64 {
        let value = self.next.max(1);
        self.next = value.saturating_add(1);
        value
    }

    #[must_use]
    pub fn thread(&mut self) -> ThreadId {
        ThreadId(self.allocate())
    }

    #[must_use]
    pub fn segment(&mut self) -> SegmentId {
        SegmentId(self.allocate())
    }

    #[must_use]
    pub fn message(&mut self) -> MessageId {
        MessageId(self.allocate())
    }

    #[must_use]
    pub fn turn(&mut self) -> TurnId {
        TurnId(self.allocate())
    }

    #[must_use]
    pub fn queue_entry(&mut self) -> QueueEntryId {
        QueueEntryId(self.allocate())
    }

    /// Moves the allocator past an identity loaded from disk.
    pub fn observe(&mut self, value: u64) {
        self.next = self.next.max(value.saturating_add(1));
    }

    #[must_use]
    pub fn next_value(&self) -> u64 {
        self.next
    }
}
