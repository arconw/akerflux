//! Persisted agent and interface settings. These types grow additively through
//! serde defaults so a newer build can still read an older store.

use crate::agents::AgentId;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashSet};

pub const MIN_SCALE_PERCENT: i32 = 75;
pub const MAX_SCALE_PERCENT: i32 = 150;
pub const DEFAULT_MAX_SUBAGENTS: usize = 10;
pub const MIN_MAX_SUBAGENTS: usize = 1;
pub const MAX_MAX_SUBAGENTS: usize = 50;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadGroupBy {
    #[default]
    None,
    Folder,
    Date,
    Harness,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadSortBy {
    ChatName,
    #[default]
    Date,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThreadListSettings {
    pub group_by: ThreadGroupBy,
    pub sort_by: ThreadSortBy,
    pub ascending: bool,
}

/// Interface settings owned by the settings task. The prototype's `ui-scale`
/// file is the only pre-store value and is migrated on first load.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiSettings {
    pub default_agent: Option<AgentId>,
    pub scale_percent: i32,
    pub theme: String,
    pub sidebar_width: f32,
    pub thread_list: ThreadListSettings,
    pub collapsed_thread_groups: BTreeSet<String>,
    pub right_visible: bool,
    pub right_tab: i32,
    pub right_width: f32,
    pub git_manager_enabled: bool,
    pub chat_font_size: f32,
    pub input_font_size: f32,
    pub agent_font_size: f32,
    pub user_font_size: f32,
    pub text_spacing_percent: i32,
    pub thinking_expanded: bool,
    pub tool_expanded: bool,
    pub thinking_lines: usize,
    pub tool_lines: usize,
}

impl Default for UiSettings {
    fn default() -> Self {
        Self {
            default_agent: None,
            scale_percent: 100,
            theme: "midnight".into(),
            sidebar_width: 272.0,
            thread_list: ThreadListSettings::default(),
            collapsed_thread_groups: BTreeSet::new(),
            right_visible: true,
            right_tab: 1,
            right_width: 420.0,
            git_manager_enabled: false,
            chat_font_size: 13.0,
            input_font_size: 14.0,
            agent_font_size: 14.0,
            user_font_size: 14.0,
            text_spacing_percent: 120,
            thinking_expanded: false,
            tool_expanded: false,
            thinking_lines: 3,
            tool_lines: 2,
        }
    }
}

impl UiSettings {
    #[must_use]
    pub fn valid_scale(percent: i32) -> bool {
        (MIN_SCALE_PERCENT..=MAX_SCALE_PERCENT).contains(&percent) && percent % 5 == 0
    }

    /// Maps a saved theme name to the three appearance choices. Unknown names
    /// from older stores fall back to the default palette.
    #[must_use]
    pub fn theme_index(&self) -> i32 {
        match self.theme.to_ascii_lowercase().as_str() {
            "daylight" | "light" => 1,
            "ember" => 2,
            _ => 0,
        }
    }

    #[must_use]
    pub fn theme_name(index: i32) -> &'static str {
        match index {
            1 => "daylight",
            2 => "ember",
            _ => "midnight",
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if !Self::valid_scale(self.scale_percent) {
            return Err(format!(
                "scale {} must be {MIN_SCALE_PERCENT}..={MAX_SCALE_PERCENT} in steps of 5",
                self.scale_percent
            ));
        }
        if !(100..=160).contains(&self.text_spacing_percent) || self.text_spacing_percent % 5 != 0 {
            return Err("text spacing must be 100..=160 in steps of 5".into());
        }
        for (name, value) in [
            ("sidebar width", self.sidebar_width),
            ("right width", self.right_width),
            ("chat font size", self.chat_font_size),
            ("input font size", self.input_font_size),
            ("agent font size", self.agent_font_size),
            ("user font size", self.user_font_size),
        ] {
            if !value.is_finite() || value <= 0.0 {
                return Err(format!("{name} must be a positive finite number"));
            }
        }
        if !(0..=1).contains(&self.right_tab) {
            return Err(format!("right tab {} is out of range", self.right_tab));
        }
        if self.thinking_lines == 0 || self.tool_lines == 0 {
            return Err("visible line defaults must be positive".into());
        }
        Ok(())
    }
}

/// Host-enforced safety limits. Unlike [`UiSettings`], these are policy that
/// the controller, the desktop app and the headless host all apply.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PolicySettings {
    #[serde(default = "default_max_subagents")]
    pub max_subagents: usize,
}

fn default_max_subagents() -> usize {
    DEFAULT_MAX_SUBAGENTS
}

impl Default for PolicySettings {
    fn default() -> Self {
        Self {
            max_subagents: DEFAULT_MAX_SUBAGENTS,
        }
    }
}

impl PolicySettings {
    #[must_use]
    pub fn valid_max_subagents(limit: usize) -> bool {
        (MIN_MAX_SUBAGENTS..=MAX_MAX_SUBAGENTS).contains(&limit)
    }

    pub fn validate_max_subagents(limit: usize) -> Result<(), String> {
        if Self::valid_max_subagents(limit) {
            Ok(())
        } else {
            Err(format!(
                "max subagents {limit} must be {MIN_MAX_SUBAGENTS}..={MAX_MAX_SUBAGENTS}"
            ))
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        Self::validate_max_subagents(self.max_subagents)
    }
}

/// Launch configuration for one stable adapter identity. Derived paths and
/// status are not persisted.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentSetting {
    pub id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// Kept for profiles archived in older app versions.
    pub archived: bool,
    pub enabled: bool,
    pub command: String,
    pub args: String,
    pub env: String,
}

impl AgentSetting {
    pub fn is_enabled(&self) -> bool {
        self.enabled && !self.archived
    }
}

/// All configurable adapters, keyed by stable ID in `id`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentSettings {
    pub agents: Vec<AgentSetting>,
    // Prevent legacy IDs from falling back to PATH after explicit deletion.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub removed_builtins: Vec<AgentId>,
}

impl AgentSettings {
    pub fn get(&self, agent: AgentId) -> Option<&AgentSetting> {
        let id = agent.as_str();
        self.agents.iter().find(|setting| setting.id == id)
    }

    pub fn ids(&self) -> impl Iterator<Item = AgentId> + '_ {
        self.agents
            .iter()
            .filter_map(|setting| AgentId::parse(&setting.id))
    }

    pub fn is_missing(&self, agent: AgentId) -> bool {
        if agent.is_profile() {
            self.get(agent).is_none()
        } else {
            self.removed_builtins.contains(&agent)
        }
    }

    pub fn name(&self, agent: AgentId) -> &str {
        self.get(agent)
            .map(|setting| setting.name.trim())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| agent.display_name())
    }

    pub fn available_for_new(&self, agent: AgentId) -> bool {
        self.get(agent)
            .map_or_else(|| !self.is_missing(agent), AgentSetting::is_enabled)
    }

    pub fn validate(&self) -> Result<(), String> {
        let mut ids = HashSet::new();
        for agent in &self.agents {
            if agent.id.trim().is_empty() {
                return Err("agent id must not be empty".into());
            }
            if !ids.insert(agent.id.as_str()) {
                return Err(format!("duplicate agent id {}", agent.id));
            }
        }
        Ok(())
    }
}
