//! Focused CLI checks for batch session import.
//!
//! Every profile and workspace lives under `.tmp/akerflux-acp/10-batch-import`.

use akerflux::agents::AgentId;
use akerflux::store::{AgentSetting, AgentSettings, PersistedState, Store, UiSettings};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_akerflux");
const FIXTURE: &str = env!("CARGO_BIN_EXE_acp-fixture");
const TIMEOUT: Duration = Duration::from_secs(15);

fn scratch() -> tempfile::TempDir {
    let root =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp/akerflux-acp/10-batch-import/tests");
    std::fs::create_dir_all(&root).expect("create batch import test root");
    tempfile::Builder::new()
        .prefix("batch-")
        .tempdir_in(root)
        .expect("temporary profile")
}

struct Host {
    child: Child,
    profile: PathBuf,
}

impl Host {
    fn start(profile: &Path) -> Self {
        let child = Command::new(BIN)
            .arg("--json")
            .arg("--profile")
            .arg(profile)
            .args(["host", "start"])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start headless host");
        let mut host = Self {
            child,
            profile: profile.to_path_buf(),
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let output = cli_raw(&host.profile, &["version"]);
            if output.status.success() {
                return host;
            }
            if let Some(status) = host.child.try_wait().expect("host status") {
                panic!("host exited early with {status}");
            }
            assert!(Instant::now() < deadline, "timed out waiting for host");
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = cli_raw(&self.profile, &["host", "stop"]);
            let deadline = Instant::now() + Duration::from_secs(3);
            while self.child.try_wait().ok().flatten().is_none() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            if self.child.try_wait().ok().flatten().is_none() {
                let _ = self.child.kill();
            }
        }
        let _ = self.child.wait();
    }
}

fn cli_raw(profile: &Path, args: &[&str]) -> Output {
    Command::new(BIN)
        .arg("--json")
        .arg("--profile")
        .arg(profile)
        .arg("--owner")
        .args(args)
        .env_remove("AKERFLUX_CALLER")
        .env_remove("AKERFLUX_GRANT")
        .env_remove("AKERFLUX_ENDPOINT")
        .env_remove("AKERFLUX_PROFILE")
        .output()
        .expect("run akerflux CLI")
}

fn cli_json(profile: &Path, args: &[&str]) -> Value {
    let output = cli_raw(profile, args);
    assert!(
        output.status.success(),
        "CLI {args:?} failed with {:?}: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("machine JSON output")
}

fn seed_agent(profile: &Path, workspace: &Path, mode: &str) {
    let mut state = PersistedState::empty(UiSettings::default());
    state.agents = AgentSettings {
        agents: vec![AgentSetting {
            id: AgentId::OpenCode.as_str().into_owned(),
            enabled: true,
            command: FIXTURE.into(),
            args: format!("--mode {mode} --list-cwd {}", workspace.display()),
            env: String::new(),
            ..Default::default()
        }],
        ..Default::default()
    };
    Store::new(profile.join("state.json"))
        .save(&state)
        .expect("seed agent setting");
}

fn loaded_listing(profile: &Path) -> Value {
    let listing = cli_json(profile, &["sessions", "list", "opencode"]);
    assert_eq!(listing["started"], true);
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let state = cli_json(profile, &["sessions", "state"]);
        if state["loading"] == false
            && state["sessions"]
                .as_array()
                .is_some_and(|sessions| sessions.len() == 2)
        {
            return state;
        }
        assert!(Instant::now() < deadline, "timed out waiting for listing");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn cli_batch_import_keeps_single_form_and_reports_partial_failures() {
    let scratch = scratch();
    let profile = scratch.path().join("profile");
    let workspace = scratch.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("workspace");
    seed_agent(&profile, &workspace, "list-load-resume");
    let _host = Host::start(&profile);

    let listing = loaded_listing(&profile);
    let listing_id = listing["listing_id"].as_str().expect("listing id");
    let batch = cli_json(
        &profile,
        &["sessions", "import", "1", "0", "--listing-id", listing_id],
    );
    assert_eq!(batch["imported"], 2);
    assert_eq!(batch["failed"], 0);
    let results = batch["results"].as_array().expect("results");
    assert_eq!(
        results
            .iter()
            .map(|result| result["index"].as_u64().unwrap())
            .collect::<Vec<_>>(),
        [1, 0]
    );
    assert!(
        results
            .iter()
            .all(|result| { result["ok"] == true && result["thread"]["id"].as_u64().is_some() })
    );
    let closed = cli_json(&profile, &["sessions", "state"]);
    assert!(closed["listing_id"].is_null());
    assert_eq!(closed["sessions"].as_array().map(Vec::len), Some(0));

    let listing = loaded_listing(&profile);
    let listing_id = listing["listing_id"].as_str().expect("listing id");
    let single = cli_json(
        &profile,
        &["sessions", "import", "0", "--listing-id", listing_id],
    );
    assert!(single["thread"]["id"].as_u64().is_some());
    assert!(single.get("results").is_none());
    assert!(single.get("import").is_some());

    std::fs::remove_dir_all(&workspace).expect("remove workspace");
    let listing = loaded_listing(&profile);
    let listing_id = listing["listing_id"].as_str().expect("listing id");
    let failed = cli_raw(
        &profile,
        &["sessions", "import", "0", "1", "--listing-id", listing_id],
    );
    assert_eq!(failed.status.code(), Some(5));
    let body: Value = serde_json::from_slice(&failed.stdout).expect("batch result JSON");
    assert_eq!(body["imported"], 0);
    assert_eq!(body["failed"], 2);
    assert!(
        body["results"]
            .as_array()
            .is_some_and(|results| results.iter().all(|result| {
                result["ok"] == false
                    && result["error"]
                        .as_str()
                        .is_some_and(|error| error.contains("Workspace folder not found"))
            }))
    );
    let still_open = cli_json(&profile, &["sessions", "state"]);
    assert_eq!(still_open["listing_id"].as_str(), Some(listing_id));
}

#[test]
fn batch_waits_for_each_adapter_session_to_open() {
    let scratch = scratch();
    let profile = scratch.path().join("profile");
    let workspace = scratch.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("workspace");
    seed_agent(&profile, &workspace, "list-load-partial");
    let _host = Host::start(&profile);
    let listing = loaded_listing(&profile);
    let listing_id = listing["listing_id"].as_str().expect("listing id");

    let output = cli_raw(
        &profile,
        &["sessions", "import", "0", "1", "--listing-id", listing_id],
    );
    assert_eq!(output.status.code(), Some(5));
    let batch: Value = serde_json::from_slice(&output.stdout).expect("batch result JSON");
    assert_eq!(batch["imported"], 1);
    assert_eq!(batch["failed"], 1);
    assert_eq!(batch["results"][0]["index"], 0);
    assert_eq!(batch["results"][0]["ok"], false);
    assert!(
        batch["results"][0]["error"]
            .as_str()
            .unwrap()
            .contains("fixture refused")
    );
    assert_eq!(batch["results"][1]["index"], 1);
    assert_eq!(batch["results"][1]["ok"], true);
    assert!(batch["results"][1]["thread"]["id"].as_u64().is_some());
    assert_eq!(
        cli_json(&profile, &["sessions", "state"])["listing_id"],
        listing_id
    );
}
