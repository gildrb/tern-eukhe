use std::borrow::Cow;
use std::fmt::Write as _;
use std::sync::Arc;

use crate::media::{Image, MAX_PREVIEW_BYTES};
use crate::model::Attachment;
use base64::{display::Base64Display, engine::general_purpose::STANDARD, Engine};
use std::collections::BTreeMap;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum Frame {
    Response {
        id: Option<String>,
        command: String,
        success: bool,
        #[serde(default)]
        data: Value,
        #[serde(default)]
        error: Option<String>,
    },
    AgentStart,
    AgentEnd,
    MessageStart {
        message: AgentMessage,
    },
    MessageUpdate {
        message: AgentMessage,
        #[serde(default)]
        output_tokens: Option<u64>,
    },
    MessageEnd {
        message: AgentMessage,
    },
    ToolExecutionStart {
        tool_call_id: String,
        tool_name: String,
        #[serde(default)]
        args: Value,
    },
    ToolExecutionUpdate {
        tool_call_id: String,
        #[serde(default)]
        partial_result: Value,
    },
    ToolExecutionEnd {
        tool_call_id: String,
        #[serde(default)]
        tool_name: Option<String>,
        #[serde(default)]
        result: Value,
        #[serde(default)]
        is_error: bool,
    },
    TurnEnd {
        #[serde(default)]
        error: Option<String>,
    },
    SessionInfoChanged {
        #[serde(default)]
        name: Option<String>,
    },
    ThinkingLevelChanged {
        level: String,
    },
    CompactionStart,
    CompactionEnd,
    AutoRetryStart {
        #[serde(default)]
        error_message: Option<String>,
    },
    AutoRetryEnd,
    #[serde(other)]
    Other,
}

impl Frame {
    pub fn parse(line: &str) -> Option<Self> {
        serde_json::from_str(line).ok()
    }
}

pub fn decode<T: DeserializeOwned>(data: &Value) -> Option<T> {
    T::deserialize(data).ok()
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentMessage {
    pub role: String,
    #[serde(default, deserialize_with = "message_content")]
    pub content: Vec<ContentBlock>,
    #[serde(default)]
    pub error_message: Option<String>,
    #[serde(default)]
    pub stop_reason: Option<String>,
    #[serde(default)]
    pub tool_call_id: Option<String>,
    #[serde(default)]
    pub tool_name: Option<String>,
    #[serde(default)]
    pub is_error: Option<bool>,
    #[serde(default)]
    pub details: Option<Value>,
}

impl AgentMessage {
    pub fn blocks(&self) -> &[ContentBlock] {
        &self.content
    }

    pub fn text(&self) -> String {
        let mut text = self
            .blocks()
            .iter()
            .filter_map(ContentBlock::text)
            .collect::<Vec<_>>()
            .join("\n");
        let images = self
            .blocks()
            .iter()
            .filter(|block| matches!(block, ContentBlock::Image(_)))
            .count();
        for index in 1..=images {
            let marker = format!("[Image #{index}");
            if !text
                .match_indices(&marker)
                .any(|(offset, _)| text[offset + marker.len()..].starts_with([',', ']']))
            {
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(&marker);
                text.push(']');
            }
        }
        text
    }

    pub fn aborted(&self) -> bool {
        self.stop_reason.as_deref() == Some("aborted")
    }
}

fn message_content<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<ContentBlock>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Content {
        Text(String),
        Blocks(Vec<ContentBlock>),
    }
    Option::<Content>::deserialize(deserializer).map(|content| match content {
        Some(Content::Text(text)) => vec![ContentBlock::Text { text }],
        Some(Content::Blocks(blocks)) => blocks,
        None => Vec::new(),
    })
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ContentBlock {
    Text {
        text: String,
    },
    Thinking {
        thinking: String,
    },
    Reasoning {
        #[serde(default)]
        text: String,
    },
    Image(#[serde(deserialize_with = "decode_image")] Option<Arc<Image>>),
    ToolCall {
        #[serde(default)]
        id: String,
        #[serde(default)]
        name: String,
        #[serde(default)]
        arguments: Value,
    },
    #[serde(other)]
    Other,
}

fn decode_image<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Arc<Image>>, D::Error> {
    #[derive(Deserialize)]
    struct Payload {
        #[serde(default)]
        data: Value,
        #[serde(default, rename = "mimeType")]
        mime: Value,
    }
    let payload = Payload::deserialize(deserializer)?;
    let (Some(data), Some(mime)) = (payload.data.as_str(), payload.mime.as_str()) else {
        return Ok(None);
    };
    if data.len() > MAX_PREVIEW_BYTES.div_ceil(3) * 4
        || !matches!(
            mime,
            "image/png" | "image/jpeg" | "image/gif" | "image/webp"
        )
    {
        return Ok(None);
    }
    Ok(STANDARD
        .decode(data)
        .ok()
        .filter(|bytes| bytes.len() <= MAX_PREVIEW_BYTES)
        .and_then(|bytes| Image::from_bytes(bytes).ok())
        .filter(|image| image.mime == mime)
        .map(Arc::new))
}

pub(crate) const IMAGE_UNAVAILABLE: &str = "[Image unavailable]";

impl ContentBlock {
    pub fn text(&self) -> Option<&str> {
        match self {
            ContentBlock::Text { text } | ContentBlock::Reasoning { text } => Some(text),
            ContentBlock::Thinking { thinking } => Some(thinking),
            ContentBlock::ToolCall { .. } => None,
            ContentBlock::Image(_) => None,
            ContentBlock::Other => None,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ToolOutput {
    #[serde(default, deserialize_with = "message_content")]
    pub content: Vec<ContentBlock>,
    #[serde(default)]
    pub details: Option<Value>,
}

impl ToolOutput {
    pub fn text(&self) -> String {
        self.content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Image(None) => Some(IMAGE_UNAVAILABLE),
                _ => block.text(),
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn decoded_details(&self, tool_name: &str) -> ToolDetails {
        decode_tool_details(tool_name, self.details.as_ref().unwrap_or(&Value::Null))
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BashDetails {
    pub command: String,
    #[serde(default)]
    pub output: String,
    #[serde(default)]
    pub exit_code: Option<i64>,
    #[serde(default)]
    pub cancelled: bool,
    #[serde(default)]
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffFile {
    pub path: String,
    pub diff: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PythonDetails {
    pub status: String,
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default)]
    pub stdout: String,
    #[serde(default)]
    pub stderr: String,
    #[serde(default)]
    pub kernel_restarted: bool,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobDetails {
    pub job_id: String,
    #[serde(default)]
    pub schedule: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub run_count: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ToolDetails {
    Bash(BashDetails),
    Diff { files: Vec<DiffFile> },
    Python(PythonDetails),
    Job(JobDetails),
    Other(Value),
}

impl Default for ToolDetails {
    fn default() -> Self {
        ToolDetails::Other(Value::Null)
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum DiffWire {
    Files { files: Vec<DiffFile> },
    Single { diff: String },
}

fn decode_diff(details: &Value) -> Option<ToolDetails> {
    match serde_json::from_value::<DiffWire>(details.clone()).ok()? {
        DiffWire::Files { files } => Some(ToolDetails::Diff { files }),
        DiffWire::Single { diff } => Some(ToolDetails::Diff {
            files: vec![DiffFile {
                path: String::new(),
                diff,
            }],
        }),
    }
}

fn bash_details(details: &Value) -> Option<ToolDetails> {
    if details.get("version").and_then(Value::as_str) != Some("bash@1") {
        return decode::<BashDetails>(details).map(ToolDetails::Bash);
    }
    let end = details.get("end")?;
    let exit_code = match end.get("kind")?.as_str()? {
        "finished" | "exited" => Some(end.get("status")?.as_i64()?),
        "refused" | "rejected" | "unclaimed" => None,
        _ => return None,
    };
    Some(ToolDetails::Bash(BashDetails {
        command: String::new(),
        output: String::new(),
        exit_code,
        cancelled: false,
        truncated: false,
    }))
}

pub fn decode_tool_details(tool_name: &str, details: &Value) -> ToolDetails {
    let hinted = match tool_name {
        "bash" | "exec" => bash_details(details),
        "edit" | "apply_patch" | "multi_edit" | "write" => decode_diff(details),
        "python" | "ipython" => decode::<PythonDetails>(details).map(ToolDetails::Python),
        _ => None,
    };
    hinted
        .or_else(|| decode::<BashDetails>(details).map(ToolDetails::Bash))
        .or_else(|| decode_diff(details))
        .or_else(|| decode::<JobDetails>(details).map(ToolDetails::Job))
        .or_else(|| decode::<PythonDetails>(details).map(ToolDetails::Python))
        .unwrap_or_else(|| ToolDetails::Other(details.clone()))
}

#[derive(Serialize)]
#[serde(tag = "type", rename = "image")]
struct PromptImage<'a> {
    #[serde(serialize_with = "base64_data")]
    data: &'a [u8],
    #[serde(rename = "mimeType")]
    mime: &'static str,
}

fn base64_data<S: serde::Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_str(&Base64Display::new(bytes, &STANDARD))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum StreamingBehavior {
    Steer,
    FollowUp,
}

#[derive(Serialize)]
pub(crate) struct PromptCommand<'a> {
    message: Cow<'a, str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    images: Vec<PromptImage<'a>>,
    #[serde(rename = "streamingBehavior", skip_serializing_if = "Option::is_none")]
    streaming_behavior: Option<StreamingBehavior>,
}

impl<'a> PromptCommand<'a> {
    pub fn new(text: &'a str, attachments: &'a [Attachment], streaming: bool) -> Self {
        let mut message = Cow::Borrowed(text);
        let mut images = Vec::new();
        for attachment in attachments {
            if !message.is_empty() && !message.ends_with('\n') {
                message.to_mut().push('\n');
            }
            match attachment {
                Attachment::TextChip { text } => message.to_mut().push_str(text),
                Attachment::Image { image, .. } => {
                    images.push(PromptImage {
                        data: &image.bytes,
                        mime: image.mime,
                    });
                    let _ = write!(
                        message.to_mut(),
                        "[Image #{}, {}x{}]",
                        images.len(),
                        image.width,
                        image.height
                    );
                }
            }
        }
        if !attachments.is_empty() && message.trim_start().starts_with('/') {
            message.to_mut().insert_str(0, "[Pasted text]\n");
        }
        Self {
            message,
            images,
            streaming_behavior: streaming.then_some(StreamingBehavior::Steer),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCost {
    #[serde(default)]
    pub input: f64,
    #[serde(default)]
    pub output: f64,
    #[serde(default)]
    pub cache_read: f64,
    #[serde(default)]
    pub cache_write: f64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelInfo {
    pub provider: String,
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub cost: ModelCost,
    #[serde(default)]
    pub context_window: u64,
    #[serde(default)]
    pub max_tokens: u64,
    #[serde(default)]
    pub reasoning: bool,
    #[serde(default)]
    pub input: Vec<String>,
    #[serde(default)]
    pub thinking_level_map: BTreeMap<String, Option<String>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelsData {
    pub models: Vec<ModelInfo>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessagesData {
    #[serde(default)]
    pub messages: Vec<AgentMessage>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionState {
    #[serde(default)]
    pub model: Option<ModelInfo>,
    #[serde(default)]
    pub thinking_level: Option<String>,
    #[serde(default)]
    pub is_streaming: Option<bool>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub session_file: Option<String>,
    #[serde(default)]
    pub session_name: Option<String>,
    #[serde(default)]
    pub session_actions: Option<SessionActions>,
    #[serde(default)]
    pub auto_compaction_enabled: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionActions {
    #[serde(default)]
    pub queued_count: u64,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionStats {
    #[serde(default)]
    pub session_file: Option<String>,
    #[serde(default)]
    pub cost: f64,
    #[serde(default)]
    pub tokens: Option<TokenCounts>,
    #[serde(default)]
    pub context_usage: Option<ContextUsage>,
    #[serde(default)]
    pub user_messages: u64,
    #[serde(default)]
    pub assistant_messages: u64,
    #[serde(default)]
    pub tool_calls: u64,
    #[serde(default)]
    pub tool_results: u64,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenCounts {
    #[serde(default)]
    pub input: u64,
    #[serde(default)]
    pub output: u64,
    #[serde(default)]
    pub cache_read: u64,
    #[serde(default)]
    pub cache_write: u64,
    #[serde(default)]
    pub total: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextUsage {
    #[serde(default)]
    pub tokens: u64,
    #[serde(default)]
    pub context_window: u64,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandInfo {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct CommandsData {
    #[serde(default)]
    pub commands: Vec<CommandInfo>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restored_image_labels_do_not_duplicate_sent_markers_or_hide_other_images(
    ) -> serde_json::Result<()> {
        let mut message: AgentMessage = serde_json::from_str(
            r#"{"role":"user","content":[{"type":"image","data":"AA=="},{"type":"image","data":"AQ=="}]}"#,
        )?;
        assert_eq!(message.text(), "[Image #1]\n[Image #2]");
        message.content.insert(
            0,
            ContentBlock::Text {
                text: "Check [Image #10] against [Image #2, 20x22]".into(),
            },
        );
        assert_eq!(
            message.text(),
            "Check [Image #10] against [Image #2, 20x22]\n[Image #1]"
        );
        Ok(())
    }

    #[test]
    fn a_partial_assistant_snapshot_projects_separate_reasoning_text_and_tools(
    ) -> serde_json::Result<()> {
        use crate::model::{blocks_of, pending_tools, Block};
        let message: AgentMessage = serde_json::from_str(
            r#"{"role":"assistant","content":[{"type":"reasoning","text":"plan"},{"type":"unknown"},{"type":"text","text":"answer"},{"type":"toolCall","id":"a","name":"read","arguments":{"path":"a"}},{"type":"toolCall","id":"b","name":"bash","arguments":{"script":"pwd"}}]}"#,
        )?;
        assert_eq!(
            blocks_of(&message),
            [Block::Thinking("plan".into()), Block::Text("answer".into())]
        );
        let tools = pending_tools(&message);
        assert_eq!(
            tools
                .iter()
                .map(|t| (t.id.as_str(), t.name.as_str()))
                .collect::<Vec<_>>(),
            [("a", "read"), ("b", "bash")]
        );
        assert_eq!(tools[1].args["script"], "pwd");
        Ok(())
    }
}
