//! The application controller: chat state, ACP segment workers and persistence.

mod controller;
pub mod handoff;
mod opencode_sessions;

pub use controller::{
    ConfigChoice, ConfigControl, ConfigOption, ConfigSelection, ContextUsage, Controller,
    DiffSnapshot, ForkAnchor, ImportSession, ImportState, LaunchProvider, PermissionId,
    PermissionView, ReconnectOutcome, SendRejection, SessionConfigState, WorkspaceProblem,
    WorkspaceTarget, login_hint,
};
pub(crate) use controller::{ImportCallerKey, ImportListingError, ImportOwner};
