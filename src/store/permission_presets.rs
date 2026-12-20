use super::write_json;
use crate::api::catalog;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

const VERSION: u32 = 1;
const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;
pub const FILE_NAME: &str = "permission-presets.json";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionRule {
    #[default]
    Default,
    Ask,
    Block,
    Allow,
}

pub type PermissionRules = BTreeMap<String, PermissionRule>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PermissionPreset {
    pub name: String,
    pub rules: PermissionRules,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PermissionPresets {
    version: u32,
    pub presets: Vec<PermissionPreset>,
}

impl PermissionPresets {
    pub fn load(path: &Path) -> Result<Self, String> {
        match File::open(path) {
            Ok(file) => Self::read(file),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::defaults()),
            Err(error) => Err(format!("Could not open {}: {error}", path.display())),
        }
    }

    pub fn import(&mut self, path: &Path) -> Result<(usize, usize), String> {
        let file = File::open(path).map_err(|error| error.to_string())?;
        let incoming = Self::read(file)?;
        let mut names: BTreeSet<_> = self
            .presets
            .iter()
            .map(|preset| name_key(&preset.name))
            .collect();
        let total = incoming.presets.len();
        let previous = self.presets.len();
        self.presets.extend(
            incoming
                .presets
                .into_iter()
                .filter(|preset| names.insert(name_key(&preset.name))),
        );
        let imported = self.presets.len() - previous;
        Ok((imported, total - imported))
    }

    fn read(file: File) -> Result<Self, String> {
        let mut bytes = Vec::new();
        file.take(MAX_FILE_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| error.to_string())?;
        if bytes.len() as u64 > MAX_FILE_BYTES {
            return Err("The preset file is too large.".into());
        }
        let mut library: Self =
            serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
        for preset in &mut library.presets {
            preset.name = preset.name.trim().to_owned();
            preset
                .rules
                .retain(|id, rule| *rule != PermissionRule::Default && !catalog::is_retired_operation(id));
        }
        library.validate()?;
        Ok(library)
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        self.validate()?;
        write_json(path, self).map_err(|error| error.to_string())
    }

    fn validate(&self) -> Result<(), String> {
        if self.version != VERSION {
            return Err(format!(
                "Unsupported permission preset version {}.",
                self.version
            ));
        }
        let mut names = BTreeSet::new();
        let capabilities = grantable_capabilities();
        for preset in &self.presets {
            if preset.name.trim().is_empty()
                || preset.name.chars().count() > 80
                || preset.name.chars().any(char::is_control)
            {
                return Err("Enter a preset name of 1–80 characters.".into());
            }
            if !names.insert(name_key(&preset.name)) {
                return Err(format!("A preset named {} already exists.", preset.name));
            }
            validate_rule_actions(&preset.rules, &capabilities)?;
        }
        Ok(())
    }

    fn defaults() -> Self {
        Self {
            version: VERSION,
            presets: vec![
                PermissionPreset {
                    name: "No new subagents".into(),
                    rules: PermissionRules::from([
                        ("threads.read".into(), PermissionRule::Ask),
                        ("subagents.create".into(), PermissionRule::Block),
                    ]),
                },
                PermissionPreset {
                    name: "Ask before acting".into(),
                    rules: catalog::grantable_operations()
                        .into_iter()
                        .map(|operation| (operation.id.into(), PermissionRule::Ask))
                        .collect(),
                },
            ],
        }
    }
}

pub(crate) fn validate_rules(rules: &PermissionRules) -> Result<(), String> {
    validate_rule_actions(rules, &grantable_capabilities())
}

fn grantable_capabilities() -> BTreeSet<&'static str> {
    catalog::grantable_operations()
        .into_iter()
        .map(|operation| operation.id)
        .collect()
}

fn validate_rule_actions(
    rules: &PermissionRules,
    capabilities: &BTreeSet<&str>,
) -> Result<(), String> {
    for action in rules.keys() {
        if !capabilities.contains(action.as_str()) {
            return Err(format!("Unknown agent capability: {action}."));
        }
    }
    Ok(())
}

fn name_key(name: &str) -> String {
    name.trim().to_lowercase()
}
