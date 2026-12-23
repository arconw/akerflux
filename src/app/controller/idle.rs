//! Releases the adapter of a chat that has been idle for a while.
//!
//! An adapter with its agent CLI and MCP servers holds hundreds of megabytes.
//! The chat stays as it is; the next prompt reopens the same ACP session.

use super::*;
use std::process::Command;

/// How long a connected chat stays unused before its adapter is stopped.
pub(super) const WORKER_IDLE: Duration = Duration::from_secs(10 * 60);
const CHECK_EVERY: Duration = Duration::from_secs(30);
/// Descendants started later than this after the adapter are work the agent
/// started, not a part of the session's own setup.
const SETUP_WINDOW: Duration = Duration::from_secs(60);

#[derive(Clone)]
pub(super) struct Process {
    pub pid: u32,
    pub parent: u32,
    pub age: Duration,
    pub name: String,
}

/// Parses `ps` elapsed time, `[[days-]hours:]minutes:seconds`.
fn elapsed(text: &str) -> Option<Duration> {
    let (days, clock) = match text.split_once('-') {
        Some((days, clock)) => (days.parse::<u64>().ok()?, clock),
        None => (0, text),
    };
    let seconds = clock.split(':').try_fold(0_u64, |total, part| {
        Some(total * 60 + part.parse::<u64>().ok()?)
    })?;
    Some(Duration::from_secs(days * 86_400 + seconds))
}

/// Reads the `ps` listing without processes that already exited.
pub(super) fn parse_processes(listing: &str) -> Vec<Process> {
    listing
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let pid = fields.next()?.parse().ok()?;
            let parent = fields.next()?.parse().ok()?;
            let age = elapsed(fields.next()?)?;
            if fields.next()?.starts_with('Z') {
                return None;
            }
            Some(Process {
                pid,
                parent,
                age,
                name: fields.next()?.rsplit('/').next()?.to_owned(),
            })
        })
        .collect()
}

/// Whether the adapter still runs something that stopping it would kill, such
/// as a background command or a development server.
fn runs_background_work(processes: &[Process], adapter: u32) -> bool {
    let Some(root) = processes.iter().find(|process| process.pid == adapter) else {
        return false;
    };
    let mut parents = vec![adapter];
    while let Some(parent) = parents.pop() {
        for child in processes.iter().filter(|process| process.parent == parent) {
            let shell = matches!(child.name.as_str(), "sh" | "bash" | "zsh" | "fish" | "dash");
            if shell || root.age.saturating_sub(child.age) > SETUP_WINDOW {
                return true;
            }
            parents.push(child.pid);
        }
    }
    false
}

/// `None` where the process tree cannot be read; the adapter is then kept.
pub(super) fn processes() -> Option<Vec<Process>> {
    if !cfg!(unix) {
        return None;
    }
    let output = Command::new("ps")
        .args(["-A", "-o", "pid=,ppid=,etime=,stat=,comm="])
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    Some(parse_processes(&String::from_utf8_lossy(&output.stdout)))
}

impl Controller {
    /// Changes how long an unused chat keeps its adapter.
    pub fn set_worker_idle(&mut self, idle: Duration) {
        self.worker_idle = idle;
        self.next_idle_check = Instant::now();
    }

    /// Whether the chat's adapter was stopped for being idle.
    #[must_use]
    pub fn agent_released(&self, id: ThreadId) -> bool {
        self.chat
            .thread(id)
            .and_then(|thread| thread.active_segment)
            .is_some_and(|segment| self.released.contains(&segment))
    }

    /// Stops the adapters of chats nobody has used for [`WORKER_IDLE`].
    pub(super) fn release_idle_workers(&mut self) -> bool {
        let now = Instant::now();
        if now < self.next_idle_check {
            return false;
        }
        self.next_idle_check = now + CHECK_EVERY.min(self.worker_idle);
        let idle = self
            .workers
            .iter()
            .filter(|(segment, worker)| {
                worker.state == RuntimeState::Alive
                    && !worker.setting_up
                    && worker.reopenable
                    && now.saturating_duration_since(worker.last_active) >= self.worker_idle
                    && self.can_release(**segment)
            })
            .map(|(segment, worker)| (*segment, worker.pid))
            .collect::<Vec<_>>();
        if idle.is_empty() {
            return false;
        }
        let Some(processes) = processes() else {
            return false;
        };
        let mut released = false;
        for (segment, pid) in idle {
            if runs_background_work(&processes, pid) {
                continue;
            }
            self.stop_worker(segment);
            self.released.insert(segment);
            released = true;
        }
        released
    }

    fn can_release(&self, segment: SegmentId) -> bool {
        let Some(thread) = self
            .thread_for_segment(segment)
            .and_then(|id| self.chat.thread(id))
        else {
            return false;
        };
        thread.status == ThreadStatus::Idle
            && thread.active_turn().is_none()
            && thread.queue.is_empty()
            // Without a completed turn the session would not be reopened.
            && thread.should_reopen_session(segment)
            && !self.pending_cli.contains_key(&thread.id)
            && !self.agent_turns.contains_key(&thread.id)
            && !self.pending_config.keys().any(|(id, _)| *id == thread.id)
            && !self.permissions.iter().any(|pending| pending.segment == segment)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elapsed_time_is_read_in_every_ps_form() {
        assert_eq!(elapsed("00:07"), Some(Duration::from_secs(7)));
        assert_eq!(elapsed("01:02:03"), Some(Duration::from_secs(3723)));
        assert_eq!(elapsed("2-00:00:01"), Some(Duration::from_secs(172_801)));
        assert_eq!(elapsed("soon"), None);
    }

    #[test]
    fn shells_and_late_processes_keep_the_adapter() {
        let tree = |extra: &str| {
            parse_processes(&format!(
                "10 1 20:00 Ssl claude-agent-acp\n11 10 19:59 S claude\n12 11 19:58 S akerflux\n{extra}"
            ))
        };
        assert!(!runs_background_work(&tree(""), 10));
        assert!(runs_background_work(&tree("13 11 19:58 S /bin/bash\n"), 10));
        assert!(runs_background_work(&tree("13 11 05:00 S node\n"), 10));
        assert!(!runs_background_work(&tree("13 1 05:00 S node\n"), 10));
    }
}
