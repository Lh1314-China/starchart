//! 检索层共享工具：单请求超时、限速间隔、重试退避、失败映射、文本归一化、key 脱敏。
//!
//! 这里只放「四个适配器都要用、且与具体源无关」的东西；各源的 URL、解析与状态说明
//! 留在各自文件里。约束（B1 §5.3）：
//! - 重试只对超时 / 5xx / 429；4xx（除 429）不重试；
//! - 退避 1s → 3s，±20% 抖动；429 以 `Retry-After` 优先，超过 120s 不再重试；
//! - 每个 HTTP 请求都用 `tokio::time::timeout` 包一层（单请求上限 10s）。

use std::time::{Duration, Instant};

use reqwest::Client;

use crate::search::types::{SourceId, SourceResult, SourceState, SourceStatus};

/// 单请求超时上限（10s，「左右」即可，真正的边界由 per-source 超时兜住）。
pub const REQUEST_TIMEOUT_CAP: Duration = Duration::from_secs(10);
/// 超过这个秒数的 `Retry-After` 不再等待，直接降级（B1 §5.3）。
pub const RETRY_AFTER_CAP_SECS: u64 = 120;

/// 本次源调用的截止时间（由 `perSourceTimeout` 换算，避免被编排层硬杀时连状态都没写）。
#[derive(Debug, Clone, Copy)]
pub struct Deadline {
    end: Instant,
}

impl Deadline {
    pub fn after(duration: Duration) -> Self {
        Self {
            end: Instant::now() + duration,
        }
    }

    pub fn remaining(&self) -> Duration {
        self.end.saturating_duration_since(Instant::now())
    }

    /// 单请求超时 = min(剩余预算, 10s)。
    pub fn request_timeout(&self) -> Duration {
        self.remaining().min(REQUEST_TIMEOUT_CAP)
    }
}

/// 同源串行限速：保证相邻两次请求至少间隔 `interval`。
pub struct Pacing {
    interval: Duration,
    next_allowed: Option<Instant>,
}

impl Pacing {
    pub fn new(interval: Duration) -> Self {
        Self {
            interval,
            next_allowed: None,
        }
    }

    /// PubMed ≤3 req/s → 340ms；Europe PMC 1 req/s → 1000ms；
    /// ClinicalTrials.gov 5 req/s → 200ms；OpenAlex 1 req/s → 1000ms。
    pub async fn wait(&mut self) {
        if let Some(next) = self.next_allowed {
            let now = Instant::now();
            if next > now {
                tokio::time::sleep(next - now).await;
            }
        }
        self.next_allowed = Some(Instant::now() + self.interval);
    }
}

/// 429 是否可重试：调用方按响应体判定（OpenAlex 的 `daily_budget` 不重试）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Retry429 {
    Retry,
    NoRetry,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    Timeout,
    Network,
    RateLimited,
    AuthRequired,
    ServerError,
    ClientError,
}

/// 一次逻辑请求（含重试）的失败结果。
#[derive(Debug, Clone)]
pub struct RequestFailure {
    pub kind: FailureKind,
    pub attempts: u32,
    pub http_status: Option<u16>,
    pub retry_after_sec: Option<u64>,
    /// 已脱敏、可直接进日志/提示的短描述。
    pub detail: String,
    /// 最后一次响应体（可能为空；调用方自行截断，勿整段上抛）。
    pub body: String,
    pub elapsed_ms: u64,
}

/// 一次逻辑请求（含重试）的成功结果（2xx）。
#[derive(Debug, Clone)]
pub struct SendOutcome {
    pub http_status: u16,
    pub body: String,
    pub retry_after_sec: Option<u64>,
    pub attempts: u32,
    pub elapsed_ms: u64,
    /// `X-RateLimit-Remaining`（OpenAlex 的日预算余量，写进状态说明）。
    pub rate_limit_remaining: Option<u64>,
    /// `X-RateLimit-Reset`（距 UTC 零点的秒数，OpenAlex 用它告知何时恢复）。
    pub rate_limit_reset: Option<u64>,
}

enum SendError {
    Timeout,
    Network(String),
}

struct RawResponse {
    http_status: u16,
    retry_after_sec: Option<u64>,
    rate_limit_remaining: Option<u64>,
    rate_limit_reset: Option<u64>,
    body: String,
}

/// 发一次 HTTP 请求；超时由 `tokio::time::timeout` 真正中断（连接层也会随 future 被丢弃）。
async fn send_once(client: &Client, url: &str, timeout: Duration) -> Result<RawResponse, SendError> {
    let request = client.get(url);
    let future = async {
        let response = request.send().await.map_err(classify_reqwest)?;
        let http_status = response.status().as_u16();
        let retry_after_sec = retry_after_secs(response.headers());
        let rate_limit_remaining = header_u64(response.headers(), "x-ratelimit-remaining");
        let rate_limit_reset = header_u64(response.headers(), "x-ratelimit-reset");
        let body = response.text().await.map_err(classify_reqwest)?;
        Ok::<RawResponse, SendError>(RawResponse {
            http_status,
            retry_after_sec,
            rate_limit_remaining,
            rate_limit_reset,
            body,
        })
    };
    match tokio::time::timeout(timeout, future).await {
        Ok(result) => result,
        Err(_) => Err(SendError::Timeout),
    }
}

fn classify_reqwest(error: reqwest::Error) -> SendError {
    if error.is_timeout() {
        SendError::Timeout
    } else {
        SendError::Network(error.to_string())
    }
}

fn header_u64(headers: &reqwest::header::HeaderMap, name: &str) -> Option<u64> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .and_then(|text| text.trim().parse::<u64>().ok())
}

fn retry_after_secs(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|text| text.trim().parse::<f64>().ok())
        .filter(|secs| secs.is_finite() && *secs >= 0.0)
        .map(|secs| secs.ceil() as u64)
}

/// 重试退避：第 1 次 1s、第 2 次 3s，叠加 ±20% 抖动（B1 §5.3）。
pub fn backoff_delay(retry_index: u32) -> Duration {
    let base_ms = match retry_index {
        0 => 1_000.0,
        _ => 3_000.0,
    };
    // fastrand 返回 [0,1)，映射到 [0.8, 1.2)。
    let jitter = 0.8 + fastrand::f64() * 0.4;
    Duration::from_millis((base_ms * jitter).round() as u64)
}

/// 带重试的 GET。`classify_429` 为 None 时按默认策略（有 `Retry-After` 且可接受就重试）。
pub async fn send_with_retries(
    client: &Client,
    source_label: &str,
    url: &str,
    deadline: &Deadline,
    max_retries: u32,
    classify_429: Option<fn(&str) -> Retry429>,
) -> Result<SendOutcome, RequestFailure> {
    let started = Instant::now();
    let mut attempts: u32 = 0;

    loop {
        attempts = attempts.saturating_add(1);
        let request_timeout = deadline.request_timeout();
        if request_timeout < Duration::from_millis(250) {
            return Err(request_failure(
                FailureKind::Timeout,
                attempts,
                None,
                None,
                "本次总预算不足，未再发出请求".to_string(),
                String::new(),
                started,
            ));
        }

        let can_retry = attempts <= max_retries;
        match send_once(client, url, request_timeout).await {
            Ok(raw) => {
                let status = raw.http_status;
                log::info!(
                    "{source_label} HTTP {status}（第 {attempts} 次，{}ms）：{}",
                    elapsed_ms(started),
                    redact_text(url)
                );
                if (200..300).contains(&status) {
                    return Ok(SendOutcome {
                        http_status: status,
                        body: raw.body,
                        retry_after_sec: raw.retry_after_sec,
                        attempts,
                        elapsed_ms: elapsed_ms(started),
                        rate_limit_remaining: raw.rate_limit_remaining,
                        rate_limit_reset: raw.rate_limit_reset,
                    });
                }

                let kind = if status == 429 {
                    FailureKind::RateLimited
                } else if status == 401 || status == 403 {
                    FailureKind::AuthRequired
                } else if status == 408 {
                    // 请求超时类状态码：按超时重试（B1 §5.3「只对超时/5xx/429 重试」）。
                    FailureKind::Timeout
                } else if (500..600).contains(&status) {
                    FailureKind::ServerError
                } else {
                    FailureKind::ClientError
                };

                let mut retryable = matches!(
                    kind,
                    FailureKind::RateLimited | FailureKind::ServerError | FailureKind::Timeout
                );
                let retry_after_sec = raw.retry_after_sec;
                if status == 429 {
                    if let Some(classify) = classify_429 {
                        if classify(&raw.body) == Retry429::NoRetry {
                            retryable = false;
                        }
                    }
                    if let Some(secs) = retry_after_sec {
                        if secs > RETRY_AFTER_CAP_SECS {
                            retryable = false;
                        }
                    }
                }

                if retryable && can_retry {
                    let backoff = backoff_delay(attempts - 1);
                    let delay = match retry_after_sec {
                        Some(secs) if status == 429 => {
                            backoff.max(Duration::from_secs(secs.min(RETRY_AFTER_CAP_SECS)))
                        }
                        _ => backoff,
                    };
                    if deadline.remaining() > delay + Duration::from_millis(500) {
                        log::warn!(
                            "{source_label} HTTP {status}，{}ms 后重试（第 {attempts}/{max_retries} 次重试）：{}",
                            delay.as_millis(),
                            redact_text(url)
                        );
                        tokio::time::sleep(delay).await;
                        continue;
                    }
                }

                return Err(request_failure(
                    kind,
                    attempts,
                    Some(status),
                    retry_after_sec,
                    format!("HTTP {status}：{}", summarize_body(&raw.body)),
                    raw.body,
                    started,
                ));
            }
            Err(SendError::Timeout) => {
                if can_retry {
                    let delay = backoff_delay(attempts - 1);
                    if deadline.remaining() > delay + Duration::from_millis(500) {
                        log::warn!(
                            "{source_label} 请求超时，{}ms 后重试（第 {attempts}/{max_retries} 次重试）：{}",
                            delay.as_millis(),
                            redact_text(url)
                        );
                        tokio::time::sleep(delay).await;
                        continue;
                    }
                }
                return Err(request_failure(
                    FailureKind::Timeout,
                    attempts,
                    None,
                    None,
                    "请求超时".to_string(),
                    String::new(),
                    started,
                ));
            }
            Err(SendError::Network(message)) => {
                if can_retry {
                    let delay = backoff_delay(attempts - 1);
                    if deadline.remaining() > delay + Duration::from_millis(500) {
                        log::warn!(
                            "{source_label} 网络错误，{}ms 后重试（第 {attempts}/{max_retries} 次重试）",
                            delay.as_millis()
                        );
                        tokio::time::sleep(delay).await;
                        continue;
                    }
                }
                return Err(request_failure(
                    FailureKind::Network,
                    attempts,
                    None,
                    None,
                    redact_text(&summarize_body(&message)),
                    String::new(),
                    started,
                ));
            }
        }
    }
}

fn request_failure(
    kind: FailureKind,
    attempts: u32,
    http_status: Option<u16>,
    retry_after_sec: Option<u64>,
    detail: String,
    body: String,
    started: Instant,
) -> RequestFailure {
    RequestFailure {
        kind,
        attempts,
        http_status,
        retry_after_sec,
        detail,
        body,
        elapsed_ms: elapsed_ms(started),
    }
}

/// 失败类型 → SourceState（B1 §5.2 / §5.4）。
pub fn failure_state(kind: FailureKind) -> SourceState {
    match kind {
        FailureKind::Timeout => SourceState::Timeout,
        FailureKind::Network | FailureKind::ServerError => SourceState::NetworkError,
        FailureKind::RateLimited => SourceState::RateLimited,
        FailureKind::AuthRequired => SourceState::AuthRequired,
        FailureKind::ClientError => SourceState::SchemaChanged,
    }
}

/// 失败 → 中文说明（原因 + 已尝试次数 + 何时能好，B1 §5.5）。
pub fn failure_note(failure: &RequestFailure) -> String {
    let attempts = failure.attempts;
    match failure.kind {
        FailureKind::Timeout => format!("请求超时（已尝试 {attempts} 次）"),
        FailureKind::Network => format!("网络不可达（已尝试 {attempts} 次）：{}", failure.detail),
        FailureKind::RateLimited => match failure.retry_after_sec {
            Some(secs) => format!("被限流（已尝试 {attempts} 次），{} 秒后恢复", secs),
            None => format!("被限流（已尝试 {attempts} 次）"),
        },
        FailureKind::AuthRequired => format!("缺少或未激活 key：{}", failure.detail),
        FailureKind::ServerError => {
            format!("上游服务端错误（已尝试 {attempts} 次）：{}", failure.detail)
        }
        FailureKind::ClientError => {
            format!("请求被拒绝（已尝试 {attempts} 次）：{}", failure.detail)
        }
    }
}

/// 把一次请求失败落成该源的 `SourceResult`（无命中，状态已填好）。
pub fn failure_result(
    source: SourceId,
    failure: &RequestFailure,
    effective_query: String,
) -> SourceResult {
    let mut status = SourceStatus::failed(source, failure_state(failure.kind), failure_note(failure));
    status.attempts = failure.attempts;
    status.elapsed_ms = failure.elapsed_ms;
    status.http_status = failure.http_status;
    status.retry_after_sec = failure.retry_after_sec;
    SourceResult {
        status,
        effective_query,
        hits: Vec::new(),
        sidecars: Vec::new(),
    }
}

pub fn elapsed_ms(started: Instant) -> u64 {
    started.elapsed().as_millis() as u64
}

pub fn now_utc_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// 构造带 query 参数的请求地址（query 由 `url` 统一编码）。
pub fn build_url(base: &str, params: &[(&str, &str)]) -> Option<String> {
    let mut url = url::Url::parse(base).ok()?;
    if !params.is_empty() {
        let mut pairs = url.query_pairs_mut();
        for (key, value) in params {
            pairs.append_pair(key, value);
        }
    }
    Some(url.to_string())
}

/// 构造带路径段的请求地址（路径段由 `url` 统一编码，DOI 里的 `/` 会被转义）。
pub fn build_url_with_path(base: &str, segments: &[&str]) -> Option<String> {
    let mut url = url::Url::parse(base).ok()?;
    {
        let mut path = url.path_segments_mut().ok()?;
        for segment in segments {
            path.push(segment);
        }
    }
    Some(url.to_string())
}

// ---------------------------------------------------------------------------
// 文本归一化
// ---------------------------------------------------------------------------

/// 空白压缩：换行/Tab/连续空格 → 单个空格，首尾去空白。
pub fn collapse_whitespace(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut last_space = true;
    for ch in raw.chars() {
        if ch.is_whitespace() {
            if !last_space {
                out.push(' ');
                last_space = true;
            }
        } else {
            out.push(ch);
            last_space = false;
        }
    }
    out.trim().to_string()
}

/// 解码常见 HTML/XML 实体（`&amp;` `&#8211;` `&#x2011;` …），未知实体原样保留。
pub fn decode_entities(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(index) = rest.find('&') {
        out.push_str(&rest[..index]);
        let after = &rest[index..];
        let decoded = after
            .find(';')
            .filter(|end| *end > 1 && *end <= 12)
            .and_then(|end| decode_one_entity(&after[1..end]).map(|text| (text, end)));
        match decoded {
            Some((text, end)) => {
                out.push_str(&text);
                rest = &after[end + 1..];
            }
            None => {
                out.push('&');
                rest = &after[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn decode_one_entity(entity: &str) -> Option<String> {
    let named = match entity {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        "nbsp" => Some(' '),
        "ndash" => Some('\u{2013}'),
        "mdash" => Some('\u{2014}'),
        "hellip" => Some('\u{2026}'),
        "lsquo" => Some('\u{2018}'),
        "rsquo" => Some('\u{2019}'),
        "ldquo" => Some('\u{201C}'),
        "rdquo" => Some('\u{201D}'),
        _ => None,
    };
    if let Some(ch) = named {
        return Some(ch.to_string());
    }
    let numeric = if let Some(hex) = entity
        .strip_prefix("#x")
        .or_else(|| entity.strip_prefix("#X"))
    {
        u32::from_str_radix(hex, 16).ok()
    } else {
        entity.strip_prefix('#').and_then(|dec| dec.parse::<u32>().ok())
    };
    numeric.and_then(char::from_u32).map(|ch| ch.to_string())
}

/// 剥标签 + 解实体 + 压空白（标题与摘要的「原样保留」只做这三件事）。
///
/// 只剥真正的标签（`<` 后是字母 / `/` / `!`），避免把 `P<0.001` 这类正文当标签吃掉。
pub fn strip_markup(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let chars: Vec<char> = raw.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '<' {
            let is_tag = chars
                .get(index + 1)
                .map(|next| next.is_alphabetic() || matches!(next, '/' | '!' | '?'))
                .unwrap_or(false);
            if is_tag {
                // 跳到标签结束；找不到 `>` 就丢掉这个残缺标签。
                while index < chars.len() && chars[index] != '>' {
                    index += 1;
                }
                index += 1;
                continue;
            }
        }
        out.push(ch);
        index += 1;
    }
    collapse_whitespace(&decode_entities(&out))
}

/// 兜底文案用的前 N 个字符（不追加省略号）。
pub fn first_chars(raw: &str, max_chars: usize) -> String {
    strip_markup(raw).chars().take(max_chars).collect()
}

/// snippet 截断（B1 §3.3）：≤ max_chars，优先落在句末，其次空格；
/// 不切在括号、数字（小数）或 URL 中间。截断时补一个「…」。
pub fn truncate_snippet(raw: &str, max_chars: usize) -> String {
    let text = strip_markup(raw);
    let max_chars = max_chars.max(24);
    if text.chars().count() <= max_chars {
        return text;
    }
    let chars: Vec<char> = text.chars().collect();
    // 预留一个字符给省略号，保证结果 ≤ max_chars。
    let limit = max_chars - 1;
    let sentence_cut = last_sentence_end(&chars, limit);
    let min_useful = (limit / 3).max(40);
    let mut cut = match sentence_cut {
        Some(position) if position >= min_useful => position,
        _ => word_cut(&chars, limit),
    };
    cut = adjust_cut(&chars, cut);
    cut = cut.clamp(1, limit);

    let sliced: String = chars[..cut].iter().collect();
    let trimmed = sliced
        .trim_end_matches(|ch: char| matches!(ch, ' ' | ',' | ';' | '.' | '、' | '，' | '；'))
        .trim_end()
        .to_string();
    if trimmed.is_empty() {
        let mut fallback: String = chars[..limit].iter().collect();
        fallback.push('…');
        return fallback;
    }
    format!("{trimmed}…")
}

fn is_sentence_end(chars: &[char], index: usize) -> bool {
    let ch = chars[index];
    if !matches!(ch, '.' | '!' | '?' | '。' | '！' | '？') {
        return false;
    }
    // 小数 / 版本号里的点不算句末。
    if ch == '.' {
        let prev_digit = index > 0 && chars[index - 1].is_ascii_digit();
        let next_digit = index + 1 < chars.len() && chars[index + 1].is_ascii_digit();
        if prev_digit && next_digit {
            return false;
        }
    }
    match chars.get(index + 1) {
        None => true,
        Some(next) => {
            next.is_whitespace()
                || matches!(next, '"' | '\'' | '\u{201D}' | '\u{2019}' | ')' | '）' | ']')
        }
    }
}

fn last_sentence_end(chars: &[char], limit: usize) -> Option<usize> {
    if chars.len() < 2 {
        return None;
    }
    for index in (0..limit).rev() {
        if is_sentence_end(chars, index) {
            return Some(index + 1);
        }
    }
    None
}

fn word_cut(chars: &[char], limit: usize) -> usize {
    for index in (0..limit).rev() {
        if chars[index].is_whitespace() {
            return index;
        }
    }
    limit
}

/// 把切点从括号 / URL 中间挪开。
fn adjust_cut(chars: &[char], mut cut: usize) -> usize {
    for _ in 0..3 {
        let previous = cut;
        // 括号：切点前若还有没闭合的 '('，退到那个 '('。
        let mut open: Vec<usize> = Vec::new();
        for (index, ch) in chars.iter().enumerate().take(cut) {
            match ch {
                '(' | '（' => open.push(index),
                ')' | '）' => {
                    open.pop();
                }
                _ => {}
            }
        }
        if let Some(first_open) = open.first() {
            cut = *first_open;
        }
        // URL：切点所在的 token 以 http 开头时，退到 token 起点。
        if cut > 0 {
            let mut token_start = cut;
            while token_start > 0 && !chars[token_start - 1].is_whitespace() {
                token_start -= 1;
            }
            let token: String = chars[token_start..cut].iter().collect();
            if token.starts_with("http://") || token.starts_with("https://") {
                cut = token_start;
            }
        }
        if cut == previous {
            break;
        }
    }
    cut
}

// ---------------------------------------------------------------------------
// 标识符 / 日期 / key 脱敏
// ---------------------------------------------------------------------------

/// DOI 归一：去 URL / `doi:` 前缀，小写，去尾部标点。
pub fn normalize_doi(raw: Option<&str>) -> Option<String> {
    let raw = raw?.trim();
    if raw.is_empty() {
        return None;
    }
    let lower = raw.to_lowercase();
    let stripped = lower
        .strip_prefix("https://doi.org/")
        .or_else(|| lower.strip_prefix("http://doi.org/"))
        .or_else(|| lower.strip_prefix("https://dx.doi.org/"))
        .or_else(|| lower.strip_prefix("doi:"))
        .unwrap_or(lower.as_str());
    let cleaned = stripped
        .trim()
        .trim_end_matches(|ch: char| matches!(ch, '.' | ',' | ';' | ')' | ']'))
        .trim();
    if cleaned.is_empty() || !cleaned.contains('/') {
        return None;
    }
    Some(cleaned.to_string())
}

pub fn normalize_pmid(raw: Option<&str>) -> Option<String> {
    let raw = raw?.trim();
    if raw.is_empty() {
        return None;
    }
    let tail = raw.rsplit('/').find(|part| !part.is_empty())?;
    let digits: String = tail.chars().filter(char::is_ascii_digit).collect();
    if digits.is_empty() {
        None
    } else {
        Some(digits)
    }
}

pub fn normalize_pmcid(raw: Option<&str>) -> Option<String> {
    let raw = raw?.trim().trim_end_matches(';').trim();
    if raw.is_empty() {
        return None;
    }
    // 形如 "PMC11937135" / "pmc-id: PMC11937135;"：找 "PMC" 后面紧跟的数字。
    let upper = raw.to_ascii_uppercase();
    for (position, _) in upper.match_indices("PMC") {
        let digits: String = raw[position + 3..]
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        if !digits.is_empty() {
            return Some(format!("PMC{digits}"));
        }
    }
    // OpenAlex 的 pmcid 是 URL：https://www.ncbi.nlm.nih.gov/pmc/articles/4681400
    if upper.contains("/PMC/") || upper.contains("ARTICLES/") {
        let tail = raw.rsplit('/').find(|part| !part.is_empty())?;
        let digits: String = tail.chars().filter(char::is_ascii_digit).collect();
        if !digits.is_empty() {
            return Some(format!("PMC{digits}"));
        }
    }
    None
}

/// 从任意文本里取第一个像年份的 4 位数字（1500–2200）。
pub fn year_from_text(raw: &str) -> Option<i32> {
    let chars: Vec<char> = raw.chars().collect();
    if chars.len() < 4 {
        return None;
    }
    for index in 0..=chars.len() - 4 {
        if chars[index..index + 4].iter().all(char::is_ascii_digit) {
            let digits: String = chars[index..index + 4].iter().collect();
            if let Ok(year) = digits.parse::<i32>() {
                if (1500..=2200).contains(&year) {
                    return Some(year);
                }
            }
        }
    }
    None
}

/// "Jeon H, Wang S, Song J" → "Jeon H, Wang S, et al."
pub fn short_authors(raw: &str) -> Option<String> {
    let names: Vec<&str> = raw
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .collect();
    match names.len() {
        0 => None,
        1 => Some(names[0].to_string()),
        2 => Some(format!("{}, {}", names[0], names[1])),
        _ => Some(format!("{}, {}, et al.", names[0], names[1])),
    }
}

/// key 脱敏：只留后 4 位（B1 §1）。
pub fn mask_key(key: &str) -> String {
    let chars: Vec<char> = key.chars().collect();
    if chars.len() <= 4 {
        return "****".to_string();
    }
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("****{tail}")
}

/// 日志 / 错误提示里对 `api_key=…` 做脱敏。
pub fn redact_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(position) = rest.find("api_key=") {
        out.push_str(&rest[..position + "api_key=".len()]);
        let after = &rest[position + "api_key=".len()..];
        let end = after
            .find(|ch: char| ch == '&' || ch.is_whitespace() || ch == '"' || ch == '\'' || ch == ')')
            .unwrap_or(after.len());
        out.push_str(&mask_key(&after[..end]));
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}

pub fn redact_url(url: &str) -> String {
    redact_text(url)
}

fn summarize_body(body: &str) -> String {
    let collapsed = collapse_whitespace(&redact_text(body));
    if collapsed.chars().count() <= 300 {
        return collapsed;
    }
    let mut out: String = collapsed.chars().take(300).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_is_one_then_three_seconds_with_jitter() {
        for _ in 0..20 {
            let first = backoff_delay(0).as_millis();
            let second = backoff_delay(1).as_millis();
            assert!((800..=1200).contains(&first), "第一次退避应 1s±20%：{first}");
            assert!((2400..=3600).contains(&second), "第二次退避应 3s±20%：{second}");
        }
    }

    #[test]
    fn masks_keys() {
        assert_eq!(mask_key("abcd1234"), "****1234");
        assert_eq!(mask_key("abc"), "****");
        assert_eq!(
            redact_url("https://api.openalex.org/works?search=x&api_key=abcd1234&per_page=1"),
            "https://api.openalex.org/works?search=x&api_key=****1234&per_page=1"
        );
    }

    #[test]
    fn truncates_at_sentence_boundary() {
        let text = "Lung cancer remains a major cause. Since 2024 the landscape shifted. \
                    A third sentence that is long enough to exceed the limit when joined with others.";
        let snippet = truncate_snippet(text, 60);
        assert!(snippet.chars().count() <= 60);
        assert!(snippet.ends_with('…'));
        assert!(snippet.starts_with("Lung cancer remains"));
        assert!(snippet.contains('.'), "应保留句末标点：{snippet}");
    }

    #[test]
    fn keeps_non_breaking_hyphen() {
        let title = "Update 2025: Management of Non\u{2011}Small-Cell Lung Cancer.";
        assert!(strip_markup(title).contains("Non\u{2011}Small-Cell"));
    }

    #[test]
    fn strips_tags_but_keeps_less_than_in_text() {
        assert_eq!(
            strip_markup("P&lt;0.001 and <i>italic</i> text"),
            "P<0.001 and italic text"
        );
        assert_eq!(strip_markup("a < b"), "a < b");
    }

    #[test]
    fn does_not_cut_inside_url_or_parenthesis() {
        let text = "See the trial page (https://clinicaltrials.gov/study/NCT04253964 with details) for more information.";
        let snippet = truncate_snippet(text, 70);
        assert!(snippet.chars().count() <= 70);
        assert!(!snippet.contains("(http"), "不得把 URL 与括号切一半：{snippet}");
    }

    #[test]
    fn normalizes_identifiers() {
        assert_eq!(
            normalize_doi(Some("https://doi.org/10.1056/NEJMoa1504627")),
            Some("10.1056/nejmoa1504627".to_string())
        );
        assert_eq!(normalize_pmid(Some("https://pubmed.ncbi.nlm.nih.gov/26028407")), Some("26028407".to_string()));
        assert_eq!(normalize_pmcid(Some("pmc-id: PMC11937135;")), Some("PMC11937135".to_string()));
        assert_eq!(normalize_pmcid(Some("https://www.ncbi.nlm.nih.gov/pmc/articles/4681400")), Some("PMC4681400".to_string()));
    }

    #[test]
    fn extracts_years() {
        assert_eq!(year_from_text("2025/03/25 00:00"), Some(2025));
        assert_eq!(year_from_text("2020-07-01"), Some(2020));
        assert_eq!(year_from_text("no year here"), None);
    }
}
