//! Fake data standing in for ACP agents and git until they are wired up.

use crate::{ChatItem, DiffFile, DiffLine, ItemKind};
use slint::{ModelRc, SharedString, VecModel};

/// Options an agent CLI reports for the composer dropdowns.
pub struct AgentOptions {
    pub modes: &'static [&'static str],
    pub fast: &'static [&'static str],
    pub reasoning: &'static [&'static str],
    pub models: &'static [&'static str],
}

pub fn options(agent: &str) -> AgentOptions {
    match agent {
        "Codex" => AgentOptions {
            modes: &["manual", "accept", "plan", "bypass"],
            fast: &["Off", "On"],
            reasoning: &["Minimal", "Low", "Medium", "High"],
            models: &["GPT-5 Codex", "GPT-5", "GPT-5 mini"],
        },
        "OpenCode" => AgentOptions {
            modes: &["manual", "accept", "plan"],
            fast: &["Off"],
            reasoning: &["Default", "High"],
            models: &["anthropic/claude-sonnet-5-5", "openai/gpt-5", "local/qwen3-coder"],
        },
        "Claude Code" => AgentOptions {
            modes: &["manual", "accept", "plan", "bypass"],
            fast: &["Off", "On"],
            reasoning: &["Low", "Medium", "High", "Max"],
            models: &["Opus 5.5", "Sonnet 5.5", "Haiku 5.5"],
        },
        _ => AgentOptions {
            modes: &["manual", "accept"],
            fast: &["Off"],
            reasoning: &["Default"],
            models: &["Default"],
        },
    }
}

pub fn item(kind: ItemKind, text: &str) -> ChatItem {
    ChatItem { kind, text: text.into(), ..Default::default() }
}

pub fn thinking(text: &str, meta: &str) -> ChatItem {
    ChatItem { kind: ItemKind::Thinking, text: text.into(), meta: meta.into(), ..Default::default() }
}

pub fn tool(cmd: &str, output: &str, status: &str, meta: &str) -> ChatItem {
    ChatItem {
        kind: ItemKind::Tool,
        title: cmd.into(),
        text: output.into(),
        status: status.into(),
        meta: meta.into(),
    }
}

/// (title, agent, time, items)
pub fn threads() -> Vec<(&'static str, &'static str, &'static str, Vec<ChatItem>)> {
    vec![
        ("Thread store with SQLite", "Claude Code", "2m", main_thread()),
        (
            "Fix flaky ACP handshake test",
            "Codex",
            "1h",
            vec![
                item(ItemKind::User, "The ACP handshake test fails about 1 in 10 runs on CI. Can you find out why?"),
                thinking(
                    "The test spawns the agent process and immediately writes `initialize`.\nIf the child hasn't set up stdin yet the first frame can be lost.\nLet me look at how the transport is created.\nThere is no readiness signal, so the race is plausible.\nA fix: wait for the `ready` notification before sending.",
                    "6s",
                ),
                tool(
                    "cargo test acp::handshake -- --nocapture",
                    "running 3 tests\ntest acp::handshake::basic ... ok\ntest acp::handshake::reconnect ... ok\ntest acp::handshake::timeout ... FAILED\n\nfailures:\n    acp::handshake::timeout\n\ntest result: FAILED. 2 passed; 1 failed",
                    "failed",
                    "exit 101 · 3.4s",
                ),
                item(ItemKind::Agent, "The `timeout` test races the child process start-up. I'll make the client wait for the agent's `ready` notification before sending `initialize`, and give the test a deterministic clock."),
            ],
        ),
        (
            "Design the diff panel",
            "OpenCode",
            "3h",
            vec![
                item(ItemKind::User, "Sketch how the diff panel should load changes for large repos."),
                item(ItemKind::Agent, "Load `git diff --stat` first to list files instantly, then fetch each file's hunks lazily when it is expanded. Cap rendered lines per file and offer \"show full diff\" for big ones."),
            ],
        ),
        ("Import Codex sessions", "Codex", "yesterday", vec![]),
        (
            "Theme tokens cleanup",
            "Claude Code",
            "2d",
            vec![
                item(ItemKind::User, "Rename the theme colors to semantic tokens."),
                item(ItemKind::Agent, "Done: `bg`, `panel`, `surface`, `elevated`, `border`, `text`, `muted`, `faint`, plus `accent` and status colors."),
            ],
        ),
        ("Release pipeline for macOS", "OpenCode", "5d", vec![]),
    ]
}

fn main_thread() -> Vec<ChatItem> {
    vec![
        item(
            ItemKind::User,
            "Add a persistent thread store. Threads imported from agent CLIs should be saved locally so they survive restarts, and renaming should be supported.",
        ),
        thinking(
            "The user wants threads to persist across restarts, including imported ones.\nSQLite fits: single file, transactional, and easy to ship on all three platforms.\nI need a schema for threads and messages, plus an `origin` column for the source agent.\nRenaming is a simple UPDATE, but imported threads should keep their original id for re-sync.\nI should check whether there is already a storage module before adding one.\nThen write migrations and a small repository API.\nFinally, cover rename and import with tests.",
            "12s",
        ),
        tool(
            "rg -n \"ThreadStore|storage\" src",
            "src/app.rs:14:    // TODO: storage\nsrc/acp/session.rs:88:    let threads = Vec::new(); // in-memory for now\nsrc/acp/session.rs:121:    fn list_threads(&self) -> &[Thread] {\nsrc/ui/mod.rs:40:    threads: VecModel<Thread>,\nsrc/ui/mod.rs:57:    fn rename_thread(&mut self, idx: usize, title: &str) {",
            "ok",
            "0.1s",
        ),
        tool(
            "cargo add rusqlite --features bundled",
            "    Updating crates.io index\n      Adding rusqlite v0.37.0 to dependencies\n             Features:\n             + bundled\n             - backup\n             - blob",
            "ok",
            "1.8s",
        ),
        item(
            ItemKind::Agent,
            "There is no storage layer yet — threads live in memory in `acp/session.rs`. I added `rusqlite` (bundled, so no system SQLite is needed) and created `src/store.rs` with a `ThreadStore`:\n\n• `threads(id, origin, external_id, title, created_at)` and `messages(thread_id, seq, role, body)`\n• `import()` upserts by `(origin, external_id)`, so re-importing a Codex session updates it instead of duplicating\n• `rename()` only touches `title`\n\nThe UI now loads threads from the store on start-up. Tests are next.",
        ),
        tool(
            "cargo test store::",
            "running 4 tests\ntest store::tests::create_and_list ... ok\ntest store::tests::rename_keeps_external_id ... ok\ntest store::tests::import_is_idempotent ... ok\ntest store::tests::survives_reopen ... ok\n\ntest result: ok. 4 passed; 0 failed; finished in 0.21s",
            "ok",
            "6.2s",
        ),
        item(ItemKind::Agent, "All 4 store tests pass. Want me to add a migration for message attachments as well?"),
    ]
}

/// Steps of a fake agent turn: (delay ms, item). A tool item with
/// status "running" is completed by the next step.
pub fn reply(prompt: &str) -> Vec<(u64, ChatItem)> {
    let short: String = prompt.chars().take(60).collect();
    vec![
        (
            700,
            thinking(
                &format!("The user asks: \"{short}\".\nI should look at the relevant files first.\nThen make the smallest change that solves it.\nAnd verify it with the existing tests."),
                "3s",
            ),
        ),
        (1400, tool("rg -n \"fn \" src --stats", "", "running", "")),
        (
            2600,
            tool(
                "rg -n \"fn \" src --stats",
                "src/main.rs:12:fn main() -> Result<(), slint::PlatformError> {\nsrc/main.rs:48:fn show_thread(ui: &AppWindow, state: &State, row: usize) {\nsrc/mock.rs:16:pub fn options(agent: &str) -> AgentOptions {\n\n41 matches\n3 files searched",
                "ok",
                "0.2s",
            ),
        ),
        (
            3600,
            item(ItemKind::Agent, "This is a mock reply — once ACP is wired up, the real agent's answer will stream here."),
        ),
    ]
}

pub fn branch() -> &'static str {
    "feat/thread-store"
}

pub fn diff() -> Vec<DiffFile> {
    let l = |kind: i32, old: &str, new: &str, text: &str| DiffLine {
        kind,
        old_no: old.into(),
        new_no: new.into(),
        text: text.into(),
    };
    let file = |path: &str, lines: Vec<DiffLine>| DiffFile {
        path: path.into(),
        added: lines.iter().filter(|x| x.kind == 1).count() as i32,
        removed: lines.iter().filter(|x| x.kind == 2).count() as i32,
        body: lines.iter().map(|x| x.text.as_str()).collect::<Vec<_>>().join("\n").into(),
        lines: ModelRc::new(VecModel::from(lines)),
    };
    vec![
        file(
            "src/store.rs",
            vec![
                l(3, "", "", "@@ -0,0 +1,14 @@"),
                l(1, "", "1", "use rusqlite::{params, Connection};"),
                l(1, "", "2", ""),
                l(1, "", "3", "pub struct ThreadStore {"),
                l(1, "", "4", "    conn: Connection,"),
                l(1, "", "5", "}"),
                l(1, "", "6", ""),
                l(1, "", "7", "impl ThreadStore {"),
                l(1, "", "8", "    pub fn rename(&self, id: i64, title: &str) -> rusqlite::Result<()> {"),
                l(1, "", "9", "        self.conn.execute("),
                l(1, "", "10", "            \"UPDATE threads SET title = ?1 WHERE id = ?2\","),
                l(1, "", "11", "            params![title, id],"),
                l(1, "", "12", "        )?;"),
                l(1, "", "13", "        Ok(())"),
                l(1, "", "14", "    }"),
            ],
        ),
        file(
            "src/acp/session.rs",
            vec![
                l(3, "", "", "@@ -85,7 +85,7 @@ impl Session {"),
                l(0, "85", "85", "    pub fn new(agent: AgentKind) -> Self {"),
                l(0, "86", "86", "        let transport = Transport::spawn(agent);"),
                l(0, "87", "87", ""),
                l(2, "88", "", "        let threads = Vec::new(); // in-memory for now"),
                l(1, "", "88", "        let threads = ThreadStore::open_default()?.list()?;"),
                l(0, "89", "89", "        Self { transport, threads }"),
                l(0, "90", "90", "    }"),
            ],
        ),
        file(
            "src/app.rs",
            vec![
                l(3, "", "", "@@ -12,4 +12,5 @@"),
                l(0, "12", "12", "mod acp;"),
                l(0, "13", "13", "mod ui;"),
                l(2, "14", "", "// TODO: storage"),
                l(1, "", "14", "mod store;"),
                l(1, "", "15", "pub use store::ThreadStore;"),
            ],
        ),
        file(
            "Cargo.toml",
            vec![
                l(3, "", "", "@@ -8,3 +8,4 @@ [dependencies]"),
                l(0, "8", "8", "slint = \"1.19\""),
                l(0, "9", "9", "serde = { version = \"1\", features = [\"derive\"] }"),
                l(1, "", "10", "rusqlite = { version = \"0.37\", features = [\"bundled\"] }"),
            ],
        ),
    ]
}

pub fn strings(v: &[&str]) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(v.iter().map(|s| SharedString::from(*s)).collect::<Vec<_>>()))
}
