use super::ImportSession;
use crate::{acp::Launch, agents::AgentId};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::Deserialize;
use std::io::{BufRead, BufReader};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

pub(super) struct SessionServer {
    child: Child,
    address: SocketAddrV4,
    authorization: String,
    http: ureq::Agent,
}

impl SessionServer {
    pub(super) fn start(launch: &Launch, timeout: Duration) -> Result<Self, String> {
        let mut random = [0; 32];
        getrandom::fill(&mut random).map_err(|error| error.to_string())?;
        let password = STANDARD.encode(random);
        let authorization = format!("Basic {}", STANDARD.encode(format!("akerflux:{password}")));
        let mut command = Command::new(&launch.command);
        command
            .args(["serve", "--pure", "--hostname", "127.0.0.1", "--port", "0"])
            .envs(launch.env.iter().cloned())
            .env("OPENCODE_SERVER_USERNAME", "akerflux")
            .env("OPENCODE_SERVER_PASSWORD", password)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if let Some(cwd) = &launch.cwd {
            command.current_dir(cwd);
        }
        let mut server = Self {
            child: command.spawn().map_err(|error| error.to_string())?,
            address: SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0),
            authorization,
            http: ureq::AgentBuilder::new()
                .try_proxy_from_env(false)
                .redirects(0)
                .timeout(timeout)
                .build(),
        };
        let stdout = server
            .child
            .stdout
            .take()
            .ok_or("Server output unavailable")?;
        let (sender, receiver) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("akerflux-opencode-serve".into())
            .spawn(move || {
                for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                    if let Some(port) = line
                        .split_whitespace()
                        .find_map(|part| part.strip_prefix("http://127.0.0.1:"))
                        .and_then(|port| port.parse::<u16>().ok())
                        .filter(|port| *port != 0)
                    {
                        let _ = sender.send(port);
                        break;
                    }
                }
            })
            .map_err(|error| error.to_string())?;
        let port = receiver
            .recv_timeout(timeout)
            .map_err(|error| match error {
                mpsc::RecvTimeoutError::Timeout => "Timed out waiting for the local server",
                mpsc::RecvTimeoutError::Disconnected => "The local server did not start",
            })?;
        server.address.set_port(port);
        Ok(server)
    }

    pub(super) fn page(
        &self,
        cursor: Option<&str>,
    ) -> Result<(Vec<ImportSession>, Option<String>), String> {
        let mut request = self
            .http
            .get(&format!("http://{}/experimental/session", self.address))
            .set("Authorization", &self.authorization)
            .query("roots", "true")
            .query("limit", "100");
        if let Some(cursor) = cursor {
            request = request.query("cursor", cursor);
        }
        let response = request.call().map_err(|error| error.to_string())?;
        let next = response.header("x-next-cursor").map(ToOwned::to_owned);
        let rows: Vec<Session> =
            serde_json::from_reader(response.into_reader()).map_err(|error| error.to_string())?;
        let sessions = rows
            .into_iter()
            .map(ImportSession::try_from)
            .collect::<Result<_, _>>()?;
        Ok((sessions, next))
    }
}

impl Drop for SessionServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(Deserialize)]
struct Session {
    id: String,
    directory: PathBuf,
    title: Option<String>,
    time: SessionTime,
}

#[derive(Deserialize)]
struct SessionTime {
    updated: i64,
}

impl TryFrom<Session> for ImportSession {
    type Error = String;

    fn try_from(session: Session) -> Result<Self, Self::Error> {
        if !session.directory.is_absolute() {
            return Err("OpenCode reported a session with a relative workspace".into());
        }
        Ok(Self {
            agent: AgentId::OpenCode,
            session_id: session.id,
            workspace: session.directory,
            title: session.title,
            updated_at: chrono::DateTime::from_timestamp_millis(session.time.updated)
                .map(|date| date.to_rfc3339()),
        })
    }
}
