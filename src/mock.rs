//! Stand-ins for composer options and the Git diff until later tasks wire them up.

use crate::{DiffFile, DiffLine};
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
            models: &[
                "anthropic/claude-sonnet-5-5",
                "openai/gpt-5",
                "local/qwen3-coder",
            ],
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
        body: lines
            .iter()
            .map(|x| x.text.as_str())
            .collect::<Vec<_>>()
            .join("\n")
            .into(),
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
                l(
                    1,
                    "",
                    "8",
                    "    pub fn rename(&self, id: i64, title: &str) -> rusqlite::Result<()> {",
                ),
                l(1, "", "9", "        self.conn.execute("),
                l(
                    1,
                    "",
                    "10",
                    "            \"UPDATE threads SET title = ?1 WHERE id = ?2\",",
                ),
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
                l(
                    0,
                    "86",
                    "86",
                    "        let transport = Transport::spawn(agent);",
                ),
                l(0, "87", "87", ""),
                l(
                    2,
                    "88",
                    "",
                    "        let threads = Vec::new(); // in-memory for now",
                ),
                l(
                    1,
                    "",
                    "88",
                    "        let threads = ThreadStore::open_default()?.list()?;",
                ),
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
                l(
                    0,
                    "9",
                    "9",
                    "serde = { version = \"1\", features = [\"derive\"] }",
                ),
                l(
                    1,
                    "",
                    "10",
                    "rusqlite = { version = \"0.37\", features = [\"bundled\"] }",
                ),
            ],
        ),
    ]
}

pub fn strings(v: &[&str]) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(
        v.iter().map(|s| SharedString::from(*s)).collect::<Vec<_>>(),
    ))
}
