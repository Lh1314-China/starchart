//! Crossref 适配器（v3 接入层免费源，无需 key）。
//!
//! 契约要点：
//! - 端点 `GET https://api.crossref.org/works`，用 `query.bibliographic` 做书目检索；
//! - 礼貌池（polite pool）：配置 `options.email` 时带 `mailto` query 参数与
//!   `starchart/0.2 (mailto:...)` User-Agent；日志里邮箱打码，不打印原文；
//! - 速率：礼貌池约 5 req/s → 相邻请求间隔 ≥200ms（`util::Pacing`）；
//! - 重试：429 / 5xx / 超时重试，退避与 `Retry-After` 上限规则同 `util`（4xx 不重试）；
//! - 许可：Crossref 的 `license[]` 是授权 URL 列表，按 creativecommons 路径推断
//!   `LicenseCode`（by → CcBy、by-nc → CcByNc、by-nc-nd → CcByNcNd、cc0 → Cc0，
//!   其他/缺失 → Unknown），URL 原样写进 `sidecar.license_raw` / `sidecar.data_license`；
//! - `type`（work_type）在 `HitSidecar` 里没有对应字段，只汇总进状态说明，不硬塞字段。
//!
//! 为什么不用 `util::send_with_retries`：礼貌池的 User-Agent 必须逐请求设置，而 util
//! 的封装只接受 URL。这里用私有 `send_get_with_headers` 复刻同一套重试语义
//! （超时/网络/429/5xx 可重试，`Retry-After` 优先、超过 120s 不等待，1s→3s±20% 抖动），
//! 其余（URL 编码、退避、失败映射、截断、实体解码、脱敏）继续复用 `util`。

use std::time::{Duration, Instant};

use serde_json::Value;

use crate::search::types::{
    HitSidecar, LicenseCode, SearchHit, SearchOptions, SearchQuery, SourceId, SourceResult, SourceState,
    SourceStatus,
};
use crate::search::util::{self, Deadline, Pacing, RequestFailure};

const SEARCH_BASE: &str = "https://api.crossref.org/works";
/// 礼貌池 5 req/s。
const RATE_INTERVAL: Duration = Duration::from_millis(200);
/// Crossref `rows` 上限（服务端上限 1000）。
const ROWS_MAX: usize = 1000;
const SELECT_FIELDS: &str =
    "DOI,title,author,issued,container-title,abstract,URL,license,type,published";
const SNIPPET_MAX_CHARS: usize = 320;
const TITLE_FALLBACK_CHARS: usize = 120;
const SOURCE_LABEL: &str = "Crossref";
/// 礼貌池 UA 版本号（与任务契约一致：`starchart/0.2`）。
const USER_AGENT_PREFIX: &str = "starchart/0.2";

// ---------------------------------------------------------------------------
// 解析（纯函数，供适配器与集成测试共用）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct CrossrefPage {
    /// `message.total-results`；标记该源报告的总命中数。
    pub total_results: Option<i64>,
    /// 保持原始 JSON 值，便于单测逐条调用 `parse_crossref_item`。
    pub items: Vec<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CrossrefError {
    Malformed(String),
}

/// 解析 `works?query.bibliographic=...` 响应。
///
/// Crossref 参数错误时也可能返回 HTTP 200 + `status: "failed"`，必须校验体内状态。
pub fn parse_crossref_response(body: &str) -> Result<CrossrefPage, CrossrefError> {
    let value: Value = serde_json::from_str(body)
        .map_err(|error| CrossrefError::Malformed(format!("JSON 解析失败：{error}")))?;
    if let Some(status) = value.get("status").and_then(Value::as_str) {
        if !status.eq_ignore_ascii_case("ok") {
            return Err(CrossrefError::Malformed(format!(
                "Crossref 返回 status={status}"
            )));
        }
    }
    let message = value
        .get("message")
        .ok_or_else(|| CrossrefError::Malformed("缺少 message".to_string()))?;
    let total_results = message.get("total-results").and_then(int_of);
    let items = match message.get("items") {
        Some(Value::Array(items)) => items.clone(),
        Some(_) => {
            return Err(CrossrefError::Malformed(
                "message.items 不是数组".to_string(),
            ))
        }
        None => {
            // 0 条时允许 items 缺失；有命中数却缺列表才算结构变化。
            if total_results.unwrap_or(0) > 0 {
                return Err(CrossrefError::Malformed(
                    "有命中数但缺少 message.items".to_string(),
                ));
            }
            Vec::new()
        }
    };
    Ok(CrossrefPage {
        total_results,
        items,
    })
}

/// 单条 Crossref 记录归一化结果。
#[derive(Debug, Clone)]
pub struct CrossrefItem {
    /// 已归一化 DOI（小写、无 URL 前缀）。
    pub doi: String,
    pub title: String,
    pub year: Option<i32>,
    pub journal: Option<String>,
    pub authors_short: Option<String>,
    pub license: LicenseCode,
    pub license_url: Option<String>,
    pub snippet: String,
    pub work_type: Option<String>,
}

fn int_of(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => number.as_i64(),
        Value::String(text) => text.trim().parse::<i64>().ok(),
        _ => None,
    }
}

/// 取字段里的第一个非空字符串；兼容字符串与字符串数组两种 Crossref 写法。
fn first_string(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(text) => non_empty(text),
        Value::Array(items) => items
            .iter()
            .filter_map(Value::as_str)
            .find_map(non_empty),
        _ => None,
    }
}

fn non_empty(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// 从 Crossref 的 `{ "date-parts": [[2024, 9, 14]] }` 里取年份。
fn year_from_date(value: Option<&Value>) -> Option<i32> {
    let parts = value?.get("date-parts")?.as_array()?;
    let first = parts.first()?.as_array()?;
    let year = first.first()?;
    let parsed = match year {
        Value::Number(number) => number.as_i64(),
        Value::String(text) => text.trim().parse::<i64>().ok(),
        _ => None,
    }?;
    let parsed = i32::try_from(parsed).ok()?;
    if (1500..=2200).contains(&parsed) {
        Some(parsed)
    } else {
        None
    }
}

/// Crossref `license[]` 的 URL → `LicenseCode`。
///
/// 真实 URL 形如 `https://creativecommons.org/licenses/by-nc-nd/4.0`、
/// `https://www.elsevier.com/tdm/userlicense/1.0/`；非 CC 授权按 Unknown 处理。
pub fn license_from_url(raw: Option<&str>) -> LicenseCode {
    let Some(raw) = raw.map(str::trim).filter(|url| !url.is_empty()) else {
        return LicenseCode::Unknown;
    };
    let lower = raw.to_lowercase();
    if lower.contains("publicdomain/zero") || lower.contains("/cc0") || lower.contains("cc0-") {
        LicenseCode::Cc0
    } else if lower.contains("by-nc-nd") {
        LicenseCode::CcByNcNd
    } else if lower.contains("by-nc") {
        LicenseCode::CcByNc
    } else if lower.contains("/by/") || lower.contains("licenses/by/") || lower.contains("cc-by") {
        LicenseCode::CcBy
    } else {
        LicenseCode::Unknown
    }
}

/// 从 `license[]` 里取第一个非空 URL。
fn first_license_url(licenses: Option<&Value>) -> Option<String> {
    let entries = match licenses? {
        Value::Array(entries) => entries.clone(),
        Value::Object(_) => vec![licenses?.clone()],
        _ => return None,
    };
    entries.iter().find_map(|entry| {
        entry
            .get("URL")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|url| !url.is_empty())
            .map(str::to_string)
    })
}

/// 拼作者短列表：`Xu Y, Shen H, et al.`（复用 util 的 2+ 人缩写规则）。
fn authors_short(value: Option<&Value>) -> Option<String> {
    let authors = value?.as_array()?;
    let mut names: Vec<String> = Vec::new();
    for author in authors {
        let family = author.get("family").and_then(Value::as_str).map(str::trim);
        if let Some(family) = family.filter(|family| !family.is_empty()) {
            let initials: String = author
                .get("given")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .split_whitespace()
                .filter_map(|word| word.chars().next())
                .collect();
            if initials.is_empty() {
                names.push(family.to_string());
            } else {
                names.push(format!("{family} {initials}"));
            }
        } else if let Some(full) = author.get("name").and_then(Value::as_str) {
            if let Some(full) = non_empty(full) {
                names.push(full);
            }
        }
    }
    if names.is_empty() {
        None
    } else {
        util::short_authors(&names.join(", "))
    }
}

/// 解析单条结果。缺 DOI 或标题时返回 Err（主键/必要字段无法构造，跳过该条）。
pub fn parse_crossref_item(value: &Value) -> Result<CrossrefItem, String> {
    let doi = util::normalize_doi(value.get("DOI").and_then(Value::as_str))
        .ok_or_else(|| "缺少或无法归一化 DOI".to_string())?;
    let raw_title = first_string(value.get("title")).ok_or_else(|| "缺少 title".to_string())?;
    // 标题只 strip 一次；后面的标题回退用 raw_title，避免二次 strip 把正文里的 `<` 当标签。
    let title = util::strip_markup(&raw_title);
    if title.is_empty() {
        return Err("title 为空".to_string());
    }
    let year = year_from_date(value.get("issued"))
        .or_else(|| year_from_date(value.get("published")))
        .or_else(|| year_from_date(value.get("published-print")))
        .or_else(|| year_from_date(value.get("published-online")));
    let journal = first_string(value.get("container-title"));
    let authors_short = authors_short(value.get("author"));
    let license_url = first_license_url(value.get("license"));
    let license = license_from_url(license_url.as_deref());
    let work_type = value
        .get("type")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string);

    // 摘要可能是 JATS（`<jats:p>…</jats:p>`）。原始串直接交给 truncate_snippet：
    // 它内部先剥标签、再解实体、再按句界截断（只做一次）。先 strip 再 truncate 会
    // 二次解码，把正文里的 `<` 当标签起点。
    let raw_abstract = value
        .get("abstract")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty());
    let snippet = match raw_abstract {
        Some(raw_abstract) => {
            let snippet = util::truncate_snippet(raw_abstract, SNIPPET_MAX_CHARS);
            if snippet.is_empty() {
                fallback_snippet(&raw_title)
            } else {
                snippet
            }
        }
        None => fallback_snippet(&raw_title),
    };

    Ok(CrossrefItem {
        doi,
        title,
        year,
        journal,
        authors_short,
        license,
        license_url,
        snippet,
        work_type,
    })
}

fn fallback_snippet(raw_title: &str) -> String {
    let title_prefix = util::first_chars(raw_title, TITLE_FALLBACK_CHARS);
    format!("{title_prefix}（Crossref 无摘要）")
}

/// 由归一化记录构造 `SearchHit` + `HitSidecar`。
pub fn hit_from_item(item: &CrossrefItem, retrieved_at: &str) -> (SearchHit, HitSidecar) {
    let hit = SearchHit {
        source: SourceId::Crossref,
        id: format!("crossref:{}", item.doi),
        title: item.title.clone(),
        year: item.year,
        url: format!("https://doi.org/{}", item.doi),
        snippet: item.snippet.clone(),
        retrieved_at: retrieved_at.to_string(),
        license: item.license,
    };
    let sidecar = HitSidecar {
        hit_id: hit.id.clone(),
        cluster_id: String::new(),
        doi: Some(item.doi.clone()),
        pmid: None,
        pmcid: None,
        nct_id: None,
        authors_short: item.authors_short.clone(),
        journal: item.journal.clone(),
        citation_count: None,
        is_retracted: None,
        // `license_raw` 保留原始授权 URL；`data_license` 也放 URL（Crossref 没有
        // 独立的「数据许可」字段，这里不伪造码值，见模块注释）。
        license_raw: item.license_url.clone(),
        license_inferred: Some(item.license_url.is_some()),
        data_license: item.license_url.clone(),
    };
    (hit, sidecar)
}

// ---------------------------------------------------------------------------
// 检索式与 URL
// ---------------------------------------------------------------------------

/// Crossref 的 `query.bibliographic` 是单条书目检索串：不拼同义词（会稀释相关性），
/// 也不拼时间窗（`filter=from-pub-date` 未接入，见回执「已知缺口」）。
pub fn build_query(query: &SearchQuery) -> String {
    let text = query.text.trim();
    if text.is_empty() {
        "*".to_string()
    } else {
        text.to_string()
    }
}

fn search_url(base: &str, query: &str, rows: usize, mailto: &str) -> Option<String> {
    let rows_value = rows.to_string();
    let mut params: Vec<(&str, &str)> = vec![
        ("query.bibliographic", query),
        ("rows", rows_value.as_str()),
        ("select", SELECT_FIELDS),
    ];
    if !mailto.is_empty() {
        params.push(("mailto", mailto));
    }
    util::build_url(base, &params)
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
    user_agent: Option<&str>,
    timeout: Duration,
) -> Result<RawResponse, SendError> {
    let mut request = client.get(url);
    if let Some(user_agent) = user_agent {
        request = request.header(reqwest::header::USER_AGENT, user_agent);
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

/// 日志用 URL：`mailto=` 打码 + 通用 `api_key=` 脱敏（邮箱属于个人数据，别进日志）。
fn log_url(url: &str) -> String {
    let mut out = String::with_capacity(url.len());
    let mut rest = url;
    while let Some(position) = rest.find("mailto=") {
        out.push_str(&rest[..position + "mailto=".len()]);
        let after = &rest[position + "mailto=".len()..];
        let end = after.find('&').unwrap_or(after.len());
        out.push_str("****");
        rest = &after[end..];
    }
    out.push_str(rest);
    util::redact_url(&out)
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

/// 带 User-Agent 的 GET；重试策略与 `util::send_with_retries` 一致。
async fn send_get_with_headers(
    client: &reqwest::Client,
    url: &str,
    user_agent: Option<&str>,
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
        match send_once(client, url, user_agent, request_timeout).await {
            Ok(raw) => {
                let status = raw.http_status;
                log::info!(
                    "{SOURCE_LABEL} HTTP {status}（第 {attempts} 次，{}ms）：{}",
                    util::elapsed_ms(started),
                    log_url(url)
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
                            "{SOURCE_LABEL} HTTP {status}，{}ms 后重试（第 {attempts}/{max_retries} 次重试）：{}",
                            delay.as_millis(),
                            log_url(url)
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

/// `work-type` 汇总（`HitSidecar` 没有 work_type 字段，只能进状态说明）。
fn type_summary(items: &[Value]) -> Option<String> {
    let mut counts: Vec<(String, usize)> = Vec::new();
    for item in items {
        let Some(work_type) = item.get("type").and_then(Value::as_str) else {
            continue;
        };
        match counts.iter_mut().find(|(name, _)| name == work_type) {
            Some((_, count)) => *count += 1,
            None => counts.push((work_type.to_string(), 1)),
        }
    }
    if counts.is_empty() {
        return None;
    }
    counts.sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(&right.0)));
    Some(
        counts
            .iter()
            .map(|(name, count)| format!("{name}={count}"))
            .collect::<Vec<_>>()
            .join("，"),
    )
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
    let rows = options.limit_per_source.clamp(1, ROWS_MAX);
    let mailto = options.email.trim().to_string();
    let retrieved_at = util::now_utc_rfc3339();

    let Some(url) = search_url(base, &effective_query, rows, &mailto) else {
        let failure = schema_failure("Crossref 请求地址构造失败".to_string());
        let mut result = util::failure_result(SourceId::Crossref, &failure, effective_query);
        result.status.elapsed_ms = util::elapsed_ms(started);
        return result;
    };

    // 礼貌池 UA 只在本请求生效；默认客户端 UA（StarChart/0.2.0）保持不变。
    let user_agent = if mailto.is_empty() {
        None
    } else {
        Some(format!("{USER_AGENT_PREFIX} (mailto:{mailto})"))
    };

    pacing.wait().await;
    let outcome = match send_get_with_headers(
        client,
        &url,
        user_agent.as_deref(),
        &deadline,
        options.max_retries,
    )
    .await
    {
        Ok(outcome) => outcome,
        Err(failure) => {
            let mut result =
                util::failure_result(SourceId::Crossref, &failure, effective_query.clone());
            result.status.elapsed_ms = util::elapsed_ms(started);
            return result;
        }
    };

    let page = match parse_crossref_response(&outcome.body) {
        Ok(page) => page,
        Err(CrossrefError::Malformed(message)) => {
            let failure = schema_failure(format!("Crossref 结构变化：{message}"));
            let mut result =
                util::failure_result(SourceId::Crossref, &failure, effective_query.clone());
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
        match parse_crossref_item(value) {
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

    // 有条目却一条都没解析出来 = 字段名/结构变了，不能当 0 条成功（B1 §5.4）。
    if !page.items.is_empty() && hits.is_empty() {
        let failure = schema_failure(format!(
            "Crossref 返回 {} 条记录但均缺少 DOI/标题，判定结构变化",
            page.items.len()
        ));
        let mut result =
            util::failure_result(SourceId::Crossref, &failure, effective_query.clone());
        result.status.attempts = outcome.attempts;
        result.status.elapsed_ms = util::elapsed_ms(started);
        result.status.http_status = Some(outcome.http_status);
        return result;
    }

    let returned = hits.len();
    let mut status = SourceStatus::new(SourceId::Crossref);
    // 有命中数却一条 items 都没有 = 结构变化，不能当 Empty。
    status.state = if !page.items.is_empty() {
        SourceState::Ok
    } else if page.total_results.unwrap_or(0) > 0 {
        SourceState::SchemaChanged
    } else {
        SourceState::Empty
    };
    status.hits = page.total_results.unwrap_or(returned as i64);
    status.hits_known = page.total_results.is_some();
    status.returned = returned;
    status.attempts = outcome.attempts;
    status.elapsed_ms = util::elapsed_ms(started);
    status.http_status = Some(outcome.http_status);
    let mut note = format!("query.bibliographic；rows={rows}");
    if let Some(types) = type_summary(&page.items) {
        note.push_str(&format!("；work-type: {types}"));
    }
    if skipped > 0 {
        note.push_str(&format!("；跳过 {skipped} 条缺 DOI/标题记录"));
    }
    if !mailto.is_empty() {
        note.push_str("；礼貌池 mailto 已配置");
    }
    if status.state == SourceState::SchemaChanged {
        note = format!(
            "Crossref 报告 {} 条命中但未返回 items，判定结构变化",
            page.total_results.unwrap_or(0)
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
