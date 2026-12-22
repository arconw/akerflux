//! Isolated global skills round-trip, CLI compatibility and permission checks.
//!
//! Every profile, workspace and temporary file lives under
//! `.tmp/akerflux-acp/09-global-skills`. No live desktop profile is touched.

#![allow(clippy::too_many_lines)]

use akerflux::acp::Launch;
use akerflux::agents::AgentId;
use akerflux::app::{Controller, LaunchProvider};
use akerflux::skills::{Skill, SkillError, SkillsSettings};
use akerflux::store::{PersistedState, Store, UiSettings};
use akerflux::ui::{AppBridge, AppWindow};
use serde_json::{Value, json};
use slint::{Model, ModelRc, VecModel};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::rc::Rc;
use std::sync::Arc;
use std::cell::RefCell;
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_akerflux");
const FIXTURE: &str = env!("CARGO_BIN_EXE_acp-fixture");
const TIMEOUT: Duration = Duration::from_secs(15);

fn scratch_root() -> PathBuf {
    let root =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp/akerflux-acp/09-global-skills");
    fs::create_dir_all(&root).expect("create global skills scratch root");
    root
}

fn scratch() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("run-")
        .tempdir_in(scratch_root())
        .expect("create isolated global skills dir")
}

fn workspace(root: &Path, name: &str) -> PathBuf {
    let path = root.join(name);
    fs::create_dir_all(&path).expect("workspace");
    path
}

fn cli_raw(profile: &Path, owner: bool, grant: Option<&str>, args: &[&str]) -> Output {
    let mut command = Command::new(BIN);
    command.arg("--json");
    if owner {
        command.arg("--owner");
    }
    if let Some(grant) = grant {
        command.arg("--grant").arg(grant);
    }
    command
        .arg("--profile")
        .arg(profile)
        .args(args)
        .env_remove("AKERFLUX_CALLER")
        .env_remove("AKERFLUX_GRANT")
        .env_remove("AKERFLUX_ENDPOINT")
        .env_remove("AKERFLUX_PROFILE");
    command.output().expect("run akerflux CLI")
}

fn parse_json(bytes: &[u8]) -> Value {
    let text = String::from_utf8_lossy(bytes);
    let line = text
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("");
    serde_json::from_str(line)
        .unwrap_or_else(|error| panic!("expected JSON output, got {error}: {text:?}"))
}

fn owner_json(profile: &Path, args: &[&str]) -> Value {
    let output = cli_raw(profile, true, None, args);
    assert!(
        output.status.success(),
        "owner CLI {args:?} failed ({}): {}\nstdout: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    parse_json(&output.stdout)
}

fn grant_json(profile: &Path, grant: &str, args: &[&str]) -> (Option<i32>, Value, String) {
    let output = cli_raw(profile, false, Some(grant), args);
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    (output.status.code(), parse_json(&output.stdout), stderr)
}

fn grant_success(profile: &Path, grant: &str, args: &[&str]) -> Value {
    let (code, value, stderr) = grant_json(profile, grant, args);
    assert_eq!(
        code,
        Some(0),
        "grant CLI {args:?} failed: {value} / {stderr}"
    );
    value
}

fn owner_failure(profile: &Path, args: &[&str]) -> (i32, Value) {
    let output = cli_raw(profile, true, None, args);
    assert!(
        !output.status.success(),
        "owner CLI {args:?} unexpectedly succeeded: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    (
        output.status.code().unwrap_or(-1),
        parse_json(&output.stdout),
    )
}

struct Host {
    child: Option<Child>,
    profile: PathBuf,
    log: PathBuf,
}

impl Host {
    fn start(profile: &Path, dir: &Path) -> Self {
        fs::create_dir_all(profile).expect("profile dir");
        let log = dir.join("host.log");
        let mut host = Self {
            child: None,
            profile: profile.to_path_buf(),
            log,
        };
        host.spawn();
        host.wait_ready();
        host
    }

    fn spawn(&mut self) {
        let stderr = fs::File::create(&self.log).expect("host log");
        let child = Command::new(BIN)
            .arg("--json")
            .arg("--profile")
            .arg(&self.profile)
            .args(["host", "start"])
            .env_remove("AKERFLUX_CALLER")
            .env_remove("AKERFLUX_GRANT")
            .env_remove("AKERFLUX_ENDPOINT")
            .env_remove("AKERFLUX_PROFILE")
            .stdout(Stdio::null())
            .stderr(Stdio::from(stderr))
            .spawn()
            .expect("start host");
        self.child = Some(child);
    }

    fn wait_ready(&mut self) {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if cli_raw(&self.profile, true, None, &["status"])
                .status
                .success()
            {
                return;
            }
            if let Some(status) = self
                .child
                .as_mut()
                .and_then(|child| child.try_wait().ok().flatten())
            {
                panic!("host exited early with {status}");
            }
            assert!(
                Instant::now() < deadline,
                "host not ready:\n{}",
                fs::read_to_string(&self.log).unwrap_or_default()
            );
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    fn stop(&mut self) {
        let _ = cli_raw(&self.profile, true, None, &["host", "stop"]);
        if let Some(mut child) = self.child.take() {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) if Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(25));
                    }
                    _ => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                }
            }
        }
    }

    fn restart(&mut self) {
        self.stop();
        self.spawn();
        self.wait_ready();
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.stop();
    }
}

fn issue_token(profile: &Path, caller: &str, allow: &[&str]) -> String {
    let mut args = vec!["grant", "issue", "--caller", caller];
    for allow in allow {
        args.push("--allow");
        args.push(allow);
    }
    owner_json(profile, &args)["token"]
        .as_str()
        .expect("grant token")
        .to_owned()
}

fn pending_for_target(profile: &Path, capability: &str, target: &str) -> Value {
    let pending = owner_json(profile, &["permissions", "pending"])["requests"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    pending
        .clone()
        .into_iter()
        .find(|request| {
            request["capability"] == capability
                && request["target"] == target
                && request["status"] == "pending"
        })
        .unwrap_or_else(|| panic!("missing pending {capability} for {target}: {pending:?}"))
}

fn approve(profile: &Path, request: &str) -> Value {
    owner_json(
        profile,
        &["permissions", "approve", request, "--scope", "profile"],
    )
}

#[test]
fn store_round_trip_and_old_settings_without_skills_stay_compatible() {
    let dir = scratch();
    let path = dir.path().join("state.json");
    let store = Store::new(&path);
    let legacy = PersistedState::empty(UiSettings::default());
    store.save(&legacy).expect("seed legacy state");
    let mut value: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let object = value.as_object_mut().expect("state object");
    object.remove("skills");
    fs::write(&path, serde_json::to_vec_pretty(&value).unwrap()).unwrap();

    let loaded = store.load().expect("old settings load");
    assert!(loaded.skills.skills.is_empty());
    assert_eq!(loaded.ui, UiSettings::default());

    let mut skills = SkillsSettings::default();
    let added = skills
        .add(
            " Release-Checks ",
            "Verify the package and release notes before publishing.",
            "# Checks\n\n- Run tests\n- Read notes",
            true,
        )
        .expect("add skill");
    assert_eq!(added.name, "release-checks");
    assert_eq!(
        added.body,
        "# Checks\n\n- Run tests\n- Read notes",
        "Markdown body round-trips exactly"
    );
    skills
        .add("disabled-skill", "Kept while off", "body", false)
        .expect("disabled skill");
    let mut state = PersistedState::empty(UiSettings::default());
    state.skills = skills.clone();
    store.save(&state).expect("save skills");
    let reloaded = store.load().expect("reload skills");
    assert_eq!(reloaded.skills, skills);
    assert_eq!(
        reloaded.skills.skill("release-checks").unwrap().body,
        "# Checks\n\n- Run tests\n- Read notes"
    );
    assert!(
        !reloaded
            .skills
            .skill("disabled-skill")
            .unwrap()
            .enabled
    );

    // Invalid and duplicate records are rejected by validation rather than
    // silently persisted.
    let mut bad = skills;
    bad.skills.push(Skill {
        name: "release-checks".into(),
        description: "duplicate".into(),
        body: "body".into(),
        enabled: true,
    });
    assert!(bad.validate().is_err());
    let mut controller = Controller::load(None, Arc::new(|_| unreachable!()));
    controller
        .skill_add("release-checks", "desc", "body", true)
        .expect("controller add");
    assert!(matches!(
        controller.skill_add("RELEASE-CHECKS", "desc", "body", true),
        Err(SkillError::Conflict(_))
    ));
    assert_eq!(
        controller.skills().skill(" release-checks ").unwrap().body,
        "body"
    );
}

#[test]
fn owner_cli_round_trip_persists_and_offline_builtin_skill_show_still_works() {
    let dir = scratch();
    let profile = dir.path().join("profile");
    for args in [vec!["skill", "show"], vec!["skill", "show", "subagents"]] {
        let mut command = Command::new(BIN);
        command.arg("--json").arg("--profile").arg(&profile);
        command.args(&args);
        command
            .env_remove("AKERFLUX_CALLER")
            .env_remove("AKERFLUX_GRANT")
            .env_remove("AKERFLUX_ENDPOINT")
            .env_remove("AKERFLUX_PROFILE");
        let output = command.output().expect("run offline built-in skill");
        assert!(
            output.status.success(),
            "built-in skill must work offline: {:?} -> {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
        let shown = parse_json(&output.stdout);
        assert!(shown["content"].as_str().is_some_and(|text| !text.is_empty()));
        assert!(!profile.exists(), "offline built-ins must not create a profile/host");
    }

    let mut host = Host::start(&profile, dir.path());
    let catalog = owner_json(&profile, &["catalog"]);
    let skills = catalog["operations"]
        .as_array()
        .expect("operations")
        .iter()
        .filter(|operation| operation["group"] == "skills")
        .map(|operation| operation["id"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(
        skills,
        [
            "skills.list",
            "skills.show",
            "skills.add",
            "skills.edit",
            "skills.enable",
            "skills.disable",
            "skills.delete"
        ]
    );

    let added = owner_json(
        &profile,
        &[
            "skills",
            "add",
            " Release-Checks ",
            "--description",
            "Verify the package",
            "--body",
            "# Release\n\nRun checks.",
        ],
    );
    assert_eq!(added["skill"]["name"], "release-checks");
    assert_eq!(added["skill"]["enabled"], true);
    assert!(added["skill"].get("body").is_none());

    let listed = owner_json(&profile, &["skills", "list"]);
    let rows = listed["skills"].as_array().expect("skills list");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["name"], "release-checks");
    assert_eq!(rows[0]["description"], "Verify the package");
    assert_eq!(rows[0]["enabled"], true);
    assert!(
        rows[0].get("body").is_none(),
        "list metadata must not include the full Markdown body: {listed}"
    );

    let shown = owner_json(&profile, &["skills", "show", "Release-Checks"]);
    assert_eq!(shown["content"], "# Release\n\nRun checks.");
    assert_eq!(shown["skill"]["body"], "# Release\n\nRun checks.");

    let compatibility = owner_json(&profile, &["skill", "show", "release-checks"]);
    assert_eq!(compatibility, json!({ "content": "# Release\n\nRun checks." }));

    let (code, failure) = owner_failure(
        &profile,
        &[
            "skills",
            "add",
            "../escape",
            "--description",
            "Unsafe name",
            "--body",
            "body",
        ],
    );
    assert_eq!(code, 2);
    assert_eq!(failure["error"]["code"], "invalid_argument");
    let (code, failure) = owner_failure(
        &profile,
        &[
            "skills",
            "add",
            "release-checks",
            "--description",
            "Duplicate",
            "--body",
            "body",
        ],
    );
    assert_eq!(code, 5);
    assert_eq!(failure["error"]["code"], "conflict");

    host.restart();
    let persisted = owner_json(&profile, &["skills", "list"]);
    assert_eq!(persisted["skills"][0]["name"], "release-checks");

    let edited = owner_json(
        &profile,
        &[
            "skills",
            "edit",
            "release-checks",
            "--name",
            "release-verify",
            "--description",
            "Verify releases",
            "--body",
            "# Updated\n\nCheck the notes.",
        ],
    );
    assert_eq!(edited["skill"]["name"], "release-verify");
    assert_eq!(edited["skill"]["description"], "Verify releases");
    assert!(edited["skill"].get("body").is_none());
    let updated = owner_json(&profile, &["skills", "show", "release-verify"]);
    assert_eq!(updated["content"], "# Updated\n\nCheck the notes.");

    let disabled = owner_json(&profile, &["skills", "disable", "release-verify"]);
    assert_eq!(disabled["skill"]["enabled"], false);
    assert!(disabled["skill"].get("body").is_none());
    let listed = owner_json(&profile, &["skills", "list"]);
    assert_eq!(listed["skills"][0]["enabled"], false);
    let enabled = owner_json(&profile, &["skills", "enable", "RELEASE-VERIFY"]);
    assert_eq!(enabled["skill"]["enabled"], true);

    let deleted = owner_json(&profile, &["skills", "delete", "release-verify"]);
    assert_eq!(deleted["deleted"], true);
    assert_eq!(deleted["name"], "release-verify");
    let (code, failure) = owner_failure(&profile, &["skills", "show", "release-verify"]);
    assert_eq!(code, 5);
    assert_eq!(failure["error"]["code"], "not_found");
}

#[test]
fn scoped_agent_permissions_use_exact_normalized_targets_and_hide_disabled_skills() {
    let dir = scratch();
    let profile = dir.path().join("profile");
    let _host = Host::start(&profile, dir.path());
    owner_json(
        &profile,
        &[
            "skills",
            "add",
            "release-checks",
            "--description",
            "Verify releases",
            "--body",
            "PRIVATE ENABLED BODY",
        ],
    );
    owner_json(
        &profile,
        &[
            "skills",
            "add",
            "hidden-skill",
            "--description",
            "Disabled skill",
            "--body",
            "PRIVATE DISABLED BODY",
            "--disabled",
        ],
    );

    let reader = issue_token(
        &profile,
        "skills-reader",
        &["skills.list", "skills.show", "permissions.request"],
    );
    let listed = grant_success(&profile, &reader, &["skills", "list"]);
    let rows = listed["skills"].as_array().expect("agent skills list");
    assert_eq!(rows.len(), 1, "disabled skills stay hidden: {listed}");
    assert_eq!(rows[0]["name"], "release-checks");
    assert!(rows[0].get("body").is_none());
    assert!(!listed.to_string().contains("hidden-skill"));
    assert!(!listed.to_string().contains("PRIVATE ENABLED BODY"));

    let shown = grant_success(&profile, &reader, &["skills", "show", " Release-Checks "]);
    assert_eq!(shown["content"], "PRIVATE ENABLED BODY");
    assert_eq!(shown["skill"]["name"], "release-checks");

    let disabled = grant_json(&profile, &reader, &["skills", "show", "hidden-skill"]);
    assert_eq!(disabled.0, Some(5));
    assert_eq!(disabled.1["error"]["code"], "not_found");
    assert!(!disabled.1.to_string().contains("PRIVATE DISABLED BODY"));

    let compatibility = grant_success(&profile, &reader, &["skill", "show", "release-checks"]);
    assert_eq!(compatibility["content"], "PRIVATE ENABLED BODY");

    // Writes without policy/grant approval request the exact normalized target.
    let writer = issue_token(
        &profile,
        "skills-writer",
        &[
            "skills.list",
            "skills.show",
            "permissions.request",
            "permissions.requests",
            "permissions.status",
        ],
    );
    let blocked = grant_json(
        &profile,
        &writer,
        &[
            "skills",
            "edit",
            " Release-Checks ",
            "--description",
            "Updated description",
        ],
    );
    assert_eq!(blocked.0, Some(4));
    assert_eq!(blocked.1["error"]["code"], "permission_request_pending");
    let request = pending_for_target(&profile, "skills.edit", "release-checks");
    assert_eq!(request["scope"], "profile");
    assert_eq!(request["status"], "pending");
    let request_id = request["id"].as_str().expect("request id").to_owned();
    approve(&profile, &request_id);

    // Approval for the exact normalized target lets a differently cased or
    // padded spelling through, and the update applies to the same skill.
    let edited = grant_success(
        &profile,
        &writer,
        &[
            "skills",
            "edit",
            " Release-Checks ",
            "--description",
            "Updated description",
        ],
    );
    assert_eq!(edited["skill"]["name"], "release-checks");
    assert_eq!(edited["skill"]["description"], "Updated description");

    // A matching grant for one target cannot authorize another skill.
    let other = grant_json(
        &profile,
        &writer,
        &[
            "skills",
            "edit",
            "hidden-skill",
            "--description",
            "Changed",
        ],
    );
    assert_eq!(other.0, Some(4));
    assert_eq!(other.1["error"]["code"], "permission_request_pending");
    let other_request = pending_for_target(&profile, "skills.edit", "hidden-skill");
    assert_ne!(other_request["id"], request_id.as_str());

    // The same target under another capability is not a bypass.
    let delete_attempt = grant_json(
        &profile,
        &writer,
        &["skills", "delete", "release-checks"],
    );
    assert_eq!(delete_attempt.0, Some(4));
    assert_eq!(
        delete_attempt.1["error"]["code"],
        "permission_request_pending"
    );
    let delete_request = pending_for_target(&profile, "skills.delete", "release-checks");
    assert_ne!(delete_request["id"], request_id.as_str());

    // Explicit approval requests also use normalized targets and only the
    // profile scope; a wrong scope is rejected without creating a request.
    let pending_before = owner_json(&profile, &["permissions", "pending"]);
    let bad_scope = grant_json(
        &profile,
        &writer,
        &[
            "permissions",
            "request",
            "--capability",
            "skills.edit",
            "--target",
            "release-checks",
            "--scope",
            "agent",
            "--reason",
            "scope bypass attempt",
        ],
    );
    assert_eq!(bad_scope.0, Some(2));
    assert_eq!(bad_scope.1["error"]["code"], "invalid_argument");
    let pending_after = owner_json(&profile, &["permissions", "pending"]);
    assert_eq!(pending_before, pending_after);
    let bad_target = grant_json(
        &profile,
        &writer,
        &[
            "permissions",
            "request",
            "--capability",
            "skills.edit",
            "--target",
            "../release-checks",
            "--scope",
            "profile",
            "--reason",
            "bad target",
        ],
    );
    assert_eq!(bad_target.0, Some(2));
    assert_eq!(bad_target.1["error"]["code"], "invalid_argument");

    // Add uses the new normalized name as the approval target.
    let add_blocked = grant_json(
        &profile,
        &writer,
        &[
            "skills",
            "add",
            " New-Skill ",
            "--description",
            "New skill",
            "--body",
            "new body",
        ],
    );
    assert_eq!(add_blocked.0, Some(4));
    let add_request = pending_for_target(&profile, "skills.add", "new-skill");
    approve(&profile, add_request["id"].as_str().expect("add request id"));
    let added = grant_success(
        &profile,
        &writer,
        &[
            "skills",
            "add",
            " New-Skill ",
            "--description",
            "New skill",
            "--body",
            "new body",
        ],
    );
    assert_eq!(added["skill"]["name"], "new-skill");
}


#[test]
fn settings_skills_page_adds_edits_toggles_and_confirms_delete() {
    i_slint_backend_testing::init_no_event_loop();
    let dir = scratch();
    let store = Store::new(dir.path().join("state.json"));
    let controller = Controller::load(Some(store.clone()), Arc::new(|_| unreachable!()));
    let ui = AppWindow::new().expect("headless Slint window");
    let configs = Rc::new(VecModel::from(Vec::<akerflux::ui::AgentConfig>::new()));
    ui.set_agent_configs(ModelRc::from(configs.clone()));
    let bridge = AppBridge::attach(&ui, Rc::new(RefCell::new(controller)), configs);

    ui.invoke_skill_add(
        " Release-Checks ".into(),
        "Verify the package".into(),
        "# Body".into(),
    );
    let rows = ui.get_skills();
    assert_eq!(rows.row_count(), 1);
    let row = rows.row_data(0).expect("added skill row");
    assert_eq!(row.name.as_str(), "release-checks");
    assert_eq!(row.description.as_str(), "Verify the package");
    assert_eq!(row.body.as_str(), "# Body");
    assert!(row.enabled);
    assert_eq!(ui.get_skill_error().as_str(), "");

    ui.invoke_skill_toggle("release-checks".into(), false);
    assert!(!ui.get_skills().row_data(0).expect("toggled row").enabled);
    assert_eq!(ui.get_skill_notice().as_str(), "Disabled skill release-checks.");

    ui.invoke_skill_edit(
        "release-checks".into(),
        "release-verify".into(),
        "Verify releases".into(),
        "# Updated".into(),
    );
    let row = ui.get_skills().row_data(0).expect("edited row");
    assert_eq!(row.name.as_str(), "release-verify");
    assert_eq!(row.description.as_str(), "Verify releases");
    assert_eq!(row.body.as_str(), "# Updated");

    ui.invoke_skill_request_delete("release-verify".into());
    assert!(ui.get_skill_confirm_open());
    assert_eq!(ui.get_skill_confirm_title().as_str(), "Delete release-verify?");
    assert_eq!(
        bridge.controller.borrow().skills().skills.len(),
        1,
        "delete waits for confirmation"
    );
    ui.invoke_skill_cancel_confirm();
    assert!(!ui.get_skill_confirm_open());
    assert_eq!(bridge.controller.borrow().skills().skills.len(), 1);

    ui.invoke_skill_request_delete("release-verify".into());
    ui.invoke_skill_confirm();
    assert_eq!(ui.get_skills().row_count(), 0);
    assert_eq!(ui.get_skill_confirm_open(), false);
    assert_eq!(ui.get_skill_notice().as_str(), "Deleted skill release-verify.");

    ui.invoke_skill_add("bad name".into(), "desc".into(), "body".into());
    assert_eq!(ui.get_skills().row_count(), 0);
    assert!(ui.get_skill_error().as_str().contains("lowercase"));
    bridge.save().expect("save skills state");
    assert!(store.load().expect("reload").skills.skills.is_empty());
}

#[test]
fn prompts_receive_enabled_names_and_descriptions_only_and_never_bodies() {
    let dir = scratch();
    let store = Store::new(dir.path().join("state.json"));
    let marker = dir.path().join("prompt.marker");
    let launch: LaunchProvider = {
        let marker = marker.clone();
        Arc::new(move |_| {
            Ok(Launch::new(FIXTURE)
                .args(["--mode", "cancel", "--marker-file"])
                .arg(marker.as_os_str()))
        })
    };
    let mut controller = Controller::load(Some(store.clone()), launch);
    controller
        .skill_add(
            "release-checks",
            "Verify the package before publishing",
            "SECRET RELEASE BODY",
            true,
        )
        .expect("enabled skill");
    controller
        .skill_add("hidden-skill", "Hidden description", "HIDDEN BODY", false)
        .expect("disabled skill");
    let workspace = workspace(dir.path(), "workspace");
    let thread = controller.create_thread(AgentId::OpenCode, &workspace);
    assert!(controller.send(thread, "first prompt"));
    wait_for_marker(&mut controller, &marker, "prompt-skills:", TIMEOUT);
    let log = fs::read_to_string(&marker).expect("marker log");
    assert!(log.contains("release-checks: Verify the package before publishing"));
    assert!(!log.contains("SECRET RELEASE BODY"));
    assert!(!log.contains("hidden-skill"));
    assert!(!log.contains("Hidden description"));
    assert!(!log.contains("HIDDEN BODY"));

    controller
        .skill_set_enabled("release-checks", false)
        .expect("disable skill");
    assert!(controller.send(thread, "second prompt"));
    wait_for_marker(&mut controller, &marker, "prompt:second", TIMEOUT);
    let log = fs::read_to_string(&marker).expect("marker log");
    assert_eq!(
        log.matches("prompt-skills:").count(),
        1,
        "disabled skills must not be injected into later prompts: {log}"
    );
    assert!(!log.contains("SECRET RELEASE BODY"));
    assert!(!log.contains("HIDDEN BODY"));

    controller.save().expect("save controller state");
    controller.shutdown();
    assert!(store.load().expect("saved store").skills.skills[0].enabled == false);
}

fn wait_for_marker(
    controller: &mut Controller,
    marker: &Path,
    needle: &str,
    timeout: Duration,
) {
    let deadline = Instant::now() + timeout;
    loop {
        controller.poll();
        if fs::read_to_string(marker)
            .ok()
            .is_some_and(|log| log.contains(needle))
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for marker {needle:?}; log: {}",
            fs::read_to_string(marker).unwrap_or_default()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}
