//! Profile-owned skills shared by Settings, the API, CLI and agent prompts.
//!
//! Names are canonical lowercase slugs so lookups, CLI expansion and approval
//! targets all use one exact normalized value. The body is Markdown and is
//! returned only by an explicit show expansion, never by list or prompt hints.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;

pub const MAX_SKILL_NAME_LEN: usize = 64;
pub const MAX_SKILL_DESCRIPTION_LEN: usize = 1024;
pub const MAX_SKILL_BODY_LEN: usize = 256 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub body: String,
    pub enabled: bool,
}

impl Default for Skill {
    fn default() -> Self {
        Self {
            name: String::new(),
            description: String::new(),
            body: String::new(),
            enabled: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SkillsSettings {
    pub skills: Vec<Skill>,
}

impl Default for SkillsSettings {
    fn default() -> Self {
        Self { skills: Vec::new() }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SkillError {
    Invalid(String),
    NotFound(String),
    Conflict(String),
}

impl std::fmt::Display for SkillError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(message) | Self::NotFound(message) | Self::Conflict(message) => {
                formatter.write_str(message)
            }
        }
    }
}

impl std::error::Error for SkillError {}

/// Normalizes and validates a skill name into its canonical slug. Safe names
/// are 1..=64 ASCII lowercase letters, digits and single hyphens, starting and
/// ending with a letter or digit.
pub fn normalize_skill_name(value: &str) -> Result<String, String> {
    let name = value.trim().to_ascii_lowercase();
    if name.is_empty() {
        return Err("skill name must not be empty".into());
    }
    if name.len() > MAX_SKILL_NAME_LEN {
        return Err(format!(
            "skill name must be at most {MAX_SKILL_NAME_LEN} characters"
        ));
    }
    let bytes = name.as_bytes();
    if !bytes
        .first()
        .is_some_and(|byte| byte.is_ascii_alphanumeric())
        || !bytes
            .last()
            .is_some_and(|byte| byte.is_ascii_alphanumeric())
    {
        return Err(
            "skill name must start and end with a lowercase letter or digit".into(),
        );
    }
    let mut previous_hyphen = false;
    for byte in bytes {
        let valid = byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-';
        if !valid {
            return Err(
                "skill name may contain only lowercase letters, digits and hyphens".into(),
            );
        }
        if *byte == b'-' && previous_hyphen {
            return Err("skill name must not contain consecutive hyphens".into());
        }
        previous_hyphen = *byte == b'-';
    }
    Ok(name)
}

fn validate_description(description: &str) -> Result<(), String> {
    if description.trim().is_empty() {
        return Err("skill description must not be empty".into());
    }
    if description.len() > MAX_SKILL_DESCRIPTION_LEN {
        return Err(format!(
            "skill description must be at most {MAX_SKILL_DESCRIPTION_LEN} bytes"
        ));
    }
    if description
        .chars()
        .any(|character| character.is_control())
    {
        return Err("skill description must not contain control characters".into());
    }
    Ok(())
}

fn validate_body(body: &str) -> Result<(), String> {
    if body.trim().is_empty() {
        return Err("skill body must not be empty".into());
    }
    if body.len() > MAX_SKILL_BODY_LEN {
        return Err(format!(
            "skill body must be at most {MAX_SKILL_BODY_LEN} bytes"
        ));
    }
    if body.contains('\0') {
        return Err("skill body must not contain NUL characters".into());
    }
    Ok(())
}

fn validated(
    name: &str,
    description: &str,
    body: &str,
    enabled: bool,
) -> Result<Skill, SkillError> {
    let name = normalize_skill_name(name).map_err(SkillError::Invalid)?;
    if matches!(name.as_str(), "akerflux" | "subagents") {
        return Err(SkillError::Conflict(format!("skill {name} is built in")));
    }
    validate_description(description).map_err(SkillError::Invalid)?;
    validate_body(body).map_err(SkillError::Invalid)?;
    Ok(Skill {
        name,
        description: description.to_owned(),
        body: body.to_owned(),
        enabled,
    })
}

impl Skill {
    /// Metadata only; bodies are only returned by an explicit show expansion.
    #[must_use]
    pub fn summary_json(&self) -> serde_json::Value {
        serde_json::json!({
            "name": self.name,
            "description": self.description,
            "enabled": self.enabled
        })
    }

    #[must_use]
    pub fn json(&self) -> serde_json::Value {
        serde_json::json!({
            "name": self.name,
            "description": self.description,
            "body": self.body,
            "enabled": self.enabled
        })
    }
}

impl SkillsSettings {
    pub fn validate(&self) -> Result<(), String> {
        let mut names = HashSet::new();
        for skill in &self.skills {
            let canonical = normalize_skill_name(&skill.name)
                .map_err(|error| format!("invalid skill name {:?}: {error}", skill.name))?;
            if canonical != skill.name {
                return Err(format!(
                    "skill name {:?} is not normalized; expected {canonical:?}",
                    skill.name
                ));
            }
            validate_description(&skill.description)
                .map_err(|error| format!("invalid skill {}: {error}", skill.name))?;
            validate_body(&skill.body)
                .map_err(|error| format!("invalid skill {}: {error}", skill.name))?;
            if !names.insert(skill.name.as_str()) {
                return Err(format!("duplicate skill name {}", skill.name));
            }
        }
        Ok(())
    }

    #[must_use]
    pub fn skill(&self, name: &str) -> Option<&Skill> {
        let name = normalize_skill_name(name).ok()?;
        self.skills.iter().find(|skill| skill.name == name)
    }

    pub fn add(
        &mut self,
        name: &str,
        description: &str,
        body: &str,
        enabled: bool,
    ) -> Result<Skill, SkillError> {
        let skill = validated(name, description, body, enabled)?;
        if self.skills.iter().any(|existing| existing.name == skill.name) {
            return Err(SkillError::Conflict(format!(
                "skill {} already exists",
                skill.name
            )));
        }
        self.skills.push(skill.clone());
        Ok(skill)
    }

    pub fn edit(
        &mut self,
        name: &str,
        new_name: Option<&str>,
        description: Option<&str>,
        body: Option<&str>,
    ) -> Result<Skill, SkillError> {
        let name = normalize_skill_name(name).map_err(SkillError::Invalid)?;
        let index = self
            .skills
            .iter()
            .position(|skill| skill.name == name)
            .ok_or_else(|| SkillError::NotFound(format!("skill {name} does not exist")))?;
        let existing = self.skills[index].clone();
        let canonical_name = match new_name {
            Some(value) => normalize_skill_name(value).map_err(SkillError::Invalid)?,
            None => existing.name.clone(),
        };
        if canonical_name != existing.name
            && self
                .skills
                .iter()
                .enumerate()
                .any(|(other, skill)| other != index && skill.name == canonical_name)
        {
            return Err(SkillError::Conflict(format!(
                "skill {canonical_name} already exists"
            )));
        }
        let description = description.unwrap_or(&existing.description);
        let body = body.unwrap_or(&existing.body);
        let updated = validated(
            &canonical_name,
            description,
            body,
            existing.enabled,
        )?;
        self.skills[index] = updated.clone();
        Ok(updated)
    }

    pub fn set_enabled(&mut self, name: &str, enabled: bool) -> Result<Skill, SkillError> {
        let name = normalize_skill_name(name).map_err(SkillError::Invalid)?;
        let skill = self
            .skills
            .iter_mut()
            .find(|skill| skill.name == name)
            .ok_or_else(|| SkillError::NotFound(format!("skill {name} does not exist")))?;
        skill.enabled = enabled;
        Ok(skill.clone())
    }

    pub fn remove(&mut self, name: &str) -> Result<Skill, SkillError> {
        let name = normalize_skill_name(name).map_err(SkillError::Invalid)?;
        let index = self
            .skills
            .iter()
            .position(|skill| skill.name == name)
            .ok_or_else(|| SkillError::NotFound(format!("skill {name} does not exist")))?;
        Ok(self.skills.remove(index))
    }

    #[must_use]
    pub fn enabled(&self) -> impl Iterator<Item = &Skill> {
        self.skills.iter().filter(|skill| skill.enabled)
    }

    /// Metadata for every enabled skill, excluding bodies. Non-owner API list
    /// results and agent prompt hints use this view.
    #[must_use]
    pub fn enabled_summaries_json(&self) -> Vec<serde_json::Value> {
        self.enabled().map(Skill::summary_json).collect()
    }

    /// Names and descriptions of enabled skills for agent prompts. Bodies and
    /// disabled skills are deliberately omitted; agents expand a body with
    /// `skill show NAME` when they need it.
    #[must_use]
    pub fn agent_hint(&self) -> Option<String> {
        let enabled = self.enabled().collect::<Vec<_>>();
        if enabled.is_empty() {
            return None;
        }
        let mut hint = String::from(
            "Akerflux skills are available in this profile. Before using one, run `\"$AKERFLUX_CLI\" skill show NAME` to read its body. Only enabled skill names and descriptions are listed here:\n",
        );
        for skill in enabled {
            let description = skill.description.split_whitespace().collect::<Vec<_>>().join(" ");
            hint.push_str(&format!("- {}: {}\n", skill.name, description));
        }
        Some(hint)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_normalize_lowercase_and_trim_and_reject_unsafe_values() {
        assert_eq!(normalize_skill_name("  Release-Checks ").unwrap(), "release-checks");
        assert_eq!(normalize_skill_name("test-results").unwrap(), "test-results");
        for invalid in [
            "",
            " ",
            "../escape",
            "a/b",
            "two words",
            "-leading",
            "trailing-",
            "double--hyphen",
            "under_score",
            "имя",
            &"a".repeat(MAX_SKILL_NAME_LEN + 1),
        ] {
            assert!(
                normalize_skill_name(invalid).is_err(),
                "expected invalid skill name {invalid:?}"
            );
        }
    }

    #[test]
    fn settings_validate_unique_canonical_names_and_fields() {
        let mut settings = SkillsSettings::default();
        let added = settings
            .add(" Release-Checks ", "Verify releases", "# Steps\n\nRun tests.", true)
            .unwrap();
        assert_eq!(added.name, "release-checks");
        assert_eq!(added.body, "# Steps\n\nRun tests.");
        assert!(matches!(
            settings.add("release-checks", "Duplicate", "body", true),
            Err(SkillError::Conflict(_))
        ));
        assert!(matches!(
            settings.add("", "Missing name", "body", true),
            Err(SkillError::Invalid(_))
        ));
        assert!(matches!(
            settings.add("no-body", "Missing body", "   ", true),
            Err(SkillError::Invalid(_))
        ));
        assert!(settings.validate().is_ok());

        let mut bad = settings.clone();
        bad.skills[0].name = "Release Checks".into();
        assert!(bad.validate().is_err());
        let mut duplicate = settings;
        duplicate.skills.push(duplicate.skills[0].clone());
        assert!(duplicate.validate().is_err());
    }

    #[test]
    fn edit_enable_disable_delete_and_rename_preserve_other_fields() {
        let mut settings = SkillsSettings::default();
        settings
            .add("alpha", "First", "first body", true)
            .unwrap();
        settings
            .add("beta", "Second", "second body", false)
            .unwrap();
        let updated = settings
            .edit("alpha", Some(" Gamma "), Some("Renamed"), None)
            .unwrap();
        assert_eq!(updated.name, "gamma");
        assert_eq!(updated.description, "Renamed");
        assert_eq!(updated.body, "first body");
        assert!(updated.enabled);
        assert!(settings.skill("alpha").is_none());
        assert_eq!(settings.skill("GAMMA").unwrap().name, "gamma");
        assert!(matches!(
            settings.edit("gamma", Some("beta"), None, None),
            Err(SkillError::Conflict(_))
        ));
        assert!(!settings.set_enabled("gamma", false).unwrap().enabled);
        assert!(settings.set_enabled("beta", true).unwrap().enabled);
        assert_eq!(settings.remove("beta").unwrap().name, "beta");
        assert!(matches!(settings.remove("beta"), Err(SkillError::NotFound(_))));
    }

    #[test]
    fn agent_hint_lists_only_enabled_metadata_never_bodies() {
        let mut settings = SkillsSettings::default();
        settings
            .add("release", "Verify packages", "SECRET BODY TEXT", true)
            .unwrap();
        settings
            .add("hidden", "Disabled skill", "HIDDEN BODY", false)
            .unwrap();
        let hint = settings.agent_hint().expect("enabled hint");
        assert!(hint.contains("release: Verify packages"));
        assert!(!hint.contains("SECRET BODY TEXT"));
        assert!(!hint.contains("hidden"));
        assert!(!hint.contains("Disabled skill"));
        assert!(!hint.contains("HIDDEN BODY"));
        assert_eq!(
            settings.enabled_summaries_json(),
            vec![serde_json::json!({
                "name": "release",
                "description": "Verify packages",
                "enabled": true
            })]
        );
        assert!(SkillsSettings::default().agent_hint().is_none());
    }
}
