use crate::agents::AgentId;
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

const INSTRUCTION_BYTES: usize = 32 * 1024;
const SKILL_ENTRIES: usize = 128;
const NAMES: &[&str] = &[
    "AGENTS.override.md",
    "AGENTS.md",
    "CLAUDE.md",
    ".claude/CLAUDE.md",
];

pub(crate) struct WorkspaceContext {
    pub instructions: Vec<String>,
    pub skills: Vec<String>,
    pub supplement: Option<String>,
}

pub(crate) fn discover(workspace: &Path, agent: AgentId) -> WorkspaceContext {
    let workspace = fs::canonicalize(workspace).unwrap_or_else(|_| workspace.to_owned());
    let home = std::env::home_dir().and_then(|path| fs::canonicalize(path).ok());
    let in_home = home
        .as_deref()
        .is_some_and(|home| workspace.starts_with(home));
    let project = workspace
        .ancestors()
        .take_while(|path| path.parent().is_some())
        .find(|path| path.join(".git").exists())
        .unwrap_or(&workspace);
    let boundary = home.as_deref().filter(|_| in_home).unwrap_or(project);
    let mut directories = workspace
        .ancestors()
        .take_while(|path| path.starts_with(boundary))
        .collect::<Vec<_>>();
    directories.reverse();
    let mut seen_instructions = BTreeSet::new();
    let mut seen_supplements = BTreeSet::new();
    let mut seen_skills = BTreeSet::new();
    let mut instructions = Vec::new();
    let mut skills = Vec::new();
    let mut supplemental_skills = Vec::new();
    let mut extra = Vec::new();
    let mut remaining = INSTRUCTION_BYTES;

    for directory in directories {
        let files = NAMES
            .iter()
            .filter_map(|name| {
                let path = directory.join(name);
                let resolved = fs::canonicalize(&path).ok()?;
                (resolved.is_file() && resolved.starts_with(boundary))
                    .then_some((*name, path, resolved))
            })
            .collect::<Vec<_>>();
        let native_codex = files.iter().any(|(name, _, _)| name.starts_with("AGENTS"))
            && directory.starts_with(project);
        let native_claude = files.iter().any(|(name, _, _)| name.ends_with("CLAUDE.md"));
        let native_targets = files
            .iter()
            .filter(|(name, _, _)| match agent.template_key() {
                "codex" => native_codex && name.starts_with("AGENTS"),
                "claude-code" => name.ends_with("CLAUDE.md"),
                _ => true,
            })
            .map(|(_, _, resolved)| resolved.clone())
            .collect::<BTreeSet<_>>();
        let mut added_instruction = false;
        for (name, path, resolved) in files {
            let fallback = match agent.template_key() {
                "codex" => !native_codex,
                "claude-code" => !native_claude && name.starts_with("AGENTS"),
                _ => false,
            };
            if seen_instructions.insert(resolved.clone()) {
                instructions.push(path.display().to_string());
            }
            if fallback
                && !added_instruction
                && !native_targets.contains(&resolved)
                && !seen_supplements.contains(&resolved)
                && remaining > 0
                && resolved
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| {
                        matches!(name, "AGENTS.md" | "AGENTS.override.md" | "CLAUDE.md")
                    })
            {
                let mut bytes = Vec::new();
                if File::open(&resolved)
                    .and_then(|file| file.take(remaining as u64).read_to_end(&mut bytes))
                    .is_ok()
                    && !bytes.is_empty()
                {
                    remaining -= bytes.len();
                    seen_supplements.insert(resolved);
                    extra.push(format!(
                        "Workspace instructions from {}\n{}",
                        path.display(),
                        String::from_utf8_lossy(&bytes)
                    ));
                    added_instruction = true;
                }
            }
        }

        for folder in [
            ".agents/skills",
            ".claude/skills",
            ".opencode/skills",
            ".codex/skills",
        ] {
            let Ok(entries) = fs::read_dir(directory.join(folder)) else {
                continue;
            };
            let mut candidates = entries
                .filter_map(Result::ok)
                .take(SKILL_ENTRIES)
                .map(|entry| entry.path().join("SKILL.md"))
                .collect::<Vec<_>>();
            candidates.sort();
            for path in candidates {
                if skills.len() >= SKILL_ENTRIES {
                    break;
                }
                let Ok(resolved) = fs::canonicalize(&path) else {
                    continue;
                };
                if !resolved.is_file()
                    || !resolved.starts_with(boundary)
                    || resolved.file_name().and_then(|name| name.to_str()) != Some("SKILL.md")
                    || !seen_skills.insert(resolved)
                {
                    continue;
                }
                let label = path
                    .parent()
                    .and_then(Path::file_name)
                    .map(|name| name.to_string_lossy())
                    .unwrap_or_default();
                skills.push(format!("{label} · {}", path.display()));
                let fallback = match agent.template_key() {
                    "codex" => {
                        !(folder == ".agents/skills" && directory.starts_with(project)
                            || folder == ".codex/skills" && home.as_deref() == Some(directory))
                    }
                    "claude-code" => folder != ".claude/skills",
                    _ => false,
                };
                if fallback && supplemental_skills.len() < 32 {
                    supplemental_skills.push(format!("- {label}: {}", path.display()));
                }
            }
        }
    }

    if !supplemental_skills.is_empty() {
        extra.push(format!(
            "Additional workspace skills. Read a SKILL.md when its skill is relevant.\n{}",
            supplemental_skills.join("\n")
        ));
    }
    WorkspaceContext {
        instructions,
        skills,
        supplement: (!extra.is_empty()).then(|| extra.join("\n\n")),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn codex_receives_ancestors_outside_the_repository_and_deduplicates_claude_links() {
        let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        fs::create_dir_all(&scratch).unwrap();
        let root = tempfile::tempdir_in(scratch).unwrap();
        let project = root.path().join("repo");
        let workspace = project.join("nested");
        fs::create_dir_all(&workspace).unwrap();
        fs::create_dir(project.join(".git")).unwrap();
        fs::write(
            root.path().join("AGENTS.md"),
            "Parent marker outside the repository.",
        )
        .unwrap();
        fs::write(
            project.join("AGENTS.md"),
            "Project marker handled by Codex.",
        )
        .unwrap();
        fs::write(
            workspace.join("AGENTS.md"),
            "Nested marker handled by Codex.",
        )
        .unwrap();
        std::os::unix::fs::symlink("AGENTS.md", workspace.join("CLAUDE.md")).unwrap();
        let context = discover(&workspace, AgentId::Codex);
        assert!(
            context
                .instructions
                .iter()
                .any(|path| path.ends_with("nested/AGENTS.md"))
        );
        assert!(
            !context
                .instructions
                .iter()
                .any(|path| path.ends_with("nested/CLAUDE.md"))
        );
        let extra = context.supplement.unwrap();
        assert!(extra.contains("Parent marker outside the repository."));
        assert!(!extra.contains("Project marker handled by Codex."));
        assert!(!extra.contains("Nested marker handled by Codex."));
    }
}
