//! Local IPC is currently implemented for Unix-domain sockets only.

use super::Profile;
use crate::app::Controller;
use serde_json::{Value, json};
use std::fmt;

#[derive(Debug)]
pub enum HostStartError {
    AlreadyRunning { endpoint: String },
    Io(String),
    Path(String),
}

impl fmt::Display for HostStartError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyRunning { endpoint } => {
                write!(
                    formatter,
                    "another Akerflux host is already running at {endpoint}"
                )
            }
            Self::Io(message) | Self::Path(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for HostStartError {}

#[derive(Clone, Debug)]
pub enum Caller {
    Owner {
        client: String,
    },
    Agent {
        id: String,
        grant: String,
        agent: Option<String>,
    },
}

#[derive(Debug)]
pub enum ClientError {
    Unavailable { endpoint: String, message: String },
    Io(String),
    Protocol(String),
}

impl fmt::Display for ClientError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable { endpoint, message } => write!(
                formatter,
                "Akerflux host is not available at {endpoint}: {message}"
            ),
            Self::Io(message) | Self::Protocol(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for ClientError {}

#[derive(Clone, Debug)]
pub struct RpcFailure {
    pub code: i32,
    pub message: String,
    pub machine: Option<String>,
    pub data: Option<Box<Value>>,
}

pub struct ApiServer;

impl ApiServer {
    pub fn start(_profile: &Profile) -> Result<Self, HostStartError> {
        Err(HostStartError::Io(
            "the local application API requires Unix-domain sockets".into(),
        ))
    }

    #[must_use]
    pub fn endpoint(&self) -> &str {
        ""
    }

    #[must_use]
    pub fn instance(&self) -> &str {
        ""
    }

    #[must_use]
    pub fn shutdown_requested(&self) -> bool {
        true
    }

    pub fn apply_launch_environment(&self, _controller: &mut Controller) {}

    #[must_use]
    pub fn terminal_policy_json(&self) -> Value {
        json!({ "allow": [], "groups": [] })
    }

    #[must_use]
    pub fn terminal_policy_revision(&self) -> u64 {
        0
    }

    #[must_use]
    pub fn terminal_policy_allow(&self) -> Vec<String> {
        Vec::new()
    }

    pub fn set_terminal_policy(
        &mut self,
        _controller: &Controller,
        _allow: Vec<String>,
    ) -> Result<(), String> {
        Err("the local application API requires Unix-domain sockets".into())
    }

    pub fn set_terminal_group(
        &mut self,
        _controller: &Controller,
        _group: &str,
        _enabled: bool,
    ) -> Result<(), String> {
        Err("the local application API requires Unix-domain sockets".into())
    }

    pub fn set_terminal_action(
        &mut self,
        _controller: &Controller,
        _action: &str,
        _enabled: bool,
    ) -> Result<(), String> {
        Err("the local application API requires Unix-domain sockets".into())
    }

    pub fn poll(&mut self, _controller: &mut Controller) -> bool {
        false
    }

    pub fn publish(&mut self, _controller: &Controller) {}
}

pub struct Client;

impl Client {
    pub fn connect(profile: &Profile) -> Result<Self, ClientError> {
        Err(ClientError::Unavailable {
            endpoint: profile.endpoint(),
            message: "the local application API requires Unix-domain sockets".into(),
        })
    }

    pub fn authenticate(&mut self, _token: &str) -> Result<Value, RpcFailure> {
        Err(RpcFailure {
            code: -32001,
            message: "permission denied".into(),
            machine: Some("permission_denied".into()),
            data: None,
        })
    }

    pub fn call(&mut self, _method: &str, _params: Value) -> Result<Value, RpcFailure> {
        Err(RpcFailure {
            code: -32603,
            message: "the local application API requires Unix-domain sockets".into(),
            machine: Some("transport_error".into()),
            data: None,
        })
    }

    pub fn subscribe(
        &mut self,
        _scopes: &[String],
        _last_seq: Option<u64>,
        _instance: Option<&str>,
    ) -> Result<Value, RpcFailure> {
        Err(RpcFailure {
            code: -32603,
            message: "the local application API requires Unix-domain sockets".into(),
            machine: Some("transport_error".into()),
            data: None,
        })
    }

    pub fn next_event(&mut self) -> Result<Value, ClientError> {
        Err(ClientError::Protocol(
            "the local application API requires Unix-domain sockets".into(),
        ))
    }
}

pub fn read_owner_token(_profile: &Profile) -> Result<String, ClientError> {
    Err(ClientError::Unavailable {
        endpoint: String::new(),
        message: "the local application API requires Unix-domain sockets".into(),
    })
}
