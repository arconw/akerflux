//! Newline-framed JSON-RPC client for the private local endpoint.

pub use super::error::{ClientError, RpcFailure};
use super::profile::Profile;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

const CALL_TIMEOUT: Duration = Duration::from_secs(300);

pub struct Client {
    stream: UnixStream,
    reader: BufReader<UnixStream>,
    next_id: u64,
    pending_events: VecDeque<Value>,
}

impl Client {
    pub fn connect(profile: &Profile) -> Result<Self, ClientError> {
        let socket = profile.socket_path();
        if !socket.exists() {
            return Err(ClientError::Unavailable {
                endpoint: profile.endpoint(),
                message: "the endpoint does not exist".into(),
            });
        }
        let stream = UnixStream::connect(&socket).map_err(|error| ClientError::Unavailable {
            endpoint: profile.endpoint(),
            message: error.to_string(),
        })?;
        stream
            .set_read_timeout(Some(CALL_TIMEOUT))
            .map_err(|error| {
                ClientError::Io(format!("could not configure the host connection: {error}"))
            })?;
        stream
            .set_write_timeout(Some(CALL_TIMEOUT))
            .map_err(|error| {
                ClientError::Io(format!("could not configure the host connection: {error}"))
            })?;
        let reader = BufReader::new(stream.try_clone().map_err(|error| {
            ClientError::Io(format!("could not clone the host connection: {error}"))
        })?);
        Ok(Self {
            stream,
            reader,
            next_id: 1,
            pending_events: VecDeque::new(),
        })
    }

    pub fn authenticate(&mut self, token: &str) -> Result<Value, RpcFailure> {
        self.call("auth", json!({ "token": token }))
    }

    pub fn call(&mut self, method: &str, params: Value) -> Result<Value, RpcFailure> {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        let request = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        });
        self.send(&request).map_err(|error| RpcFailure {
            code: -32603,
            message: error.to_string(),
            machine: Some("transport_error".into()),
            data: None,
        })?;
        loop {
            let message = self.read_message().map_err(|error| RpcFailure {
                code: -32603,
                message: error.to_string(),
                machine: Some("transport_error".into()),
                data: None,
            })?;
            if message.get("method").is_some() {
                if message.get("method").and_then(Value::as_str) == Some("event") {
                    self.pending_events
                        .push_back(message.get("params").cloned().unwrap_or(Value::Null));
                }
                continue;
            }
            if message.get("id").and_then(Value::as_u64) != Some(id) {
                continue;
            }
            if let Some(error) = message.get("error") {
                return Err(parse_failure(error));
            }
            return Ok(message.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    pub fn subscribe(
        &mut self,
        scopes: &[String],
        last_seq: Option<u64>,
        instance: Option<&str>,
    ) -> Result<Value, RpcFailure> {
        let mut params = json!({ "scopes": scopes });
        if let Some(last_seq) = last_seq {
            params["last_seq"] = json!(last_seq);
        }
        if let Some(instance) = instance {
            params["instance"] = json!(instance);
        }
        let result = self.call("events.subscribe", params)?;
        let _ = self.stream.set_read_timeout(None);
        Ok(result)
    }

    pub fn next_event(&mut self) -> Result<Value, ClientError> {
        if let Some(event) = self.pending_events.pop_front() {
            return Ok(event);
        }
        loop {
            let message = self.read_message()?;
            if message.get("method").and_then(Value::as_str) == Some("event") {
                return Ok(message.get("params").cloned().unwrap_or(Value::Null));
            }
            if let Some(error) = message.get("error") {
                let failure = parse_failure(error);
                return Err(ClientError::Protocol(failure.message));
            }
        }
    }

    /// Waits up to `timeout` for one event. Returns `None` on timeout and never
    /// drops events that arrived while a call response was being awaited.
    pub fn next_event_timeout(
        &mut self,
        timeout: Duration,
    ) -> Result<Option<Value>, ClientError> {
        if let Some(event) = self.pending_events.pop_front() {
            return Ok(Some(event));
        }
        self.stream
            .set_read_timeout(Some(timeout))
            .map_err(|error| {
                ClientError::Io(format!("could not configure the host connection: {error}"))
            })?;
        let result = self.next_event();
        let _ = self.stream.set_read_timeout(None);
        match result {
            Ok(event) => Ok(Some(event)),
            Err(ClientError::TimedOut) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Drops events that were buffered while a call response was awaited.
    pub fn drain_events(&mut self) -> usize {
        let drained = self.pending_events.len();
        self.pending_events.clear();
        drained
    }

    fn send(&mut self, request: &Value) -> Result<(), ClientError> {
        let mut line = serde_json::to_vec(request).map_err(|error| {
            ClientError::Protocol(format!("could not encode a request: {error}"))
        })?;
        line.push(b'\n');
        self.stream
            .write_all(&line)
            .and_then(|()| self.stream.flush())
            .map_err(|error| ClientError::Io(format!("could not write to the host: {error}")))
    }

    fn read_message(&mut self) -> Result<Value, ClientError> {
        loop {
            let mut line = String::new();
            let read = self.reader.read_line(&mut line).map_err(|error| {
                if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) {
                    ClientError::TimedOut
                } else {
                    ClientError::Io(format!("could not read from the host: {error}"))
                }
            })?;
            if read == 0 {
                return Err(ClientError::Protocol(
                    "the host closed the connection".into(),
                ));
            }
            if line.trim().is_empty() {
                continue;
            }
            return serde_json::from_str(&line)
                .map_err(|error| ClientError::Protocol(format!("invalid host response: {error}")));
        }
    }
}

fn parse_failure(error: &Value) -> RpcFailure {
    RpcFailure {
        code: error.get("code").and_then(Value::as_i64).unwrap_or(-32603) as i32,
        message: error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("application operation failed")
            .to_owned(),
        machine: error
            .pointer("/data/code")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        data: error.get("data").cloned().map(Box::new),
    }
}

/// Reads the profile's private owner token. Possession of this file, protected
/// by user-only permissions, is the explicit owner authorization.
pub fn read_owner_token(profile: &Profile) -> Result<String, ClientError> {
    let path = profile.owner_token_path();
    let token = std::fs::read_to_string(&path).map_err(|error| ClientError::Unavailable {
        endpoint: profile.endpoint(),
        message: format!("could not read the owner token {}: {error}", path.display()),
    })?;
    let token = token.trim().to_owned();
    if token.is_empty() {
        return Err(ClientError::Unavailable {
            endpoint: profile.endpoint(),
            message: "the owner token file is empty".into(),
        });
    }
    Ok(token)
}
