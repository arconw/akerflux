//! ACP v1 client: process lifecycle, JSON-RPC framing and request correlation.
//!
//! The transport keeps wire types in [`wire`], owns the adapter process and
//! exposes ordered events. It never depends on Slint and never logs prompt or
//! environment payloads.

mod error;
mod transport;

pub mod wire;

pub use error::{CloseReason, Error, EventRecvError, ProtocolError, Result, RpcError};
pub use transport::{
    ClientRequest, Connection, DiagnosticSnapshot, Event, Launch, MAX_FRAME_BYTES, ResponseEvent,
};

pub use wire::{
    AGENT_METHOD_NAMES, AgentCapabilities, AuthMethod, CancelNotification, ClientCapabilities,
    ContentBlock, Implementation, InitializeRequest, InitializeResponse, LegacyCurrentModelUpdate,
    LegacySessionModel, LegacySessionModelState, ListSessionsRequest, ListSessionsResponse,
    LoadSessionRequest, LoadSessionResponse, McpServer, McpServerStdio, NewSessionRequest,
    NewSessionResponse, PermissionOption, PromptRequest, PromptResponse, ProtocolVersion,
    RequestId, RequestPermissionOutcome, RequestPermissionRequest, RequestPermissionResponse,
    ResumeSessionRequest, ResumeSessionResponse, SelectedPermissionOutcome, SessionCapabilities,
    SessionId, SessionInfo, SessionListCapabilities, SessionNotification, SessionSetup,
    SessionUpdate, SteeringResponse, StopReason, TextContent, ToolCall, ToolCallUpdate,
};
