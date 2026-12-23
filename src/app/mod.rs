//! The application controller: chat state, ACP segment workers and persistence.

mod controller;
pub(crate) mod workspace_context;
pub mod handoff;
mod opencode_sessions;

pub use controller::{
    AdapterUpdate, AdapterUpdateView, CheckState, UpdatePhase, UpdateState,
    ConfigChoice, ConfigControl, ConfigOption, ConfigSelection, ContextUsage, Controller,
    DiffSnapshot, ForkAnchor, ImportBatchOutcome, ImportRowMark, ImportSession, ImportState,
    LaunchProvider, PermissionId, PermissionView, ReconnectOutcome, SendRejection,
    SessionConfigState, WorkspaceProblem, WorkspaceTarget, login_hint,
};
pub(crate) use controller::{ChildSendOptions, READ_ACTIONS, StartedProcess, ImportCallerKey, ImportConnection, ImportListingError, ImportOwner, SettingsScope};
