use serde::Deserialize;
use serde_json::{Map, Value};
use std::mem;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::media::{Image, MAX_IMAGE_BYTES};

use crate::autocomplete::{self, CompletionKind};
use crate::model::{
    blocks_of, pending_tools, App, Attachment, CatalogStatus, Entry, FileSearch, ModelChoice,
    ModelPickerState, Msg, Overlay, PromptDraft, Submission, Tool, ToolPhase,
};
use crate::paste;
use crate::protocol::{
    decode, AgentMessage, CommandsData, Frame, MessagesData, ModelInfo, ModelsData, PromptCommand,
    SessionState, SessionStats, ToolOutput,
};
use crate::rpc::{PickerRequest, Rpc};

const FOLLOW_UP_SENT: &str = "Follow-up sent";

pub fn initial_commands(rpc: &mut Rpc) -> Result<(), String> {
    rpc.history_request = Some(rpc.request("get_messages", Map::<String, Value>::new())?);
    for command in ["get_state", "get_session_stats", "get_commands"] {
        rpc.send_simple(command)?;
    }
    Ok(())
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub fn drain_events(rpc: &mut Rpc, app: &mut App) -> Result<(), String> {
    let time = now_ms();
    while let Ok(message) = rpc.events().try_recv() {
        let line = message?;
        match serde_json::from_str(&line) {
            Ok(frame) => apply_frame(rpc, app, frame, time),
            Err(error) => app.set_note(format!("Invalid Eukhe response: {error}")),
        }
    }
    refresh_stats_if_needed(rpc, app);
    Ok(())
}

fn send(rpc: &mut Rpc, app: &mut App, command: &str, payload: Map<String, Value>) {
    if let Err(error) = rpc.send(command, payload) {
        app.set_note(error);
    }
}

fn send_simple(rpc: &mut Rpc, app: &mut App, command: &str) {
    if let Err(error) = rpc.send_simple(command) {
        app.set_note(error);
    }
}

fn string_fields(pairs: &[(&str, &str)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_string(), Value::String((*value).to_string())))
        .collect()
}

pub fn apply_frame(rpc: &mut Rpc, app: &mut App, frame: Frame, now_ms: u64) {
    match frame {
        Frame::Response {
            id,
            command,
            success,
            data,
            error,
        } => {
            match command.as_str() {
                "prompt" => {
                    if let Some(sent) = app
                        .pending
                        .take_if(|pending| Some(&pending.id) == id.as_ref())
                    {
                        settle_submission(rpc, app, sent, success, error);
                    }
                    return;
                }
                "get_available_models" => {
                    if id.is_none() || rpc.catalog_request != id {
                        return;
                    }
                    rpc.catalog_request = None;
                }
                "get_messages" => {
                    if rpc.history_request.as_ref() != id.as_ref() || id.is_none() {
                        return;
                    }
                    rpc.history_request = None;
                }
                "new_session" => {
                    if id.is_none() || rpc.new_session != id {
                        return;
                    }
                    rpc.new_session = None;
                    app.dirty = true;
                    if !success {
                        app.set_note(
                            error.unwrap_or_else(|| "Could not start a new session".into()),
                        );
                    } else if data.get("cancelled").and_then(Value::as_bool) != Some(true) {
                        app.reset_session();
                        app.note = None;
                        app.clear_completion();
                        if let Err(error) = initial_commands(rpc) {
                            app.set_note(error);
                        }
                    }
                    return;
                }
                _ => {}
            }
            if let Some((_, request)) = rpc
                .picker
                .take_if(|(pending, _)| Some(&*pending) == id.as_ref())
            {
                if !success {
                    app.set_note(error.unwrap_or_else(|| "request failed".into()));
                    if !matches!(request, PickerRequest::State) {
                        picker_request(rpc, app, "get_state", Map::new(), PickerRequest::State);
                    }
                    return;
                }
                match request {
                    PickerRequest::Model { selector, level } => {
                        let Some(model) = decode::<ModelInfo>(&data) else {
                            app.set_note("Invalid model acknowledgement".into());
                            picker_request(rpc, app, "get_state", Map::new(), PickerRequest::State);
                            return;
                        };
                        apply_model(app, &model);
                        app.needs_stats_refresh = true;
                        app.dirty = true;
                        if app.current_selector().as_ref() != Some(&selector) {
                            app.set_note("Backend selected a different model".into());
                        } else if let Some(level) = level {
                            picker_request(
                                rpc,
                                app,
                                "set_thinking_level",
                                string_fields(&[("level", &level)]),
                                PickerRequest::Thinking,
                            );
                            return;
                        }
                    }
                    PickerRequest::State => {
                        if app.note.as_deref() == Some(PICKER_BUSY) {
                            app.note = None;
                        }
                        apply_response(app, &command, true, &data, None, now_ms);
                        return;
                    }
                    PickerRequest::Thinking => {}
                }
                picker_request(rpc, app, "get_state", Map::new(), PickerRequest::State);
            } else if !matches!(
                command.as_str(),
                "set_model" | "set_thinking_level" | "cycle_thinking_level"
            ) {
                apply_response(app, &command, success, &data, error.as_deref(), now_ms);
            }
        }
        Frame::AgentStart => {
            app.streaming = true;
            app.turn_started_at_ms = Some(now_ms);
            app.reset_rate();
            app.dirty = true;
        }
        Frame::AgentEnd => {
            app.streaming = false;
            clear_follow_up_notice(app);
            for entry in app
                .entries
                .iter_mut()
                .rev()
                .take_while(|entry| !matches!(entry, Entry::User(_)))
            {
                match entry {
                    Entry::Tool(tool)
                        if matches!(tool.phase, ToolPhase::Pending | ToolPhase::Running) =>
                    {
                        tool.phase = ToolPhase::Cancelled;
                        tool.ended_at_ms = Some(now_ms);
                    }
                    Entry::Assistant {
                        streaming,
                        settled_at_ms,
                        ..
                    } if *streaming => {
                        *streaming = false;
                        *settled_at_ms = Some(now_ms);
                    }
                    _ => {}
                }
            }
            app.needs_stats_refresh = true;
            app.turn_started_at_ms = None;
            app.reset_rate();
            app.dirty = true;
        }
        Frame::MessageStart { message } => apply_message_start(app, &message, now_ms),
        Frame::MessageUpdate {
            message,
            output_tokens,
        } => {
            if message.role != "assistant" {
                return;
            }
            app.replace_streaming(
                blocks_of(&message),
                message.error_message.clone(),
                None,
                now_ms,
            );
            if let Some(tokens) = output_tokens {
                app.record_output_rate(now_ms, tokens);
            }
            ensure_pending_tools(app, &message);
        }
        Frame::MessageEnd { message } => {
            if message.role == "assistant" {
                app.replace_streaming(
                    blocks_of(&message),
                    message.error_message.clone(),
                    Some(message.aborted()),
                    now_ms,
                );
                app.needs_stats_refresh = true;
            } else if message.role == "toolResult" {
                if let Some(id) = message.tool_call_id {
                    finish_tool(
                        app,
                        id,
                        message.tool_name,
                        ToolOutput {
                            content: message.content,
                            details: message.details,
                        },
                        message.is_error.unwrap_or(false),
                        now_ms,
                    );
                }
                return;
            }
            ensure_pending_tools(app, &message);
            app.dirty = true;
        }
        Frame::ToolExecutionStart {
            tool_call_id,
            tool_name,
            args,
        } => {
            let id = tool_call_id;
            app.ensure_tool(Tool::new(id.clone(), tool_name, args));
            app.update_tool(&id, |tool| {
                tool.phase = ToolPhase::Running;
                tool.started_at_ms = Some(now_ms);
            });
        }
        Frame::ToolExecutionUpdate {
            tool_call_id,
            partial_result,
        } => {
            if let Some(output) = tool_output(partial_result) {
                app.update_tool(&tool_call_id, |tool| tool.apply_output(&output, false));
            }
        }
        Frame::ToolExecutionEnd {
            tool_call_id,
            tool_name,
            result,
            is_error,
        } => {
            finish_tool(
                app,
                tool_call_id,
                tool_name,
                tool_output(result).unwrap_or_default(),
                is_error,
                now_ms,
            );
        }
        Frame::TurnEnd { error } => {
            if let Some(error) = error {
                app.push_entry(Entry::notice(format!("Error: {error}")));
            }
        }
        Frame::SessionInfoChanged { name } => {
            app.session_name = name;
            app.dirty = true;
        }
        Frame::ThinkingLevelChanged { level } => {
            app.thinking = level;
            app.dirty = true;
        }
        Frame::CompactionStart => app.set_note("Compacting context...".to_string()),
        Frame::CompactionEnd => {
            app.note = None;
            app.needs_stats_refresh = true;
            app.dirty = true;
        }
        Frame::AutoRetryStart { error_message } => {
            app.set_note(error_message.unwrap_or_else(|| "Retrying...".to_string()));
        }
        Frame::AutoRetryEnd => {
            app.note = None;
            app.dirty = true;
        }
        Frame::Other => {}
    }
}

fn ensure_pending_tools(app: &mut App, message: &AgentMessage) {
    for tool in pending_tools(message) {
        app.ensure_tool(tool);
    }
}

fn clear_follow_up_notice(app: &mut App) {
    if app.note.as_deref() == Some(FOLLOW_UP_SENT) {
        app.note = None;
    }
}

fn apply_message_start(app: &mut App, message: &AgentMessage, now_ms: u64) {
    match message.role.as_str() {
        "assistant" => app.replace_streaming(
            blocks_of(message),
            message.error_message.clone(),
            None,
            now_ms,
        ),
        "user" => {
            clear_follow_up_notice(app);
            app.push_entry(Entry::user(message.text()));
        }
        _ => {}
    }
}

fn apply_response(
    app: &mut App,
    command: &str,
    success: bool,
    data: &Value,
    error: Option<&str>,
    now_ms: u64,
) {
    if command == "get_available_models" {
        let result = if success {
            ModelsData::deserialize(data).map_err(|error| format!("Invalid model catalog: {error}"))
        } else {
            Err(error.unwrap_or("Could not load models").to_owned())
        };
        apply_catalog(app, result);
        return;
    }
    if !success {
        app.set_note(error.unwrap_or("request failed").to_string());
        return;
    }
    match command {
        "get_state" => {
            if let Some(state) = decode::<SessionState>(data) {
                apply_state(app, state);
            } else {
                app.set_note("Eukhe returned invalid session state".into());
            }
        }
        "get_messages" => {
            if let Some(messages) = decode::<MessagesData>(data) {
                app.clear_transcript();
                app.entries = history_entries(messages.messages);
                app.limit_reply_images();
                if let Some(notice) = app.pending_notice.take() {
                    app.entries.push(Entry::Notice(notice));
                }
                app.dirty = true;
            }
        }
        "get_session_stats" => {
            if let Some(stats) = decode::<SessionStats>(data) {
                apply_stats(app, stats);
                app.stats_updated_at_ms = Some(now_ms);
            }
        }
        "get_commands" => {
            if let Some(commands) = decode::<CommandsData>(data) {
                app.commands = commands.commands;
                refresh_completion(app);
            }
        }
        _ => {
            app.note = None;
            app.dirty = true;
        }
    }
}

fn apply_catalog(app: &mut App, result: Result<ModelsData, String>) {
    let status = match result {
        Ok(data) if !data.models.is_empty() => {
            app.models = data.models.into_iter().map(ModelChoice::from).collect();
            CatalogStatus::Ready
        }
        Ok(_) => CatalogStatus::Error("No models available. Check eukhe login.".into()),
        Err(error) => CatalogStatus::Error(error),
    };
    if let CatalogStatus::Error(_) = status {
        app.models.clear();
    }
    if let Some(Overlay::Model(picker)) = app.overlay.as_mut() {
        picker.status = status;
        app.settle_picker_selection();
        app.dirty = true;
    }
}

fn apply_state(app: &mut App, state: SessionState) {
    app.ready = true;
    if let Some(file) = state.session_file {
        app.session_file = Some(file);
    }
    if let Some(model) = state.model.as_ref() {
        apply_model(app, model);
    }
    if let Some(thinking) = state.thinking_level {
        app.thinking = thinking;
    }
    if let Some(streaming) = state.is_streaming {
        app.streaming = streaming;
    }
    if let Some(session_id) = state.session_id {
        app.session_id = session_id;
    }
    if let Some(auto_compaction) = state.auto_compaction_enabled {
        app.auto_compaction = auto_compaction;
    }
    app.session_name = state.session_name;
    if let Some(actions) = state.session_actions {
        app.queued = actions.queued_count;
    }
    app.dirty = true;
}

fn apply_model(app: &mut App, model: &ModelInfo) {
    app.model_id = model.id.clone();
    app.model = model.name.clone().unwrap_or_else(|| model.id.clone());
    app.provider = model.provider.clone();
}

fn apply_stats(app: &mut App, stats: SessionStats) {
    app.session_file = stats.session_file;
    app.cost = stats.cost;
    if let Some(tokens) = stats.tokens {
        app.input_tokens = tokens.input;
        app.output_tokens = tokens.output;
        app.cache_read = tokens.cache_read;
        app.cache_write = tokens.cache_write;
        app.total_tokens = tokens.total;
    }
    if let Some(context) = stats.context_usage {
        app.context_tokens = context.tokens;
        app.context_window = context.context_window;
    }
    app.user_messages = stats.user_messages;
    app.assistant_messages = stats.assistant_messages;
    app.tool_calls = stats.tool_calls;
    app.tool_results = stats.tool_results;
    app.dirty = true;
}

fn history_entries(messages: Vec<AgentMessage>) -> Vec<Entry> {
    let mut entries = Vec::with_capacity(messages.len());
    let mut pending = Vec::new();
    for message in messages {
        match message.role.as_str() {
            "user" => {
                pending.clear();
                entries.push(Entry::user(message.text()));
            }
            "assistant" => {
                pending = pending_tools(&message);
                entries.push(Entry::assistant(&message, false));
            }
            "toolResult" => {
                let id = message.tool_call_id.as_deref().unwrap_or_default();
                let mut tool = match pending.iter().position(|tool| tool.id == id) {
                    Some(index) => pending.swap_remove(index),
                    None => Tool::new(
                        id,
                        message.tool_name.as_deref().unwrap_or("tool"),
                        Value::Null,
                    ),
                };
                let output = ToolOutput {
                    content: message.content,
                    details: message.details,
                };
                tool.apply_output(&output, true);
                tool.finish(message.is_error.unwrap_or(false), output.content.last());
                entries.push(Entry::tool(tool));
            }
            _ => {}
        }
    }
    entries
}

fn tool_output(result: Value) -> Option<ToolOutput> {
    match result {
        Value::String(text) => Some(ToolOutput {
            content: vec![crate::protocol::ContentBlock::Text { text }],
            details: None,
        }),
        value => serde_json::from_value(value).ok(),
    }
}

fn finish_tool(
    app: &mut App,
    id: String,
    name: Option<String>,
    output: ToolOutput,
    is_error: bool,
    now_ms: u64,
) {
    let finish = |tool: &mut Tool| {
        tool.apply_output(&output, true);
        tool.ended_at_ms = Some(now_ms);
        tool.finish(is_error, output.content.last());
    };
    if !app.update_tool(&id, finish) {
        let mut tool = Tool::new(id, name.unwrap_or_else(|| "tool".into()), Value::Null);
        finish(&mut tool);
        app.push_entry(Entry::tool(tool));
    }
}

pub fn attach_images(app: &mut App, images: Vec<Image>) -> Result<(), String> {
    if app.overlay.is_some() {
        return Err("Close the panel before attaching an image".into());
    }
    let pending = app
        .pending
        .iter()
        .flat_map(|sent| std::iter::once(&sent.current).chain(&sent.waiting))
        .flat_map(|prompt| &prompt.attachments);
    let current = app
        .attachments
        .iter()
        .chain(pending)
        .filter_map(|item| match item {
            Attachment::Image { image, .. } => Some(image.as_ref()),
            Attachment::TextChip { .. } => None,
        });
    let size = current
        .chain(&images)
        .map(|image| image.bytes.len())
        .sum::<usize>();
    if size > MAX_IMAGE_BYTES {
        return Err("Images exceed the 50 MiB attachment limit".into());
    }
    app.attachments
        .extend(images.into_iter().map(|image| Attachment::Image {
            image: image.into(),
            blob: None,
        }));
    app.note = None;
    app.dirty = true;
    Ok(())
}

pub fn paste_text(app: &mut App, text: String) {
    if let Some(overlay) = &mut app.overlay {
        if let Overlay::Model(picker) = overlay {
            picker.query.push_str(&text);
            app.settle_picker_selection();
            app.dirty = true;
        }
        return;
    }
    if paste::should_collapse_text(&text) {
        app.attachments.push(Attachment::TextChip { text });
    } else {
        app.draft.insert(&text);
        refresh_completion(app);
    }
    app.dirty = true;
}

#[derive(Default)]
pub struct Key<'a> {
    pub name: &'a str,
    pub text: Option<&'a str>,
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub meta: bool,
}

pub fn handle_key(rpc: &mut Rpc, app: &mut App, key: &Key<'_>) {
    let models = key.name == "p" && (key.ctrl || key.alt || key.meta);
    if app.pasting
        && (app.overlay.is_some() || models || (key.ctrl && matches!(key.name, "g" | "t" | "d")))
    {
        app.set_note("Wait for the paste to finish".into());
        return;
    }
    if app.overlay.is_some() {
        handle_overlay_key(rpc, app, key);
        return;
    }
    if models {
        open_models(rpc, app, "");
        return;
    }
    if key.shift && key.name == "tab" {
        cycle_thinking(rpc, app);
        return;
    }
    if app.completion.is_some() || app.pending_file_query().is_some() {
        match key.name {
            "up" => {
                if let Some(completion) = app.completion.as_mut() {
                    completion.move_selection(-1);
                }
                app.dirty = true;
                return;
            }
            "down" => {
                if let Some(completion) = app.completion.as_mut() {
                    completion.move_selection(1);
                }
                app.dirty = true;
                return;
            }
            "tab" | "enter" if !key.shift && !key.alt => {
                accept_completion(app);
                return;
            }
            "escape" => {
                app.dismiss_completion();
                app.dirty = true;
                return;
            }
            _ => {}
        }
    }
    if !key.ctrl && !key.alt && !key.meta {
        if let Some(text) = key.text {
            app.draft.insert(text);
            refresh_completion(app);
            app.dirty = true;
            return;
        }
    }
    match key.name {
        "enter" if key.shift || key.alt => app.draft.insert("\n"),
        "enter" => {
            submit(rpc, app);
            return;
        }
        "backspace" if app.draft.is_empty() => {
            app.attachments.pop();
        }
        "backspace" => app.draft.backspace(),
        "delete" => app.draft.delete(),
        "left" => app.draft.move_by(-1),
        "right" => app.draft.move_by(1),
        "home" => app.draft.move_to_line(true),
        "end" => app.draft.move_to_line(false),
        "up" => {
            navigate_history(app, true);
            return;
        }
        "down" => {
            navigate_history(app, false);
            return;
        }
        "escape" if app.streaming || app.sending() => stop_turn(rpc, app),
        "escape" => {
            app.draft.clear();
            app.note = None;
        }
        "tab" => {}
        _ if key.ctrl => handle_ctrl(rpc, app, key.name),
        _ => return,
    }
    refresh_completion(app);
    app.dirty = true;
}

#[cfg(feature = "tern")]
pub fn apply_native_edit(app: &mut App, edit: &tern_sdk::wire::Edit) {
    if !app
        .draft
        .apply_native_edit(edit.from, edit.to, &edit.text, edit.cursor, edit.len)
    {
        app.set_note("The draft changed before this edit arrived. Try again.".into());
        return;
    }
    refresh_completion(app);
    app.dirty = true;
}

pub fn undo_draft(app: &mut App) {
    app.draft.undo();
    refresh_completion(app);
    app.dirty = true;
}

pub fn refresh_completion(app: &mut App) {
    if app.overlay.is_some() {
        app.dismiss_completion();
        return;
    }
    let Some(token) = autocomplete::token(app.draft.split_at_cursor().0) else {
        app.dirty |= app.completion.is_some();
        app.clear_completion();
        return;
    };
    let cursor = app.draft.cursor();
    let files: &[String] = match (token, &mut app.files) {
        ((CompletionKind::Command, _), search) => {
            if let FileSearch::Query { .. } = search {
                *search = FileSearch::Deferred;
            }
            &[]
        }
        ((CompletionKind::File, _), FileSearch::Local(files)) => {
            files.get_or_init(|| autocomplete::load_workspace_files(&app.cwd))
        }
        ((CompletionKind::File, query), search) => {
            if let FileSearch::Query {
                prefix,
                end,
                pending,
            } = search
            {
                if *end == cursor && prefix == query {
                    return;
                }
                query.clone_into(prefix);
                *end = cursor;
                *pending = true;
            } else {
                *search = FileSearch::Query {
                    prefix: query.to_owned(),
                    end: cursor,
                    pending: true,
                };
            }
            app.completion = None;
            app.dirty = true;
            return;
        }
    };
    let previous = app
        .completion
        .as_ref()
        .and_then(|state| state.selected_item().map(|item| &item.value));
    let next =
        autocomplete::suggestions_for(token, cursor, &app.commands, files).map(|mut state| {
            if let Some(previous) = previous {
                if let Some(index) = state.items.iter().position(|item| &item.value == previous) {
                    state.selected = index;
                }
            }
            state
        });
    if next != app.completion {
        app.completion = next;
        app.dirty = true;
    }
}

fn accept_completion(app: &mut App) {
    let Some(completion) = app.completion.take() else {
        return;
    };
    let Some(item) = completion.selected_item() else {
        return;
    };
    let cursor = completion.start + item.insert.chars().count();
    app.draft
        .replace_chars(completion.start, completion.end, &item.insert, cursor);
    refresh_completion(app);
    app.dirty = true;
}

fn item_index(item_id: &str) -> Option<usize> {
    item_id
        .rsplit_once("item-")
        .and_then(|(_, index)| index.parse().ok())
}

fn handle_ctrl(rpc: &mut Rpc, app: &mut App, name: &str) {
    match name {
        "c" => {
            if app.streaming || app.sending() {
                stop_turn(rpc, app);
            } else {
                app.quit = true;
            }
        }
        "d" => app.quit = app.draft.is_empty() && app.attachments.is_empty() && !app.sending(),
        "a" => app.draft.move_to_edge(true),
        "e" => app.draft.move_to_edge(false),
        "k" => app.draft.delete_to_end(),
        "z" => app.draft.undo(),
        "g" => open_context(rpc, app),
        "t" => open_usage(rpc, app),
        "u" => app.draft.drop_before_cursor(),
        "w" => app.draft.delete_word(),
        "j" => app.draft.insert("\n"),
        "l" => app.dirty = true,
        _ => {}
    }
}

fn handle_overlay_key(rpc: &mut Rpc, app: &mut App, key: &Key<'_>) {
    if matches!(app.overlay, Some(Overlay::Model(_))) {
        handle_model_picker_key(rpc, app, key);
        return;
    }
    if key.name == "escape" || (key.ctrl && key.name == "c") {
        app.overlay = None;
        app.dirty = true;
        return;
    }
    if key.name == "r" && matches!(app.overlay, Some(Overlay::Usage)) {
        send_simple(rpc, app, "get_session_stats");
    }
}

fn clear_picker_query(app: &mut App) {
    if let Some(Overlay::Model(picker)) = app.overlay.as_mut() {
        picker.query.clear();
    }
    app.settle_picker_selection();
    app.dirty = true;
}

fn cycle_picker_scope(app: &mut App, delta: isize) {
    let mut scopes = vec!["all".to_string()];
    scopes.extend(
        app.provider_scopes()
            .into_iter()
            .map(|(_, provider, _)| format!("provider:{provider}")),
    );
    let Some(Overlay::Model(picker)) = app.overlay.as_ref() else {
        return;
    };
    let current = scopes
        .iter()
        .position(|scope| *scope == picker.scope)
        .unwrap_or(0) as isize;
    let next = scopes[(current + delta).rem_euclid(scopes.len() as isize) as usize].clone();
    if let Some(Overlay::Model(picker)) = app.overlay.as_mut() {
        picker.scope = next;
        picker.pending_level = None;
    }
    app.settle_picker_selection();
    app.dirty = true;
}

fn handle_model_picker_key(rpc: &mut Rpc, app: &mut App, key: &Key<'_>) {
    if key.ctrl && key.name == "c" {
        app.overlay = None;
        app.dirty = true;
        return;
    }
    if (key.ctrl || key.meta) && key.name == "r" {
        request_models(rpc, app);
        return;
    }
    match key.name {
        "escape" => {
            let has_query = matches!(app.overlay.as_ref(), Some(Overlay::Model(picker)) if !picker.query.is_empty());
            if has_query {
                clear_picker_query(app);
            } else {
                app.overlay = None;
                app.dirty = true;
            }
            return;
        }
        "up" => {
            app.move_picker_selection(-1);
            return;
        }
        "down" => {
            app.move_picker_selection(1);
            return;
        }
        "home" | "end" | "pageup" | "pagedown" => {
            let delta = match key.name {
                "home" => isize::MIN,
                "end" => isize::MAX,
                "pageup" => -8,
                _ => 8,
            };
            app.move_picker_selection(delta);
            return;
        }
        "enter" => {
            confirm_model(rpc, app);
            return;
        }
        "tab" => {
            cycle_picker_scope(app, if key.shift { -1 } else { 1 });
            return;
        }
        "left" => {
            app.step_picker_level(-1);
            return;
        }
        "right" => {
            app.step_picker_level(1);
            return;
        }
        "backspace" => {
            if let Some(Overlay::Model(picker)) = app.overlay.as_mut() {
                picker.query.pop();
            }
            app.settle_picker_selection();
            app.dirty = true;
            return;
        }
        _ => {}
    }
    if (key.ctrl || key.meta) && key.name == "u" {
        clear_picker_query(app);
        return;
    }
    if !key.ctrl && !key.alt && !key.meta {
        if let Some(text) = key.text {
            if let Some(Overlay::Model(picker)) = app.overlay.as_mut() {
                picker.query.push_str(text);
            }
            app.settle_picker_selection();
            app.dirty = true;
        }
    }
}

pub fn handle_msg<'a>(rpc: &mut Rpc, app: &'a mut App, msg: Msg) -> Option<&'a Attachment> {
    if app.pasting
        && matches!(
            msg,
            Msg::OpenModel
                | Msg::OpenUsage
                | Msg::OpenContext
                | Msg::CloseOverlay
                | Msg::PickerActivate(_)
                | Msg::ConfirmModel
                | Msg::RetryModels
        )
    {
        app.set_note("Wait for the paste to finish".into());
        return None;
    }
    match msg {
        Msg::Focus => {}
        Msg::Submit(text) => submit_text(rpc, app, text),
        Msg::SubmitDraft => submit(rpc, app),
        Msg::RemoveAttachment(index) => {
            if index < app.attachments.len() {
                app.attachments.remove(index);
                app.dirty = true;
            }
        }
        Msg::CopyAttachment(index) => return app.attachments.get(index),
        #[cfg(feature = "tern")]
        Msg::CopyReply(key) => return app.previews.get(&key),
        Msg::Stop => stop_turn(rpc, app),
        Msg::OpenModel => open_models(rpc, app, ""),
        Msg::OpenUsage => open_usage(rpc, app),
        Msg::OpenContext => open_context(rpc, app),
        Msg::CloseOverlay => {
            app.overlay = None;
            app.dirty = true;
        }
        Msg::CycleThinking => cycle_thinking(rpc, app),
        Msg::RefreshStats => send_simple(rpc, app, "get_session_stats"),
        Msg::PickerSelect(item) => {
            select_picker_model(app, item);
        }
        Msg::PickerActivate(item) => {
            if select_picker_model(app, item) {
                confirm_model(rpc, app);
            }
        }
        Msg::ConfirmModel => confirm_model(rpc, app),
        Msg::RetryModels => request_models(rpc, app),
        Msg::PickerScope(scope) => set_picker_scope(app, &scope),
        Msg::PickerLevel(level) => set_picker_level(app, &level),
        Msg::ClearPickerQuery => clear_picker_query(app),
        Msg::SelectItem(item) => select_item(app, &item),
        Msg::ActivateItem(item) => activate_item(app, &item),
        Msg::ToggleTool { id, collapsed } => app.set_tool_collapsed(&id, collapsed),
    }
    None
}

fn stop_turn(rpc: &mut Rpc, app: &mut App) {
    if let Some(sent) = &mut app.pending {
        let waiting = mem::take(&mut sent.waiting);
        restore_unsent(app, waiting.into_iter());
    }
    match rpc.send_simple("abort") {
        Ok(()) => app.set_note("Stopping".into()),
        Err(error) => app.set_note(error),
    }
}

fn open_models(rpc: &mut Rpc, app: &mut App, query: &str) {
    app.dismiss_completion();
    app.overlay = Some(Overlay::Model(ModelPickerState::new(
        app.current_selector(),
        query,
    )));
    app.settle_picker_selection();
    app.note = None;
    request_models(rpc, app);
}

fn request_models(rpc: &mut Rpc, app: &mut App) {
    let Some(Overlay::Model(picker)) = app.overlay.as_mut() else {
        return;
    };
    app.dirty = true;
    picker.status = if app.models.is_empty() {
        CatalogStatus::Loading
    } else {
        CatalogStatus::Ready
    };
    match rpc.request("get_available_models", Map::new()) {
        Ok(id) => rpc.catalog_request = Some(id),
        Err(error) => {
            rpc.catalog_request = None;
            apply_catalog(app, Err(error));
        }
    }
}

fn open_usage(rpc: &mut Rpc, app: &mut App) {
    app.dismiss_completion();
    app.overlay = Some(Overlay::Usage);
    send(rpc, app, "get_session_stats", Map::new());
    app.dirty = true;
}

fn open_context(rpc: &mut Rpc, app: &mut App) {
    app.dismiss_completion();
    app.overlay = Some(Overlay::Context);
    send(rpc, app, "get_session_stats", Map::new());
    app.dirty = true;
}

pub fn refresh_stats_if_needed(rpc: &mut Rpc, app: &mut App) {
    if app.needs_stats_refresh {
        app.needs_stats_refresh = false;
        send_simple(rpc, app, "get_session_stats");
    }
}

fn select_picker_model(app: &mut App, item: String) -> bool {
    let Some(Overlay::Model(picker)) = app.overlay.as_mut() else {
        return false;
    };
    let Some(model) = app.models.iter().find(|model| model.has_selector(&item)) else {
        return false;
    };
    if !picker.matches(model, &picker.query.to_lowercase()) {
        return false;
    }
    picker.select(Some(item));
    app.dirty = true;
    true
}

fn confirm_model(rpc: &mut Rpc, app: &mut App) {
    if let Some(Overlay::Model(picker)) = &app.overlay {
        if let Some(selected) = picker.selected.clone() {
            pick_model_by_selector(rpc, app, &selected);
        }
    }
}

fn set_picker_scope(app: &mut App, scope: &str) {
    let valid = scope == "all"
        || app
            .provider_scopes()
            .iter()
            .any(|(_, provider, _)| format!("provider:{provider}") == scope);
    if !valid {
        return;
    }
    if let Some(Overlay::Model(picker)) = app.overlay.as_mut() {
        picker.scope = scope.to_string();
        picker.pending_level = None;
    }
    app.settle_picker_selection();
    app.dirty = true;
}

fn set_picker_level(app: &mut App, level: &str) {
    let supported = matches!(
        app.overlay.as_ref(),
        Some(Overlay::Model(picker))
            if picker
                .selected
                .as_deref()
                .and_then(|selector| app.model_by_selector(selector))
                .is_some_and(|model| model.thinking_levels.iter().any(|offered| offered == level))
    );
    if !supported {
        return;
    }
    if let Some(Overlay::Model(picker)) = app.overlay.as_mut() {
        picker.pending_level = Some(level.to_string());
        app.dirty = true;
    }
}

fn select_item(app: &mut App, item: &str) {
    let Some(index) = item_index(item) else {
        return;
    };
    if let Some(completion) = app.completion.as_mut() {
        if index < completion.items.len() {
            completion.selected = index;
            app.dirty = true;
        }
    }
}

fn activate_item(app: &mut App, item: &str) {
    let Some(index) = item_index(item) else {
        return;
    };
    if app.completion.is_some() {
        if let Some(completion) = app.completion.as_mut() {
            completion.selected = index.min(completion.items.len().saturating_sub(1));
        }
        accept_completion(app);
    }
}

const PICKER_BUSY: &str = "Model change pending; retry when confirmed";

fn picker_busy(rpc: &Rpc, app: &mut App) -> bool {
    if rpc.picker.is_none() {
        return false;
    }
    if app.note.is_none() {
        app.set_note(PICKER_BUSY.into());
    }
    true
}

fn cycle_thinking(rpc: &mut Rpc, app: &mut App) {
    if !picker_busy(rpc, app) {
        picker_request(
            rpc,
            app,
            "cycle_thinking_level",
            Map::new(),
            PickerRequest::Thinking,
        );
    }
}

fn picker_request(
    rpc: &mut Rpc,
    app: &mut App,
    command: &str,
    fields: Map<String, Value>,
    request: PickerRequest,
) {
    match rpc.request(command, fields) {
        Ok(id) => rpc.picker = Some((id, request)),
        Err(error) => app.set_note(error),
    }
}

fn pick_model_by_selector(rpc: &mut Rpc, app: &mut App, selector: &str) {
    if picker_busy(rpc, app) {
        return;
    }
    let Some(choice) = app.model_by_selector(selector) else {
        return;
    };
    let pending = match app.overlay.as_ref() {
        Some(Overlay::Model(picker)) if picker.selected.as_deref() == Some(selector) => {
            picker.pending_level.clone()
        }
        _ => None,
    };
    let fields = string_fields(&[("provider", &choice.provider), ("modelId", &choice.id)]);
    app.overlay = None;
    app.note = None;
    app.dirty = true;
    picker_request(
        rpc,
        app,
        "set_model",
        fields,
        PickerRequest::Model {
            selector: selector.to_owned(),
            level: pending,
        },
    );
}

fn submit(rpc: &mut Rpc, app: &mut App) {
    if app.draft.text().trim().is_empty() && app.attachments.is_empty() {
        return;
    }
    if app.pasting || app.command_in_transfer() || !rpc.history_loaded() {
        app.set_note("Wait for the current transfer before sending".into());
        return;
    }
    if picker_busy(rpc, app) {
        return;
    }
    app.note = None;
    app.clear_completion();
    app.dirty = true;
    let draft = mem::take(&mut app.draft);
    let text = draft.text();
    if let Some(command) = text.strip_prefix('/') {
        if handle_slash(rpc, app, command) {
            remember(app, draft.into_text());
            return;
        }
    }
    let attachments = if text.starts_with('/') {
        Vec::new()
    } else {
        mem::take(&mut app.attachments)
    };
    let input = PromptDraft { draft, attachments };
    if let Some(sent) = &mut app.pending {
        sent.waiting.push_back(input);
    } else {
        send_prompt(rpc, app, input, std::collections::VecDeque::new());
    }
}

fn send_prompt(
    rpc: &mut Rpc,
    app: &mut App,
    current: PromptDraft,
    waiting: std::collections::VecDeque<PromptDraft>,
) {
    let command = PromptCommand::new(current.draft.text(), &current.attachments);
    match rpc.request("prompt", command) {
        Ok(id) => {
            app.pending = Some(Submission {
                id,
                current,
                waiting,
            })
        }
        Err(error) => {
            restore_unsent(app, std::iter::once(current).chain(waiting));
            app.set_note(error);
        }
    }
}

pub fn submit_text(rpc: &mut Rpc, app: &mut App, text: String) {
    if !app.draft.is_empty() || !app.attachments.is_empty() {
        app.set_note("Finish your current draft before accepting another prompt".into());
        return;
    }
    app.draft.replace(text);
    submit(rpc, app);
}

fn remember(app: &mut App, text: String) {
    if !text.is_empty() && app.history.last() != Some(&text) {
        app.history.push(text);
    }
    app.browsing = None;
    app.history_pos = 0;
}

fn settle_submission(
    rpc: &mut Rpc,
    app: &mut App,
    mut sent: Submission,
    success: bool,
    error: Option<String>,
) {
    app.dirty = true;
    if !success {
        restore_unsent(app, std::iter::once(sent.current).chain(sent.waiting));
        app.set_note(error.unwrap_or_else(|| "Prompt rejected".into()));
        return;
    }
    if app.streaming && app.note.is_none() && !sent.current.draft.text().starts_with('/') {
        app.set_note(FOLLOW_UP_SENT.into());
    }
    remember(app, sent.current.draft.into_text());
    if let Some(next) = sent.waiting.pop_front() {
        send_prompt(rpc, app, next, sent.waiting);
    }
}

fn restore_unsent(app: &mut App, mut inputs: impl Iterator<Item = PromptDraft>) {
    let Some(mut first) = inputs.next() else {
        return;
    };
    let editor = PromptDraft {
        draft: mem::take(&mut app.draft),
        attachments: mem::take(&mut app.attachments),
    };
    for mut next in inputs.chain(std::iter::once(editor)) {
        if !next.draft.is_empty() {
            first.draft.move_to_edge(false);
            if !first.draft.is_empty() {
                first.draft.insert("\n\n");
            }
            first.draft.insert(next.draft.text());
        }
        first.attachments.append(&mut next.attachments);
    }
    app.draft = first.draft;
    app.attachments = first.attachments;
    refresh_completion(app);
    app.dirty = true;
}

fn handle_slash(rpc: &mut Rpc, app: &mut App, command: &str) -> bool {
    let mut parts = command.split_whitespace();
    let name = parts.next().unwrap_or_default();
    match name {
        "models" | "model" => open_models(rpc, app, command.trim_start()[name.len()..].trim()),
        "context" => open_context(rpc, app),
        "usage" => open_usage(rpc, app),
        "help" | "keys" | "hotkeys" => app.overlay = Some(Overlay::Help),
        "clear" => {
            rpc.history_request = None;
            app.clear_transcript();
        }
        "thinking" | "effort" => match parts.next() {
            None => app.set_note(format!("Thinking: {}", app.thinking)),
            Some(level) => picker_request(
                rpc,
                app,
                "set_thinking_level",
                string_fields(&[("level", level)]),
                PickerRequest::Thinking,
            ),
        },
        "new" => match rpc.request("new_session", Map::<String, Value>::new()) {
            Ok(id) => rpc.new_session = Some(id),
            Err(error) => app.set_note(error),
        },
        "compact" if parts.next().is_none() => send_simple(rpc, app, "compact"),
        "quit" | "exit" => app.quit = true,
        _ => return false,
    }
    true
}

fn navigate_history(app: &mut App, previous: bool) {
    if app.sending() || app.history.is_empty() {
        return;
    }
    let next = if previous {
        (app.history_pos + 1).min(app.history.len())
    } else {
        app.history_pos.saturating_sub(1)
    };
    if next == app.history_pos {
        return;
    }
    if app.history_pos == 0 {
        app.browsing = Some(mem::take(&mut app.draft));
    }
    app.history_pos = next;
    if next == 0 {
        if let Some(draft) = app.browsing.take() {
            app.draft = draft;
        }
    } else {
        app.draft
            .replace(app.history[app.history.len() - next].clone());
    }
    refresh_completion(app);
    app.dirty = true;
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::model::Block;
    use serde_json::json;

    fn echo_rpc() -> Result<Rpc, String> {
        Rpc::spawn(std::process::Command::new("cat"), || {})
    }

    fn next_command(rpc: &Rpc) -> Result<Value, String> {
        let line = rpc
            .events()
            .recv_timeout(std::time::Duration::from_secs(2))
            .map_err(|error| error.to_string())??;
        serde_json::from_str(&line).map_err(|error| error.to_string())
    }

    fn reply(
        rpc: &mut Rpc,
        app: &mut App,
        request: &Value,
        success: bool,
        data: Value,
    ) -> Result<(), String> {
        let frame = Frame::Response {
            command: request["type"]
                .as_str()
                .ok_or("missing request type")?
                .into(),
            id: request["id"].as_str().map(str::to_owned),
            success,
            error: (!success).then(|| "denied".into()),
            data,
        };
        apply_frame(rpc, app, frame, 0);
        Ok(())
    }

    fn press(rpc: &mut Rpc, app: &mut App, name: &str, ctrl: bool) {
        handle_key(
            rpc,
            app,
            &Key {
                name,
                ctrl,
                ..Key::default()
            },
        );
    }

    #[test]
    fn deferred_files_replace_only_the_unicode_prefix_in_host_order() -> Result<(), String> {
        let mut rpc = echo_rpc()?;
        let mut app = App::new(".".into());
        app.defer_file_search();
        paste_text(&mut app, "東 𐐀 @éc尾".into());
        press(&mut rpc, &mut app, "left", false);
        assert_eq!(app.pending_file_query(), Some("éc"));
        app.complete_files("éc尾", ["stale".into()]);
        assert!(app.completion.is_none());
        app.complete_files("éc", ["src/École.rs".into(), "éc.txt".into()]);
        assert_eq!(app.pending_file_query(), None);
        app.complete_files("éc", ["duplicate".into()]);
        refresh_completion(&mut app);
        let state = app.completion.as_ref().ok_or("missing files")?;
        assert_eq!((state.start, state.end), (4, 7));
        assert_eq!(state.items[0].value, "src/École.rs");
        press(&mut rpc, &mut app, "tab", false);
        assert_eq!(app.draft.split_at_cursor(), ("東 𐐀 @src/École.rs ", "尾"));
        press(&mut rpc, &mut app, "z", true);
        assert_eq!(app.pending_file_query(), Some("éc"));
        app.complete_files("éc", ["first".into(), "second".into()]);
        press(&mut rpc, &mut app, "down", false);
        press(&mut rpc, &mut app, "enter", false);
        assert_eq!(app.draft.text(), "東 𐐀 @second 尾");
        assert!(!app.sending());
        Ok(())
    }

    #[test]
    fn awaiting_files_owns_navigation_and_escape_without_stopping_a_turn() -> Result<(), String> {
        let mut rpc = echo_rpc()?;
        let mut app = App::new(".".into());
        app.defer_file_search();
        app.history.push("previous".into());
        app.streaming = true;
        paste_text(&mut app, "read @".into());
        for key in ["up", "down", "tab", "enter"] {
            press(&mut rpc, &mut app, key, false);
            assert_eq!(app.draft.text(), "read @");
            assert_eq!(app.pending_file_query(), Some(""));
            assert!(!app.sending());
        }
        press(&mut rpc, &mut app, "escape", false);
        assert!(app.note.is_none());
        refresh_completion(&mut app);
        assert_eq!(app.pending_file_query(), None);
        app.complete_files("", ["late".into()]);
        assert!(app.completion.is_none());
        assert_eq!(app.draft.text(), "read @");
        paste_text(&mut app, "absent".into());
        app.complete_files("absent", []);
        assert_eq!(app.pending_file_query(), None);
        assert!(app.completion.is_none());
        press(&mut rpc, &mut app, "enter", false);
        assert_eq!(next_command(&rpc)?["message"], "read @absent");
        Ok(())
    }

    #[test]
    fn file_requests_follow_restored_drafts_but_not_overlays() -> Result<(), String> {
        let mut rpc = echo_rpc()?;
        let mut app = App::new(".".into());
        app.defer_file_search();
        paste_text(&mut app, "@src".into());
        let saved = app.suspend_draft();
        assert_eq!(app.pending_file_query(), None);
        paste_text(&mut app, "@other".into());
        app.restore_draft(saved);
        assert_eq!(app.pending_file_query(), Some("src"));
        press(&mut rpc, &mut app, "a", true);
        assert_eq!(app.pending_file_query(), None);
        press(&mut rpc, &mut app, "e", true);
        assert_eq!(app.pending_file_query(), Some("src"));
        press(&mut rpc, &mut app, "g", true);
        assert_eq!(app.pending_file_query(), None);
        press(&mut rpc, &mut app, "escape", false);
        app.complete_files("src", ["stale".into()]);
        assert!(app.completion.is_none());
        Ok(())
    }

    #[test]
    fn embedded_at_signs_never_load_workspace_files() {
        for text in ["name@domain", "@name@domain", "see @old done", "x@y /mo"] {
            let mut app = App::new(".".into());
            paste_text(&mut app, text.into());
            assert!(matches!(&app.files, FileSearch::Local(files) if files.get().is_none()));
            app.defer_file_search();
            refresh_completion(&mut app);
            assert_eq!(app.pending_file_query(), None);
        }
    }

    #[test]
    fn model_search_tracks_provider_selection_and_effort_across_refreshes() -> Result<(), String> {
        let mut rpc = echo_rpc()?;
        let mut app = App::new(".".into());
        app.draft.insert("keep this draft");
        handle_key(
            &mut rpc,
            &mut app,
            &Key {
                name: "p",
                meta: true,
                ..Key::default()
            },
        );
        paste_text(&mut app, "aStRa codex".into());
        let stale = next_command(&rpc)?;
        request_models(&mut rpc, &mut app);
        let current = next_command(&rpc)?;
        let models = json!({"models": [
            {"provider":"other", "id":"astra"},
            {"provider":"openai-codex", "id":"gpt-6-astra", "reasoning":true},
            {"provider":"openai-codex", "id":"gpt-6.3-astra", "reasoning":true}
        ]});
        reply(&mut rpc, &mut app, &current, true, models)?;
        reply(&mut rpc, &mut app, &stale, false, Value::Null)?;
        assert_eq!(app.visible_models(), [1, 2]);
        set_picker_level(&mut app, "high");
        app.move_picker_selection(isize::MAX);
        app.move_picker_selection(isize::MIN);
        paste_text(&mut app, " 6.3".into());
        assert_eq!(app.visible_models(), [2]);
        handle_msg(
            &mut rpc,
            &mut app,
            Msg::PickerActivate("other/astra".into()),
        );
        assert!(
            matches!(&app.overlay, Some(Overlay::Model(picker)) if picker.pending_level.is_none())
        );
        handle_msg(&mut rpc, &mut app, Msg::ConfirmModel);
        let change = next_command(&rpc)?;
        assert_eq!(change["provider"], "openai-codex");
        assert_eq!(change["modelId"], "gpt-6.3-astra");
        assert_eq!(app.draft.text(), "keep this draft");
        Ok(())
    }

    #[test]
    fn catalog_failure_cannot_activate_a_stale_row_and_retry_keeps_the_query() -> Result<(), String>
    {
        let mut rpc = echo_rpc()?;
        let mut app = App::new(".".into());
        submit_text(&mut rpc, &mut app, "/model astr".into());
        let first = next_command(&rpc)?;
        reply(
            &mut rpc,
            &mut app,
            &first,
            true,
            json!({"models":[{"provider":"a","id":"astra"}]}),
        )?;
        for (ok, data, message) in [
            (false, Value::Null, "denied"),
            (
                true,
                json!({"models":[{"id":"incomplete"}]}),
                "Invalid model catalog",
            ),
            (true, json!({"models":[]}), "eukhe login"),
        ] {
            request_models(&mut rpc, &mut app);
            let request = next_command(&rpc)?;
            reply(&mut rpc, &mut app, &request, ok, data)?;
            handle_msg(&mut rpc, &mut app, Msg::ConfirmModel);
            assert!(matches!(&app.overlay, Some(Overlay::Model(picker))
                if picker.selected.is_none() && picker.status.message().is_some_and(|s| s.contains(message))));
        }
        handle_msg(&mut rpc, &mut app, Msg::RetryModels);
        let retry = next_command(&rpc)?;
        reply(
            &mut rpc,
            &mut app,
            &retry,
            true,
            json!({"models":[
                {"provider":"a","id":"other"}, {"provider":"b","id":"astra"}
            ]}),
        )?;
        assert_eq!(app.visible_models(), [1]);
        Ok(())
    }

    #[test]
    fn picker_switch_serializes_model_level_and_prompt() -> Result<(), String> {
        for (accepted, explicit, level_accepted) in [
            (false, true, false),
            (true, false, false),
            (true, true, false),
            (true, true, true),
        ] {
            let mut app = App::new(".".into());
            let mut rpc = echo_rpc()?;
            let model = json!({"provider":"new", "id":"shared", "name":"New", "reasoning":true});
            apply_response(
                &mut app,
                "get_available_models",
                true,
                &json!({"models":[model]}),
                None,
                0,
            );
            app.provider = "old".into();
            app.model_id = "shared".into();
            app.thinking = "low".into();
            let mut picker = ModelPickerState::new(Some("new/shared".into()), "");
            picker.pending_level = explicit.then(|| "high".into());
            app.overlay = Some(Overlay::Model(picker));
            pick_model_by_selector(&mut rpc, &mut app, "new/shared");
            let requested = next_command(&rpc)?;
            assert_eq!(requested["type"], "set_model");
            assert_eq!(requested["provider"], "new");
            pick_model_by_selector(&mut rpc, &mut app, "new/shared");
            cycle_thinking(&mut rpc, &mut app);
            app.draft.insert("draft");
            submit(&mut rpc, &mut app);
            assert_eq!(app.draft.text(), "draft");
            reply(
                &mut rpc,
                &mut app,
                &json!({"type":"set_model", "id":"stale"}),
                true,
                model.clone(),
            )?;
            assert_eq!(
                (app.provider.as_str(), app.thinking.as_str()),
                ("old", "low")
            );
            reply(&mut rpc, &mut app, &requested, accepted, model)?;
            if accepted && explicit {
                let level = next_command(&rpc)?;
                assert_eq!(level["type"], "set_thinking_level");
                assert_eq!(level["level"], "high");
                assert_eq!(app.provider, "new");
                submit(&mut rpc, &mut app);
                reply(&mut rpc, &mut app, &level, level_accepted, Value::Null)?;
            } else if !accepted {
                assert_eq!(app.provider, "old");
                assert_eq!(app.note.as_deref(), Some("denied"));
            }
            let refresh = next_command(&rpc)?;
            assert_eq!(refresh["type"], "get_state");
            let level = if level_accepted { "high" } else { "low" };
            reply(
                &mut rpc,
                &mut app,
                &refresh,
                true,
                json!({"thinkingLevel":level}),
            )?;
            assert_eq!(app.thinking, level);
            assert_eq!(
                app.note.as_deref(),
                (!accepted || explicit && !level_accepted).then_some("denied")
            );
            submit(&mut rpc, &mut app);
            assert_eq!(next_command(&rpc)?["message"], "draft");
        }
        Ok(())
    }

    #[test]
    fn picker_write_failure_preserves_active_model_and_error() -> Result<(), String> {
        let mut rpc = Rpc::spawn(std::process::Command::new("true"), || {})?;
        assert!(rpc
            .events()
            .recv_timeout(std::time::Duration::from_secs(2))
            .map_err(|error| error.to_string())?
            .is_err());
        let mut app = App::new(".".into());
        app.provider = "old".into();
        apply_response(
            &mut app,
            "get_available_models",
            true,
            &json!({"models":[{"provider":"other", "id":"model"}]}),
            None,
            0,
        );
        pick_model_by_selector(&mut rpc, &mut app, "other/model");
        assert_eq!(app.provider, "old");
        assert!(rpc.picker.is_none());
        assert!(app
            .note
            .as_deref()
            .is_some_and(|s| s.contains("rpc write failed")));
        Ok(())
    }

    fn image() -> Image {
        Image {
            bytes: vec![0xfb, 0xff],
            mime: "image/png",
            width: 7,
            height: 3,
        }
    }

    fn chip(text: &str) -> Attachment {
        Attachment::TextChip { text: text.into() }
    }

    #[test]
    fn rapid_questions_keep_their_attachments_across_ack_and_start() -> Result<(), String> {
        for ack_first in [false, true] {
            let mut rpc = echo_rpc()?;
            let mut app = App::new(".".into());
            submit_text(&mut rpc, &mut app, "check focus".into());
            let first = next_command(&rpc)?;
            if ack_first {
                reply(&mut rpc, &mut app, &first, true, Value::Null)?;
            }
            app.draft.insert("why?");
            attach_images(&mut app, vec![image()])?;
            press(&mut rpc, &mut app, "enter", false);
            app.draft.insert("not sent");
            if !ack_first {
                reply(&mut rpc, &mut app, &first, true, Value::Null)?;
            }
            let second = next_command(&rpc)?;
            assert_eq!(second["type"], "prompt");
            assert_eq!(second["message"], "why?\n[Image #1, 7x3]");
            assert_eq!(second["images"][0]["data"], "+/8=");
            assert_eq!(second["streamingBehavior"], "steer");
            apply_frame(&mut rpc, &mut app, Frame::AgentStart, 10);
            reply(&mut rpc, &mut app, &second, true, Value::Null)?;
            assert_eq!(app.history, ["check focus", "why?"]);
            assert_eq!(app.draft.text(), "not sent");
            assert!(!app.sending());
            assert!(app.streaming);
        }
        Ok(())
    }

    #[test]
    fn rejection_restores_all_unsent_questions_before_typeahead() -> Result<(), String> {
        let mut rpc = echo_rpc()?;
        let mut app = App::new(".".into());
        for text in ["first", "second", "third"] {
            app.draft.insert(text);
            app.attachments.push(chip(text));
            submit(&mut rpc, &mut app);
        }
        let first = next_command(&rpc)?;
        app.draft.insert("editing");
        app.attachments.push(chip("last"));
        reply(&mut rpc, &mut app, &first, false, Value::Null)?;
        assert_eq!(app.draft.text(), "first\n\nsecond\n\nthird\n\nediting");
        assert_eq!(
            app.attachments,
            [chip("first"), chip("second"), chip("third"), chip("last")]
        );
        assert!(!app.sending());
        submit(&mut rpc, &mut app);
        assert_eq!(
            next_command(&rpc)?["message"],
            "first\n\nsecond\n\nthird\n\nediting\nfirst\nsecond\nthird\nlast"
        );
        Ok(())
    }

    #[test]
    fn explicit_stop_returns_waiting_input_instead_of_starting_new_work() -> Result<(), String> {
        let mut rpc = echo_rpc()?;
        let mut app = App::new(".".into());
        submit_text(&mut rpc, &mut app, "check crop".into());
        let first = next_command(&rpc)?;
        submit_text(&mut rpc, &mut app, "compare".into());
        press(&mut rpc, &mut app, "escape", false);
        assert_eq!(next_command(&rpc)?["type"], "abort");
        reply(&mut rpc, &mut app, &first, true, Value::Null)?;
        assert_eq!(app.draft.text(), "compare");
        assert_eq!(app.history, ["check crop"]);
        assert!(!app.sending());
        Ok(())
    }

    #[test]
    fn rejected_prompt_retries_before_typeahead_in_attachment_order() -> Result<(), String> {
        let mut rpc = echo_rpc()?;
        let mut app = App::new(".".into());
        app.history.push("earlier".into());
        app.draft.insert("compare");
        app.draft.move_to_edge(true);
        attach_images(&mut app, vec![image()])?;
        app.attachments.push(chip("with\n"));
        submit(&mut rpc, &mut app);
        let first = next_command(&rpc)?;
        assert_eq!(first["message"], "compare\n[Image #1, 7x3]\nwith\n");
        app.draft.insert("contrast");
        navigate_history(&mut app, true);
        attach_images(
            &mut app,
            vec![Image {
                bytes: vec![0, 1, 2, 3],
                mime: "image/jpeg",
                width: 8,
                height: 5,
            }],
        )?;
        app.attachments.push(chip("and explain"));
        let wrong = json!({"type":"prompt", "id":"unrelated"});
        reply(&mut rpc, &mut app, &wrong, true, Value::Null)?;
        assert!(app.sending());
        assert_eq!(app.draft.text(), "contrast");
        reply(&mut rpc, &mut app, &first, false, Value::Null)?;
        assert_eq!(app.note.as_deref(), Some("denied"));
        assert_eq!(app.draft.text(), "compare\n\ncontrast");
        assert_eq!(app.history, ["earlier"]);

        submit(&mut rpc, &mut app);
        let retry = next_command(&rpc)?;
        assert_eq!(
            retry["message"],
            "compare\n\ncontrast\n[Image #1, 7x3]\nwith\n[Image #2, 8x5]\nand explain"
        );
        assert_eq!(
            retry["images"],
            json!([
                {"type":"image", "mimeType":"image/png", "data":"+/8="},
                {"type":"image", "mimeType":"image/jpeg", "data":"AAECAw=="}
            ])
        );
        app.draft.insert("next");
        app.attachments.push(chip("keep"));
        navigate_history(&mut app, true);
        reply(&mut rpc, &mut app, &first, false, Value::Null)?;
        assert!(app.sending());
        reply(&mut rpc, &mut app, &retry, true, Value::Null)?;
        assert!(!app.sending());
        assert_eq!(app.history, ["earlier", "compare\n\ncontrast"]);
        assert_eq!(app.draft.text(), "next");
        assert_eq!(app.attachments, [chip("keep")]);
        Ok(())
    }

    #[test]
    fn pending_paste_stays_in_its_original_editor() -> Result<(), String> {
        let mut rpc = echo_rpc()?;
        let mut app = App::new(".".into());
        app.pasting = true;
        for name in ["p", "g", "t", "d"] {
            handle_key(
                &mut rpc,
                &mut app,
                &Key {
                    name,
                    ctrl: true,
                    ..Key::default()
                },
            );
            assert!(!app.quit && app.overlay.is_none());
        }
        handle_msg(&mut rpc, &mut app, Msg::OpenModel);
        assert!(app.overlay.is_none());
        attach_images(&mut app, vec![image()])?;
        app.pasting = false;
        handle_msg(&mut rpc, &mut app, Msg::OpenModel);
        app.pasting = true;
        handle_msg(&mut rpc, &mut app, Msg::CloseOverlay);
        paste_text(&mut app, "astra".into());
        assert!(matches!(&app.overlay, Some(Overlay::Model(picker)) if picker.query == "astra"));
        assert!(app.draft.is_empty());
        assert!(matches!(
            app.attachments.as_slice(),
            [Attachment::Image { .. }]
        ));
        Ok(())
    }

    #[test]
    fn slash_in_pasted_content_cannot_consume_the_image_as_a_command() -> Result<(), String> {
        let mut rpc = echo_rpc()?;
        let mut app = App::new(".".into());
        let text = "/remind example\n".repeat(12);
        paste_text(&mut app, text.clone());
        attach_images(&mut app, vec![image()])?;
        submit(&mut rpc, &mut app);
        let prompt = next_command(&rpc)?;
        let message = prompt["message"].as_str().ok_or("missing prompt")?;
        assert!(!message.trim_start().starts_with('/'));
        assert!(message.ends_with(&format!("{text}[Image #1, 7x3]")));
        assert_eq!(prompt["images"][0]["data"], "+/8=");
        Ok(())
    }

    #[test]
    fn local_and_forwarded_slashes_leave_an_image_for_steering() -> Result<(), String> {
        let mut rpc = echo_rpc()?;
        let mut app = App::new(".".into());
        attach_images(&mut app, vec![image()])?;
        app.draft.insert("/clear");
        submit(&mut rpc, &mut app);
        app.draft.insert("/review changes");
        submit(&mut rpc, &mut app);
        let slash = next_command(&rpc)?;
        assert_eq!(slash["message"], "/review changes");
        assert!(slash.get("images").is_none());
        reply(&mut rpc, &mut app, &slash, true, Value::Null)?;
        apply_frame(&mut rpc, &mut app, Frame::AgentStart, 10);
        submit(&mut rpc, &mut app);
        let steer = next_command(&rpc)?;
        assert_eq!(steer["type"], "prompt");
        assert_eq!(steer["streamingBehavior"], "steer");
        assert_eq!(steer["message"], "[Image #1, 7x3]");
        assert_eq!(steer["images"][0]["data"], "+/8=");
        reply(&mut rpc, &mut app, &steer, true, Value::Null)?;
        assert_eq!(app.history, ["/clear", "/review changes"]);
        assert!(app.attachments.is_empty());
        Ok(())
    }

    #[test]
    fn message_end_settles_only_the_reply_until_agent_end() -> Result<(), String> {
        let mut rpc = echo_rpc()?;
        let mut app = App::new(".".into());
        apply_frame(&mut rpc, &mut app, Frame::AgentStart, 10);
        for (at, frame) in [
            (
                20,
                json!({"type":"message_start", "message":{"role":"assistant", "content":"checking"}}),
            ),
            (
                30,
                json!({"type":"message_end", "message":{"role":"assistant", "stopReason":"toolUse", "content":[
                    {"type":"text", "text":"running"},
                    {"type":"toolCall", "id":"a", "name":"bash"},
                    {"type":"toolCall", "id":"b", "name":"read"}
                ]}}),
            ),
        ] {
            apply_frame(
                &mut rpc,
                &mut app,
                decode(&frame).ok_or("invalid message")?,
                at,
            );
        }
        assert!(app.streaming);
        let [Entry::Assistant {
            blocks,
            streaming: false,
            settled_at_ms: Some(30),
            ..
        }, Entry::Tool(a), Entry::Tool(b)] = app.entries.as_slice()
        else {
            return Err(format!("{:?}", app.entries));
        };
        assert_eq!(blocks, &[Block::Text("running".into())]);
        assert_eq!((a.phase, b.phase), (ToolPhase::Pending, ToolPhase::Pending));
        for (at, frame) in [
            (
                40,
                json!({"type":"tool_execution_start", "toolCallId":"a", "toolName":"bash"}),
            ),
            (
                50,
                json!({"type":"tool_execution_update", "toolCallId":"a", "partialResult":"working"}),
            ),
            (
                60,
                json!({"type":"tool_execution_end", "toolCallId":"a", "isError":true, "result":{
                    "content":[{"type":"text","text":"failed"}], "details":{"command":"ls", "exitCode":2}
                }}),
            ),
        ] {
            apply_frame(
                &mut rpc,
                &mut app,
                decode(&frame).ok_or("invalid tool event")?,
                at,
            );
        }
        assert!(app.streaming);
        apply_frame(&mut rpc, &mut app, Frame::AgentEnd, 70);
        assert!(!app.streaming);
        let [Entry::Assistant {
            settled_at_ms: Some(30),
            ..
        }, Entry::Tool(a), Entry::Tool(b)] = app.entries.as_slice()
        else {
            return Err(format!("{:?}", app.entries));
        };
        assert_eq!(
            (a.phase, b.phase),
            (ToolPhase::Errored, ToolPhase::Cancelled)
        );
        assert_eq!(
            (a.started_at_ms, a.ended_at_ms, b.ended_at_ms),
            (Some(40), Some(60), Some(70))
        );
        assert_eq!(a.output, "failed");
        assert!(
            matches!(&a.details, crate::protocol::ToolDetails::Bash(details)
            if details.command == "ls" && details.exit_code == Some(2))
        );
        Ok(())
    }

    const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+johsAAAAASUVORK5CYII=";

    #[test]
    fn streaming_images_are_snapshots_not_deltas() -> Result<(), String> {
        let mut rpc = echo_rpc()?;
        let mut app = App::new(".".into());
        let image = json!({"type":"image", "mimeType":"image/png", "data":PNG});
        let assistant = json!({"role":"assistant", "content":[
            {"type":"text","text":"before"}, image, {"type":"text","text":"after"}
        ]});
        for kind in [
            "message_start",
            "message_update",
            "message_update",
            "message_end",
            "message_end",
        ] {
            let frame = json!({"type":kind, "message":assistant});
            apply_frame(
                &mut rpc,
                &mut app,
                decode(&frame).ok_or("invalid assistant")?,
                1,
            );
            assert_eq!(app.reply_images().count(), 1);
        }
        let [Entry::Assistant { blocks, .. }] = app.entries.as_slice() else {
            return Err("expected one assistant reply".into());
        };
        assert!(
            matches!(blocks.as_slice(), [Block::Text(before), Block::Image(_), Block::Text(after)] if before == "before" && after == "after")
        );
        let result = json!({"content":[image]});
        let mut previous = None;
        for frame in [
            json!({"type":"tool_execution_start", "toolCallId":"a", "toolName":"read"}),
            json!({"type":"tool_execution_update", "toolCallId":"a", "partialResult":result}),
            json!({"type":"tool_execution_update", "toolCallId":"a", "partialResult":result}),
            json!({"type":"tool_execution_end", "toolCallId":"a", "result":result}),
            json!({"type":"message_end", "message":{"role":"toolResult","toolCallId":"a","content":[image]}}),
        ] {
            apply_frame(&mut rpc, &mut app, decode(&frame).ok_or("invalid tool")?, 2);
            if frame["type"] != "tool_execution_start" {
                assert_eq!(app.reply_images().count(), 2);
                let last = app.reply_images().next_back().ok_or("missing read image")?;
                if let Some(old) = previous.replace(last.clone()) {
                    assert!(std::sync::Arc::ptr_eq(&old, last));
                }
            }
        }
        assert!(
            matches!(app.entries.last(), Some(Entry::Tool(tool)) if tool.phase == ToolPhase::Done && tool.output.is_empty())
        );
        Ok(())
    }

    #[test]
    fn restored_replies_skip_invalid_payloads_and_preserve_order() {
        let mut app = App::new(".".into());
        let png = json!({"type":"image","mimeType":"image/png","data":PNG});
        let gif = json!({"type":"image","mimeType":"image/gif","data":"R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAICRAEAOw=="});
        let history = json!({"messages":[
            {"role":"user","content":[png]},
            {"role":"assistant","content":[
                {"type":"image","data":"file:///tmp/s.png","mimeType":"image/png"},
                {"type":"image","data":false,"mimeType":"image/png"},
                {"type":"image","data":PNG,"mimeType":"image/jpeg"},
                {"type":"image","data":PNG},
                png, {"type":"text","text":"https://example.org/image.png"}
            ]},
            {"role":"toolResult","toolCallId":"a","toolName":"python","content":[
                {"type":"image","data":"AA==","mimeType":"image/png"},
                {"type":"text","text":"caption"}, gif
            ]}
        ]});
        for _ in 0..2 {
            apply_response(&mut app, "get_messages", true, &history, None, 0);
            assert_eq!(
                app.reply_images()
                    .map(|image| image.mime)
                    .collect::<Vec<_>>(),
                ["image/png", "image/gif"]
            );
            assert!(
                matches!(app.entries.last(), Some(Entry::Tool(tool)) if tool.output == "[Image unavailable]\ncaption")
            );
        }
        app.clear_transcript();
        assert!(app.reply_images().next().is_none());
    }

    #[test]
    fn image_retention_keeps_recent_results_across_a_partial_batch() {
        let mut app = App::new(".".into());
        let png = json!({"type":"image","mimeType":"image/png","data":PNG});
        let history = json!({"messages":[
            {"role":"assistant","content":[png]},
            {"role":"toolResult","toolName":"read","toolCallId":"a","content":[png, png]},
            {"role":"toolResult","toolName":"python","toolCallId":"b","content":vec![png;127]}
        ]});
        apply_response(&mut app, "get_messages", true, &history, None, 0);
        assert_eq!(app.reply_images().count(), 128);
        assert!(
            matches!(app.entries.as_slice(), [Entry::Assistant { blocks, .. }, Entry::Tool(a), Entry::Tool(b)]
            if matches!(blocks.as_slice(), [Block::Text(_)]) && a.images.len() == 1 && b.images.len() == 127)
        );
    }

    #[test]
    fn restored_parallel_shell_calls_keep_their_own_exit_and_output() -> Result<(), String> {
        let history: MessagesData = decode(&json!({"messages":[
            {"role":"assistant","content":[
                {"type":"toolCall","id":"a","name":"bash","arguments":{"script":"echo a"}},
                {"type":"toolCall","id":"b","name":"bash","arguments":{"script":"false"}}
            ]},
            {"role":"toolResult","toolCallId":"b","isError":false,
             "content":"$ false\n[step 0 exited 1]\n",
             "details":{"version":"bash@1","end":{"kind":"finished","status":1}}},
            {"role":"toolResult","toolCallId":"a","content":"$ echo a\n$ echo a\n",
             "details":{"version":"bash@1","end":{"kind":"exited","status":0}}}
        ]}))
        .ok_or("invalid history")?;
        let entries = history_entries(history.messages);
        let [_, Entry::Tool(b), Entry::Tool(a)] = entries.as_slice() else {
            return Err(format!("{entries:?}"));
        };
        assert_eq!((b.command(), b.phase), (Some("false"), ToolPhase::Errored));
        assert_eq!(b.display_output(), "[step 0 exited 1]\n");
        assert_eq!((a.command(), a.phase), (Some("echo a"), ToolPhase::Done));
        assert_eq!(a.display_output(), "$ echo a\n");
        Ok(())
    }

    #[test]
    fn only_a_matching_final_abort_diagnostic_cancels_a_failed_tool() -> Result<(), String> {
        let marker = "<harness>\n[error] Tool bash was aborted\n</harness>";
        let history: MessagesData = decode(&json!({"messages":[
            {"role":"toolResult","toolName":"bash","isError":true,
             "content":[{"type":"text","text":"partial output"},{"type":"text","text":marker}]},
            {"role":"toolResult","toolName":"bash","isError":false,"content":marker},
            {"role":"toolResult","toolName":"read","isError":true,"content":marker},
            {"role":"toolResult","toolName":"bash","isError":true,
             "content":[{"type":"text","text":marker},{"type":"text","text":"execution failed"}]}
        ]}))
        .ok_or("invalid history")?;
        let entries = history_entries(history.messages);
        let [Entry::Tool(a), Entry::Tool(b), Entry::Tool(c), Entry::Tool(d)] = entries.as_slice()
        else {
            return Err(format!("{entries:?}"));
        };
        assert_eq!(
            [a.phase, b.phase, c.phase, d.phase],
            [
                ToolPhase::Cancelled,
                ToolPhase::Done,
                ToolPhase::Errored,
                ToolPhase::Errored
            ]
        );
        assert!(a.display_output().starts_with("partial output"));
        Ok(())
    }

    #[test]
    fn new_session_blocks_sends_until_its_own_history_arrives() -> Result<(), String> {
        let mut rpc = echo_rpc()?;
        let mut app = App::new(".".into());
        app.draft.insert("/new");
        submit(&mut rpc, &mut app);
        let new = next_command(&rpc)?;
        app.draft.insert("next");
        submit(&mut rpc, &mut app);
        assert_eq!(app.draft.text(), "next");
        reply(&mut rpc, &mut app, &new, true, Value::Null)?;
        let history = next_command(&rpc)?;
        let stale = json!({"type":"get_messages", "id":"old"});
        let old = json!({"messages":[{"role":"user","content":"previous session"}]});
        reply(&mut rpc, &mut app, &stale, true, old.clone())?;
        submit(&mut rpc, &mut app);
        assert!(!app.sending());
        assert_eq!(app.draft.text(), "next");
        assert!(app.entries.is_empty());

        let partial = json!({"messages":[
            {"role":"user", "content":[{"type":"image"}]},
            {"role":"assistant", "content":"unfinished", "stopReason":"aborted"}
        ]});
        reply(&mut rpc, &mut app, &history, true, partial)?;
        reply(&mut rpc, &mut app, &history, true, old)?;
        assert!(matches!(app.entries.as_slice(),
            [Entry::User(user), Entry::Assistant { blocks, aborted: true, streaming: false, .. }]
            if user == "[Image #1]" && blocks == &[Block::Text("unfinished".into())]));
        submit(&mut rpc, &mut app);
        assert!(app.sending());
        assert!(app.draft.is_empty());
        Ok(())
    }
}
