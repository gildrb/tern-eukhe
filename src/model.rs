use std::cell::OnceCell;
use std::collections::BTreeMap;
use std::sync::Arc;

use crate::autocomplete::{self, CompletionKind, CompletionState};
use crate::editor::Draft;
use crate::media::Image;
use crate::protocol::{
    AgentMessage, CommandInfo, ContentBlock, ModelCost, ModelInfo, ToolDetails, ToolOutput,
    IMAGE_UNAVAILABLE,
};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    Text(String),
    Thinking(String),
    Image(Arc<Image>),
}

impl Block {
    pub fn from_content(block: &ContentBlock) -> Option<Self> {
        match block {
            ContentBlock::Text { text } => Some(Block::Text(text.clone())),
            ContentBlock::Thinking { thinking } => Some(Block::Thinking(thinking.clone())),
            ContentBlock::Reasoning { text } => Some(Block::Thinking(text.clone())),
            ContentBlock::ToolCall { .. } => None,
            ContentBlock::Image(Some(image)) => Some(Block::Image(Arc::clone(image))),
            ContentBlock::Image(None) => Some(Block::Text(IMAGE_UNAVAILABLE.into())),
            ContentBlock::Other => None,
        }
    }
}

#[derive(Clone, Debug)]
pub enum Msg {
    Focus,
    Submit(String),
    SubmitDraft,
    RemoveAttachment(usize),
    CopyAttachment(usize),
    #[cfg(feature = "tern")]
    CopyReply(usize),
    Stop,
    OpenModel,
    OpenUsage,
    OpenContext,
    CloseOverlay,
    CycleThinking,
    RefreshStats,
    PickerSelect(String),
    PickerActivate(String),
    ConfirmModel,
    RetryModels,
    PickerScope(String),
    PickerLevel(String),
    ClearPickerQuery,
    SelectItem(String),
    ActivateItem(String),
    ToggleTool {
        id: String,
        collapsed: bool,
    },
}

pub fn blocks_of(message: &AgentMessage) -> Vec<Block> {
    message
        .blocks()
        .iter()
        .filter_map(Block::from_content)
        .collect()
}

pub fn pending_tools(message: &AgentMessage) -> Vec<Tool> {
    message
        .blocks()
        .iter()
        .filter_map(|block| match block {
            ContentBlock::ToolCall {
                id,
                name,
                arguments,
            } => Some(Tool::new(id.clone(), name.clone(), arguments.clone())),
            _ => None,
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolPhase {
    Pending,
    Running,
    Done,
    Errored,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Tool {
    pub id: String,
    pub name: String,
    pub args: Value,
    pub phase: ToolPhase,
    pub output: String,
    pub images: Vec<Arc<Image>>,
    pub details: ToolDetails,
    pub started_at_ms: Option<u64>,
    pub ended_at_ms: Option<u64>,
}

impl Tool {
    pub fn new(id: impl Into<String>, name: impl Into<String>, args: Value) -> Self {
        Tool {
            id: id.into(),
            name: name.into(),
            args,
            phase: ToolPhase::Pending,
            output: String::new(),
            images: Vec::new(),
            details: ToolDetails::default(),
            started_at_ms: None,
            ended_at_ms: None,
        }
    }

    pub fn command(&self) -> Option<&str> {
        if let ToolDetails::Bash(details) = &self.details {
            if !details.command.is_empty() {
                return Some(&details.command);
            }
        }
        ["command", "script", "code"]
            .into_iter()
            .find_map(|key| self.args.get(key)?.as_str().filter(|s| !s.is_empty()))
    }

    pub fn display_output(&self) -> &str {
        if self.output.is_empty() {
            if let ToolDetails::Bash(details) = &self.details {
                return &details.output;
            }
        }
        if !matches!(self.name.as_str(), "bash" | "exec") {
            return &self.output;
        }
        self.output
            .strip_prefix("$ ")
            .and_then(|line| line.strip_prefix(self.command()?))
            .and_then(|rest| rest.strip_prefix('\n'))
            .unwrap_or(&self.output)
    }

    pub(crate) fn apply_output(&mut self, output: &ToolOutput, final_result: bool) {
        let text = output.text();
        if final_result || !text.is_empty() {
            self.output = text;
        }
        let images = output.content.iter().filter_map(|block| match block {
            ContentBlock::Image(Some(image)) => Some(image),
            _ => None,
        });
        if (final_result
            || output
                .content
                .iter()
                .any(|block| matches!(block, ContentBlock::Image(_))))
            && !self.images.iter().eq(images.clone())
        {
            self.images.clear();
            self.images.extend(images.cloned());
        }
        if final_result || output.details.is_some() {
            self.details = output.decoded_details(&self.name);
        }
    }

    pub(crate) fn finish(&mut self, is_error: bool, last: Option<&ContentBlock>) {
        self.phase = match &self.details {
            ToolDetails::Bash(details) if details.cancelled => ToolPhase::Cancelled,
            _ if is_error && aborted_tool(&self.name, last) => ToolPhase::Cancelled,
            ToolDetails::Bash(details) if details.exit_code.is_some_and(|code| code != 0) => {
                ToolPhase::Errored
            }
            _ if is_error => ToolPhase::Errored,
            _ => ToolPhase::Done,
        };
    }
}

fn aborted_tool(name: &str, last: Option<&ContentBlock>) -> bool {
    let Some(ContentBlock::Text { text }) = last else {
        return false;
    };
    text.strip_prefix("<harness>\n")
        .and_then(|body| body.strip_suffix("\n</harness>"))
        .and_then(|body| body.lines().next_back())
        .and_then(|line| line.strip_prefix("[error] Tool "))
        .and_then(|rest| rest.strip_suffix(" was aborted"))
        == Some(name)
}

#[derive(Debug, Clone, PartialEq)]
pub enum Entry {
    User(String),
    Assistant {
        blocks: Vec<Block>,
        streaming: bool,
        error: Option<String>,
        aborted: bool,
        started_at_ms: Option<u64>,
        settled_at_ms: Option<u64>,
    },
    Tool(Box<Tool>),
    Notice(String),
}

impl Entry {
    pub fn user(text: String) -> Self {
        Entry::User(text)
    }

    pub fn assistant(message: &AgentMessage, streaming: bool) -> Self {
        Entry::assistant_at(message, streaming, None, None)
    }

    pub fn assistant_at(
        message: &AgentMessage,
        streaming: bool,
        started_at_ms: Option<u64>,
        settled_at_ms: Option<u64>,
    ) -> Self {
        Entry::Assistant {
            blocks: blocks_of(message),
            streaming,
            error: message.error_message.clone(),
            aborted: message.aborted(),
            started_at_ms,
            settled_at_ms,
        }
    }

    pub fn tool(tool: Tool) -> Self {
        Entry::Tool(Box::new(tool))
    }

    pub(crate) fn reply_images(&self) -> impl DoubleEndedIterator<Item = &Arc<Image>> {
        let (blocks, images): (&[Block], &[Arc<Image>]) = match self {
            Entry::Assistant { blocks, .. } => (blocks, &[]),
            Entry::Tool(tool) => (&[], &tool.images),
            Entry::User(_) | Entry::Notice(_) => (&[], &[]),
        };
        blocks
            .iter()
            .filter_map(|block| match block {
                Block::Image(image) => Some(image),
                _ => None,
            })
            .chain(images)
    }

    pub fn notice(text: String) -> Self {
        Entry::Notice(text)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ModelChoice {
    pub provider: String,
    pub id: String,
    pub name: String,
    pub cost: ModelCost,
    pub context_window: u64,
    pub max_tokens: u64,
    pub reasoning: bool,
    pub vision: bool,
    pub thinking_levels: Vec<String>,
    search: String,
}

pub const THINKING_LADDER: [&str; 7] = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];

impl ModelChoice {
    pub fn selector(&self) -> String {
        format!("{}/{}", self.provider, self.id)
    }

    pub fn has_selector(&self, selector: &str) -> bool {
        selector
            .strip_prefix(&self.provider)
            .and_then(|rest| rest.strip_prefix('/'))
            == Some(self.id.as_str())
    }

    pub fn is_free(&self) -> bool {
        self.cost.input <= 0.0 && self.cost.output <= 0.0
    }
}

impl From<ModelInfo> for ModelChoice {
    fn from(model: ModelInfo) -> Self {
        let reasoning = model.reasoning
            || model
                .thinking_level_map
                .values()
                .any(|entry| entry.is_some());
        let thinking_levels = offered_thinking_levels(&model.thinking_level_map, reasoning);
        let name = model.name.unwrap_or_else(|| model.id.clone());
        let search = format!(
            "{}/{} {name} {}",
            model.provider,
            model.id,
            provider_label(&model.provider)
        )
        .to_lowercase();
        ModelChoice {
            provider: model.provider,
            id: model.id,
            name,
            search,
            cost: model.cost,
            context_window: model.context_window,
            max_tokens: model.max_tokens,
            reasoning,
            vision: model.input.iter().any(|part| part == "image"),
            thinking_levels,
        }
    }
}

fn offered_thinking_levels(map: &BTreeMap<String, Option<String>>, reasoning: bool) -> Vec<String> {
    const REASONING_DEFAULTS: [&str; 5] = ["off", "minimal", "low", "medium", "high"];
    let mut levels = Vec::new();
    for level in THINKING_LADDER {
        match map.get(level) {
            Some(Some(_)) => levels.push(level.to_string()),
            Some(None) => {}
            None => {
                let defaulted = if reasoning {
                    REASONING_DEFAULTS.contains(&level)
                } else {
                    level == "off"
                };
                if defaulted {
                    levels.push(level.to_string());
                }
            }
        }
    }
    levels
}

#[derive(Debug, Clone, PartialEq)]
pub enum CatalogStatus {
    Loading,
    Ready,
    Error(String),
}

impl CatalogStatus {
    pub fn message(&self) -> Option<&str> {
        match self {
            Self::Loading => Some("Loading models…"),
            Self::Ready => None,
            Self::Error(error) => Some(error),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ModelPickerState {
    pub scope: String,
    pub query: String,
    pub selected: Option<String>,
    pub pending_level: Option<String>,
    pub status: CatalogStatus,
}

impl ModelPickerState {
    pub fn new(selected: Option<String>, query: &str) -> Self {
        Self {
            scope: "all".to_string(),
            query: query.to_owned(),
            selected,
            pending_level: None,
            status: CatalogStatus::Loading,
        }
    }

    pub fn scope_matches(&self, model: &ModelChoice) -> bool {
        match self.scope.strip_prefix("provider:") {
            Some(provider) => model.provider == provider,
            None => true,
        }
    }

    pub(crate) fn matches(&self, model: &ModelChoice, query: &str) -> bool {
        self.scope_matches(model)
            && query
                .split_whitespace()
                .all(|word| model.search.contains(word))
    }

    pub(crate) fn select(&mut self, selector: Option<String>) {
        if self.selected != selector {
            self.selected = selector;
            self.pending_level = None;
        }
    }
}

pub fn provider_label(provider: &str) -> String {
    match provider {
        "openai" => "OpenAI".to_string(),
        "openrouter" => "OpenRouter".to_string(),
        "openai-codex" => "OpenAI Codex".to_string(),
        "anthropic" => "Anthropic".to_string(),
        "zai" => "Z.AI".to_string(),
        "xai" => "xAI".to_string(),
        "kimi-coding" => "Kimi Coding".to_string(),
        "moonshotai" => "Moonshot AI".to_string(),
        "qwen4-local" => "qwen4-local".to_string(),
        other => other
            .split(['-', '_'])
            .map(|word| {
                let mut chars = word.chars();
                match chars.next() {
                    Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                    None => String::new(),
                }
            })
            .collect::<Vec<_>>()
            .join(" "),
    }
}

fn ladder_rung(level: &str) -> usize {
    THINKING_LADDER
        .iter()
        .position(|rung| *rung == level)
        .unwrap_or(0)
}

pub fn clamped_level(levels: &[String], level: &str) -> Option<String> {
    if levels.is_empty() {
        return Some("off".to_string());
    }
    if levels.iter().any(|offered| offered == level) {
        return Some(level.to_string());
    }
    let wanted = ladder_rung(level);
    levels
        .iter()
        .filter(|offered| ladder_rung(offered) >= wanted)
        .min_by_key(|offered| ladder_rung(offered))
        .or_else(|| {
            levels
                .iter()
                .filter(|offered| ladder_rung(offered) <= wanted)
                .max_by_key(|offered| ladder_rung(offered))
        })
        .cloned()
}

pub fn thinking_label(level: &str) -> &str {
    match level {
        "off" => "Off",
        "minimal" => "Min",
        "low" => "Low",
        "medium" => "Med",
        "high" => "High",
        "xhigh" => "XHigh",
        "max" => "Max",
        other => other,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Overlay {
    Model(ModelPickerState),
    Context,
    Usage,
    Help,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Attachment {
    Image {
        image: Arc<Image>,
        blob: Option<String>,
    },
    TextChip {
        text: String,
    },
}

pub(crate) struct PromptDraft {
    pub draft: Draft,
    pub attachments: Vec<Attachment>,
}

pub(crate) struct Submission {
    pub id: String,
    pub current: PromptDraft,
    pub waiting: std::collections::VecDeque<PromptDraft>,
}

pub struct SavedDraft {
    draft: Draft,
    attachments: Vec<Attachment>,
    browsing: Option<(usize, Draft)>,
}

pub(crate) enum FileSearch {
    Local(OnceCell<Vec<String>>),
    Deferred,
    Query {
        prefix: String,
        end: usize,
        pending: bool,
    },
}

pub struct App {
    pub entries: Vec<Entry>,
    #[cfg(feature = "tern")]
    pub(crate) previews: BTreeMap<usize, Attachment>,
    pub transcript_epoch: u64,
    pub ready: bool,
    pub pasting: bool,
    pub(crate) pending: Option<Submission>,
    pub(crate) browsing: Option<Draft>,
    pub draft: Draft,
    pub history: Vec<String>,
    pub history_pos: usize,
    pub model: String,
    pub model_id: String,
    pub provider: String,
    pub thinking: String,
    pub streaming: bool,
    pub session_id: String,
    pub session_file: Option<String>,
    pub session_name: Option<String>,
    pub context_tokens: u64,
    pub context_window: u64,
    pub auto_compaction: bool,
    pub cost: f64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub total_tokens: u64,
    pub user_messages: u64,
    pub assistant_messages: u64,
    pub tool_calls: u64,
    pub tool_results: u64,
    pub rate: Option<f64>,
    pub rate_samples: std::collections::VecDeque<(u64, u64)>,
    pub turn_started_at_ms: Option<u64>,
    pub stats_updated_at_ms: Option<u64>,
    pub needs_stats_refresh: bool,
    pub pending_notice: Option<String>,
    pub cwd: String,
    pub note: Option<String>,
    pub overlay: Option<Overlay>,
    pub completion: Option<CompletionState>,
    pub models: Vec<ModelChoice>,
    pub commands: Vec<CommandInfo>,
    pub(crate) files: FileSearch,
    pub attachments: Vec<Attachment>,
    pub quit: bool,
    pub dirty: bool,
    pub queued: u64,
    pub tool_collapsed: BTreeMap<String, bool>,
}

impl App {
    pub fn new(cwd: String) -> Self {
        Self {
            entries: Vec::new(),
            #[cfg(feature = "tern")]
            previews: BTreeMap::new(),
            transcript_epoch: 0,
            ready: false,
            pasting: false,
            pending: None,
            browsing: None,
            draft: Draft::new(),
            history: Vec::new(),
            history_pos: 0,
            model: "no model".to_string(),
            model_id: String::new(),
            provider: String::new(),
            thinking: String::new(),
            streaming: false,
            session_id: String::new(),
            session_file: None,
            session_name: None,
            context_tokens: 0,
            context_window: 0,
            auto_compaction: false,
            cost: 0.0,
            input_tokens: 0,
            output_tokens: 0,
            cache_read: 0,
            cache_write: 0,
            total_tokens: 0,
            user_messages: 0,
            assistant_messages: 0,
            tool_calls: 0,
            tool_results: 0,
            rate: None,
            rate_samples: std::collections::VecDeque::new(),
            turn_started_at_ms: None,
            stats_updated_at_ms: None,
            needs_stats_refresh: false,
            pending_notice: None,
            cwd,
            note: None,
            overlay: None,
            completion: None,
            models: Vec::new(),
            commands: Vec::new(),
            files: FileSearch::Local(OnceCell::new()),
            attachments: Vec::new(),
            quit: false,
            dirty: true,
            queued: 0,
            tool_collapsed: BTreeMap::new(),
        }
    }

    pub fn defer_file_search(&mut self) {
        self.files = FileSearch::Deferred;
    }

    pub fn pending_file_query(&self) -> Option<&str> {
        let FileSearch::Query {
            prefix,
            end,
            pending: true,
        } = &self.files
        else {
            return None;
        };
        if self.overlay.is_some() || *end != self.draft.cursor() {
            return None;
        }
        let (CompletionKind::File, query) = autocomplete::token(self.draft.split_at_cursor().0)?
        else {
            return None;
        };
        (query == prefix).then_some(query)
    }

    pub fn complete_files(&mut self, query: &str, files: impl IntoIterator<Item = String>) {
        if self.pending_file_query() != Some(query) {
            return;
        }
        self.dismiss_completion();
        self.completion = CompletionState::from_files(query, self.draft.cursor(), files);
        self.dirty = true;
    }

    pub(crate) fn dismiss_completion(&mut self) {
        if let FileSearch::Query { pending, .. } = &mut self.files {
            *pending = false;
        }
        self.completion = None;
    }

    pub(crate) fn clear_completion(&mut self) {
        if let FileSearch::Query { .. } = self.files {
            self.files = FileSearch::Deferred;
        }
        self.completion = None;
    }

    pub fn sending(&self) -> bool {
        self.pending.is_some()
    }

    pub(crate) fn command_in_transfer(&self) -> bool {
        self.pending.as_ref().is_some_and(|sent| {
            sent.current.draft.text().starts_with('/') || self.draft.text().starts_with('/')
        })
    }

    pub fn suspend_draft(&mut self) -> SavedDraft {
        self.overlay = None;
        self.clear_completion();
        self.note = None;
        self.dirty = true;
        let depth = std::mem::take(&mut self.history_pos);
        SavedDraft {
            draft: std::mem::take(&mut self.draft),
            attachments: std::mem::take(&mut self.attachments),
            browsing: self
                .browsing
                .take()
                .map(|draft| (self.history.len() - depth, draft)),
        }
    }

    pub fn restore_draft(&mut self, saved: SavedDraft) {
        self.draft = saved.draft;
        self.attachments = saved.attachments;
        self.history_pos = saved
            .browsing
            .as_ref()
            .map_or(0, |(index, _)| self.history.len().saturating_sub(*index));
        self.browsing = saved.browsing.map(|(_, draft)| draft);
        self.clear_completion();
        crate::app::refresh_completion(self);
        self.dirty = true;
    }

    pub fn reply_images(&self) -> impl DoubleEndedIterator<Item = &Arc<Image>> {
        self.entries.iter().flat_map(Entry::reply_images)
    }

    pub(crate) fn limit_reply_images(&mut self) {
        let mut remaining = crate::media::MAX_IMAGE_BYTES;
        let mut slots = 128;
        let mut keep = |image: &Image| {
            if slots == 0 || image.bytes.len() > remaining {
                slots = 0;
                return false;
            }
            slots -= 1;
            remaining -= image.bytes.len();
            true
        };
        for entry in self.entries.iter_mut().rev() {
            match entry {
                Entry::Assistant { blocks, .. } => {
                    for block in blocks.iter_mut().rev() {
                        if matches!(block, Block::Image(image) if !keep(image)) {
                            *block = Block::Text(IMAGE_UNAVAILABLE.into());
                            self.transcript_epoch = self.transcript_epoch.wrapping_add(1);
                        }
                    }
                }
                Entry::Tool(tool) => {
                    let kept = tool
                        .images
                        .iter()
                        .rev()
                        .take_while(|image| keep(image))
                        .count();
                    if kept < tool.images.len() {
                        tool.images.drain(..tool.images.len() - kept);
                        if !tool.output.is_empty() {
                            tool.output.push('\n');
                        }
                        tool.output.push_str(IMAGE_UNAVAILABLE);
                    }
                }
                Entry::User(_) | Entry::Notice(_) => {}
            }
        }
    }

    pub fn clear_transcript(&mut self) {
        self.transcript_epoch = self.transcript_epoch.wrapping_add(1);
        self.entries.clear();
        #[cfg(feature = "tern")]
        self.previews.clear();
        self.tool_collapsed.clear();
        self.dirty = true;
    }

    pub fn current_selector(&self) -> Option<String> {
        (!self.provider.is_empty() && !self.model_id.is_empty())
            .then(|| format!("{}/{}", self.provider, self.model_id))
    }

    pub fn current_model(&self) -> Option<&ModelChoice> {
        self.models
            .iter()
            .find(|model| model.provider == self.provider && model.id == self.model_id)
    }

    pub fn model_by_selector(&self, selector: &str) -> Option<&ModelChoice> {
        self.models
            .iter()
            .find(|model| model.has_selector(selector))
    }

    pub fn visible_models(&self) -> Vec<usize> {
        let Some(Overlay::Model(picker)) = self.overlay.as_ref() else {
            return Vec::new();
        };
        let query = picker.query.to_lowercase();
        let mut visible: Vec<usize> = self
            .models
            .iter()
            .enumerate()
            .filter(|(_, model)| picker.matches(model, &query))
            .map(|(index, _)| index)
            .collect();
        if picker.query.trim().is_empty() && picker.scope == "all" {
            if let Some(current) = self.current_selector() {
                if let Some(position) = visible
                    .iter()
                    .position(|&index| self.models[index].has_selector(&current))
                {
                    let index = visible.remove(position);
                    visible.insert(0, index);
                }
            }
        }
        visible
    }

    pub fn move_picker_selection(&mut self, delta: isize) {
        let visible = self.visible_models();
        if visible.is_empty() {
            return;
        }
        let Some(Overlay::Model(picker)) = self.overlay.as_mut() else {
            return;
        };
        let current = picker
            .selected
            .as_deref()
            .and_then(|selected| {
                visible
                    .iter()
                    .position(|&index| self.models[index].has_selector(selected))
            })
            .unwrap_or(0);
        let next = current.saturating_add_signed(delta).min(visible.len() - 1);
        picker.select(Some(self.models[visible[next]].selector()));
        self.dirty = true;
    }

    pub fn settle_picker_selection(&mut self) {
        let visible = self.visible_models();
        let Some(Overlay::Model(picker)) = self.overlay.as_mut() else {
            return;
        };
        let still_visible = picker.selected.as_deref().is_some_and(|selected| {
            visible
                .iter()
                .any(|&index| self.models[index].has_selector(selected))
        });
        if !still_visible {
            picker.select(visible.first().map(|&index| self.models[index].selector()));
        }
    }

    pub fn provider_scopes(&self) -> Vec<(String, String, usize)> {
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for model in &self.models {
            *counts.entry(model.provider.clone()).or_default() += 1;
        }
        let mut scopes: Vec<(String, String, usize)> = counts
            .into_iter()
            .map(|(provider, count)| (provider_label(&provider), provider, count))
            .collect();
        scopes.sort_by_key(|(label, _, _)| label.to_lowercase());
        scopes
    }

    pub fn picker_level(&self) -> Option<String> {
        let Some(Overlay::Model(picker)) = self.overlay.as_ref() else {
            return None;
        };
        let selected = picker
            .selected
            .as_deref()
            .and_then(|selector| self.model_by_selector(selector))?;
        if let Some(pending) = picker.pending_level.as_ref() {
            if selected.thinking_levels.contains(pending) {
                return Some(pending.clone());
            }
        }
        clamped_level(&selected.thinking_levels, &self.thinking)
    }

    pub fn step_picker_level(&mut self, delta: isize) {
        let Some(current_level) = self.picker_level() else {
            return;
        };
        let Some(Overlay::Model(picker)) = self.overlay.as_ref() else {
            return;
        };
        let Some(selected) = picker
            .selected
            .as_deref()
            .and_then(|selector| self.model_by_selector(selector))
        else {
            return;
        };
        let levels = &selected.thinking_levels;
        if levels.is_empty() {
            return;
        }
        let current = levels
            .iter()
            .position(|step| *step == current_level)
            .unwrap_or(0) as isize;
        let next = (current + delta).clamp(0, levels.len() as isize - 1) as usize;
        let next_level = levels[next].clone();
        if let Some(Overlay::Model(picker)) = self.overlay.as_mut() {
            picker.pending_level = Some(next_level);
        }
        self.dirty = true;
    }

    pub fn record_output_rate(&mut self, now_ms: u64, tokens: u64) {
        if self
            .rate_samples
            .back()
            .is_some_and(|&(_, last)| tokens < last)
        {
            self.rate_samples.clear();
        }
        self.rate_samples.push_back((now_ms, tokens));
        while let Some(&(at, _)) = self.rate_samples.front() {
            if now_ms.saturating_sub(at) > 3_000 {
                self.rate_samples.pop_front();
            } else {
                break;
            }
        }
        if let (Some(&(first_at, first_tokens)), Some(&(last_at, last_tokens))) =
            (self.rate_samples.front(), self.rate_samples.back())
        {
            let elapsed_ms = last_at.saturating_sub(first_at);
            if elapsed_ms >= 200 && last_tokens > first_tokens {
                self.rate =
                    Some((last_tokens - first_tokens) as f64 / (elapsed_ms as f64 / 1_000.0));
            }
        }
        self.dirty = true;
    }

    pub fn reset_rate(&mut self) {
        self.rate = None;
        self.rate_samples.clear();
    }

    pub(crate) fn reset_session(&mut self) {
        self.clear_transcript();
        self.history_pos = 0;
        self.browsing = None;
        self.ready = false;
        self.session_id.clear();
        self.session_file = None;
        self.session_name = None;
        self.context_tokens = 0;
        self.context_window = 0;
        self.auto_compaction = false;
        self.cost = 0.0;
        self.input_tokens = 0;
        self.output_tokens = 0;
        self.cache_read = 0;
        self.cache_write = 0;
        self.total_tokens = 0;
        self.user_messages = 0;
        self.assistant_messages = 0;
        self.tool_calls = 0;
        self.tool_results = 0;
        self.stats_updated_at_ms = None;
        self.streaming = false;
        self.turn_started_at_ms = None;
        self.reset_rate();
        self.queued = 0;
    }

    pub fn apply_move(&mut self, cwd: String, fresh: bool) {
        if fresh {
            self.reset_session();
        }
        self.ready = false;
        self.overlay = None;
        self.clear_completion();
        self.note = None;
        self.pending_notice = Some(format!("Moved to {cwd}"));
        if let FileSearch::Local(files) = &mut self.files {
            files.take();
        }
        self.cwd = cwd;
        self.dirty = true;
    }

    pub fn tool_collapsed(&self, tool: &Tool) -> bool {
        self.tool_collapsed
            .get(&tool.id)
            .copied()
            .unwrap_or(tool.phase != ToolPhase::Running)
    }

    pub fn set_tool_collapsed(&mut self, id: &str, collapsed: bool) {
        if id.is_empty() || self.tool_collapsed.get(id) == Some(&collapsed) {
            return;
        }
        self.tool_collapsed.insert(id.to_string(), collapsed);
        self.dirty = true;
    }

    pub fn context_percent(&self) -> f64 {
        if self.context_window == 0 {
            0.0
        } else {
            self.context_tokens as f64 / self.context_window as f64 * 100.0
        }
    }

    pub fn set_note(&mut self, note: String) {
        self.note = Some(note);
        self.dirty = true;
    }

    pub fn push_entry(&mut self, entry: Entry) {
        let has_images = entry.reply_images().next().is_some();
        self.entries.push(entry);
        if has_images {
            self.limit_reply_images();
        }
        self.dirty = true;
    }

    pub fn replace_streaming(
        &mut self,
        mut blocks: Vec<Block>,
        error: Option<String>,
        aborted: Option<bool>,
        now_ms: u64,
    ) {
        let streaming = aborted.is_none();
        let aborted = aborted.unwrap_or(false);
        let has_images = blocks.iter().any(|block| matches!(block, Block::Image(_)));
        if has_images && !streaming {
            let last = self
                .entries
                .iter()
                .rev()
                .find(|entry| !matches!(entry, Entry::Tool(_)));
            if matches!(last, Some(Entry::Assistant {
                blocks: previous, streaming: false, error: prior_error, aborted: prior_aborted, ..
            }) if previous == &blocks && prior_error == &error && *prior_aborted == aborted)
            {
                return;
            }
        }
        if let Some(Entry::Assistant {
            blocks: existing,
            streaming: is_streaming,
            error: existing_error,
            aborted: existing_aborted,
            started_at_ms,
            settled_at_ms,
        }) = self.entries.iter_mut().rev().find(|entry| {
            matches!(
                entry,
                Entry::Assistant {
                    streaming: true,
                    ..
                }
            )
        }) {
            if has_images {
                for (new, old) in blocks.iter_mut().zip(existing.iter()) {
                    if let (Block::Image(new), Block::Image(old)) = (new, old) {
                        if new.as_ref() == old.as_ref() {
                            *new = Arc::clone(old);
                        }
                    }
                }
            }
            *existing = blocks;
            *is_streaming = streaming;
            *existing_error = error;
            *existing_aborted = aborted;
            if started_at_ms.is_none() {
                *started_at_ms = Some(now_ms);
            }
            if !streaming {
                *settled_at_ms = Some(now_ms);
            }
        } else {
            self.entries.push(Entry::Assistant {
                blocks,
                streaming,
                error,
                aborted,
                started_at_ms: Some(now_ms),
                settled_at_ms: (!streaming).then_some(now_ms),
            });
        }
        if has_images {
            self.limit_reply_images();
        }
        self.dirty = true;
    }

    pub fn update_tool(&mut self, id: &str, update: impl FnOnce(&mut Tool)) -> bool {
        if let Some(Entry::Tool(tool)) = self
            .entries
            .iter_mut()
            .rev()
            .find(|entry| matches!(entry, Entry::Tool(tool) if tool.id == id))
        {
            update(tool);
            if !tool.images.is_empty() {
                self.limit_reply_images();
            }
            self.dirty = true;
            return true;
        }
        false
    }

    pub fn ensure_tool(&mut self, tool: Tool) {
        if let Some(Entry::Tool(existing)) = self
            .entries
            .iter_mut()
            .rev()
            .find(|entry| matches!(entry, Entry::Tool(existing) if existing.id == tool.id))
        {
            if existing.started_at_ms.is_none()
                && !tool.args.is_null()
                && existing.args != tool.args
            {
                existing.args = tool.args;
                self.dirty = true;
            }
            return;
        }
        self.push_entry(Entry::tool(tool));
    }
}
