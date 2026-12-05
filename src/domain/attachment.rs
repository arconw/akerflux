use super::Screenshot;
use serde::{Deserialize, Serialize};
use std::{path::PathBuf, sync::Arc};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    pub marker: String,
    pub content: AttachmentContent,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum AttachmentContent {
    Image(Screenshot),
    File(PathBuf),
    Text(Arc<str>),
}

impl Attachment {
    pub(crate) const MAX_INLINE_TEXT_BYTES: usize = 256 * 1024;

    pub(crate) fn is_in(&self, text: &str) -> bool {
        !self.marker.is_empty() && text.contains(&self.marker)
    }

    pub(crate) fn image(&self) -> Option<&Screenshot> {
        match &self.content {
            AttachmentContent::Image(image) => Some(image),
            _ => None,
        }
    }
}

pub(crate) enum PromptPart<'a> {
    Text(&'a str),
    Attachment(&'a Attachment),
}

pub(crate) fn prompt_parts<'a>(
    text: &'a str,
    attachments: &'a [Attachment],
) -> Vec<PromptPart<'a>> {
    let mut positions = attachments
        .iter()
        .filter(|item| !item.marker.is_empty())
        .filter_map(|item| text.find(&item.marker).map(|pos| (pos, item)))
        .collect::<Vec<_>>();
    positions.sort_unstable_by_key(|(pos, _)| *pos);
    let mut parts = Vec::new();
    let mut cursor = 0;
    for (pos, item) in positions {
        if pos < cursor {
            continue;
        }
        if cursor < pos {
            parts.push(PromptPart::Text(&text[cursor..pos]));
        }
        parts.push(PromptPart::Attachment(item));
        cursor = pos + item.marker.len();
    }
    if cursor < text.len() {
        parts.push(PromptPart::Text(&text[cursor..]));
    }
    parts
}

pub(crate) fn expanded_text(text: &str, attachments: &[Attachment], file_paths: bool) -> String {
    let mut expanded = String::new();
    for part in prompt_parts(text, attachments) {
        match part {
            PromptPart::Text(text) => expanded.push_str(text),
            PromptPart::Attachment(item) => match &item.content {
                AttachmentContent::Text(text) => expanded.push_str(text),
                AttachmentContent::File(path) if file_paths => {
                    expanded.push_str(&path.to_string_lossy());
                }
                _ => expanded.push_str(&item.marker),
            },
        }
    }
    expanded
}
