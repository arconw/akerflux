//! Pinned managed distribution catalog.
//!
//! Every entry names a published release asset or npm registry tarball with the
//! digest the publisher reports. Platform selection is explicit: unsupported
//! combinations are reported rather than guessed.

use crate::agents::AgentId;
use serde_json::{Value, json};

pub const OPENCODE_VERSION: &str = "1.19.6";
pub const CODEX_VERSION: &str = "2.12.1";
pub const CODEX_RUNTIME_VERSION: &str = "0.172.0";
pub const CODEX_NODE_VERSION: &str = "24.11.1";
pub const CLAUDE_VERSION: &str = "0.113.0";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Os {
    Linux,
    Macos,
    Windows,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Arch {
    X64,
    Arm64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Libc {
    Gnu,
    Musl,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Target {
    pub os: Os,
    pub arch: Arch,
    pub libc: Libc,
}

impl Target {
    /// Resolves the current host only when the catalog knows its OS and
    /// architecture. Unsupported hosts are reported explicitly instead of
    /// falling back to another platform's artifact.
    #[must_use]
    pub fn current() -> Option<Self> {
        let env = if cfg!(target_env = "musl") {
            "musl"
        } else if cfg!(target_env = "msvc") {
            "msvc"
        } else {
            ""
        };
        Self::from_parts(std::env::consts::OS, std::env::consts::ARCH, env)
    }

    #[must_use]
    pub fn from_parts(os: &str, arch: &str, env: &str) -> Option<Self> {
        let os = match os {
            "linux" => Os::Linux,
            "macos" => Os::Macos,
            "windows" => Os::Windows,
            _ => return None,
        };
        let arch = match arch {
            "x86_64" => Arch::X64,
            "aarch64" => Arch::Arm64,
            _ => return None,
        };
        let libc = if os == Os::Linux && env == "musl" {
            Libc::Musl
        } else {
            Libc::Gnu
        };
        Some(Self { os, arch, libc })
    }

    #[must_use]
    pub fn key(self) -> &'static str {
        match (self.os, self.arch, self.libc) {
            (Os::Linux, Arch::X64, Libc::Gnu) => "linux-x64",
            (Os::Linux, Arch::Arm64, Libc::Gnu) => "linux-arm64",
            (Os::Linux, Arch::X64, Libc::Musl) => "linux-x64-musl",
            (Os::Linux, Arch::Arm64, Libc::Musl) => "linux-arm64-musl",
            (Os::Macos, Arch::X64, _) => "macos-x64",
            (Os::Macos, Arch::Arm64, _) => "macos-arm64",
            (Os::Windows, Arch::X64, _) => "windows-x64",
            (Os::Windows, Arch::Arm64, _) => "windows-arm64",
        }
    }

    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        let (os, rest) = if let Some(rest) = value.strip_prefix("linux-") {
            (Os::Linux, rest)
        } else if let Some(rest) = value.strip_prefix("macos-") {
            (Os::Macos, rest)
        } else {
            (Os::Windows, value.strip_prefix("windows-")?)
        };
        let (arch, libc) = match rest {
            "x64" => (Arch::X64, Libc::Gnu),
            "arm64" => (Arch::Arm64, Libc::Gnu),
            "x64-musl" => (Arch::X64, Libc::Musl),
            "arm64-musl" => (Arch::Arm64, Libc::Musl),
            _ => return None,
        };
        Some(Self { os, arch, libc })
    }

    pub const ALL: [Self; 8] = [
        Self {
            os: Os::Linux,
            arch: Arch::X64,
            libc: Libc::Gnu,
        },
        Self {
            os: Os::Linux,
            arch: Arch::Arm64,
            libc: Libc::Gnu,
        },
        Self {
            os: Os::Linux,
            arch: Arch::X64,
            libc: Libc::Musl,
        },
        Self {
            os: Os::Linux,
            arch: Arch::Arm64,
            libc: Libc::Musl,
        },
        Self {
            os: Os::Macos,
            arch: Arch::X64,
            libc: Libc::Gnu,
        },
        Self {
            os: Os::Macos,
            arch: Arch::Arm64,
            libc: Libc::Gnu,
        },
        Self {
            os: Os::Windows,
            arch: Arch::X64,
            libc: Libc::Gnu,
        },
        Self {
            os: Os::Windows,
            arch: Arch::Arm64,
            libc: Libc::Gnu,
        },
    ];
}

impl std::fmt::Display for Target {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.key())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArchiveFormat {
    TarGz,
    Zip,
}

#[derive(Clone, Copy, Debug)]
pub struct Artifact {
    pub name: &'static str,
    pub url: &'static str,
    pub digest: &'static str,
    pub format: ArchiveFormat,
    pub strip_components: usize,
    pub destination: &'static str,
    pub max_bytes: u64,
}

const fn artifact(
    name: &'static str,
    url: &'static str,
    digest: &'static str,
    format: ArchiveFormat,
    strip_components: usize,
    destination: &'static str,
    max_bytes: u64,
) -> Artifact {
    Artifact {
        name,
        url,
        digest,
        format,
        strip_components,
        destination,
        max_bytes,
    }
}

#[derive(Clone, Copy, Debug)]
pub struct CatalogEntry {
    pub agent: AgentId,
    pub version: &'static str,
    artifacts: fn(Target) -> Option<&'static [Artifact]>,
}

impl CatalogEntry {
    #[must_use]
    pub fn artifacts(self, target: Target) -> Option<&'static [Artifact]> {
        (self.artifacts)(target)
    }
}

pub const CATALOG: [CatalogEntry; 3] = [
    CatalogEntry {
        agent: AgentId::ClaudeCode,
        version: CLAUDE_VERSION,
        artifacts: claude_artifacts,
    },
    CatalogEntry {
        agent: AgentId::Codex,
        version: CODEX_VERSION,
        artifacts: codex_artifacts,
    },
    CatalogEntry {
        agent: AgentId::OpenCode,
        version: OPENCODE_VERSION,
        artifacts: opencode_artifacts,
    },
];

#[must_use]
pub fn entry(agent: AgentId) -> &'static CatalogEntry {
    CATALOG
        .iter()
        .find(|entry| entry.agent == agent)
        .expect("every built-in agent has a managed catalog entry")
}

#[must_use]
pub fn catalog_json(target: Target) -> Value {
    let agents = CATALOG
        .iter()
        .map(|entry| {
            let artifacts = entry.artifacts(target);
            json!({
                "agent": entry.agent.as_str(),
                "name": entry.agent.display_name(),
                "version": entry.version,
                "supported": artifacts.is_some(),
                "target": target.key(),
                "artifacts": artifacts.map_or_else(Vec::new, |artifacts| {
                    artifacts
                        .iter()
                        .map(|artifact| {
                            json!({
                                "name": artifact.name,
                                "url": artifact.url,
                                "digest": artifact.digest,
                                "format": match artifact.format {
                                    ArchiveFormat::TarGz => "tar.gz",
                                    ArchiveFormat::Zip => "zip",
                                },
                                "destination": artifact.destination,
                                "max_bytes": artifact.max_bytes,
                            })
                        })
                        .collect::<Vec<_>>()
                }),
                "supported_targets": Target::ALL
                    .iter()
                    .filter(|candidate| entry.artifacts(**candidate).is_some())
                    .map(|candidate| candidate.key())
                    .collect::<Vec<_>>(),
            })
        })
        .collect::<Vec<_>>();
    json!({
        "target": target.key(),
        "supported": true,
        "agents": agents,
    })
}

/// The catalog for the running host. An unsupported host reports an explicit
/// empty catalog instead of resolving a different platform.
#[must_use]
pub fn current_catalog_json() -> Value {
    Target::current().map_or_else(|| unsupported_catalog_json(&host_label()), catalog_json)
}

#[must_use]
pub fn host_label() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

fn unsupported_catalog_json(host: &str) -> Value {
    let agents = CATALOG
        .iter()
        .map(|entry| {
            json!({
                "agent": entry.agent.as_str(),
                "name": entry.agent.display_name(),
                "version": entry.version,
                "supported": false,
                "target": host,
                "artifacts": [],
                "supported_targets": Target::ALL
                    .iter()
                    .filter(|candidate| entry.artifacts(**candidate).is_some())
                    .map(|candidate| candidate.key())
                    .collect::<Vec<_>>(),
            })
        })
        .collect::<Vec<_>>();
    json!({
        "target": host,
        "supported": false,
        "detail": "Managed installation is not available for this platform.",
        "agents": agents,
    })
}

static OPENCODE_LINUX_X64: [Artifact; 1] = [artifact(
    "opencode-linux-x64.tar.gz",
    "https://github.com/anomalyco/opencode/releases/download/v1.19.6/opencode-linux-x64.tar.gz",
    "sha256:47734e08968b30cc22a0bffb6d9feeed76ad4aa743213a12122040392d09a057",
    ArchiveFormat::TarGz,
    0,
    "",
    256 * 1024 * 1024,
)];
static OPENCODE_LINUX_ARM64: [Artifact; 1] = [artifact(
    "opencode-linux-arm64.tar.gz",
    "https://github.com/anomalyco/opencode/releases/download/v1.19.6/opencode-linux-arm64.tar.gz",
    "sha256:5b68c1f4c5e75b4134e664cc8f36d634d64208d4fcfe5bcf3b48bab699c2dbac",
    ArchiveFormat::TarGz,
    0,
    "",
    256 * 1024 * 1024,
)];
static OPENCODE_LINUX_X64_MUSL: [Artifact; 1] = [artifact(
    "opencode-linux-x64-musl.tar.gz",
    "https://github.com/anomalyco/opencode/releases/download/v1.19.6/opencode-linux-x64-musl.tar.gz",
    "sha256:2a22da39d0b69681272f4daeb51316244eda5c3d606d9e507d61bbf5c1b868a2",
    ArchiveFormat::TarGz,
    0,
    "",
    256 * 1024 * 1024,
)];
static OPENCODE_LINUX_ARM64_MUSL: [Artifact; 1] = [artifact(
    "opencode-linux-arm64-musl.tar.gz",
    "https://github.com/anomalyco/opencode/releases/download/v1.19.6/opencode-linux-arm64-musl.tar.gz",
    "sha256:45407388777dfc1894591c9727c169f202ad92c75757038950630a0fbb12ca97",
    ArchiveFormat::TarGz,
    0,
    "",
    256 * 1024 * 1024,
)];
static OPENCODE_MACOS_X64: [Artifact; 1] = [artifact(
    "opencode-darwin-x64.zip",
    "https://github.com/anomalyco/opencode/releases/download/v1.19.6/opencode-darwin-x64.zip",
    "sha256:39aabb10005059f80f007a119a33405dcd46325300993eb6cbcc961c7243dd31",
    ArchiveFormat::Zip,
    0,
    "",
    256 * 1024 * 1024,
)];
static OPENCODE_MACOS_ARM64: [Artifact; 1] = [artifact(
    "opencode-darwin-arm64.zip",
    "https://github.com/anomalyco/opencode/releases/download/v1.19.6/opencode-darwin-arm64.zip",
    "sha256:c0be3f34dde2fdcb31b25120f303c6ed5b69b828f16e5e0fbecff21a882adda1",
    ArchiveFormat::Zip,
    0,
    "",
    256 * 1024 * 1024,
)];
static OPENCODE_WINDOWS_X64: [Artifact; 1] = [artifact(
    "opencode-windows-x64.zip",
    "https://github.com/anomalyco/opencode/releases/download/v1.19.6/opencode-windows-x64.zip",
    "sha256:fa31c9ec0bac7611ab12699ef8e2fc4c173fb95ac977b09b189b255b8f559bcc",
    ArchiveFormat::Zip,
    0,
    "",
    256 * 1024 * 1024,
)];
static OPENCODE_WINDOWS_ARM64: [Artifact; 1] = [artifact(
    "opencode-windows-arm64.zip",
    "https://github.com/anomalyco/opencode/releases/download/v1.19.6/opencode-windows-arm64.zip",
    "sha256:dc72cf0cc9d5b434607e83efc4d172b19020bbc749842681fa195a4c051a4deb",
    ArchiveFormat::Zip,
    0,
    "",
    256 * 1024 * 1024,
)];

fn opencode_artifacts(target: Target) -> Option<&'static [Artifact]> {
    match target.key() {
        "linux-x64" => Some(&OPENCODE_LINUX_X64),
        "linux-arm64" => Some(&OPENCODE_LINUX_ARM64),
        "linux-x64-musl" => Some(&OPENCODE_LINUX_X64_MUSL),
        "linux-arm64-musl" => Some(&OPENCODE_LINUX_ARM64_MUSL),
        "macos-x64" => Some(&OPENCODE_MACOS_X64),
        "macos-arm64" => Some(&OPENCODE_MACOS_ARM64),
        "windows-x64" => Some(&OPENCODE_WINDOWS_X64),
        "windows-arm64" => Some(&OPENCODE_WINDOWS_ARM64),
        _ => None,
    }
}

static CLAUDE_LINUX_X64: [Artifact; 1] = [artifact(
    "claude-agent-acp-linux-x64.tar.gz",
    "https://github.com/agentclientprotocol/claude-agent-acp/releases/download/v0.113.0/claude-agent-acp-linux-x64.tar.gz",
    "sha256:493595c4caef6dfb5d20f187ae96f887188262a281b0db95bb794d1977ddaf02",
    ArchiveFormat::TarGz,
    0,
    "",
    400 * 1024 * 1024,
)];
static CLAUDE_LINUX_ARM64: [Artifact; 1] = [artifact(
    "claude-agent-acp-linux-arm64.tar.gz",
    "https://github.com/agentclientprotocol/claude-agent-acp/releases/download/v0.113.0/claude-agent-acp-linux-arm64.tar.gz",
    "sha256:b695145e2ef07bb8ff9ce8aa9277e5538ff834a6c625fc4b5710116ded228abf",
    ArchiveFormat::TarGz,
    0,
    "",
    400 * 1024 * 1024,
)];
static CLAUDE_LINUX_X64_MUSL: [Artifact; 1] = [artifact(
    "claude-agent-acp-linux-x64-musl.tar.gz",
    "https://github.com/agentclientprotocol/claude-agent-acp/releases/download/v0.113.0/claude-agent-acp-linux-x64-musl.tar.gz",
    "sha256:f57b8a21a9519f7864449f835a9d99dddebd630d94c352ebd23b946569f1a9b8",
    ArchiveFormat::TarGz,
    0,
    "",
    400 * 1024 * 1024,
)];
static CLAUDE_LINUX_ARM64_MUSL: [Artifact; 1] = [artifact(
    "claude-agent-acp-linux-arm64-musl.tar.gz",
    "https://github.com/agentclientprotocol/claude-agent-acp/releases/download/v0.113.0/claude-agent-acp-linux-arm64-musl.tar.gz",
    "sha256:1d0bc41870ea7eab5cd1c0d499143fc6ee8a47bdfa59cad0daf467166c32a04f",
    ArchiveFormat::TarGz,
    0,
    "",
    400 * 1024 * 1024,
)];
static CLAUDE_MACOS_X64: [Artifact; 1] = [artifact(
    "claude-agent-acp-darwin-x64.zip",
    "https://github.com/agentclientprotocol/claude-agent-acp/releases/download/v0.113.0/claude-agent-acp-darwin-x64.zip",
    "sha256:3ecfe12daa3171bc9a2dbdb07b616ac053e360aa548f69c61f051b8450d9078b",
    ArchiveFormat::Zip,
    0,
    "",
    400 * 1024 * 1024,
)];
static CLAUDE_MACOS_ARM64: [Artifact; 1] = [artifact(
    "claude-agent-acp-darwin-arm64.zip",
    "https://github.com/agentclientprotocol/claude-agent-acp/releases/download/v0.113.0/claude-agent-acp-darwin-arm64.zip",
    "sha256:68064a101b35cb4b671861270909435c083fdcd35701043394d6e376b192b482",
    ArchiveFormat::Zip,
    0,
    "",
    400 * 1024 * 1024,
)];
static CLAUDE_WINDOWS_X64: [Artifact; 1] = [artifact(
    "claude-agent-acp-windows-x64.zip",
    "https://github.com/agentclientprotocol/claude-agent-acp/releases/download/v0.113.0/claude-agent-acp-windows-x64.zip",
    "sha256:810aef1f0dfb6e6c4479d8075e075f3a0bd23df35ee088a3d0407f1db219e0f1",
    ArchiveFormat::Zip,
    0,
    "",
    400 * 1024 * 1024,
)];
static CLAUDE_WINDOWS_ARM64: [Artifact; 1] = [artifact(
    "claude-agent-acp-windows-arm64.zip",
    "https://github.com/agentclientprotocol/claude-agent-acp/releases/download/v0.113.0/claude-agent-acp-windows-arm64.zip",
    "sha256:27f4731ccf32fcddb8abd87598c1fb76ba7aa757694672b433f9582f8e5f57c7",
    ArchiveFormat::Zip,
    0,
    "",
    400 * 1024 * 1024,
)];

fn claude_artifacts(target: Target) -> Option<&'static [Artifact]> {
    match target.key() {
        "linux-x64" => Some(&CLAUDE_LINUX_X64),
        "linux-arm64" => Some(&CLAUDE_LINUX_ARM64),
        "linux-x64-musl" => Some(&CLAUDE_LINUX_X64_MUSL),
        "linux-arm64-musl" => Some(&CLAUDE_LINUX_ARM64_MUSL),
        "macos-x64" => Some(&CLAUDE_MACOS_X64),
        "macos-arm64" => Some(&CLAUDE_MACOS_ARM64),
        "windows-x64" => Some(&CLAUDE_WINDOWS_X64),
        "windows-arm64" => Some(&CLAUDE_WINDOWS_ARM64),
        _ => None,
    }
}

const CODEX_ACP: Artifact = artifact(
    "codex-acp-2.12.1.tgz",
    "https://registry.npmjs.org/@agentclientprotocol/codex-acp/-/codex-acp-2.12.1.tgz",
    "sha512-4RGVK+bI2T7kkcfzj4hkmCtX1bVmoXB1nR2IXmzX9KVCXUY6cj9clHkyuGQBuIs2swr9Tf0AdWcY+5fQaYHpZQ==",
    ArchiveFormat::TarGz,
    1,
    "node_modules/@agentclientprotocol/codex-acp",
    16 * 1024 * 1024,
);
const CODEX_CLI: Artifact = artifact(
    "codex-0.172.0.tgz",
    "https://registry.npmjs.org/@openai/codex/-/codex-0.172.0.tgz",
    "sha512-yHf/6wbw4Zvha2M2ylDhDrU9FgfKLYgV6xSzSjlz3gxQNsiVLkXo+fPGwBqvP0A5geLtZs9wAbq+1v7+ZVWJ0g==",
    ArchiveFormat::TarGz,
    1,
    "node_modules/@openai/codex",
    4 * 1024 * 1024,
);

// Platform packages are published as aliased versions of `@openai/codex`, for
// example `@openai/codex-linux-x64` maps to `npm:@openai/codex@0.172.0-linux-x64`.
// The tarball therefore stays under the unscoped package path with a
// platform-suffixed version and is extracted under the alias directory.

static CODEX_LINUX_X64: [Artifact; 4] = [
    artifact(
        "node-v24.11.1-linux-x64.tar.gz",
        "https://nodejs.org/dist/v24.11.1/node-v24.11.1-linux-x64.tar.gz",
        "sha256:58a5ff5cc8f2200e458bea22e329d5c1994aa1b111d499ca46ec2411d58239ca",
        ArchiveFormat::TarGz,
        1,
        "runtime",
        128 * 1024 * 1024,
    ),
    CODEX_ACP,
    CODEX_CLI,
    artifact(
        "@openai/codex-linux-x64.tgz",
        "https://registry.npmjs.org/@openai/codex/-/codex-0.172.0-linux-x64.tgz",
        "sha512-YJq6Wz3PFXV5LZ0OQc3/o+gpM3pLmQ/8n8uM2zF/m0O/8zED+uSPT8Ln1KGRrqR8Q6eon9YdWlhueAunVTZ+eg==",
        ArchiveFormat::TarGz,
        1,
        "node_modules/@openai/codex-linux-x64",
        400 * 1024 * 1024,
    ),
];
static CODEX_LINUX_ARM64: [Artifact; 4] = [
    artifact(
        "node-v24.11.1-linux-arm64.tar.gz",
        "https://nodejs.org/dist/v24.11.1/node-v24.11.1-linux-arm64.tar.gz",
        "sha256:0dc93ec5c798b0d347f068db6d205d03dea9a71765e6a53922b682b91265d71f",
        ArchiveFormat::TarGz,
        1,
        "runtime",
        128 * 1024 * 1024,
    ),
    CODEX_ACP,
    CODEX_CLI,
    artifact(
        "@openai/codex-linux-arm64.tgz",
        "https://registry.npmjs.org/@openai/codex/-/codex-0.172.0-linux-arm64.tgz",
        "sha512-qLH5VdeTkPlknWgKkU11IlGMyyxKXp9vcj65libT3Zp4P3Kt7gEbK4YDXlDBqWtA09+fGnIUpWERs6BaNo86DA==",
        ArchiveFormat::TarGz,
        1,
        "node_modules/@openai/codex-linux-arm64",
        400 * 1024 * 1024,
    ),
];
static CODEX_MACOS_X64: [Artifact; 4] = [
    artifact(
        "node-v24.11.1-darwin-x64.tar.gz",
        "https://nodejs.org/dist/v24.11.1/node-v24.11.1-darwin-x64.tar.gz",
        "sha256:096081b6d6fcdd3f5ba0f5f1d44a47e83037ad2e78eada26671c252fe64dd111",
        ArchiveFormat::TarGz,
        1,
        "runtime",
        128 * 1024 * 1024,
    ),
    CODEX_ACP,
    CODEX_CLI,
    artifact(
        "@openai/codex-darwin-x64.tgz",
        "https://registry.npmjs.org/@openai/codex/-/codex-0.172.0-darwin-x64.tgz",
        "sha512-hrL9NQwH9E0WqK8Yofqe6fipE1XDSXx/C2fwSOagXdTRcjYXOrfQ9fSCKaKZXr/xm43ATdsRSjGGAn8IJhGmhA==",
        ArchiveFormat::TarGz,
        1,
        "node_modules/@openai/codex-darwin-x64",
        400 * 1024 * 1024,
    ),
];
static CODEX_MACOS_ARM64: [Artifact; 4] = [
    artifact(
        "node-v24.11.1-darwin-arm64.tar.gz",
        "https://nodejs.org/dist/v24.11.1/node-v24.11.1-darwin-arm64.tar.gz",
        "sha256:b05aa3a66efe680023f930bd5af3fdbbd542794da5644ca2ad711d68cbd4dc35",
        ArchiveFormat::TarGz,
        1,
        "runtime",
        128 * 1024 * 1024,
    ),
    CODEX_ACP,
    CODEX_CLI,
    artifact(
        "@openai/codex-darwin-arm64.tgz",
        "https://registry.npmjs.org/@openai/codex/-/codex-0.172.0-darwin-arm64.tgz",
        "sha512-B239wE7pGeOmjylfqLymDIwuL4QgQR7pQZc5phHpZ3t8UVkno9AS3dNPEprm7AzZHw3kf2I6Uf+uOFfjGegELQ==",
        ArchiveFormat::TarGz,
        1,
        "node_modules/@openai/codex-darwin-arm64",
        400 * 1024 * 1024,
    ),
];
static CODEX_WINDOWS_X64: [Artifact; 4] = [
    artifact(
        "node-v24.11.1-win-x64.zip",
        "https://nodejs.org/dist/v24.11.1/node-v24.11.1-win-x64.zip",
        "sha256:5355ae6d7c49eddcfde7d34ac3486820600a831bf81dc3bdca5c8db6a9bb0e76",
        ArchiveFormat::Zip,
        1,
        "runtime",
        128 * 1024 * 1024,
    ),
    CODEX_ACP,
    CODEX_CLI,
    artifact(
        "@openai/codex-win32-x64.tgz",
        "https://registry.npmjs.org/@openai/codex/-/codex-0.172.0-win32-x64.tgz",
        "sha512-48pULjlTwpBZ/TfbOnpnmloHaTQAYELbaiKHEX7qmrtLFIcnPigaNN3omyetPdAuvrRXrmNFRlKfvQme19ZmRA==",
        ArchiveFormat::TarGz,
        1,
        "node_modules/@openai/codex-win32-x64",
        400 * 1024 * 1024,
    ),
];
static CODEX_WINDOWS_ARM64: [Artifact; 4] = [
    artifact(
        "node-v24.11.1-win-arm64.zip",
        "https://nodejs.org/dist/v24.11.1/node-v24.11.1-win-arm64.zip",
        "sha256:ce9ee4e547ebdff355beb48e309b166c24df6be0291c9eaf103ce15f3de9e5b4",
        ArchiveFormat::Zip,
        1,
        "runtime",
        128 * 1024 * 1024,
    ),
    CODEX_ACP,
    CODEX_CLI,
    artifact(
        "@openai/codex-win32-arm64.tgz",
        "https://registry.npmjs.org/@openai/codex/-/codex-0.172.0-win32-arm64.tgz",
        "sha512-lO+hS8rLV3xS5ZZZCBVfPTAqpI1VENId12qhzZ1jNPUBSzKQBOGKs+GHNplak1RHXXXpgK9UHkPQ3A2IvQ8lJg==",
        ArchiveFormat::TarGz,
        1,
        "node_modules/@openai/codex-win32-arm64",
        400 * 1024 * 1024,
    ),
];

fn codex_artifacts(target: Target) -> Option<&'static [Artifact]> {
    match target.key() {
        "linux-x64" => Some(&CODEX_LINUX_X64),
        "linux-arm64" => Some(&CODEX_LINUX_ARM64),
        "macos-x64" => Some(&CODEX_MACOS_X64),
        "macos-arm64" => Some(&CODEX_MACOS_ARM64),
        "windows-x64" => Some(&CODEX_WINDOWS_X64),
        "windows-arm64" => Some(&CODEX_WINDOWS_ARM64),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_supported_entry_has_a_published_asset_and_digest() {
        for entry in CATALOG {
            let mut supported = 0;
            for target in Target::ALL {
                let Some(artifacts) = entry.artifacts(target) else {
                    continue;
                };
                supported += 1;
                assert!(!artifacts.is_empty());
                for artifact in artifacts {
                    assert!(
                        artifact.name.ends_with(".tar.gz")
                            || artifact.name.ends_with(".zip")
                            || artifact.name.ends_with(".tgz")
                    );
                    assert!(artifact.url.starts_with("https://"));
                    assert!(
                        artifact.digest.starts_with("sha256:")
                            || artifact.digest.starts_with("sha512-")
                    );
                    assert!(artifact.max_bytes > 0);
                }
            }
            assert!(
                supported > 0,
                "{} has no supported target",
                entry.agent.as_str()
            );
        }
    }

    #[test]
    fn codex_is_explicitly_unsupported_on_musl_linux() {
        for key in ["linux-x64-musl", "linux-arm64-musl"] {
            let target = Target::parse(key).expect("target");
            assert!(
                entry(AgentId::Codex).artifacts(target).is_none(),
                "Codex needs an official portable Node build that musl does not have"
            );
            assert!(entry(AgentId::OpenCode).artifacts(target).is_some());
            assert!(entry(AgentId::ClaudeCode).artifacts(target).is_some());
        }
    }

    #[test]
    fn target_names_round_trip() {
        for target in Target::ALL {
            assert_eq!(Target::parse(target.key()), Some(target));
        }
        assert_eq!(Target::parse("linux-riscv64"), None);
    }

    #[test]
    fn target_resolution_is_explicit_for_unknown_hosts() {
        assert_eq!(
            Target::from_parts("linux", "x86_64", "gnu"),
            Target::parse("linux-x64")
        );
        assert_eq!(
            Target::from_parts("linux", "aarch64", "musl"),
            Target::parse("linux-arm64-musl")
        );
        assert_eq!(
            Target::from_parts("macos", "aarch64", ""),
            Target::parse("macos-arm64")
        );
        assert_eq!(
            Target::from_parts("windows", "x86_64", "msvc"),
            Target::parse("windows-x64")
        );
        assert_eq!(Target::from_parts("freebsd", "x86_64", ""), None);
        assert_eq!(Target::from_parts("linux", "riscv64", "gnu"), None);
        assert_eq!(Target::from_parts("linux", "x86", "gnu"), None);
        let host = Target::current().expect("the test host is supported");
        assert_eq!(Target::parse(host.key()), Some(host));
    }

    #[test]
    fn unsupported_catalog_reports_no_managed_support() {
        let value = unsupported_catalog_json("freebsd-x86_64");
        assert_eq!(value["target"], "freebsd-x86_64");
        assert_eq!(value["supported"], false);
        let agents = value["agents"].as_array().expect("agents");
        assert_eq!(agents.len(), 3);
        for agent in agents {
            assert_eq!(agent["supported"], false);
            assert!(agent["artifacts"].as_array().is_some_and(Vec::is_empty));
        }
    }

    #[test]
    fn codex_platform_tarballs_follow_the_npm_alias_scheme() {
        for target in Target::ALL {
            let Some(artifacts) = entry(AgentId::Codex).artifacts(target) else {
                continue;
            };
            let native = artifacts.last().expect("native package");
            let platform = match target.key() {
                "linux-x64" => "linux-x64",
                "linux-arm64" => "linux-arm64",
                "macos-x64" => "darwin-x64",
                "macos-arm64" => "darwin-arm64",
                "windows-x64" => "win32-x64",
                "windows-arm64" => "win32-arm64",
                other => panic!("unexpected Codex target {other}"),
            };
            assert_eq!(
                native.url,
                format!(
                    "https://registry.npmjs.org/@openai/codex/-/codex-{CODEX_RUNTIME_VERSION}-{platform}.tgz"
                )
            );
            assert_eq!(
                native.destination,
                format!("node_modules/@openai/codex-{platform}")
            );
            assert!(native.digest.starts_with("sha512-"));
        }
    }

    #[test]
    fn catalog_json_reports_current_support() {
        let target = Target {
            os: Os::Linux,
            arch: Arch::X64,
            libc: Libc::Gnu,
        };
        let value = catalog_json(target);
        assert_eq!(value["target"], "linux-x64");
        let agents = value["agents"].as_array().expect("agents");
        assert_eq!(agents.len(), 3);
        for agent in agents {
            assert_eq!(agent["supported"], true);
        }
    }
}
