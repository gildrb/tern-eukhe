use std::sync::Arc;

use serde_json::{json, Value};
use tern_sdk::ui::{
    self, AgentStatus, Align, Anchor, ButtonVariant, ChecklistItem, ChecklistMode, ElapsedFormat,
    Gap, IconAction, ItemStatus, MeterStyle, Node, OverlaySize, Phase as ChecklistPhase,
    RuleVariant, Span, SpinnerStyle, Status, TargetKind, Text, Tone, ToolFrame, ToolPreview, View,
};
use tern_sdk::{wire::kind, Capabilities};

use crate::autocomplete::{CompletionKind, COMMANDS};
use crate::media::Image;
use crate::mobile;
use crate::model::{
    provider_label, thinking_label, App, Attachment, Block, CatalogStatus, Entry, ModelChoice,
    ModelPickerState, Msg, Overlay, Tool, ToolPhase,
};
use crate::protocol::{DiffFile, ToolDetails};

pub const EDITOR_ID: &str = "dock.composer.editor.line.input";

pub fn build_view_at(
    app: &App,
    caps: &Capabilities,
    phase: mobile::Phase,
    now_ms: u64,
) -> View<Msg> {
    let main: Vec<Node<Msg>> = if app.entries.is_empty() && !app.streaming {
        vec![welcome()]
    } else {
        transcript_nodes(app, caps, now_ms)
    };
    let dock = dock_nodes(app, caps, phase, now_ms);
    let layer: Option<Node<Msg>> = app
        .overlay
        .as_ref()
        .map(|overlay| overlay_node(app, overlay, caps, now_ms))
        .or_else(|| completion_overlay(app));
    let mut view = View::new().main(main).dock(dock);
    if let Some(layer) = layer {
        view = view.layer([layer]);
    }
    view
}

fn welcome() -> Node<Msg> {
    ui::col()
        .key("welcome")
        .role("omp.welcome")
        .align(Align::Center)
        .child(
            ui::text("One is ten thousand, if he is the best.")
                .key("quote")
                .role("omp.welcome.quote")
                .prop("wrap", "word"),
        )
        .into()
}

impl App {
    pub fn prepare_reply_previews(&mut self, mut preview: impl FnMut(&Image) -> Option<String>) {
        self.previews.retain(|_, item| {
            matches!(item, Attachment::Image { image, .. } if Arc::strong_count(image) > 1)
        });
        for image in self.entries.iter().flat_map(Entry::reply_images) {
            self.previews
                .entry(Arc::as_ptr(image) as usize)
                .or_insert_with(|| Attachment::Image {
                    image: Arc::clone(image),
                    blob: preview(image),
                });
        }
    }
}

fn reply_image(app: &App, caps: &Capabilities, image: &Arc<Image>) -> Node<Msg> {
    let key = Arc::as_ptr(image) as usize;
    let label = format!("Image  {}×{}", image.width, image.height);
    let preview: Node<Msg> = match app.previews.get(&key) {
        Some(Attachment::Image { blob: Some(id), .. }) if caps.has_kind(kind::IMAGE) => ui::image()
            .blob(id.as_str())
            .alt(&label)
            .title(label)
            .w(f64::from(image.width))
            .h(f64::from(image.height))
            .prop("max", json!({"h":"18lines"}))
            .into(),
        _ => ui::text(label).tone(Tone::Muted).into(),
    };
    ui::row()
        .align(Align::Center)
        .gap(Gap::Sm)
        .child(preview)
        .child(
            action_button(caps, "copy", "Copy image", ButtonVariant::Quiet)
                .on_click(Msg::CopyReply(key)),
        )
        .into()
}

fn transcript_nodes(app: &App, caps: &Capabilities, now_ms: u64) -> Vec<Node<Msg>> {
    let entries = &app.entries;
    let mut nodes = Vec::with_capacity(entries.len());
    let mut index = 0;
    let image_node = |image: &Arc<Image>| reply_image(app, caps, image);
    let push_tool = |nodes: &mut Vec<Node<Msg>>, row: usize, tool: &Tool| {
        nodes.push(tool_node(tool, app.tool_collapsed(tool), caps, now_ms));
        for (i, image) in tool.images.iter().enumerate() {
            nodes.push(image_node(image).key(format!("tool-image-{row}-{i}")));
        }
    };
    while index < entries.len() {
        match &entries[index] {
            Entry::User(text) => nodes.push(user_node(index, text)),
            Entry::Notice(text) => nodes.push(note_node(index, text, Tone::Muted)),
            Entry::Tool(tool) => {
                push_tool(&mut nodes, index, tool);
            }
            Entry::Assistant {
                blocks,
                streaming,
                error,
                aborted,
                started_at_ms,
                settled_at_ms,
            } => {
                let live = if *streaming {
                    blocks.iter().rposition(|block| match block {
                        Block::Thinking(text) | Block::Text(text) => !text.trim().is_empty(),
                        Block::Image(_) => false,
                    })
                } else {
                    None
                };
                if let Some(thought) = thought_reply_node(
                    index,
                    blocks,
                    live,
                    *started_at_ms,
                    *settled_at_ms,
                    caps,
                    now_ms,
                ) {
                    nodes.push(thought);
                }
                let mut next = index + 1;
                while let Some(Entry::Tool(tool)) = entries.get(next) {
                    push_tool(&mut nodes, next, tool);
                    next += 1;
                }
                if let Some(reply) = reply_node(
                    index,
                    blocks,
                    live.filter(|_| !caps.reduce_motion),
                    error.as_deref(),
                    *aborted,
                    *started_at_ms,
                    image_node,
                ) {
                    nodes.push(reply);
                }
                index = next;
                continue;
            }
        }
        index += 1;
    }
    nodes
}

fn user_node(index: usize, text: &str) -> Node<Msg> {
    ui::card()
        .key(format!("user-{index}"))
        .role("omp.user")
        .tone(Tone::User)
        .prop("chatPart", "prompt")
        .child(markdown(text, false))
        .into()
}

fn markdown(text: &str, streaming: bool) -> ui::Md<Msg> {
    ui::Md::from(ui::node(kind::MD).prop("text", text)).stream(streaming)
}

fn thought_reply_node(
    index: usize,
    blocks: &[Block],
    live: Option<usize>,
    started_at_ms: Option<u64>,
    settled_at_ms: Option<u64>,
    caps: &Capabilities,
    now_ms: u64,
) -> Option<Node<Msg>> {
    let total = started_at_ms
        .zip(settled_at_ms)
        .map(|(start, end)| end.saturating_sub(start));
    let mut thoughts = blocks
        .iter()
        .enumerate()
        .filter_map(|(i, block)| match block {
            Block::Thinking(text) if !text.trim().is_empty() => Some((i, text)),
            Block::Thinking(_) | Block::Text(_) | Block::Image(_) => None,
        })
        .peekable();
    thoughts.peek()?;
    let sections = thoughts.enumerate().map(|(ordinal, (i, text))| {
        thinking_section(
            text,
            live == Some(i),
            total.filter(|_| ordinal == 0),
            started_at_ms,
            caps,
            now_ms,
        )
    });
    let mut node = ui::col()
        .key(format!("thought-{index}"))
        .role("omp.assistant")
        .prop("chatPart", "reply")
        .children(sections);
    if let Some(start) = started_at_ms {
        node = node.prop("at", start);
    }
    if let Some(total) = total {
        node = node.prop("took", total);
    }
    Some(node.into())
}

fn reply_node(
    index: usize,
    blocks: &[Block],
    live: Option<usize>,
    error: Option<&str>,
    aborted: bool,
    started_at_ms: Option<u64>,
    image_node: impl Fn(&Arc<Image>) -> Node<Msg>,
) -> Option<Node<Msg>> {
    let mut children: Vec<Node<Msg>> = Vec::new();
    for (i, block) in blocks.iter().enumerate() {
        match block {
            Block::Text(text) if !text.trim().is_empty() => {
                children.push(markdown(text, live == Some(i)).into());
            }
            Block::Image(image) => children.push(image_node(image)),
            Block::Thinking(_) | Block::Text(_) => {}
        }
    }
    if children.is_empty() && error.is_none() {
        if !aborted {
            return None;
        }
        children.push(ui::text("Interrupted").tone(Tone::Muted).into());
    }
    if let Some(error) = error {
        children.push(
            ui::card()
                .role("omp.error")
                .tone(Tone::Error)
                .head(if aborted {
                    "Interrupted"
                } else {
                    "Request failed"
                })
                .child(code(error))
                .into(),
        );
    }
    let mut node = ui::col()
        .key(format!("reply-{index}"))
        .role("omp.assistant")
        .prop("chatPart", "reply")
        .prop("interrupted", aborted)
        .children(children);
    if let Some(start) = started_at_ms {
        node = node.prop("at", start);
    }
    Some(node.into())
}

fn thinking_section(
    text: &str,
    live: bool,
    took: Option<u64>,
    started_at_ms: Option<u64>,
    caps: &Capabilities,
    now_ms: u64,
) -> Node<Msg> {
    let head: Node<Msg> = if live {
        let mut row = activity_row(caps).child(ui::text("Thinking…"));
        if let Some(start) = started_at_ms.filter(|_| caps.has_kind(kind::ELAPSED)) {
            row = row.child(ui::elapsed().age(age(now_ms, start)));
        }
        row.into()
    } else {
        ui::text("Thought").into()
    };
    let mut node = ui::section()
        .role(if live {
            "omp.thinking.live"
        } else {
            "omp.thinking"
        })
        .head(head)
        .collapsible(true)
        .collapsed(!live)
        .prop("chatPart", "thought")
        .child(markdown(text, live && !caps.reduce_motion));
    if live {
        node = node.prop("live", true);
    }
    if let Some(took) = took {
        node = node.prop("took", took);
    }
    node.into()
}

fn card_status(phase: ToolPhase) -> Status {
    match phase {
        ToolPhase::Pending => Status::Pending,
        ToolPhase::Running => Status::Running,
        ToolPhase::Done => Status::Done,
        ToolPhase::Errored => Status::Error,
        ToolPhase::Cancelled => Status::Cancelled,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BodyPreview {
    Lines(u32),
    None,
}

struct ToolHeadView<'a> {
    title: String,
    target: Option<String>,
    kind: TargetKind,
    meta: Option<String>,
    exit: Option<i64>,
    preview: BodyPreview,
    command: Option<&'a str>,
    inline: bool,
}

impl Default for ToolHeadView<'_> {
    fn default() -> Self {
        Self {
            title: String::new(),
            target: None,
            kind: TargetKind::Text,
            meta: None,
            exit: None,
            preview: BodyPreview::Lines(10),
            command: None,
            inline: false,
        }
    }
}

fn call_intent(args: &Value) -> Option<&str> {
    arg_string(args, &["i"])
        .map(str::trim)
        .filter(|intent| !intent.is_empty())
}

fn tool_path(tool: &Tool) -> Option<&str> {
    arg_string(&tool.args, &["path", "file_path"]).filter(|path| !path.is_empty())
}

fn tool_head(tool: &Tool) -> ToolHeadView<'_> {
    match tool.name.as_str() {
        "bash" | "exec" => ToolHeadView {
            title: "Bash".to_string(),
            kind: TargetKind::Command,
            command: tool.command(),
            meta: matches!(&tool.details, ToolDetails::Bash(details) if details.truncated)
                .then(|| "Output truncated".into()),
            exit: match &tool.details {
                ToolDetails::Bash(details) => details.exit_code.filter(|code| *code != 0),
                _ => None,
            },
            inline: true,
            ..ToolHeadView::default()
        },
        "read" => path_head("Read", tool, BodyPreview::None, true),
        "write" => {
            let mut head = path_head("Write", tool, BodyPreview::Lines(8), false);
            if let Some(content) = arg_string(&tool.args, &["content"]) {
                head.meta = Some(format!("{} lines", content.lines().count()));
            }
            head
        }
        "edit" | "apply_patch" | "multi_edit" => {
            let mut head = path_head("Edit", tool, BodyPreview::Lines(10), false);
            if let ToolDetails::Diff { files } = &tool.details {
                if head.target.is_none() {
                    head.target = files
                        .first()
                        .map(|file| file.path.clone())
                        .filter(|path| !path.is_empty());
                }
                let (added, removed) = diff_counts(files);
                if added + removed > 0 {
                    head.meta = Some(format!("+{added} −{removed}"));
                }
            }
            head
        }
        "glob" => list_head("Glob", tool, TargetKind::Pattern, "files"),
        "find" => list_head("Find", tool, TargetKind::Query, "hits"),
        "grep" | "search" => list_head("Grep", tool, TargetKind::Pattern, "matches"),
        "task" => ToolHeadView {
            title: "Task".to_string(),
            target: args_summary(&tool.args),
            preview: BodyPreview::Lines(6),
            ..ToolHeadView::default()
        },
        "todo" => ToolHeadView {
            title: "Todo".to_string(),
            target: args_summary(&tool.args),
            preview: BodyPreview::Lines(6),
            ..ToolHeadView::default()
        },
        name if name.starts_with("mcp") => ToolHeadView {
            title: name.trim_start_matches("mcp__").replace("__", " / "),
            target: args_summary(&tool.args),
            preview: BodyPreview::Lines(4),
            inline: true,
            ..ToolHeadView::default()
        },
        _ => ToolHeadView {
            title: tool.name.clone(),
            target: args_summary(&tool.args),
            preview: BodyPreview::Lines(10),
            ..ToolHeadView::default()
        },
    }
}

fn diff_counts(files: &[DiffFile]) -> (usize, usize) {
    let (mut added, mut removed) = (0, 0);
    for file in files {
        let mut in_hunk = false;
        for line in file.diff.lines() {
            match line.as_bytes().first() {
                Some(b'@') if line.starts_with("@@ ") => in_hunk = true,
                Some(b'd') if line.starts_with("diff ") => in_hunk = false,
                Some(b'+') if in_hunk || !line.starts_with("+++ ") => added += 1,
                Some(b'-') if in_hunk || !line.starts_with("--- ") => removed += 1,
                _ => {}
            }
        }
    }
    (added, removed)
}

fn path_head<'a>(
    title: &str,
    tool: &'a Tool,
    preview: BodyPreview,
    inline: bool,
) -> ToolHeadView<'a> {
    ToolHeadView {
        title: title.to_string(),
        target: tool_path(tool).map(str::to_owned),
        kind: TargetKind::Path,
        preview,
        inline,
        ..ToolHeadView::default()
    }
}

fn list_head<'a>(title: &str, tool: &'a Tool, kind: TargetKind, what: &str) -> ToolHeadView<'a> {
    let mut head = ToolHeadView {
        title: title.to_string(),
        target: arg_string(&tool.args, &["pattern", "query", "path"])
            .filter(|target| !target.is_empty())
            .map(str::to_owned),
        kind,
        preview: BodyPreview::Lines(12),
        inline: true,
        ..ToolHeadView::default()
    };
    let count = tool
        .output
        .lines()
        .filter(|line| !line.trim().is_empty())
        .count();
    if count > 0 && tool.phase == ToolPhase::Done {
        head.meta = Some(format!("{count} {what}"));
    }
    head
}

fn arg_string<'a>(args: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|key| args.get(*key).and_then(Value::as_str))
}

fn args_summary(args: &Value) -> Option<String> {
    let direct = arg_string(
        args,
        &[
            "i",
            "command",
            "path",
            "file_path",
            "pattern",
            "query",
            "description",
            "prompt",
            "task",
        ],
    );
    let raw = direct
        .or_else(|| args.as_str())
        .or_else(|| args.as_object()?.values().find_map(Value::as_str))?;
    Some(
        raw.chars()
            .take(160)
            .map(|ch| if ch.is_control() { ' ' } else { ch })
            .collect(),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ToolTime {
    Live(i64),
    Finished(u64),
}

fn age(now: u64, start: u64) -> i64 {
    now.saturating_sub(start).min(i64::MAX as u64) as i64
}

fn tool_time(tool: &Tool, phase: ToolPhase, now: u64) -> Option<ToolTime> {
    let start = tool.started_at_ms?;
    Some(match phase {
        ToolPhase::Pending | ToolPhase::Running => ToolTime::Live(age(now, start)),
        ToolPhase::Done | ToolPhase::Errored | ToolPhase::Cancelled => {
            ToolTime::Finished(tool.ended_at_ms?.saturating_sub(start))
        }
    })
}

fn tool_node(tool: &Tool, collapsed: bool, caps: &Capabilities, now_ms: u64) -> Node<Msg> {
    let phase = tool.phase;
    let head = tool_head(tool);
    let time = tool_time(tool, phase, now_ms);
    let body = tool_body(tool, caps);
    if !caps.has_kind(kind::TOOL) {
        let target = head.target.as_deref().or(head.command).unwrap_or_default();
        return ui::card()
            .key(&tool.id)
            .role(format!("omp.tool.{}", tool.name))
            .head(format!("{} {target}", head.title))
            .status(card_status(phase))
            .collapsible(!body.is_empty())
            .collapsed(collapsed)
            .children(body)
            .into();
    }
    let mut node = ui::tool(&tool.name)
        .key(&tool.id)
        .role(format!("omp.tool.{}", tool.name))
        .title(head.title)
        .target_kind(head.kind)
        .status(card_status(phase))
        .frame(if head.inline {
            ToolFrame::Inline
        } else {
            ToolFrame::Card
        })
        .collapsible(!body.is_empty())
        .collapsed(collapsed);
    if let Some(target) = head.target {
        node = node.target(target);
    }
    if let Some(command) = head.command {
        node = node.target(command);
    }
    if let Some(intent) = call_intent(&tool.args) {
        node = node.intent(intent);
    }
    if let Some(meta) = head.meta {
        node = node.meta(vec![Text::from(meta)]);
    }
    if phase == ToolPhase::Cancelled {
        node = node.note("cancelled");
    }
    if let Some(exit) = head.exit {
        node = node.exit(exit);
    }
    if let Some(start) = tool.started_at_ms {
        node = node.prop("at", start);
    }
    if !body.is_empty() {
        node = match head.preview {
            BodyPreview::Lines(lines) => node.preview(ToolPreview::Lines(lines)),
            BodyPreview::None => node,
        };
    }
    node = node.children(body);
    match time {
        Some(ToolTime::Live(age)) => node.age(age),
        Some(ToolTime::Finished(took)) => node.took(took),
        None => node,
    }
    .into()
}

fn code(source: &str) -> ui::Code<Msg> {
    ui::Code::from(ui::node(kind::CODE).prop("text", source))
}

fn ansi(output: &str) -> ui::Ansi<Msg> {
    ui::Ansi::from(ui::node(kind::ANSI).prop("text", output))
}

fn tool_body(tool: &Tool, caps: &Capabilities) -> Vec<Node<Msg>> {
    let phase = tool.phase;
    if phase == ToolPhase::Cancelled && !matches!(tool.name.as_str(), "bash" | "exec") {
        return ansi_body(tool);
    }
    match tool.name.as_str() {
        "bash" | "exec" => {
            let output = tool.display_output();
            if output.is_empty() {
                return Vec::new();
            }
            vec![ansi(output).key("output").follow(true).into()]
        }
        "read" | "write" if phase != ToolPhase::Errored => {
            let source = if tool.name == "read" {
                tool.output.as_str()
            } else {
                arg_string(&tool.args, &["content"]).unwrap_or_default()
            };
            if source.is_empty() {
                return ansi_body(tool);
            }
            let mut source_node = code(source)
                .wrap(true)
                .numbers(tool.name == "write" || !is_pre_numbered(source));
            if let Some(path) = tool_path(tool) {
                source_node = source_node.path(path);
            }
            vec![source_node.into()]
        }
        "edit" | "apply_patch" | "multi_edit" => match &tool.details {
            ToolDetails::Diff { files } if files.iter().any(|file| !file.diff.is_empty()) => files
                .iter()
                .filter(|file| !file.diff.is_empty())
                .map(|file| {
                    if !caps.has_kind(kind::DIFF) {
                        return code(&file.diff).lang("diff").into();
                    }
                    let mut diff = ui::diff()
                        .prop("text", &file.diff)
                        .stream(phase == ToolPhase::Running);
                    if !file.path.is_empty() {
                        diff = diff.path(&file.path);
                    }
                    diff.into()
                })
                .collect(),
            _ => ansi_body(tool),
        },
        "glob" | "find" if phase != ToolPhase::Errored => file_list(tool),
        "task" if caps.has_kind(kind::AGENT) => vec![agent_node(tool, phase)],
        "todo" if caps.has_kind(kind::CHECKLIST) => todo_body(tool),
        name if name.starts_with("mcp") => json_body(tool, caps),
        _ => ansi_body(tool),
    }
}

fn ansi_body(tool: &Tool) -> Vec<Node<Msg>> {
    if tool.output.is_empty() {
        Vec::new()
    } else {
        vec![ansi(&tool.output).into()]
    }
}

fn is_pre_numbered(content: &str) -> bool {
    content
        .lines()
        .map(str::trim_start)
        .find(|line| !line.is_empty() && !line.starts_with('['))
        .and_then(|line| line.split_once(':'))
        .is_some_and(|(number, _)| {
            !number.is_empty() && number.chars().all(|ch| ch.is_ascii_digit())
        })
}

fn path_spans(path: &str) -> Vec<Span> {
    match path.rfind(['/', '\\']) {
        Some(cut) => vec![
            Span::new(&path[..=cut]).style("muted"),
            Span::new(&path[cut + 1..]).style("strong"),
        ],
        None => vec![Span::new(path).style("strong")],
    }
}

fn file_list(tool: &Tool) -> Vec<Node<Msg>> {
    let mut lines = tool
        .output
        .lines()
        .filter(|line| !line.trim().is_empty())
        .peekable();
    if lines.peek().is_none() {
        return ansi_body(tool);
    }
    let mut list = ui::col()
        .key("files")
        .role("omp.tool.files")
        .prop("gap", "none");
    for line in lines {
        let icon = if line.ends_with(['/', '\\']) {
            "folder"
        } else {
            "file"
        };
        list = list.child(
            ui::row()
                .role("omp.tool.file")
                .child(ui::icon(icon))
                .child(ui::text(path_spans(line)).prop("wrap", "none")),
        );
    }
    vec![list.into()]
}

fn agent_node(tool: &Tool, phase: ToolPhase) -> Node<Msg> {
    let status = match phase {
        ToolPhase::Pending => AgentStatus::Pending,
        ToolPhase::Running => AgentStatus::Running,
        ToolPhase::Done => AgentStatus::Done,
        ToolPhase::Errored => AgentStatus::Failed,
        ToolPhase::Cancelled => AgentStatus::Aborted,
    };
    let task = arg_string(&tool.args, &["description", "prompt", "task"])
        .or_else(|| tool.output.lines().next())
        .unwrap_or_default();
    let name = arg_string(&tool.args, &["subagent_type", "agent"]).unwrap_or(&tool.name);
    let mut agent = ui::agent(name)
        .key(&tool.id)
        .status(status)
        .task(task)
        .collapsible(!tool.output.is_empty())
        .collapsed(phase != ToolPhase::Running);
    if !tool.output.is_empty() {
        agent = agent.child(markdown(&tool.output, phase == ToolPhase::Running));
    }
    agent.into()
}

fn todo_body(tool: &Tool) -> Vec<Node<Msg>> {
    let items = todo_items(&tool.output).unwrap_or_default();
    if items.is_empty() {
        return ansi_body(tool);
    }
    vec![ui::checklist()
        .mode(ChecklistMode::Full)
        .phases(vec![ChecklistPhase {
            id: "todo".to_string(),
            title: None,
            items,
            collapsed: None,
        }])
        .into()]
}

fn todo_items(output: &str) -> Option<Vec<ChecklistItem>> {
    let Value::Array(items) = serde_json::from_str::<Value>(output.trim()).ok()? else {
        return None;
    };
    items
        .into_iter()
        .enumerate()
        .map(|(index, item)| {
            let (text, status) = match item {
                Value::String(text) => (text, None),
                Value::Object(mut map) => {
                    let Value::String(text) =
                        map.remove("content").or_else(|| map.remove("text"))?
                    else {
                        return None;
                    };
                    (
                        text,
                        map.get("status")
                            .and_then(Value::as_str)
                            .and_then(todo_status),
                    )
                }
                _ => return None,
            };
            Some(ChecklistItem {
                id: format!("item-{index}"),
                text: text.into(),
                status,
                note: None,
            })
        })
        .collect()
}

fn todo_status(status: &str) -> Option<ItemStatus> {
    match status {
        "done" | "completed" => Some(ItemStatus::Done),
        "in_progress" | "active" => Some(ItemStatus::Active),
        "blocked" => Some(ItemStatus::Blocked),
        "dropped" => Some(ItemStatus::Dropped),
        _ => None,
    }
}

fn json_body(tool: &Tool, caps: &Capabilities) -> Vec<Node<Msg>> {
    if let ToolDetails::Other(value) = &tool.details {
        if !value.is_null() {
            return vec![if caps.has_kind(kind::JSON) {
                ui::node(kind::JSON).prop("value", value)
            } else {
                ui::code(value.to_string()).lang("json").into()
            }];
        }
    }
    if caps.has_kind(kind::JSON) {
        if let Ok(value) = serde_json::from_str::<Value>(&tool.output) {
            return vec![ui::json(value).into()];
        }
    }
    ansi_body(tool)
}

fn note_node(index: usize, text: &str, tone: Tone) -> Node<Msg> {
    ui::rule()
        .key(format!("note-{index}"))
        .variant(RuleVariant::Note)
        .label(text)
        .tone(tone)
        .prop("chatPart", "note")
        .into()
}

fn dock_nodes(app: &App, caps: &Capabilities, phase: mobile::Phase, now_ms: u64) -> Vec<Node<Msg>> {
    let mut rows = Vec::with_capacity(3);
    if app.streaming {
        rows.push(working_row(app, caps, now_ms));
    }
    if let Some(note) = app.note.as_deref().filter(|note| !note.is_empty()) {
        rows.push(
            ui::text(note)
                .key("note")
                .tone(Tone::Muted)
                .prop("chatPart", "notice")
                .into(),
        );
    }
    rows.push(
        ui::col()
            .key("composer")
            .child(composer_column(app, caps, phase))
            .into(),
    );
    rows
}

fn activity_row(caps: &Capabilities) -> ui::Row<Msg> {
    let row = ui::row().gap(Gap::Sm).align(Align::Center);
    if caps.reduce_motion || !caps.has_kind(kind::SPINNER) {
        return row;
    }
    row.child(
        ui::spinner()
            .key("spinner")
            .style(SpinnerStyle::Starburst)
            .tone(Tone::Accent),
    )
}

fn working_row(app: &App, caps: &Capabilities, now_ms: u64) -> Node<Msg> {
    let mut row = activity_row(caps)
        .key("working")
        .role("omp.working")
        .prop("chatPart", "working");
    if let Some(start) = app
        .turn_started_at_ms
        .filter(|_| caps.has_kind(kind::ELAPSED))
    {
        row = row.child(ui::elapsed().key("elapsed").age(age(now_ms, start)));
    }
    let label = if app.queued == 0 {
        "Working…".to_string()
    } else {
        format!("Working… ({} queued)", app.queued)
    };
    let label: Node<Msg> = if caps.reduce_motion || !caps.has_kind(kind::SHIMMER) {
        ui::text(label).into()
    } else {
        ui::shimmer(label).into()
    };
    row.child(label.key("label").role("omp.working.label"))
        .into()
}

fn composer_column(app: &App, caps: &Capabilities, phase: mobile::Phase) -> Node<Msg> {
    let mut column = ui::col()
        .key("editor")
        .role("omp.editor")
        .prop("composerPart", "composer")
        .prop("markdown", true)
        .prop("foldUnfocused", true)
        .gap(Gap::Sm);
    if app.context_window > 0 {
        column = column.child(context_meter(app, caps));
    }
    if app.pasting {
        column = column.child(
            activity_row(caps)
                .key("paste")
                .child(ui::text("Pasting…").tone(Tone::Muted)),
        );
    }
    column = column.child(chips_row(app, caps));
    let props = mobile::editor_props(
        phase,
        app.pasting || app.command_in_transfer() || app.overlay.is_some(),
        app.draft.text(),
        !app.attachments.is_empty(),
    );
    column = column.child(
        ui::row()
            .key("line")
            .role("omp.composer.line")
            .prop("composerPart", "fold-row")
            .align(Align::Start)
            .gap(Gap::Sm)
            .child(
                ui::editor()
                    .key("input")
                    .prop("text", app.draft.text())
                    .cursor(app.draft.cursor_utf16())
                    .placeholder("Ask Eukhe, use / or @")
                    .typeahead(props.typeahead)
                    .sendable(props.sendable)
                    .max_lines(if mobile::compact(caps) { 6u32 } else { 18u32 })
                    .grow(1.0)
                    .on_focus(Msg::Focus)
                    .on_send(|text| Msg::Submit(text.to_owned())),
            ),
    );
    column
        .child(composer_bar(app, caps, props.can_submit))
        .into()
}

fn chips_row(app: &App, caps: &Capabilities) -> Node<Msg> {
    let mut row = ui::row()
        .key("chips")
        .role("omp.composer.chips")
        .align(Align::Center)
        .gap(Gap::Sm)
        .wrap(true)
        .prop("composerPart", "attachments");
    if app.attachments.is_empty() {
        return row.hidden(true).into();
    }
    let mut image_number = 0;
    for (index, attachment) in app.attachments.iter().enumerate() {
        let chip = match attachment {
            Attachment::Image { image, blob } => {
                image_number += 1;
                let label = format!("Image #{image_number}  {}x{}", image.width, image.height);
                let blob = blob.as_deref();
                if let Some(id) = blob.filter(|_| caps.has_kind(kind::IMAGE)) {
                    let (width, height) = mobile::thumbnail(image.width, image.height);
                    let preview = ui::image()
                        .blob(id)
                        .w(width)
                        .h(height)
                        .alt(&label)
                        .title(label);
                    preview_row(preview.into(), index, app.sending(), caps)
                } else {
                    file_chip(label, image.mime, blob, index, app.sending(), caps)
                }
            }
            Attachment::TextChip { text } => file_chip(
                chip_caption(text),
                "text/plain",
                None,
                index,
                app.sending(),
                caps,
            )
            .prop("kind", "paste"),
        };
        row = row.child(chip.key(format!("chip-{index}")).role("eukhe.attachment"));
    }
    row.into()
}

fn file_chip(
    label: String,
    mime: &str,
    blob: Option<&str>,
    index: usize,
    sending: bool,
    caps: &Capabilities,
) -> Node<Msg> {
    if !caps.has_kind(kind::ATTACHMENT) {
        return preview_row(
            ui::text(label).prop("truncate", "end").into(),
            index,
            sending,
            caps,
        );
    }
    let mut chip = ui::attachment(label)
        .mime(mime)
        .prop("blob", blob)
        .meta(mime)
        .actions(vec![IconAction::new("copy-attachment")
            .icon("copy")
            .title("Copy attachment")])
        .on_action("copy-attachment", Msg::CopyAttachment(index));
    if !sending {
        chip = chip
            .removable(true)
            .on_action("remove", Msg::RemoveAttachment(index));
    }
    chip.into()
}

fn preview_row(preview: Node<Msg>, index: usize, sending: bool, caps: &Capabilities) -> Node<Msg> {
    let mut row = ui::row()
        .align(Align::Center)
        .gap(Gap::Xs)
        .child(preview)
        .child(
            action_button(caps, "copy", "Copy", ButtonVariant::Quiet)
                .on_click(Msg::CopyAttachment(index)),
        );
    if !sending {
        row = row.child(
            action_button(caps, "x", "Remove", ButtonVariant::Quiet)
                .on_click(Msg::RemoveAttachment(index)),
        );
    }
    row.into()
}

fn action_button(
    caps: &Capabilities,
    icon: &str,
    label: &str,
    variant: ButtonVariant,
) -> Node<Msg> {
    let button: Node<Msg> = if caps.has_kind(kind::BUTTON) {
        ui::button("").icon(icon).variant(variant).into()
    } else {
        ui::text(label).into()
    };
    button.title(label).aria(label).shrink(0.0)
}

fn chip_caption(text: &str) -> String {
    let mut chars = text.trim_start().chars().take_while(|ch| !ch.is_control());
    let mut caption: String = chars.by_ref().take(40).collect();
    if chars.next().is_some() {
        caption.push('…');
    }
    if caption.is_empty() {
        format!("Pasted text  {} bytes", text.len())
    } else {
        format!("{caption}  {} bytes", text.len())
    }
}

fn model_chip(app: &App, caps: &Capabilities) -> Node<Msg> {
    let mut chip = ui::row()
        .key("model")
        .role("omp.composer.model")
        .prop("composerPart", "model")
        .align(Align::Center)
        .gap(Gap::Xs)
        .title(format!("{} | Search models  Ctrl+P", model_summary(app)))
        .on_click(Msg::OpenModel);
    if !app.model.is_empty() {
        let label = if mobile::compact(caps) {
            app.model.clone()
        } else {
            model_summary(app)
        };
        chip = chip.child(ui::text(label).key("name").prop("wrap", "none"));
    }
    chip.child(ui::icon("chev").key("chev")).into()
}

fn effort_chip(app: &App, caps: &Capabilities) -> Node<Msg> {
    let mut chip = ui::row()
        .key("effort")
        .role("omp.composer.effort")
        .prop("composerPart", "effort")
        .align(Align::Center)
        .gap(Gap::Xs)
        .title(format!("Thinking effort: {}  ⇧⇥", app.thinking))
        .on_click(Msg::CycleThinking);
    if caps.has_kind(kind::EFFORT) {
        chip = chip.child(ui::effort(app.thinking.as_str()).key("glyph"));
    }
    chip.child(ui::text(&app.thinking).key("level").prop("wrap", "none"))
        .into()
}

fn context_meter(app: &App, caps: &Capabilities) -> Node<Msg> {
    let percent = app.context_percent();
    let mut title = format!(
        "Context {:.0}% used\n{} of {} tokens",
        percent,
        compact_count(app.context_tokens),
        compact_count(app.context_window)
    );
    if app.auto_compaction {
        title.push_str("\nAuto-compact on");
    }
    if !caps.has_kind(kind::METER) {
        return ui::text(format!("Context {percent:.0}%"))
            .key("context")
            .role("omp.composer.context")
            .title(title)
            .on_click(Msg::OpenContext)
            .into();
    }
    ui::meter()
        .key("context")
        .role("omp.composer.context")
        .style(MeterStyle::Bar)
        .value((percent / 100.0).clamp(0.0, 1.0))
        .label(format!("{percent:.0}%"))
        .total(compact_count(app.context_window))
        .prop("thresholds", json!({"warn": 0.5, "bad": 0.9}))
        .title(title)
        .on_click(Msg::OpenContext)
        .into()
}

fn composer_bar(app: &App, caps: &Capabilities, can_submit: bool) -> Node<Msg> {
    let mut bar = ui::row()
        .key("bar")
        .role("omp.composer.bar")
        .prop("composerPart", "bar")
        .prop("responsive", true)
        .align(Align::Center)
        .gap(Gap::Sm)
        .child(model_chip(app, caps));
    if !app.thinking.is_empty() {
        bar = bar.child(effort_chip(app, caps));
    }
    if app.streaming {
        if let Some(rate) = app.rate.filter(|_| caps.has_kind(kind::RATE)) {
            bar = bar.child(
                ui::rate(rate)
                    .key("rate")
                    .role("omp.composer.rate")
                    .prop("composerPart", "rate")
                    .unit("tok/s")
                    .title("Generation rate"),
            );
        }
    }
    bar = bar.child(
        ui::status()
            .key("extras")
            .role("omp.composer.extras")
            .prop("composerPart", "extras")
            .grow(1.0)
            .transparent(true),
    );
    bar = bar.child(
        ui::text(format!("${:.2}", app.cost))
            .key("usage")
            .role("omp.composer.usage")
            .prop("composerPart", "usage")
            .title(format!("Session cost ${:.2}", app.cost))
            .prop("wrap", "none")
            .on_click(Msg::OpenUsage),
    );
    if app.streaming {
        bar = bar.child(
            action_button(caps, "stop", "Stop", ButtonVariant::Danger)
                .key("stop")
                .role("omp.composer.stop")
                .on_click(Msg::Stop),
        );
    }
    if can_submit || !app.streaming {
        let mut send = action_button(caps, "send", "Send", ButtonVariant::Primary)
            .key("send")
            .role("omp.composer.send")
            .prop("disabled", !can_submit);
        if can_submit {
            send = send.on_click(Msg::SubmitDraft);
        }
        bar = bar.child(send);
    }
    bar.into()
}

fn compact_count(value: u64) -> String {
    match value {
        0..=999 => value.to_string(),
        1_000..=999_999 => format!("{:.1}K", value as f64 / 1_000.0),
        _ => format!("{:.2}M", value as f64 / 1_000_000.0),
    }
}

fn format_cost_leg(value: f64) -> String {
    if value > 0.0 && value < 0.01 {
        return format!("{value}");
    }
    if value >= 100.0 {
        return format!("{value:.0}");
    }
    let text = if value >= 10.0 {
        format!("{value:.1}")
    } else {
        format!("{value:.2}")
    };
    text.trim_end_matches('0').trim_end_matches('.').to_string()
}

fn picker_price(model: &ModelChoice) -> String {
    if model.is_free() {
        "free".to_string()
    } else {
        format!(
            "${} / {}",
            format_cost_leg(model.cost.input),
            format_cost_leg(model.cost.output)
        )
    }
}

fn command_icon(name: &str) -> &'static str {
    match name {
        "model" | "models" | "scoped-models" => "model",
        "memory" | "context" => "brain",
        "new" | "clear" | "quit" => "x",
        "help" => "help",
        "compact" => "shrink",
        "session" | "sessions" | "export" => "doc",
        "agents" | "tasks" | "workflows" => "users",
        "skills" | "extensions" | "templates" | "packages" => "puzzle",
        "mcp" => "server",
        "usage" | "cost" | "budget" => "gauge",
        "login" | "logout" | "accounts" => "user",
        _ => "sparkle",
    }
}

fn completion_overlay(app: &App) -> Option<Node<Msg>> {
    let completion = app.completion.as_ref()?;
    let items = completion.items.iter().enumerate().map(|(index, item)| {
        let icon = match item.kind {
            CompletionKind::File => "file",
            CompletionKind::Command => command_icon(&item.value),
        };
        ui::item(&item.label)
            .key(format!("item-{index}"))
            .prop("detail", &item.detail)
            .icon(icon)
    });
    let selected = format!("layer.complete.select.list.item-{}", completion.selected);
    let list = ui::list()
        .key("list")
        .max_lines(8u32)
        .empty("No items")
        .selected(selected)
        .prop("filter", &completion.prefix)
        .on_select(|item| Msg::SelectItem(item.to_string()))
        .on_activate(|item| Msg::ActivateItem(item.to_string()))
        .children(items);
    Some(
        ui::overlay()
            .key("complete")
            .role("omp.autocomplete")
            .anchor(Anchor::Caret(EDITOR_ID.to_string()))
            .child(ui::col().key("select").role("omp.select").child(list))
            .into(),
    )
}

fn overlay_node(app: &App, overlay: &Overlay, caps: &Capabilities, now_ms: u64) -> Node<Msg> {
    match overlay {
        Overlay::Model(picker) => model_picker(app, picker, caps),
        Overlay::Usage => usage_overlay(app, caps, now_ms),
        Overlay::Context => context_overlay(app, caps),
        Overlay::Help => help_overlay(),
    }
}

fn group_thousands(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + (digits.len() - 1) / 3);
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn model_picker(app: &App, picker: &ModelPickerState, caps: &Capabilities) -> Node<Msg> {
    let visible = app.visible_models();
    let current = app.current_selector();
    let query = picker.query.trim();
    if !caps.has_kind(kind::PICKER) {
        return model_list(app, picker, &visible);
    }
    let mut items = Vec::with_capacity(visible.len());
    let mut ids = Vec::with_capacity(visible.len());
    for &index in &visible {
        let model = &app.models[index];
        let selector = model.selector();
        let price = picker_price(model);
        let mut badges = Vec::new();
        if model.vision {
            badges.push(json!({"text": "vision"}));
        }
        if app.context_tokens > 0
            && model.context_window > 0
            && app.context_tokens > model.context_window
        {
            badges.push(json!({
                "text": format!("ctx>{}", compact_count(model.context_window)),
                "tone": "warning",
                "title": format!(
                    "Context {} exceeds this model's limit; picking it compacts first",
                    compact_count(app.context_tokens)
                ),
            }));
        }
        let title = format!(
            "{selector} | {} ctx | {price} | {} out",
            compact_count(model.context_window),
            compact_count(model.max_tokens)
        );
        items.push(json!({
            "id": selector,
            "label": model.name,
            "mark": {
                "text": provider_label(&model.provider),
                "seed": model.provider,
                "icon": format!("provider:{}", model.provider),
            },
            "facts": {
                "ctx": model.context_window,
                "out": model.max_tokens,
                "price": price,
            },
            "badges": badges,
            "title": title,
        }));
        ids.push(selector);
    }
    let group_label = match picker.scope.strip_prefix("provider:") {
        Some(provider) => provider_label(provider),
        None if !query.is_empty() => "Matches".to_string(),
        None => "All".to_string(),
    };
    let mut order = Vec::new();
    if !ids.is_empty() {
        let leading_current = query.is_empty()
            && picker.scope == "all"
            && current
                .as_ref()
                .is_some_and(|current| ids.first() == Some(current))
            && ids.len() > 1;
        if leading_current {
            order.push(json!({"group": "current", "label": "Current", "count": 1}));
            order.push(json!(ids[0]));
            order.push(json!({"group": "rest", "label": group_label, "count": ids.len() - 1}));
            for id in &ids[1..] {
                order.push(json!(id));
            }
        } else {
            order.push(json!({"group": "rest", "label": group_label, "count": ids.len()}));
            for id in &ids {
                order.push(json!(id));
            }
        }
    }
    let mut scopes = vec![json!({
        "id": "all",
        "label": "All",
        "icon": "model",
        "count": app.models.len(),
    })];
    for (label, provider, count) in app.provider_scopes() {
        scopes.push(json!({
            "id": format!("provider:{provider}"),
            "label": label,
            "mark": {
                "text": label,
                "seed": provider,
                "icon": format!("provider:{provider}"),
            },
            "count": count,
        }));
    }
    let selected = picker
        .selected
        .clone()
        .filter(|selected| ids.contains(selected))
        .or_else(|| ids.first().cloned());
    let current_ids: Vec<String> = current
        .into_iter()
        .filter(|current| ids.contains(current))
        .collect();
    let primary = match picker.status {
        CatalogStatus::Error(_) => {
            json!({"id":"retry", "label":"Retry", "keys":["ctrl+r"], "primary":true})
        }
        _ => json!({
            "id":"use", "label":"Use model", "keys":["enter"], "primary":true,
            "disabled":selected.is_none(),
        }),
    };
    let mut node = ui::picker()
        .key("model-picker")
        .prop("icon", "cpu")
        .prop("noun", "models")
        .prop("title", "Model")
        .prop("layout", "rows")
        .placeholder("Search models and providers")
        .prop(
            "actions",
            json!([
                {"id":"close", "label":"Cancel", "keys":["esc"]},
                primary
            ]),
        )
        .prop("query", &picker.query)
        .cursor(picker.query.encode_utf16().count())
        .prop("scopes", scopes)
        .prop("scope", &picker.scope)
        .prop(
            "columns",
            json!([
                {"id": "ctx", "head": "Ctx", "format": "num", "priority": 3},
                {"id": "out", "head": "Out", "format": "num", "priority": 1},
                {"id": "price", "head": "$/M", "format": "price", "priority": 2},
            ]),
        )
        .prop("items", items)
        .prop("order", order)
        .current(current_ids)
        .total(app.models.len() as u64)
        .empty("No matching models")
        .on_action("use", Msg::ConfirmModel)
        .on_action("retry", Msg::RetryModels)
        .on_select(|item| Msg::PickerSelect(item.to_string()))
        .on_activate(|item| Msg::PickerActivate(item.to_string()))
        .on_action("close", Msg::CloseOverlay)
        .on_action("clear", Msg::ClearPickerQuery)
        .on_action_with("scope", |action| {
            Msg::PickerScope(
                action
                    .value
                    .as_ref()
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            )
        })
        .on_action_with("level", |action| {
            Msg::PickerLevel(
                action
                    .value
                    .as_ref()
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            )
        });
    node = match &picker.status {
        CatalogStatus::Loading => node.prop("state", "loading"),
        CatalogStatus::Ready => node.prop("state", "ready"),
        CatalogStatus::Error(message) => node.prop("state", "error").prop("message", message),
    };
    if let Some(selected) = selected {
        if let Some(model) = app.model_by_selector(&selected) {
            node = node.child(model_preview(app, model));
        }
        node = node.selected(selected);
    } else {
        node = node.prop("preview", "none");
    }
    if let Some(level) = picker_level_json(app, picker) {
        node = node.prop("level", level);
    }
    node.into()
}

fn model_preview(app: &App, model: &ModelChoice) -> Node<Msg> {
    let mut facts = ui::kv()
        .key("model-details")
        .item("Provider", provider_label(&model.provider))
        .item(
            "Input",
            if model.vision {
                "Text and images"
            } else {
                "Text"
            },
        );
    if model.context_window > 0 {
        let remaining = model.context_window.saturating_sub(app.context_tokens);
        facts = facts.item(
            "Context left",
            format!(
                "{} of {}",
                group_thousands(remaining),
                group_thousands(model.context_window)
            ),
        );
    }
    if model.max_tokens > 0 {
        facts = facts.item("Max output", group_thousands(model.max_tokens));
    }
    if !model.is_free() {
        facts = facts.item(
            "Base input / output",
            format!("{} per 1M", picker_price(model)),
        );
    }
    if model.cost.cache_read > 0.0 {
        facts = facts.item(
            "Cached input",
            format!("${} per 1M", format_cost_leg(model.cost.cache_read)),
        );
    }
    facts.into()
}

fn model_list(app: &App, picker: &ModelPickerState, visible: &[usize]) -> Node<Msg> {
    let mut list = ui::list()
        .key("models")
        .max_lines(12u32)
        .empty(picker.status.message().unwrap_or("No matching models"));
    for &index in visible {
        let model = &app.models[index];
        let selector = model.selector();
        if picker.selected.as_ref() == Some(&selector) {
            list = list.selected(format!("layer.model-picker.models.{index}"));
        }
        list = list.child(
            ui::item(&model.name)
                .key(index)
                .detail(&selector)
                .on_click(Msg::PickerActivate(selector)),
        );
    }
    ui::overlay()
        .key("model-picker")
        .anchor(Anchor::Center)
        .head("Models")
        .prop("modal", true)
        .child(ui::text(&picker.query))
        .child(list)
        .child(panel_action(
            "close",
            "Close",
            "Close  esc".into(),
            vec!["esc"],
            Msg::CloseOverlay,
        ))
        .into()
}

fn picker_level_json(app: &App, picker: &ModelPickerState) -> Option<Value> {
    let selected = picker
        .selected
        .as_deref()
        .and_then(|selector| app.model_by_selector(selector))?;
    let levels: Vec<String> = if selected.thinking_levels.is_empty() {
        vec!["off".to_string()]
    } else {
        selected.thinking_levels.clone()
    };
    let value = app
        .picker_level()
        .filter(|level| levels.contains(level))
        .unwrap_or_else(|| levels[0].clone());
    let steps: Vec<Value> = levels
        .iter()
        .map(|level| json!({"id": level, "label": thinking_label(level)}))
        .collect();
    let mut level = json!({
        "label": "Thinking",
        "icon": "brain",
        "steps": steps,
        "value": value,
        "detail": selected.selector(),
        "keys": ["left", "right"],
    });
    if !selected.reasoning {
        level["disabled"] = json!("does not reason");
    } else if selected.thinking_levels.is_empty() {
        level["disabled"] = json!("picks its own effort");
    } else if levels.len() < 2 {
        level["disabled"] = json!("only one level");
    }
    Some(level)
}

fn stat_tile(id: &str, label: &str, value: String, sub: String) -> Node<Msg> {
    ui::col()
        .key(id)
        .role("omp.usage.stat")
        .gap(Gap::Xs)
        .child(
            ui::text(label.to_string())
                .role("omp.usage.stat.label")
                .prop("truncate", "end"),
        )
        .child(
            ui::row()
                .key("figure")
                .gap(Gap::Md)
                .align(Align::End)
                .child(
                    ui::text(value)
                        .role("omp.usage.stat.value")
                        .prop("truncate", "end"),
                ),
        )
        .child(
            ui::text(sub)
                .role("omp.usage.stat.sub")
                .prop("truncate", "end"),
        )
        .into()
}

fn panel_action(key: &str, label: &str, title: String, keys: Vec<&str>, msg: Msg) -> Node<Msg> {
    ui::row()
        .key(key)
        .role("omp.btn")
        .gap(Gap::Xs)
        .align(Align::Center)
        .title(title)
        .on_click(msg)
        .child(ui::text(label.to_string()))
        .child(ui::kbd(keys))
        .into()
}

fn usage_overlay(app: &App, caps: &Capabilities, now: u64) -> Node<Msg> {
    let total_tokens = if app.total_tokens > 0 {
        app.total_tokens
    } else {
        app.input_tokens + app.output_tokens
    };
    let mut head = ui::row()
        .key("head")
        .role("omp.usage.head")
        .gap(Gap::Md)
        .align(Align::Center)
        .child(
            ui::text("Session usage".to_string())
                .key("heading")
                .role("omp.usage.heading"),
        )
        .child(ui::spacer().grow(1.0));
    if let Some(updated) = app
        .stats_updated_at_ms
        .filter(|_| caps.has_kind(kind::ELAPSED))
    {
        head = head.child(
            ui::row()
                .key("updated")
                .gap(Gap::Xs)
                .align(Align::Baseline)
                .child(
                    ui::text("Updated".to_string())
                        .key("label")
                        .tone(Tone::Muted),
                )
                .child(
                    ui::elapsed()
                        .key("age")
                        .age(age(now, updated))
                        .format(ElapsedFormat::Short),
                )
                .child(ui::text("ago".to_string()).key("suffix").tone(Tone::Muted)),
        );
    }
    head = head.child(panel_action(
        "refresh",
        "Refresh",
        "Refresh  r".to_string(),
        vec!["r"],
        Msg::RefreshStats,
    ));
    let stats = ui::row()
        .key("stats")
        .role("omp.usage.stats")
        .gap(Gap::Lg)
        .prop("wrap", true)
        .children(vec![
            stat_tile(
                "cost",
                "Session cost",
                format!("${:.2}", app.cost),
                format!(
                    "{} prompts | {} replies",
                    app.user_messages, app.assistant_messages
                ),
            ),
            stat_tile(
                "tokens",
                "Tokens",
                compact_count(total_tokens),
                format!(
                    "in {} | out {}",
                    compact_count(app.input_tokens),
                    compact_count(app.output_tokens)
                ),
            ),
            stat_tile(
                "cache",
                "Cache",
                compact_count(app.cache_read + app.cache_write),
                format!(
                    "read {} | write {}",
                    compact_count(app.cache_read),
                    compact_count(app.cache_write)
                ),
            ),
            stat_tile(
                "context",
                "Context",
                format!("{:.0}%", app.context_percent()),
                format!(
                    "{} of {}",
                    compact_count(app.context_tokens),
                    compact_count(app.context_window)
                ),
            ),
        ]);
    let context_head = ui::row()
        .key("context-head")
        .role("omp.usage.section")
        .gap(Gap::Sm)
        .align(Align::Center)
        .child(
            ui::text("Context".to_string())
                .role("omp.usage.section.title")
                .tone(Tone::Muted),
        )
        .child(ui::spacer().grow(1.0))
        .child(
            ui::text(format!(
                "{} | {} tool calls",
                model_summary(app),
                app.tool_calls
            ))
            .role("omp.usage.section.meta")
            .tone(Tone::Muted),
        );
    let context = ui::col()
        .key("context")
        .role("omp.usage.quota")
        .gap(Gap::Sm)
        .child(context_head)
        .child(quota(app, caps));
    let session = ui::col()
        .key("session")
        .role("omp.usage.section")
        .gap(Gap::Sm)
        .child(
            ui::text("Session".to_string())
                .role("omp.usage.section.title")
                .tone(Tone::Muted),
        )
        .child(
            ui::kv()
                .key("session-facts")
                .item("Model", app.model.clone())
                .item("Provider", provider_label(&app.provider))
                .item("Thinking", app.thinking.clone())
                .item(
                    "Session",
                    app.session_name
                        .clone()
                        .unwrap_or_else(|| app.session_id.clone()),
                )
                .item("Workspace", app.cwd.clone()),
        );
    let actions = ui::row()
        .key("actions")
        .role("omp.actions")
        .gap(Gap::Sm)
        .align(Align::Center)
        .child(ui::spacer().grow(1.0))
        .child(panel_action(
            "close",
            "Close",
            "Close  esc".to_string(),
            vec!["esc"],
            Msg::CloseOverlay,
        ));
    let body = ui::col()
        .key("usage-body")
        .role("omp.usage.body")
        .gap(Gap::Lg)
        .child(head)
        .child(stats)
        .child(context)
        .child(session)
        .child(actions);
    ui::overlay()
        .key("usage")
        .role("omp.overlay.usage")
        .anchor(Anchor::Center)
        .head("Usage")
        .size(OverlaySize::Lg)
        .prop("modal", true)
        .child(body)
        .into()
}

fn model_summary(app: &App) -> String {
    if app.provider.is_empty() {
        app.model.clone()
    } else {
        format!("{} / {}", app.model, provider_label(&app.provider))
    }
}

fn quota(app: &App, caps: &Capabilities) -> Node<Msg> {
    if app.context_window == 0 {
        return ui::text("Context limit unavailable")
            .tone(Tone::Muted)
            .into();
    }
    let percent = app.context_percent();
    if !caps.has_kind(kind::METER) {
        return ui::text(format!(
            "{percent:.0}% of {} tokens",
            compact_count(app.context_window)
        ))
        .into();
    }
    ui::meter()
        .key("context-meter")
        .style(MeterStyle::Bar)
        .value((percent / 100.0).clamp(0.0, 1.0))
        .label(format!("{percent:.0}%"))
        .total(compact_count(app.context_window))
        .into()
}

fn context_overlay(app: &App, caps: &Capabilities) -> Node<Msg> {
    let facts = ui::kv()
        .key("facts")
        .item("Model", app.model.clone())
        .item("Provider", provider_label(&app.provider))
        .item("Thinking", app.thinking.clone())
        .item(
            "Used",
            format!("{} tokens", group_thousands(app.context_tokens)),
        )
        .item(
            "Window",
            format!("{} tokens", group_thousands(app.context_window)),
        )
        .item(
            "Remaining",
            format!(
                "{} tokens",
                group_thousands(app.context_window.saturating_sub(app.context_tokens))
            ),
        )
        .item(
            "Auto-compact",
            if app.auto_compaction { "on" } else { "off" },
        )
        .item(
            "Session",
            app.session_name
                .clone()
                .unwrap_or_else(|| app.session_id.clone()),
        )
        .item("Workspace", app.cwd.clone());
    let actions = ui::row()
        .key("actions")
        .role("omp.actions")
        .gap(Gap::Sm)
        .align(Align::Center)
        .child(ui::spacer().grow(1.0))
        .child(panel_action(
            "close",
            "Close",
            "Close  esc".to_string(),
            vec!["esc"],
            Msg::CloseOverlay,
        ));
    let body = ui::col()
        .key("context-body")
        .gap(Gap::Lg)
        .child(quota(app, caps))
        .child(facts)
        .child(actions);
    ui::overlay()
        .key("context")
        .role("omp.overlay.context")
        .anchor(Anchor::Center)
        .head("Context")
        .size(OverlaySize::Lg)
        .prop("modal", true)
        .child(body)
        .into()
}

fn help_overlay() -> Node<Msg> {
    let rows: Vec<Node<Msg>> = COMMANDS
        .iter()
        .enumerate()
        .map(|(index, command)| {
            let mut label = format!("/{}", command.name);
            if let Some(argument) = command.argument {
                label.push(' ');
                label.push_str(argument);
            }
            ui::item(label)
                .key(format!("item-{index}"))
                .detail(command.description.to_string())
                .into()
        })
        .collect();
    let body = ui::col()
        .key("help-body")
        .gap(Gap::Sm)
        .child(
            ui::text(
                "Enter send | Shift+Enter newline | Tab complete | Ctrl+P models | Ctrl+C abort | Ctrl+D quit",
            )
            .tone(Tone::Muted),
        )
        .child(ui::list().key("commands").max_lines(16u32).children(rows))
        .child(
            ui::row()
                .key("actions")
                .role("omp.actions")
                .gap(Gap::Sm)
                .align(Align::Center)
                .child(ui::spacer().grow(1.0))
                .child(panel_action(
                    "close",
                    "Close",
                    "Close  esc".to_string(),
                    vec!["esc"],
                    Msg::CloseOverlay,
                )),
        );
    ui::overlay()
        .key("help")
        .role("omp.overlay.hotkeys")
        .anchor(Anchor::Center)
        .head("Commands")
        .size(OverlaySize::Lg)
        .prop("modal", true)
        .child(body)
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_phases_stop_the_clock_even_after_cancellation() {
        let mut tool = Tool::new("shell", "bash", Value::Null);
        tool.started_at_ms = Some(1_000);
        assert_eq!(
            tool_time(&tool, ToolPhase::Running, 4_000),
            Some(ToolTime::Live(3_000))
        );
        assert_eq!(
            tool_time(&tool, ToolPhase::Running, 900),
            Some(ToolTime::Live(0))
        );
        assert_eq!(tool_time(&tool, ToolPhase::Cancelled, 4_000), None);
        tool.ended_at_ms = Some(1_500);
        for phase in [ToolPhase::Cancelled, ToolPhase::Done, ToolPhase::Errored] {
            assert_eq!(
                tool_time(&tool, phase, 4_000),
                Some(ToolTime::Finished(500))
            );
        }
    }

    #[test]
    fn hunk_content_that_looks_like_file_headers_is_counted() {
        let files = [
            DiffFile {
                path: "one".into(),
                diff: "--- a/one\n+++ b/one\n@@ -1 +1 @@\n--- removed\n+++ added\n".into(),
            },
            DiffFile {
                path: "two".into(),
                diff: "--- a/two\n+++ b/two\n@@ -0,0 +1 @@\n+added\n".into(),
            },
        ];
        assert_eq!(diff_counts(&files), (2, 1));
    }

    #[test]
    fn read_prefixes_do_not_double_number_existing_line_labels() {
        assert!(is_pre_numbered("[src/lib.rs]\n  42:fn answer() {}"));
        assert!(!is_pre_numbered("use std::io;\n42: inner label"));
    }

    #[test]
    fn a_partial_checklist_does_not_hide_unparsed_content() {
        let parsed = todo_items(
            r#"[{"content":"plan","status":"done"},{"text":"build","status":"in_progress"}]"#,
        );
        let tasks = parsed.as_deref().unwrap_or_default();
        assert!(matches!(
            tasks,
            [
                ChecklistItem {
                    status: Some(ItemStatus::Done),
                    ..
                },
                ChecklistItem {
                    status: Some(ItemStatus::Active),
                    ..
                },
            ]
        ));
        assert_eq!(todo_items(r#"["first",{"unknown":"second"}]"#), None);
    }

    #[test]
    fn model_prices_keep_integer_zeros_and_small_fractions() {
        assert_eq!(format_cost_leg(100.0), "100");
        assert_eq!(format_cost_leg(20.0), "20");
        assert_eq!(format_cost_leg(0.0025), "0.0025");
    }
}
