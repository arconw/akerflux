//! Plugin package lifecycle and supervised runtime checks with disposable
//! fixtures under `.tmp/akerflux-acp/10-plugin-runtime/tests`.
//!
//! No Claude Code process is started. Plugin fixtures are the only packages.

use akerflux::extensions::registry::Registry;
use akerflux::extensions::{ContributionKind, ExtensionHost, HookOutcome};
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const FIXTURE: &str = env!("CARGO_BIN_EXE_plugin-fixture");
const BIN: &str = env!("CARGO_BIN_EXE_akerflux");

fn scratch() -> tempfile::TempDir {
    let root =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp/akerflux-acp/10-plugin-runtime/tests");
    fs::create_dir_all(&root).expect("create plugin test root");
    tempfile::Builder::new()
        .prefix("plugin-")
        .tempdir_in(root)
        .expect("temporary plugin profile")
}

fn host(root: &Path) -> ExtensionHost {
    let mut host = ExtensionHost::open(root.join("profile"));
    host.start_enabled();
    host
}

fn manifest(id: &str, version: &str, mode: &str, marker: &Path, capabilities: &[&str]) -> Value {
    json!({
        "manifest_version": 1,
        "id": id,
        "name": format!("Fixture {id}"),
        "version": version,
        "entry": {
            "command": FIXTURE,
            "args": [
                "--mode", mode,
                "--marker-file", marker.display().to_string()
            ]
        },
        "capabilities": capabilities
    })
}

fn package(root: &Path, mut manifest: Value, name: &str) -> PathBuf {
    let directory = root.join(name);
    fs::create_dir_all(&directory).expect("package directory");
    manifest["manifest_version"] = json!(1);
    fs::write(
        directory.join("akerflux-plugin.json"),
        serde_json::to_vec_pretty(&manifest).expect("manifest JSON"),
    )
    .expect("write manifest");
    directory
}

fn add_contributions(manifest: &mut Value, kind: &str, id: &str) {
    if manifest.get(kind).is_none() {
        manifest[kind] = json!([]);
    }
    manifest[kind]
        .as_array_mut()
        .expect("contribution array")
        .push(json!({ "id": id, "title": id }));
}

fn read_marker(path: &Path) -> Vec<String> {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(ToOwned::to_owned)
        .collect()
}

fn wait_for_marker(path: &Path, needle: &str) -> Vec<String> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let lines = read_marker(path);
        if lines.iter().any(|line| line.contains(needle)) {
            return lines;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {needle:?} in {lines:?}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn install_enable_invoke_configure_disable_and_uninstall() {
    let scratch = scratch();
    let root = scratch.path();
    let marker = root.join("marker.log");
    let mut spec = manifest(
        "dev.akerflux.lifecycle",
        "1.0.0",
        "normal",
        &marker,
        &["commands.register", "queries.register", "tools.export"],
    );
    spec["settings"] = json!([
        { "id": "greeting", "label": "Greeting", "type": "string", "default": "hello" },
        { "id": "count", "label": "Count", "type": "integer", "default": 2 }
    ]);
    add_contributions(&mut spec, "commands", "ping");
    add_contributions(&mut spec, "queries", "status");
    add_contributions(&mut spec, "tools", "lookup");
    let source = package(root, spec, "lifecycle-1");
    let mut host = host(root);

    let inspection = host.inspect_source(&source, None).expect("inspect source");
    assert_eq!(inspection.manifest.id, "dev.akerflux.lifecycle");
    assert!(inspection.digest.starts_with("sha256:"));
    assert!(
        host.inspect_source(&source, Some(&"0".repeat(64))).is_err(),
        "a locally supplied digest is verified"
    );

    let installed = host
        .install(&source, Some(&inspection.digest))
        .expect("install");
    assert!(!installed.enabled);
    assert_eq!(installed.state, "disabled");
    assert_eq!(installed.settings["greeting"], "hello");
    assert!(
        host.contributions().is_empty(),
        "disabled plugins have no live contributions"
    );

    let enabled = host.enable("dev.akerflux.lifecycle").expect("enable");
    assert_eq!(enabled.state, "running");
    assert!(enabled.pid.is_some());
    assert!(host.has_contribution("dev.akerflux.lifecycle/command/ping"));

    let output = host
        .invoke(
            "dev.akerflux.lifecycle",
            ContributionKind::Command,
            "ping",
            json!({ "name": "world" }),
            Some(2_000),
        )
        .expect("invoke command");
    assert_eq!(output.pointer("/output/kind"), Some(&json!("command")));
    assert_eq!(output.pointer("/output/input/name"), Some(&json!("world")));

    let configured = host
        .configure(
            "dev.akerflux.lifecycle",
            &[("greeting".to_owned(), json!("hi"))].into_iter().collect(),
        )
        .expect("configure");
    assert_eq!(configured.settings["greeting"], "hi");
    assert!(
        host.configure(
            "dev.akerflux.lifecycle",
            &[("greeting".to_owned(), json!(7))].into_iter().collect(),
        )
        .is_err(),
        "typed settings reject the wrong type"
    );
    wait_for_marker(&marker, "settings");

    let disabled = host.disable("dev.akerflux.lifecycle").expect("disable");
    assert_eq!(disabled.state, "disabled");
    assert!(
        !host.has_contribution("dev.akerflux.lifecycle/command/ping"),
        "disable revokes live registrations"
    );
    assert!(
        host.invoke(
            "dev.akerflux.lifecycle",
            ContributionKind::Command,
            "ping",
            json!({}),
            None
        )
        .is_err()
    );

    host.enable("dev.akerflux.lifecycle").expect("re-enable");
    let removed = host.uninstall("dev.akerflux.lifecycle").expect("uninstall");
    assert_eq!(removed.id, "dev.akerflux.lifecycle");
    assert!(host.list().is_empty());
    assert!(
        host.inspect_source(&source, None).is_ok(),
        "the source package is untouched"
    );
}

#[test]
fn archive_install_verifies_the_archive_digest() {
    use flate2::Compression;
    use flate2::write::GzEncoder;

    let scratch = scratch();
    let root = scratch.path();
    let marker = root.join("archive.log");
    let mut spec = manifest(
        "dev.akerflux.archive",
        "1.0.0",
        "normal",
        &marker,
        &["commands.register"],
    );
    add_contributions(&mut spec, "commands", "ping");
    let source = package(root, spec, "archive-source");
    let archive_path = root.join("archive.tar.gz");
    let encoder = GzEncoder::new(
        std::fs::File::create(&archive_path).expect("archive file"),
        Compression::default(),
    );
    let mut builder = tar::Builder::new(encoder);
    builder
        .append_dir_all(".", &source)
        .expect("append package");
    builder.into_inner().expect("tar").finish().expect("gzip");
    let digest = akerflux::extensions::package::sha256_file(&archive_path).expect("digest");
    let mut host = host(root);
    let inspected = host
        .inspect_source(&archive_path, Some(&digest))
        .expect("inspect archive");
    assert_eq!(inspected.source.kind, "archive");
    let installed = host
        .install(&archive_path, Some(&format!("sha256:{digest}")))
        .expect("install archive");
    assert_eq!(installed.source.kind, "archive");
    host.enable("dev.akerflux.archive").expect("enable archive");
    host.invoke(
        "dev.akerflux.archive",
        ContributionKind::Command,
        "ping",
        json!({}),
        None,
    )
    .expect("invoke archive plugin");
    assert!(
        host.install(&archive_path, Some(&"0".repeat(64))).is_err(),
        "a mismatching archive digest is rejected"
    );
}

#[test]
fn update_requires_capability_review_and_rolls_back_failures() {
    let scratch = scratch();
    let root = scratch.path();
    let marker = root.join("marker.log");
    let mut first = manifest(
        "dev.akerflux.update",
        "1.0.0",
        "normal",
        &marker,
        &["commands.register"],
    );
    add_contributions(&mut first, "commands", "ping");
    let first_source = package(root, first, "update-1");
    let mut host = host(root);
    host.install(&first_source, None).expect("install v1");
    host.enable("dev.akerflux.update").expect("enable v1");
    let same = host
        .update("dev.akerflux.update", &first_source, None, false)
        .expect_err("the same version is rejected");
    assert!(same.contains("already has version"), "{same}");

    let mut second = manifest(
        "dev.akerflux.update",
        "2.0.0",
        "normal",
        &marker,
        &["commands.register", "tools.export"],
    );
    add_contributions(&mut second, "commands", "ping");
    add_contributions(&mut second, "tools", "exported");
    let second_source = package(root, second, "update-2");
    let review = host
        .update("dev.akerflux.update", &second_source, None, false)
        .expect_err("new capabilities require review");
    assert!(review.contains("review"), "{review}");
    let current = host.summary("dev.akerflux.update").expect("summary");
    assert_eq!(current.version, "1.0.0");
    assert_eq!(current.state, "running");
    assert!(!host.has_contribution("dev.akerflux.update/tool/exported"));

    let mut broken = manifest(
        "dev.akerflux.update",
        "2.0.0",
        "fail-init",
        &marker,
        &["commands.register", "tools.export"],
    );
    add_contributions(&mut broken, "commands", "ping");
    let broken_source = package(root, broken, "update-fail-init");
    let failure = host
        .update("dev.akerflux.update", &broken_source, None, true)
        .expect_err("startup failure rolls back");
    assert!(
        failure.contains("failure") || failure.contains("exited"),
        "{failure}"
    );
    let rolled_back = host.summary("dev.akerflux.update").expect("summary");
    assert_eq!(rolled_back.version, "1.0.0");
    assert_eq!(rolled_back.state, "running");
    assert!(
        rolled_back
            .last_error
            .as_deref()
            .is_some_and(|error| error.contains("kept version")),
        "{:?}",
        rolled_back.last_error
    );
    host.invoke(
        "dev.akerflux.update",
        ContributionKind::Command,
        "ping",
        json!({}),
        Some(2_000),
    )
    .expect("the old version still runs");

    let accepted = host
        .update("dev.akerflux.update", &second_source, None, true)
        .expect("accepted update");
    assert_eq!(accepted.version, "2.0.0");
    assert_eq!(accepted.state, "running");
    assert!(host.has_contribution("dev.akerflux.update/tool/exported"));
    assert!(
        !root
            .join("profile/plugins/packages/dev.akerflux.update/1.0.0")
            .exists(),
        "the superseded package is removed after a successful update"
    );

    let mut unhealthy = manifest(
        "dev.akerflux.update",
        "3.0.0",
        "fail-health",
        &marker,
        &["commands.register", "tools.export"],
    );
    add_contributions(&mut unhealthy, "commands", "ping");
    add_contributions(&mut unhealthy, "tools", "exported");
    let unhealthy_source = package(root, unhealthy, "update-fail-health");
    let failure = host
        .update("dev.akerflux.update", &unhealthy_source, None, true)
        .expect_err("health failure rolls back");
    assert!(failure.contains("health"), "{failure}");
    let restored = host.summary("dev.akerflux.update").expect("summary");
    assert_eq!(restored.version, "2.0.0");
    assert_eq!(restored.state, "running");
    assert!(host.has_contribution("dev.akerflux.update/tool/exported"));
}

#[test]
fn successful_restart_clears_a_persisted_startup_error() {
    let scratch = scratch();
    let root = scratch.path();
    let profile = root.join("profile");
    let marker = root.join("restart.log");
    let id = "dev.akerflux.restart";
    let source = package(
        root,
        manifest(id, "1.0.0", "normal", &marker, &[]),
        "restart-1",
    );
    let mut host = host(root);
    host.install(&source, None).expect("install");
    host.enable(id).expect("enable the first run");
    drop(host);

    let failing = manifest(id, "1.0.0", "fail-init-once", &marker, &[]);
    fs::write(
        profile
            .join("plugins/packages")
            .join(id)
            .join("1.0.0/akerflux-plugin.json"),
        serde_json::to_vec_pretty(&failing).expect("manifest JSON"),
    )
    .expect("rewrite the installed manifest");

    let mut failed_host = ExtensionHost::open(&profile);
    assert!(failed_host.start_enabled());
    let failed = failed_host.summary(id).expect("summary");
    assert_eq!(failed.state, "error");
    assert!(
        failed
            .last_error
            .as_deref()
            .is_some_and(|error| error.contains("initialize failure")),
        "{:?}",
        failed.last_error
    );
    drop(failed_host);

    let mut recovered = ExtensionHost::open(&profile);
    assert!(recovered.start_enabled());
    let summary = recovered.summary(id).expect("summary");
    assert_eq!(summary.state, "running");
    assert_eq!(
        summary.last_error, None,
        "a successful start clears the persisted error"
    );
    let registry = registry_json(&profile.join("plugins.json"));
    assert!(
        registry["plugins"][0].get("last_error").is_none(),
        "the cleared error is durable: {registry}"
    );
}

#[test]
fn runtime_rejects_an_incompatible_protocol_version() {
    let scratch = scratch();
    let root = scratch.path();
    let marker = root.join("bad-protocol.log");
    let id = "dev.akerflux.protocol";
    let source = package(
        root,
        manifest(id, "1.0.0", "bad-protocol", &marker, &[]),
        "bad-protocol",
    );
    let mut host = host(root);
    host.install(&source, None).expect("install");
    let error = host
        .enable(id)
        .expect_err("an incompatible protocol version is rejected");
    assert!(error.contains("protocol version"), "{error}");
    let summary = host.summary(id).expect("summary");
    assert_eq!(summary.state, "disabled");
    assert!(
        summary
            .last_error
            .as_deref()
            .is_some_and(|error| error.contains("protocol version")),
        "{:?}",
        summary.last_error
    );
    assert!(host.contributions().is_empty());
}

#[test]
fn namespaces_and_permission_revocation_are_isolated() {
    let scratch = scratch();
    let root = scratch.path();
    let first_marker = root.join("first.log");
    let second_marker = root.join("second.log");
    let mut first = manifest(
        "dev.akerflux.alpha",
        "1.0.0",
        "normal",
        &first_marker,
        &["commands.register"],
    );
    add_contributions(&mut first, "commands", "ping");
    let mut second = manifest(
        "dev.akerflux.beta",
        "1.0.0",
        "normal",
        &second_marker,
        &["commands.register"],
    );
    add_contributions(&mut second, "commands", "ping");
    let first_source = package(root, first, "alpha-1");
    let second_source = package(root, second, "beta-1");
    let mut host = host(root);
    host.install(&first_source, None).expect("install alpha");
    host.install(&second_source, None).expect("install beta");
    host.enable("dev.akerflux.alpha").expect("enable alpha");
    host.enable("dev.akerflux.beta").expect("enable beta");

    let alpha = host
        .invoke(
            "dev.akerflux.alpha",
            ContributionKind::Command,
            "ping",
            json!({ "from": "alpha" }),
            None,
        )
        .expect("alpha invoke");
    let beta = host
        .invoke(
            "dev.akerflux.beta",
            ContributionKind::Command,
            "ping",
            json!({ "from": "beta" }),
            None,
        )
        .expect("beta invoke");
    assert_eq!(alpha.pointer("/output/input/from"), Some(&json!("alpha")));
    assert_eq!(beta.pointer("/output/input/from"), Some(&json!("beta")));
    assert_eq!(
        host.invoke(
            "dev.akerflux.alpha",
            ContributionKind::Command,
            "ping",
            json!({}),
            None
        )
        .expect("namespaced contribution")
        .pointer("/output/id"),
        Some(&json!("ping"))
    );

    let mut reduced = manifest("dev.akerflux.alpha", "2.0.0", "normal", &first_marker, &[]);
    reduced["commands"] = json!([]);
    let reduced_source = package(root, reduced, "alpha-2");
    host.update("dev.akerflux.alpha", &reduced_source, None, false)
        .expect("removing capabilities does not require review");
    assert!(
        !host.has_contribution("dev.akerflux.alpha/command/ping"),
        "revoked contributions disappear from the namespace"
    );
    assert!(
        host.has_contribution("dev.akerflux.beta/command/ping"),
        "the other plugin keeps its same-named contribution"
    );
    let alpha = host.summary("dev.akerflux.alpha").expect("alpha");
    assert!(
        !alpha
            .granted_capabilities
            .contains(&"commands.register".to_owned())
    );
    host.invoke(
        "dev.akerflux.beta",
        ContributionKind::Command,
        "ping",
        json!({}),
        None,
    )
    .expect("beta remains usable");
    host.disable("dev.akerflux.beta").expect("disable beta");
    assert!(!host.has_contribution("dev.akerflux.beta/command/ping"));
}

#[test]
fn hooks_are_ordered_bounded_and_fail_open() {
    let scratch = scratch();
    let root = scratch.path();
    let marker = root.join("hooks.log");
    let mut alpha = manifest(
        "dev.akerflux.aaa",
        "1.0.0",
        "normal",
        &marker,
        &["hooks.pre_action:threads.*"],
    );
    alpha["hooks"] = json!([{
        "id": "alpha-hook",
        "event": "pre_action",
        "action": "threads.send",
        "timeout_ms": 500
    }]);
    let mut zulu = manifest(
        "dev.akerflux.zzz",
        "1.0.0",
        "normal",
        &marker,
        &["hooks.pre_action:threads.*"],
    );
    zulu["hooks"] = json!([{
        "id": "zulu-hook",
        "event": "pre_action",
        "action": "threads.send",
        "timeout_ms": 500
    }]);
    let alpha_source = package(root, alpha, "hooks-alpha");
    let zulu_source = package(root, zulu, "hooks-zulu");
    let mut host = host(root);
    host.install(&alpha_source, None).expect("install alpha");
    host.install(&zulu_source, None).expect("install zulu");
    host.enable("dev.akerflux.zzz").expect("enable zulu");
    host.enable("dev.akerflux.aaa").expect("enable alpha");
    let outcome = host.run_pre_action("threads.send", json!({ "text": "hello" }));
    assert_eq!(outcome, HookOutcome::Continue);
    let lines = read_marker(&marker);
    let alpha_index = lines
        .iter()
        .position(|line| line.contains("alpha-hook"))
        .expect("alpha hook ran");
    let zulu_index = lines
        .iter()
        .position(|line| line.contains("zulu-hook"))
        .expect("zulu hook ran");
    assert!(
        alpha_index < zulu_index,
        "hooks run in deterministic plugin order: {lines:?}"
    );

    let mut deny = manifest(
        "dev.akerflux.deny",
        "1.0.0",
        "deny-hook",
        &marker,
        &["hooks.pre_action:threads.send"],
    );
    deny["hooks"] = json!([{
        "id": "deny-hook",
        "event": "pre_action",
        "action": "threads.send",
        "timeout_ms": 500
    }]);
    let deny_source = package(root, deny, "hooks-deny");
    host.install(&deny_source, None).expect("install deny");
    host.enable("dev.akerflux.deny").expect("enable deny");
    let outcome = host.run_pre_action("threads.send", json!({ "text": "hello" }));
    assert!(
        matches!(outcome, HookOutcome::Deny { .. }),
        "a deny hook stops the action: {outcome:?}"
    );
    host.disable("dev.akerflux.deny").expect("disable deny");

    let mut timeout = manifest(
        "dev.akerflux.timeout",
        "1.0.0",
        "timeout-hook",
        &marker,
        &["hooks.pre_action:threads.send"],
    );
    timeout["hooks"] = json!([{
        "id": "timeout-hook",
        "event": "pre_action",
        "action": "threads.send",
        "timeout_ms": 20
    }]);
    let timeout_source = package(root, timeout, "hooks-timeout");
    host.install(&timeout_source, None)
        .expect("install timeout");
    host.enable("dev.akerflux.timeout").expect("enable timeout");
    let started = Instant::now();
    let outcome = host.run_pre_action("threads.send", json!({ "text": "hello" }));
    assert_eq!(outcome, HookOutcome::Continue);
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "the hook timeout is bounded"
    );
    let summary = host.summary("dev.akerflux.timeout").expect("summary");
    assert!(summary.hook_failures >= 1, "{summary:?}");
    assert!(
        summary
            .last_error
            .as_deref()
            .is_some_and(|error| error.contains("did not answer")),
        "{:?}",
        summary.last_error
    );
    let lines = wait_for_marker(&marker, "cancel");
    assert!(
        lines.iter().any(|line| line.contains("cancel")),
        "the timed-out hook is cancelled: {lines:?}"
    );

    let mut invalid = manifest(
        "dev.akerflux.invalid",
        "1.0.0",
        "invalid-hook",
        &marker,
        &["hooks.pre_action:threads.send"],
    );
    invalid["hooks"] = json!([{
        "id": "invalid-hook",
        "event": "pre_action",
        "action": "threads.send",
        "timeout_ms": 500
    }]);
    let invalid_source = package(root, invalid, "hooks-invalid");
    host.install(&invalid_source, None)
        .expect("install invalid");
    host.enable("dev.akerflux.invalid").expect("enable invalid");
    let outcome = host.run_pre_action("threads.send", json!({ "text": "hello" }));
    assert_eq!(outcome, HookOutcome::Continue);
    let invalid = host.summary("dev.akerflux.invalid").expect("summary");
    assert!(invalid.hook_failures >= 1, "{invalid:?}");
}

#[test]
fn events_are_ordered_and_process_exit_is_an_error() {
    let scratch = scratch();
    let root = scratch.path();
    let marker = root.join("events.log");
    let mut event_plugin = manifest(
        "dev.akerflux.events",
        "1.0.0",
        "normal",
        &marker,
        &["events.subscribe:*"],
    );
    event_plugin["subscriptions"] = json!([{
        "id": "actions",
        "events": ["action.post", "app.*"],
        "actions": ["threads.*"],
        "scopes": ["*"]
    }]);
    let event_source = package(root, event_plugin, "events");
    let mut host = host(root);
    host.install(&event_source, None).expect("install events");
    host.enable("dev.akerflux.events").expect("enable events");
    host.emit_event(
        "app.start",
        None,
        &["app".into()],
        json!({ "manual": true }),
    );
    host.emit_action_post("threads.send", &json!({ "thread": { "id": 7 } }));
    host.emit_event("app.stop", None, &["app".into()], json!({ "manual": true }));
    let lines = wait_for_marker(&marker, "app.stop");
    let published = host.events();
    assert!(
        published.windows(2).all(|pair| pair[0].seq < pair[1].seq),
        "event sequence numbers are monotonic: {published:?}"
    );
    let position = |event: &str| {
        lines
            .iter()
            .position(|line| line.contains("event ") && line.contains(event))
            .unwrap_or_else(|| panic!("{event} event delivered: {lines:?}"))
    };
    let start_index = position("app.start");
    let action_index = position("action.post");
    let stop_index = position("app.stop");
    assert!(
        start_index < action_index && action_index < stop_index,
        "events arrive in published order: {lines:?}"
    );

    let crash_marker = root.join("crash.log");
    let crash = manifest(
        "dev.akerflux.crash",
        "1.0.0",
        "exit-on-command",
        &crash_marker,
        &["commands.register"],
    );
    let mut crash = crash;
    add_contributions(&mut crash, "commands", "boom");
    let crash_source = package(root, crash, "crash");
    host.install(&crash_source, None).expect("install crash");
    host.enable("dev.akerflux.crash").expect("enable crash");
    let failure = host
        .invoke(
            "dev.akerflux.crash",
            ContributionKind::Command,
            "boom",
            json!({}),
            Some(2_000),
        )
        .expect_err("process exit fails the request");
    assert!(failure.contains("exited"), "{failure}");
    let crashed = host.summary("dev.akerflux.crash").expect("summary");
    assert_eq!(crashed.state, "error");
    assert!(crashed.last_error.is_some());
    assert!(
        !host.has_contribution("dev.akerflux.crash/command/boom"),
        "process exit revokes live registrations"
    );
    host.disable("dev.akerflux.crash").expect("disable crash");
    host.uninstall("dev.akerflux.crash")
        .expect("uninstall crash");
}

#[test]
fn desktop_send_path_reports_hook_denial_without_side_effects() {
    use akerflux::agents::AgentId;
    use akerflux::app::Controller;
    use akerflux::store::Store;
    use akerflux::ui::{AgentConfig, AppBridge, AppWindow};
    use slint::{ModelRc, VecModel};
    use std::cell::RefCell;
    use std::rc::Rc;

    i_slint_backend_testing::init_no_event_loop();
    let scratch = scratch();
    let root = scratch.path();
    let profile = root.join("profile");
    let workspace = root.join("workspace");
    fs::create_dir_all(&workspace).expect("workspace");
    let marker = root.join("ui-deny.log");
    let mut spec = manifest(
        "dev.akerflux.ui-deny",
        "1.0.0",
        "deny-hook",
        &marker,
        &["hooks.pre_action:threads.send"],
    );
    spec["hooks"] = json!([{
        "id": "ui-deny",
        "event": "pre_action",
        "action": "threads.send",
        "timeout_ms": 500
    }]);
    let source = package(root, spec, "ui-deny");
    let store = Store::new(profile.join("state.json"));
    let mut controller = Controller::production(Some(store));
    controller
        .plugin_install(&source, None)
        .expect("install deny plugin");
    controller
        .plugin_enable("dev.akerflux.ui-deny")
        .expect("enable deny plugin");
    let thread = controller.create_thread(AgentId::OpenCode, workspace);

    let ui = AppWindow::new().expect("headless Slint window");
    let configs = Rc::new(VecModel::from(vec![AgentConfig {
        id: "opencode".into(),
        name: "OpenCode".into(),
        enabled: true,
        ..Default::default()
    }]));
    ui.set_agent_configs(ModelRc::from(configs.clone()));
    ui.set_agents(ModelRc::new(VecModel::from(vec!["OpenCode".into()])));
    let bridge = AppBridge::attach(&ui, Rc::new(RefCell::new(controller)), configs);

    assert!(
        !ui.invoke_send("blocked".into()),
        "the desktop send is denied"
    );
    assert!(
        ui.get_startup_notice().contains("denied"),
        "{}",
        ui.get_startup_notice()
    );
    assert_eq!(
        bridge
            .controller
            .borrow()
            .thread(thread)
            .expect("thread")
            .messages
            .len(),
        0,
        "the denied desktop send had no side effects"
    );
    bridge
        .controller
        .borrow_mut()
        .plugin_disable("dev.akerflux.ui-deny")
        .expect("disable");
}

#[test]
fn protocol_io_failure_fails_pending_requests_and_reaps_the_process() {
    let scratch = scratch();
    let root = scratch.path();
    let marker = root.join("io.log");
    let mut spec = manifest(
        "dev.akerflux.io",
        "1.0.0",
        "oversized-command",
        &marker,
        &["commands.register"],
    );
    add_contributions(&mut spec, "commands", "boom");
    let source = package(root, spec, "io");
    let mut host = host(root);
    host.install(&source, None).expect("install");
    host.enable("dev.akerflux.io").expect("enable");
    let pid = host.summary("dev.akerflux.io").expect("summary").pid;
    let pid = pid.expect("running pid");

    let started = Instant::now();
    let failure = host
        .invoke(
            "dev.akerflux.io",
            ContributionKind::Command,
            "boom",
            json!({}),
            Some(5_000),
        )
        .expect_err("oversized output fails the request");
    assert!(failure.contains("line exceeds"), "{failure}");
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "fatal I/O must not wait for the request timeout"
    );
    let summary = host.summary("dev.akerflux.io").expect("summary");
    assert_eq!(summary.state, "error");
    assert_eq!(summary.pid, None, "the failed runtime is torn down");
    assert!(
        !host.has_contribution("dev.akerflux.io/command/boom"),
        "fatal I/O revokes live registrations"
    );
    #[cfg(unix)]
    assert!(
        !Path::new(&format!("/proc/{pid}")).exists(),
        "the failed process group is terminated and reaped"
    );
    host.disable("dev.akerflux.io").expect("disable");
    host.uninstall("dev.akerflux.io").expect("uninstall");
}

#[test]
fn shutdown_delivers_lifecycle_events_before_termination() {
    let scratch = scratch();
    let root = scratch.path();
    let marker = root.join("shutdown.log");
    let mut spec = manifest(
        "dev.akerflux.shutdown",
        "1.0.0",
        "normal",
        &marker,
        &["events.subscribe:*"],
    );
    spec["subscriptions"] = json!([{
        "id": "lifecycle",
        "events": ["app.*"],
        "actions": ["*"],
        "scopes": ["app"]
    }]);
    let source = package(root, spec, "shutdown");
    let mut host = host(root);
    host.install(&source, None).expect("install");
    host.enable("dev.akerflux.shutdown").expect("enable");

    host.shutdown();
    let lines = wait_for_marker(&marker, "exit");
    let stop = lines
        .iter()
        .position(|line| line.contains("app.stop"))
        .expect("app.stop was delivered");
    let shutdown = lines
        .iter()
        .position(|line| line.contains("shutdown"))
        .expect("shutdown was delivered");
    let exit = lines
        .iter()
        .position(|line| line == "exit")
        .expect("the plugin exited");
    assert!(
        stop < shutdown && shutdown < exit,
        "lifecycle ordering is app.stop, shutdown, exit: {lines:?}"
    );
}

#[cfg(unix)]
#[test]
fn uninstall_reports_a_staging_failure_and_can_be_retried() {
    use std::os::unix::fs::PermissionsExt;

    let scratch = scratch();
    let root = scratch.path();
    let profile = root.join("profile");
    let marker = root.join("cleanup.log");
    let spec = manifest("dev.akerflux.cleanup", "1.0.0", "normal", &marker, &[]);
    let source = package(root, spec, "cleanup");
    let mut host = host(root);
    host.install(&source, None).expect("install");
    host.enable("dev.akerflux.cleanup").expect("enable");
    let data = profile.join("plugins/data/dev.akerflux.cleanup");
    fs::write(data.join("keep"), "data").expect("plugin data");
    fs::set_permissions(&data, fs::Permissions::from_mode(0o000)).expect("lock plugin data");

    let error = host
        .uninstall("dev.akerflux.cleanup")
        .expect_err("a staging failure is reported");
    assert!(error.contains("could not stage"), "{error}");
    let summary = host
        .summary("dev.akerflux.cleanup")
        .expect("still installed");
    assert_eq!(summary.state, "running", "the previous runtime is restored");
    assert!(
        profile
            .join("plugins/packages/dev.akerflux.cleanup")
            .exists()
    );
    assert!(data.exists());
    assert!(
        fs::read_dir(profile.join("plugins/.trash"))
            .is_ok_and(|mut entries| entries.next().is_none()),
        "a failed staging attempt leaves no trash behind"
    );

    fs::set_permissions(&data, fs::Permissions::from_mode(0o700)).expect("unlock plugin data");
    host.uninstall("dev.akerflux.cleanup")
        .expect("retry uninstall");
    assert!(host.list().is_empty());
    assert!(!data.exists());
    assert!(
        fs::read_dir(profile.join("plugins/.trash"))
            .is_ok_and(|mut entries| entries.next().is_none()),
        "the successful uninstall cleans its staging area"
    );
}

#[test]
fn configure_reports_settings_delivery_failure() {
    let scratch = scratch();
    let root = scratch.path();
    let marker = root.join("settings-failure.log");
    let id = "dev.akerflux.settings";
    let mut spec = manifest(id, "1.0.0", "no-read", &marker, &["events.subscribe:*"]);
    spec["settings"] = json!([
        { "id": "greeting", "label": "Greeting", "type": "string", "default": "hello" }
    ]);
    spec["subscriptions"] = json!([{
        "id": "all",
        "events": ["app.*"],
        "actions": ["*"],
        "scopes": ["app"]
    }]);
    let source = package(root, spec, "settings-failure");
    let mut host = host(root);
    host.install(&source, None).expect("install");
    host.enable(id).expect("enable");

    let payload = "x".repeat(30 * 1024);
    for _ in 0..80 {
        host.emit_event(
            "app.tick",
            None,
            &["app".to_owned()],
            json!({ "payload": &payload }),
        );
    }
    let error = host
        .configure(
            id,
            &[("greeting".to_owned(), json!("hi"))].into_iter().collect(),
        )
        .expect_err("a failed settings delivery is reported");
    assert!(error.contains("queue is full"), "{error}");
    let summary = host.summary(id).expect("summary");
    assert_eq!(summary.state, "error");
    assert!(
        summary
            .last_error
            .as_deref()
            .is_some_and(|error| error.contains("settings")),
        "{:?}",
        summary.last_error
    );
    assert_eq!(
        summary.settings["greeting"], "hi",
        "the typed setting is still persisted"
    );
}

#[test]
fn startup_reconciles_staged_removals() {
    let scratch = scratch();
    let root = scratch.path();
    let profile = root.join("profile");
    let marker = root.join("trash.log");
    let id = "dev.akerflux.trash";
    let source = package(
        root,
        manifest(id, "1.0.0", "normal", &marker, &[]),
        "trash-source",
    );
    let mut host = host(root);
    host.install(&source, None).expect("install");
    drop(host);

    let plugins = profile.join("plugins");
    let package_dir = plugins.join("packages").join(id);
    let data_dir = plugins.join("data").join(id);
    let trash = plugins.join(".trash").join(format!("{id}-uncommitted"));
    let trash_marker = plugins.join(".trash").join(format!(
        "{}.plugin-id",
        trash.file_name().expect("trash name").to_string_lossy()
    ));
    fs::create_dir_all(&trash).expect("uncommitted trash");
    fs::write(&trash_marker, format!("{id}\n")).expect("trash marker");
    fs::create_dir_all(&data_dir).expect("plugin data");
    fs::write(data_dir.join("keep"), b"data").expect("plugin data file");
    fs::rename(&package_dir, trash.join("packages")).expect("stage package");
    fs::rename(&data_dir, trash.join("data")).expect("stage data");

    let restored = ExtensionHost::open(&profile);
    assert!(
        restored.startup_error().is_none(),
        "{:?}",
        restored.startup_error()
    );
    assert!(
        package_dir.join("1.0.0/akerflux-plugin.json").exists(),
        "the uncommitted package copy is restored"
    );
    assert!(data_dir.exists(), "the uncommitted data copy is restored");
    assert!(!trash.exists());
    assert!(!trash_marker.exists());
    drop(restored);

    let mut registry =
        Registry::load(profile.join("plugins.json")).expect("load the plugin registry");
    registry.remove(id).expect("remove the committed plugin");
    registry.save().expect("save the committed removal");

    let committed = plugins.join(".trash").join(format!("{id}-committed"));
    let committed_marker = plugins.join(".trash").join(format!(
        "{}.plugin-id",
        committed.file_name().expect("trash name").to_string_lossy()
    ));
    fs::create_dir_all(&committed).expect("committed trash");
    fs::write(&committed_marker, format!("{id}\n")).expect("committed marker");
    fs::create_dir_all(committed.join("packages")).expect("committed contents");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&committed, fs::Permissions::from_mode(0o000))
            .expect("lock the committed trash");
    }

    let failed = ExtensionHost::open(&profile);
    #[cfg(unix)]
    {
        assert!(
            failed
                .startup_error()
                .is_some_and(|error| error.contains("could not remove")),
            "{:?}",
            failed.startup_error()
        );
        assert!(committed.exists(), "failed cleanup is retained for retry");
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&committed, fs::Permissions::from_mode(0o700))
            .expect("unlock the committed trash");
    }
    drop(failed);

    let retried = ExtensionHost::open(&profile);
    assert!(
        retried.startup_error().is_none(),
        "{:?}",
        retried.startup_error()
    );
    assert!(!committed.exists(), "the committed removal is retried");
    assert!(!committed_marker.exists());
}

fn break_registry(profile: &Path) -> PathBuf {
    let registry = profile.join("plugins.json");
    let backup = profile.join("plugins.json.fault");
    let _ = fs::remove_file(&backup);
    fs::rename(&registry, &backup).expect("move the registry aside");
    fs::create_dir(&registry).expect("make the registry path unwritable");
    backup
}

fn fix_registry(profile: &Path, backup: &Path) {
    fs::remove_dir(profile.join("plugins.json")).expect("remove the registry fault");
    fs::rename(backup, profile.join("plugins.json")).expect("restore the registry");
}

fn registry_json(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).expect("read the registry")).expect("registry JSON")
}

#[test]
fn registry_write_failures_roll_back_lifecycle_operations() {
    let scratch = scratch();
    let root = scratch.path();
    let profile = root.join("profile");
    let marker = root.join("tx.log");
    let mut spec = manifest(
        "dev.akerflux.tx",
        "1.0.0",
        "normal",
        &marker,
        &["commands.register"],
    );
    spec["settings"] = json!([
        { "id": "greeting", "label": "Greeting", "type": "string", "default": "hello" }
    ]);
    add_contributions(&mut spec, "commands", "ping");
    let source = package(root, spec, "tx-1");
    let mut host = host(root);
    host.install(&source, None).expect("install");

    let backup = break_registry(&profile);
    assert!(
        host.configure(
            "dev.akerflux.tx",
            &[("greeting".to_owned(), json!("hi"))].into_iter().collect(),
        )
        .is_err(),
        "configure reports the registry failure"
    );
    let summary = host.summary("dev.akerflux.tx").expect("summary");
    assert_eq!(summary.settings["greeting"], json!("hello"));
    assert_eq!(
        registry_json(&backup)["plugins"][0]["settings"]["greeting"],
        json!("hello")
    );
    fix_registry(&profile, &backup);

    let backup = break_registry(&profile);
    assert!(
        host.enable("dev.akerflux.tx").is_err(),
        "enable reports the registry failure"
    );
    let summary = host.summary("dev.akerflux.tx").expect("summary");
    assert!(!summary.enabled);
    assert_eq!(summary.state, "disabled");
    assert_eq!(summary.pid, None);
    assert!(!host.has_contribution("dev.akerflux.tx/command/ping"));
    assert_eq!(
        registry_json(&backup)["plugins"][0]["enabled"],
        json!(false)
    );
    fix_registry(&profile, &backup);

    host.enable("dev.akerflux.tx").expect("enable");
    let backup = break_registry(&profile);
    assert!(
        host.disable("dev.akerflux.tx").is_err(),
        "disable reports the registry failure"
    );
    let summary = host.summary("dev.akerflux.tx").expect("summary");
    assert!(summary.enabled);
    assert_eq!(summary.state, "running");
    assert!(host.has_contribution("dev.akerflux.tx/command/ping"));
    host.invoke(
        "dev.akerflux.tx",
        ContributionKind::Command,
        "ping",
        json!({}),
        Some(2_000),
    )
    .expect("the restored runtime still works");
    assert_eq!(registry_json(&backup)["plugins"][0]["enabled"], json!(true));
    fix_registry(&profile, &backup);

    let before = read_marker(&marker)
        .iter()
        .filter(|line| line.contains("settings"))
        .count();
    let backup = break_registry(&profile);
    assert!(
        host.configure(
            "dev.akerflux.tx",
            &[("greeting".to_owned(), json!("hi"))].into_iter().collect(),
        )
        .is_err(),
        "a running configure reports the registry failure"
    );
    let summary = host.summary("dev.akerflux.tx").expect("summary");
    assert_eq!(summary.settings["greeting"], json!("hello"));
    assert_eq!(summary.state, "running");
    let after = read_marker(&marker)
        .iter()
        .filter(|line| line.contains("settings"))
        .count();
    assert_eq!(before, after, "failed settings are not delivered");
    assert_eq!(
        registry_json(&backup)["plugins"][0]["settings"]["greeting"],
        json!("hello")
    );
    fix_registry(&profile, &backup);

    let backup = break_registry(&profile);
    assert!(
        host.uninstall("dev.akerflux.tx").is_err(),
        "uninstall reports the registry failure"
    );
    assert!(host.summary("dev.akerflux.tx").is_some());
    assert!(
        profile
            .join("plugins/packages/dev.akerflux.tx/1.0.0")
            .exists()
    );
    assert!(profile.join("plugins/data/dev.akerflux.tx").exists());
    assert!(
        fs::read_dir(profile.join("plugins/.trash"))
            .is_ok_and(|mut entries| entries.next().is_none()),
        "a failed uninstall restores the staged directories"
    );
    assert_eq!(
        registry_json(&backup)["plugins"].as_array().map(Vec::len),
        Some(1)
    );
    fix_registry(&profile, &backup);

    host.uninstall("dev.akerflux.tx").expect("uninstall");
    assert!(host.list().is_empty());
}

struct HostProcess {
    child: Child,
    profile: PathBuf,
}

impl HostProcess {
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
                panic!(
                    "host exited early with {status}: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
            }
            assert!(Instant::now() < deadline, "timed out waiting for host");
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

impl Drop for HostProcess {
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

fn cli_raw(profile: &Path, args: &[&str]) -> std::process::Output {
    Command::new(BIN)
        .arg("--json")
        .arg("--profile")
        .arg(profile)
        .arg("--owner")
        .args(args)
        .output()
        .expect("run akerflux CLI")
}

fn cli_json(profile: &Path, args: &[&str]) -> Value {
    let output = cli_raw(profile, args);
    assert!(
        output.status.success(),
        "CLI {:?} failed with {:?}: {}",
        args,
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("machine JSON output")
}

fn cli_failure(profile: &Path, args: &[&str]) -> (i32, Value) {
    let output = cli_raw(profile, args);
    assert!(
        !output.status.success(),
        "CLI {:?} unexpectedly succeeded",
        args
    );
    (
        output.status.code().unwrap_or(-1),
        serde_json::from_slice(&output.stdout).expect("machine error JSON"),
    )
}

#[test]
fn terminal_plugin_lifecycle_matches_the_api() {
    let scratch = scratch();
    let root = scratch.path();
    let profile = root.join("profile");
    let marker = root.join("cli.log");
    let mut spec = manifest(
        "dev.akerflux.cli",
        "1.0.0",
        "normal",
        &marker,
        &["commands.register"],
    );
    add_contributions(&mut spec, "commands", "hello");
    let source = package(root, spec, "cli-1");
    let host_process = HostProcess::start(&profile);
    let version = cli_json(&profile, &["version"]);
    assert_eq!(version["capabilities"]["plugin_operations"], true);
    let catalog = cli_json(&profile, &["catalog", "--group", "plugins"]);
    assert!(
        catalog["operations"]
            .as_array()
            .is_some_and(|operations| operations
                .iter()
                .any(|operation| operation["id"] == "plugins.update")),
        "{catalog}"
    );

    let installed = cli_json(
        &profile,
        &["plugins", "install", source.to_str().expect("source")],
    );
    assert_eq!(installed["plugin"]["version"], "1.0.0");
    assert_eq!(installed["plugin"]["state"], "disabled");
    let enabled = cli_json(&profile, &["plugins", "enable", "dev.akerflux.cli"]);
    assert_eq!(enabled["plugin"]["state"], "running");

    let listed = cli_json(&profile, &["plugins", "list"]);
    assert_eq!(listed["plugins"].as_array().map(Vec::len), Some(1));
    let invoked = cli_json(
        &profile,
        &[
            "plugins",
            "invoke",
            "dev.akerflux.cli",
            "command",
            "hello",
            "{\"cli\":true}",
        ],
    );
    assert_eq!(invoked.pointer("/output/input/cli"), Some(&json!(true)));

    let mut broken = manifest(
        "dev.akerflux.cli",
        "2.0.0",
        "fail-init",
        &marker,
        &["commands.register"],
    );
    add_contributions(&mut broken, "commands", "hello");
    let broken_source = package(root, broken, "cli-2");
    let (code, error) = cli_failure(
        &profile,
        &[
            "plugins",
            "update",
            "dev.akerflux.cli",
            broken_source.to_str().expect("source"),
        ],
    );
    assert_eq!(code, 5, "runtime failure is an operation failure");
    assert!(error["error"]["code"] == "invalid_state", "{error}");
    let listed = cli_json(&profile, &["plugins", "list"]);
    assert_eq!(listed["plugins"][0]["version"], "1.0.0");
    assert_eq!(listed["plugins"][0]["state"], "running");
    assert!(
        listed["plugins"][0]["last_error"]
            .as_str()
            .is_some_and(|error| error.contains("kept version"))
    );

    let invalid = cli_failure(
        &profile,
        &["plugins", "install", source.to_str().expect("source")],
    );
    assert_eq!(invalid.0, 2, "installing the same plugin again is invalid");
    assert_eq!(invalid.1["error"]["code"], "invalid_argument");

    cli_json(&profile, &["plugins", "disable", "dev.akerflux.cli"]);
    cli_json(&profile, &["plugins", "uninstall", "dev.akerflux.cli"]);
    let listed = cli_json(&profile, &["plugins", "list"]);
    assert_eq!(listed["plugins"], json!([]));
    drop(host_process);
}

#[test]
fn api_rejects_a_denied_send_without_side_effects() {
    let scratch = scratch();
    let root = scratch.path();
    let profile = root.join("profile");
    let workspace = root.join("workspace");
    fs::create_dir_all(&workspace).expect("workspace");
    let marker = root.join("deny-send.log");
    let mut spec = manifest(
        "dev.akerflux.deny-send",
        "1.0.0",
        "deny-hook",
        &marker,
        &["hooks.pre_action:threads.send"],
    );
    spec["hooks"] = json!([{
        "id": "deny-send",
        "event": "pre_action",
        "action": "threads.send",
        "timeout_ms": 500
    }]);
    let source = package(root, spec, "deny-send");
    let _host_process = HostProcess::start(&profile);
    cli_json(
        &profile,
        &["plugins", "install", source.to_str().expect("source")],
    );
    cli_json(&profile, &["plugins", "enable", "dev.akerflux.deny-send"]);
    let created = cli_json(
        &profile,
        &[
            "threads",
            "create",
            "opencode",
            workspace.to_str().expect("workspace"),
        ],
    );
    let thread = created["thread"]["id"].as_u64().expect("thread id");
    let (code, error) = cli_failure(
        &profile,
        &["threads", "send", &thread.to_string(), "blocked"],
    );
    assert_eq!(code, 5);
    assert_eq!(error["error"]["code"], "hook_denied", "{error}");
    let read = cli_json(&profile, &["threads", "read", &thread.to_string()]);
    assert_eq!(
        read.pointer("/thread/messages")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(0),
        "the denied action had no side effects"
    );
}

struct Watch {
    child: Child,
    reader: BufReader<std::process::ChildStdout>,
}

impl Watch {
    fn start(profile: &Path, scope: &str) -> Self {
        let mut child = Command::new(BIN)
            .arg("--json")
            .arg("--profile")
            .arg(profile)
            .arg("--owner")
            .args(["events", "watch", "--scope", scope])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("start event watch");
        let reader = BufReader::new(child.stdout.take().expect("watch stdout"));
        Self { child, reader }
    }

    fn next(&mut self) -> Value {
        let mut line = String::new();
        let read = self.reader.read_line(&mut line).expect("read event");
        assert!(read > 0, "event watch closed");
        serde_json::from_str(&line).expect("event JSON")
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn plugin_changes_publish_the_plugins_event_scope() {
    let scratch = scratch();
    let root = scratch.path();
    let profile = root.join("profile");
    let marker = root.join("event-scope.log");
    let spec = manifest("dev.akerflux.scope", "1.0.0", "normal", &marker, &[]);
    let source = package(root, spec, "scope");
    let _host_process = HostProcess::start(&profile);
    let mut watch = Watch::start(&profile, "plugins");
    assert_eq!(watch.next()["subscribed"], true);
    cli_json(
        &profile,
        &["plugins", "install", source.to_str().expect("source")],
    );
    let event = wait_for_event(&mut watch, "changed");
    assert!(
        event["scopes"]
            .as_array()
            .is_some_and(|scopes| scopes.iter().any(|scope| scope == "plugins")),
        "{event}"
    );
}

fn wait_for_event(watch: &mut Watch, kind: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(Instant::now() < deadline, "timed out waiting for {kind}");
        let event = watch.next();
        if event["kind"] == kind {
            return event;
        }
    }
}
