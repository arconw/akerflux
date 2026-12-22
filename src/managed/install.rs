//! Staged managed installation with digest checks and rollback.

use super::archive::{self, MANAGED_LIMITS};
use super::catalog::{Artifact, Target, entry};
use super::download::{Digest, Source, fetch};
use super::releases::Release;
use super::state::ManagedInstall;
use crate::agents::AgentId;
use crate::api::grants::unix_now;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Downloading,
    Verifying,
    Installing,
    Checking,
}

impl Phase {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Downloading => "downloading",
            Self::Verifying => "verifying",
            Self::Installing => "installing",
            Self::Checking => "checking",
        }
    }
}

#[derive(Debug)]
pub enum InstallError {
    Cancelled,
    Message(String),
}

impl std::fmt::Display for InstallError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => formatter.write_str("installation cancelled"),
            Self::Message(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for InstallError {}

#[derive(Clone, Debug)]
pub struct PlanArtifact {
    pub artifact: Artifact,
    pub source: Source,
}

#[derive(Clone, Debug)]
pub struct Plan {
    pub agent: AgentId,
    pub version: String,
    pub root: PathBuf,
    pub artifacts: Vec<PlanArtifact>,
    pub command: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    /// Files or directories that must exist after extraction.
    pub required: Vec<PathBuf>,
    /// Test-only pause before the first artifact.
    pub delay: Option<Duration>,
}

impl Plan {
    #[must_use]
    pub fn new(agent: AgentId, target: Target, root: PathBuf) -> Option<Self> {
        let catalog = entry(agent);
        let artifacts = catalog.artifacts(target)?;
        let mut plan = Self {
            agent,
            version: catalog.version.to_owned(),
            root,
            artifacts: artifacts
                .iter()
                .map(|artifact| PlanArtifact {
                    artifact: *artifact,
                    source: Source::Remote(artifact.url.to_owned()),
                })
                .collect(),
            command: PathBuf::new(),
            args: Vec::new(),
            env: Vec::new(),
            required: Vec::new(),
            delay: None,
        };
        plan.set_launch(target);
        Some(plan)
    }

    /// A plan for a release newer than the pinned catalog.
    #[must_use]
    pub fn from_release(release: &Release, target: Target, root: PathBuf) -> Option<Self> {
        let mut plan = Self::new(release.agent, target, root)?;
        plan.version.clone_from(&release.version);
        plan.artifacts = release
            .artifacts
            .iter()
            .map(|artifact| PlanArtifact {
                artifact: *artifact,
                source: Source::Remote(artifact.url.to_owned()),
            })
            .collect();
        Some(plan)
    }

    /// Uses a local artifact for a test or an offline mirror. The digest still
    /// comes from the catalog unless the caller replaces it.
    pub fn with_local_source(mut self, index: usize, path: impl Into<PathBuf>) -> Self {
        if let Some(artifact) = self.artifacts.get_mut(index) {
            artifact.source = Source::Local(path.into());
        }
        self
    }

    fn set_launch(&mut self, target: Target) {
        let exe = if target.os == super::catalog::Os::Windows {
            "exe"
        } else {
            ""
        };
        let binary = |name: &str| {
            if exe.is_empty() {
                self.root.join(name)
            } else {
                self.root.join(format!("{name}.{exe}"))
            }
        };
        match self.agent {
            AgentId::OpenCode => {
                self.command = binary("opencode");
                self.args = vec!["acp".to_owned()];
                self.required = vec![self.command.clone()];
            }
            AgentId::ClaudeCode => {
                self.command = binary("claude-agent-acp");
                self.required = vec![self.command.clone(), binary("claude")];
            }
            AgentId::Codex => {
                self.command = if exe.is_empty() {
                    self.root.join("runtime/bin/node")
                } else {
                    self.root.join("runtime/node.exe")
                };
                let adapter = self
                    .root
                    .join("node_modules/@agentclientprotocol/codex-acp/dist/index.js");
                self.args = vec![adapter.display().to_string()];
                self.required = vec![
                    self.command.clone(),
                    adapter,
                    self.root.join("node_modules/@openai/codex/bin/codex.js"),
                ];
            }
            AgentId::Connector { .. } => unreachable!("only built-in agents have managed packages"),
        }
    }

    #[must_use]
    pub fn args_text(&self) -> String {
        shell_words::join(self.args.iter().map(String::as_str))
    }

    #[must_use]
    pub fn env_text(&self) -> String {
        shell_words::join(
            self.env
                .iter()
                .map(|(key, value)| format!("{key}={}", shell_words::quote(value))),
        )
    }

    #[must_use]
    pub fn with_env(mut self, env: Vec<(String, String)>) -> Self {
        self.env = env;
        self
    }
}

struct Staging {
    dir: PathBuf,
    temp: Option<tempfile::TempDir>,
    keep: bool,
}

impl Staging {
    fn create(parent: &Path) -> Result<Self, InstallError> {
        fs::create_dir_all(parent)
            .map_err(|error| failure(format!("could not create {}: {error}", parent.display())))?;
        let temp = tempfile::Builder::new()
            .prefix(".stage-")
            .tempdir_in(parent)
            .map_err(|error| {
                failure(format!(
                    "could not create a staging directory in {}: {error}",
                    parent.display()
                ))
            })?;
        let dir = temp.path().to_path_buf();
        Ok(Self {
            dir,
            temp: Some(temp),
            keep: false,
        })
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        if let Some(temp) = self.temp.take() {
            if self.keep {
                let _ = temp.keep();
            } else {
                drop(temp);
            }
        }
    }
}

/// Installs `plan` under its app-owned root. An existing matching installation
/// is reused when its launcher still exists, which keeps a retry after sign-in
/// from downloading the same verified artifacts again.
pub fn install(
    plan: &Plan,
    existing: Option<&ManagedInstall>,
    cancel: &AtomicBool,
    mut progress: impl FnMut(Phase, i32, String),
) -> Result<ManagedInstall, InstallError> {
    if cancel.load(Ordering::SeqCst) {
        return Err(InstallError::Cancelled);
    }
    if let Some(existing) = existing
        && existing.version == plan.version
        && existing.dir == plan.root.display().to_string()
        && Path::new(&existing.command).is_file()
    {
        progress(
            Phase::Installing,
            100,
            format!(
                "Reusing {} {} installed by Akerflux.",
                plan.agent.display_name(),
                plan.version
            ),
        );
        return Ok(existing.clone());
    }
    if let Some(delay) = plan.delay {
        std::thread::sleep(delay);
    }
    if cancel.load(Ordering::SeqCst) {
        return Err(InstallError::Cancelled);
    }
    let parent = plan
        .root
        .parent()
        .ok_or_else(|| failure("the managed installation root has no parent"))?;
    let mut staging = Staging::create(parent)?;
    let artifacts_dir = staging.dir.join("artifacts");
    let root = staging.dir.join("root");
    fs::create_dir_all(&artifacts_dir)
        .map_err(|error| failure(format!("could not create the staging artifacts: {error}")))?;
    fs::create_dir_all(&root)
        .map_err(|error| failure(format!("could not create the staged root: {error}")))?;

    let count = plan.artifacts.len().max(1);
    let mut verified = Vec::with_capacity(plan.artifacts.len());
    for (index, plan_artifact) in plan.artifacts.iter().enumerate() {
        if cancel.load(Ordering::SeqCst) {
            return Err(InstallError::Cancelled);
        }
        let artifact = &plan_artifact.artifact;
        let digest = Digest::parse(artifact.digest).map_err(failure)?;
        let destination = staging.dir.join(format!("{index}-{}", artifact.name));
        progress(
            Phase::Downloading,
            overall(index, count, 0),
            format!("Downloading {}.", artifact.name),
        );
        let label = fetch(
            &plan_artifact.source,
            &destination,
            &digest,
            artifact.max_bytes,
            cancel,
            |done, total| {
                let fraction = total.filter(|total| *total > 0).map_or(0, |total| {
                    ((done.saturating_mul(100) / total).min(100)) as i32
                });
                progress(
                    Phase::Downloading,
                    overall(index, count, fraction),
                    format!("Downloading {}.", artifact.name),
                );
            },
        )
        .map_err(|error| {
            if cancel.load(Ordering::SeqCst) || error.contains("cancelled") {
                InstallError::Cancelled
            } else {
                failure(error)
            }
        })?;
        progress(
            Phase::Verifying,
            overall(index, count, 100),
            format!("Verified {}.", artifact.name),
        );
        progress(
            Phase::Installing,
            overall(index, count, 100),
            format!("Installing {}.", artifact.name),
        );
        let target = if artifact.destination.is_empty() {
            root.clone()
        } else {
            root.join(artifact.destination)
        };
        archive::extract(
            &destination,
            &target,
            artifact.format,
            artifact.strip_components,
            MANAGED_LIMITS,
            cancel,
        )
        .map_err(|error| {
            if cancel.load(Ordering::SeqCst) || error.contains("cancelled") {
                InstallError::Cancelled
            } else {
                failure(error)
            }
        })?;
        verified.push(format!("{}:{}", artifact.name, label));
    }
    if cancel.load(Ordering::SeqCst) {
        return Err(InstallError::Cancelled);
    }
    for required in &plan.required {
        let staged = root.join(
            required
                .strip_prefix(&plan.root)
                .map_err(|_| failure("a required path escaped the installation root"))?,
        );
        if !staged.exists() {
            return Err(failure(format!(
                "the archive did not contain the required path {}",
                required.display()
            )));
        }
    }
    make_executable(
        &root.join(
            plan.command
                .strip_prefix(&plan.root)
                .map_err(|_| failure("the launcher escaped the installation root"))?,
        ),
    )?;

    if plan.root.exists() {
        let metadata = fs::symlink_metadata(&plan.root).map_err(|error| {
            failure(format!(
                "could not inspect {}: {error}",
                plan.root.display()
            ))
        })?;
        if !metadata.is_dir() {
            return Err(failure(format!(
                "{} is not a directory",
                plan.root.display()
            )));
        }
    }
    activate(&root, &plan.root, &mut staging, |from, to| {
        fs::rename(from, to)
    })?;
    drop(staging);

    let install = ManagedInstall {
        agent: plan.agent.as_str().into_owned(),
        version: plan.version.clone(),
        dir: plan.root.display().to_string(),
        command: plan.command.display().to_string(),
        args: plan.args_text(),
        env: plan.env_text(),
        artifacts: verified,
        installed_at: unix_now(),
    };
    progress(
        Phase::Installing,
        100,
        format!(
            "Installed {} {} under the Akerflux profile.",
            plan.agent.display_name(),
            plan.version
        ),
    );
    Ok(install)
}

/// Replaces the target root with the staged root. When an existing installation
/// is moved aside, a failed activation restores it. If the restore itself fails,
/// the staging directory is preserved so the previous package is never deleted.
fn activate(
    staged_root: &Path,
    install_root: &Path,
    staging: &mut Staging,
    rename: impl Fn(&Path, &Path) -> std::io::Result<()>,
) -> Result<(), InstallError> {
    if !install_root.exists() {
        return rename(staged_root, install_root).map_err(|error| {
            failure(format!(
                "could not activate the new installation {}: {error}",
                install_root.display()
            ))
        });
    }
    let previous = staging.dir.join("previous");
    rename(install_root, &previous).map_err(|error| {
        failure(format!(
            "could not move the previous installation {}: {error}",
            install_root.display()
        ))
    })?;
    if let Err(error) = rename(staged_root, install_root) {
        let activation = format!(
            "could not activate the new installation {}: {error}",
            install_root.display()
        );
        match rename(&previous, install_root) {
            Ok(()) => return Err(failure(activation)),
            Err(restore_error) => {
                staging.keep = true;
                return Err(failure(format!(
                    "{activation}. Restoring the previous installation also failed: \
                     {restore_error}. The previous installation was preserved at {}.",
                    previous.display()
                )));
            }
        }
    }
    let _ = fs::remove_dir_all(&previous);
    Ok(())
}

fn overall(index: usize, count: usize, fraction: i32) -> i32 {
    let count = count.max(1) as i32;
    (((index as i32) * 100 + fraction.clamp(0, 100)) / count).clamp(0, 100)
}

fn failure(message: impl Into<String>) -> InstallError {
    InstallError::Message(message.into())
}

fn make_executable(path: &Path) -> Result<(), InstallError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let metadata = fs::metadata(path)
            .map_err(|error| failure(format!("could not read {}: {error}", path.display())))?;
        let mut permissions = metadata.permissions();
        let mode = permissions.mode() | 0o111;
        if permissions.mode() != mode {
            permissions.set_mode(mode);
            fs::set_permissions(path, permissions).map_err(|error| {
                failure(format!(
                    "could not mark {} executable: {error}",
                    path.display()
                ))
            })?;
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::managed::catalog::ArchiveFormat;
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use sha2::{Digest as _, Sha256};

    fn scratch() -> tempfile::TempDir {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(".tmp/akerflux-acp/13-managed-connections/unit");
        fs::create_dir_all(&root).expect("test root");
        tempfile::Builder::new()
            .prefix("install-")
            .tempdir_in(root)
            .expect("temporary install root")
    }

    fn fixture_plan(root: &Path) -> Plan {
        let archive = root.join("fixture.tar.gz");
        let encoder = GzEncoder::new(fs::File::create(&archive).unwrap(), Compression::default());
        let mut builder = tar::Builder::new(encoder);
        for name in ["claude-agent-acp", "claude"] {
            let mut header = tar::Header::new_gnu();
            header.set_size(4);
            header.set_mode(0o755);
            header.set_cksum();
            builder
                .append_data(&mut header, format!("package/{name}"), &b"test"[..])
                .unwrap();
        }
        let encoder = builder.into_inner().unwrap();
        encoder.finish().unwrap();
        let bytes = fs::read(&archive).unwrap();
        let digest = format!("sha256:{}", hex(Sha256::digest(&bytes)));
        Plan {
            agent: AgentId::ClaudeCode,
            version: "fixture-1".into(),
            root: root.join("install"),
            artifacts: vec![PlanArtifact {
                artifact: Artifact {
                    name: "fixture.tar.gz",
                    url: "https://example.invalid/fixture.tar.gz",
                    digest: Box::leak(digest.into_boxed_str()),
                    format: ArchiveFormat::TarGz,
                    strip_components: 1,
                    destination: "",
                    max_bytes: 1024,
                },
                source: Source::Local(archive),
            }],
            command: root.join("install/claude-agent-acp"),
            args: Vec::new(),
            env: Vec::new(),
            required: vec![
                root.join("install/claude-agent-acp"),
                root.join("install/claude"),
            ],
            delay: None,
        }
    }

    fn hex(bytes: impl AsRef<[u8]>) -> String {
        bytes
            .as_ref()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    #[test]
    fn install_commits_a_verified_package() {
        let root = scratch();
        let plan = fixture_plan(root.path());
        let install = install(&plan, None, &AtomicBool::new(false), |_, _, _| {}).expect("install");
        assert_eq!(install.version, "fixture-1");
        assert!(Path::new(&install.command).is_file());
        assert_eq!(install.args, "");
        assert!(install.artifacts[0].starts_with("fixture.tar.gz:sha256:"));
    }

    #[test]
    fn bad_digest_keeps_the_previous_install_and_a_retry_can_succeed() {
        let root = scratch();
        let plan = fixture_plan(root.path());
        let first = install(&plan, None, &AtomicBool::new(false), |_, _, _| {}).expect("first");
        let mut broken = plan.clone();
        broken.version = "fixture-2".into();
        broken.artifacts[0].artifact.digest =
            "sha256:0000000000000000000000000000000000000000000000000000000000000000";
        let error =
            install(&broken, None, &AtomicBool::new(false), |_, _, _| {}).expect_err("bad digest");
        assert!(error.to_string().contains("digest mismatch"), "{error}");
        assert!(Path::new(&first.command).is_file());
        let retry = install(&plan, None, &AtomicBool::new(false), |_, _, _| {}).expect("retry");
        assert!(Path::new(&retry.command).is_file());
    }

    #[test]
    fn cancellation_leaves_no_committed_directory() {
        let root = scratch();
        let plan = fixture_plan(root.path());
        let install_root = plan.root.clone();
        let error =
            install(&plan, None, &AtomicBool::new(true), |_, _, _| {}).expect_err("cancelled");
        assert!(matches!(error, InstallError::Cancelled));
        assert!(!install_root.exists());
    }

    #[test]
    fn failed_activation_restores_the_previous_installation() {
        use std::cell::Cell;

        let root = scratch();
        let install_root = root.path().join("install");
        fs::create_dir_all(&install_root).unwrap();
        fs::write(install_root.join("old"), b"old").unwrap();
        let mut staging = Staging::create(root.path()).unwrap();
        let staging_dir = staging.dir.clone();
        let staged = staging.dir.join("root");
        fs::create_dir_all(&staged).unwrap();
        fs::write(staged.join("new"), b"new").unwrap();
        let calls = Cell::new(0);
        let error = activate(&staged, &install_root, &mut staging, |from, to| {
            calls.set(calls.get() + 1);
            if calls.get() == 2 {
                Err(std::io::Error::other("activation failed"))
            } else {
                fs::rename(from, to)
            }
        })
        .expect_err("activation failed");
        assert!(error.to_string().contains("could not activate"), "{error}");
        assert!(install_root.join("old").is_file());
        assert!(!staging.keep);
        drop(staging);
        assert!(!staging_dir.exists());
    }

    #[test]
    fn failed_restore_preserves_the_previous_installation() {
        use std::cell::Cell;

        let root = scratch();
        let install_root = root.path().join("install");
        fs::create_dir_all(&install_root).unwrap();
        fs::write(install_root.join("old"), b"old").unwrap();
        let mut staging = Staging::create(root.path()).unwrap();
        let staging_dir = staging.dir.clone();
        let previous = staging.dir.join("previous");
        let staged = staging.dir.join("root");
        fs::create_dir_all(&staged).unwrap();
        fs::write(staged.join("new"), b"new").unwrap();
        let calls = Cell::new(0);
        let error = activate(&staged, &install_root, &mut staging, |from, to| {
            calls.set(calls.get() + 1);
            match calls.get() {
                2 => Err(std::io::Error::other("activation failed")),
                3 => Err(std::io::Error::other("restore failed")),
                _ => fs::rename(from, to),
            }
        })
        .expect_err("restore failed");
        assert!(error.to_string().contains("preserved at"), "{error}");
        assert!(previous.join("old").is_file());
        assert!(staging.keep);
        drop(staging);
        assert!(previous.join("old").is_file());
        assert!(staging_dir.exists());
    }
}
