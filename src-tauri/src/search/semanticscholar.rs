//! Semantic Scholar（S2）适配器（v3 接入层免费源，key 可选）。
//!
//! 契约要点：
//! - 端点 `GET https://api.semanticscholar.org/graph/v1/paper/search`；
//! - 无 key 走共享池（约 1 req/s），有 `options.semanticscholar_key` 时加 `x-api-key`
//!   请求头——key 绝不进日志/URL/错误 detail；
//! - 速率：1 req/s → 相邻请求间隔 ≥1s（`util::Pacing`）；
//! - 重试：429 / 5xx / 超时重试，退避与 `Retry-After` 规则同 util；
//! - 429：`retryAfter`（响应体）或 `Retry-After`（头）优先，映射为
//!   `SourceState::RateLimited` + `retry_after_sec`；无 key 时说明「共享池限流，
//!   可配置 S2_API_KEY」；
//! - 许可：S2 不返回逐条许可，hit 的 license 记 Unknown；`openAccessPdf` 存在时
//!   在 sidecar.data_license 记 `open-access`（真实字段，不伪造 CC 码值）。
//!
//! 为什么不用 `util::send_with_retries`：S2 需要逐请求设置 `x-api-key` 头，而 util
//! 封装只接受 URL；私有 `send_get_with_headers` 复刻了同一套重试语义。

use std::time::{Duration, Instant};

use serde_json::Value;

use crate::search::types::{
    HitSidecar, LicenseCode, SearchHit, SearchOptions, SearchQuery, SourceId, SourceResult,
    SourceState, SourceStatus,
};
use crate::search::util::{self, Deadline, Pacing, RequestFailure};

const SEARCH_BASE: &str = "https://api.semanticscholar.org/graph/v1/paper/search";
/// 共享池约 1 req/s。
const RATE_INTERVAL: Duration = Duration::from_secs(1);
/// S2 `/paper/search` 的 limit 上限。
const LIMIT_MAX: usize = 100;
const FIELDS: &str = "title,year,abstract,externalIds,url,venue,citationCount,isRetracted,publicationDate,publicationTypes,openAccessPdf";
const SNIPPET_MAX_CHARS: usize = 320;
const TITLE_FALLBACK_CHARS: usize = 120;
const SOURCE_LABEL: &str = "Semantic Scholar";
const SOURCE_API_KEY_ENV_HINT: &str = "S2_API_KEY";

// ---------------------------------------------------------------------------
// 解析（纯函数，供适配器与集成测试共用）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct S2Page {
    pub total: Option<i64>,
    pub items: Vec<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum S2Error {
    Malformed(String),
}

/// 429 解析结果（响应体 `retryAfter` → 头 `Retry-After` 兜底，头优先）。
#[derive(Debug, Clone)]
pub struct S2RateLimit {
    pub retry_after_sec: Option<u64>,
    pub message: String,
    pub code: Option<String>,
}

pub fn parse_s2_429(body: &str, header_retry_after_sec: Option<u64>) -> S2RateLimit {
    let value: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let message = value
        .get("message")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .unwrap_or("Semantic Scholar 限流")
        .to_string();
    let code = value
        .get("code")
        .map(|raw| match raw {
            Value::String(text) => text.trim().to_string(),
            other => other.to_string(),
        })
        .filter(|text| !text.is_empty() && text != "\"\"");
    let body_retry_after = value
        .get("retryAfter")
        .or_else(|| value.get("retry_after"))
        .and_then(int_of)
        .and_then(|secs| u64::try_from(secs).ok());
    S2RateLimit {
        retry_after_sec: header_retry_after_sec.or(body_retry_after),
        message,
        code,
    }
}

fn int_of(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => number.as_i64(),
        Value::String(text) => text.trim().parse::<i64>().ok(),
        _ => None,
    }
}

/// 解析 `/paper/search` 响应。
pub fn parse_s2_response(body: &str) -> Result<S2Page, S2Error> {
    let value: Value = serde_json::from_str(body)
        .map_err(|error| S2Error::Malformed(format!("JSON 解析失败：{error}")))?;
    let total = value.get("total").and_then(int_of);
    let items = match value.get("data") {
        Some(Value::Array(items)) => items.clone(),
        Some(_) => return Err(S2Error::Malformed("data 不是数组".to_string())),
        None => {
            // 200 却带 message/code = 上游错误体；不能当 0 条。
            if value.get("message").is_some() || value.get("code").is_some() {
                let message = value
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("S2 返回错误体");
                return Err(S2Error::Malformed(format!("S2 错误响应：{message}")));
            }
            if total.unwrap_or(0) > 0 {
                return Err(S2Error::Malformed("有命中数但缺少 data".to_string()));
            }
            Vec::new()
        }
    };
    Ok(S2Page { total, items })
}

/// 单条 S2 记录归一化结果。
#[derive(Debug, Clone)]
pub struct S2Item {
    pub paper_id: String,
    pub title: String,
    pub year: Option<i32>,
    pub url: String,
    pub snippet: String,
    pub doi: Option<String>,
    pub pmid: Option<String>,
    pub journal: Option<String>,
    pub citation_count: Option<i64>,
    pub is_retracted: Option<bool>,
    pub data_license: Option<String>,
}

fn non_empty(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// 解析单条结果。缺 `paperId` 或标题时返回 Err（跳过该条）。
pub fn parse_s2_item(value: &Value) -> Result<S2Item, String> {
    let paper_id = value
        .get("paperId")
        .and_then(Value::as_str)
        .and_then(non_empty)
        .ok_or_else(|| "缺少 paperId".to_string())?;
    let raw_title = value
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .ok_or_else(|| "缺少 title".to_string())?;
    // 标题只 strip 一次；回退文案用原始标题，避免二次 strip 把正文 `<` 当标签。
    let title = util::strip_markup(raw_title);
    if title.is_empty() {
        return Err("title 为空".to_string());
    }
    let year = value
        .get("year")
        .and_then(|raw| match raw {
            Value::Number(number) => number.as_i64(),
            Value::String(text) => text.trim().parse::<i64>().ok(),
            _ => None,
        })
        .and_then(|year| i32::try_from(year).ok())
        .filter(|year| (1500..=2200).contains(year))
        .or_else(|| {
            value
                .get("publicationDate")
                .and_then(Value::as_str)
                .and_then(util::year_from_text)
        });
    let url = value
        .get("url")
        .and_then(Value::as_str)
        .and_then(non_empty)
        .unwrap_or_else(|| format!("https://www.semanticscholar.org/paper/{paper_id}"));
    let external_ids = value.get("externalIds");
    let doi = util::normalize_doi(
        external_ids
            .and_then(|ids| ids.get("DOI"))
            .and_then(Value::as_str),
    );
    let pmid = util::normalize_pmid(
        external_ids
            .and_then(|ids| ids.get("PubMed"))
            .and_then(Value::as_str),
    );
    let journal = value
        .get("venue")
        .and_then(Value::as_str)
        .and_then(non_empty);
    let citation_count = value.get("citationCount").and_then(int_of);
    let is_retracted = value.get("isRetracted").and_then(Value::as_bool);
    let data_license = value
        .get("openAccessPdf")
        .and_then(|pdf| pdf.get("url"))
        .and_then(Value::as_str)
        .and_then(non_empty)
        .map(|_| "open-access".to_string());

    // 摘要原始串直接交给 truncate_snippet（内部只 strip/解实体一次）。
    let raw_abstract = value
        .get("abstract")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty());
    let snippet = match raw_abstract {
        Some(raw_abstract) => {
            let snippet = util::truncate_snippet(raw_abstract, SNIPPET_MAX_CHARS);
            if snippet.is_empty() {
                fallback_snippet(raw_title)
            } else {
                snippet
            }
        }
        None => fallback_snippet(raw_title),
    };

    Ok(S2Item {
        paper_id,
        title,
        year,
        url,
        snippet,
        doi,
        pmid,
        journal,
        citation_count,
        is_retracted,
        data_license,
    })
}

/// 无摘要回退：标题前 120 字 + 明示「S2 无摘要」。
fn fallback_snippet(raw_title: &str) -> String {
    let title_prefix = util::first_chars(raw_title, TITLE_FALLBACK_CHARS);
    format!("{title_prefix}（S2 无摘要）")
}

/// 由归一化记录构造 `SearchHit` + `HitSidecar`。
pub fn hit_from_item(item: &S2Item, retrieved_at: &str) -> (SearchHit, HitSidecar) {
    let hit = SearchHit {
        source: SourceId::Semanticscholar,
        id: format!("semanticscholar:{}", item.paper_id),
        title: item.title.clone(),
        year: item.year,
        url: item.url.clone(),
        snippet: item.snippet.clone(),
        retrieved_at: retrieved_at.to_string(),
        // S2 检索接口不提供逐条许可 → Unknown（不伪造 CC 码值）。
        license: LicenseCode::Unknown,
    };
    let sidecar = HitSidecar {
        hit_id: hit.id.clone(),
        cluster_id: String::new(),
        doi: item.doi.clone(),
        pmid: item.pmid.clone(),
        pmcid: None,
        nct_id: None,
        authors_short: None,
        journal: item.journal.clone(),
        citation_count: item.citation_count,
        is_retracted: item.is_retracted,
        license_raw: None,
        license_inferred: Some(false),
        data_license: item.data_license.clone(),
    };
    (hit, sidecar)
}

// ---------------------------------------------------------------------------
// 检索式与 URL
// ---------------------------------------------------------------------------

/// S2 的 `query` 是自由文本，不做布尔拼接；`effective_query` 保留原文。
pub fn build_query(query: &SearchQuery) -> String {
    let text = query.text.trim();
    if text.is_empty() {
        "*".to_string()
    } else {
        text.to_string()
    }
}

fn search_url(base: &str, query: &str, limit: usize) -> Option<String> {
    let limit_value = limit.to_string();
    util::build_url(
        base,
        &[
            ("query", query),
            ("limit", limit_value.as_str()),
            ("fields", FIELDS),
        ],
    )
}

fn api_key(options: &SearchOptions) -> Option<&str> {
    options
        .semanticscholar_key
        .as_deref()
        .map(str::trim)
        .filter(|key| !key.is_empty())
}

fn humanize_seconds(seconds: u64) -> String {
    if seconds >= 3600 {
        format!("{} 小时 {} 分钟", seconds / 3600, (seconds % 3600) / 60)
    } else if seconds >= 60 {
        format!("{} 分 {} 秒", seconds / 60, seconds % 60)
    } else {
        format!("{seconds} 秒")
    }
}

fn rate_limited_status(
    failure: &RequestFailure,
    elapsed_ms: u64,
    has_key: bool,
) -> SourceStatus {
    let parsed = parse_s2_429(&failure.body, failure.retry_after_sec);
    let recovery = parsed
        .retry_after_sec
        .map(humanize_seconds)
        .unwrap_or_else(|| "恢复时间未知".to_string());
    let note = if has_key {
        format!("Semantic Scholar key 配额被限流，约 {recovery}后恢复")
    } else {
        format!(
            "Semantic Scholar 共享池限流（未配置 key），约 {recovery}后恢复；可配置 {SOURCE_API_KEY_ENV_HINT} 提高配额"
        )
    };
    let mut status = SourceStatus::failed(
        SourceId::Semanticscholar,
        SourceState::RateLimited,
        note,
    );
    status.hits = 0;
    status.hits_known = false;
    status.returned = 0;
    status.attempts = failure.attempts;
    status.elapsed_ms = elapsed_ms;
    status.http_status = failure.http_status.or(Some(429));
    status.retry_after_sec = parsed.retry_after_sec;
    status
}

// ---------------------------------------------------------------------------
// 带自定义请求头的 GET（复刻 util::send_with_retries 的重试语义）
// ---------------------------------------------------------------------------

enum SendError {
    Timeout,
    Network(String),
}

struct RawResponse {
    http_status: u16,
    retry_after_sec: Option<u64>,
    body: String,
}

fn classify_reqwest(error: reqwest::Error) -> SendError {
    if error.is_timeout() {
        SendError::Timeout
    } else {
        SendError::Network(error.to_string())
    }
}

fn retry_after_secs(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|text| text.trim().parse::<f64>().ok())
        .filter(|secs| secs.is_finite() && *secs >= 0.0)
        .map(|secs| secs.ceil() as u64)
}

async fn send_once(
    client: &reqwest::Client,
    url: &str,
    api_key: Option<&str>,
    timeout: Duration,
) -> Result<RawResponse, SendError> {
    let mut request = client.get(url);
    if let Some(api_key) = api_key {
        // key 只走请求头，绝不进 URL / 日志 / 错误 detail。
        request = request.header("x-api-key", api_key);
    }
    let future = async {
        let response = request.send().await.map_err(classify_reqwest)?;
        let http_status = response.status().as_u16();
        let retry_after_sec = retry_after_secs(response.headers());
        let body = response.text().await.map_err(classify_reqwest)?;
        Ok::<RawResponse, SendError>(RawResponse {
            http_status,
            retry_after_sec,
            body,
        })
    };
    match tokio::time::timeout(timeout, future).await {
        Ok(result) => result,
        Err(_) => Err(SendError::Timeout),
    }
}

fn summarize_body(body: &str) -> String {
    let collapsed = util::collapse_whitespace(&util::redact_text(body));
    if collapsed.chars().count() <= 300 {
        collapsed
    } else {
        let mut out: String = collapsed.chars().take(300).collect();
        out.push('…');
        out
    }
}

fn request_failure(
    kind: util::FailureKind,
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
        elapsed_ms: util::elapsed_ms(started),
    }
}

/// 带 `x-api-key`（可选）的 GET；重试策略与 `util::send_with_retries` 一致。
async fn send_get_with_headers(
    client: &reqwest::Client,
    url: &str,
    api_key: Option<&str>,
    deadline: &Deadline,
    max_retries: u32,
) -> Result<util::SendOutcome, RequestFailure> {
    let started = Instant::now();
    let mut attempts: u32 = 0;
    loop {
        attempts = attempts.saturating_add(1);
        let request_timeout = deadline.request_timeout();
        if request_timeout < Duration::from_millis(250) {
            return Err(request_failure(
                util::FailureKind::Timeout,
                attempts,
                None,
                None,
                "本次总预算不足，未再发出请求".to_string(),
                String::new(),
                started,
            ));
        }
        let can_retry = attempts <= max_retries;
        match send_once(client, url, api_key, request_timeout).await {
            Ok(raw) => {
                let status = raw.http_status;
                // 注意：日志只打 URL（不含 key），key 不写进任何字符串。
                log::info!(
                    "{SOURCE_LABEL} HTTP {status}（第 {attempts} 次，{}ms）：{}",
                    util::elapsed_ms(started),
                    util::redact_url(url)
                );
                if (200..300).contains(&status) {
                    return Ok(util::SendOutcome {
                        http_status: status,
                        body: raw.body,
                        retry_after_sec: raw.retry_after_sec,
                        attempts,
                        elapsed_ms: util::elapsed_ms(started),
                        rate_limit_remaining: None,
                        rate_limit_reset: None,
                    });
                }
                let kind = if status == 429 {
                    util::FailureKind::RateLimited
                } else if status == 401 || status == 403 {
                    util::FailureKind::AuthRequired
                } else if status == 408 {
                    util::FailureKind::Timeout
                } else if (500..600).contains(&status) {
                    util::FailureKind::ServerError
                } else {
                    util::FailureKind::ClientError
                };
                let mut retryable = matches!(
                    kind,
                    util::FailureKind::RateLimited
                        | util::FailureKind::ServerError
                        | util::FailureKind::Timeout
                );
                if status == 429 {
                    if let Some(secs) = raw.retry_after_sec {
                        if secs > util::RETRY_AFTER_CAP_SECS {
                            retryable = false;
                        }
                    }
                }
                if retryable && can_retry {
                    let backoff = util::backoff_delay(attempts - 1);
                    let delay = match raw.retry_after_sec {
                        Some(secs) if status == 429 => {
                            backoff.max(Duration::from_secs(secs.min(util::RETRY_AFTER_CAP_SECS)))
                        }
                        _ => backoff,
                    };
                    if deadline.remaining() > delay + Duration::from_millis(500) {
                        log::warn!(
                            "{SOURCE_LABEL} HTTP {status}，{}ms 后重试（第 {attempts}/{max_retries} 次重试）",
                            delay.as_millis()
                        );
                        tokio::time::sleep(delay).await;
                        continue;
                    }
                }
                return Err(request_failure(
                    kind,
                    attempts,
                    Some(status),
                    raw.retry_after_sec,
                    format!("HTTP {status}：{}", summarize_body(&raw.body)),
                    raw.body,
                    started,
                ));
            }
            Err(SendError::Timeout) => {
                if can_retry {
                    let delay = util::backoff_delay(attempts - 1);
                    if deadline.remaining() > delay + Duration::from_millis(500) {
                        log::warn!(
                            "{SOURCE_LABEL} 请求超时，{}ms 后重试（第 {attempts}/{max_retries} 次重试）",
                            delay.as_millis()
                        );
                        tokio::time::sleep(delay).await;
                        continue;
                    }
                }
                return Err(request_failure(
                    util::FailureKind::Timeout,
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
                    let delay = util::backoff_delay(attempts - 1);
                    if deadline.remaining() > delay + Duration::from_millis(500) {
                        log::warn!(
                            "{SOURCE_LABEL} 网络错误，{}ms 后重试（第 {attempts}/{max_retries} 次重试）",
                            delay.as_millis()
                        );
                        tokio::time::sleep(delay).await;
                        continue;
                    }
                }
                return Err(request_failure(
                    util::FailureKind::Network,
                    attempts,
                    None,
                    None,
                    util::redact_text(&summarize_body(&message)),
                    String::new(),
                    started,
                ));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 联网编排
// ---------------------------------------------------------------------------

fn schema_failure(note: String) -> RequestFailure {
    RequestFailure {
        kind: util::FailureKind::ClientError,
        attempts: 1,
        http_status: Some(200),
        retry_after_sec: None,
        detail: note,
        body: String::new(),
        elapsed_ms: 0,
    }
}

pub async fn search(
    client: &reqwest::Client,
    query: &SearchQuery,
    options: &SearchOptions,
) -> SourceResult {
    search_at(client, query, options, SEARCH_BASE).await
}

/// 测试/联调入口：`base` 可指向本地假服务端（生产只用 `search`）。
pub async fn search_at(
    client: &reqwest::Client,
    query: &SearchQuery,
    options: &SearchOptions,
    base: &str,
) -> SourceResult {
    let started = Instant::now();
    let deadline = Deadline::after(options.per_source_timeout);
    let mut pacing = Pacing::new(RATE_INTERVAL);
    let effective_query = build_query(query);
    let limit = options.limit_per_source.clamp(1, LIMIT_MAX);
    let key = api_key(options);
    let has_key = key.is_some();
    let retrieved_at = util::now_utc_rfc3339();

    let Some(url) = search_url(base, &effective_query, limit) else {
        let failure = schema_failure("S2 请求地址构造失败".to_string());
        let mut result = util::failure_result(SourceId::Semanticscholar, &failure, effective_query);
        result.status.elapsed_ms = util::elapsed_ms(started);
        return result;
    };

    pacing.wait().await;
    let outcome =
        match send_get_with_headers(client, &url, key, &deadline, options.max_retries).await {
            Ok(outcome) => outcome,
            Err(failure) => {
                let elapsed = util::elapsed_ms(started);
                if failure.kind == util::FailureKind::RateLimited {
                    return SourceResult {
                        status: rate_limited_status(&failure, elapsed, has_key),
                        effective_query,
                        hits: Vec::new(),
                        sidecars: Vec::new(),
                    };
                }
                if failure.kind == util::FailureKind::AuthRequired && has_key {
                    let mut status = SourceStatus::failed(
                        SourceId::Semanticscholar,
                        SourceState::AuthRequired,
                        format!(
                            "Semantic Scholar key 无效或未激活（HTTP {}）：去设置页更换 key，或留空使用共享池",
                            failure.http_status.unwrap_or(401)
                        ),
                    );
                    status.attempts = failure.attempts;
                    status.elapsed_ms = elapsed;
                    status.http_status = failure.http_status;
                    return SourceResult {
                        status,
                        effective_query,
                        hits: Vec::new(),
                        sidecars: Vec::new(),
                    };
                }
                let mut result = util::failure_result(
                    SourceId::Semanticscholar,
                    &failure,
                    effective_query.clone(),
                );
                result.status.elapsed_ms = elapsed;
                return result;
            }
        };

    let page = match parse_s2_response(&outcome.body) {
        Ok(page) => page,
        Err(S2Error::Malformed(message)) => {
            let failure = schema_failure(format!("S2 结构变化：{message}"));
            let mut result = util::failure_result(
                SourceId::Semanticscholar,
                &failure,
                effective_query.clone(),
            );
            result.status.attempts = outcome.attempts;
            result.status.elapsed_ms = util::elapsed_ms(started);
            result.status.http_status = Some(outcome.http_status);
            return result;
        }
    };

    let mut hits: Vec<SearchHit> = Vec::new();
    let mut sidecars: Vec<HitSidecar> = Vec::new();
    let mut skipped = 0usize;
    for value in &page.items {
        match parse_s2_item(value) {
            Ok(item) => {
                let (hit, sidecar) = hit_from_item(&item, &retrieved_at);
                hits.push(hit);
                sidecars.push(sidecar);
            }
            Err(reason) => {
                skipped += 1;
                log::warn!("{SOURCE_LABEL} 跳过 1 条：{reason}");
            }
        }
    }

    // 有 data 却一条都没解析出来 → 结构变化，不能当 0 条。
    if !page.items.is_empty() && hits.is_empty() {
        let failure = schema_failure(format!(
            "S2 返回 {} 条记录但均缺少 paperId/标题，判定结构变化",
            page.items.len()
        ));
        let mut result = util::failure_result(
            SourceId::Semanticscholar,
            &failure,
            effective_query.clone(),
        );
        result.status.attempts = outcome.attempts;
        result.status.elapsed_ms = util::elapsed_ms(started);
        result.status.http_status = Some(outcome.http_status);
        return result;
    }

    let returned = hits.len();
    let mut status = SourceStatus::new(SourceId::Semanticscholar);
    // 有命中数却一条 data 都没有 = 结构变化，不能当 Empty。
    status.state = if !page.items.is_empty() {
        SourceState::Ok
    } else if page.total.unwrap_or(0) > 0 {
        SourceState::SchemaChanged
    } else {
        SourceState::Empty
    };
    status.hits = page.total.unwrap_or(returned as i64);
    status.hits_known = page.total.is_some();
    status.returned = returned;
    status.attempts = outcome.attempts;
    status.elapsed_ms = util::elapsed_ms(started);
    status.http_status = Some(outcome.http_status);
    let mut note = format!("query 检索；limit={limit}");
    if !has_key {
        note.push_str(&format!("；无 key，走共享池（可配置 {SOURCE_API_KEY_ENV_HINT}）"));
    }
    if skipped > 0 {
        note.push_str(&format!("；跳过 {skipped} 条缺 paperId/标题记录"));
    }
    if status.state == SourceState::SchemaChanged {
        note = format!(
            "S2 报告 {} 条命中但未返回 data，判定结构变化",
            page.total.unwrap_or(0)
        );
    }
    status.note = Some(note);

    log::info!(
        "{SOURCE_LABEL} 完成：命中 {}，返回 {returned} 条，状态 {:?}，{}ms",
        status.hits,
        status.state,
        util::elapsed_ms(started)
    );

    SourceResult {
        status,
        effective_query,
        hits,
        sidecars,
    }
}
