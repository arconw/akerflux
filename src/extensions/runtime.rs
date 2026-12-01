//! Supervised plugin subprocesses with bounded protocol I/O.

use serde_json::Value;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub const MAX_LINE_BYTES: usize = 256 * 1024;
pub const MAX_MESSAGE_BYTES: usize = 64 * 1024;
pub const MAX_STDERR_LINE_BYTES: usize = 8 * 1024;

#[derive(Debug)]
pub enum RuntimeEvent {
    Line {
        plugin: String,
        generation: u64,
        line: String,
    },
    Exited {
        plugin: String,
        generation: u64,
        status: String,
    },
    Stderr {
        plugin: String,
        generation: u64,
        line: String,
    },
    Io {
        plugin: String,
        generation: u64,
        message: String,
    },
}

/// One spawned plugin process. Requests are correlated by the host, while this
/// type owns the pipes, reader threads and process lifecycle.
pub struct PluginRuntime {
    generation: u64,
    child: Arc<Mutex<Child>>,
    stdin: Option<SyncSender<Vec<u8>>>,
    stopped: Arc<AtomicBool>,
    writer: Option<JoinHandle<()>>,
    writer_done: Option<Receiver<()>>,
    reader: Option<JoinHandle<()>>,
    stderr: Option<JoinHandle<()>>,
    monitor: Option<JoinHandle<()>>,
}

impl PluginRuntime {
    pub fn spawn(
        plugin: &str,
        generation: u64,
        program: &Path,
        args: &[String],
        cwd: &Path,
        env: &[(OsString, OsString)],
        events: SyncSender<RuntimeEvent>,
    ) -> Result<Self, String> {
        let mut command = Command::new(program);
        command
            .args(args)
            .current_dir(cwd)
            .env_clear()
            .envs(env.iter().map(|(key, value)| (key, value)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            // SAFETY: the closure only calls the async-signal-safe `setsid` and
            // does not touch Rust allocator state.
            unsafe {
                command.pre_exec(|| {
                    libc::setsid();
                    Ok(())
                });
            }
        }
        let mut child = command.spawn().map_err(|error| {
            format!(
                "could not start plugin {} with {}: {error}",
                plugin,
                program.display()
            )
        })?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "plugin stdout was not piped".to_owned())?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| "plugin stderr was not piped".to_owned())?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "plugin stdin was not piped".to_owned())?;
        let child = Arc::new(Mutex::new(child));
        let stopped = Arc::new(AtomicBool::new(false));
        let (stdin_tx, stdin_rx) = mpsc::sync_channel::<Vec<u8>>(64);
        let (writer_done_tx, writer_done_rx) = mpsc::channel::<()>();
        let writer_events = events.clone();
        let writer_plugin = plugin.to_owned();
        let writer = thread::Builder::new()
            .name(format!("akerflux-plugin-in-{plugin}"))
            .spawn(move || {
                let mut stdin = stdin;
                while let Ok(line) = stdin_rx.recv() {
                    if let Err(error) = stdin.write_all(&line).and_then(|()| stdin.flush()) {
                        let _ = writer_events.try_send(RuntimeEvent::Io {
                            plugin: writer_plugin,
                            generation,
                            message: format!("plugin stdin failed: {error}"),
                        });
                        break;
                    }
                }
                let _ = writer_done_tx.send(());
            })
            .map_err(|error| format!("could not start a plugin writer thread: {error}"))?;
        let reader_events = events.clone();
        let reader_plugin = plugin.to_owned();
        let reader = thread::Builder::new()
            .name(format!("akerflux-plugin-out-{plugin}"))
            .spawn(move || {
                let mut reader = BufReader::new(stdout);
                loop {
                    match read_bounded_line(&mut reader, MAX_LINE_BYTES) {
                        Ok(Some(line)) => {
                            if reader_events
                                .send(RuntimeEvent::Line {
                                    plugin: reader_plugin.clone(),
                                    generation,
                                    line,
                                })
                                .is_err()
                            {
                                break;
                            }
                        }
                        Ok(None) => break,
                        Err(error) => {
                            let _ = reader_events.send(RuntimeEvent::Io {
                                plugin: reader_plugin,
                                generation,
                                message: error,
                            });
                            break;
                        }
                    }
                }
            })
            .map_err(|error| format!("could not start a plugin reader thread: {error}"))?;
        let stderr_events = events.clone();
        let stderr_plugin = plugin.to_owned();
        let stderr_thread = thread::Builder::new()
            .name(format!("akerflux-plugin-err-{plugin}"))
            .spawn(move || {
                let mut reader = BufReader::new(stderr);
                loop {
                    match read_bounded_line(&mut reader, MAX_STDERR_LINE_BYTES) {
                        Ok(Some(line)) => {
                            if stderr_events
                                .send(RuntimeEvent::Stderr {
                                    plugin: stderr_plugin.clone(),
                                    generation,
                                    line,
                                })
                                .is_err()
                            {
                                break;
                            }
                        }
                        Ok(None) => break,
                        Err(_) => break,
                    }
                }
            })
            .map_err(|error| format!("could not start a plugin stderr thread: {error}"))?;
        let monitor_child = Arc::clone(&child);
        let monitor_stopped = Arc::clone(&stopped);
        let monitor_plugin = plugin.to_owned();
        let monitor = thread::Builder::new()
            .name(format!("akerflux-plugin-monitor-{plugin}"))
            .spawn(move || {
                loop {
                    if monitor_stopped.load(Ordering::SeqCst) {
                        break;
                    }
                    let status = {
                        let mut child = monitor_child
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        child.try_wait()
                    };
                    match status {
                        Ok(Some(status)) => {
                            let _ = events.send(RuntimeEvent::Exited {
                                plugin: monitor_plugin,
                                generation,
                                status: status.to_string(),
                            });
                            break;
                        }
                        Ok(None) => thread::sleep(Duration::from_millis(25)),
                        Err(error) => {
                            let _ = events.send(RuntimeEvent::Io {
                                plugin: monitor_plugin,
                                generation,
                                message: format!("could not observe the plugin process: {error}"),
                            });
                            break;
                        }
                    }
                }
            })
            .map_err(|error| format!("could not start a plugin monitor thread: {error}"))?;
        Ok(Self {
            generation,
            child,
            stdin: Some(stdin_tx),
            stopped,
            writer: Some(writer),
            writer_done: Some(writer_done_rx),
            reader: Some(reader),
            stderr: Some(stderr_thread),
            monitor: Some(monitor),
        })
    }

    #[must_use]
    pub fn pid(&self) -> u32 {
        self.child
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .id()
    }

    pub fn send(&self, value: &Value) -> Result<(), String> {
        let mut line = serde_json::to_vec(value)
            .map_err(|error| format!("could not encode a plugin request: {error}"))?;
        if line.len() > MAX_MESSAGE_BYTES {
            return Err(format!(
                "plugin message exceeds the {MAX_MESSAGE_BYTES} byte limit"
            ));
        }
        line.push(b'\n');
        let Some(stdin) = &self.stdin else {
            return Err("the plugin process is no longer writable".into());
        };
        stdin.try_send(line).map_err(|error| match error {
            mpsc::TrySendError::Full(_) => "the plugin request queue is full".to_owned(),
            mpsc::TrySendError::Disconnected(_) => {
                "the plugin process is no longer writable".to_owned()
            }
        })
    }

    /// Stops the process group immediately, drops the pipes and joins the
    /// writer thread.
    pub fn stop(self) {
        self.stop_with_grace(Duration::ZERO);
    }

    /// Drains already queued messages, closes stdin and waits up to `grace` for
    /// the plugin to exit before the process group is terminated.
    pub fn stop_gracefully(self, grace: Duration) {
        self.stop_with_grace(grace);
    }

    fn stop_with_grace(mut self, grace: Duration) {
        self.stopped.store(true, Ordering::SeqCst);
        // Closing the queue lets the writer drain the remaining notifications
        // and the shutdown request before the process is killed.
        self.stdin = None;
        let deadline = Instant::now() + grace;
        if let Some(done) = self.writer_done.take() {
            let _ = done.recv_timeout(grace);
        }
        {
            // Keep the child lock while deciding whether the process group is
            // still live, so the monitor cannot reap the PID and expose a
            // reused process-group ID to the group kill.
            let mut child = self
                .child
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            loop {
                match child.try_wait() {
                    Ok(Some(_)) | Err(_) => break,
                    Ok(None) => {}
                }
                if Instant::now() >= deadline {
                    let pid = child.id();
                    #[cfg(unix)]
                    {
                        // SAFETY: the child is still unreaped, so the process
                        // group ID belongs to this plugin.
                        unsafe {
                            libc::kill(-(pid as i32), libc::SIGKILL);
                        }
                    }
                    let _ = child.kill();
                    break;
                }
                thread::sleep(Duration::from_millis(5));
            }
            let _ = child.wait();
        }
        if let Some(join) = self.writer.take() {
            let _ = join.join();
        }
        // Reader and monitor threads may be blocked on a bounded event queue
        // while the host is not draining it. The process is already reaped, so
        // detach them instead of blocking the controller during disable.
        self.reader.take();
        self.stderr.take();
        self.monitor.take();
        let _ = self.generation;
    }
}

fn read_bounded_line<R: BufRead>(reader: &mut R, limit: usize) -> Result<Option<String>, String> {
    let mut line = Vec::new();
    loop {
        let buffer = reader
            .fill_buf()
            .map_err(|error| format!("could not read plugin output: {error}"))?;
        if buffer.is_empty() {
            if line.is_empty() {
                return Ok(None);
            }
            return String::from_utf8(line)
                .map(Some)
                .map_err(|_| "plugin output is not valid UTF-8".to_owned());
        }
        if let Some(position) = buffer.iter().position(|byte| *byte == b'\n') {
            line.extend_from_slice(&buffer[..=position]);
            reader.consume(position + 1);
            if line.len() > limit {
                return Err(format!("plugin output line exceeds the {limit} byte limit"));
            }
            return String::from_utf8(line)
                .map(Some)
                .map_err(|_| "plugin output is not valid UTF-8".to_owned());
        }
        line.extend_from_slice(buffer);
        let consumed = buffer.len();
        reader.consume(consumed);
        if line.len() > limit {
            return Err(format!("plugin output line exceeds the {limit} byte limit"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_line_reads_and_rejects_long_lines() {
        let mut reader = BufReader::new(&b"one\ntwo\n"[..]);
        assert_eq!(
            read_bounded_line(&mut reader, 16).unwrap().as_deref(),
            Some("one\n")
        );
        assert_eq!(
            read_bounded_line(&mut reader, 16).unwrap().as_deref(),
            Some("two\n")
        );
        assert_eq!(read_bounded_line(&mut reader, 16).unwrap(), None);

        let mut reader = BufReader::new(&b"01234567890123456789\n"[..]);
        assert!(read_bounded_line(&mut reader, 8).is_err());
    }
}
