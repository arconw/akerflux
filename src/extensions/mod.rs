//! Plugin package lifecycle, supervised runtimes and extension contributions.
//!
//! The manifest and protocol contract is documented in `docs/plugins.md`.

mod hash;
pub mod host;
pub mod manifest;
pub mod package;
pub mod registry;
mod runtime;

pub use host::{
    ContributionSummary, ExtensionHost, HookOutcome, PackageInspection, PluginSummary, PluginView,
    PublishedEvent, RuntimeState, SurfaceSummary,
};
pub use manifest::{
    ContributionKind, HOST_API_VERSION, MANIFEST_FILE, MANIFEST_VERSION, Manifest,
    PLUGIN_PROTOCOL_VERSION, SettingKind,
};
pub use registry::{PluginRecord, SourceRecord};
