//! Stops the processes a subagent started, together with its turn.
//!
//! An agent may leave commands running in the background, and a detached one
//! outlives its adapter. Each subagent's adapter gets an environment marker
//! that its commands inherit. On Linux the marker finds them wherever they
//! moved in the process tree; elsewhere only the adapter's descendants are
//! found. The adapter, its agent CLI and MCP servers keep running.

use super::idle::{Process, processes};
use super::*;

/// Names the chat that a process belongs to.
pub(super) const CHAT_MARKER: &str = "AKERFLUX_CHAT";
/// How long a process may take to exit before it is killed.
const GRACE: Duration = Duration::from_secs(2);
/// `ps` reports whole seconds, and a tool update is read shortly after the
/// command it announces may have started.
const MARGIN: Duration = Duration::from_secs(1);
const MAX_NAMED: usize = 10;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StartedProcess {
    pub pid: u32,
    pub name: String,
}

/// Processes of a stopped subagent that did not exit even when killed.
pub(super) struct ProcessesLeft {
    pub child: ThreadId,
    pub processes: Vec<StartedProcess>,
}

pub(super) fn describe(processes: &[StartedProcess]) -> String {
    let mut names = processes
        .iter()
        .take(MAX_NAMED)
        .map(|process| format!("{} ({})", process.name, process.pid))
        .collect::<Vec<_>>();
    if processes.len() > MAX_NAMED {
        names.push(format!("{} more", processes.len() - MAX_NAMED));
    }
    names.join(", ")
}

/// Selects what the agent started. Under the adapter that is everything since
/// its first tool call, except a restarted agent CLI. A marked process outside
/// that tree also counts when it is older than the adapter: an earlier adapter
/// of the same chat left it behind.
fn started_work<'a>(
    processes: &'a [Process],
    marked: &HashSet<u32>,
    adapter: Option<u32>,
    since_first_tool: Option<Duration>,
) -> Vec<&'a Process> {
    let after_tool =
        |process: &Process| since_first_tool.is_some_and(|since| process.age <= since + MARGIN);
    let agent_cli = |process: &Process| {
        ["claude", "codex", "opencode"]
            .iter()
            .any(|name| process.name.starts_with(name))
    };
    let mut seen = HashSet::from([std::process::id()]);
    let mut work = Vec::new();
    let mut parents = Vec::from_iter(adapter.map(|pid| (pid, false)));
    seen.extend(adapter);
    while let Some((parent, inside_work)) = parents.pop() {
        for process in processes.iter().filter(|process| process.parent == parent) {
            if !seen.insert(process.pid) {
                continue;
            }
            let is_work = inside_work || (after_tool(process) && !agent_cli(process));
            if is_work {
                work.push(process);
            }
            parents.push((process.pid, is_work));
        }
    }
    let adapter_age = processes
        .iter()
        .find(|process| Some(process.pid) == adapter)
        .map(|process| process.age);
    work.extend(processes.iter().filter(|process| {
        marked.contains(&process.pid)
            && !seen.contains(&process.pid)
            && (after_tool(process) || adapter_age.is_none_or(|age| process.age > age + MARGIN))
    }));
    work
}

/// Processes whose environment carries `marker`. Only Linux exposes it.
fn marked_processes(processes: &[Process], marker: &str) -> HashSet<u32> {
    if !cfg!(target_os = "linux") {
        return HashSet::new();
    }
    let entry = format!("{CHAT_MARKER}={marker}");
    processes
        .iter()
        .map(|process| process.pid)
        .filter(|pid| {
            std::fs::read(format!("/proc/{pid}/environ")).is_ok_and(|environment| {
                environment
                    .split(|byte| *byte == 0)
                    .any(|variable| variable == entry.as_bytes())
            })
        })
        .collect()
}

#[cfg(unix)]
fn signal(pid: u32, kill: bool) {
    let Ok(pid) = i32::try_from(pid) else {
        return;
    };
    if pid > 1 {
        // SAFETY: kill(2) has no memory-safety preconditions. A positive ID
        // above 1 addresses exactly one process.
        unsafe {
            libc::kill(pid, if kill { libc::SIGKILL } else { libc::SIGTERM });
        }
    }
}

#[cfg(not(unix))]
fn signal(_pid: u32, _kill: bool) {}

/// The processes of `wanted` that still run, with their descendants. An ID that
/// was reused since belongs to a younger process and is left alone.
fn still_running(wanted: &[Process]) -> Vec<Process> {
    let Some(mut current) = processes() else {
        return Vec::new();
    };
    let mut running = Vec::new();
    let mut parents = Vec::new();
    while let Some(index) = current.iter().position(|process| {
        parents.contains(&process.parent)
            || wanted
                .iter()
                .any(|known| known.pid == process.pid && known.age <= process.age)
    }) {
        let process = current.swap_remove(index);
        parents.push(process.pid);
        running.push(process);
    }
    running
}

/// Kills what ignored the first signal and returns what is running even then.
fn finish_stopping(work: &[Process]) -> Vec<StartedProcess> {
    let deadline = Instant::now() + GRACE;
    let mut left = still_running(work);
    while !left.is_empty() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(200));
        left = still_running(work);
    }
    if left.is_empty() {
        return Vec::new();
    }
    for process in &left {
        signal(process.pid, true);
    }
    thread::sleep(Duration::from_millis(200));
    still_running(&left).iter().map(StartedProcess::from).collect()
}

impl From<&Process> for StartedProcess {
    fn from(process: &Process) -> Self {
        Self {
            pid: process.pid,
            name: process.name.clone(),
        }
    }
}

impl Controller {
    pub(super) fn chat_marker(&self, child: ThreadId) -> String {
        format!("{:016x}-{}", self.process_token, child.get())
    }

    /// Everything the subagent started that still runs.
    pub(super) fn started_processes(&self, child: ThreadId) -> Vec<Process> {
        let Some(thread) = self
            .chat
            .thread(child)
            .filter(|thread| thread.subagent.is_some())
        else {
            return Vec::new();
        };
        let segment = thread.active_segment;
        let worker = segment.and_then(|segment| self.workers.get(&segment));
        // The adapter is not known yet, so its own processes would look like
        // leftovers. It has not run any command either.
        if worker.is_some_and(|worker| worker.state == RuntimeState::Alive && worker.setting_up) {
            return Vec::new();
        }
        let adapter = worker.map(|worker| worker.pid).filter(|pid| *pid != 0);
        let since_first_tool = segment
            .and_then(|segment| self.first_tools.get(&segment))
            .map(Instant::elapsed);
        let Some(processes) = processes() else {
            return Vec::new();
        };
        let marked = marked_processes(&processes, &self.chat_marker(child));
        started_work(&processes, &marked, adapter, since_first_tool)
            .into_iter()
            .cloned()
            .collect()
    }

    /// Asks the processes to exit, then kills the rest in the background.
    pub(super) fn stop_processes(&self, child: ThreadId, work: Vec<Process>) {
        if work.is_empty() {
            return;
        }
        for process in &work {
            signal(process.pid, false);
        }
        let left_tx = self.processes_tx.clone();
        thread::spawn(move || {
            let processes = finish_stopping(&work);
            if !processes.is_empty() {
                let _ = left_tx.send(ProcessesLeft { child, processes });
            }
        });
    }

    /// Stops everything the subagent started and notes it in its transcript.
    pub(super) fn stop_started_processes(&mut self, child: ThreadId) -> Vec<StartedProcess> {
        let work = self.started_processes(child);
        let found = work.iter().map(StartedProcess::from).collect::<Vec<_>>();
        self.stop_processes(child, work);
        // A second pass when the turn settles may meet the same processes.
        let known = self.stopped_processes.entry(child).or_default();
        let new = found
            .iter()
            .filter(|process| !known.contains(process))
            .cloned()
            .collect::<Vec<_>>();
        if !new.is_empty() {
            known.extend(new.iter().cloned());
            self.push_notice(
                child,
                MessageKind::Notice,
                format!("Stopped processes this subagent started: {}.", describe(&new)),
            );
            self.touch();
        }
        found
    }

    pub(super) fn report_processes_left(&mut self, left: &ProcessesLeft) -> bool {
        if self.chat.thread(left.child).is_none() {
            return false;
        }
        let names = describe(&left.processes);
        self.push_notice(
            left.child,
            MessageKind::Error,
            format!("Could not stop processes this subagent started: {names}."),
        );
        self.notify_parent_processes_left(left.child, &names);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::super::idle::parse_processes;
    use super::*;

    fn work(listing: &str, marked: &[u32], first_tool: Option<u64>) -> Vec<u32> {
        let processes = parse_processes(listing);
        let marked = marked.iter().copied().collect();
        let since = first_tool.map(Duration::from_secs);
        let mut pids = started_work(&processes, &marked, Some(10), since)
            .iter()
            .map(|process| process.pid)
            .collect::<Vec<_>>();
        pids.sort_unstable();
        pids
    }

    #[test]
    fn only_processes_the_agent_started_are_work() {
        let tree = "10 1 20:00 S claude-agent-acp\n11 10 19:59 S claude\n12 11 19:58 S mcp-server\n\
                    13 11 05:00 S bash\n14 13 04:59 S claude\n15 10 04:00 S claude\n16 15 03:59 S mcp-server\n\
                    17 11 05:00 Z python3\n\
                    20 1 05:00 S python3\n21 1 19:58 S mcp-daemon\n22 1 40:00 S node\n23 1 05:00 S other\n";
        let marked = [10, 11, 12, 13, 14, 15, 16, 20, 21, 22];
        assert_eq!(work(tree, &marked, Some(400)), [13, 14, 16, 20, 22]);
        assert_eq!(
            work(tree, &marked, None),
            [22],
            "before any tool call only leftovers of an earlier adapter count"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn stopping_a_child_ends_its_detached_and_stubborn_commands() {
        let mut controller = Controller::load(None, Arc::new(|_| Err(LaunchError::MissingCommand)));
        let parent = controller.create_thread(AgentId::OpenCode, std::env::temp_dir());
        let connector = controller
            .create_connector(crate::agents::ConnectorTemplate::Codex, "Fixture".into())
            .expect("connector");
        let child = controller
            .create_subagent(parent, connector, "Child", None, None)
            .expect("child");
        let other = controller
            .create_subagent(parent, connector, "Other", None, None)
            .expect("other child");
        let spawn = |chat, script: &str| {
            std::process::Command::new("setsid")
                .args(["sh", "-c", script])
                .env(CHAT_MARKER, controller.chat_marker(chat))
                .stdout(std::process::Stdio::null())
                .spawn()
                .expect("spawn")
        };
        let stubborn = "trap '' TERM; while :; do sleep 0.1; done";
        let mut plain = spawn(child, "sleep 300 & wait");
        let mut ignoring = spawn(child, stubborn);
        let mut unrelated = spawn(other, "sleep 300 & wait");
        let deadline = Instant::now() + Duration::from_secs(10);
        // A chat reports no processes until its failed connection attempt settles.
        while (controller.started_processes(child).len() < 4
            || controller.started_processes(other).len() < 2)
            && Instant::now() < deadline
        {
            controller.poll();
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(controller.started_processes(other).len(), 2);

        let started = Instant::now();
        let (stopped, processes) = controller.stop_subagent(child, parent).expect("stop");
        assert!(!stopped, "the child had no turn");
        assert!(started.elapsed() < GRACE, "the caller does not wait");
        for pid in [plain.id(), ignoring.id()] {
            assert!(processes.iter().any(|process| process.pid == pid), "{processes:?}");
        }
        assert!(processes.iter().all(|process| process.pid != unrelated.id()));
        assert!(!plain.wait().expect("plain exits").success());
        assert!(!ignoring.wait().expect("ignoring is killed").success());
        assert!(unrelated.try_wait().expect("other child").is_none());
        // The killed loop can leave its last short sleep behind for a moment.
        let deadline = Instant::now() + Duration::from_secs(10);
        while !controller.started_processes(child).is_empty() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(controller.started_processes(child).is_empty());
        let notes = &controller.thread(child).expect("child").messages;
        assert!(notes.iter().any(|note| {
            note.text.starts_with("Stopped processes this subagent started:")
        }));

        assert!(controller.delete(other));
        assert!(!unrelated.wait().expect("deleting stops it too").success());
        controller.shutdown();
    }
}
