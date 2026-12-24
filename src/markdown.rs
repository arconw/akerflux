//! Markdown block parsing for the chat view.
//!
//! Inline content is normalized to the CommonMark subset supported by Slint's
//! `StyledText`; tables, headings, quotes, rules and code blocks retain their
//! structure so one unsupported block never turns the whole message into raw
//! Markdown.

use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

/// Prefix of a link that shows a local file in the file manager.
pub(crate) const SHOW_IN_FOLDER: &str = "akerflux-show-in-folder:";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Alignment {
    None,
    Left,
    Center,
    Right,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableRow {
    pub header: bool,
    pub cells: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Block {
    Text(String),
    ListItem(String),
    Heading {
        level: u8,
        text: String,
    },
    Quote(String),
    Code {
        language: String,
        text: String,
    },
    Table {
        alignments: Vec<Alignment>,
        rows: Vec<TableRow>,
    },
    Rule,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Root {
    Paragraph,
    Heading(u8),
    Quote,
    List,
}

#[derive(Debug)]
struct ListContext {
    ordered: bool,
    next: u64,
    indent: usize,
}

#[derive(Debug)]
struct InlineBlock {
    root: Root,
    text: String,
    lists: Vec<ListContext>,
}

#[derive(Debug, Default)]
struct RowBuilder {
    header: bool,
    cells: Vec<String>,
}

#[derive(Debug, Default)]
struct TableBuilder {
    alignments: Vec<Alignment>,
    rows: Vec<TableRow>,
    row: Option<RowBuilder>,
    cell: Option<String>,
    in_head: bool,
}

impl TableBuilder {
    fn begin_row(&mut self, header: bool) {
        self.finish_row();
        self.row = Some(RowBuilder {
            header,
            ..RowBuilder::default()
        });
    }

    fn finish_row(&mut self) {
        if let Some(row) = self.row.take() {
            self.rows.push(TableRow {
                header: row.header,
                cells: row.cells,
            });
        }
    }
}

#[derive(Debug)]
enum Current {
    Inline(InlineBlock),
    Code { language: String, text: String },
    Table(TableBuilder),
}

#[derive(Debug)]
struct LinkState {
    destination: String,
    image: bool,
    start: usize,
}

#[derive(Debug, Default)]
struct Renderer {
    blocks: Vec<Block>,
    current: Option<Current>,
    suspended_inline: Option<InlineBlock>,
    quote_depth: usize,
    links: Vec<LinkState>,
}

impl Renderer {
    fn inline_mut(&mut self) -> Option<&mut String> {
        match self.current.as_mut() {
            Some(Current::Inline(block)) => Some(&mut block.text),
            Some(Current::Table(table)) => table.cell.as_mut(),
            _ => None,
        }
    }

    fn inline_len(&mut self) -> usize {
        self.inline_mut().map_or(0, |text| text.len())
    }

    fn append_inline(&mut self, text: &str) {
        if let Some(current) = self.inline_mut() {
            current.push_str(text);
        }
    }

    fn append_escaped(&mut self, text: &str) {
        let escaped = escape_inline(text);
        self.append_inline(&escaped);
    }

    fn start_inline(&mut self, root: Root) {
        if self.current.is_none() {
            self.current = Some(Current::Inline(InlineBlock {
                root,
                text: String::new(),
                lists: Vec::new(),
            }));
        }
    }

    fn finish_inline(&mut self, root: Root) {
        let matches = matches!(
            self.current.as_ref(),
            Some(Current::Inline(block)) if block.root == root
        );
        if !matches {
            return;
        }
        let Some(Current::Inline(block)) = self.current.take() else {
            return;
        };
        self.push_inline(block.root, &block.text);
    }

    fn push_inline(&mut self, root: Root, text: &str) {
        let text = text.trim_end().to_owned();
        if text.is_empty() {
            return;
        }
        self.blocks.push(match root {
            Root::Paragraph => Block::Text(text),
            Root::List => Block::ListItem(text),
            Root::Heading(level) => Block::Heading { level, text },
            Root::Quote => Block::Quote(text),
        });
    }

    fn split_inline(&mut self) {
        if let Some(Current::Inline(block)) = self.current.as_mut() {
            let root = block.root;
            let text = std::mem::take(&mut block.text);
            self.push_inline(root, &text);
        }
    }

    fn start_structured_block(&mut self, block: Current) {
        self.split_inline();
        if let Some(Current::Inline(inline)) = self.current.take() {
            self.suspended_inline = Some(inline);
        }
        self.current = Some(block);
    }

    fn start_list(&mut self, first: Option<u64>) {
        self.start_inline(Root::List);
        let Some(Current::Inline(block)) = self.current.as_mut() else {
            return;
        };
        if !block.text.is_empty() && !block.text.ends_with('\n') {
            block.text.push('\n');
        }
        let indent = block.lists.last().map_or(0, |list| list.indent + 2);
        block.lists.push(ListContext {
            ordered: first.is_some(),
            next: first.unwrap_or(1),
            indent,
        });
    }

    fn end_list(&mut self) {
        let outermost = match self.current.as_mut() {
            Some(Current::Inline(block)) => {
                block.lists.pop();
                block.lists.is_empty() && block.root == Root::List
            }
            _ => false,
        };
        if outermost {
            self.finish_inline(Root::List);
        }
    }

    fn start_item(&mut self) {
        let Some(Current::Inline(block)) = self.current.as_mut() else {
            return;
        };
        if !block.text.is_empty() && !block.text.ends_with('\n') {
            block.text.push('\n');
        }
        let Some(list) = block.lists.last_mut() else {
            return;
        };
        for _ in 0..list.indent {
            block.text.push(' ');
        }
        if list.ordered {
            block.text.push_str(&format!("{}. ", list.next));
            list.next = list.next.saturating_add(1);
        } else {
            block.text.push_str("- ");
        }
    }

    fn line_break(&mut self) {
        let indent = match self.current.as_ref() {
            Some(Current::Inline(block)) => block.lists.last().map_or(0, |list| list.indent + 2),
            _ => 0,
        };
        self.append_inline("\n");
        for _ in 0..indent {
            self.append_inline(" ");
        }
    }

    fn start_link(&mut self, destination: &str, image: bool) {
        let start = self.inline_len();
        self.append_inline("[");
        self.links.push(LinkState {
            destination: destination.to_owned(),
            image,
            start,
        });
    }

    fn end_link(&mut self) {
        let Some(link) = self.links.pop() else {
            return;
        };
        if link.image && self.inline_len() == link.start + 1 {
            self.append_inline("Image");
        }
        self.append_inline("](");
        let destination = escape_destination(&link.destination);
        self.append_inline(&destination);
        self.append_inline(")");
        if self.links.is_empty() && is_local_media(&link.destination) {
            self.append_inline(&format!(" · [Show in folder]({SHOW_IN_FOLDER}{destination})"));
        }
    }

    fn event(&mut self, event: Event<'_>) {
        match event {
            Event::Start(tag) => match tag {
                Tag::Paragraph => self.start_inline(Root::Paragraph),
                Tag::Heading { level, .. } => {
                    self.start_inline(Root::Heading(heading_level(level)))
                }
                Tag::BlockQuote(_) => {
                    self.quote_depth += 1;
                    self.start_inline(Root::Quote);
                }
                Tag::List(first) => self.start_list(first),
                Tag::Item => self.start_item(),
                Tag::CodeBlock(kind) => {
                    let language = match kind {
                        CodeBlockKind::Fenced(language) => language.to_string(),
                        CodeBlockKind::Indented => String::new(),
                    };
                    self.start_structured_block(Current::Code {
                        language,
                        text: String::new(),
                    });
                }
                Tag::Table(alignments) => {
                    self.start_structured_block(Current::Table(TableBuilder {
                        alignments: alignments.iter().copied().map(alignment).collect(),
                        ..TableBuilder::default()
                    }));
                }
                Tag::TableHead => {
                    if let Some(Current::Table(table)) = self.current.as_mut() {
                        table.in_head = true;
                        table.begin_row(true);
                    }
                }
                Tag::TableRow => {
                    if let Some(Current::Table(table)) = self.current.as_mut()
                        && table.row.is_none()
                    {
                        table.begin_row(table.in_head);
                    }
                }
                Tag::TableCell => {
                    if let Some(Current::Table(table)) = self.current.as_mut() {
                        table.cell = Some(String::new());
                    }
                }
                Tag::Emphasis => self.append_inline("*"),
                Tag::Strong => self.append_inline("**"),
                Tag::Strikethrough => self.append_inline("~~"),
                Tag::Link { dest_url, .. } => self.start_link(&dest_url, false),
                Tag::Image { dest_url, .. } => self.start_link(&dest_url, true),
                Tag::HtmlBlock => self.start_inline(Root::Paragraph),
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Paragraph => {
                    let quote = matches!(
                        self.current.as_ref(),
                        Some(Current::Inline(block)) if block.root == Root::Quote
                    );
                    if quote {
                        self.append_inline("\n\n");
                    } else {
                        self.finish_inline(Root::Paragraph);
                    }
                }
                TagEnd::Heading(_) => {
                    let root = match self.current.as_ref() {
                        Some(Current::Inline(block)) => Some(block.root),
                        _ => None,
                    };
                    if let Some(root @ Root::Heading(_)) = root {
                        self.finish_inline(root);
                    }
                }
                TagEnd::BlockQuote(_) => {
                    self.quote_depth -= 1;
                    if self.quote_depth == 0 {
                        self.finish_inline(Root::Quote);
                    }
                }
                TagEnd::List(_) => self.end_list(),
                TagEnd::Item => {
                    if matches!(self.current.as_ref(), Some(Current::Inline(block))
                        if block.root == Root::List && block.lists.len() == 1)
                    {
                        self.split_inline();
                    }
                }
                TagEnd::CodeBlock => {
                    if let Some(Current::Code { language, text }) = self.current.take() {
                        self.blocks.push(Block::Code {
                            language,
                            text: text.strip_suffix('\n').unwrap_or(&text).to_owned(),
                        });
                    }
                    self.current = self.suspended_inline.take().map(Current::Inline);
                }
                TagEnd::TableHead => {
                    if let Some(Current::Table(table)) = self.current.as_mut() {
                        table.finish_row();
                        table.in_head = false;
                    }
                }
                TagEnd::TableRow => {
                    if let Some(Current::Table(table)) = self.current.as_mut() {
                        table.finish_row();
                    }
                }
                TagEnd::TableCell => {
                    if let Some(Current::Table(table)) = self.current.as_mut()
                        && let Some(cell) = table.cell.take()
                        && let Some(row) = table.row.as_mut()
                    {
                        row.cells.push(cell);
                    }
                }
                TagEnd::Table => {
                    if let Some(Current::Table(mut table)) = self.current.take() {
                        table.finish_row();
                        self.blocks.push(Block::Table {
                            alignments: table.alignments,
                            rows: table.rows,
                        });
                    }
                    self.current = self.suspended_inline.take().map(Current::Inline);
                }
                TagEnd::Emphasis => self.append_inline("*"),
                TagEnd::Strong => self.append_inline("**"),
                TagEnd::Strikethrough => self.append_inline("~~"),
                TagEnd::Link | TagEnd::Image => self.end_link(),
                TagEnd::HtmlBlock => self.finish_inline(Root::Paragraph),
                _ => {}
            },
            Event::Text(text) => {
                if let Some(Current::Code { text: code, .. }) = self.current.as_mut() {
                    code.push_str(&text);
                } else {
                    self.append_escaped(&text);
                }
            }
            Event::Code(code) => self.append_inline(&inline_code(&code)),
            Event::SoftBreak | Event::HardBreak => self.line_break(),
            Event::Rule => {
                self.split_inline();
                self.blocks.push(Block::Rule);
            }
            Event::TaskListMarker(done) => {
                self.append_inline(if done { "[x] " } else { "[ ] " });
            }
            Event::FootnoteReference(label) => {
                self.append_escaped(&format!("[{label}]"));
            }
            Event::Html(html) | Event::InlineHtml(html) => self.append_escaped(&html),
            _ => {}
        }
    }

    fn finish(mut self) -> Vec<Block> {
        match self.current.take() {
            Some(Current::Inline(block)) => {
                self.current = Some(Current::Inline(block));
                let root = match self.current.as_ref() {
                    Some(Current::Inline(block)) => block.root,
                    _ => Root::Paragraph,
                };
                self.finish_inline(root);
            }
            Some(Current::Code { language, text }) => {
                self.blocks.push(Block::Code { language, text });
            }
            Some(Current::Table(mut table)) => {
                table.finish_row();
                self.blocks.push(Block::Table {
                    alignments: table.alignments,
                    rows: table.rows,
                });
            }
            None => {}
        }
        self.blocks
    }
}

pub fn parse(markdown: &str) -> Vec<Block> {
    let mut options = Options::empty();
    options.insert(Options::ENABLE_TABLES);
    options.insert(Options::ENABLE_STRIKETHROUGH);
    options.insert(Options::ENABLE_TASKLISTS);
    let mut renderer = Renderer::default();
    for event in Parser::new_ext(markdown, options) {
        renderer.event(event);
    }
    renderer.finish()
}

fn heading_level(level: HeadingLevel) -> u8 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

fn alignment(alignment: pulldown_cmark::Alignment) -> Alignment {
    match alignment {
        pulldown_cmark::Alignment::None => Alignment::None,
        pulldown_cmark::Alignment::Left => Alignment::Left,
        pulldown_cmark::Alignment::Center => Alignment::Center,
        pulldown_cmark::Alignment::Right => Alignment::Right,
    }
}

fn escape_inline(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        if matches!(
            character,
            '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>' | '~'
        ) {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}

fn escape_destination(destination: &str) -> String {
    destination
        .replace(' ', "%20")
        .replace('(', "%28")
        .replace(')', "%29")
}

fn is_local_media(destination: &str) -> bool {
    !destination.starts_with("//")
        && std::path::Path::new(destination).is_absolute()
        && crate::git_panel::is_media_file(destination)
}

fn inline_code(code: &str) -> String {
    let mut longest = 0;
    let mut current = 0;
    for character in code.chars() {
        if character == '`' {
            current += 1;
            longest = longest.max(current);
        } else {
            current = 0;
        }
    }
    let delimiter = "`".repeat(longest + 1);
    let padding = code.starts_with(['`', ' ']) || code.ends_with(['`', ' ']);
    format!(
        "{delimiter}{}{code}{}{delimiter}",
        if padding { " " } else { "" },
        if padding { " " } else { "" }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headings_tables_and_links_keep_their_structure() {
        let blocks = parse(concat!(
            "Before **bold**.\n\n",
            "## News\n\n",
            "| Segment | What shipped |\n",
            "| :--- | ---: |\n",
            "| **Desktop** | [Ryzen](https://amd.com) |\n",
            "| Mobile | *Core Ultra* |\n\n",
            "After [source](https://example.com)."
        ));
        assert_eq!(blocks[0], Block::Text("Before **bold**.".into()));
        assert_eq!(
            blocks[1],
            Block::Heading {
                level: 2,
                text: "News".into()
            }
        );
        let Block::Table { alignments, rows } = &blocks[2] else {
            panic!("expected table")
        };
        assert_eq!(alignments, &[Alignment::Left, Alignment::Right]);
        assert_eq!(rows.len(), 3);
        assert!(rows[0].header);
        assert_eq!(rows[0].cells, ["Segment", "What shipped"]);
        assert_eq!(rows[1].cells, ["**Desktop**", "[Ryzen](https://amd.com)"]);
        assert_eq!(
            blocks[3],
            Block::Text("After [source](https://example.com).".into())
        );
    }

    #[test]
    fn code_quotes_lists_and_rules_do_not_leak_fence_syntax() {
        let blocks = parse(concat!(
            "> **Note**\n> quoted\n\n",
            "```rust\nfn main() {}\n```\n\n",
            "1. first\n2. second\n\n",
            "---\n\n",
            "- [x] done\n- [ ] next"
        ));
        assert_eq!(blocks[0], Block::Quote("**Note**\nquoted".into()));
        assert_eq!(
            blocks[1],
            Block::Code {
                language: "rust".into(),
                text: "fn main() {}".into()
            }
        );
        assert_eq!(blocks[2], Block::ListItem("1. first".into()));
        assert_eq!(blocks[3], Block::ListItem("2. second".into()));
        assert_eq!(blocks[4], Block::Rule);
        assert_eq!(blocks[5], Block::ListItem("- [x] done".into()));
        assert_eq!(blocks[6], Block::ListItem("- [ ] next".into()));
    }

    #[test]
    fn literal_markup_is_escaped_and_images_become_readable_links() {
        let blocks = parse("Literal \\*stars\\* and ![diagram](https://example.com/a.png)");
        assert_eq!(
            blocks,
            [Block::Text(
                "Literal \\*stars\\* and [diagram](https://example.com/a.png)".into()
            )]
        );
    }

    #[test]
    #[cfg(unix)]
    fn local_media_links_offer_show_in_folder() {
        assert_eq!(
            parse("Play [beep](</work/.history/my beep.WAV>) or [web](https://example.com/a.mp3)."),
            [Block::Text(
                concat!(
                    "Play [beep](/work/.history/my%20beep.WAV)",
                    " · [Show in folder](akerflux-show-in-folder:/work/.history/my%20beep.WAV)",
                    " or [web](https://example.com/a.mp3)."
                )
                .into()
            )]
        );
        for text in ["[code](/work/main.rs:4)", "[folder](/work/.history)", "[host](//host/a.mp3)"] {
            assert_eq!(parse(text), [Block::Text(text.into())]);
        }
    }

    #[test]
    fn structured_blocks_do_not_drop_surrounding_quoted_text() {
        let blocks = parse(concat!(
            "> Before code.\n>\n",
            "> ```rust\n> fn example() {}\n> ```\n>\n",
            "> > Nested quote.\n>\n",
            "> After code."
        ));
        assert_eq!(
            blocks,
            [
                Block::Quote("Before code.".into()),
                Block::Code {
                    language: "rust".into(),
                    text: "fn example() {}".into(),
                },
                Block::Quote("Nested quote.\n\nAfter code.".into()),
            ]
        );
    }

    #[test]
    fn long_text_is_not_truncated() {
        let input = "Long **bold** text. ".repeat(2_000);
        let blocks = parse(&input);
        assert_eq!(blocks.len(), 1);
        let Block::Text(text) = &blocks[0] else {
            panic!("expected paragraph")
        };
        assert_eq!(text, input.trim_end());
    }
}
