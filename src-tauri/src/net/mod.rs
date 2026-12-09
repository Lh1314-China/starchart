//! 统一 HTTP 层：客户端构建、超时、重试退避、HTTP 错误分类。
//!
//! 所有外部网络请求都从这里出（前端不直连任何 API）。
//! 重试策略对齐 B3：maxRetries=2、baseDelayMs=1000、指数退避、±20% 抖动、honor Retry-After。

use std::time::Duration;

use reqwest::Client;
use serde_json::Value;

use crate::error::{AppError, ErrorReason};
use crate::logging::redact;

pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// 等待响应头 / 非流式响应的总超时。
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// 流式响应相邻两个 chunk 之间允许的最长空闲。
pub const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(90);
/// 指数退避最多重试 2 次（首次 + 2 次重试 = 最多 3 次请求）。
pub const MAX_RETRIES: u32 = 2;
/// B3 RetryPolicy.baseDelayMs
pub const BASE_BACKOFF_MS: u64 = 1000;
/// B3 RetryPolicy.jitterRatio
pub const JITTER_RATIO: f64 = 0.2;

pub fn build_client() -> Result<Client, AppError> {
    Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .user_agent(concat!("StarChart/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| AppError::internal("HTTP 客户端初始化失败").with_detail(e.to_string()))
}

/// 第 `retry_index` 次重试前的退避：base * 2^n，叠加 ±20% 抖动，封顶 30s。
pub fn backoff_duration(base_ms: u64, retry_index: u32) -> Duration {
    let raw = base_ms.saturating_mul(1u64 << retry_index.min(5)).min(30_000) as f64;
    let jitter = 1.0 + (jitter_unit() * 2.0 - 1.0) * JITTER_RATIO;
    Duration::from_millis((raw * jitter).round() as u64)
}

/// 无外部依赖的抖动源：系统时间纳秒低位。
/// 退避抖动只要求避免并发同步，不需要密码学随机。
fn jitter_unit() -> f64 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    nanos as f64 / 1_000_000_000.0
}

pub async fn sleep_backoff_with(base_ms: u64, retry_index: u32) {
    tokio::time::sleep(backoff_duration(base_ms, retry_index)).await;
}

/// 重试前等待：优先尊重 Retry-After，但不低于退避时间。
pub async fn sleep_before_retry(base_ms: u64, retry_index: u32, retry_after_ms: Option<u64>) {
    let backoff = backoff_duration(base_ms, retry_index);
    let delay = match retry_after_ms {
        Some(after) => backoff.max(Duration::from_millis(after.min(30_000))),
        None => backoff,
    };
    tokio::time::sleep(delay).await;
}

pub fn classify_reqwest(error: &reqwest::Error) -> AppError {
    let detail = error.to_string();
    if error.is_timeout() {
        AppError::timeout("请求超时").with_detail(detail)
    } else if error.is_connect() {
        AppError::network("无法连接服务器，请检查网络、代理或 base URL")
            .with_hint("断网或代理异常时会出现这个错误")
            .with_detail(detail)
    } else if error.is_body() || error.is_decode() {
        AppError::network("读取响应失败，连接可能已中断").with_detail(detail)
    } else {
        AppError::network("网络请求失败").with_detail(detail)
    }
}

fn truncate(text: &str, max: usize) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        if out.chars().count() >= max {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

/// 从厂商返回体里尽量提取可读的错误信息（先脱敏）。
pub fn extract_message(body: &str) -> String {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return "（响应体为空）".to_string();
    }
    if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
        for pointer in ["/error/message", "/message", "/detail", "/error"] {
            if let Some(found) = value.pointer(pointer) {
                if let Some(text) = found.as_str() {
                    if !text.trim().is_empty() {
                        return redact(&truncate(text, 600));
                    }
                }
            }
        }
    }
    redact(&truncate(trimmed, 600))
}

/// 解析 Retry-After 头（秒数或 HTTP-date；这里只支持秒数，够用）。
pub fn parse_retry_after(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|text| text.trim().parse::<f64>().ok())
        .map(|seconds| (seconds.max(0.0) * 1000.0) as u64)
}

/// 把 HTTP 状态 + 响应体映射成统一错误（余额不足、限流、认证失败单独区分）。
pub fn classify_http(status: u16, body: &str, retry_after_ms: Option<u64>) -> AppError {
    let lower = body.to_lowercase();
    let detail = extract_message(body);
    let with_common = |error: AppError| {
        error
            .with_status(status)
            .with_detail(detail.clone())
            .with_retry_after(retry_after_ms)
    };

    // 余额 / 额度不足：不管厂商用 402 还是 400/429 + 特定 code，都单独报。
    let balance_markers = [
        "insufficient balance",
        "insufficient_quota",
        "credit balance is too low",
        "quota exceeded",
        "exceeded your current quota",
        "余额不足",
        "账户余额",
        "欠费",
    ];
    if status == 402 || balance_markers.iter().any(|marker| lower.contains(marker)) {
        return with_common(
            AppError::new(
                ErrorReason::InsufficientBalance,
                "账户余额不足或额度已用尽",
            )
            .with_hint("请到对应厂商的控制台充值/提升额度后重试；这个错误不会自动重试"),
        );
    }

    if status == 401 || status == 403 {
        return with_common(
            AppError::auth("API key 无效或无权限")
                .with_hint("请到设置页重新填写 key，并确认 key 没有过期/被禁用"),
        );
    }

    if status == 429 {
        return with_common(
            AppError::new(ErrorReason::RateLimited, "请求太频繁，被厂商限流了")
                .with_hint("稍等几秒再试；星图会自动退避重试"),
        )
        .retryable();
    }

    if status == 404 {
        let is_model = lower.contains("model") || lower.contains("does not exist");
        return with_common(if is_model {
            AppError::new(
                ErrorReason::ModelNotFound,
                "模型不存在或当前 key 无权访问该模型",
            )
            .with_hint("检查模型名，或在设置页手动覆盖模型清单")
        } else {
            AppError::invalid_request("接口地址不存在（404）").with_hint("检查 base URL 是否填错")
        });
    }

    if status == 400 || status == 422 {
        if lower.contains("content_policy_violation")
            || lower.contains("content filter")
            || lower.contains("content_filter")
            || (lower.contains("content") && (lower.contains("policy") || lower.contains("safety")))
        {
            return with_common(
                AppError::new(ErrorReason::ContentRefused, "内容被厂商安全策略拒绝")
                    .with_hint("改写提问后重试；这类错误不会自动重试"),
            );
        }
        if lower.contains("invalid api key")
            || lower.contains("invalid_api_key")
            || lower.contains("api key not valid")
        {
            return with_common(AppError::auth("API key 无效").with_hint("请到设置页重新填写 key"));
        }
        return with_common(AppError::invalid_request(format!(
            "请求被厂商拒绝（HTTP {status}）"
        )));
    }

    if status == 408 || status == 504 {
        return with_common(AppError::timeout(format!(
            "网关/服务端超时（HTTP {status}）"
        )));
    }

    if (500..=599).contains(&status) {
        return with_common(
            AppError::new(
                ErrorReason::ServerError,
                format!("厂商服务端错误（HTTP {status}）"),
            )
            .with_hint("通常稍后重试即可；星图会自动退避重试"),
        )
        .retryable();
    }

    with_common(AppError::invalid_request(format!(
        "请求失败（HTTP {status}）"
    )))
}

/// 归一化 base URL：必须是 http/https，去掉末尾斜杠。
pub fn normalize_base_url(raw: &str) -> Result<String, AppError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AppError::config("base URL 不能为空"));
    }
    let lower = trimmed.to_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return Err(AppError::config("base URL 必须以 http:// 或 https:// 开头"));
    }
    if trimmed.len() > 300 {
        return Err(AppError::config("base URL 过长"));
    }
    Ok(trimmed.trim_end_matches('/').to_string())
}

pub fn join_url(base: &str, path: &str) -> String {
    let base = base.trim_end_matches('/');
    let path = path.trim_start_matches('/');
    format!("{base}/{path}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_balance_error() {
        let body = r#"{"error":{"message":"Insufficient Balance","type":"unknown_error","code":"invalid_request_error"}}"#;
        let err = classify_http(402, body, None);
        assert_eq!(err.code, crate::error::ProviderErrorCode::InsufficientBalance);
        assert_eq!(err.reason, ErrorReason::InsufficientBalance);
        assert!(!err.retryable, "余额不足不应自动重试");
    }

    #[test]
    fn maps_balance_error_even_with_429() {
        let body = r#"{"error":{"message":"You exceeded your current quota","code":"insufficient_quota"}}"#;
        let err = classify_http(429, body, None);
        assert_eq!(err.code, crate::error::ProviderErrorCode::InsufficientBalance);
    }

    #[test]
    fn maps_auth_error() {
        let err = classify_http(401, r#"{"error":{"message":"Incorrect API key provided"}}"#, None);
        assert_eq!(err.code, crate::error::ProviderErrorCode::AuthFailed);
        assert!(!err.retryable);
    }

    #[test]
    fn maps_content_refused() {
        let err = classify_http(400, r#"{"error":{"code":"content_policy_violation"}}"#, None);
        assert_eq!(err.code, crate::error::ProviderErrorCode::ContentRefused);
    }

    #[test]
    fn maps_server_error_as_retryable() {
        let err = classify_http(503, "overloaded", None);
        assert_eq!(err.code, crate::error::ProviderErrorCode::Unknown);
        assert_eq!(err.reason, ErrorReason::ServerError);
        assert!(err.retryable);
    }

    #[test]
    fn honors_retry_after() {
        let err = classify_http(429, "slow down", Some(2500));
        assert_eq!(err.retry_after_ms, Some(2500));
    }

    #[test]
    fn backoff_grows_with_jitter() {
        let first = backoff_duration(1000, 0).as_millis();
        let second = backoff_duration(1000, 1).as_millis();
        assert!((800..=1200).contains(&first), "第一次退避带 ±20% 抖动：{first}");
        assert!((1600..=2400).contains(&second), "第二次退避翻倍：{second}");
    }

    #[test]
    fn normalizes_base_urls() {
        assert_eq!(
            normalize_base_url("https://api.deepseek.com/v1/").unwrap(),
            "https://api.deepseek.com/v1"
        );
        assert!(normalize_base_url("ftp://wrong").is_err());
        assert!(normalize_base_url("api.deepseek.com").is_err());
    }

    #[test]
    fn joins_urls() {
        assert_eq!(
            join_url("https://api.deepseek.com/v1/", "chat/completions"),
            "https://api.deepseek.com/v1/chat/completions"
        );
    }
}
