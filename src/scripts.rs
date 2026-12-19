//! Human-managed shell scripts stored in the profile and in exact workspace
//! folders. Each store is a versioned, human-readable JSON file replaced
//! atomically after validation.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub const SCRIPTS_VERSION: u32 = 1;
pub const GLOBAL_SCRIPTS_FILE: &str = "scripts.json";
pub const WORKSPACE_SCRIPTS_DIR: &str = ".akerflux";
pub const WORKSPACE_SCRIPTS_FILE: &str = "scripts.json";
const SCRIPT_FOLDERS_FILE: &str = "script-folders.json";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Script {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub command: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct ScriptFile {
    version: u32,
    #[serde(default)]
    scripts: Vec<Script>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScriptScope {
    Global,
    Folder(PathBuf),
}

impl ScriptScope {
    #[must_use]
    pub fn label(&self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Folder(_) => "folder",
        }
    }

    #[must_use]
    pub fn folder(&self) -> Option<&Path> {
        match self {
            Self::Global => None,
            Self::Folder(folder) => Some(folder),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScopedScript {
    pub script: Script,
    pub scope: ScriptScope,
}

impl ScopedScript {
    #[must_use]
    pub fn folder(&self) -> Option<&Path> {
        self.scope.folder()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScriptUpdate {
    pub new_name: Option<String>,
    pub description: Option<String>,
    pub command: Option<String>,
    pub new_scope: Option<ScriptScope>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScriptError {
    Io {
        path: PathBuf,
        message: String,
    },
    Unreadable {
        path: PathBuf,
        message: String,
    },
    UnsupportedVersion {
        path: PathBuf,
        version: u64,
        supported: u32,
    },
    Invalid {
        path: PathBuf,
        message: String,
    },
    InvalidInput(String),
    NotFound(String),
    Conflict(String),
}

impl ScriptError {
    #[must_use]
    pub fn is_not_found(&self) -> bool {
        matches!(self, Self::NotFound(_))
    }

    #[must_use]
    pub fn is_conflict(&self) -> bool {
        matches!(self, Self::Conflict(_))
    }
}

impl fmt::Display for ScriptError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, message } => {
                write!(formatter, "could not access {}: {message}", path.display())
            }
            Self::Unreadable { path, message } => {
                write!(formatter, "could not read {}: {message}", path.display())
            }
            Self::UnsupportedVersion {
                path,
                version,
                supported,
            } => write!(
                formatter,
                "{} uses scripts version {version}, but this build supports {supported}",
                path.display()
            ),
            Self::Invalid { path, message } => {
                write!(
                    formatter,
                    "invalid scripts in {}: {message}",
                    path.display()
                )
            }
            Self::InvalidInput(message) | Self::NotFound(message) | Self::Conflict(message) => {
                formatter.write_str(message)
            }
        }
    }
}

impl std::error::Error for ScriptError {}

/// The script stores for one profile. Global scripts live in
/// `<profile>/scripts.json`; folder scripts live in
/// `<canonical folder>/.akerflux/scripts.json`.
#[derive(Clone, Debug)]
pub struct ScriptStore {
    profile: PathBuf,
}

impl ScriptStore {
    #[must_use]
    pub fn new(profile: impl Into<PathBuf>) -> Self {
        Self {
            profile: profile.into(),
        }
    }

    #[must_use]
    pub fn profile(&self) -> &Path {
        &self.profile
    }

    #[must_use]
    pub fn global_path(&self) -> PathBuf {
        self.profile.join(GLOBAL_SCRIPTS_FILE)
    }

    #[must_use]
    pub fn folder_path(folder: &Path) -> PathBuf {
        folder
            .join(WORKSPACE_SCRIPTS_DIR)
            .join(WORKSPACE_SCRIPTS_FILE)
    }

    fn scope_path(&self, scope: &ScriptScope) -> PathBuf {
        match scope {
            ScriptScope::Global => self.global_path(),
            ScriptScope::Folder(folder) => Self::folder_path(folder),
        }
    }

    fn read_scope(&self, scope: &ScriptScope) -> Result<Vec<Script>, ScriptError> {
        check_folder_store(scope)?;
        let path = self.scope_path(scope);
        read_script_file(&path)
    }

    fn write_scope(&self, scope: &ScriptScope, scripts: &[Script]) -> Result<(), ScriptError> {
        check_folder_store(scope)?;
        let path = self.scope_path(scope);
        validate_scripts(&path, scripts)?;
        if let ScriptScope::Folder(folder) = scope
            && !scripts.is_empty()
        {
            let mut folders = self.script_folders()?;
            if folders.insert(folder.clone()) {
                write_json_atomic(&self.profile.join(SCRIPT_FOLDERS_FILE), &folders)?;
            }
        }
        write_json_atomic(
            &path,
            &ScriptFile {
                version: SCRIPTS_VERSION,
                scripts: scripts.to_vec(),
            },
        )
    }

    fn script_folders(&self) -> Result<std::collections::BTreeSet<PathBuf>, ScriptError> {
        let path = self.profile.join(SCRIPT_FOLDERS_FILE);
        match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| ScriptError::Unreadable {
                path,
                message: error.to_string(),
            }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Default::default()),
            Err(error) => Err(ScriptError::Io {
                path,
                message: error.to_string(),
            }),
        }
    }

    /// Management includes registered folders and all currently known workspaces.
    /// Each intact scope remains available when another file cannot be read.
    pub(crate) fn managed_scripts(
        &self,
        workspaces: impl Iterator<Item = PathBuf>,
    ) -> (Vec<ScopedScript>, Option<ScriptError>) {
        let (mut folders, mut error) = match self.script_folders() {
            Ok(folders) => (folders, None),
            Err(error) => (Default::default(), Some(error)),
        };
        folders.extend(workspaces);
        let folders: std::collections::BTreeSet<_> = folders
            .into_iter()
            .filter_map(|folder| canonical_folder(&folder).ok())
            .collect();
        let mut entries = Vec::new();
        for scope in
            std::iter::once(ScriptScope::Global).chain(folders.into_iter().map(ScriptScope::Folder))
        {
            match self.read_scope(&scope) {
                Ok(scripts) => entries.extend(scripts.into_iter().map(|script| ScopedScript {
                    script,
                    scope: scope.clone(),
                })),
                Err(scope_error) => {
                    error.get_or_insert(scope_error);
                }
            }
        }
        (entries, error)
    }

    /// Lists global scripts followed by the scripts for one exact canonical
    /// folder. A missing file is an empty store.
    pub fn list(&self, folder: Option<&Path>) -> Result<Vec<ScopedScript>, ScriptError> {
        let canonical = folder.map(canonical_folder).transpose()?;
        let mut entries = self
            .read_scope(&ScriptScope::Global)?
            .into_iter()
            .map(|script| ScopedScript {
                script,
                scope: ScriptScope::Global,
            })
            .collect::<Vec<_>>();
        if let Some(folder) = canonical {
            let scope = ScriptScope::Folder(folder);
            entries.extend(
                self.read_scope(&scope)?
                    .into_iter()
                    .map(|script| ScopedScript {
                        script,
                        scope: scope.clone(),
                    }),
            );
        }
        Ok(entries)
    }

    /// Lists the scripts that apply to a workspace: global scripts plus the
    /// scripts stored in that exact canonical folder.
    pub fn applicable(&self, workspace: &Path) -> Result<Vec<ScopedScript>, ScriptError> {
        self.list(Some(workspace))
    }

    pub fn get(&self, scope: &ScriptScope, name: &str) -> Result<ScopedScript, ScriptError> {
        let scope = canonical_scope(scope)?;
        let scripts = self.read_scope(&scope)?;
        let name = normalize_lookup_name(name)?;
        scripts
            .into_iter()
            .find(|script| same_name(&script.name, &name))
            .map(|script| ScopedScript { script, scope })
            .ok_or_else(|| ScriptError::NotFound(format!("script “{name}” does not exist")))
    }

    /// Finds a script by case-insensitive name across the requested scopes.
    /// When a folder is given, both that exact folder store and the global
    /// store are considered; two matches are ambiguous instead of silently
    /// shadowing one another.
    pub fn resolve(&self, name: &str, folder: Option<&Path>) -> Result<ScopedScript, ScriptError> {
        let name = normalize_lookup_name(name)?;
        let canonical = folder.map(canonical_folder).transpose()?;
        let mut matches = Vec::new();
        if let Some(script) = self
            .read_scope(&ScriptScope::Global)?
            .into_iter()
            .find(|script| same_name(&script.name, &name))
        {
            matches.push(ScopedScript {
                script,
                scope: ScriptScope::Global,
            });
        }
        if let Some(folder) = canonical {
            let scope = ScriptScope::Folder(folder);
            if let Some(script) = self
                .read_scope(&scope)?
                .into_iter()
                .find(|script| same_name(&script.name, &name))
            {
                matches.push(ScopedScript { script, scope });
            }
        }
        match matches.len() {
            0 => Err(ScriptError::NotFound(format!(
                "script “{name}” does not exist"
            ))),
            1 => Ok(matches.remove(0)),
            _ => Err(ScriptError::Conflict(format!(
                "script “{name}” exists in both global and folder scope; choose a scope"
            ))),
        }
    }

    pub fn add(
        &self,
        scope: &ScriptScope,
        name: &str,
        description: &str,
        command: &str,
    ) -> Result<ScopedScript, ScriptError> {
        let scope = canonical_scope(scope)?;
        let name = validate_name(name)?;
        validate_command(command)?;
        let mut scripts = self.read_scope(&scope)?;
        if scripts.iter().any(|script| same_name(&script.name, &name)) {
            return Err(duplicate_error(&scope, &name));
        }
        let script = Script {
            name,
            description: description.to_owned(),
            command: command.to_owned(),
        };
        scripts.push(script.clone());
        self.write_scope(&scope, &scripts)?;
        Ok(ScopedScript { script, scope })
    }

    pub fn edit(
        &self,
        scope: &ScriptScope,
        name: &str,
        update: ScriptUpdate,
    ) -> Result<ScopedScript, ScriptError> {
        let source_scope = canonical_scope(scope)?;
        let lookup = normalize_lookup_name(name)?;
        let mut source = self.read_scope(&source_scope)?;
        let index = source
            .iter()
            .position(|script| same_name(&script.name, &lookup))
            .ok_or_else(|| ScriptError::NotFound(format!("script “{lookup}” does not exist")))?;
        let destination_scope = match update.new_scope {
            Some(scope) => canonical_scope(&scope)?,
            None => source_scope.clone(),
        };
        let new_name = match update.new_name {
            Some(name) => validate_name(&name)?,
            None => source[index].name.clone(),
        };
        let command = match update.command {
            Some(command) => {
                validate_command(&command)?;
                command
            }
            None => source[index].command.clone(),
        };
        let description = update
            .description
            .unwrap_or_else(|| source[index].description.clone());
        let updated = Script {
            name: new_name,
            description,
            command,
        };
        validate_name(&updated.name)?;
        validate_command(&updated.command)?;

        if destination_scope == source_scope {
            if source
                .iter()
                .enumerate()
                .any(|(i, script)| i != index && same_name(&script.name, &updated.name))
            {
                return Err(duplicate_error(&source_scope, &updated.name));
            }
            source[index] = updated.clone();
            self.write_scope(&source_scope, &source)?;
            return Ok(ScopedScript {
                script: updated,
                scope: source_scope,
            });
        }

        let mut destination = self.read_scope(&destination_scope)?;
        if destination
            .iter()
            .any(|script| same_name(&script.name, &updated.name))
        {
            return Err(duplicate_error(&destination_scope, &updated.name));
        }
        let original_destination = destination.clone();
        destination.push(updated.clone());
        self.write_scope(&destination_scope, &destination)?;
        let removed = source.remove(index);
        if let Err(error) = self.write_scope(&source_scope, &source) {
            let _ = self.write_scope(&destination_scope, &original_destination);
            let _ = removed;
            return Err(error);
        }
        Ok(ScopedScript {
            script: updated,
            scope: destination_scope,
        })
    }

    pub fn remove(&self, scope: &ScriptScope, name: &str) -> Result<ScopedScript, ScriptError> {
        let scope = canonical_scope(scope)?;
        let lookup = normalize_lookup_name(name)?;
        let mut scripts = self.read_scope(&scope)?;
        let index = scripts
            .iter()
            .position(|script| same_name(&script.name, &lookup))
            .ok_or_else(|| ScriptError::NotFound(format!("script “{lookup}” does not exist")))?;
        let removed = scripts.remove(index);
        self.write_scope(&scope, &scripts)?;
        Ok(ScopedScript {
            script: removed,
            scope,
        })
    }
}

/// Case-insensitive filter for the Run popup. Matches name and description.
#[must_use]
pub fn matches_filter(script: &Script, query: &str) -> bool {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return true;
    }
    script.name.to_lowercase().contains(&query)
        || script.description.to_lowercase().contains(&query)
}

#[must_use]
pub fn filter_scripts(entries: &[ScopedScript], query: &str) -> Vec<ScopedScript> {
    entries
        .iter()
        .filter(|entry| matches_filter(&entry.script, query))
        .cloned()
        .collect()
}

/// An exact folder scope. Folder stores only exist for canonical directories.
pub fn canonical_folder(path: &Path) -> Result<PathBuf, ScriptError> {
    if !path.is_absolute() {
        return Err(ScriptError::InvalidInput(
            "folder scope requires an absolute canonical path".into(),
        ));
    }
    let canonical = fs::canonicalize(path).map_err(|error| {
        ScriptError::InvalidInput(format!(
            "folder scope does not exist: {}: {error}",
            path.display()
        ))
    })?;
    if !canonical.is_dir() {
        return Err(ScriptError::InvalidInput(format!(
            "folder scope is not a directory: {}",
            path.display()
        )));
    }
    if canonical != path {
        return Err(ScriptError::InvalidInput(format!(
            "folder scope must use its canonical path {}",
            canonical.display()
        )));
    }
    Ok(canonical)
}

fn canonical_scope(scope: &ScriptScope) -> Result<ScriptScope, ScriptError> {
    match scope {
        ScriptScope::Global => Ok(ScriptScope::Global),
        ScriptScope::Folder(folder) => canonical_folder(folder).map(ScriptScope::Folder),
    }
}

pub fn validate_name(name: &str) -> Result<String, ScriptError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(ScriptError::InvalidInput(
            "script name must not be empty".into(),
        ));
    }
    if trimmed.chars().any(|character| character.is_control()) {
        return Err(ScriptError::InvalidInput(
            "script name must be one line of text".into(),
        ));
    }
    Ok(trimmed.to_owned())
}

pub fn validate_command(command: &str) -> Result<(), ScriptError> {
    if command.trim().is_empty() {
        return Err(ScriptError::InvalidInput(
            "script command must not be empty".into(),
        ));
    }
    Ok(())
}

fn same_name(left: &str, right: &str) -> bool {
    left.to_lowercase() == right.to_lowercase()
}

fn normalize_lookup_name(name: &str) -> Result<String, ScriptError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(ScriptError::InvalidInput(
            "script name must not be empty".into(),
        ));
    }
    Ok(trimmed.to_owned())
}

fn duplicate_error(scope: &ScriptScope, name: &str) -> ScriptError {
    match scope {
        ScriptScope::Global => ScriptError::Conflict(format!(
            "a script named “{name}” already exists in global scripts"
        )),
        ScriptScope::Folder(_) => ScriptError::Conflict(format!(
            "a script named “{name}” already exists in this folder"
        )),
    }
}

fn validate_scripts(path: &Path, scripts: &[Script]) -> Result<(), ScriptError> {
    let mut names = HashSet::new();
    for script in scripts {
        let name = validate_name(&script.name).map_err(|error| ScriptError::Invalid {
            path: path.to_path_buf(),
            message: error.to_string(),
        })?;
        if name != script.name {
            return Err(ScriptError::Invalid {
                path: path.to_path_buf(),
                message: format!("script name {:?} has surrounding whitespace", script.name),
            });
        }
        validate_command(&script.command).map_err(|error| ScriptError::Invalid {
            path: path.to_path_buf(),
            message: format!("script “{}”: {error}", script.name),
        })?;
        if !names.insert(script.name.to_lowercase()) {
            return Err(ScriptError::Invalid {
                path: path.to_path_buf(),
                message: format!(
                    "duplicate script name “{}” (names are case-insensitive)",
                    script.name
                ),
            });
        }
    }
    Ok(())
}

fn read_script_file(path: &Path) -> Result<Vec<Script>, ScriptError> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(ScriptError::Io {
                path: path.to_path_buf(),
                message: error.to_string(),
            });
        }
    };
    let value: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|error| ScriptError::Unreadable {
            path: path.to_path_buf(),
            message: error.to_string(),
        })?;
    let version = value
        .get("version")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| ScriptError::Unreadable {
            path: path.to_path_buf(),
            message: "missing or invalid version".into(),
        })?;
    if version != u64::from(SCRIPTS_VERSION) {
        return Err(ScriptError::UnsupportedVersion {
            path: path.to_path_buf(),
            version,
            supported: SCRIPTS_VERSION,
        });
    }
    let file: ScriptFile = serde_json::from_value(value).map_err(|error| ScriptError::Invalid {
        path: path.to_path_buf(),
        message: error.to_string(),
    })?;
    validate_scripts(path, &file.scripts)?;
    Ok(file.scripts)
}

fn check_folder_store(scope: &ScriptScope) -> Result<(), ScriptError> {
    let ScriptScope::Folder(folder) = scope else {
        return Ok(());
    };
    for path in [
        folder.join(WORKSPACE_SCRIPTS_DIR),
        ScriptStore::folder_path(folder),
    ] {
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_symlink() => {
                return Err(ScriptError::Invalid {
                    path,
                    message: "the scripts store must stay inside the workspace".into(),
                });
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(ScriptError::Io {
                    path,
                    message: error.to_string(),
                });
            }
        }
    }
    Ok(())
}

fn write_json_atomic(path: &Path, value: &impl Serialize) -> Result<(), ScriptError> {
    let Some(directory) = path.parent() else {
        return Err(ScriptError::Io {
            path: path.to_path_buf(),
            message: "scripts path has no parent directory".into(),
        });
    };
    fs::create_dir_all(directory).map_err(|error| ScriptError::Io {
        path: path.to_path_buf(),
        message: error.to_string(),
    })?;
    let mut temporary =
        tempfile::NamedTempFile::new_in(directory).map_err(|error| ScriptError::Io {
            path: path.to_path_buf(),
            message: error.to_string(),
        })?;
    serde_json::to_writer_pretty(&mut temporary, value).map_err(|error| ScriptError::Io {
        path: path.to_path_buf(),
        message: error.to_string(),
    })?;
    temporary
        .write_all(b"\n")
        .map_err(|error| ScriptError::Io {
            path: path.to_path_buf(),
            message: error.to_string(),
        })?;
    temporary
        .as_file()
        .sync_all()
        .map_err(|error| ScriptError::Io {
            path: path.to_path_buf(),
            message: error.to_string(),
        })?;
    temporary.persist(path).map_err(|error| ScriptError::Io {
        path: path.to_path_buf(),
        message: error.error.to_string(),
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    if let Ok(file) = fs::File::open(directory) {
        let _ = file.sync_all();
    }
    Ok(())
}

/// Why a script could not be handed to the desktop terminal. No fallback
/// shell is started for an API call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerminalRunError {
    NoWorkspace,
    Unavailable,
    Exited,
}

impl TerminalRunError {
    #[must_use]
    pub fn message(self) -> &'static str {
        match self {
            Self::NoWorkspace => "No active thread or workspace. Open a chat to run a script.",
            Self::Unavailable => "Terminal unavailable. Check the terminal tab and try again.",
            Self::Exited => "Shell exited. Start the terminal and run the script again.",
        }
    }
}

impl fmt::Display for TerminalRunError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for TerminalRunError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registered_folders_keep_independent_script_stores() {
        let scratch = tempfile::tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).join(".tmp"))
            .expect("temporary script store");
        let first = scratch.path().join("first");
        let second = scratch.path().join("second");
        fs::create_dir(&first).unwrap();
        fs::create_dir(&second).unwrap();
        let profile = scratch.path().join("profile");
        let store = ScriptStore::new(&profile);
        store
            .add(
                &ScriptScope::Global,
                "Build",
                "Compile",
                "printf 'global\\n'",
            )
            .unwrap();
        store
            .add(
                &ScriptScope::Folder(first.clone()),
                "First",
                "Check tests",
                "printf 'first\\n'",
            )
            .unwrap();
        store
            .add(
                &ScriptScope::Folder(second.clone()),
                "Second",
                "Check docs",
                "printf 'second\\n'",
            )
            .unwrap();
        assert!(
            store
                .add(&ScriptScope::Global, "build", "Duplicate", "true")
                .unwrap_err()
                .is_conflict()
        );

        let reopened = ScriptStore::new(profile);
        let (managed, error) = reopened.managed_scripts(std::iter::empty());
        assert!(error.is_none());
        assert_eq!(managed.len(), 3);
        assert_eq!(
            filter_scripts(&reopened.applicable(&first).unwrap(), "TESTS").len(),
            1
        );
        assert!(
            reopened
                .applicable(&first)
                .unwrap()
                .iter()
                .all(|entry| entry.script.name != "Second")
        );

        fs::write(ScriptStore::folder_path(&first), b"invalid json").unwrap();
        let (managed, error) = reopened.managed_scripts(std::iter::empty());
        assert!(error.is_some());
        assert_eq!(
            managed
                .iter()
                .map(|entry| entry.script.name.as_str())
                .collect::<Vec<_>>(),
            ["Build", "Second"]
        );
    }
}
