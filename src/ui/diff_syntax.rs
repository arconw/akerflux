use crate::git_diff::{DiffFile, LineKind};
use slint::{Model, ModelRc, VecModel};
use std::path::Path;
use std::sync::LazyLock;
use std::sync::mpsc::{self, Receiver};
use syntect::parsing::{ParseState, Scope, ScopeStack, SyntaxSet};

static SYNTAXES: LazyLock<SyntaxSet> = LazyLock::new(SyntaxSet::load_defaults_newlines);
static SCOPES: LazyLock<Vec<(Scope, i32)>> = LazyLock::new(|| {
    [
        ("comment", 1),
        ("string", 2),
        ("keyword", 3),
        ("storage", 3),
        ("constant", 4),
        ("entity.name", 5),
        ("support.type", 5),
        ("variable.language", 4),
    ]
    .into_iter()
    .map(|(name, kind)| (Scope::new(name).expect("syntax scope"), kind))
    .collect()
});

type Tokens = Vec<Vec<super::DiffToken>>;

/// Colors shown lines from a worker thread. A large diff can take a
/// second to highlight, so its lines appear first and get their colors as files
/// finish.
pub(super) struct Job {
    waiting: Vec<Option<ModelRc<super::DiffLine>>>,
    results: Receiver<(usize, Tokens)>,
}

impl Job {
    pub(super) fn start(files: Vec<(DiffFile, ModelRc<super::DiffLine>)>) -> Option<Self> {
        if files.is_empty() {
            return None;
        }
        let (files, waiting): (Vec<_>, Vec<_>) =
            files.into_iter().map(|(file, lines)| (file, Some(lines))).unzip();
        let (send, results) = mpsc::channel();
        std::thread::Builder::new()
            .name("akerflux-diff-syntax".into())
            .spawn(move || {
                for (index, file) in files.iter().enumerate() {
                    if send.send((index, highlight(file))).is_err() {
                        return;
                    }
                }
            })
            .ok()?;
        Some(Self { waiting, results })
    }

    pub(super) fn waits_for(&self, lines: &ModelRc<super::DiffLine>) -> bool {
        self.waiting.iter().flatten().any(|waiting| waiting == lines)
    }

    pub(super) fn apply(&mut self) {
        while let Ok((index, tokens)) = self.results.try_recv() {
            let Some(lines) = self.waiting[index].take() else { continue };
            for (row, tokens) in tokens.into_iter().enumerate() {
                if !tokens.is_empty() && let Some(mut line) = lines.row_data(row) {
                    line.tokens = ModelRc::new(VecModel::from(tokens));
                    lines.set_row_data(row, line);
                }
            }
        }
    }
}

pub(super) fn highlight(file: &DiffFile) -> Tokens {
    let path = Path::new(&file.path);
    let syntax = path
        .file_name()
        .and_then(|part| part.to_str())
        .and_then(|name| SYNTAXES.find_syntax_by_extension(name))
        .or_else(|| {
            path.extension()
                .and_then(|part| part.to_str())
                .and_then(|ext| SYNTAXES.find_syntax_by_extension(ext))
        })
        .or_else(|| {
            file.lines
                .first()
                .and_then(|line| SYNTAXES.find_syntax_by_first_line(&line.text))
        });
    let Some(syntax) = syntax.filter(|_| !file.binary) else {
        return Vec::new();
    };
    let fresh = || (ParseState::new(syntax), ScopeStack::new());
    let mut before = fresh();
    let mut after = fresh();
    file.lines
        .iter()
        .map(|line| {
            let state = match line.kind {
                LineKind::Hunk => {
                    before = fresh();
                    after = fresh();
                    return Vec::new();
                }
                LineKind::Removed => &mut before,
                LineKind::Context | LineKind::Added => &mut after,
            };
            let text = format!("{}\n", line.text);
            let mut tokens = spans(&text, state);
            if line.kind == LineKind::Context {
                spans(&text, &mut before);
            }
            if line.text.contains('\t') || tokens.iter().all(|token| token.kind == 0) {
                tokens.clear();
            }
            tokens
        })
        .collect()
}

fn spans(text: &str, state: &mut (ParseState, ScopeStack)) -> Vec<super::DiffToken> {
    let Ok(changes) = state.0.parse_line(text, &SYNTAXES) else {
        return Vec::new();
    };
    let mut tokens = Vec::new();
    let end = text.len() - 1;
    let mut start = 0;
    for (offset, operation) in changes {
        let offset = offset.min(end);
        if let Some(segment) = text
            .get(start..offset)
            .filter(|segment| !segment.is_empty())
        {
            tokens.push(token(segment, &state.1));
        }
        if state.1.apply(&operation).is_err() {
            return Vec::new();
        }
        start = offset;
    }
    if let Some(segment) = text.get(start..end).filter(|segment| !segment.is_empty()) {
        tokens.push(token(segment, &state.1));
    }
    tokens
}

fn token(text: &str, stack: &ScopeStack) -> super::DiffToken {
    let kind = stack
        .as_slice()
        .iter()
        .rev()
        .find_map(|scope| {
            SCOPES
                .iter()
                .find(|(prefix, _)| prefix.is_prefix_of(*scope))
                .map(|(_, kind)| *kind)
        })
        .unwrap_or_default();
    super::DiffToken {
        text: text.into(),
        kind,
    }
}
