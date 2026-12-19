//! Matching and navigation for searchable select popups.
//!
//! A query and an option are reduced to lowercase letters and digits. An
//! option matches when the query is a substring of its group and label
//! joined, its label, its group or its value ID. The popup renders a
//! projection built once per query or options change: the matching original
//! indices with a group header row ahead of each new group.

use slint::{Model, ModelRc, SharedString};

pub(super) fn normalize(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// `query` must already be normalized; an empty query matches everything.
fn matches_normalized(query: &str, group: &str, label: &str, id: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    let label = normalize(label);
    let group = normalize(group);
    // `group + label` lets a query span both; plain concatenation is what the
    // normalization of "group label" yields.
    format!("{group}{label}").contains(query)
        || label.contains(query)
        || group.contains(query)
        || normalize(id).contains(query)
}

#[cfg(test)]
pub(super) fn matches(query: &str, group: &str, label: &str, id: &str) -> bool {
    matches_normalized(&normalize(query), group, label, id)
}

/// A projected row: a header (`index` is -1, `group` is its text) or an
/// option with its original index.
#[derive(Debug, PartialEq)]
pub(super) struct Row {
    pub index: i32,
    pub group: String,
}

#[derive(Debug, PartialEq)]
pub(super) struct Projection {
    pub rows: Vec<Row>,
    pub items: usize,
    pub headers: usize,
}

fn text(model: &ModelRc<SharedString>, index: usize) -> SharedString {
    model.row_data(index).unwrap_or_default()
}

pub(super) fn project(
    query: &str,
    groups: &ModelRc<SharedString>,
    labels: &ModelRc<SharedString>,
    ids: &ModelRc<SharedString>,
) -> Projection {
    let query = normalize(query);
    let mut rows = Vec::new();
    let (mut items, mut headers) = (0, 0);
    let mut last = SharedString::default();
    for i in 0..labels.row_count() {
        let group = text(groups, i);
        if !matches_normalized(&query, &group, &text(labels, i), &text(ids, i)) {
            continue;
        }
        if !group.is_empty() && group != last {
            rows.push(Row {
                index: -1,
                group: group.to_string(),
            });
            headers += 1;
        }
        rows.push(Row {
            index: i as i32,
            group: String::new(),
        });
        items += 1;
        last = group;
    }
    Projection {
        rows,
        items,
        headers,
    }
}

/// Highlight after a key or a query change over the projected `visible`
/// original indices. `step` is 0 to keep `from` when it is visible (else the
/// first visible option), ±1 to move without wrapping. Returns -1 when
/// nothing is visible.
pub(super) fn step(visible: &[i32], from: i32, step: i32) -> i32 {
    let pos = visible.iter().position(|&i| i == from);
    let next = match (pos, step) {
        (Some(pos), 0) => pos,
        (None, 0) => 0,
        (Some(pos), s) if s > 0 => (pos + 1).min(visible.len() - 1),
        (Some(pos), _) => pos.saturating_sub(1),
        (None, s) if s > 0 => 0,
        (None, _) => visible.len().saturating_sub(1),
    };
    visible.get(next).copied().unwrap_or(-1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::VecModel;

    fn model(values: &[&str]) -> ModelRc<SharedString> {
        ModelRc::new(VecModel::from(
            values
                .iter()
                .map(|v| SharedString::from(*v))
                .collect::<Vec<_>>(),
        ))
    }

    fn indices(projection: &Projection) -> Vec<i32> {
        projection
            .rows
            .iter()
            .map(|row| row.index)
            .filter(|&i| i >= 0)
            .collect()
    }

    #[test]
    fn normalization_keeps_unicode_letters_and_digits_only() {
        assert_eq!(normalize("DeepSeek V4.1-Flash"), "deepseekv41flash");
        assert_eq!(normalize("Ünï Çode_ΑΒΓ 7"), "ünïçodeαβγ7");
        assert_eq!(normalize(" -./ "), "");
    }

    #[test]
    fn query_matches_label_group_id_and_their_join() {
        assert!(matches(
            "deepseek v4.1",
            "DeepSeek",
            "V4.1 Flash",
            "ds/v4.1-flash"
        ));
        assert!(matches("haiku5.5", "Anthropic", "Haiku 5.5", "haiku-5-5"));
        assert!(!matches("haiku5.5", "Anthropic", "Haiku 4.5", "haiku-4-5"));
        assert!(matches("openai", "OpenAI", "GPT-6.2 Sol", "gpt-6.2-sol"));
        // Spans the group and the label.
        assert!(matches("openai gpt6", "OpenAI", "GPT-6.2 Sol", "x"));
        assert!(matches("ds v4", "Other", "Flash", "ds/v4-flash"));
        assert!(matches("", "g", "l", "i"));
        // A punctuation-only query normalizes to nothing and keeps every option.
        assert!(matches("---", "g", "l", "i"));
    }

    #[test]
    fn projection_shows_a_header_only_for_groups_with_a_match() {
        let groups = model(&["Anthropic", "Anthropic", "DeepSeek", "OpenAI", "OpenAI"]);
        let labels = model(&["Opus", "Haiku", "V4 Flash", "Sol", "Mini"]);
        let ids = model(&["a", "b", "c", "d", "e"]);
        let all = project("", &groups, &labels, &ids);
        assert_eq!(indices(&all), [0, 1, 2, 3, 4]);
        assert_eq!((all.items, all.headers), (5, 3));
        assert_eq!(all.rows.len(), 8);
        assert_eq!(all.rows[0].index, -1);
        assert_eq!(all.rows[0].group, "Anthropic");
        let openai = project("openai", &groups, &labels, &ids);
        assert_eq!(indices(&openai), [3, 4]);
        assert_eq!((openai.items, openai.headers), (2, 1));
        let flash = project("flash", &groups, &labels, &ids);
        assert_eq!(indices(&flash), [2]);
        assert_eq!(flash.rows[0].group, "DeepSeek");
    }

    #[test]
    fn ungrouped_options_have_no_headers() {
        let groups = model(&[]);
        let labels = model(&["Opus", "Haiku"]);
        let ids = model(&["o", "h"]);
        let all = project("", &groups, &labels, &ids);
        assert_eq!((all.items, all.headers), (2, 0));
        assert_eq!(indices(&all), [0, 1]);
    }

    #[test]
    fn empty_results_have_no_rows_and_no_highlight() {
        let groups = model(&["A"]);
        let labels = model(&["Opus"]);
        let ids = model(&["opus"]);
        let none = project("gemini", &groups, &labels, &ids);
        assert!(none.rows.is_empty());
        assert_eq!((none.items, none.headers), (0, 0));
        assert_eq!(step(&[], 0, 0), -1);
        assert_eq!(step(&[], -1, 1), -1);
        assert_eq!(step(&[], -1, -1), -1);
    }

    #[test]
    fn highlight_moves_over_visible_options_and_keeps_original_indices() {
        let groups = model(&["A", "A", "B", "B"]);
        let labels = model(&["Opus", "Haiku 5", "Haiku 4", "Sol"]);
        let ids = model(&["o", "h5", "h4", "s"]);
        let hits = indices(&project("haiku", &groups, &labels, &ids));
        assert_eq!(hits, [1, 2]);
        // The highlight starts on the first hit when the old one is hidden.
        assert_eq!(step(&hits, 0, 0), 1);
        assert_eq!(step(&hits, 2, 0), 2);
        assert_eq!(step(&hits, 1, 1), 2);
        // Stops at both ends.
        assert_eq!(step(&hits, 2, 1), 2);
        assert_eq!(step(&hits, 1, -1), 1);
        assert_eq!(step(&hits, 2, -1), 1);
    }
}
