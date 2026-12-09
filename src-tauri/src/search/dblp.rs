//! DBLP 适配器（v3 接入层免费源，无需 key）。
//!
//! 契约要点：
//! - 端点 `GET https://dblp.org/search/publ/api?q=...&format=json&h=...`；
//! - 速率：DBLP 公开建议保守限速 → 相邻请求间隔 ≥2s（`util::Pacing`）；
//! - 重试：429 / 5xx / 超时走 `util::send_with_retries`（4xx 不重试）；
//! - 映射：`hits.hit[].info`；`key` → hit id、`ee`（字符串或数组）→ url、
//!   `venue` → journal、`authors.author`（单个对象或数组）→ authors_short、
//!   `doi` → sidecar.doi；DBLP 不返回摘要 → snippet 用标题前 120 字 + 说明；
//! - license：接口不提供 → Unknown；
//! - 结构自洽：有命中数却解析不出条目 → `SchemaChanged`；`hits` 缺 `hit` 字段
//!   （真实 0 结果形态）→ `Empty`。
//!
//! 已知环境问题：dblp.org 目前对部分网络启用 Anubis 反爬挑战，会返回 HTTP 202 +
//! HTML 页面而不是 JSON；这里按「结构变化」上报并把 HTML 提示写进 note，不会误判成
//! 0 条（见回执「已知缺口」）。

use std::time::{Duration, Instant};

use serde_json::Value;

use crate::search::types::{
    HitSidecar, LicenseCode, SearchHit, SearchOptions, SearchQuery, SourceId, SourceResult,
    SourceState, SourceStatus,
};
use crate::search::util::{self, Deadline, Pacing, RequestFailure};

const SEARCH_BASE: &str = "https://dblp.org/search/publ/api";
/// 公开 API 保守限速：1 请求 / 2 秒。
const RATE_INTERVAL: Duration = Duration::from_secs(2);
/// DBLP `h` 上限为 1000。
const HITS_MAX: usize = 1000;
const TITLE_FALLBACK_CHARS: usize = 120;
const SOURCE_LABEL: &str = "DBLP";
const REC_BASE: &str = "https://dblp.org/rec";

// ---------------------------------------------------------------------------
// 解析（纯函数，供适配器与集成测试共用）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct DblpPage {
    pub total: Option<i64>,
    pub items: Vec<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DblpError {
    Malformed(String),
}

/// 解析 `search/publ/api?format=json` 响应。
pub fn parse_dblp_response(body: &str) -> Result<DblpPage, DblpError> {
    let value: Value = serde_json::from_str(body).map_err(|error| {
        let hint = if body.trim_start().starts_with('<') {
            "（返回的是 HTML 而不是 JSON，可能被 DBLP 反爬挑战拦截）"
        } else {
            ""
        };
        DblpError::Malformed(format!("JSON 解析失败：{error}{hint}"))
    })?;
    let result = value
        .get("result")
        .ok_or_else(|| DblpError::Malformed("缺少 result".to_string()))?;
    if let Some(status) = result.get("status") {
        let code = status.get("code").and_then(int_of);
        if let Some(code) = code {
            if code != 200 {
                let text = status
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("DBLP 返回错误");
                return Err(DblpError::Malformed(format!(
                    "DBLP status={code}：{text}"
                )));
            }
        }
    }
    let hits = result.get("hits");
    let total = hits.and_then(|hits| hits.get("total")).and_then(int_of);
    let raw_hits = hits.and_then(|hits| hits.get("hit"));
    let items = match raw_hits {
        Some(Value::Array(items)) => items.clone(),
        // 少数镜像/版本在 1 条结果时返回单个对象，不是数组。
        Some(single @ Value::Object(_)) => vec![single.clone()],
        Some(_) => return Err(DblpError::Malformed("hits.hit 不是数组/对象".to_string())),
        None => Vec::new(),
    };
    Ok(DblpPage { total, items })
}

/// 单条 DBLP 记录归一化结果。
#[derive(Debug, Clone)]
pub struct DblpItem {
    pub key: String,
    pub title: String,
    pub year: Option<i32>,
    pub url: String,
    pub journal: Option<String>,
    pub authors_short: Option<String>,
    pub doi: Option<String>,
    pub snippet: String,
    pub publication_type: Option<String>,
}

fn int_of(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => number.as_i64(),
        Value::String(text) => text.trim().parse::<i64>().ok(),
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

/// DBLP 的字段有时是字符串、有时是 `{"text": "..."}`，统一取文本。
fn text_of(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(text) => non_empty(text),
        Value::Object(map) => map.get("text").and_then(Value::as_str).and_then(non_empty),
        Value::Array(items) => items.iter().find_map(|item| text_of(Some(item))),
        _ => None,
    }
}

fn year_of(value: Option<&Value>) -> Option<i32> {
    let year = match value? {
        Value::Number(number) => number.as_i64(),
        Value::String(text) => text.trim().parse::<i64>().ok(),
        _ => None,
    }?;
    let year = i32::try_from(year).ok()?;
    if (1500..=2200).contains(&year) {
        Some(year)
    } else {
        None
    }
}

/// `ee` 可能是字符串，也可能是字符串数组（一个条目有多个电子版链接）。
fn first_ee(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(text) => non_empty(text),
        Value::Array(items) => items.iter().find_map(|item| text_of(Some(item))),
        Value::Object(map) => map
            .get("text")
            .and_then(Value::as_str)
            .and_then(non_empty),
        _ => None,
    }
}

/// `authors.author` 可能是单个对象或数组；每个作者对象通常有 `text`。
fn authors_short(value: Option<&Value>) -> Option<String> {
    let authors = value?.get("author")?;
    let entries: Vec<&Value> = match authors {
        Value::Array(items) => items.iter().collect(),
        Value::Object(_) => vec![authors],
        Value::String(_) => return non_empty(authors.as_str().unwrap_or_default()),
        _ => return None,
    };
    let mut names: Vec<String> = entries
        .iter()
        .filter_map(|author| text_of(Some(author)))
        .collect();
    names.retain(|name| !name.is_empty());
    if names.is_empty() {
        None
    } else {
        util::short_authors(&names.join(", "))
    }
}

/// 解析单条结果。缺 `info.key` 时返回 Err（主键无法构造，跳过该条）。
pub fn parse_dblp_item(value: &Value) -> Result<DblpItem, String> {
    let info = value
        .get("info")
        .ok_or_else(|| "缺少 info".to_string())?;
    let key = text_of(info.get("key")).ok_or_else(|| "缺少 info.key".to_string())?;
    let raw_title = text_of(info.get("title")).ok_or_else(|| "缺少 info.title".to_string())?;
    // 标题只 strip 一次；snippet 回退用原始标题，避免二次 strip 误删正文。
    let title = util::strip_markup(&raw_title);
    if title.is_empty() {
        return Err("info.title 为空".to_string());
    }
    let year = year_of(info.get("year"));
    let doi = util::normalize_doi(info.get("doi").and_then(Value::as_str));
    let journal = text_of(info.get("venue"));
    let authors_short = authors_short(info.get("authors"));
    let url = first_ee(info.get("ee")).unwrap_or_else(|| format!("{REC_BASE}/{key}"));
    let publication_type = text_of(info.get("type"));

    // DBLP 没有摘要字段：snippet 用标题前 120 字 + 明示「无摘要」。
    let snippet = format!(
        "{}（DBLP 无摘要）",
        util::first_chars(&raw_title, TITLE_FALLBACK_CHARS)
    );

    Ok(DblpItem {
        key,
        title,
        year,
        url,
        journal,
        authors_short,
        doi,
        snippet,
        publication_type,
    })
}

/// 由归一化记录构造 `SearchHit` + `HitSidecar`。
pub fn hit_from_item(item: &DblpItem, retrieved_at: &str) -> (SearchHit, HitSidecar) {
    let hit = SearchHit {
        source: SourceId::Dblp,
        id: format!("dblp:{}", item.key),
        title: item.title.clone(),
        year: item.year,
        url: item.url.clone(),
        snippet: item.snippet.clone(),
        retrieved_at: retrieved_at.to_string(),
        // DBLP 检索接口不提供许可信息。
        license: LicenseCode::Unknown,
    };
    let sidecar = HitSidecar {
        hit_id: hit.id.clone(),
        cluster_id: String::new(),
        doi: item.doi.clone(),
        pmid: None,
        pmcid: None,
        nct_id: None,
        authors_short: item.authors_short.clone(),
        journal: item.journal.clone(),
        citation_count: None,
        is_retracted: None,
        license_raw: None,
        license_inferred: Some(false),
        data_license: None,
    };
    (hit, sidecar)
}

// ---------------------------------------------------------------------------
// 检索式与 URL
// ---------------------------------------------------------------------------

/// DBLP `q` 是自由文本，支持少量前缀语法；这里只传原文。
pub fn build_query(query: &SearchQuery) -> String {
    let text = query.text.trim();
    if text.is_empty() {
        "*".to_string()
    } else {
        text.to_string()
    }
}

fn search_url(base: &str, query: &str, hits: usize) -> Option<String> {
    let hits_value = hits.to_string();
    util::build_url(
        base,
        &[
            ("q", query),
            ("format", "json"),
            ("h", hits_value.as_str()),
        ],
    )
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

/// `type`（会议/期刊等）在 `HitSidecar` 没有对应字段，只汇总进状态说明。
fn type_summary(items: &[Value]) -> Option<String> {
    let mut counts: Vec<(String, usize)> = Vec::new();
    for item in items {
        let Some(publication_type) = item
            .get("info")
            .and_then(|info| info.get("type"))
            .and_then(Value::as_str)
        else {
            continue;
        };
        match counts.iter_mut().find(|(name, _)| name == publication_type) {
            Some((_, count)) => *count += 1,
            None => counts.push((publication_type.to_string(), 1)),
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
    let hits_limit = options.limit_per_source.clamp(1, HITS_MAX);
    let retrieved_at = util::now_utc_rfc3339();

    let Some(url) = search_url(base, &effective_query, hits_limit) else {
        let failure = schema_failure("DBLP 请求地址构造失败".to_string());
        let mut result = util::failure_result(SourceId::Dblp, &failure, effective_query);
        result.status.elapsed_ms = util::elapsed_ms(started);
        return result;
    };

    pacing.wait().await;
    let outcome = match util::send_with_retries(
        client,
        SOURCE_LABEL,
        &url,
        &deadline,
        options.max_retries,
        None,
    )
    .await
    {
        Ok(outcome) => outcome,
        Err(failure) => {
            let mut result = util::failure_result(SourceId::Dblp, &failure, effective_query.clone());
            result.status.elapsed_ms = util::elapsed_ms(started);
            return result;
        }
    };

    let page = match parse_dblp_response(&outcome.body) {
        Ok(page) => page,
        Err(DblpError::Malformed(message)) => {
            let failure = schema_failure(format!("DBLP 结构变化：{message}"));
            let mut result = util::failure_result(SourceId::Dblp, &failure, effective_query.clone());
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
        match parse_dblp_item(value) {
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

    // 有命中却一条都解析不出 → 结构变化，不能当 0 条。
    if !page.items.is_empty() && hits.is_empty() {
        let failure = schema_failure(format!(
            "DBLP 返回 {} 条记录但均缺少 info/key/标题，判定结构变化",
            page.items.len()
        ));
        let mut result = util::failure_result(SourceId::Dblp, &failure, effective_query.clone());
        result.status.attempts = outcome.attempts;
        result.status.elapsed_ms = util::elapsed_ms(started);
        result.status.http_status = Some(outcome.http_status);
        return result;
    }

    let returned = hits.len();
    let mut status = SourceStatus::new(SourceId::Dblp);
    // 有命中数却一条 hit 都没有 = 结构变化，不能当 Empty。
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
    let mut note = format!("q 检索；h={hits_limit}");
    if let Some(types) = type_summary(&page.items) {
        note.push_str(&format!("；type: {types}"));
    }
    if skipped > 0 {
        note.push_str(&format!("；跳过 {skipped} 条缺 info/key/标题记录"));
    }
    if status.state == SourceState::SchemaChanged {
        note = format!(
            "DBLP 报告 {} 条命中但未返回 hit，判定结构变化",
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
