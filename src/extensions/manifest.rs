//! Versioned plugin manifests and their validation rules.
//!
//! A manifest is declarative: the host validates every contribution and
//! capability before a package becomes visible. Runtime registration may not
//! exceed what the manifest declared.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

pub const MANIFEST_FILE: &str = "akerflux-plugin.json";
pub const MANIFEST_VERSION: u32 = 1;
pub const PLUGIN_PROTOCOL_VERSION: u32 = 1;
pub const HOST_API_VERSION: &str = "1.0.0";
pub const MAX_MANIFEST_BYTES: u64 = 256 * 1024;
pub const DEFAULT_API_RANGE: &str = ">=1.0.0, <2.0.0";

pub const CAP_EVENTS: &str = "events.subscribe";
pub const CAP_HOOKS: &str = "hooks.pre_action";
pub const CAP_COMMANDS: &str = "commands.register";
pub const CAP_QUERIES: &str = "queries.register";
pub const CAP_UPDATES: &str = "updates.register";
pub const CAP_TOOLS: &str = "tools.export";
pub const CAP_UI: &str = "ui.surface";
pub const CAP_ASSETS: &str = "assets.read";

const CAPABILITIES: &[&str] = &[
    CAP_EVENTS,
    CAP_HOOKS,
    CAP_COMMANDS,
    CAP_QUERIES,
    CAP_UPDATES,
    CAP_TOOLS,
    CAP_UI,
    CAP_ASSETS,
];
const SCOPED_CAPABILITIES: &[&str] = &[CAP_EVENTS, CAP_HOOKS, CAP_UI];
const PLATFORM_OS: &[&str] = &["linux", "macos", "windows"];
const PLATFORM_ARCH: &[&str] = &["x86_64", "aarch64", "x86", "arm"];

/// One parsed manifest. Unknown fields are rejected so a newer schema cannot
/// silently change meaning.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub manifest_version: u32,
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub version: String,
    #[serde(default)]
    pub api: ApiRequirement,
    pub entry: Entry,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub assets: Vec<String>,
    #[serde(default)]
    pub settings: Vec<SettingSpec>,
    #[serde(default)]
    pub commands: Vec<Contribution>,
    #[serde(default)]
    pub queries: Vec<Contribution>,
    #[serde(default)]
    pub updates: Vec<Contribution>,
    #[serde(default)]
    pub tools: Vec<Contribution>,
    #[serde(default)]
    pub hooks: Vec<HookSpec>,
    #[serde(default)]
    pub subscriptions: Vec<SubscriptionSpec>,
    #[serde(default, rename = "ui")]
    pub surfaces: Vec<SurfaceSpec>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApiRequirement {
    pub range: String,
}

impl Default for ApiRequirement {
    fn default() -> Self {
        Self {
            range: DEFAULT_API_RANGE.to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub platforms: BTreeMap<String, PlatformEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlatformEntry {
    pub command: String,
    #[serde(default)]
    pub args: Option<Vec<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedEntry {
    pub command: PathBuf,
    pub args: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingSpec {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub description: String,
    #[serde(rename = "type")]
    pub kind: SettingKind,
    #[serde(default)]
    pub default: Option<Value>,
    #[serde(default)]
    pub choices: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SettingKind {
    String,
    Integer,
    Boolean,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Contribution {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContributionKind {
    Command,
    Query,
    Update,
    Tool,
}

impl ContributionKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Command => "command",
            Self::Query => "query",
            Self::Update => "update",
            Self::Tool => "tool",
        }
    }

    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "command" => Some(Self::Command),
            "query" => Some(Self::Query),
            "update" => Some(Self::Update),
            "tool" => Some(Self::Tool),
            _ => None,
        }
    }

    #[must_use]
    pub const fn method(self) -> &'static str {
        self.as_str()
    }

    #[must_use]
    pub const fn capability(self) -> &'static str {
        match self {
            Self::Command => CAP_COMMANDS,
            Self::Query => CAP_QUERIES,
            Self::Update => CAP_UPDATES,
            Self::Tool => CAP_TOOLS,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HookSpec {
    pub id: String,
    /// Reserved for future hook kinds; version 1 supports `pre_action`.
    pub event: String,
    /// Glob over stable application action IDs, for example `threads.send`.
    pub action: String,
    #[serde(default = "default_hook_timeout")]
    pub timeout_ms: u64,
}

fn default_hook_timeout() -> u64 {
    250
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubscriptionSpec {
    pub id: String,
    /// Event-name globs such as `action.post` or `app.*`.
    pub events: Vec<String>,
    #[serde(default = "default_filter")]
    pub actions: Vec<String>,
    #[serde(default = "default_filter")]
    pub scopes: Vec<String>,
}

fn default_filter() -> Vec<String> {
    vec!["*".to_owned()]
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SurfaceSpec {
    pub id: String,
    /// One of `panel`, `command`, `settings` or `url`.
    pub kind: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub url: Option<String>,
}

/// A capability with an optional scope pattern. Scopes make grants narrower
/// than the whole capability namespace.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Capability {
    pub name: String,
    pub scope: String,
}

impl Capability {
    pub fn parse(value: &str) -> Result<Self, String> {
        let (name, scope) = value.split_once(':').unwrap_or((value, "*"));
        if !CAPABILITIES.contains(&name) {
            return Err(format!("unknown capability {name}"));
        }
        if scope.trim().is_empty() {
            return Err(format!("capability {name} has an empty scope"));
        }
        if !SCOPED_CAPABILITIES.contains(&name) && scope != "*" {
            return Err(format!("capability {name} does not accept a scope"));
        }
        validate_glob(scope).map_err(|error| format!("capability {name}: {error}"))?;
        Ok(Self {
            name: name.to_owned(),
            scope: scope.to_owned(),
        })
    }

    #[must_use]
    pub fn allows(&self, name: &str, value: &str) -> bool {
        self.name == name && glob_covers(&self.scope, value)
    }
}

impl std::fmt::Display for Capability {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.scope == "*" {
            formatter.write_str(&self.name)
        } else {
            write!(formatter, "{}:{}", self.name, self.scope)
        }
    }
}

#[must_use]
pub fn glob_matches(pattern: &str, value: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    if let Some(prefix) = pattern.strip_suffix('*') {
        return value.starts_with(prefix);
    }
    pattern == value
}

/// A scope covers a value when it is `*`, an exact match, or a prefix wildcard
/// that contains the value.
#[must_use]
pub fn glob_covers(scope: &str, value: &str) -> bool {
    glob_matches(scope, value)
}

fn validate_glob(pattern: &str) -> Result<(), String> {
    if pattern.is_empty() {
        return Err("scope must not be empty".into());
    }
    if pattern.chars().any(|character| character.is_whitespace()) {
        return Err("scope must not contain whitespace".into());
    }
    if let Some(index) = pattern.find('*')
        && index + 1 != pattern.len()
    {
        return Err("scope may only use a trailing '*' wildcard".into());
    }
    Ok(())
}

impl Manifest {
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() as u64 > MAX_MANIFEST_BYTES {
            return Err(format!(
                "manifest exceeds the {MAX_MANIFEST_BYTES} byte limit"
            ));
        }
        let manifest: Self = serde_json::from_slice(bytes)
            .map_err(|error| format!("invalid plugin manifest: {error}"))?;
        manifest.validate_declaration()?;
        Ok(manifest)
    }

    pub fn load(package_dir: &Path) -> Result<Self, String> {
        let path = package_dir.join(MANIFEST_FILE);
        let metadata = fs::symlink_metadata(&path)
            .map_err(|error| format!("could not read {}: {error}", path.display()))?;
        if !metadata.is_file() {
            return Err(format!("{} is not a regular file", path.display()));
        }
        if metadata.len() > MAX_MANIFEST_BYTES {
            return Err(format!(
                "{} exceeds the {MAX_MANIFEST_BYTES} byte limit",
                path.display()
            ));
        }
        let bytes = fs::read(&path)
            .map_err(|error| format!("could not read {}: {error}", path.display()))?;
        let manifest = Self::parse(&bytes)?;
        manifest.validate_package(package_dir)?;
        Ok(manifest)
    }

    /// Validates everything that does not require package-relative files.
    pub fn validate_declaration(&self) -> Result<(), String> {
        if self.manifest_version != MANIFEST_VERSION {
            return Err(format!(
                "manifest version {} is unsupported (expected {MANIFEST_VERSION})",
                self.manifest_version
            ));
        }
        validate_id(&self.id, "plugin id")?;
        if self.id.len() < 3 {
            return Err("plugin id must be at least 3 characters".into());
        }
        if self.name.trim().is_empty() || self.name.len() > 128 {
            return Err("plugin name must be 1..=128 characters".into());
        }
        if self.description.len() > 4096 {
            return Err("plugin description exceeds 4096 characters".into());
        }
        semver::Version::parse(&self.version)
            .map_err(|error| format!("invalid plugin version {}: {error}", self.version))?;
        let host = semver::Version::parse(HOST_API_VERSION).expect("host API version is valid");
        let range = semver::VersionReq::parse(&self.api.range)
            .map_err(|error| format!("invalid API range {}: {error}", self.api.range))?;
        if !range.matches(&host) {
            return Err(format!(
                "plugin API range {} does not accept host API {HOST_API_VERSION}",
                self.api.range
            ));
        }
        self.entry.validate_declaration()?;

        let mut capabilities = BTreeSet::new();
        for value in &self.capabilities {
            let capability = Capability::parse(value)?;
            if !capabilities.insert(capability.clone()) {
                return Err(format!("duplicate capability {value}"));
            }
        }
        let declared: Vec<Capability> = capabilities.into_iter().collect();
        let has = |name: &str| declared.iter().any(|capability| capability.name == name);
        let allows = |name: &str, value: &str| {
            declared
                .iter()
                .any(|capability| capability.allows(name, value))
        };

        let mut assets = BTreeSet::new();
        if self.assets.len() > 256 {
            return Err("a plugin may declare at most 256 assets".into());
        }
        for asset in &self.assets {
            validate_relative_path(asset, "asset")?;
            if !assets.insert(asset.clone()) {
                return Err(format!("duplicate asset {asset}"));
            }
        }
        if !self.assets.is_empty() && !has(CAP_ASSETS) {
            return Err(format!(
                "declared assets require the {CAP_ASSETS} capability"
            ));
        }

        let mut setting_ids = BTreeSet::new();
        for setting in &self.settings {
            validate_id(&setting.id, "setting id")?;
            if !setting_ids.insert(setting.id.clone()) {
                return Err(format!("duplicate setting {}", setting.id));
            }
            setting.validate()?;
        }

        let mut contribution_ids = BTreeSet::new();
        for (kind, contributions) in [
            (ContributionKind::Command, &self.commands),
            (ContributionKind::Query, &self.queries),
            (ContributionKind::Update, &self.updates),
            (ContributionKind::Tool, &self.tools),
        ] {
            if !contributions.is_empty() && !has(kind.capability()) {
                return Err(format!(
                    "declared {} contributions require the {} capability",
                    kind.as_str(),
                    kind.capability()
                ));
            }
            let mut local = BTreeSet::new();
            for contribution in contributions {
                validate_id(&contribution.id, "contribution id")?;
                if !local.insert(contribution.id.clone()) {
                    return Err(format!(
                        "duplicate {} contribution {}",
                        kind.as_str(),
                        contribution.id
                    ));
                }
                if contribution.title.trim().is_empty() || contribution.title.len() > 256 {
                    return Err(format!(
                        "{} contribution {} needs a 1..=256 character title",
                        kind.as_str(),
                        contribution.id
                    ));
                }
                let global = contribution_id(&self.id, kind, &contribution.id);
                if !contribution_ids.insert(global.clone()) {
                    return Err(format!("duplicate contribution ID {global}"));
                }
            }
        }

        let mut hook_ids = BTreeSet::new();
        if self.hooks.len() > 32 {
            return Err("a plugin may declare at most 32 hooks".into());
        }
        for hook in &self.hooks {
            validate_id(&hook.id, "hook id")?;
            if !hook_ids.insert(hook.id.clone()) {
                return Err(format!("duplicate hook {}", hook.id));
            }
            if hook.event != "pre_action" {
                return Err(format!(
                    "hook {} targets unsupported event {} (expected pre_action)",
                    hook.id, hook.event
                ));
            }
            validate_glob(&hook.action)
                .map_err(|error| format!("hook {} action: {error}", hook.id))?;
            if !(10..=2000).contains(&hook.timeout_ms) {
                return Err(format!("hook {} timeout_ms must be 10..=2000", hook.id));
            }
            if !allows(CAP_HOOKS, &hook.action) {
                return Err(format!(
                    "hook {} needs a {CAP_HOOKS} capability covering {}",
                    hook.id, hook.action
                ));
            }
        }

        let mut subscription_ids = BTreeSet::new();
        if self.subscriptions.len() > 32 {
            return Err("a plugin may declare at most 32 subscriptions".into());
        }
        for subscription in &self.subscriptions {
            validate_id(&subscription.id, "subscription id")?;
            if !subscription_ids.insert(subscription.id.clone()) {
                return Err(format!("duplicate subscription {}", subscription.id));
            }
            if subscription.events.is_empty() {
                return Err(format!(
                    "subscription {} must declare at least one event",
                    subscription.id
                ));
            }
            for event in &subscription.events {
                validate_glob(event)
                    .map_err(|error| format!("subscription {} event: {error}", subscription.id))?;
                if !allows(CAP_EVENTS, event) {
                    return Err(format!(
                        "subscription {} needs an {CAP_EVENTS} capability covering {event}",
                        subscription.id
                    ));
                }
            }
            for filter in subscription.actions.iter().chain(&subscription.scopes) {
                validate_glob(filter)
                    .map_err(|error| format!("subscription {} filter: {error}", subscription.id))?;
            }
        }

        let mut surface_ids = BTreeSet::new();
        for surface in &self.surfaces {
            validate_id(&surface.id, "surface id")?;
            if !surface_ids.insert(surface.id.clone()) {
                return Err(format!("duplicate UI surface {}", surface.id));
            }
            if !matches!(
                surface.kind.as_str(),
                "panel" | "command" | "settings" | "url"
            ) {
                return Err(format!(
                    "surface {} has unknown kind {}",
                    surface.id, surface.kind
                ));
            }
            if surface.title.trim().is_empty() || surface.title.len() > 256 {
                return Err(format!(
                    "surface {} needs a 1..=256 character title",
                    surface.id
                ));
            }
            if surface.kind == "url" {
                let url = surface.url.as_deref().unwrap_or("");
                if !(url.starts_with("https://") || url.starts_with("http://")) {
                    return Err(format!("surface {} requires an http(s) URL", surface.id));
                }
            }
            if !allows(CAP_UI, &surface.id) {
                return Err(format!(
                    "surface {} needs a {CAP_UI} capability covering {}",
                    surface.id, surface.id
                ));
            }
        }
        Ok(())
    }

    /// Validates package-relative files, the selected platform entry and asset
    /// containment. The directory is expected to be a staged, owned copy.
    pub fn validate_package(&self, package_dir: &Path) -> Result<(), String> {
        let entry = self.resolved_entry(package_dir)?;
        if !entry.command.is_file() {
            return Err(format!(
                "plugin entry {} is not a file",
                entry.command.display()
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&entry.command)
                .map_err(|error| format!("could not inspect the plugin entry: {error}"))?
                .permissions()
                .mode();
            if mode & 0o111 == 0 {
                return Err(format!(
                    "plugin entry {} is not executable",
                    entry.command.display()
                ));
            }
        }
        for asset in &self.assets {
            let path = package_dir.join(asset);
            let metadata = fs::symlink_metadata(&path)
                .map_err(|error| format!("asset {asset} is missing: {error}"))?;
            if !metadata.is_file() {
                return Err(format!("asset {asset} is not a regular file"));
            }
        }
        Ok(())
    }

    pub fn resolved_entry(&self, package_dir: &Path) -> Result<ResolvedEntry, String> {
        let (command, args) = self.entry.for_platform()?;
        if command.trim().is_empty() {
            return Err("plugin entry command must not be empty".into());
        }
        if args.len() > 64 || args.iter().any(|arg| arg.len() > 4096) {
            return Err("plugin entry arguments exceed the declared bounds".into());
        }
        if args.iter().map(String::len).sum::<usize>() > 16_384 {
            return Err("plugin entry arguments are too large".into());
        }
        let path = PathBuf::from(&command);
        let path = if path.is_absolute() {
            path
        } else {
            validate_relative_path(&command, "entry command")?;
            package_dir.join(path)
        };
        Ok(ResolvedEntry {
            command: path,
            args,
        })
    }

    #[must_use]
    pub fn capability_list(&self) -> Vec<Capability> {
        let mut capabilities: Vec<Capability> = self
            .capabilities
            .iter()
            .filter_map(|value| Capability::parse(value).ok())
            .collect();
        capabilities.sort();
        capabilities.dedup();
        capabilities
    }

    #[must_use]
    pub fn capability_strings(&self) -> Vec<String> {
        self.capability_list()
            .into_iter()
            .map(|capability| capability.to_string())
            .collect()
    }

    pub fn capability_allows(&self, name: &str, value: &str) -> bool {
        self.capability_list()
            .iter()
            .any(|capability| capability.allows(name, value))
    }

    /// Fills defaults, rejects unknown or mistyped values, and returns exactly
    /// the settings declared by this manifest.
    pub fn resolve_settings(
        &self,
        values: &BTreeMap<String, Value>,
    ) -> Result<BTreeMap<String, Value>, String> {
        let declared: BTreeSet<&str> = self
            .settings
            .iter()
            .map(|setting| setting.id.as_str())
            .collect();
        for key in values.keys() {
            if !declared.contains(key.as_str()) {
                return Err(format!("unknown setting {key}"));
            }
        }
        let mut resolved = BTreeMap::new();
        for setting in &self.settings {
            let value = values
                .get(&setting.id)
                .cloned()
                .or_else(|| setting.default.clone())
                .unwrap_or_else(|| setting.kind.empty_value());
            setting.validate_value(&value)?;
            resolved.insert(setting.id.clone(), value);
        }
        Ok(resolved)
    }

    #[must_use]
    pub fn contributions(&self) -> Vec<(ContributionKind, &Contribution)> {
        let mut all = Vec::new();
        all.extend(
            self.commands
                .iter()
                .map(|item| (ContributionKind::Command, item)),
        );
        all.extend(
            self.queries
                .iter()
                .map(|item| (ContributionKind::Query, item)),
        );
        all.extend(
            self.updates
                .iter()
                .map(|item| (ContributionKind::Update, item)),
        );
        all.extend(self.tools.iter().map(|item| (ContributionKind::Tool, item)));
        all
    }
}

impl Entry {
    fn validate_declaration(&self) -> Result<(), String> {
        if self.command.trim().is_empty() && self.platforms.is_empty() {
            return Err("plugin entry needs a command or platform entries".into());
        }
        if self.platforms.len() > 32 {
            return Err("at most 32 platform entries are supported".into());
        }
        for key in self.platforms.keys() {
            validate_platform_key(key)?;
        }
        for platform in self.platforms.values() {
            if platform.command.trim().is_empty() {
                return Err("platform entry command must not be empty".into());
            }
        }
        self.for_platform().map(|_| ())
    }

    fn for_platform(&self) -> Result<(String, Vec<String>), String> {
        if self.platforms.is_empty() {
            return Ok((self.command.clone(), self.args.clone()));
        }
        let key = platform_key();
        let Some(platform) = self.platforms.get(&key) else {
            return Err(format!("plugin has no entry for this platform ({key})"));
        };
        Ok((
            platform.command.clone(),
            platform.args.clone().unwrap_or_else(|| self.args.clone()),
        ))
    }
}

impl SettingSpec {
    fn validate(&self) -> Result<(), String> {
        if self.label.trim().is_empty() || self.label.len() > 256 {
            return Err(format!(
                "setting {} needs a 1..=256 character label",
                self.id
            ));
        }
        if self.choices.len() > 128 {
            return Err(format!("setting {} has too many choices", self.id));
        }
        let mut seen = BTreeSet::new();
        for choice in &self.choices {
            if choice.is_empty() || !seen.insert(choice) {
                return Err(format!(
                    "setting {} has an empty or duplicate choice",
                    self.id
                ));
            }
        }
        if let Some(default) = &self.default {
            self.validate_value(default)?;
        }
        Ok(())
    }

    fn validate_value(&self, value: &Value) -> Result<(), String> {
        match self.kind {
            SettingKind::String => {
                let text = value
                    .as_str()
                    .ok_or_else(|| format!("setting {} must be a string", self.id))?;
                if text.len() > 8192 {
                    return Err(format!("setting {} exceeds 8192 characters", self.id));
                }
                if !self.choices.is_empty() && !self.choices.iter().any(|choice| choice == text) {
                    return Err(format!(
                        "setting {} must be one of {}",
                        self.id,
                        self.choices.join(", ")
                    ));
                }
            }
            SettingKind::Integer => {
                if !value.is_i64() && !value.is_u64() {
                    return Err(format!("setting {} must be an integer", self.id));
                }
            }
            SettingKind::Boolean => {
                if !value.is_boolean() {
                    return Err(format!("setting {} must be a boolean", self.id));
                }
            }
        }
        Ok(())
    }
}

impl SettingKind {
    fn empty_value(self) -> Value {
        match self {
            Self::String => Value::String(String::new()),
            Self::Integer => Value::from(0),
            Self::Boolean => Value::Bool(false),
        }
    }
}

#[must_use]
pub fn contribution_id(plugin: &str, kind: ContributionKind, id: &str) -> String {
    format!("{plugin}/{}/{}", kind.as_str(), id)
}

#[must_use]
pub fn platform_key() -> String {
    let os = std::env::consts::OS;
    let arch = std::env::consts::ARCH;
    format!("{os}-{arch}")
}

fn validate_platform_key(key: &str) -> Result<(), String> {
    let Some((os, arch)) = key.split_once('-') else {
        return Err(format!("invalid platform key {key}"));
    };
    if !PLATFORM_OS.contains(&os) || !PLATFORM_ARCH.contains(&arch) {
        return Err(format!("unknown platform key {key}"));
    }
    Ok(())
}

fn validate_id(value: &str, label: &str) -> Result<(), String> {
    if value.is_empty() || value.len() > 128 {
        return Err(format!("{label} must be 1..=128 characters"));
    }
    let mut previous_separator = true;
    for character in value.chars() {
        let separator = matches!(character, '.' | '_' | '-');
        if !(character.is_ascii_lowercase() || character.is_ascii_digit() || separator) {
            return Err(format!("{label} {value} contains an invalid character"));
        }
        if separator && previous_separator {
            return Err(format!("{label} {value} has repeated separators"));
        }
        previous_separator = separator;
    }
    if previous_separator {
        return Err(format!("{label} {value} ends with a separator"));
    }
    Ok(())
}

pub fn validate_relative_path(value: &str, label: &str) -> Result<(), String> {
    if value.is_empty() {
        return Err(format!("{label} must not be empty"));
    }
    let path = Path::new(value);
    if path.is_absolute() {
        return Err(format!("{label} must be relative"));
    }
    for component in path.components() {
        match component {
            Component::Normal(_) => {}
            Component::CurDir => {}
            _ => return Err(format!("{label} {value} escapes the package")),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn base_manifest() -> Value {
        json!({
            "manifest_version": 1,
            "id": "dev.example.fixture",
            "name": "Fixture",
            "version": "1.0.0",
            "entry": { "command": "/bin/true" }
        })
    }

    #[test]
    fn minimal_manifest_accepts_host_api() {
        let manifest = Manifest::parse(base_manifest().to_string().as_bytes()).expect("manifest");
        assert_eq!(manifest.api.range, DEFAULT_API_RANGE);
    }

    #[test]
    fn rejects_newer_manifest_and_api_range() {
        let mut value = base_manifest();
        value["manifest_version"] = json!(2);
        assert!(Manifest::parse(value.to_string().as_bytes()).is_err());

        let mut value = base_manifest();
        value["api"] = json!({ "range": ">=2.0.0, <3.0.0" });
        assert!(Manifest::parse(value.to_string().as_bytes()).is_err());
    }

    #[test]
    fn rejects_contributions_without_capabilities() {
        let mut value = base_manifest();
        value["commands"] = json!([{ "id": "ping", "title": "Ping" }]);
        let error = Manifest::parse(value.to_string().as_bytes()).expect_err("caps required");
        assert!(error.contains("commands.register"), "{error}");
    }

    #[test]
    fn scoped_hook_capability_is_enforced() {
        let mut value = base_manifest();
        value["capabilities"] = json!(["hooks.pre_action:threads.*"]);
        value["hooks"] = json!([{
            "id": "guard",
            "event": "pre_action",
            "action": "threads.send"
        }]);
        assert!(Manifest::parse(value.to_string().as_bytes()).is_ok());

        value["hooks"][0]["action"] = json!("files.write");
        let error = Manifest::parse(value.to_string().as_bytes()).expect_err("scope");
        assert!(error.contains("covering files.write"), "{error}");
    }

    #[test]
    fn settings_are_typed_and_defaulted() {
        let mut value = base_manifest();
        value["settings"] = json!([
            { "id": "greeting", "label": "Greeting", "type": "string", "default": "hello" },
            { "id": "enabled", "label": "Enabled", "type": "boolean", "default": true }
        ]);
        let manifest = Manifest::parse(value.to_string().as_bytes()).expect("manifest");
        let mut values = BTreeMap::new();
        values.insert("enabled".to_owned(), json!("nope"));
        assert!(manifest.resolve_settings(&values).is_err());
        let resolved = manifest
            .resolve_settings(&BTreeMap::new())
            .expect("defaults");
        assert_eq!(resolved["greeting"], json!("hello"));
        assert_eq!(resolved["enabled"], json!(true));
    }

    #[test]
    fn rejects_path_escape_and_unknown_fields() {
        let mut value = base_manifest();
        value["assets"] = json!(["../secret"]);
        value["capabilities"] = json!(["assets.read"]);
        assert!(Manifest::parse(value.to_string().as_bytes()).is_err());

        let mut value = base_manifest();
        value["extra"] = json!(true);
        assert!(Manifest::parse(value.to_string().as_bytes()).is_err());
    }

    #[test]
    fn wildcard_matching_is_prefix_or_exact() {
        assert!(glob_matches("action.*", "action.post"));
        assert!(glob_matches("*", "anything"));
        assert!(!glob_matches("action.*", "other.post"));
        assert!(glob_covers("threads.*", "threads.send"));
    }
}
