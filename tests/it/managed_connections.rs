//! Managed connection catalog, installation, persistence, UI callback and CLI.
//!
//! Synthetic Claude archives copy the deterministic ACP fixture, so the real
//! Claude Code CLI and adapter are never launched. Live OpenCode and Codex
//! installs are opt-in with `--ignored`.

use akerflux::acp::Launch;
use akerflux::agents::{AgentId, ConnectorTemplate};
use akerflux::app::{CheckState, Controller, LaunchProvider, UpdatePhase, UpdateState};
use akerflux::managed::catalog;
use akerflux::managed::download::Source;
use akerflux::managed::install::{Plan, PlanArtifact};
use akerflux::managed::state::{ManagedInstall, ManagedSettings};
use akerflux::managed::{ArchiveFormat, Artifact};
use akerflux::store::{AgentSetting, AgentSettings, PersistedState, Store, UiSettings};
use akerflux::ui::{AgentConfig, AppBridge, AppWindow};
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use slint::{Model, ModelRc, VecModel};
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_akerflux");
const FIXTURE: &str = env!("CARGO_BIN_EXE_acp-fixture");
const TIMEOUT: Duration = Duration::from_secs(15);

fn scratch() -> tempfile::TempDir {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join(".tmp/akerflux-acp/13-managed-connections/tests");
    std::fs::create_dir_all(&root).expect("create managed test root");
    tempfile::Builder::new()
        .prefix("m-")
        .tempdir_in(root)
        .expect("temporary managed profile")
}

fn fixture_launch() -> LaunchProvider {
    Arc::new(|_agent| Ok(Launch::new(FIXTURE).args(["--mode", "basic"])))
}

/// A PATH with only the disposable profile and the managed package itself, so
/// the live check cannot resolve a developer-installed agent launcher.
fn isolated_agent_path(profile: &Path, agent: AgentId) -> OsString {
    let bin = profile.join("path-bin");
    std::fs::create_dir_all(&bin).expect("isolated PATH directory");
    let managed = profile
        .join("managed/agents")
        .join(agent.template_key())
        .join(catalog::entry(agent).version);
    let mut dirs = vec![bin, managed.clone()];
    if agent == AgentId::Codex {
        dirs.push(managed.join("runtime"));
        dirs.push(managed.join("runtime/bin"));
    }
    std::env::join_paths(dirs).expect("isolated PATH")
}

fn path_contains_command(path: &OsStr, command: &str) -> bool {
    let extensions: &[&str] = if cfg!(windows) {
        &["", ".exe", ".cmd", ".bat"]
    } else {
        &[""]
    };
    std::env::split_paths(path).any(|dir| {
        extensions.iter().any(|extension| {
            let candidate = dir.join(format!("{command}{extension}"));
            candidate.is_file() && is_executable(&candidate)
        })
    })
}

fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        path.metadata()
            .is_ok_and(|metadata| metadata.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

fn hex(bytes: impl AsRef<[u8]>) -> String {
    bytes
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// A synthetic Claude package: the paired CLI plus the ACP executable. The ACP
/// executable delegates to the deterministic fixture, so the real Claude Code
/// CLI and adapter are never read or launched.
fn synthetic_claude_archive(root: &Path) -> (PathBuf, String) {
    let archive = root.join("claude-synthetic.tar.gz");
    let encoder = flate2::write::GzEncoder::new(
        std::fs::File::create(&archive).expect("archive file"),
        flate2::Compression::default(),
    );
    let mut builder = tar::Builder::new(encoder);
    let adapter = format!("#!/bin/sh\nexec '{}' --mode basic \"$@\"\n", FIXTURE);
    for (name, body) in [
        ("claude-agent-acp", adapter.as_bytes()),
        ("claude", b"#!/bin/sh\nexit 0\n".as_slice()),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_size(body.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        builder
            .append_data(&mut header, name, body)
            .expect("append fixture");
    }
    let encoder = builder.into_inner().expect("tar encoder");
    encoder.finish().expect("finish archive");
    let bytes = std::fs::read(&archive).expect("read archive");
    let digest = format!("sha256:{}", hex(Sha256::digest(&bytes)));
    (archive, digest)
}

fn claude_plan(profile: &Path, archive: &Path, digest: &str) -> Plan {
    let root = profile
        .join("managed/agents/claude-code")
        .join(catalog::CLAUDE_VERSION);
    Plan {
        agent: AgentId::ClaudeCode,
        version: catalog::CLAUDE_VERSION.to_owned(),
        root: root.clone(),
        artifacts: vec![PlanArtifact {
            artifact: Artifact {
                name: "claude-synthetic.tar.gz",
                url: "https://example.invalid/claude-synthetic.tar.gz",
                digest: Box::leak(digest.to_owned().into_boxed_str()),
                format: ArchiveFormat::TarGz,
                strip_components: 0,
                destination: "",
                max_bytes: 32 * 1024 * 1024,
            },
            source: Source::Local(archive.to_path_buf()),
        }],
        command: root.join("claude-agent-acp"),
        args: Vec::new(),
        env: Vec::new(),
        required: vec![root.join("claude-agent-acp"), root.join("claude")],
        delay: None,
    }
}

fn pump_controller(
    controller: &mut Controller,
    timeout: Duration,
    mut done: impl FnMut(&Controller) -> bool,
) {
    let deadline = Instant::now() + timeout;
    loop {
        controller.poll();
        if done(controller) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for a managed install"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn managed_running(controller: &Controller, agent: AgentId) -> bool {
    matches!(
        controller.managed_status(agent).state.as_str(),
        "downloading" | "verifying" | "installing" | "checking"
    )
}

#[test]
fn synthetic_claude_install_selects_persists_and_reloads() {
    let scratch = scratch();
    let profile = scratch.path().join("p");
    std::fs::create_dir_all(&profile).expect("profile");
    let store = Store::new(profile.join("state.json"));
    let mut controller = Controller::load(Some(store.clone()), fixture_launch());
    controller.upsert_agent_setting(AgentSetting {
        id: "claude-code".into(),
        enabled: true,
        command: FIXTURE.into(),
        args: "--mode basic".into(),
        env: String::new(),
        ..Default::default()
    });
    let (archive, digest) = synthetic_claude_archive(scratch.path());
    let plan = claude_plan(&profile, &archive, &digest);
    let install_root = plan.root.clone();
    controller.start_managed_plan(plan.clone()).expect("start");
    pump_controller(&mut controller, TIMEOUT, |controller| {
        !managed_running(controller, AgentId::ClaudeCode)
    });
    let status = controller.managed_status(AgentId::ClaudeCode);
    assert_eq!(status.state, "installed", "{status:?}");
    assert!(status.selected);
    assert_eq!(status.check.as_ref().expect("check").outcome, "available");
    assert!(install_root.join("claude-agent-acp").is_file());
    assert_eq!(
        controller
            .agent_settings()
            .agents
            .iter()
            .find(|setting| setting.id == "claude-code")
            .expect("setting")
            .command,
        plan.command.display().to_string()
    );
    assert!(controller.save().expect("save"));

    let mut reloaded = Controller::load(Some(store), fixture_launch());
    let record = reloaded
        .managed_settings()
        .get("claude-code")
        .expect("persisted managed record");
    assert_eq!(record.version, catalog::CLAUDE_VERSION);
    let status = reloaded.managed_status(AgentId::ClaudeCode);
    assert!(status.installed);
    assert!(status.selected);

    let team = reloaded
        .create_connector(
            akerflux::agents::ConnectorTemplate::ClaudeCode,
            "Claude Team".into(),
        )
        .unwrap();
    let mut setting = reloaded.agent_setting(team).unwrap();
    assert_eq!(setting.command, plan.command.display().to_string());
    setting.env = "CLAUDE_CONFIG_DIR=/workspace/claude-team".into();
    reloaded.upsert_agent_setting(setting.clone());
    reloaded
        .start_managed_install(team)
        .expect("reuse package for the named connector");
    pump_controller(&mut reloaded, TIMEOUT, |controller| {
        !managed_running(controller, team)
    });
    assert!(reloaded.managed_status(team).selected);
    assert_eq!(reloaded.agent_setting(team).unwrap(), setting);
    assert!(
        reloaded
            .agent_setting(AgentId::ClaudeCode)
            .unwrap()
            .env
            .is_empty()
    );
}

#[test]
fn install_failure_preserves_settings_and_retry_succeeds() {
    let scratch = scratch();
    let profile = scratch.path().join("p");
    std::fs::create_dir_all(&profile).expect("profile");
    let mut controller = Controller::load(None, fixture_launch());
    controller.set_managed_root(profile.join("managed"));
    controller.upsert_agent_setting(AgentSetting {
        id: "claude-code".into(),
        enabled: true,
        command: FIXTURE.into(),
        args: "--mode basic".into(),
        env: String::new(),
        ..Default::default()
    });
    let (archive, digest) = synthetic_claude_archive(scratch.path());
    let good = claude_plan(&profile, &archive, &digest);
    let mut bad = good.clone();
    bad.artifacts[0].artifact.digest =
        "sha256:0000000000000000000000000000000000000000000000000000000000000000";
    bad.version = "0.113.0-bad".into();
    bad.root = profile.join("managed/agents/claude-code/0.113.0-bad");
    bad.command = bad.root.join("claude-agent-acp");
    bad.required = vec![bad.command.clone(), bad.root.join("claude")];
    controller.start_managed_plan(bad).expect("start bad");
    pump_controller(&mut controller, TIMEOUT, |controller| {
        !managed_running(controller, AgentId::ClaudeCode)
    });
    let status = controller.managed_status(AgentId::ClaudeCode);
    assert_eq!(status.state, "failed", "{status:?}");
    assert!(!status.installed);
    assert!(controller.managed_settings().get("claude-code").is_none());
    assert_eq!(
        controller
            .agent_settings()
            .agents
            .iter()
            .find(|setting| setting.id == "claude-code")
            .expect("setting")
            .command,
        FIXTURE
    );

    controller.start_managed_plan(good.clone()).expect("retry");
    pump_controller(&mut controller, TIMEOUT, |controller| {
        !managed_running(controller, AgentId::ClaudeCode)
    });
    let status = controller.managed_status(AgentId::ClaudeCode);
    assert_eq!(status.state, "installed", "{status:?}");
    assert!(status.selected);
    assert_eq!(
        controller
            .agent_settings()
            .agents
            .iter()
            .find(|setting| setting.id == "claude-code")
            .expect("setting")
            .command,
        good.command.display().to_string()
    );
}

#[test]
fn failed_upgrade_keeps_the_persisted_version() {
    let scratch = scratch();
    let profile = scratch.path().join("p");
    std::fs::create_dir_all(&profile).expect("profile");
    let mut controller = Controller::load(None, fixture_launch());
    controller.set_managed_root(profile.join("managed"));
    controller.upsert_agent_setting(AgentSetting {
        id: "claude-code".into(),
        enabled: true,
        command: FIXTURE.into(),
        args: "--mode basic".into(),
        env: String::new(),
        ..Default::default()
    });
    let (archive, digest) = synthetic_claude_archive(scratch.path());
    let good = claude_plan(&profile, &archive, &digest);
    controller
        .start_managed_plan(good.clone())
        .expect("install");
    pump_controller(&mut controller, TIMEOUT, |controller| {
        !managed_running(controller, AgentId::ClaudeCode)
    });
    let installed = controller.managed_status(AgentId::ClaudeCode);
    assert_eq!(installed.state, "installed", "{installed:?}");
    assert_eq!(installed.version.as_deref(), Some(catalog::CLAUDE_VERSION));

    let mut bad = claude_plan(&profile, &archive, &digest);
    bad.version = "0.113.0-upgrade".into();
    bad.root = profile.join("managed/agents/claude-code/0.113.0-upgrade");
    bad.command = bad.root.join("claude-agent-acp");
    bad.required = vec![bad.command.clone(), bad.root.join("claude")];
    bad.artifacts[0].artifact.digest =
        "sha256:0000000000000000000000000000000000000000000000000000000000000000";
    controller.start_managed_plan(bad).expect("start upgrade");
    pump_controller(&mut controller, TIMEOUT, |controller| {
        !managed_running(controller, AgentId::ClaudeCode)
    });
    let failed = controller.managed_status(AgentId::ClaudeCode);
    assert_eq!(failed.state, "failed", "{failed:?}");
    assert!(failed.installed);
    assert_eq!(failed.version.as_deref(), Some(catalog::CLAUDE_VERSION));
    let record = controller
        .managed_settings()
        .get("claude-code")
        .expect("previous install record");
    assert_eq!(record.version, catalog::CLAUDE_VERSION);
    assert_eq!(
        controller
            .agent_settings()
            .agents
            .iter()
            .find(|setting| setting.id == "claude-code")
            .expect("setting")
            .command,
        good.command.display().to_string()
    );
}

#[test]
fn cancellation_keeps_settings_and_a_retry_installs() {
    let scratch = scratch();
    let profile = scratch.path().join("p");
    std::fs::create_dir_all(&profile).expect("profile");
    let mut controller = Controller::load(None, fixture_launch());
    controller.set_managed_root(profile.join("managed"));
    controller.upsert_agent_setting(AgentSetting {
        id: "claude-code".into(),
        enabled: true,
        command: FIXTURE.into(),
        args: "--mode basic".into(),
        env: String::new(),
        ..Default::default()
    });
    let (archive, digest) = synthetic_claude_archive(scratch.path());
    let mut plan = claude_plan(&profile, &archive, &digest);
    plan.delay = Some(Duration::from_millis(300));
    let install_root = plan.root.clone();
    controller.start_managed_plan(plan.clone()).expect("start");
    controller
        .cancel_managed_install(AgentId::ClaudeCode)
        .expect("cancel");
    pump_controller(&mut controller, TIMEOUT, |controller| {
        !managed_running(controller, AgentId::ClaudeCode)
    });
    let status = controller.managed_status(AgentId::ClaudeCode);
    assert_eq!(status.state, "cancelled", "{status:?}");
    assert!(!install_root.exists(), "cancelled staging was removed");
    assert_eq!(
        controller
            .agent_settings()
            .agents
            .iter()
            .find(|setting| setting.id == "claude-code")
            .expect("setting")
            .command,
        FIXTURE
    );

    plan.delay = None;
    controller.start_managed_plan(plan).expect("retry");
    pump_controller(&mut controller, TIMEOUT, |controller| {
        !managed_running(controller, AgentId::ClaudeCode)
    });
    assert_eq!(
        controller.managed_status(AgentId::ClaudeCode).state,
        "installed"
    );
}

#[test]
fn slint_install_callback_reuses_the_installed_package() {
    i_slint_backend_testing::init_no_event_loop();
    let scratch = scratch();
    let profile = scratch.path().join("p");
    std::fs::create_dir_all(&profile).expect("profile");
    let mut controller = Controller::load(None, fixture_launch());
    controller.set_managed_root(profile.join("managed"));
    let (archive, digest) = synthetic_claude_archive(scratch.path());
    let plan = claude_plan(&profile, &archive, &digest);
    controller.start_managed_plan(plan).expect("seed install");
    pump_controller(&mut controller, TIMEOUT, |controller| {
        !managed_running(controller, AgentId::ClaudeCode)
    });
    assert_eq!(
        controller.managed_status(AgentId::ClaudeCode).state,
        "installed"
    );

    let ui = AppWindow::new().expect("headless window");
    let configs = Rc::new(VecModel::from(vec![AgentConfig {
        id: "claude-code".into(),
        name: "Claude Code".into(),
        cli: "claude".into(),
        command: FIXTURE.into(),
        args: "--mode basic".into(),
        enabled: true,
        can_install: true,
        ..Default::default()
    }]));
    ui.set_agent_configs(ModelRc::from(configs.clone()));
    let bridge = AppBridge::attach(&ui, Rc::new(RefCell::new(controller)), configs.clone());
    ui.invoke_agent_install(0);
    let deadline = Instant::now() + TIMEOUT;
    loop {
        bridge.pump(&ui);
        let config = configs.row_data(0).expect("agent row");
        if config.install_status == "installed" {
            assert!(config.managed);
            assert!(config.install_detail.contains("Initialize succeeded"));
            break;
        }
        assert!(
            Instant::now() < deadline,
            "UI callback timed out: {config:?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        bridge
            .controller
            .borrow()
            .managed_status(AgentId::ClaudeCode)
            .selected
    );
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
            .expect("start host");
        let mut host = Self {
            child,
            profile: profile.to_path_buf(),
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if cli_raw(&host.profile, None, &["version"]).status.success() {
                return host;
            }
            if let Some(status) = host.child.try_wait().expect("host status") {
                use std::io::Read;
                let mut stderr = String::new();
                if let Some(mut pipe) = host.child.stderr.take() {
                    let _ = pipe.read_to_string(&mut stderr);
                }
                panic!("host exited early with {status}: {stderr}");
            }
            assert!(Instant::now() < deadline, "host did not become ready");
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = cli_raw(&self.profile, None, &["host", "stop"]);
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

fn cli_raw(profile: &Path, grant: Option<&str>, args: &[&str]) -> Output {
    let mut command = Command::new(BIN);
    command.arg("--json").arg("--profile").arg(profile);
    if let Some(grant) = grant {
        command.arg("--grant").arg(grant);
    } else {
        command.arg("--owner");
    }
    command.args(args).output().expect("run CLI")
}

fn cli_json(profile: &Path, grant: Option<&str>, args: &[&str]) -> Value {
    let output = cli_raw(profile, grant, args);
    assert!(
        output.status.success(),
        "CLI {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("CLI JSON")
}

fn seed_reusable_opencode(profile: &Path) {
    let dir = profile
        .join("managed/agents/opencode")
        .join(catalog::OPENCODE_VERSION);
    std::fs::create_dir_all(&dir).expect("managed dir");
    let command = dir.join("opencode");
    std::fs::write(
        &command,
        format!("#!/bin/sh\nexec '{}' --mode basic \"$@\"\n", FIXTURE),
    )
    .expect("managed launcher");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&command, std::fs::Permissions::from_mode(0o755))
            .expect("launcher mode");
    }
    let mut state = PersistedState::empty(UiSettings::default());
    state.agents = AgentSettings {
        agents: vec![AgentSetting {
            id: "opencode".into(),
            enabled: true,
            command: command.display().to_string(),
            args: String::new(),
            env: String::new(),
            ..Default::default()
        }],
        ..Default::default()
    };
    state.managed = ManagedSettings {
        installs: vec![ManagedInstall {
            agent: "opencode".into(),
            version: catalog::OPENCODE_VERSION.into(),
            dir: dir.display().to_string(),
            command: command.display().to_string(),
            args: String::new(),
            env: String::new(),
            artifacts: Vec::new(),
            installed_at: 1,
        }],
        ..Default::default()
    };
    Store::new(profile.join("state.json"))
        .save(&state)
        .expect("seed state");
}
#[test]
fn cli_catalog_install_status_and_permissions() {
    let scratch = scratch();
    let profile = scratch.path().join("p");
    std::fs::create_dir_all(&profile).expect("profile");
    seed_reusable_opencode(&profile);
    let host = Host::start(&profile);

    let catalog = cli_json(&profile, None, &["agents", "catalog"]);
    assert!(catalog["target"].as_str().is_some());
    assert!(
        catalog["agents"]
            .as_array()
            .expect("agents")
            .iter()
            .any(|agent| agent["agent"] == "opencode" && agent["supported"] == true)
    );

    let issue = cli_json(
        &profile,
        None,
        &[
            "grant",
            "issue",
            "--caller",
            "installer",
            "--allow",
            "agents.list",
        ],
    );
    let grant = issue["token"].as_str().expect("grant token");
    let denied = cli_raw(&profile, Some(grant), &["agents", "install", "opencode"]);
    assert_eq!(
        denied.status.code(),
        Some(4),
        "install must be policy-gated"
    );

    let started = cli_json(&profile, None, &["agents", "install", "opencode", "--wait"]);
    assert_eq!(started["install"]["state"], "installed", "{started}");
    let status = cli_json(&profile, None, &["agents", "status", "opencode"]);
    assert_eq!(status["install"]["selected"], true);
    let check = cli_json(&profile, None, &["agents", "check", "opencode"]);
    assert_eq!(check["available"], true, "{check}");
    let listed = cli_json(&profile, None, &["agents", "list"]);
    assert_eq!(listed["agents"].as_array().unwrap().len(), 1);
    assert_eq!(listed["agents"][0]["managed"]["state"], "installed");

    drop(host);
    let restarted = Host::start(&profile);
    let listed = cli_json(&profile, None, &["agents", "list"]);
    assert_eq!(listed["agents"][0]["managed"]["installed"], true);
    assert_eq!(listed["agents"][0]["managed"]["selected"], true);
    drop(restarted);
}

#[test]
#[ignore = "queries published registries and release asset metadata"]
fn catalog_assets_are_published_and_match_registry_integrity() {
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(30))
        .build();
    let node_shasums = node_shasums(&agent, catalog::CODEX_NODE_VERSION);
    let mut releases = HashMap::new();
    let mut checked = 0;
    for entry in catalog::CATALOG {
        for target in catalog::Target::ALL {
            let Some(artifacts) = entry.artifacts(target) else {
                continue;
            };
            for artifact in artifacts {
                checked += 1;
                if let Some((tarball, integrity)) = npm_metadata(&agent, artifact.url) {
                    assert_eq!(tarball, artifact.url, "{}", artifact.name);
                    assert_eq!(integrity, artifact.digest, "{}", artifact.name);
                    continue;
                }
                if let Some((name, digest)) =
                    github_asset_digest(&agent, &mut releases, artifact.url)
                {
                    assert_eq!(name, artifact.name);
                    assert_eq!(digest, artifact.digest, "{}", artifact.name);
                    continue;
                }
                if let Some((_, file)) = artifact
                    .url
                    .strip_prefix("https://nodejs.org/dist/")
                    .and_then(|path| path.split_once('/'))
                {
                    let hash = node_shasums
                        .get(file)
                        .unwrap_or_else(|| panic!("{} missing from SHASUMS256.txt", artifact.name));
                    assert_eq!(
                        artifact.digest,
                        format!("sha256:{hash}"),
                        "{}",
                        artifact.name
                    );
                    continue;
                }
                let response = agent
                    .head(artifact.url)
                    .call()
                    .unwrap_or_else(|error| panic!("{}: {error}", artifact.url));
                assert_eq!(response.status(), 200, "{}", artifact.url);
            }
        }
    }
    assert!(checked >= 30, "only checked {checked} artifacts");
}

fn github_asset_digest(
    agent: &ureq::Agent,
    releases: &mut HashMap<String, Vec<(String, String)>>,
    url: &str,
) -> Option<(String, String)> {
    let rest = url.strip_prefix("https://github.com/")?;
    let mut parts = rest.split('/');
    let owner = parts.next()?;
    let repo = parts.next()?;
    if parts.next()? != "releases" || parts.next()? != "download" {
        return None;
    }
    let tag = parts.next()?;
    let asset = parts.next()?;
    let release_url = format!("https://api.github.com/repos/{owner}/{repo}/releases/tags/{tag}");
    let assets = releases.entry(release_url.clone()).or_insert_with(|| {
        let response = agent
            .get(&release_url)
            .call()
            .unwrap_or_else(|error| panic!("{release_url}: {error}"));
        let value: Value = serde_json::from_str(&response.into_string().expect("release metadata"))
            .expect("release metadata JSON");
        value["assets"]
            .as_array()
            .expect("release assets")
            .iter()
            .map(|asset| {
                (
                    asset["name"].as_str().expect("asset name").to_owned(),
                    asset["digest"]
                        .as_str()
                        .expect("published asset digest")
                        .to_owned(),
                )
            })
            .collect()
    });
    let (name, digest) = assets
        .iter()
        .find(|(name, _)| name == asset)
        .unwrap_or_else(|| panic!("{asset} is not a published asset of {release_url}"));
    Some((name.clone(), digest.clone()))
}

fn node_shasums(agent: &ureq::Agent, version: &str) -> HashMap<String, String> {
    let url = format!("https://nodejs.org/dist/v{version}/SHASUMS256.txt");
    let response = agent
        .get(&url)
        .call()
        .unwrap_or_else(|error| panic!("{url}: {error}"));
    response
        .into_string()
        .expect("Node.js checksums")
        .lines()
        .filter_map(|line| {
            let (hash, file) = line.split_once(char::is_whitespace)?;
            Some((file.trim().to_owned(), hash.to_owned()))
        })
        .collect()
}

fn npm_metadata(agent: &ureq::Agent, url: &str) -> Option<(String, String)> {
    let path = url.strip_prefix("https://registry.npmjs.org/")?;
    let (package, file) = path.split_once("/-/")?;
    let base = package.rsplit('/').next()?;
    let version = file
        .strip_prefix(&format!("{base}-"))?
        .strip_suffix(".tgz")?;
    let response = agent
        .get(&format!("https://registry.npmjs.org/{package}/{version}"))
        .call()
        .unwrap_or_else(|error| panic!("registry metadata for {package}@{version}: {error}"));
    let value: Value = serde_json::from_str(&response.into_string().expect("registry metadata"))
        .expect("registry metadata JSON");
    Some((
        value["dist"]["tarball"].as_str()?.to_owned(),
        value["dist"]["integrity"].as_str()?.to_owned(),
    ))
}

#[test]
#[ignore = "downloads the official managed artifacts"]
fn live_managed_opencode_and_codex_install_and_initialize() {
    let scratch = scratch();
    for agent in [AgentId::OpenCode, AgentId::Codex] {
        let profile = scratch.path().join(agent.template_key());
        std::fs::create_dir_all(&profile).expect("profile");
        let store = Store::new(profile.join("state.json"));
        let mut controller = Controller::load(Some(store), fixture_launch());
        controller.set_managed_root(profile.join("managed"));
        let home = profile.join("home");
        for directory in [
            home.clone(),
            profile.join("xdg-config"),
            profile.join("xdg-data"),
            profile.join("xdg-cache"),
        ] {
            std::fs::create_dir_all(&directory).expect("disposable agent data");
        }
        let mut env = vec![
            ("HOME".into(), home.display().to_string()),
            (
                "XDG_CONFIG_HOME".into(),
                profile.join("xdg-config").display().to_string(),
            ),
            (
                "XDG_DATA_HOME".into(),
                profile.join("xdg-data").display().to_string(),
            ),
            (
                "XDG_CACHE_HOME".into(),
                profile.join("xdg-cache").display().to_string(),
            ),
        ];
        let path = isolated_agent_path(&profile, agent);
        for command in ["codex", "codex-acp", "opencode"] {
            assert!(
                !path_contains_command(&path, command),
                "the live test must not rely on a globally installed {command}"
            );
        }
        env.push(("PATH".into(), path.to_string_lossy().into_owned()));
        if agent == AgentId::Codex {
            let codex_home = profile.join("codex-home");
            std::fs::create_dir_all(&codex_home).expect("codex home");
            env.push(("CODEX_HOME".into(), codex_home.display().to_string()));
        }
        controller.set_agent_launch_env(agent, env);
        controller.start_managed_install(agent).expect("start live");
        pump_controller(&mut controller, Duration::from_secs(1800), |controller| {
            !managed_running(controller, agent)
        });
        let status = controller.managed_status(agent);
        assert_eq!(
            status.check.as_ref().expect("check").outcome,
            "available",
            "{agent:?}: {status:?}"
        );
        assert_eq!(status.state, "installed", "{agent:?}: {status:?}");
        assert!(status.selected, "{agent:?}: {status:?}");
    }
}

/// Publishes `version` of the Claude package and serves it from `archive`.
#[cfg(unix)]
fn publish_claude_update(controller: &mut Controller, version: &str, archive: &Path) {
    let target = akerflux::managed::Target::current().expect("target");
    let name = catalog::entry(AgentId::ClaudeCode)
        .artifacts(target)
        .expect("package")[0]
        .name;
    let url = format!(
        "https://github.com/agentclientprotocol/claude-agent-acp/releases/download/v{version}/{name}"
    );
    let digest = format!(
        "sha256:{}",
        hex(Sha256::digest(std::fs::read(archive).expect("archive")))
    );
    controller.set_update_mirror(url.clone(), archive);
    let release = serde_json::json!({
        "tag_name": format!("v{version}"),
        "assets": [{ "name": name, "browser_download_url": url, "digest": digest }],
    });
    controller.enable_adapter_updates(Arc::new(move |_| Ok(release.clone())));
    pump_controller(controller, TIMEOUT, |controller| {
        controller.adapter_update_view().check != CheckState::Checking
    });
}

/// Installs the pinned synthetic package and adds a second account connector.
#[cfg(unix)]
fn two_claude_connectors(scratch: &Path) -> (Controller, AgentId, PathBuf) {
    let profile = scratch.join("p");
    std::fs::create_dir_all(&profile).expect("profile");
    let mut controller = Controller::load(None, fixture_launch());
    controller.set_managed_root(profile.join("managed"));
    let (archive, digest) = synthetic_claude_archive(scratch);
    controller
        .start_managed_plan(claude_plan(&profile, &archive, &digest))
        .expect("install");
    pump_controller(&mut controller, TIMEOUT, |controller| {
        !managed_running(controller, AgentId::ClaudeCode)
    });
    let team = controller
        .create_connector(ConnectorTemplate::from_key("claude-code").unwrap(), "Team".into())
        .expect("connector");
    let setting = controller.agent_setting(team).expect("team");
    controller.upsert_agent_setting(AgentSetting {
        env: "CLAUDE_CONFIG_DIR=/team".into(),
        ..setting
    });
    (controller, team, archive)
}

#[cfg(unix)]
fn updating(controller: &Controller) -> bool {
    controller.adapter_update_view().phase == UpdatePhase::Downloading
}

#[cfg(unix)]
#[test]
fn an_approved_update_moves_every_connector_and_keeps_its_environment() {
    let scratch = scratch();
    let (mut controller, team, archive) = two_claude_connectors(scratch.path());
    publish_claude_update(&mut controller, "9.0.0", &archive);

    let view = controller.adapter_update_view();
    assert!(view.open);
    assert_eq!(view.rows.len(), 1);
    assert!(view.rows[0].major);
    let record = controller.managed_settings().get("claude-code").unwrap();
    assert_eq!(record.version, catalog::CLAUDE_VERSION, "nothing without approval");

    controller.download_adapter_updates();
    pump_controller(&mut controller, TIMEOUT, |controller| !updating(controller));

    assert!(!controller.adapter_update_view().open);
    let record = controller.managed_settings().get("claude-code").unwrap().clone();
    assert_eq!(record.version, "9.0.0");
    for agent in [AgentId::ClaudeCode, team] {
        assert_eq!(controller.agent_setting(agent).unwrap().command, record.command);
    }
    assert_eq!(
        controller.agent_setting(team).unwrap().env,
        "CLAUDE_CONFIG_DIR=/team"
    );
}

#[cfg(unix)]
#[test]
fn a_failed_check_keeps_the_previous_package_and_later_stays_quiet() {
    let scratch = scratch();
    let (mut controller, team, _) = two_claude_connectors(scratch.path());
    let previous = controller.agent_setting(team).unwrap().command;

    let broken = scratch.path().join("broken.tar.gz");
    let encoder = flate2::write::GzEncoder::new(
        std::fs::File::create(&broken).unwrap(),
        flate2::Compression::default(),
    );
    let mut builder = tar::Builder::new(encoder);
    for name in ["claude-agent-acp", "claude"] {
        let body = b"#!/bin/sh\nexit 1\n";
        let mut header = tar::Header::new_gnu();
        header.set_size(body.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        builder.append_data(&mut header, name, body.as_slice()).unwrap();
    }
    builder.into_inner().unwrap().finish().unwrap();
    publish_claude_update(&mut controller, "9.0.0", &broken);

    controller.download_adapter_updates();
    pump_controller(&mut controller, TIMEOUT, |controller| !updating(controller));
    let view = controller.adapter_update_view();
    assert_eq!(view.phase, UpdatePhase::Failed);
    assert_eq!(
        view.rows[0].state,
        UpdateState::Failed("connection check failed".into())
    );
    assert_eq!(controller.agent_setting(team).unwrap().command, previous);
    let record = controller.managed_settings().get("claude-code").unwrap();
    assert_eq!(record.version, catalog::CLAUDE_VERSION);

    controller.dismiss_adapter_updates();
    let view = controller.adapter_update_view();
    assert!(!view.open);
    assert_eq!(view.rows.len(), 1, "the card keeps its Update button");

    publish_claude_update(&mut controller, "9.0.1", &broken);
    assert!(controller.adapter_update_view().open, "a newer release asks again");
}
