use futures_util::stream::BoxStream;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::error::{AppError, ErrorReason};

/// 适配器种类：OpenAI 兼容协议 / Anthropic 原生协议。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProviderKind {
    #[serde(rename = "openai")]
    OpenAiCompatible,
    #[serde(rename = "anthropic")]
    Anthropic,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelInfo {
    pub id: String,
    pub name: String,
    /// B3 可选字段：上下文窗口（内置默认里给出，未知留空）。
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub context_window: Option<u32>,
    /// B3 可选字段：能力标签。
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub capabilities: Vec<String>,
    /// B3 可选字段：是否内置默认选中。
    #[serde(skip_serializing_if = "std::ops::Not::not", default)]
    pub default: bool,
}

impl ModelInfo {
    pub fn new(id: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            context_window: None,
            capabilities: Vec::new(),
            default: false,
        }
    }
}

/// B3 `ModelOverride`：用户手动覆盖项（enabled=false 表示隐藏内置项）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelOverride {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub source: String,
}

/// B3 `ProviderModelList`：内置清单 + 用户覆盖 + 当前选中。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderModelList {
    pub provider: String,
    pub builtin: Vec<ModelInfo>,
    pub overrides: Vec<ModelOverride>,
    pub selected: Option<String>,
}

/// 厂商静态描述。模型清单必须支持用户手动覆盖（厂商接口变更时不至于瘫）。
pub struct ProviderSpec {
    pub id: &'static str,
    pub name: &'static str,
    pub kind: ProviderKind,
    pub base_url: &'static str,
    pub requires_key: bool,
    /// (模型 id, 显示名)
    pub models: &'static [(&'static str, &'static str)],
}

impl ProviderSpec {
    pub fn default_models(&self) -> Vec<ModelInfo> {
        self.models
            .iter()
            .enumerate()
            .map(|(index, (id, name))| ModelInfo {
                id: (*id).to_string(),
                name: (*name).to_string(),
                context_window: None,
                capabilities: Vec::new(),
                default: index == 0,
            })
            .collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::User => "user",
            Self::Assistant => "assistant",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatMessage {
    pub role: Role,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatRequest {
    pub provider_id: String,
    pub model: String,
    pub messages: Vec<ChatMessage>,
    #[serde(default)]
    pub system: Option<String>,
    #[serde(default)]
    pub temperature: Option<f32>,
    #[serde(default)]
    pub max_tokens: Option<u32>,
}

impl ChatRequest {
    pub fn validate(&self) -> Result<(), AppError> {
        if self.provider_id.trim().is_empty() {
            return Err(AppError::invalid_request("providerId 不能为空"));
        }
        if self.model.trim().is_empty() {
            return Err(AppError::invalid_request("model 不能为空")
                .with_hint("在对话页右上角选择或填写模型名"));
        }
        if self.messages.is_empty() {
            return Err(AppError::invalid_request("messages 不能为空"));
        }
        if self.messages.len() > 200 {
            return Err(AppError::invalid_request(
                "单次对话消息过多（上限 200 条），请清空后重试",
            ));
        }
        for message in &self.messages {
            if message.content.trim().is_empty() && message.role != Role::Assistant {
                return Err(AppError::invalid_request("存在空消息，请检查输入"));
            }
        }
        if let Some(temp) = self.temperature {
            if !(0.0..=2.0).contains(&temp) {
                return Err(AppError::invalid_request("temperature 必须在 0 到 2 之间"));
            }
        }
        Ok(())
    }
}

/// B3 `FinishReason`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FinishReason {
    Stop,
    Length,
    Refusal,
    Tool,
    Interrupted,
    Error,
}

impl FinishReason {
    pub fn from_openai(raw: &str) -> Self {
        match raw {
            "stop" | "end_turn" => Self::Stop,
            "length" | "max_tokens" => Self::Length,
            "content_filter" => Self::Refusal,
            "tool_calls" | "function_call" | "tool_use" => Self::Tool,
            "" => Self::Stop,
            _ => Self::Stop,
        }
    }

    pub fn from_anthropic(raw: &str) -> Self {
        match raw {
            "end_turn" | "stop_sequence" => Self::Stop,
            "max_tokens" => Self::Length,
            "refusal" => Self::Refusal,
            "tool_use" => Self::Tool,
            _ => Self::Stop,
        }
    }
}

/// B3 `TokenUsage`
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenUsage {
    #[serde(default)]
    pub prompt_tokens: u32,
    #[serde(default)]
    pub completion_tokens: u32,
    #[serde(default)]
    pub total_tokens: u32,
}

impl TokenUsage {
    pub fn new(prompt_tokens: u32, completion_tokens: u32) -> Self {
        Self {
            prompt_tokens,
            completion_tokens,
            total_tokens: prompt_tokens.saturating_add(completion_tokens),
        }
    }
}

/// B3 `DeltaChunk`
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeltaChunk {
    pub sequence: u64,
    pub model: String,
    pub content: String,
}

/// B3 `DoneChunk`
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DoneChunk {
    pub finish_reason: FinishReason,
    pub usage: Option<TokenUsage>,
}

/// B3 `ErrorChunk`
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ErrorChunk {
    pub error: AppError,
}

/// 流式事件：Tauri Channel 逐条推给前端（对齐 B3 的 delta / done / error 三态）。
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ChatEvent {
    Delta(DeltaChunk),
    Done(DoneChunk),
    Error(ErrorChunk),
}

/// 一次请求的运行上下文。api_key 只存在于 Rust 内存，Debug 输出强制脱敏。
pub struct ChatContext {
    pub client: reqwest::Client,
    pub api_key: String,
    pub cancel: Option<CancellationToken>,
    pub max_retries: u32,
    /// 指数退避基数（测试里调小，避免单测等 1 秒以上）。
    pub base_backoff_ms: u64,
}

impl ChatContext {
    pub fn new(client: reqwest::Client, api_key: String, cancel: Option<CancellationToken>) -> Self {
        Self {
            client,
            api_key,
            cancel,
            max_retries: crate::net::MAX_RETRIES,
            base_backoff_ms: crate::net::BASE_BACKOFF_MS,
        }
    }
}

impl std::fmt::Debug for ChatContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChatContext")
            .field("api_key", &"<redacted>")
            .field("max_retries", &self.max_retries)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderInfo {
    pub id: String,
    pub name: String,
    pub kind: ProviderKind,
    pub requires_key: bool,
    pub base_url: String,
    pub default_base_url: String,
    pub models: Vec<ModelInfo>,
    pub key_configured: bool,
    pub custom_base_url: bool,
    pub custom_models: bool,
}

/// B3 `ProviderError` 的校验结果：B3 `KeyValidationResult` 的等价结构。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyValidationResult {
    pub valid: bool,
    pub models: Vec<ModelInfo>,
    pub provider: String,
    pub latency_ms: u64,
    pub error: Option<AppError>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppStatus {
    pub version: String,
    pub platform: String,
    pub data_dir: String,
    pub db_path: String,
    pub db_size_bytes: u64,
    pub schema_version: i64,
    pub log_path: String,
}

pub type ChatStream = BoxStream<'static, Result<ChatEvent, AppError>>;

/// 多模型适配层统一接口。两套实现：OpenAI 兼容、Anthropic 原生。
#[async_trait::async_trait]
pub trait Provider: Send + Sync {
    fn spec(&self) -> &'static ProviderSpec;

    fn id(&self) -> &'static str {
        self.spec().id
    }

    fn kind(&self) -> ProviderKind {
        self.spec().kind
    }

    /// 发起流式对话。返回的流里 delta 是增量文本，结束发 Done，出错发 Err（由命令层转 Error 事件）。
    async fn chat(&self, ctx: &ChatContext, req: &ChatRequest) -> Result<ChatStream, AppError>;

    /// 校验 key 是否可用（只做最小请求，不产生有效对话）。
    async fn validate_key(&self, ctx: &ChatContext, model: &str) -> Result<(), AppError>;
}

pub fn provider_not_found(id: &str) -> AppError {
    AppError::new(ErrorReason::InvalidRequest, format!("未知厂商：{id}"))
        .with_hint("可用厂商列表见设置页；厂商 id 是固定的")
}
