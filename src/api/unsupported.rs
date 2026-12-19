//! Local IPC is currently implemented for Unix-domain sockets only.

use super::{
    ClientError, Profile, RpcFailure, approvals::ApprovalStore, catalog, error::ApiError,
    grants::GrantStore,
};
use crate::app::Controller;
use crate::domain::ThreadId;
use crate::store::{PermissionRule, PermissionRules};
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

pub struct ApiServer {
    profile: Profile,
    grants: GrantStore,
    approvals: ApprovalStore,
}

impl ApiServer {
    /// Loads the desktop's offline policy editor on systems without host IPC.
    pub(crate) fn offline_profile(profile: &Profile) -> Result<Self, String> {
        profile.ensure_dir().map_err(|error| error.to_string())?;
        Ok(Self {
            profile: profile.clone(),
            grants: GrantStore::load(profile.grants_path())?,
            approvals: ApprovalStore::load(profile.approvals_path())?,
        })
    }

    pub(crate) fn profile(&self) -> &Profile {
        &self.profile
    }

    pub(crate) fn approvals(&self) -> &ApprovalStore {
        &self.approvals
    }

    pub(crate) fn chat_rule(&self, thread: ThreadId, action: &str) -> PermissionRule {
        self.grants.chat_rule(thread, action)
    }

    pub(crate) fn chat_rules(&self, thread: ThreadId) -> PermissionRules {
        self.grants.chat_rules(thread)
    }

    pub(crate) fn chat_action_standing(&self, _thread: ThreadId, action: &str) -> bool {
        catalog::standing_chat_action(action)
    }

    pub(crate) fn set_chat_rule(
        &mut self,
        controller: &mut Controller,
        thread: ThreadId,
        action: &str,
        rule: PermissionRule,
    ) -> Result<(), String> {
        let mut rules = self.chat_rules(thread);
        rules.insert(action.into(), rule);
        self.apply_chat_rules(controller, thread, &rules)
    }

    pub(crate) fn apply_chat_rules(
        &mut self,
        controller: &mut Controller,
        thread: ThreadId,
        rules: &PermissionRules,
    ) -> Result<(), String> {
        if controller.thread(thread).is_none() {
            return Err("The chat is unavailable.".into());
        }
        self.grants.replace_chat_rules(thread, rules)
    }

    pub(crate) fn desktop_approval_revoke(
        &mut self,
        id: &str,
        _controller: &mut Controller,
    ) -> Result<(), ApiError> {
        self.approvals
            .revoke(id, "owner")
            .map(|_| ())
            .map_err(|error| ApiError::store(error.to_string()))
    }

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
        false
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
        Err(ClientError::ConnectionFailed {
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

    pub fn authenticate_local(&mut self) -> Result<Value, RpcFailure> {
        self.authenticate("")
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

    pub fn next_event_timeout(
        &mut self,
        _timeout: std::time::Duration,
    ) -> Result<Option<Value>, ClientError> {
        Err(ClientError::Protocol(
            "the local application API requires Unix-domain sockets".into(),
        ))
    }

    pub fn drain_events(&mut self) -> usize {
        0
    }
}

pub fn read_owner_token(_profile: &Profile) -> Result<String, ClientError> {
    Err(ClientError::Io(
        "the local application API requires Unix-domain sockets".into(),
    ))
}
