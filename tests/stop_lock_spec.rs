//! Black-box spec tests for issue #4: backend stop-lock removal.
//!
//! Expectations come from the acceptance criteria and the public surfaces only
//! (`akerflux` CLI, the local API catalog, the persisted profile format). The
//! tests drive real hosts and the deterministic ACP fixture; they never import
//! product internals.
//!
//! Run:
//!   cargo test --test stop_lock_spec -- --test-threads=1
//!
//! `--test-threads=1` keeps each host/fixture timing window isolated; every test
//! still uses its own profile, so parallel runs are safe but noisier.

#![allow(clippy::too_many_lines)]

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_akerflux");
const FIXTURE: &str = env!("CARGO_BIN_EXE_acp-fixture");

const START_TIMEOUT: Duration = Duration::from_secs(20);
const TURN_TIMEOUT: Duration = Duration::from_secs(15);
const CHILD_TIMEOUT: Duration = Duration::from_secs(10);

fn scratch_root() -> PathBuf {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp/akerflux-stop-lock-spec");
    std::fs::create_dir_all(&root).expect("create scratch root");
    root
}

fn tempdir() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("run-")
        .tempdir_in(scratch_root())
        .expect("create scratch dir")
}

/// Runs the CLI with a clean environment. The surrounding test runner may set
/// `AKERFLUX_*` variables for its own session; inheriting them would point the
/// CLI at a foreign host or mark the caller as an agent.
fn cli_raw(profile: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(BIN);
    command
        .arg("--json")
        .arg("--owner")
        .arg("--profile")
        .arg(profile)
        .args(args)
        .env_remove("AKERFLUX_CALLER")
        .env_remove("AKERFLUX_GRANT")
        .env_remove("AKERFLUX_ENDPOINT")
        .env_remove("AKERFLUX_PROFILE");
    command.output().expect("run akerflux CLI")
}

fn cli_json(profile: &Path, args: &[&str]) -> Value {
    let output = cli_raw(profile, args);
    assert!(
        output.status.success(),
        "CLI {args:?} failed ({}): {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "CLI {args:?} returned non-JSON output: {error}\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

struct Host {
    profile: PathBuf,
    child: Option<Child>,
    log: PathBuf,
    _dir: tempfile::TempDir,
}

impl Host {
    fn start(dir: tempfile::TempDir) -> Self {
        let profile = dir.path().join("profile");
        std::fs::create_dir_all(&profile).expect("create profile");
        let log = dir.path().join("host.log");
        let mut host = Self {
            profile,
            child: None,
            log,
            _dir: dir,
        };
        host.spawn();
        host.wait_ready();
        host
    }

    fn spawn(&mut self) {
        let log = std::fs::File::create(&self.log).expect("create host log");
        let stderr = log.try_clone().expect("clone host log");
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
        let deadline = Instant::now() + START_TIMEOUT;
        loop {
            let output = cli_raw(&self.profile, &["status"]);
            if output.status.success() {
                return;
            }
            if let Some(child) = self.child.as_mut()
                && let Ok(Some(status)) = child.try_wait()
            {
                panic!(
                    "host exited before becoming ready ({status}):\n{}",
                    std::fs::read_to_string(&self.log).unwrap_or_default()
                );
            }
            assert!(
                Instant::now() < deadline,
                "host did not become ready in {START_TIMEOUT:?}:\n{}",
                std::fs::read_to_string(&self.log).unwrap_or_default()
            );
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    fn configure(&self, agent: &str, mode: &str) {
        self.configure_args(agent, &format!("--mode {mode}"));
    }

    fn configure_args(&self, agent: &str, args: &str) {
        cli_json(
            &self.profile,
            &[
                "agents",
                "config",
                agent,
                "--command",
                FIXTURE,
                "--args",
                args,
            ],
        );
    }

    fn scratch_path(&self, name: &str) -> PathBuf {
        self._dir.path().join(name)
    }

    fn create_thread(&self, agent: &str) -> u64 {
        let workspace = self._dir.path().join("workspace");
        std::fs::create_dir_all(&workspace).expect("create workspace");
        let result = cli_json(
            &self.profile,
            &[
                "threads",
                "create",
                agent,
                workspace.to_str().expect("workspace path"),
            ],
        );
        result["thread"]["id"].as_u64().expect("thread id")
    }

    fn send(&self, thread: u64, text: &str) -> Value {
        cli_json(
            &self.profile,
            &["threads", "send", &thread.to_string(), text],
        )
    }

    fn stop(&self, thread: u64) -> Value {
        cli_json(&self.profile, &["threads", "stop", &thread.to_string()])
    }

    fn read(&self, thread: u64) -> Value {
        cli_json(&self.profile, &["threads", "read", &thread.to_string()])
    }

    fn thread(&self, thread: u64) -> Value {
        self.read(thread)["thread"].clone()
    }

    fn list(&self) -> Vec<Value> {
        cli_json(&self.profile, &["threads", "list"])["threads"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    }

    fn log_tail(&self) -> String {
        let text = std::fs::read_to_string(&self.log).unwrap_or_default();
        let lines: Vec<&str> = text.lines().rev().take(20).collect();
        lines.into_iter().rev().collect::<Vec<_>>().join("\n")
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = cli_raw(&self.profile, &["host", "stop"]);
        if let Some(mut child) = self.child.take() {
            let deadline = Instant::now() + Duration::from_secs(3);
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
}

fn wait_until<T>(what: &str, timeout: Duration, mut probe: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(value) = probe() {
            return value;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn messages(thread: &Value) -> Vec<Value> {
    thread["messages"].as_array().cloned().unwrap_or_default()
}

fn agent_texts(thread: &Value) -> Vec<String> {
    messages(thread)
        .into_iter()
        .filter(|message| message["kind"] == "agent")
        .filter_map(|message| message["text"].as_str().map(str::to_owned))
        .collect()
}

fn user_texts(thread: &Value) -> Vec<String> {
    messages(thread)
        .into_iter()
        .filter(|message| message["kind"] == "user")
        .filter_map(|message| message["text"].as_str().map(str::to_owned))
        .collect()
}

fn notice_texts(thread: &Value) -> Vec<String> {
    messages(thread)
        .into_iter()
        .filter_map(|message| message["text"].as_str().map(str::to_owned))
        .filter(|text| text.starts_with("[Akerflux] Subagent update"))
        .collect()
}

fn wait_for_agent_prefix(host: &Host, thread: u64, prefix: &str) -> String {
    let started = Instant::now();
    let deadline = started + TURN_TIMEOUT;
    let baseline = messages(&host.thread(thread)).len();
    loop {
        let thread_json = host.thread(thread);
        if let Some(text) = agent_texts(&thread_json)
            .into_iter()
            .find(|text| text.starts_with(prefix))
        {
            eprintln!(
                "[stop_lock_spec] agent message {prefix:?} in #{thread} after {:?}",
                started.elapsed()
            );
            return text;
        }
        let all = messages(&thread_json);
        if let Some(error) = all
            .iter()
            .skip(baseline)
            .find(|message| message["kind"] == "error")
        {
            panic!(
                "adapter error while waiting for agent message {prefix:?} in #{thread}: {error}\nthread: {thread_json}"
            );
        }
        if Instant::now() >= deadline {
            panic!(
                "timed out after {:?} waiting for agent message {prefix:?} in #{thread}: {}\nhost log tail: {}",
                started.elapsed(),
                thread_json,
                host.log_tail()
            );
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn wait_for_child_text(host: &Host, child: u64, needle: &str) -> Value {
    wait_until(
        &format!("child #{child} text {needle:?}"),
        CHILD_TIMEOUT,
        || {
            let thread = host.thread(child);
            let found = messages(&thread).iter().any(|message| {
                message["text"]
                    .as_str()
                    .is_some_and(|text| text.contains(needle))
            });
            found.then_some(thread)
        },
    )
}

fn wait_for_idle(host: &Host, thread: u64) {
    wait_until(&format!("thread #{thread} idle"), TURN_TIMEOUT, || {
        (host.thread(thread)["status"] == "idle").then_some(())
    });
}

fn parse_pair(text: &str) -> (u64, u64) {
    let rest = text
        .strip_prefix("subagents:")
        .unwrap_or_else(|| panic!("unexpected pair message {text:?}"));
    let (a, b) = rest.split_once(':').expect("pair separator");
    (
        a.parse().expect("first child id"),
        b.parse().expect("second child id"),
    )
}

/// Criterion 1, 4 (agent attribution clears), 5 (no duplicate notice for an
/// agent's own stop) and the session/transcript half of criterion 3.
///
/// The parent fixture creates a child, dispatches a turn, stops it with
/// `subagents stop`, and on the next prompt resumes the same child with
/// `subagents send`.
#[test]
fn agent_stop_then_send_resumes_same_session() {
    let host = Host::start(tempdir());
    host.configure("opencode", "subagent-parent-stop");
    host.configure("codex", "slow-turn");
    let parent = host.create_thread("opencode");

    host.send(parent, "go");
    let stopped = wait_for_agent_prefix(&host, parent, "stopped:");
    let (child, status) = stopped
        .trim_start_matches("stopped:")
        .split_once(':')
        .expect("stopped:<id>:<status>");
    let child: u64 = child.parse().expect("child id");
    assert!(!status.is_empty(), "stop response carried no status");

    wait_for_idle(&host, child);
    let stopped_child = host.thread(child);
    let subagent = &stopped_child["subagent"];
    assert_eq!(
        subagent["stopped_by"], "agent",
        "agent stop must record stopped_by=agent: {stopped_child}"
    );
    let segments = stopped_child["segments"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(segments.len(), 1, "child must keep one session segment");
    let session_id = segments[0]["session_id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    assert!(!session_id.is_empty(), "child session binding missing");
    assert!(
        notice_texts(&host.thread(parent)).is_empty(),
        "an agent's own stop must not notify the owner"
    );

    host.send(parent, "resume");
    let resumed = wait_for_agent_prefix(&host, parent, "resumed:");
    assert_eq!(
        resumed, "resumed:true",
        "the stopped child must accept a send"
    );

    let resumed_child = wait_for_child_text(&host, child, "slow-reply:Continue");
    let segments = resumed_child["segments"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(
        segments.len(),
        1,
        "resume must reuse the session segment: {resumed_child}"
    );
    assert_eq!(
        segments[0]["session_id"].as_str().unwrap_or_default(),
        session_id,
        "resume must keep the same ACP session id: {resumed_child}"
    );
    let users = user_texts(&resumed_child);
    assert!(
        users.iter().any(|text| text == "Review this change"),
        "the original prompt must stay in the transcript: {resumed_child}"
    );
    assert!(
        users.iter().any(|text| text == "Continue"),
        "the resumed prompt must be appended: {resumed_child}"
    );
    assert!(
        resumed_child["subagent"]["stopped_by"].is_null(),
        "attribution must clear on the next accepted turn: {resumed_child}"
    );

    wait_until("owner notice after resume", TURN_TIMEOUT, || {
        (!notice_texts(&host.thread(parent)).is_empty()).then_some(())
    });
    std::thread::sleep(Duration::from_millis(300));
    let notices = notice_texts(&host.thread(parent));
    assert_eq!(
        notices.len(),
        1,
        "exactly one owner notice for the completed resumed turn: {notices:?}"
    );
    assert!(
        notices[0].contains(&format!("#{child}")),
        "the notice must name the child: {notices:?}"
    );
}

/// Criterion 2 and the coalescing half of criterion 5, plus the preserved
/// paused queue from criterion 6.
///
/// `subagent-parent-pair` parks the parent turn while two children run; a user
/// stop of the parent must only cancel that turn.
#[test]
fn parent_stop_keeps_children_running_and_pauses_queue() {
    let host = Host::start(tempdir());
    host.configure("opencode", "subagent-parent-pair");
    host.configure("codex", "slow-turn");
    let parent = host.create_thread("opencode");

    host.send(parent, "go");
    let pair = wait_for_agent_prefix(&host, parent, "subagents:");
    let (a, b) = parse_pair(&pair);

    host.stop(parent);
    wait_for_idle(&host, parent);

    // Children must finish their own turns rather than being cancelled with
    // the parent.
    for (child, label) in [(a, "A"), (b, "B")] {
        let thread = wait_for_child_text(&host, child, "slow-reply:Review this change");
        let completed = thread["completed_turns"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert!(
            completed.iter().any(|turn| turn["outcome"] == "completed"),
            "child {label} (#{child}) must complete after the parent stop: {thread}"
        );
    }

    std::thread::sleep(Duration::from_millis(500));
    let paused = host.read(parent);
    let thread = &paused["thread"];
    assert_eq!(
        thread["dispatch_paused"], true,
        "a stop without a queued user message must pause dispatch: {thread}"
    );
    assert!(
        notice_texts(thread).is_empty(),
        "host notices must stay in the paused queue: {thread}"
    );
    let queue = thread["queue"].as_array().cloned().unwrap_or_default();
    assert_eq!(
        queue.len(),
        1,
        "the two child updates must coalesce into one queued host notice: {queue:?}"
    );
    let queued = queue[0]["text"].as_str().unwrap_or_default();
    assert!(
        queue[0]["host"] == true,
        "queued coalesced update must be a host notice"
    );
    assert!(
        queued.contains(&format!("#{a}")) && queued.contains(&format!("#{b}")),
        "the coalesced notice must mention both children: {queued:?}"
    );

    // An explicit send resumes dispatch and delivers the preserved notice once.
    host.send(parent, "resume");
    wait_until("explicit send delivered", TURN_TIMEOUT, || {
        let thread = host.thread(parent);
        let delivered = user_texts(&thread).iter().any(|text| text == "resume");
        let drained = thread["queue"]
            .as_array()
            .is_none_or(|queue| queue.is_empty());
        (delivered && drained).then_some(())
    });
    wait_for_idle(&host, parent);
    let resumed = host.thread(parent);
    let notices = notice_texts(&resumed);
    assert_eq!(
        notices.len(),
        1,
        "the notice must be delivered exactly once: {notices:?}"
    );
    assert!(
        user_texts(&resumed).iter().any(|text| text == "resume"),
        "the explicit send must be part of the transcript: {resumed}"
    );
    assert_eq!(
        resumed["dispatch_paused"], false,
        "dispatch resumes after the send"
    );
    assert!(
        resumed["queue"]
            .as_array()
            .is_none_or(|queue| queue.is_empty()),
        "the delivered notice leaves the queue: {resumed}"
    );
}

/// Ruling: "Child notices still coalesce in the paused queue and cannot wake
/// the parent. Any accumulated notice must be delivered once."
///
/// Ordering exercised here: Stop drains the first queued user message, the
/// children finish while the parent is paused, the notice accumulates, and only
/// a later explicit send delivers it.
#[test]
fn queue_survives_parent_stop() {
    let host = Host::start(tempdir());
    host.configure("opencode", "subagent-parent-pair");
    host.configure("codex", "slow-turn");
    let parent = host.create_thread("opencode");

    host.send(parent, "go");
    let pair = wait_for_agent_prefix(&host, parent, "subagents:");
    let (a, b) = parse_pair(&pair);
    let queued = host.send(parent, "queued work");
    assert_eq!(queued["status"], "queued", "the second send must be queued");

    host.stop(parent);
    wait_until("queued user message delivered", TURN_TIMEOUT, || {
        user_texts(&host.thread(parent))
            .iter()
            .any(|text| text == "queued work")
            .then_some(())
    });
    wait_until("queued work turn paused", TURN_TIMEOUT, || {
        let thread = host.thread(parent);
        (thread["status"] == "idle" && thread["dispatch_paused"] == true).then_some(())
    });
    wait_until("coalesced notice queued", TURN_TIMEOUT, || {
        let thread = host.thread(parent);
        let queue = thread["queue"].as_array()?;
        let found = queue.iter().any(|entry| {
            entry["host"] == true
                && entry["text"].as_str().is_some_and(|text| {
                    text.contains(&format!("#{a}")) && text.contains(&format!("#{b}"))
                })
        });
        found.then_some(())
    });
    let paused = host.thread(parent);
    assert!(
        notice_texts(&paused).is_empty(),
        "the notice must stay queued: {paused}"
    );

    host.send(parent, "resume dispatch");
    wait_until("explicit send delivered notice", TURN_TIMEOUT, || {
        let thread = host.thread(parent);
        let delivered = notice_texts(&thread)
            .iter()
            .any(|text| text.contains(&format!("#{a}")) && text.contains(&format!("#{b}")));
        let sent = user_texts(&thread)
            .iter()
            .any(|text| text == "resume dispatch");
        let drained = thread["queue"].as_array().is_none_or(Vec::is_empty);
        (delivered && sent && drained).then_some(())
    });
    wait_for_idle(&host, parent);

    for child in [a, b] {
        let thread = wait_for_child_text(&host, child, "slow-reply:Review this change");
        assert!(
            thread["completed_turns"]
                .as_array()
                .is_some_and(|turns| turns.iter().any(|turn| turn["outcome"] == "completed")),
            "child #{child} must complete: {thread}"
        );
    }

    let thread = host.thread(parent);
    let queued_count = user_texts(&thread)
        .iter()
        .filter(|text| text.as_str() == "queued work")
        .count();
    assert_eq!(
        queued_count, 1,
        "the queued message must be delivered once: {thread}"
    );
    assert_eq!(
        notice_texts(&thread).len(),
        1,
        "child updates must arrive once, coalesced: {thread}"
    );
}

/// Ruling: "An explicit Send must lift that pause even if no notice has arrived
/// yet. ... each user message must be drained once" and "#4 imposes no batching
/// across the resume boundary."
///
/// Ordering exercised here: two user messages are queued at Stop, the first one
/// runs, the older one stays paused, and the explicit Send arrives while the
/// children are still held by the fixture's prompt-marker gate, so no notice can
/// exist yet. After the release, the notices arrive post-resume, where separate
/// host turns are valid; each child update must arrive exactly once.
#[test]
fn send_before_notice_drains_queued_messages() {
    let host = Host::start(tempdir());
    host.configure("opencode", "subagent-parent-pair");
    let release = host.scratch_path("prompt-release");
    assert!(
        !release.exists(),
        "the prompt release file must not exist when the prompt starts: {}",
        release.display()
    );
    host.configure_args(
        "codex",
        &format!(
            "--mode prompt-marker --prompt-release-file {}",
            release.display()
        ),
    );
    let parent = host.create_thread("opencode");

    host.send(parent, "go");
    let pair = wait_for_agent_prefix(&host, parent, "subagents:");
    let (a, b) = parse_pair(&pair);

    assert_eq!(
        host.send(parent, "first queued")["status"],
        "queued",
        "a message sent while the parent runs must queue"
    );
    assert_eq!(
        host.send(parent, "second queued")["status"],
        "queued",
        "the second message must queue behind the first"
    );

    host.stop(parent);
    wait_until("first queued message delivered", TURN_TIMEOUT, || {
        user_texts(&host.thread(parent))
            .iter()
            .any(|text| text == "first queued")
            .then_some(())
    });
    wait_until(
        "first queued turn settled with the queue paused",
        TURN_TIMEOUT,
        || {
            let thread = host.thread(parent);
            (thread["status"] == "idle" && thread["dispatch_paused"] == true).then_some(())
        },
    );
    let before_send = host.thread(parent);
    let queued_host = before_send["queue"]
        .as_array()
        .is_some_and(|queue| queue.iter().any(|entry| entry["host"] == true));
    assert!(
        notice_texts(&before_send).is_empty() && !queued_host,
        "no child notice may exist while the children are held: {before_send}"
    );
    for child in [a, b] {
        let held = host.thread(child);
        assert_ne!(
            held["status"], "idle",
            "child #{child} must still be held by the prompt marker: {held}"
        );
    }
    assert!(
        !user_texts(&before_send)
            .iter()
            .any(|text| text == "second queued"),
        "the older queued message must still be pending: {before_send}"
    );

    host.send(parent, "explicit send");
    std::fs::write(&release, b"release").expect("release the held child prompts");
    wait_until(
        "older queued message and explicit send drained",
        TURN_TIMEOUT,
        || {
            let thread = host.thread(parent);
            let users = user_texts(&thread);
            let once =
                |text: &str| users.iter().filter(|value| value.as_str() == text).count() == 1;
            let drained = thread["queue"]
                .as_array()
                .is_none_or(|queue| queue.is_empty());
            (once("first queued") && once("second queued") && once("explicit send") && drained)
                .then_some(())
        },
    );
    wait_until("each child update delivered once", TURN_TIMEOUT, || {
        let thread = host.thread(parent);
        let notices = notice_texts(&thread);
        let count = |id: u64| {
            notices
                .iter()
                .filter(|text| text.contains(&format!("#{id}")))
                .count()
        };
        (count(a) == 1 && count(b) == 1).then_some(())
    });
    wait_for_idle(&host, parent);

    for child in [a, b] {
        let thread = host.thread(child);
        assert!(
            thread["completed_turns"]
                .as_array()
                .is_some_and(|turns| turns.iter().any(|turn| turn["outcome"] == "completed")),
            "child #{child} must complete after the release: {thread}"
        );
    }

    let thread = host.thread(parent);
    assert!(
        thread["queue"]
            .as_array()
            .is_none_or(|queue| queue.is_empty()),
        "no entry may remain stranded in the queue: {thread}"
    );
    assert_eq!(
        thread["dispatch_paused"], false,
        "the explicit send lifts the pause: {thread}"
    );
    let users = user_texts(&thread);
    for text in ["first queued", "second queued", "explicit send"] {
        assert_eq!(
            users.iter().filter(|value| value.as_str() == text).count(),
            1,
            "{text:?} must start exactly once: {thread}"
        );
    }
    let notices = notice_texts(&thread);
    for child in [a, b] {
        assert_eq!(
            notices
                .iter()
                .filter(|text| text.contains(&format!("#{child}")))
                .count(),
            1,
            "child #{child} update must be delivered exactly once: {notices:?}"
        );
    }
}

/// Ruling: "second Stop still preserves the queue" and "Coalescing applies to
/// notices pending together." A stop while the thread is idle with a paused
/// queue keeps the pending message. The resume is deliberately delayed until
/// both child notices are queued while still paused, so one coalesced delivery
/// is required; notices pending together must merge, not split across turns.
#[test]
fn second_stop_preserves_paused_queue() {
    let host = Host::start(tempdir());
    host.configure("opencode", "subagent-parent-pair");
    host.configure("codex", "slow-turn");
    let parent = host.create_thread("opencode");

    host.send(parent, "go");
    let pair = wait_for_agent_prefix(&host, parent, "subagents:");
    let (a, b) = parse_pair(&pair);

    assert_eq!(host.send(parent, "first queued")["status"], "queued");
    assert_eq!(host.send(parent, "second queued")["status"], "queued");

    host.stop(parent);
    wait_until("first queued message delivered", TURN_TIMEOUT, || {
        user_texts(&host.thread(parent))
            .iter()
            .any(|text| text == "first queued")
            .then_some(())
    });
    wait_until(
        "paused with the second message pending",
        TURN_TIMEOUT,
        || {
            let thread = host.thread(parent);
            (thread["status"] == "idle" && thread["dispatch_paused"] == true).then_some(())
        },
    );

    host.stop(parent);
    let stopped_again = host.thread(parent);
    assert_eq!(
        stopped_again["dispatch_paused"], true,
        "a second stop keeps dispatch paused: {stopped_again}"
    );
    assert!(
        !user_texts(&stopped_again)
            .iter()
            .any(|text| text == "second queued"),
        "a second stop must not deliver the pending message: {stopped_again}"
    );
    let pending = stopped_again["queue"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter(|entry| entry["text"] == "second queued")
        .count();
    assert_eq!(
        pending, 1,
        "a second stop must preserve the pending message: {stopped_again}"
    );

    // Ruling: coalescing applies to notices pending together. Hold the resume
    // until both child notices have accumulated in the paused queue, so the
    // single coalesced delivery is the required behavior, not a timing accident.
    wait_until(
        "both child notices queued while paused",
        TURN_TIMEOUT,
        || {
            let thread = host.thread(parent);
            if thread["dispatch_paused"] != true {
                return None;
            }
            let queue = thread["queue"].as_array()?;
            let hosts: Vec<&Value> = queue.iter().filter(|entry| entry["host"] == true).collect();
            if hosts.len() != 1 {
                return None;
            }
            let text = hosts[0]["text"].as_str()?;
            (text.contains(&format!("#{a}")) && text.contains(&format!("#{b}"))).then_some(())
        },
    );
    let before_resume = host.thread(parent);
    assert!(
        notice_texts(&before_resume).is_empty(),
        "notices must stay queued while the parent is paused: {before_resume}"
    );

    host.send(parent, "resume");
    wait_until("preserved message drained once", TURN_TIMEOUT, || {
        let thread = host.thread(parent);
        let users = user_texts(&thread);
        let once = |text: &str| users.iter().filter(|value| value.as_str() == text).count() == 1;
        let drained = thread["queue"]
            .as_array()
            .is_none_or(|queue| queue.is_empty());
        (once("first queued") && once("second queued") && once("resume") && drained).then_some(())
    });
    wait_for_idle(&host, parent);

    for child in [a, b] {
        let thread = wait_for_child_text(&host, child, "slow-reply:Review this change");
        assert!(
            thread["completed_turns"]
                .as_array()
                .is_some_and(|turns| turns.iter().any(|turn| turn["outcome"] == "completed")),
            "child #{child} must complete: {thread}"
        );
    }

    let thread = host.thread(parent);
    assert!(
        thread["queue"]
            .as_array()
            .is_none_or(|queue| queue.is_empty()),
        "the preserved queue must drain: {thread}"
    );
    assert_eq!(
        thread["dispatch_paused"], false,
        "the explicit send resumes dispatch: {thread}"
    );
    assert_eq!(
        notice_texts(&thread).len(),
        1,
        "the child updates must arrive once, coalesced: {thread}"
    );
}

/// Criterion 3: a legacy persisted stop lock must be ignored, and a send must
/// resume the same session. The legacy child is the parent's only child while
/// the subagent limit blocks a replacement, so the parent's resume prompt is
/// guaranteed to target it.
#[test]
fn legacy_stop_lock_is_ignored_and_session_resumes() {
    let dir = tempdir();
    let profile = dir.path().join("profile");
    std::fs::create_dir_all(&profile).expect("create profile");
    seed_legacy_profile(&profile, "parent", true);
    let host = Host::start(dir);
    assert_eq!(host.profile, profile);

    let child = host
        .list()
        .into_iter()
        .find(|thread| thread["subagent"]["parent"].as_u64() == Some(1))
        .expect("seeded legacy child");
    assert_eq!(
        child["subagent"]["stopped_by"], "agent",
        "legacy parent attribution must read as agent: {child}"
    );
    assert!(
        child["subagent"]["stopped"].is_null() || child["subagent"]["stopped"] == false,
        "the legacy stopped lock must be ignored: {child}"
    );

    host.configure("opencode", "subagent-parent-stop");
    host.configure("codex", "slow-turn");
    host.send(1, "go");
    wait_until("parent idle after blocked create", TURN_TIMEOUT, || {
        (host.thread(1)["status"] == "idle").then_some(())
    });
    let after_create = messages(&host.thread(1))
        .into_iter()
        .filter_map(|message| message["text"].as_str().map(str::to_owned))
        .collect::<Vec<_>>()
        .join("\n");
    let children = host
        .list()
        .into_iter()
        .filter(|thread| thread["subagent"]["parent"].as_u64() == Some(1))
        .count();
    assert_eq!(
        children, 1,
        "fixture setup: the subagent limit must block a replacement child; \
         transcript after the first prompt: {after_create:?}"
    );

    host.send(1, "resume");
    let resumed = wait_for_agent_prefix(&host, 1, "resumed:");
    assert_eq!(
        resumed, "resumed:true",
        "the legacy child must accept a send"
    );

    let resumed_child = wait_for_child_text(&host, 2, "slow-reply:Continue");
    let segments = resumed_child["segments"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(
        segments.len(),
        1,
        "the legacy child keeps its single segment: {resumed_child}"
    );
    assert_eq!(
        segments[0]["session_id"].as_str().unwrap_or_default(),
        "fixture-session",
        "the legacy session must resume: {resumed_child}"
    );
    assert!(
        user_texts(&resumed_child)
            .iter()
            .any(|text| text == "Review this change"),
        "the legacy transcript must be preserved: {resumed_child}"
    );
    assert!(
        resumed_child["subagent"]["stopped_by"].is_null(),
        "attribution must clear after the accepted prompt: {resumed_child}"
    );
}

/// Criterion 4: the user attribution is persisted and exposed as `user`.
#[test]
fn user_attribution_reads_as_user() {
    let dir = tempdir();
    let profile = dir.path().join("profile");
    std::fs::create_dir_all(&profile).expect("create profile");
    seed_legacy_profile(&profile, "user", false);
    let host = Host::start(dir);

    let child = host
        .list()
        .into_iter()
        .find(|thread| thread["subagent"]["parent"].as_u64() == Some(1))
        .expect("seeded child");
    assert_eq!(
        child["subagent"]["stopped_by"], "user",
        "user attribution must survive a restart: {child}"
    );
}

/// Writes a minimal profile with an idle parent (`#1`) and one child (`#2`)
/// that carries a legacy stop record. The subagent limit is 1 so a parent
/// prompt cannot silently replace the child.
fn seed_legacy_profile(profile: &Path, stopped_by: &str, stopped_lock: bool) {
    let workspace = profile.join("workspace");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    let stamp = "2026-01-01T00:00:00.000000000Z";
    let mut child = json!({
        "id": 2,
        "title": "Legacy child",
        "title_edited": false,
        "workspace": workspace,
        "agent": "codex",
        "updated_at": stamp,
        "segments": [{
            "id": 3,
            "agent": "codex",
            "session_id": "fixture-session",
            "history_known": true,
            "imported": false,
            "generation": 1
        }],
        "active_segment": 3,
        "messages": [
            { "id": 4, "turn": 2, "kind": "user", "text": "Review this change" },
            { "id": 5, "turn": 2, "kind": "agent", "text": "legacy-reply" }
        ],
        "completed_turns": [{
            "id": 2, "segment": 3, "generation": 1, "prompt": 4, "outcome": "cancelled"
        }],
        "branch": {},
        "queue": [],
        "status": "idle",
        "dispatch_paused": false,
        "subagent": {
            "parent": 1,
            "stopped_by": stopped_by
        }
    });
    if stopped_lock {
        child["subagent"]["stopped"] = json!(true);
    }
    let state = json!({
        "version": 1,
        "threads": [
            {
                "id": 1,
                "title": "Parent",
                "title_edited": false,
                "workspace": workspace,
                "agent": "opencode",
                "updated_at": stamp,
                "segments": [],
                "active_segment": null,
                "messages": [],
                "completed_turns": [],
                "branch": {},
                "queue": [],
                "status": "idle",
                "dispatch_paused": false
            },
            child
        ],
        "selection": 1,
        "ids": { "next": 100 },
        "agents": { "agents": [] },
        "managed": { "installs": [] },
        "voice": { "providers": [], "default": null, "language": null },
        "policy": { "max_subagents": 1 },
        "ui": {
            "default_agent": null,
            "scale_percent": 100,
            "theme": "midnight",
            "sidebar_width": 272.0,
            "thread_list": { "group_by": "none", "sort_by": "date", "ascending": false },
            "collapsed_thread_groups": [],
            "right_visible": true,
            "right_tab": 1,
            "right_width": 420.0,
            "git_manager_enabled": false,
            "chat_font_size": 13.0,
            "input_font_size": 14.0,
            "agent_font_size": 14.0,
            "user_font_size": 14.0,
            "text_spacing_percent": 120,
            "thinking_expanded": false,
            "tool_expanded": false,
            "thinking_lines": 3,
            "tool_lines": 2
        }
    });
    let mut file = std::fs::File::create(profile.join("state.json")).expect("create state.json");
    file.write_all(
        serde_json::to_string_pretty(&state)
            .expect("serialize state")
            .as_bytes(),
    )
    .expect("write state.json");
    file.sync_all().expect("sync state.json");
}
