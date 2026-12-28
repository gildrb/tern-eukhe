use std::io::{self, BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Command, Stdio};

use crate::protocol::CommandInfo;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionKind {
    Command,
    File,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionItem {
    pub value: String,
    pub label: String,
    pub detail: String,
    pub insert: String,
    pub kind: CompletionKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionState {
    pub prefix: String,
    pub start: usize,
    pub end: usize,
    pub items: Vec<CompletionItem>,
    pub selected: usize,
}

impl CompletionState {
    fn new(query: &str, cursor: usize, items: Vec<CompletionItem>) -> Option<Self> {
        (!items.is_empty()).then(|| Self {
            prefix: query.to_owned(),
            start: cursor - query.chars().count() - 1,
            end: cursor,
            items,
            selected: 0,
        })
    }

    pub(crate) fn from_files(
        query: &str,
        cursor: usize,
        files: impl IntoIterator<Item = String>,
    ) -> Option<Self> {
        let items = files
            .into_iter()
            .map(|name| Source::File.item(name))
            .collect();
        Self::new(query, cursor, items)
    }

    pub fn selected_item(&self) -> Option<&CompletionItem> {
        self.items.get(self.selected)
    }

    pub fn move_selection(&mut self, delta: isize) {
        if self.items.is_empty() {
            return;
        }
        let last = self.items.len() - 1;
        self.selected = self.selected.saturating_add_signed(delta).min(last);
    }
}

pub struct CommandSpec {
    pub name: &'static str,
    pub description: &'static str,
    pub argument: Option<&'static str>,
    pub aliases: &'static [&'static str],
}

pub const COMMANDS: &[CommandSpec] = &[
    CommandSpec {
        name: "model",
        description: "Choose a model",
        argument: Some("[search]"),
        aliases: &["models"],
    },
    CommandSpec {
        name: "context",
        description: "Show session context",
        argument: None,
        aliases: &[],
    },
    CommandSpec {
        name: "usage",
        description: "Show token usage and cost",
        argument: None,
        aliases: &[],
    },
    CommandSpec {
        name: "help",
        description: "Show commands and keyboard shortcuts",
        argument: None,
        aliases: &["keys", "hotkeys"],
    },
    CommandSpec {
        name: "clear",
        description: "Clear the display without starting a new session",
        argument: None,
        aliases: &[],
    },
    CommandSpec {
        name: "new",
        description: "Start a new session",
        argument: None,
        aliases: &[],
    },
    CommandSpec {
        name: "compact",
        description: "Compact the session context",
        argument: None,
        aliases: &[],
    },
    CommandSpec {
        name: "thinking",
        description: "Change the reasoning level",
        argument: Some("[level]"),
        aliases: &["effort"],
    },
    CommandSpec {
        name: "quit",
        description: "Quit Eukhe",
        argument: None,
        aliases: &["exit"],
    },
    CommandSpec {
        name: "refine",
        description: "Refine notes, skills and memory",
        argument: Some("[--global] [instructions|rollback <id>]"),
        aliases: &[],
    },
    CommandSpec {
        name: "rules",
        description: "Turn a complaint into a rule",
        argument: Some("[--global] <complaint>"),
        aliases: &[],
    },
    CommandSpec {
        name: "auto",
        description: "Toggle autonomous mode, or start it on a task",
        argument: Some("[on|off|status|<task>]"),
        aliases: &["autonomous"],
    },
    CommandSpec {
        name: "accept",
        description: "Set or view the acceptance checks",
        argument: Some("[status|clear|cmd|judge|until|intent|returns]"),
        aliases: &[],
    },
    CommandSpec {
        name: "remind",
        description: "Add a reminder for the next continuation",
        argument: Some("<text>"),
        aliases: &[],
    },
    CommandSpec {
        name: "force",
        description: "Force the next requests to call a tool",
        argument: Some("<tool> [--tries <n>]"),
        aliases: &[],
    },
    CommandSpec {
        name: "dynamic-workflow",
        description: "Plan and run a multi-agent workflow script",
        argument: Some("[--size small|medium|large] <request>"),
        aliases: &["workflow", "wf"],
    },
    CommandSpec {
        name: "loop",
        description: "Repeat a prompt after each turn",
        argument: Some("[count|duration] [prompt]"),
        aliases: &[],
    },
    CommandSpec {
        name: "autoresearch",
        description: "Run an autonomous experiment loop toward a goal",
        argument: Some("<goal>|off|status|clear"),
        aliases: &["research"],
    },
];

pub fn suggestions(
    text: &str,
    cursor: usize,
    dynamic_commands: &[CommandInfo],
    files: &[String],
) -> Option<CompletionState> {
    let mut chars = text.char_indices();
    chars.nth(cursor.checked_sub(1)?)?;
    suggestions_for(
        token(&text[..chars.offset()])?,
        cursor,
        dynamic_commands,
        files,
    )
}

pub(crate) fn token(before: &str) -> Option<(CompletionKind, &str)> {
    let token = before.rsplit(char::is_whitespace).next()?;
    match token.as_bytes().first()? {
        b'/' if !token[1..].contains('/') => Some((CompletionKind::Command, &token[1..])),
        b'@' if !token[1..].contains('@') => Some((CompletionKind::File, &token[1..])),
        _ => None,
    }
}

pub(crate) fn suggestions_for(
    (kind, query): (CompletionKind, &str),
    cursor: usize,
    dynamic_commands: &[CommandInfo],
    files: &[String],
) -> Option<CompletionState> {
    let items = match kind {
        CompletionKind::Command => command_items(query, dynamic_commands)?,
        CompletionKind::File => file_items(query, files),
    };
    CompletionState::new(query, cursor, items)
}

enum Source<'a> {
    Command(&'static CommandSpec),
    Alias(&'static CommandSpec),
    Dynamic(&'a CommandInfo),
    File,
}

impl Source<'_> {
    fn item(self, name: String) -> CompletionItem {
        let (kind, marker, detail) = match self {
            Self::Command(command) => {
                let detail = match command.argument {
                    Some(argument) => format!("{}  {argument}", command.description),
                    None => command.description.to_owned(),
                };
                (CompletionKind::Command, '/', detail)
            }
            Self::Alias(command) => (
                CompletionKind::Command,
                '/',
                format!("Alias for /{}: {}", command.name, command.description),
            ),
            Self::Dynamic(command) => {
                let description = command.description.as_deref().unwrap_or_default();
                let detail = match command.source.as_deref() {
                    Some(source) if !source.is_empty() => format!("[{source}] {description}"),
                    _ => description.to_owned(),
                };
                (CompletionKind::Command, '/', detail)
            }
            Self::File => (CompletionKind::File, '@', "file".to_owned()),
        };
        CompletionItem {
            label: name.clone(),
            detail,
            insert: format!("{marker}{name} "),
            value: name,
            kind,
        }
    }
}

fn command_items(query: &str, dynamic: &[CommandInfo]) -> Option<Vec<CompletionItem>> {
    let builtins = COMMANDS.iter().flat_map(|command| {
        std::iter::once((command.name, Source::Command(command))).chain(
            command
                .aliases
                .iter()
                .map(move |&name| (name, Source::Alias(command))),
        )
    });
    let extra = dynamic
        .iter()
        .filter(|command| !command.name.is_empty())
        .map(|command| (command.name.as_str(), Source::Dynamic(command)));
    let mut ranked = Ranked::new(query, 80);
    for (name, source) in builtins.chain(extra) {
        if query == name {
            return None;
        }
        if ranked.full_of_prefixes()
            && !matches!(
                ranked.matches.last().map(|m| &m.source),
                Some(Source::Alias(_))
            )
        {
            continue;
        }
        ranked.consider(name, source);
    }
    Some(ranked.items())
}

fn file_items(query: &str, files: &[String]) -> Vec<CompletionItem> {
    let mut ranked = Ranked::new(query, 60);
    for file in files {
        ranked.consider(file, Source::File);
        if ranked.full_of_prefixes() {
            break;
        }
    }
    ranked.items()
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Score {
    Prefix,
    Substring(usize),
    Subsequence(usize),
}

struct Match<'a> {
    key: (Score, u8),
    name: &'a str,
    source: Source<'a>,
}

struct Ranked<'a> {
    query: String,
    folded: String,
    limit: usize,
    matches: Vec<Match<'a>>,
}

impl<'a> Ranked<'a> {
    fn new(query: &str, limit: usize) -> Self {
        Self {
            query: query.chars().flat_map(char::to_lowercase).collect(),
            folded: String::new(),
            limit,
            matches: Vec::new(),
        }
    }

    fn full_of_prefixes(&self) -> bool {
        self.matches.len() == self.limit
            && self
                .matches
                .last()
                .is_some_and(|m| m.key.0 == Score::Prefix)
    }

    fn consider(&mut self, name: &'a str, source: Source<'a>) {
        let Some(score) = self.score(name) else {
            return;
        };
        let priority = match source {
            Source::Command(_) | Source::File => 0,
            Source::Dynamic(_) => 1,
            Source::Alias(_) => 2,
        };
        let key = (score, priority);
        let index = self.matches.partition_point(|m| m.key <= key);
        if index == self.limit
            || matches!(source, Source::Dynamic(_)) && self.matches.iter().any(|m| m.name == name)
        {
            return;
        }
        if self.matches.len() == self.limit {
            self.matches.pop();
        }
        self.matches.insert(index, Match { key, name, source });
    }

    fn score(&mut self, name: &str) -> Option<Score> {
        if self.query.is_empty() {
            return Some(Score::Prefix);
        }
        let candidate = if name.chars().any(char::is_uppercase) {
            self.folded.clear();
            self.folded
                .extend(name.chars().flat_map(char::to_lowercase));
            self.folded.as_str()
        } else {
            name
        };
        match candidate.find(&self.query) {
            Some(0) => Some(Score::Prefix),
            Some(index) => Some(Score::Substring(index)),
            None => {
                let mut chars = candidate.chars();
                let skipped = self.query.chars().try_fold(0, |total, wanted| {
                    chars.position(|ch| ch == wanted).map(|pos| total + pos)
                })?;
                Some(Score::Subsequence(skipped))
            }
        }
    }

    fn items(self) -> Vec<CompletionItem> {
        self.matches
            .into_iter()
            .map(|m| m.source.item(m.name.to_owned()))
            .collect()
    }
}

const FILE_LIMIT: usize = 4000;
const ENTRY_LIMIT: usize = FILE_LIMIT * 4;
const GIT_BYTE_LIMIT: u64 = 4 * 1024 * 1024;

pub fn load_workspace_files(cwd: &str) -> Vec<String> {
    git_files(cwd).unwrap_or_else(|| {
        let root = Path::new(cwd);
        let mut files = Vec::new();
        let mut remaining = ENTRY_LIMIT;
        walk_files(root, root, 4, &mut remaining, &mut files);
        files.sort_unstable();
        files
    })
}

fn git_files(cwd: &str) -> Option<Vec<String>> {
    let mut child = Command::new("git")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_COMMON_DIR")
        .arg("-C")
        .arg(cwd)
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let result = read_git_paths(BufReader::new(child.stdout.take()?).take(GIT_BYTE_LIMIT));
    let status = child.wait().ok()?;
    let (files, capped) = result.ok()?;
    (status.success() || capped).then_some(files)
}

fn read_git_paths(mut reader: io::Take<impl BufRead>) -> io::Result<(Vec<String>, bool)> {
    let mut files = Vec::new();
    let mut buffer = Vec::new();
    while files.len() < FILE_LIMIT {
        buffer.clear();
        reader.read_until(0, &mut buffer)?;
        let Some(path) = buffer.strip_suffix(&[0]) else {
            break;
        };
        if let Ok(name) = std::str::from_utf8(path) {
            if !name.is_empty() {
                files.push(name.to_owned());
            }
        }
    }
    let capped = files.len() == FILE_LIMIT || reader.limit() == 0;
    Ok((files, capped))
}

fn walk_files(
    root: &Path,
    dir: &Path,
    depth: usize,
    remaining: &mut usize,
    files: &mut Vec<String>,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries {
        if *remaining == 0 || files.len() == FILE_LIMIT {
            break;
        }
        *remaining -= 1;
        let Ok(entry) = entry else { continue };
        let name = entry.file_name();
        if name.as_encoded_bytes().starts_with(b".") || name == "target" || name == "node_modules" {
            continue;
        }
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if kind.is_dir() && depth > 0 {
            walk_files(root, &path, depth - 1, remaining, files);
        } else if kind.is_file() {
            if let Some(name) = path.strip_prefix(root).ok().and_then(Path::to_str) {
                files.push(name.to_owned());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_commands_release_enter_even_when_other_names_share_the_prefix() {
        let dynamic = [CommandInfo {
            name: "model-list".into(),
            ..CommandInfo::default()
        }];
        for token in ["/model", "/models", "/auto", "/wf", "/model-list"] {
            assert!(suggestions(token, token.len(), &dynamic, &[]).is_none());
        }
    }

    #[test]
    fn canonical_dynamic_and_alias_prefixes_precede_fuzzy_matches_without_duplicates(
    ) -> Result<(), &'static str> {
        let dynamic = ["model", "more", "more", "models"].map(|name| CommandInfo {
            name: name.into(),
            ..CommandInfo::default()
        });
        let state = suggestions("/mo", 3, &dynamic, &[]).ok_or("missing /mo suggestions")?;
        let names: Vec<_> = state.items.iter().map(|item| item.value.as_str()).collect();
        assert!(names.starts_with(&["model", "more", "models"]));
        assert_eq!(names.iter().filter(|&&name| name == "models").count(), 1);
        assert!(state
            .items
            .iter()
            .all(|item| item.kind == CompletionKind::Command));
        Ok(())
    }

    #[test]
    fn midline_tokens_use_character_offsets_and_stop_at_the_caret() -> Result<(), &'static str> {
        let state = suggestions("東 λ /mo later", 7, &[], &[]).ok_or("missing /mo")?;
        assert_eq!((state.start, state.end), (4, 7));
        assert_eq!(state.items[0].insert, "/model ");
        let files = vec!["src/École.rs".to_owned()];
        let state = suggestions("東 @éc later", 5, &[], &files).ok_or("missing @éc")?;
        assert_eq!((state.start, state.end), (2, 5));
        assert_eq!(state.items[0].insert, "@src/École.rs ");
        assert!(suggestions("東 /mo", 6, &[], &[]).is_none());
        assert!(suggestions("plain /src/mo", 13, &[], &[]).is_none());
        assert!(suggestions("hello world", 11, &[], &[]).is_none());
        Ok(())
    }

    #[test]
    fn late_prefix_displaces_only_the_last_tied_file() -> Result<(), &'static str> {
        let mut files: Vec<_> = (0..100).map(|n| format!("main/{n}")).collect();
        files.push("ain.rs".to_owned());
        let state = suggestions("@ain", 4, &[], &files).ok_or("missing @ain")?;
        assert_eq!(state.items[0].value, "ain.rs");
        assert_eq!(state.items[1].value, "main/0");
        assert_eq!(
            state.items.last().map(|item| item.value.as_str()),
            Some("main/58")
        );
        Ok(())
    }

    #[test]
    fn bounded_git_stream_never_offers_a_truncated_path() -> io::Result<()> {
        let input = b"one\ntwo\0partial.rs\0".as_slice();
        let (files, capped) = read_git_paths(input.take(12))?;
        assert!(capped);
        assert_eq!(files, ["one\ntwo"]);
        Ok(())
    }
}
