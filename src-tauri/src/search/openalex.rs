//! OpenAlex 适配器（search / enrich-only 两模式，B1 §2.4）。
//!
//! - **有 key**：`/works?search=…` 参与检索计数（mode=search）；
//! - **无 key**：**不**调用检索端点（会直接 429 daily_budget），只由 `enrich()` 对其它源
//!   已命中的条目按 DOI/PMID 单条反查，补引用数 / 撤稿标记（mode=enrich-only，不计命中数）。
//!
//! 坑位处理：
//! - `abstract_inverted_index` 必须按 position 排序重建；失败降级兜底文案并记 `abstract_rebuild_failed`；
//! - 429 按体内 `reason` 分支：`requests_per_second` 可重试，`daily_budget` 不重试；
//! - 403 `key_not_activated` → `auth_required`；
//! - key 只允许脱敏成后 4 位后进日志。

use std::time::{Duration, Instant};

use serde_json::Value;

use crate::search::types::{
    HitSidecar, LicenseCode, SearchHit, SearchOptions, SearchQuery, SourceId, SourceResult, SourceState,
    SourceStatus,
};
use crate::search::util::{self, Deadline, Pacing, RequestFailure, Retry429};

const WORKS_BASE: &str = "https://api.openalex.org/works";
const ORIGIN: &str = "https://api.openalex.org";
/// 工程上按 1 请求/秒起步（B1 §2.4 / 任务书）。
const RATE_INTERVAL: Duration = Duration::from_secs(1);
const PER_PAGE_MAX: usize = 100;
const SNIPPET_MAX_CHARS: usize = 320;
const TITLE_FALLBACK_CHARS: usize = 120;
/// enrich 最多反查 30 条（任务书）。
const ENRICH_MAX: usize = 30;
const DATA_LICENSE: &str = "cc0-1.0";
const SOURCE_LABEL: &str = "OpenAlex";

// ---------------------------------------------------------------------------
// 解析（纯函数）
// ---------------------------------------------------------------------------

/// 单条 work 归一化结果。
#[derive(Debug, Clone)]
pub struct OpenalexWork {
    /// 去掉 URL 前缀的 Work ID，如 `W2156353875`。
    pub work_id: String,
    pub doi: Option<String>,
    pub title: String,
    pub year: Option<i32>,
    pub url: String,
    pub license: LicenseCode,
    pub license_raw: Option<String>,
    pub citation_count: Option<i64>,
    pub is_retracted: Option<bool>,
    /// 重建后的摘要正文（倒排索引失败时为 None）。
    pub abstract_text: Option<String>,
    /// 倒排索引存在但重建失败。
    pub abstract_rebuild_failed: bool,
    pub journal: Option<String>,
    pub pmid: Option<String>,
    pub pmcid: Option<String>,
    pub authors_short: Option<String>,
}

fn string_field(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

fn i64_of(raw: Option<&Value>) -> Option<i64> {
    match raw? {
        Value::Number(number) => number.as_i64(),
        Value::String(text) => text.trim().parse::<i64>().ok(),
        _ => None,
    }
}

/// 从 `https://openalex.org/W2156353875` 里取 `W2156353875`。
pub fn work_id_from_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    let tail = trimmed.rsplit('/').next().unwrap_or(trimmed);
    if tail.is_empty() {
        None
    } else {
        Some(tail.to_string())
    }
}

/// 按 `position` 重建 `abstract_inverted_index`（B1 §2.4 坑 2）。
///
/// 必须严格覆盖 0..=max(position)：位置缺失或重复都判失败，**不许**按 key 顺序硬拼。
pub fn rebuild_abstract(index: &Value) -> Result<String, String> {
    let map = index
        .as_object()
        .ok_or_else(|| "abstract_inverted_index 不是对象".to_string())?;
    if map.is_empty() {
        return Err("abstract_inverted_index 为空".to_string());
    }
    let mut max_position: Option<usize> = None;
    let mut pairs: Vec<(usize, &str)> = Vec::new();
    for (word, positions) in map {
        let positions = positions
            .as_array()
            .ok_or_else(|| format!("词 {word} 的位置不是数组"))?;
        if positions.is_empty() {
            return Err(format!("词 {word} 没有位置"));
        }
        for position in positions {
            let position = position
                .as_u64()
                .ok_or_else(|| format!("词 {word} 的位置不是非负整数"))? as usize;
            if position > 1_000_000 {
                return Err(format!("词 {word} 的位置异常：{position}"));
            }
            max_position = Some(max_position.map_or(position, |current| current.max(position)));
            pairs.push((position, word.as_str()));
        }
    }
    let total = max_position.ok_or_else(|| "倒排索引没有位置".to_string())? + 1;
    if total != pairs.len() {
        return Err(format!(
            "位置不连续：0..={} 共 {total} 个位置，但只有 {} 个词项",
            total - 1,
            pairs.len()
        ));
    }
    pairs.sort_by_key(|(position, _)| *position);
    let mut slots: Vec<Option<&str>> = vec![None; total];
    for (position, word) in pairs {
        if slots[position].is_some() {
            return Err(format!("位置 {position} 重复"));
        }
        slots[position] = Some(word);
    }
    let mut words: Vec<&str> = Vec::with_capacity(total);
    for slot in slots {
        words.push(slot.ok_or_else(|| "摘要位置缺失".to_string())?);
    }
    Ok(words.join(" "))
}

/// 解析单条 work（`/works/{id}` 或 `/works?search=` 数组元素）。
pub fn parse_openalex_work(value: &Value) -> Result<OpenalexWork, String> {
    let work_id = value
        .get("id")
        .and_then(Value::as_str)
        .and_then(work_id_from_url)
        .ok_or_else(|| "缺少 id".to_string())?;
    let doi = util::normalize_doi(value.get("doi").and_then(Value::as_str));
    let title = string_field(value, "title")
        .or_else(|| string_field(value, "display_name"))
        .map(|title| util::strip_markup(&title))
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| format!("OpenAlex 记录 {work_id}"));
    let year = i64_of(value.get("publication_year")).map(|year| year as i32);
    let journal = value
        .pointer("/primary_location/source/display_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .or_else(|| value.pointer("/host_venue/display_name").and_then(Value::as_str).map(str::to_string));
    let license_raw = value
        .pointer("/primary_location/license")
        .and_then(Value::as_str)
        .map(str::to_string);
    let (license, license_raw) = LicenseCode::from_raw(license_raw.as_deref(), SourceId::Openalex);
    let citation_count = i64_of(value.get("cited_by_count"));
    let is_retracted = value.get("is_retracted").and_then(Value::as_bool);
    let pmid = util::normalize_pmid(value.pointer("/ids/pmid").and_then(Value::as_str));
    let pmcid = util::normalize_pmcid(value.pointer("/ids/pmcid").and_then(Value::as_str));
    let authors_short = value
        .get("authorships")
        .and_then(Value::as_array)
        .map(|authors| {
            authors
                .iter()
                .filter_map(|author| author.pointer("/author/display_name").and_then(Value::as_str))
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .collect::<Vec<&str>>()
                .join(", ")
        })
        .and_then(|raw| util::short_authors(&raw));

    let mut abstract_text = None;
    let mut abstract_rebuild_failed = false;
    if let Some(index) = value.get("abstract_inverted_index") {
        if !index.is_null() {
            match rebuild_abstract(index) {
                Ok(text) if !text.trim().is_empty() => abstract_text = Some(text),
                Ok(_) => abstract_rebuild_failed = true,
                Err(_) => abstract_rebuild_failed = true,
            }
        }
    }

    let url = match doi.as_deref() {
        Some(doi) => format!("https://doi.org/{doi}"),
        None => format!("https://openalex.org/{work_id}"),
    };

    Ok(OpenalexWork {
        work_id,
        doi,
        title,
        year,
        url,
        license,
        license_raw,
        citation_count,
        is_retracted,
        abstract_text,
        abstract_rebuild_failed,
        journal,
        pmid,
        pmcid,
        authors_short,
    })
}

/// 兜底文案（B1 §3.3）：`标题 ｜ 期刊 ｜ 被引 8821`。
pub fn fallback_snippet(work: &OpenalexWork) -> String {
    let mut parts: Vec<String> = vec![util::first_chars(&work.title, TITLE_FALLBACK_CHARS)];
    if let Some(journal) = work.journal.as_deref().filter(|journal| !journal.is_empty()) {
        parts.push(journal.to_string());
    }
    if let Some(citation_count) = work.citation_count {
        parts.push(format!("被引 {citation_count}"));
    }
    let composed = parts
        .into_iter()
        .filter(|part| !part.trim().is_empty())
        .collect::<Vec<String>>()
        .join(" ｜ ");
    if composed.trim().is_empty() {
        format!("OpenAlex 记录 {}", work.work_id)
    } else {
        composed
    }
}

/// 由归一化 work 构造 `SearchHit` + `HitSidecar`。
pub fn hit_from_work(work: &OpenalexWork, retrieved_at: &str) -> (SearchHit, HitSidecar) {
    let snippet = match work.abstract_text.as_deref() {
        Some(text) if !text.trim().is_empty() => util::truncate_snippet(text, SNIPPET_MAX_CHARS),
        _ => util::truncate_snippet(&fallback_snippet(work), SNIPPET_MAX_CHARS),
    };
    let hit = SearchHit {
        source: SourceId::Openalex,
        id: format!("openalex:{}", work.work_id),
        title: work.title.clone(),
        year: work.year,
        url: work.url.clone(),
        snippet,
        retrieved_at: retrieved_at.to_string(),
        license: work.license,
    };
    let sidecar = HitSidecar {
        hit_id: hit.id.clone(),
        cluster_id: String::new(),
        doi: work.doi.clone(),
        pmid: work.pmid.clone(),
        pmcid: work.pmcid.clone(),
        nct_id: None,
        authors_short: work.authors_short.clone(),
        journal: work.journal.clone(),
        citation_count: work.citation_count,
        is_retracted: work.is_retracted,
        license_raw: work.license_raw.clone(),
        license_inferred: Some(false),
        data_license: Some(DATA_LICENSE.to_string()),
    };
    (hit, sidecar)
}

/// 429 解析结果。
#[derive(Debug, Clone)]
pub struct Openalex429 {
    pub reason: String,
    pub retry_after_sec: Option<u64>,
    pub retryable: bool,
    pub message: String,
}

/// 解析 OpenAlex 的 429 响应体（`reason` / `retryAfter`），header 优先。
pub fn parse_openalex_429(body: &str, header_retry_after_sec: Option<u64>) -> Openalex429 {
    let value: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let reason = value
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    let message = value
        .get("message")
        .and_then(Value::as_str)
        .or_else(|| value.get("error").and_then(Value::as_str))
        .unwrap_or("OpenAlex 限流")
        .to_string();
    let body_retry_after = value
        .get("retryAfter")
        .or_else(|| value.get("retry_after"))
        .and_then(|raw| match raw {
            Value::Number(number) => number.as_u64(),
            Value::String(text) => text.trim().parse::<u64>().ok(),
            _ => None,
        });
    let retry_after_sec = header_retry_after_sec.or(body_retry_after);
    // daily_budget 重试无意义；其余「重查询」限流也不会因为立刻重试而恢复。
    let retryable = matches!(reason.as_str(), "" | "requests_per_second");
    Openalex429 {
        reason,
        retry_after_sec,
        retryable,
        message,
    }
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

/// 把 429 落成 `SourceStatus`（供适配器与单测共用）。
pub fn openalex_429_status(
    body: &str,
    header_retry_after_sec: Option<u64>,
    attempts: u32,
    elapsed_ms: u64,
) -> SourceStatus {
    let parsed = parse_openalex_429(body, header_retry_after_sec);
    let recovery = parsed
        .retry_after_sec
        .map(humanize_seconds)
        .unwrap_or_else(|| "恢复时间未知".to_string());
    let note = match parsed.reason.as_str() {
        "daily_budget" => format!(
            "每日免费预算耗尽（reason=daily_budget），约 {recovery}后恢复；本次引用数与撤稿标记缺失"
        ),
        "requests_per_second" => format!(
            "每秒请求数超限（reason=requests_per_second），约 {recovery}后恢复"
        ),
        other if other.is_empty() => format!("检索端点被限流，约 {recovery}后恢复"),
        other => format!("检索端点被限流（reason={other}），约 {recovery}后恢复"),
    };
    let mut status = SourceStatus::failed(SourceId::Openalex, SourceState::RateLimited, note);
    status.hits = 0;
    status.hits_known = false;
    status.returned = 0;
    status.attempts = attempts;
    status.elapsed_ms = elapsed_ms;
    status.http_status = Some(429);
    status.retry_after_sec = parsed.retry_after_sec;
    status.mode = "search".to_string();
    status
}

fn classify_429(body: &str) -> Retry429 {
    if parse_openalex_429(body, None).retryable {
        Retry429::Retry
    } else {
        Retry429::NoRetry
    }
}

// ---------------------------------------------------------------------------
// 检索式与 URL
// ---------------------------------------------------------------------------

/// 构造 `/works?search=` 的检索式：原问句 + 同义词（OpenAlex 的 search 是全文检索）。
pub fn build_query(query: &SearchQuery) -> String {
    let text = query.text.trim();
    let mut parts: Vec<&str> = Vec::new();
    if !text.is_empty() {
        parts.push(text);
    }
    for item in &query.expanded {
        let item = item.trim();
        if !item.is_empty() {
            parts.push(item);
        }
    }
    if parts.is_empty() {
        "*".to_string()
    } else {
        parts.join(" OR ")
    }
}

fn search_url(query: &str, per_page: usize, api_key: &str) -> Option<String> {
    let per_page = per_page.to_string();
    util::build_url(
        WORKS_BASE,
        &[
            ("search", query),
            ("per_page", per_page.as_str()),
            ("api_key", api_key),
        ],
    )
}

fn work_url_by_doi(doi: &str) -> Option<String> {
    let raw = format!("{WORKS_BASE}/doi:{doi}");
    match url::Url::parse(&raw) {
        Ok(url) if url.query().is_none() && url.fragment().is_none() => Some(url.to_string()),
        // DOI 里有 `?`/`#` 等保留字符时，走路径段编码（`/` 会被转义）。
        _ => util::build_url_with_path(ORIGIN, &["works", &format!("doi:{doi}")]),
    }
}

fn work_url_by_pmid(pmid: &str) -> Option<String> {
    util::build_url_with_path(ORIGIN, &["works", &format!("pmid:{pmid}")])
}

fn api_key(options: &SearchOptions) -> Option<&str> {
    options
        .openalex_key
        .as_deref()
        .map(str::trim)
        .filter(|key| !key.is_empty())
}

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

fn failure_to_result(failure: &RequestFailure, effective_query: String) -> SourceResult {
    let mut result = util::failure_result(SourceId::Openalex, failure, effective_query);
    result.status.mode = "search".to_string();
    result
}

fn enrich_only_result(effective_query: String) -> SourceResult {
    let mut status = SourceStatus::failed(
        SourceId::Openalex,
        SourceState::Enrich,
        "未配置 OpenAlex key：只对其它源命中项补引用数/撤稿标记，不参与检索计数",
    );
    status.mode = "enrich-only".to_string();
    status.hits = 0;
    status.hits_known = false;
    status.returned = 0;
    status.attempts = 0;
    status.elapsed_ms = 0;
    SourceResult {
        status,
        effective_query,
        hits: Vec::new(),
        sidecars: Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// 联网编排
// ---------------------------------------------------------------------------

pub async fn search(
    client: &reqwest::Client,
    query: &SearchQuery,
    options: &SearchOptions,
) -> SourceResult {
    let started = Instant::now();
    let effective_query = build_query(query);
    let Some(key) = api_key(options) else {
        // 无 key：绝不去打 /works?search=（会直接 429 daily_budget，B1 §2.4）。
        log::info!("{SOURCE_LABEL} 未配置 key，跳过检索，仅做 enrich");
        return enrich_only_result(effective_query);
    };

    let deadline = Deadline::after(options.per_source_timeout);
    let mut pacing = Pacing::new(RATE_INTERVAL);
    let limit = options.limit_per_source.clamp(1, 10_000);
    let per_page = limit.clamp(1, PER_PAGE_MAX);
    let Some(url) = search_url(&effective_query, per_page, key) else {
        return failure_to_result(&schema_failure("OpenAlex 请求地址构造失败".to_string()), effective_query);
    };

    pacing.wait().await;
    let outcome = match util::send_with_retries(
        client,
        SOURCE_LABEL,
        &url,
        &deadline,
        options.max_retries,
        Some(classify_429),
    )
    .await
    {
        Ok(outcome) => outcome,
        Err(failure) => {
            let elapsed = util::elapsed_ms(started);
            if failure.kind == util::FailureKind::RateLimited {
                let note_body = if failure.body.is_empty() {
                    // 极端情况下拿不到响应体：沿用请求层 detail。
                    String::new()
                } else {
                    failure.body.clone()
                };
                let mut status = openalex_429_status(
                    &note_body,
                    failure.retry_after_sec,
                    failure.attempts,
                    elapsed,
                );
                if status.note.is_none() {
                    status.note = Some("检索端点被限流".to_string());
                }
                return SourceResult {
                    status,
                    effective_query,
                    hits: Vec::new(),
                    sidecars: Vec::new(),
                };
            }
            if failure.kind == util::FailureKind::AuthRequired {
                let detail = failure.detail.to_lowercase();
                let note = if detail.contains("key_not_activated") || detail.contains("not activated") {
                    "OpenAlex key 未激活：去注册邮箱点激活链接后重试".to_string()
                } else {
                    format!("OpenAlex key 无效或无权限（HTTP {}）：去设置页重新填写 key", failure.http_status.unwrap_or(401))
                };
                let mut status =
                    SourceStatus::failed(SourceId::Openalex, SourceState::AuthRequired, note);
                status.attempts = failure.attempts;
                status.elapsed_ms = elapsed;
                status.http_status = failure.http_status;
                status.mode = "search".to_string();
                return SourceResult {
                    status,
                    effective_query,
                    hits: Vec::new(),
                    sidecars: Vec::new(),
                };
            }
            let mut result = failure_to_result(&failure, effective_query);
            result.status.elapsed_ms = elapsed;
            return result;
        }
    };

    let value: Value = match serde_json::from_str(&outcome.body) {
        Ok(value) => value,
        Err(error) => {
            let mut result = failure_to_result(
                &schema_failure(format!("OpenAlex JSON 解析失败：{error}")),
                effective_query,
            );
            result.status.attempts = outcome.attempts;
            result.status.elapsed_ms = util::elapsed_ms(started);
            result.status.http_status = Some(outcome.http_status);
            return result;
        }
    };

    let results = match value.get("results") {
        Some(Value::Array(items)) => items,
        Some(_) => {
            let mut result =
                failure_to_result(&schema_failure("OpenAlex results 不是数组".to_string()), effective_query);
            result.status.attempts = outcome.attempts;
            result.status.elapsed_ms = util::elapsed_ms(started);
            return result;
        }
        None => {
            let mut result =
                failure_to_result(&schema_failure("OpenAlex 响应缺少 results".to_string()), effective_query);
            result.status.attempts = outcome.attempts;
            result.status.elapsed_ms = util::elapsed_ms(started);
            return result;
        }
    };

    let total_count = value.pointer("/meta/count").and_then(i64_of_ref);
    let retrieved_at = util::now_utc_rfc3339();
    let mut hits: Vec<SearchHit> = Vec::new();
    let mut sidecars: Vec<HitSidecar> = Vec::new();
    let mut rebuild_failures = 0usize;
    let mut parse_failures = 0usize;

    for item in results {
        match parse_openalex_work(item) {
            Ok(work) => {
                if work.abstract_rebuild_failed {
                    rebuild_failures += 1;
                }
                let (hit, sidecar) = hit_from_work(&work, &retrieved_at);
                hits.push(hit);
                sidecars.push(sidecar);
            }
            Err(_) => parse_failures += 1,
        }
    }

    if !results.is_empty() && parse_failures * 5 > results.len() {
        let mut result = failure_to_result(
            &schema_failure(format!(
                "OpenAlex 记录缺失 {parse_failures}/{}，判定结构变化",
                results.len()
            )),
            effective_query,
        );
        result.status.attempts = outcome.attempts;
        result.status.elapsed_ms = util::elapsed_ms(started);
        result.status.http_status = Some(outcome.http_status);
        return result;
    }

    hits.truncate(limit);
    sidecars.truncate(limit);
    let returned = hits.len();
    let mut status = SourceStatus::new(SourceId::Openalex);
    status.state = if returned == 0 { SourceState::Empty } else { SourceState::Ok };
    status.hits = total_count.unwrap_or(returned as i64);
    status.hits_known = total_count.is_some();
    status.returned = returned;
    status.attempts = outcome.attempts;
    status.elapsed_ms = util::elapsed_ms(started);
    status.http_status = Some(outcome.http_status);
    status.mode = "search".to_string();
    let mut notes: Vec<String> = vec![format!("mode=search，per_page={per_page}")];
    if let Some(remaining) = outcome.rate_limit_remaining {
        notes.push(format!("X-RateLimit-Remaining={remaining}"));
    }
    if let Some(reset) = outcome.rate_limit_reset {
        notes.push(format!("X-RateLimit-Reset={reset}s（距 UTC 零点）"));
    }
    if rebuild_failures > 0 {
        notes.push(format!("abstract_rebuild_failed:{rebuild_failures}"));
    }
    if parse_failures > 0 {
        notes.push(format!("parse_failed:{parse_failures}"));
        log::warn!("{SOURCE_LABEL} 解析失败 {parse_failures} 条（未超 20% 阈值，已跳过）");
    }
    status.note = Some(notes.join("；"));

    log::info!(
        "{SOURCE_LABEL} 完成：命中 {}，返回 {returned} 条，{}ms",
        status.hits,
        util::elapsed_ms(started)
    );

    SourceResult {
        status,
        effective_query,
        hits,
        sidecars,
    }
}

fn i64_of_ref(value: &Value) -> Option<i64> {
    i64_of(Some(value))
}

/// enrich-only 模式：按 DOI/PMID 单条反查，只补 `citation_count` / `is_retracted`。
///
/// 最多 30 条，失败跳过 —— **enrich 的失败绝不影响其它源**（mod.rs 负责合并）。
pub async fn enrich(
    client: &reqwest::Client,
    hits: &[SearchHit],
    sidecars: &[HitSidecar],
    options: SearchOptions,
) -> Vec<HitSidecar> {
    if hits.is_empty() {
        return Vec::new();
    }
    let deadline = Deadline::after(options.per_source_timeout);
    let mut pacing = Pacing::new(RATE_INTERVAL);
    let key = api_key(&options);
    let mut enriched: Vec<HitSidecar> = Vec::new();

    for hit in hits.iter().take(ENRICH_MAX) {
        if enriched.len() >= ENRICH_MAX {
            break;
        }
        if deadline.remaining() < Duration::from_millis(500) {
            log::warn!("{SOURCE_LABEL} enrich 预算用尽，已补 {} 条", enriched.len());
            break;
        }
        let sidecar = sidecars.iter().find(|sidecar| sidecar.hit_id == hit.id);
        let doi = sidecar
            .and_then(|sidecar| sidecar.doi.clone())
            .or_else(|| {
                hit.url
                    .strip_prefix("https://doi.org/")
                    .and_then(|raw| util::normalize_doi(Some(raw)))
            });
        let pmid = sidecar.and_then(|sidecar| sidecar.pmid.clone());
        let url = match (doi.as_deref(), pmid.as_deref()) {
            (Some(doi), _) => work_url_by_doi(doi),
            (None, Some(pmid)) => work_url_by_pmid(pmid),
            (None, None) => None,
        };
        let Some(url) = url else { continue };
        let url = match key {
            Some(key) => match url::Url::parse(&url) {
                Ok(mut parsed) => {
                    parsed.query_pairs_mut().append_pair("api_key", key);
                    parsed.to_string()
                }
                Err(_) => url,
            },
            None => url,
        };

        pacing.wait().await;
        match util::send_with_retries(
            client,
            SOURCE_LABEL,
            &url,
            &deadline,
            options.max_retries,
            Some(classify_429),
        )
        .await
        {
            Ok(outcome) => {
                let value: Value = match serde_json::from_str(&outcome.body) {
                    Ok(value) => value,
                    Err(_) => continue,
                };
                let Ok(work) = parse_openalex_work(&value) else {
                    continue;
                };
                enriched.push(HitSidecar {
                    hit_id: hit.id.clone(),
                    cluster_id: String::new(),
                    citation_count: work.citation_count,
                    is_retracted: work.is_retracted,
                    data_license: Some(DATA_LICENSE.to_string()),
                    ..HitSidecar::default()
                });
            }
            Err(failure) => {
                log::warn!(
                    "{SOURCE_LABEL} enrich 跳过 {}：{}",
                    hit.id,
                    util::failure_note(&failure)
                );
            }
        }
    }

    if !enriched.is_empty() {
        log::info!("{SOURCE_LABEL} enrich 完成：补 {} 条", enriched.len());
    }
    enriched
}
