//! Discovery of newer published releases for the managed packages.
//!
//! The pinned catalog stays the template: a newer release supplies the version,
//! URLs and publisher digests for the same asset names, so every platform the
//! catalog supports resolves the same way. Only metadata is requested here.

use super::catalog::{Artifact, Target, entry};
use crate::agents::AgentId;
use serde_json::Value;
use std::collections::BTreeSet;
use std::io::Read;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// How often a running app looks for new releases.
pub const CHECK_INTERVAL: Duration = Duration::from_secs(2 * 60 * 60);
/// The shortest gap between checks requested by opening Settings.
pub const MANUAL_INTERVAL: Duration = Duration::from_secs(60);

const TIMEOUT: Duration = Duration::from_secs(20);
const MAX_METADATA_BYTES: u64 = 8 * 1024 * 1024;
const NPM: &str = "https://registry.npmjs.org";

/// Returns the JSON document published at a metadata URL.
pub type FetchJson = Arc<dyn Fn(&str) -> Result<Value, String> + Send + Sync>;

#[derive(Clone, Debug)]
pub struct Release {
    pub agent: AgentId,
    pub version: String,
    pub artifacts: Vec<Artifact>,
}

#[must_use]
pub fn http_fetch() -> FetchJson {
    Arc::new(|url| {
        let response = ureq::AgentBuilder::new()
            .timeout(TIMEOUT)
            .user_agent("akerflux")
            .build()
            .get(url)
            .call()
            .map_err(|error| format!("could not read {url}: {error}"))?;
        let mut text = String::new();
        response
            .into_reader()
            .take(MAX_METADATA_BYTES)
            .read_to_string(&mut text)
            .map_err(|error| format!("could not read {url}: {error}"))?;
        serde_json::from_str(&text).map_err(|error| format!("unreadable reply from {url}: {error}"))
    })
}

#[must_use]
pub fn is_newer(latest: &str, installed: &str) -> bool {
    match (
        semver::Version::parse(latest),
        semver::Version::parse(installed),
    ) {
        (Ok(latest), Ok(installed)) => latest > installed,
        _ => false,
    }
}

#[must_use]
pub fn is_major(latest: &str, installed: &str) -> bool {
    match (
        semver::Version::parse(latest),
        semver::Version::parse(installed),
    ) {
        (Ok(latest), Ok(installed)) => latest.major > installed.major,
        _ => false,
    }
}

/// The newest published release for `agent` on `target`.
pub fn latest(agent: AgentId, target: Target, fetch: &FetchJson) -> Result<Release, String> {
    let pinned = entry(agent).artifacts(target).ok_or_else(|| {
        format!(
            "{} has no managed package for {target}.",
            agent.display_name()
        )
    })?;
    match agent {
        AgentId::ClaudeCode => github(agent, "agentclientprotocol/claude-agent-acp", pinned, fetch),
        AgentId::OpenCode => github(agent, "anomalyco/opencode", pinned, fetch),
        AgentId::Codex => codex(pinned, fetch),
        AgentId::Connector { .. } => Err("Connectors use the package of their template.".into()),
    }
}

fn github(
    agent: AgentId,
    repository: &str,
    pinned: &[Artifact],
    fetch: &FetchJson,
) -> Result<Release, String> {
    let release = fetch(&format!(
        "https://api.github.com/repos/{repository}/releases/latest"
    ))?;
    let tag = text(&release, "tag_name")?;
    let version = checked_version(tag.strip_prefix('v').unwrap_or(tag))?;
    let assets = release["assets"]
        .as_array()
        .ok_or("the release lists no files")?;
    let prefix = format!("https://github.com/{repository}/releases/download/");
    let artifacts = pinned
        .iter()
        .map(|template| {
            let asset = assets
                .iter()
                .find(|asset| asset["name"] == template.name)
                .ok_or_else(|| format!("release {version} has no {}", template.name))?;
            let url = text(asset, "browser_download_url")?;
            let digest = text(asset, "digest")?;
            if !url.starts_with(&prefix) || !digest.starts_with("sha256:") {
                return Err(format!(
                    "release {version} publishes no verifiable {}",
                    template.name
                ));
            }
            Ok(Artifact {
                url: intern(url),
                digest: intern(digest),
                ..*template
            })
        })
        .collect::<Result<_, String>>()?;
    Ok(Release {
        agent,
        version,
        artifacts,
    })
}

/// Codex ACP ships on npm next to the Codex CLI it requires. The Node.js
/// runtime stays the pinned one.
fn codex(pinned: &[Artifact], fetch: &FetchJson) -> Result<Release, String> {
    let [runtime, adapter, cli, native] = pinned else {
        return Err("unexpected Codex package layout".into());
    };
    let adapter_meta = fetch(&format!("{NPM}/@agentclientprotocol/codex-acp/latest"))?;
    let version = checked_version(text(&adapter_meta, "version")?)?;
    let range = text(&adapter_meta["dependencies"], "@openai/codex")?;
    // The lowest version of the declared range is the one the adapter was built
    // against.
    let cli_version = checked_version(range.trim_start_matches(['^', '~', '=']))?;
    let platform = native
        .destination
        .strip_prefix("node_modules/@openai/codex-")
        .ok_or("unexpected Codex platform package")?;
    let cli_meta = fetch(&format!("{NPM}/@openai/codex/{cli_version}"))?;
    let native_meta = fetch(&format!("{NPM}/@openai/codex/{cli_version}-{platform}"))?;
    Ok(Release {
        agent: AgentId::Codex,
        version,
        artifacts: vec![
            *runtime,
            npm_artifact(adapter, &adapter_meta)?,
            npm_artifact(cli, &cli_meta)?,
            npm_artifact(native, &native_meta)?,
        ],
    })
}

fn npm_artifact(template: &Artifact, meta: &Value) -> Result<Artifact, String> {
    let url = text(&meta["dist"], "tarball")?;
    let digest = text(&meta["dist"], "integrity")?;
    if !url.starts_with(&format!("{NPM}/")) || !digest.starts_with("sha512-") {
        return Err("the npm registry reports no verifiable package".into());
    }
    let name = url.rsplit('/').next().unwrap_or(template.name);
    Ok(Artifact {
        name: intern(name),
        url: intern(url),
        digest: intern(digest),
        ..*template
    })
}

fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str, String> {
    value[key]
        .as_str()
        .ok_or_else(|| format!("the release metadata has no {key}"))
}

/// Versions become directory names, so only plain semantic versions pass.
fn checked_version(value: &str) -> Result<String, String> {
    semver::Version::parse(value)
        .map(|_| value.to_owned())
        .map_err(|error| format!("unsupported release version {value:?}: {error}"))
}

/// Catalog artifacts borrow for the process lifetime. Each distinct release
/// string is kept once, however often the check repeats.
fn intern(value: &str) -> &'static str {
    static STRINGS: OnceLock<Mutex<BTreeSet<&'static str>>> = OnceLock::new();
    let mut strings = STRINGS
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(known) = strings.get(value) {
        return known;
    }
    let leaked: &'static str = Box::leak(value.to_owned().into_boxed_str());
    strings.insert(leaked);
    leaked
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Publishes every asset name the catalog knows, as the real releases do.
    fn published() -> FetchJson {
        Arc::new(|url| {
            if let Some(path) = url.strip_prefix("https://api.github.com/repos/") {
                let repository = path.trim_end_matches("/releases/latest").to_owned();
                let agent = if repository.ends_with("opencode") {
                    AgentId::OpenCode
                } else {
                    AgentId::ClaudeCode
                };
                let assets = Target::ALL
                    .iter()
                    .filter_map(|target| entry(agent).artifacts(*target))
                    .map(|artifacts| {
                        let name = artifacts[0].name;
                        json!({
                            "name": name,
                            "browser_download_url": format!("https://github.com/{repository}/releases/download/v9.0.0/{name}"),
                            "digest": "sha256:00",
                        })
                    })
                    .collect::<Vec<_>>();
                return Ok(json!({ "tag_name": "v9.0.0", "assets": assets }));
            }
            let name = url.rsplit('/').next().unwrap_or_default();
            Ok(json!({
                "version": "9.0.0",
                "dependencies": { "@openai/codex": "^0.200.0" },
                "dist": { "tarball": format!("{NPM}/pkg/-/{name}.tgz"), "integrity": "sha512-AA==" },
            }))
        })
    }

    #[test]
    fn every_catalog_platform_resolves_a_new_release() {
        let fetch = published();
        for agent in [AgentId::ClaudeCode, AgentId::Codex, AgentId::OpenCode] {
            for target in Target::ALL {
                let Some(pinned) = entry(agent).artifacts(target) else {
                    assert!(latest(agent, target, &fetch).is_err());
                    continue;
                };
                let release = latest(agent, target, &fetch).expect("release");
                assert_eq!(release.version, "9.0.0");
                assert_eq!(release.artifacts.len(), pinned.len());
                for (new, old) in release.artifacts.iter().zip(pinned) {
                    assert_eq!(new.destination, old.destination);
                    assert_eq!(new.format, old.format);
                }
            }
        }
    }

    #[test]
    fn unverifiable_or_unsafe_releases_are_refused() {
        let target = Target::parse("linux-x64").expect("target");
        for release in [
            json!({ "tag_name": "v../../x", "assets": [] }),
            json!({ "tag_name": "v9.0.0", "assets": [] }),
            json!({ "tag_name": "v9.0.0", "assets": [{
                "name": "claude-agent-acp-linux-x64.tar.gz",
                "browser_download_url": "https://example.invalid/a.tar.gz",
                "digest": "sha256:00",
            }] }),
        ] {
            let fetch: FetchJson = Arc::new(move |_| Ok(release.clone()));
            assert!(latest(AgentId::ClaudeCode, target, &fetch).is_err());
        }
    }

    #[test]
    #[ignore = "queries published registries and release asset metadata"]
    fn live_releases_resolve_on_every_platform() {
        let fetch = http_fetch();
        for agent in [AgentId::ClaudeCode, AgentId::Codex, AgentId::OpenCode] {
            for target in Target::ALL {
                if entry(agent).artifacts(target).is_some() {
                    let release = latest(agent, target, &fetch).expect("live release");
                    println!("{} {target}: {}", agent.display_name(), release.version);
                }
            }
        }
    }

    #[test]
    fn versions_compare_semantically() {
        assert!(is_newer("0.119.2", "0.113.0"));
        assert!(!is_newer("0.113.0", "0.113.0"));
        assert!(!is_newer("0.9.0", "0.113.0"));
        assert!(is_major("2.6.7", "1.19.6"));
        assert!(!is_major("2.17.0", "2.12.1"));
    }
}
