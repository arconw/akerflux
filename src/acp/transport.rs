//! Newline-delimited JSON-RPC over a child process's stdio.

use crate::acp::error::{CloseReason, Error, ProtocolError, Result, RpcError};
use crate::acp::wire::{
    RequestId, RequestPermissionRequest, RequestPermissionResponse, SessionNotification,
};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::unix::process::CommandExt;

/// How long shutdown waits for a child to exit after stdin closes.
const SHUTDOWN_GRACE: Duration = Duration::from_millis(500);
/// Maximum time shutdown waits for an I/O thread to finish after terminating
/// the adapter process group.
const IO_JOIN_TIMEOUT: Duration = Duration::from_secs(1);
/// Maximum time a caller may block waiting for the writer to accept a message.
const WRITE_ACK_TIMEOUT: Duration = Duration::from_secs(5);
/// Hard cap on a single inbound JSON-RPC frame.
pub const MAX_FRAME_BYTES: usize = 8 * 1024 * 1024;
/// Per-line cap for retained stderr diagnostics.
const STDERR_LINE_CHARS: usize = 512;
/// Bytes read from a stderr line before the remainder is discarded.
const STDERR_LINE_BYTES: usize = STDERR_LINE_CHARS * 4;
/// Number of retained stderr lines.
const STDERR_MAX_LINES: usize = 64;
/// Total bytes retained across stderr diagnostics.
const STDERR_MAX_BYTES: usize = 8 * 1024;

/// A child process launch configuration split into executable, arguments and
/// environment overrides. Values are never joined into a shell command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    pub command: PathBuf,
    pub args: Vec<OsString>,
    pub env: Vec<(OsString, OsString)>,
    pub cwd: Option<PathBuf>,
}

impl Launch {
    #[must_use]
    pub fn new(command: impl Into<PathBuf>) -> Self {
        Self {
            command: command.into(),
            args: Vec::new(),
            env: Vec::new(),
            cwd: None,
        }
    }

    #[must_use]
    pub fn current_dir(mut self, cwd: impl Into<PathBuf>) -> Self {
        self.cwd = Some(cwd.into());
        self
    }

    #[must_use]
    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    #[must_use]
    pub fn arg(self, arg: impl Into<OsString>) -> Self {
        self.args([arg])
    }

    #[must_use]
    pub fn envs<I, K, V>(mut self, env: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<OsString>,
        V: Into<OsString>,
    {
        self.env.extend(
            env.into_iter()
                .map(|(key, value)| (key.into(), value.into())),
        );
        self
    }

    #[must_use]
    pub fn env(self, key: impl Into<OsString>, value: impl Into<OsString>) -> Self {
        self.envs([(key, value)])
    }
}

/// An inbound request from the adapter that expects a client response.
#[derive(Debug)]
pub struct ClientRequest {
    method: String,
    params: Value,
    responder: Responder,
}

impl ClientRequest {
    #[must_use]
    pub fn method(&self) -> &str {
        &self.method
    }

    #[must_use]
    pub fn params(&self) -> &Value {
        &self.params
    }

    /// Decodes the request as a permission request.
    pub fn permission_request(&self) -> Result<RequestPermissionRequest> {
        serde_json::from_value(self.params.clone()).map_err(|error| Error::InvalidResponse {
            method: self.method.clone(),
            message: schema_error(&error),
        })
    }

    /// Answers the request with a JSON value.
    pub fn respond_value(self, result: Value) -> Result<()> {
        self.responder.respond(Ok(result))
    }

    /// Answers the request with a JSON-RPC error.
    pub fn respond_error(self, error: RpcError) -> Result<()> {
        self.responder.respond(Err(error))
    }

    /// Answers with the standard method-not-found error.
    pub fn respond_method_not_found(self) -> Result<()> {
        self.respond_error(RpcError::method_not_found())
    }

    /// Answers a permission request with the user's decision.
    pub fn respond_permission(
        self,
        outcome: crate::acp::wire::RequestPermissionOutcome,
    ) -> Result<()> {
        let response = RequestPermissionResponse::new(outcome);
        let value = serde_json::to_value(response).map_err(|error| Error::InvalidArgument {
            message: format!("could not encode permission response: {error}"),
        })?;
        self.respond_value(value)
    }
}

/// Events produced by the transport in wire order.
#[derive(Debug)]
pub enum Event {
    /// A `session/update` notification from the adapter.
    SessionUpdate(Box<SessionNotification>),
    /// A legacy `current_model_update` notification from an adapter that still
    /// uses the pre-`configOptions` model field.
    LegacyCurrentModelUpdate(Box<crate::acp::wire::LegacyCurrentModelUpdate>),
    /// A request from the adapter that needs a client response.
    ClientRequest(ClientRequest),
    /// A malformed message that did not stop the connection.
    ProtocolError(ProtocolError),
    /// The terminal response of a request started with
    /// [`Connection::start_request`]. It follows every update the adapter
    /// emitted before answering.
    Response(ResponseEvent),
    /// The connection stopped.
    Closed(CloseReason),
}

/// A response delivered on the ordered event stream.
#[derive(Debug)]
pub struct ResponseEvent {
    pub id: RequestId,
    pub result: std::result::Result<Value, RpcError>,
}

/// Ordered delivery queue shared by the reader and all callers. Events are
/// kept in wire order. Control requests move earlier events into the backlog
/// before resolving so they stay ahead of later messages on the stream.
#[derive(Default)]
struct EventState {
    backlog: VecDeque<Event>,
    events: VecDeque<Event>,
    closed: bool,
}

struct EventQueue {
    state: Mutex<EventState>,
    ready: Condvar,
}

impl EventQueue {
    fn new() -> Self {
        Self {
            state: Mutex::new(EventState::default()),
            ready: Condvar::new(),
        }
    }

    /// Appends an event unless the stream is already closed. Closure and the
    /// terminal `Closed` event happen under one lock, so no event can be
    /// queued after it.
    fn push(&self, event: Event) -> bool {
        let mut state = lock(&self.state);
        if state.closed {
            return false;
        }
        state.events.push_back(event);
        drop(state);
        self.ready.notify_all();
        true
    }

    fn drain_to_backlog(&self) {
        let mut state = lock(&self.state);
        while let Some(event) = state.events.pop_front() {
            state.backlog.push_back(event);
        }
        drop(state);
        self.ready.notify_all();
    }

    fn discard_config_updates(&self, session_id: &str) {
        let current = |event: &Event| {
            !matches!(event, Event::SessionUpdate(update)
                if update.session_id.to_string() == session_id
                    && matches!(update.update, crate::acp::wire::SessionUpdate::ConfigOptionUpdate(_)))
        };
        let mut state = lock(&self.state);
        state.backlog.retain(current);
        state.events.retain(current);
    }

    /// Marks the stream closed and enqueues `event` as its final item. Returns
    /// `false` when another caller already closed the stream.
    fn close_with(&self, event: Event) -> bool {
        let mut state = lock(&self.state);
        if state.closed {
            return false;
        }
        state.closed = true;
        state.events.push_back(event);
        drop(state);
        self.ready.notify_all();
        true
    }

    fn recv(&self, timeout: Duration) -> std::result::Result<Event, crate::acp::EventRecvError> {
        let deadline = Instant::now() + timeout;
        let mut state = lock(&self.state);
        loop {
            if let Some(event) = state.backlog.pop_front() {
                return Ok(event);
            }
            if let Some(event) = state.events.pop_front() {
                return Ok(event);
            }
            if state.closed {
                return Err(crate::acp::EventRecvError::Closed);
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(crate::acp::EventRecvError::Timeout);
            }
            let (next, _) = self
                .ready
                .wait_timeout(state, deadline - now)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state = next;
        }
    }
}

/// Bounded stderr diagnostics retained for explicit inspection.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiagnosticSnapshot {
    pub lines: Vec<String>,
    pub truncated: bool,
}

impl DiagnosticSnapshot {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }
}

#[derive(Default)]
struct Diagnostics {
    lines: VecDeque<String>,
    bytes: usize,
    truncated: bool,
}

impl Diagnostics {
    fn push(&mut self, bytes: &[u8], read_truncated: bool) {
        let text = String::from_utf8_lossy(bytes);
        let line = text.trim_end_matches(['\n', '\r']);
        let mut retained: String = line.chars().take(STDERR_LINE_CHARS).collect();
        if read_truncated || retained.chars().count() < line.chars().count() {
            retained.push('…');
            self.truncated = true;
        }
        self.bytes += retained.len();
        self.lines.push_back(retained);
        while self.lines.len() > STDERR_MAX_LINES || self.bytes > STDERR_MAX_BYTES {
            if let Some(line) = self.lines.pop_front() {
                self.bytes = self.bytes.saturating_sub(line.len());
                self.truncated = true;
            } else {
                break;
            }
        }
    }

    fn snapshot(&self) -> DiagnosticSnapshot {
        DiagnosticSnapshot {
            lines: self.lines.iter().cloned().collect(),
            truncated: self.truncated,
        }
    }
}

enum PendingResult {
    Value(Value),
    Error(RpcError),
    Closed(String),
}

enum PendingCall {
    Blocking {
        sender: mpsc::Sender<PendingResult>,
        config_session: Option<String>,
    },
    Streaming,
}

struct WriteCommand {
    payload: Vec<u8>,
    ack: mpsc::Sender<std::result::Result<(), String>>,
}

struct Shared {
    child: Mutex<Option<Child>>,
    write_tx: Mutex<Option<mpsc::Sender<WriteCommand>>>,
    pending: Mutex<HashMap<RequestId, PendingCall>>,
    events: EventQueue,
    stderr: Mutex<Diagnostics>,
    next_id: AtomicI64,
    protocol_errors: AtomicU64,
    closed: AtomicBool,
    shutting_down: AtomicBool,
}

impl Shared {
    /// Queues a message for the writer thread and waits for it to be written
    /// no later than `deadline`. A child that stops reading can therefore
    /// never block the caller past its own timeout.
    fn write_json_until(
        &self,
        value: &Value,
        deadline: Instant,
        method: &str,
        timeout: Duration,
    ) -> Result<()> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(Error::Disconnected {
                message: "connection is closed".into(),
            });
        }
        let mut payload = serde_json::to_vec(value).map_err(|error| Error::InvalidArgument {
            message: format!("could not encode JSON-RPC message: {error}"),
        })?;
        payload.push(b'\n');
        let sender = lock(&self.write_tx)
            .clone()
            .ok_or_else(|| Error::Disconnected {
                message: "adapter stdin is closed".into(),
            })?;
        let (ack, ack_rx) = mpsc::channel();
        sender
            .send(WriteCommand { payload, ack })
            .map_err(|_| Error::Disconnected {
                message: "adapter stdin writer stopped".into(),
            })?;
        match ack_rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(Ok(())) => Ok(()),
            Ok(Err(message)) => {
                self.abort(CloseReason::WriteError(message.clone()));
                Err(Error::Io {
                    context: "writing ACP message",
                    message,
                })
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.abort(CloseReason::WriteError(
                    "adapter did not read the message before the deadline".into(),
                ));
                Err(Error::Timeout {
                    method: method.to_owned(),
                    after: timeout,
                })
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(Error::Disconnected {
                message: "adapter stdin writer stopped".into(),
            }),
        }
    }

    fn write_json(&self, value: &Value) -> Result<()> {
        self.write_json_until(
            value,
            Instant::now() + WRITE_ACK_TIMEOUT,
            "notification",
            WRITE_ACK_TIMEOUT,
        )
    }

    fn write_response(
        &self,
        id: &RequestId,
        result: std::result::Result<Value, RpcError>,
    ) -> Result<()> {
        let message = match result {
            Ok(value) => json!({ "jsonrpc": "2.0", "id": id, "result": value }),
            Err(error) => json!({ "jsonrpc": "2.0", "id": id, "error": error }),
        };
        self.write_json(&message)
    }

    fn complete(&self, id: RequestId, result: PendingResult) {
        match lock(&self.pending).remove(&id) {
            Some(PendingCall::Blocking {
                sender,
                config_session,
            }) => {
                if let Some(session_id) = config_session
                    && matches!(&result, PendingResult::Value(value)
                        if value.get("configOptions").is_some_and(Value::is_array))
                {
                    // This response replaces earlier snapshots for the session.
                    // The reader has not queued any notifications after it yet.
                    self.events.discard_config_updates(&session_id);
                }
                let _ = sender.send(result);
            }
            Some(PendingCall::Streaming) => {
                let result = match result {
                    PendingResult::Value(value) => Ok(value),
                    PendingResult::Error(error) => Err(error),
                    PendingResult::Closed(_) => return,
                };
                self.send_event(Event::Response(ResponseEvent { id, result }));
            }
            None => {}
        }
    }

    fn fail_pending(&self) {
        let pending = std::mem::take(&mut *lock(&self.pending));
        for (_, call) in pending {
            if let PendingCall::Blocking { sender, .. } = call {
                let _ = sender.send(PendingResult::Closed("adapter connection closed".into()));
            }
        }
    }

    fn send_event(&self, event: Event) {
        self.events.push(event);
    }

    fn close(&self, reason: CloseReason) {
        self.closed.store(true, Ordering::SeqCst);
        let _ = lock(&self.write_tx).take();
        self.fail_pending();
        if !self.shutting_down.load(Ordering::SeqCst) {
            self.send_closed_once(reason);
        }
    }

    /// Closes the connection and kills the child so blocked I/O stops.
    fn abort(&self, reason: CloseReason) {
        self.closed.store(true, Ordering::SeqCst);
        let _ = lock(&self.write_tx).take();
        self.fail_pending();
        if let Some(mut child) = lock(&self.child).take() {
            terminate_child(&mut child);
        }
        if !self.shutting_down.load(Ordering::SeqCst) {
            self.send_closed_once(reason);
        }
    }

    fn send_closed_once(&self, reason: CloseReason) {
        self.events.close_with(Event::Closed(reason));
    }

    fn protocol_error(&self, message: impl Into<String>) {
        let count = self.protocol_errors.fetch_add(1, Ordering::SeqCst) + 1;
        self.send_event(Event::ProtocolError(ProtocolError {
            message: message.into(),
            count,
        }));
    }

    fn handle_incoming(self: &Arc<Self>, bytes: &[u8]) {
        let value: Value = match serde_json::from_slice(bytes) {
            Ok(value) => value,
            Err(_) => {
                self.protocol_error("malformed JSON-RPC message");
                return;
            }
        };
        let Some(object) = value.as_object() else {
            self.protocol_error("JSON-RPC message is not an object");
            return;
        };
        if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            self.protocol_error("JSON-RPC message lacks jsonrpc 2.0");
            return;
        }

        if let Some(method) = object.get("method").and_then(Value::as_str) {
            let params = object.get("params").cloned().unwrap_or(Value::Null);
            if let Some(id_value) = object.get("id") {
                let id = match serde_json::from_value::<RequestId>(id_value.clone()) {
                    Ok(id) => id,
                    Err(_) => {
                        self.protocol_error("inbound request has an invalid id");
                        let _ =
                            self.write_response(&RequestId::Null, Err(RpcError::invalid_request()));
                        return;
                    }
                };
                self.deliver_request(id, method.to_owned(), params);
            } else {
                self.handle_notification(method, params);
            }
            return;
        }

        let Some(id_value) = object.get("id") else {
            self.protocol_error("JSON-RPC message has no method or id");
            return;
        };
        let id = match serde_json::from_value::<RequestId>(id_value.clone()) {
            Ok(id) => id,
            Err(_) => {
                self.protocol_error("response has an invalid id");
                return;
            }
        };
        if let Some(error) = object.get("error") {
            let error = serde_json::from_value::<RpcError>(error.clone())
                .unwrap_or_else(|_| RpcError::internal_error());
            self.complete(id, PendingResult::Error(error));
        } else if let Some(result) = object.get("result") {
            self.complete(id, PendingResult::Value(result.clone()));
        } else {
            self.protocol_error("response has neither result nor error");
        }
    }

    fn handle_notification(&self, method: &str, params: Value) {
        if method == crate::acp::wire::CLIENT_METHOD_NAMES.session_update {
            if let Ok(update) = serde_json::from_value::<SessionNotification>(params.clone()) {
                self.send_event(Event::SessionUpdate(Box::new(update)));
            } else if let Some(update) = legacy_current_model_update(&params) {
                self.send_event(Event::LegacyCurrentModelUpdate(Box::new(update)));
            } else {
                self.protocol_error("invalid session update payload");
            }
        }
    }

    fn deliver_request(self: &Arc<Self>, id: RequestId, method: String, params: Value) {
        let request = ClientRequest {
            method,
            params,
            responder: Responder {
                shared: Arc::downgrade(self),
                id,
                responded: AtomicBool::new(false),
            },
        };
        self.send_event(Event::ClientRequest(request));
    }
}

struct Responder {
    shared: Weak<Shared>,
    id: RequestId,
    responded: AtomicBool,
}

impl std::fmt::Debug for Responder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Responder")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl Responder {
    fn respond(&self, result: std::result::Result<Value, RpcError>) -> Result<()> {
        if self.responded.swap(true, Ordering::SeqCst) {
            return Err(Error::InvalidArgument {
                message: "client request was already answered".into(),
            });
        }
        let Some(shared) = self.shared.upgrade() else {
            return Err(Error::Disconnected {
                message: "connection is closed".into(),
            });
        };
        shared.write_response(&self.id, result)
    }
}

impl Drop for Responder {
    fn drop(&mut self) {
        if !self.responded.swap(true, Ordering::SeqCst)
            && let Some(shared) = self.shared.upgrade()
        {
            let _ = shared.write_response(&self.id, Err(RpcError::request_cancelled()));
        }
    }
}

struct Transport {
    pid: u32,
    shared: Arc<Shared>,
    reader: Mutex<Option<JoinHandle<()>>>,
    stderr: Mutex<Option<JoinHandle<()>>>,
    writer: Mutex<Option<JoinHandle<()>>>,
}

impl Transport {
    fn spawn(launch: Launch) -> Result<Self> {
        let mut command = Command::new(&launch.command);
        command.args(&launch.args);
        command.env_remove("AKERFLUX_GRANT");
        command.envs(launch.env.iter().map(|(key, value)| (key, value)));
        if let Some(cwd) = &launch.cwd {
            command.current_dir(cwd);
        }
        #[cfg(unix)]
        {
            // Give the adapter its own process group so shutdown can terminate
            // descendants that inherited the stdio pipes.
            command.process_group(0);
        }
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = command.spawn().map_err(|error| Error::Spawn {
            message: error.to_string(),
        })?;
        let pid = child.id();
        let Some(stdin) = child.stdin.take() else {
            terminate_child(&mut child);
            return Err(Error::Spawn {
                message: "adapter stdin is unavailable".into(),
            });
        };
        let Some(stdout) = child.stdout.take() else {
            terminate_child(&mut child);
            return Err(Error::Spawn {
                message: "adapter stdout is unavailable".into(),
            });
        };
        let Some(stderr) = child.stderr.take() else {
            terminate_child(&mut child);
            return Err(Error::Spawn {
                message: "adapter stderr is unavailable".into(),
            });
        };

        let (write_tx, write_rx) = mpsc::channel();
        let shared = Arc::new(Shared {
            child: Mutex::new(Some(child)),
            write_tx: Mutex::new(Some(write_tx)),
            pending: Mutex::new(HashMap::new()),
            events: EventQueue::new(),
            stderr: Mutex::new(Diagnostics::default()),
            next_id: AtomicI64::new(1),
            protocol_errors: AtomicU64::new(0),
            closed: AtomicBool::new(false),
            shutting_down: AtomicBool::new(false),
        });

        let writer = match spawn_io_thread("acp-stdin", move || write_stdin(stdin, write_rx)) {
            Ok(handle) => handle,
            Err(error) => {
                cleanup_spawn_failure(&shared, None, None, None);
                return Err(error);
            }
        };
        let reader_shared = shared.clone();
        let reader = match spawn_io_thread("acp-stdout", move || {
            read_stdout(stdout, reader_shared);
        }) {
            Ok(handle) => handle,
            Err(error) => {
                cleanup_spawn_failure(&shared, Some(writer), None, None);
                return Err(error);
            }
        };
        let stderr_shared = shared.clone();
        let stderr_thread = match spawn_io_thread("acp-stderr", move || {
            read_stderr(stderr, stderr_shared);
        }) {
            Ok(handle) => handle,
            Err(error) => {
                cleanup_spawn_failure(&shared, Some(writer), Some(reader), None);
                return Err(error);
            }
        };

        Ok(Self {
            pid,
            shared,
            reader: Mutex::new(Some(reader)),
            stderr: Mutex::new(Some(stderr_thread)),
            writer: Mutex::new(Some(writer)),
        })
    }

    fn start_request(&self, method: &str, params: &Value) -> Result<RequestId> {
        self.start_request_with_timeout(method, params, WRITE_ACK_TIMEOUT)
    }

    fn start_request_with_timeout(
        &self,
        method: &str,
        params: &Value,
        timeout: Duration,
    ) -> Result<RequestId> {
        let deadline = Instant::now() + timeout;
        let id = RequestId::Number(self.shared.next_id.fetch_add(1, Ordering::SeqCst));
        lock(&self.shared.pending).insert(id.clone(), PendingCall::Streaming);
        let message = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        if let Err(error) = self
            .shared
            .write_json_until(&message, deadline, method, timeout)
        {
            lock(&self.shared.pending).remove(&id);
            return Err(error);
        }
        Ok(id)
    }

    /// Blocking control request used for handshake and session creation, which
    /// happen before any prompt updates can arrive.
    fn control_request(&self, method: &str, params: &Value, timeout: Duration) -> Result<Value> {
        let deadline = Instant::now() + timeout;
        let id = RequestId::Number(self.shared.next_id.fetch_add(1, Ordering::SeqCst));
        let (sender, receiver) = mpsc::channel();
        let config_session =
            if method == crate::acp::wire::AGENT_METHOD_NAMES.session_set_config_option {
                params
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            } else {
                None
            };
        lock(&self.shared.pending).insert(
            id.clone(),
            PendingCall::Blocking {
                sender,
                config_session,
            },
        );
        let message = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        if let Err(error) = self
            .shared
            .write_json_until(&message, deadline, method, timeout)
        {
            lock(&self.shared.pending).remove(&id);
            return Err(error);
        }
        let result = match receiver.recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                lock(&self.shared.pending).remove(&id);
                return Err(Error::Timeout {
                    method: method.to_owned(),
                    after: timeout,
                });
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                lock(&self.shared.pending).remove(&id);
                return Err(Error::Disconnected {
                    message: "response channel closed".into(),
                });
            }
        };
        self.shared.events.drain_to_backlog();
        match result {
            PendingResult::Value(value) => Ok(value),
            PendingResult::Error(error) => Err(Error::Rpc {
                method: method.to_owned(),
                error: Box::new(error),
            }),
            PendingResult::Closed(message) => Err(Error::Disconnected { message }),
        }
    }

    fn notify(&self, method: &str, params: &Value) -> Result<()> {
        self.shared.write_json(&json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        }))
    }

    fn diagnostics(&self) -> DiagnosticSnapshot {
        lock(&self.shared.stderr).snapshot()
    }

    fn process_id(&self) -> Option<u32> {
        lock(&self.shared.child).as_ref().map(Child::id)
    }

    fn shutdown(&self) {
        if self.shared.shutting_down.swap(true, Ordering::SeqCst) {
            return;
        }
        self.shared.closed.store(true, Ordering::SeqCst);
        let _ = lock(&self.shared.write_tx).take();
        self.shared.fail_pending();

        if let Some(mut child) = lock(&self.shared.child).take() {
            #[cfg(target_os = "linux")]
            {
                // The leader is not reaped until the process group is killed,
                // so its group ID cannot be reused while descendants remain.
                let _ = wait_for_exit_without_reaping(child.id(), Instant::now() + SHUTDOWN_GRACE);
                terminate_child(&mut child);
            }
            #[cfg(all(unix, not(target_os = "linux")))]
            {
                thread::sleep(SHUTDOWN_GRACE);
                terminate_child(&mut child);
            }
            #[cfg(not(unix))]
            {
                let deadline = Instant::now() + SHUTDOWN_GRACE;
                loop {
                    match child.try_wait() {
                        Ok(Some(_)) => break,
                        Ok(None) if Instant::now() < deadline => {
                            thread::sleep(Duration::from_millis(10));
                        }
                        _ => break,
                    }
                }
                let _ = child.kill();
                let _ = child.wait();
            }
        }

        join_bounded(lock(&self.writer).take());
        join_bounded(lock(&self.reader).take());
        join_bounded(lock(&self.stderr).take());
        self.shared.send_closed_once(CloseReason::Shutdown);
    }
}

impl Drop for Transport {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn schema_error(error: &serde_json::Error) -> String {
    format!(
        "schema mismatch at line {} column {}",
        error.line(),
        error.column()
    )
}

fn legacy_current_model_update(
    params: &Value,
) -> Option<crate::acp::wire::LegacyCurrentModelUpdate> {
    let update = params.get("update")?;
    if update.get("sessionUpdate")?.as_str()? != "current_model_update" {
        return None;
    }
    let session_id = serde_json::from_value(params.get("sessionId")?.clone()).ok()?;
    let model_id = update.get("currentModelId")?.as_str()?.to_owned();
    Some(crate::acp::wire::LegacyCurrentModelUpdate {
        session_id,
        model_id,
    })
}

enum LineRead {
    Eof,
    Line { truncated: bool },
}

/// Reads through the next newline while keeping at most `cap` bytes. The rest
/// of an oversized line is consumed and discarded instead of buffered.
fn read_line_capped(
    reader: &mut impl BufRead,
    buffer: &mut Vec<u8>,
    cap: usize,
) -> std::io::Result<LineRead> {
    buffer.clear();
    let mut truncated = false;
    loop {
        let (available, newline) = {
            let chunk = reader.fill_buf()?;
            if chunk.is_empty() {
                return Ok(if buffer.is_empty() && !truncated {
                    LineRead::Eof
                } else {
                    LineRead::Line { truncated }
                });
            }
            let newline = chunk.iter().position(|&byte| byte == b'\n');
            let take = newline.unwrap_or(chunk.len());
            if buffer.len() < cap {
                let room = cap - buffer.len();
                buffer.extend_from_slice(&chunk[..take.min(room)]);
                if take > room {
                    truncated = true;
                }
            } else if take > 0 {
                truncated = true;
            }
            (chunk.len(), newline)
        };
        if let Some(position) = newline {
            reader.consume(position + 1);
            return Ok(LineRead::Line { truncated });
        }
        reader.consume(available);
    }
}

fn read_stdout(mut stdout: ChildStdout, shared: Arc<Shared>) {
    let mut reader = BufReader::new(&mut stdout);
    let mut buffer = Vec::new();
    loop {
        match read_line_capped(&mut reader, &mut buffer, MAX_FRAME_BYTES) {
            Ok(LineRead::Eof) => {
                shared.close(CloseReason::Eof);
                return;
            }
            Ok(LineRead::Line { truncated: true }) => {
                shared.protocol_error(format!(
                    "JSON-RPC frame exceeds the {MAX_FRAME_BYTES} byte limit"
                ));
            }
            Ok(LineRead::Line { truncated: false }) => {
                while matches!(buffer.last(), Some(b'\n' | b'\r')) {
                    buffer.pop();
                }
                if buffer.is_empty() {
                    continue;
                }
                shared.handle_incoming(&buffer);
            }
            Err(error) => {
                shared.close(CloseReason::ReadError(error.to_string()));
                return;
            }
        }
    }
}

fn read_stderr(mut stderr: ChildStderr, shared: Arc<Shared>) {
    let mut reader = BufReader::new(&mut stderr);
    let mut buffer = Vec::new();
    loop {
        match read_line_capped(&mut reader, &mut buffer, STDERR_LINE_BYTES) {
            Ok(LineRead::Eof) => return,
            Ok(LineRead::Line { truncated }) => {
                lock(&shared.stderr).push(&buffer, truncated);
            }
            Err(_) => return,
        }
    }
}

fn write_stdin(mut stdin: ChildStdin, receiver: mpsc::Receiver<WriteCommand>) {
    while let Ok(command) = receiver.recv() {
        let result = stdin
            .write_all(&command.payload)
            .and_then(|()| stdin.flush())
            .map_err(|error| error.to_string());
        let failed = result.is_err();
        let _ = command.ack.send(result);
        if failed {
            break;
        }
    }
}

fn spawn_io_thread(name: &str, run: impl FnOnce() + Send + 'static) -> Result<JoinHandle<()>> {
    thread::Builder::new()
        .name(name.to_owned())
        .spawn(run)
        .map_err(|error| Error::Spawn {
            message: error.to_string(),
        })
}

fn cleanup_spawn_failure(
    shared: &Shared,
    writer: Option<JoinHandle<()>>,
    reader: Option<JoinHandle<()>>,
    stderr: Option<JoinHandle<()>>,
) {
    shared.closed.store(true, Ordering::SeqCst);
    let _ = lock(&shared.write_tx).take();
    if let Some(mut child) = lock(&shared.child).take() {
        terminate_child(&mut child);
    }
    join_bounded(writer);
    join_bounded(reader);
    join_bounded(stderr);
}

/// Terminates the adapter and every descendant that stayed in its process
/// group, then reaps the direct child.
fn terminate_child(child: &mut Child) {
    #[cfg(unix)]
    {
        if let Ok(group) = i32::try_from(child.id()) {
            // SAFETY: kill(2) has no memory-safety preconditions. The child was
            // spawned as the leader of its own process group, so a negative ID
            // targets that group.
            unsafe {
                libc::kill(-group, libc::SIGKILL);
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Waits for the direct child to exit without reaping it, so the process
/// group ID stays reserved until [`terminate_child`] handles descendants.
#[cfg(target_os = "linux")]
fn wait_for_exit_without_reaping(pid: u32, deadline: Instant) -> bool {
    loop {
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let result = unsafe {
            libc::waitid(
                libc::P_PID,
                pid as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOWAIT | libc::WNOHANG,
            )
        };
        if result == 0 && unsafe { info.si_pid() } == pid as libc::pid_t {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

/// Joins an I/O thread if it finishes promptly; otherwise detaches it so a
/// descendant that somehow kept a pipe open cannot hang shutdown.
fn join_bounded(handle: Option<JoinHandle<()>>) {
    let Some(handle) = handle else {
        return;
    };
    let deadline = Instant::now() + IO_JOIN_TIMEOUT;
    while !handle.is_finished() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    if handle.is_finished() {
        let _ = handle.join();
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A live ACP v1 connection.
pub struct Connection {
    transport: Transport,
}

impl Connection {
    /// Starts an adapter process and returns a connection waiting for `initialize`.
    pub fn spawn(launch: Launch) -> Result<Self> {
        Ok(Self {
            transport: Transport::spawn(launch)?,
        })
    }

    /// The adapter process ID.
    #[must_use]
    pub fn pid(&self) -> u32 {
        self.transport.pid
    }

    /// Starts a raw JSON-RPC request. Its terminal [`Event::Response`] arrives
    /// on the same ordered stream as session updates and client requests, so
    /// completion is never observed before the updates that preceded it.
    pub fn start_request(&self, method: &str, params: &Value) -> Result<RequestId> {
        self.transport.start_request(method, params)
    }

    /// Starts a raw JSON-RPC request with an explicit write deadline.
    pub fn start_request_with_timeout(
        &self,
        method: &str,
        params: &Value,
        timeout: Duration,
    ) -> Result<RequestId> {
        self.transport
            .start_request_with_timeout(method, params, timeout)
    }

    /// Serializes `params`, sends a control request and decodes its result into
    /// `R`. Used for operations that precede any session update traffic.
    fn control_request_typed<P, R>(&self, method: &str, params: &P, timeout: Duration) -> Result<R>
    where
        P: Serialize,
        R: serde::de::DeserializeOwned,
    {
        let params = serde_json::to_value(params).map_err(|error| Error::InvalidArgument {
            message: format!("could not encode {method} params: {error}"),
        })?;
        let value = self.transport.control_request(method, &params, timeout)?;
        serde_json::from_value(value).map_err(|error| Error::InvalidResponse {
            method: method.to_owned(),
            message: schema_error(&error),
        })
    }

    /// Sends a raw JSON-RPC notification.
    pub fn notify(&self, method: &str, params: &Value) -> Result<()> {
        self.transport.notify(method, params)
    }

    /// Performs the ACP v1 initialize handshake with this client's identity and
    /// capabilities.
    pub fn initialize(&self, timeout: Duration) -> Result<crate::acp::wire::InitializeResponse> {
        let request =
            crate::acp::wire::InitializeRequest::new(crate::acp::wire::ProtocolVersion::V1)
                .client_capabilities(crate::acp::wire::client_capabilities())
                .client_info(crate::acp::wire::client_info());
        self.initialize_with(request, timeout)
    }

    /// Performs an initialize handshake with explicitly supplied client data.
    pub fn initialize_with(
        &self,
        request: crate::acp::wire::InitializeRequest,
        timeout: Duration,
    ) -> Result<crate::acp::wire::InitializeResponse> {
        let response: crate::acp::wire::InitializeResponse = self.control_request_typed(
            crate::acp::wire::AGENT_METHOD_NAMES.initialize,
            &request,
            timeout,
        )?;
        if response.protocol_version != crate::acp::wire::ProtocolVersion::V1 {
            return Err(Error::VersionMismatch {
                expected: crate::acp::wire::ProtocolVersion::V1.as_u16(),
                got: response.protocol_version.as_u16(),
            });
        }
        Ok(response)
    }

    /// Creates a session rooted at an absolute working directory.
    ///
    /// The typed response drops the legacy `models` field, so the raw result is
    /// also inspected for adapters that have not adopted `configOptions` yet.
    pub fn new_session(
        &self,
        cwd: impl AsRef<std::path::Path>,
        timeout: Duration,
    ) -> Result<crate::acp::wire::SessionSetup> {
        self.new_session_with(cwd, Vec::new(), timeout)
    }

    /// Creates a session with explicitly scoped MCP servers for this session.
    pub fn new_session_with(
        &self,
        cwd: impl AsRef<std::path::Path>,
        mcp_servers: Vec<crate::acp::wire::McpServer>,
        timeout: Duration,
    ) -> Result<crate::acp::wire::SessionSetup> {
        let cwd = cwd.as_ref();
        if !cwd.is_absolute() {
            return Err(Error::InvalidArgument {
                message: "session cwd must be an absolute path".into(),
            });
        }
        let method = crate::acp::wire::AGENT_METHOD_NAMES.session_new;
        let request =
            crate::acp::wire::NewSessionRequest::new(cwd.to_path_buf()).mcp_servers(mcp_servers);
        let params = serde_json::to_value(&request).map_err(|error| Error::InvalidArgument {
            message: format!("could not encode {method} params: {error}"),
        })?;
        let value = self.transport.control_request(method, &params, timeout)?;
        let response: crate::acp::wire::NewSessionResponse = serde_json::from_value(value.clone())
            .map_err(|error| Error::InvalidResponse {
                method: method.to_owned(),
                message: schema_error(&error),
            })?;
        let models = match value.get("models") {
            Some(value) if !value.is_null() => {
                Some(serde_json::from_value(value.clone()).map_err(|error| {
                    Error::InvalidResponse {
                        method: method.to_owned(),
                        message: schema_error(&error),
                    }
                })?)
            }
            _ => None,
        };
        Ok(crate::acp::wire::SessionSetup {
            session_id: response.session_id,
            modes: response.modes,
            config_options: response.config_options,
            models,
        })
    }

    /// Lists sessions from the adapter, optionally filtered by workspace and
    /// continuing from an opaque cursor. Only call this after the agent
    /// advertised `sessionCapabilities.list`.
    pub fn list_sessions(
        &self,
        cwd: Option<&std::path::Path>,
        cursor: Option<&str>,
        timeout: Duration,
    ) -> Result<crate::acp::wire::ListSessionsResponse> {
        if cwd.is_some_and(|cwd| !cwd.is_absolute()) {
            return Err(Error::InvalidArgument {
                message: "session/list cwd must be an absolute path".into(),
            });
        }
        let mut request = crate::acp::wire::ListSessionsRequest::new();
        if let Some(cwd) = cwd {
            request = request.cwd(cwd.to_path_buf());
        }
        if let Some(cursor) = cursor {
            request = request.cursor(cursor.to_owned());
        }
        self.control_request_typed(
            crate::acp::wire::AGENT_METHOD_NAMES.session_list,
            &request,
            timeout,
        )
    }

    /// Fetches the workspace's recent session metadata without blocking the
    /// worker's prompt and notification loop.
    pub fn start_list_sessions(&self, cwd: &std::path::Path) -> Result<RequestId> {
        let request = crate::acp::wire::ListSessionsRequest::new().cwd(cwd.to_path_buf());
        let method = crate::acp::wire::AGENT_METHOD_NAMES.session_list;
        let params = serde_json::to_value(request).map_err(|error| Error::InvalidArgument {
            message: format!("could not encode {method} params: {error}"),
        })?;
        self.start_request(method, &params)
    }

    /// Starts a `session/load` request. The adapter replays the session's
    /// history as ordinary session updates before its terminal response, so the
    /// caller reads both from the ordered event stream.
    pub fn start_load_session(
        &self,
        session_id: &crate::acp::wire::SessionId,
        cwd: impl AsRef<std::path::Path>,
    ) -> Result<RequestId> {
        self.start_load_session_with(session_id, cwd, Vec::new())
    }

    /// Starts `session/load` with MCP servers scoped to the reopened session.
    pub fn start_load_session_with(
        &self,
        session_id: &crate::acp::wire::SessionId,
        cwd: impl AsRef<std::path::Path>,
        mcp_servers: Vec<crate::acp::wire::McpServer>,
    ) -> Result<RequestId> {
        let cwd = cwd.as_ref();
        if !cwd.is_absolute() {
            return Err(Error::InvalidArgument {
                message: "session/load cwd must be an absolute path".into(),
            });
        }
        let request =
            crate::acp::wire::LoadSessionRequest::new(session_id.clone(), cwd.to_path_buf())
                .mcp_servers(mcp_servers);
        let method = crate::acp::wire::AGENT_METHOD_NAMES.session_load;
        let params = serde_json::to_value(request).map_err(|error| Error::InvalidArgument {
            message: format!("could not encode {method} params: {error}"),
        })?;
        self.start_request(method, &params)
    }

    /// Resumes an existing session without replaying its history. Only call
    /// this after the agent advertised `sessionCapabilities.resume`.
    pub fn resume_session(
        &self,
        session_id: &crate::acp::wire::SessionId,
        cwd: impl AsRef<std::path::Path>,
        timeout: Duration,
    ) -> Result<crate::acp::wire::ResumeSessionResponse> {
        self.resume_session_with(session_id, cwd, Vec::new(), timeout)
    }

    /// Resumes a session with the same scoped MCP servers as a new session.
    pub fn resume_session_with(
        &self,
        session_id: &crate::acp::wire::SessionId,
        cwd: impl AsRef<std::path::Path>,
        mcp_servers: Vec<crate::acp::wire::McpServer>,
        timeout: Duration,
    ) -> Result<crate::acp::wire::ResumeSessionResponse> {
        let cwd = cwd.as_ref();
        if !cwd.is_absolute() {
            return Err(Error::InvalidArgument {
                message: "session/resume cwd must be an absolute path".into(),
            });
        }
        let request =
            crate::acp::wire::ResumeSessionRequest::new(session_id.clone(), cwd.to_path_buf())
                .mcp_servers(mcp_servers);
        self.control_request_typed(
            crate::acp::wire::AGENT_METHOD_NAMES.session_resume,
            &request,
            timeout,
        )
    }

    /// Sets a session title through the unstable `session/set_title` method.
    /// Only call this after the agent advertised `sessionCapabilities.title`.
    pub fn set_session_title(
        &self,
        session_id: &crate::acp::wire::SessionId,
        title: &str,
    ) -> Result<RequestId> {
        let request =
            crate::acp::wire::SetSessionTitleRequest::new(session_id.clone(), title.to_owned());
        let method = crate::acp::wire::AGENT_METHOD_NAMES.session_set_title;
        let params = serde_json::to_value(request).map_err(|error| Error::InvalidArgument {
            message: format!("could not encode {method} params: {error}"),
        })?;
        self.start_request(method, &params)
    }

    /// Sets one advertised session configuration option by its stable ID.
    pub fn set_session_config_option(
        &self,
        session_id: &crate::acp::wire::SessionId,
        config_id: impl Into<crate::acp::wire::SessionConfigId>,
        value: crate::acp::wire::SessionConfigOptionValue,
        timeout: Duration,
    ) -> Result<crate::acp::wire::SetSessionConfigOptionResponse> {
        let request = crate::acp::wire::SetSessionConfigOptionRequest::new(
            session_id.clone(),
            config_id,
            value,
        );
        self.control_request_typed(
            crate::acp::wire::AGENT_METHOD_NAMES.session_set_config_option,
            &request,
            timeout,
        )
    }

    pub(crate) fn set_legacy_session_model(
        &self,
        session_id: &crate::acp::wire::SessionId,
        model: &str,
        timeout: Duration,
    ) -> Result<serde_json::Value> {
        self.control_request_typed(
            crate::acp::wire::LEGACY_SESSION_SET_MODEL_METHOD,
            &serde_json::json!({"sessionId": session_id, "modelId": model}),
            timeout,
        )
    }

    /// Sets the legacy session mode by its stable mode ID.
    pub fn set_session_mode(
        &self,
        session_id: &crate::acp::wire::SessionId,
        mode_id: impl Into<crate::acp::wire::SessionModeId>,
        timeout: Duration,
    ) -> Result<crate::acp::wire::SetSessionModeResponse> {
        let request = crate::acp::wire::SetSessionModeRequest::new(session_id.clone(), mode_id);
        self.control_request_typed(
            crate::acp::wire::AGENT_METHOD_NAMES.session_set_mode,
            &request,
            timeout,
        )
    }

    /// Starts a prompt. Its terminal [`Event::Response`] is delivered on the
    /// ordered event stream after every update the adapter emitted first, so
    /// this is the only prompt completion path.
    pub fn start_prompt(
        &self,
        session_id: &crate::acp::wire::SessionId,
        prompt: Vec<crate::acp::wire::ContentBlock>,
    ) -> Result<RequestId> {
        self.start_prompt_with_timeout(session_id, prompt, WRITE_ACK_TIMEOUT)
    }

    /// Starts a prompt with an explicit write deadline.
    pub fn start_prompt_with_timeout(
        &self,
        session_id: &crate::acp::wire::SessionId,
        prompt: Vec<crate::acp::wire::ContentBlock>,
        timeout: Duration,
    ) -> Result<RequestId> {
        let request = crate::acp::wire::PromptRequest::new(session_id.clone(), prompt);
        let params = serde_json::to_value(request).map_err(|error| Error::InvalidArgument {
            message: format!("could not encode session/prompt params: {error}"),
        })?;
        self.start_request_with_timeout(
            crate::acp::wire::AGENT_METHOD_NAMES.session_prompt,
            &params,
            timeout,
        )
    }

    /// Starts a host-owned steering request for an active turn. The request
    /// opts into `promptRequired` when no turn can accept the input so the
    /// queued message stays with Akerflux for normal prompt delivery.
    pub fn start_steering(
        &self,
        session_id: &crate::acp::wire::SessionId,
        prompt: Vec<crate::acp::wire::ContentBlock>,
    ) -> Result<RequestId> {
        let params = json!({
            "sessionId": session_id,
            "prompt": prompt,
            "_meta": { "steering": { "idleBehavior": "promptRequired" } }
        });
        self.start_request(crate::acp::wire::SESSION_STEERING_METHOD, &params)
    }

    /// Starts a plain text prompt.
    pub fn start_prompt_text(
        &self,
        session_id: &crate::acp::wire::SessionId,
        text: impl Into<String>,
    ) -> Result<RequestId> {
        self.start_prompt(
            session_id,
            vec![crate::acp::wire::ContentBlock::from(text.into())],
        )
    }

    /// Cancels the active prompt for a session.
    pub fn cancel(&self, session_id: &crate::acp::wire::SessionId) -> Result<()> {
        let notification = crate::acp::wire::CancelNotification::new(session_id.clone());
        let params =
            serde_json::to_value(notification).map_err(|error| Error::InvalidArgument {
                message: format!("could not encode session cancel: {error}"),
            })?;
        self.notify(crate::acp::wire::AGENT_METHOD_NAMES.session_cancel, &params)
    }

    /// Waits for the next ordered transport event.
    pub fn recv_event(
        &self,
        timeout: Duration,
    ) -> std::result::Result<Event, crate::acp::EventRecvError> {
        self.transport.shared.events.recv(timeout)
    }

    /// Returns the bounded stderr tail captured for diagnostics.
    #[must_use]
    pub fn diagnostics(&self) -> DiagnosticSnapshot {
        self.transport.diagnostics()
    }

    /// Operating-system process ID of the adapter, if it is still owned.
    #[must_use]
    pub fn process_id(&self) -> Option<u32> {
        self.transport.process_id()
    }

    /// Closes stdin, terminates the adapter if needed, reaps it and joins I/O
    /// threads. Safe to call more than once.
    pub fn shutdown(&self) -> Result<()> {
        self.transport.shutdown();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn protocol_error(message: &str) -> Event {
        Event::ProtocolError(ProtocolError {
            message: message.into(),
            count: 1,
        })
    }

    #[test]
    fn closed_stream_rejects_later_events() {
        let queue = EventQueue::new();
        assert!(queue.push(protocol_error("before")));
        assert!(queue.close_with(Event::Closed(CloseReason::Shutdown)));
        assert!(!queue.push(protocol_error("after")));
        assert!(!queue.close_with(Event::Closed(CloseReason::Eof)));

        match queue.recv(Duration::from_millis(10)).expect("first event") {
            Event::ProtocolError(error) => assert_eq!(error.message, "before"),
            other => panic!("unexpected event: {other:?}"),
        }
        assert!(matches!(
            queue.recv(Duration::from_millis(10)).expect("closed event"),
            Event::Closed(CloseReason::Shutdown)
        ));
        assert!(matches!(
            queue.recv(Duration::from_millis(10)),
            Err(crate::acp::EventRecvError::Closed)
        ));
    }
}
