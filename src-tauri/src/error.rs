use serde::Serialize;

/// 对外错误码：严格对齐 B3 `provider.d.ts` 的 `ProviderErrorCode`。
///
/// 五种必覆盖 + UNKNOWN 兜底；内部细分原因放在 `reason` 里（日志/诊断用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum ProviderErrorCode {
    #[serde(rename = "AUTH_FAILED")]
    AuthFailed,
    #[serde(rename = "RATE_LIMITED")]
    RateLimited,
    #[serde(rename = "INSUFFICIENT_BALANCE")]
    InsufficientBalance,
    #[serde(rename = "TIMEOUT")]
    Timeout,
    #[serde(rename = "CONTENT_REFUSED")]
    ContentRefused,
    #[serde(rename = "UNKNOWN")]
    Unknown,
}

impl ProviderErrorCode {
    pub fn label(self) -> &'static str {
        match self {
            Self::AuthFailed => "认证失败",
            Self::RateLimited => "请求被限流",
            Self::InsufficientBalance => "余额不足",
            Self::Timeout => "请求超时",
            Self::ContentRefused => "内容被拒绝",
            Self::Unknown => "请求失败",
        }
    }
}

/// 内部分类（比 B3 更细，只用于日志与前端提示文案）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorReason {
    AuthFailed,
    InsufficientBalance,
    RateLimited,
    Timeout,
    Network,
    ServerError,
    ContentRefused,
    InvalidRequest,
    ModelNotFound,
    NoApiKey,
    ConfigError,
    Unsupported,
    Cancelled,
    Internal,
}

impl ErrorReason {
    pub fn label(self) -> &'static str {
        match self {
            Self::AuthFailed => "认证失败",
            Self::InsufficientBalance => "余额不足",
            Self::RateLimited => "限流",
            Self::Timeout => "超时",
            Self::Network => "网络错误",
            Self::ServerError => "服务端错误",
            Self::ContentRefused => "内容被拒绝",
            Self::InvalidRequest => "请求参数错误",
            Self::ModelNotFound => "模型不存在",
            Self::NoApiKey => "未配置 key",
            Self::ConfigError => "配置错误",
            Self::Unsupported => "暂不支持",
            Self::Cancelled => "已取消",
            Self::Internal => "内部错误",
        }
    }

    /// 映射到 B3 的六种对外错误码。
    pub fn wire_code(self) -> ProviderErrorCode {
        match self {
            Self::AuthFailed => ProviderErrorCode::AuthFailed,
            Self::RateLimited => ProviderErrorCode::RateLimited,
            Self::InsufficientBalance => ProviderErrorCode::InsufficientBalance,
            Self::Timeout => ProviderErrorCode::Timeout,
            Self::ContentRefused => ProviderErrorCode::ContentRefused,
            _ => ProviderErrorCode::Unknown,
        }
    }
}

/// 可序列化给前端的错误（B3 `ProviderError` 的超集）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppError {
    /// B3 对外码：AUTH_FAILED / RATE_LIMITED / INSUFFICIENT_BALANCE / TIMEOUT / CONTENT_REFUSED / UNKNOWN
    pub code: ProviderErrorCode,
    /// 内部细分原因（网络/模型不存在/未配置 key 等）
    pub reason: ErrorReason,
    pub message: String,
    pub hint: Option<String>,
    /// 厂商原始错误摘要（B3 的 cause），写入日志前会被脱敏。
    pub detail: Option<String>,
    pub retryable: bool,
    pub http_status: Option<u16>,
    /// 报错来源 provider / model（B3 字段）
    pub provider: Option<String>,
    pub model: Option<String>,
    /// 429 响应带的 Retry-After（毫秒），不发给前端，仅用于退避。
    #[serde(skip)]
    pub retry_after_ms: Option<u64>,
}

impl AppError {
    pub fn new(reason: ErrorReason, message: impl Into<String>) -> Self {
        Self {
            code: reason.wire_code(),
            reason,
            message: message.into(),
            hint: None,
            detail: None,
            retryable: false,
            http_status: None,
            provider: None,
            model: None,
            retry_after_ms: None,
        }
    }

    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        let detail = detail.into();
        if !detail.trim().is_empty() {
            self.detail = Some(detail);
        }
        self
    }

    pub fn with_status(mut self, status: u16) -> Self {
        self.http_status = Some(status);
        self
    }

    pub fn with_provider(mut self, provider: impl Into<String>, model: Option<&str>) -> Self {
        self.provider = Some(provider.into());
        self.model = model.map(str::to_string);
        self
    }

    pub fn with_retry_after(mut self, retry_after: Option<u64>) -> Self {
        self.retry_after_ms = retry_after;
        self
    }

    /// 标记为可重试（指数退避 ≤2 次）。
    pub fn retryable(mut self) -> Self {
        self.retryable = true;
        self
    }

    pub fn auth(message: impl Into<String>) -> Self {
        Self::new(ErrorReason::AuthFailed, message)
    }

    pub fn config(message: impl Into<String>) -> Self {
        Self::new(ErrorReason::ConfigError, message)
    }

    pub fn invalid_request(message: impl Into<String>) -> Self {
        Self::new(ErrorReason::InvalidRequest, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(ErrorReason::Internal, message)
    }

    pub fn unsupported(message: impl Into<String>) -> Self {
        Self::new(ErrorReason::Unsupported, message)
    }

    pub fn timeout(message: impl Into<String>) -> Self {
        Self::new(ErrorReason::Timeout, message).retryable()
    }

    pub fn network(message: impl Into<String>) -> Self {
        Self::new(ErrorReason::Network, message).retryable()
    }

    pub fn cancelled() -> Self {
        Self::new(ErrorReason::Cancelled, "已停止生成")
    }

    pub fn no_api_key(provider_name: &str) -> Self {
        Self::new(
            ErrorReason::NoApiKey,
            format!("{provider_name} 还没有配置 API key"),
        )
        .with_hint("到「设置」页填入 key 并保存；key 存在 Windows 凭据管理器里，前端不持有明文")
    }
}

impl std::fmt::Display for AppError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}（{}）", self.message, self.reason.label())?;
        if let Some(detail) = &self.detail {
            write!(f, " — {detail}")?;
        }
        Ok(())
    }
}

impl std::error::Error for AppError {}

pub fn db_error(context: &str, error: impl std::fmt::Display) -> AppError {
    AppError::internal(format!("数据库操作失败：{context}")).with_detail(error.to_string())
}

impl From<std::io::Error> for AppError {
    fn from(error: std::io::Error) -> Self {
        AppError::internal("文件操作失败").with_detail(error.to_string())
    }
}
