//! Europe PMC 适配器。
//!
//! 一次 `resultType=core` 就带回 `abstractText` + `license`（B1 §2.2），是本层摘要与许可的主力源。
//!
//! 坑位处理：
//! - 必须校验体内 `errCode`：参数错也返回 HTTP 200（404 → schema_changed，5xx → 重试）；
//! - 翻页用 `cursorMark` / `nextCursorMark`，不用页码；
//! - 主键是 `source`/`id` 二元组（`MED/43141517`），不是裸 `id`；
//! - `pageSize` 限定 1–1000，越界 clamp；
//! - `license` 用 `LicenseCode::from_raw` 归一（`"cc by"` → `cc-by-4.0`，`null` → `unknown`）。

use std::time::{Duration, Instant};

use serde_json::Value;

use crate::search::types::{
    HitSidecar, LicenseCode, SearchHit, SearchOptions, SearchQuery, SourceId, SourceResult, SourceState,
    SourceStatus,
};
use crate::search::util::{self, Deadline, Pacing, RequestFailure};

const SEARCH_BASE: &str = "https://www.ebi.ac.uk/europepmc/webservices/rest/search";
/// 官方数值待复核；工程上按 1 请求/秒、并发 1 起步（B1 §2.2）。
const RATE_INTERVAL: Duration = Duration::from_secs(1);
const PAGE_SIZE_MAX: usize = 1000;
/// 防御性上限：MVP 每源默认 20 条，最多翻 3 页足够。
const MAX_PAGES: usize = 3;
const SNIPPET_MAX_CHARS: usize = 320;
const TITLE_FALLBACK_CHARS: usize = 120;
const SOURCE_LABEL: &str = "Europe PMC";

// ---------------------------------------------------------------------------
// 解析（纯函数）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct EuropepmcPage {
    pub hit_count: Option<i64>,
    pub next_cursor_mark: Option<String>,
    /// 保持原始 JSON 值，便于单测逐条调用 `parse_europepmc_item`。
    pub items: Vec<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EuropepmcError {
    /// HTTP 200 + 体内 `errCode != 200`。
    ErrCode { code: i64, message: String },
    Malformed(String),
}

/// 解析 `search?format=json&resultType=core` 响应（含体内 `errCode` 校验）。
pub fn parse_europepmc_response(body: &str) -> Result<EuropepmcPage, EuropepmcError> {
    let value: Value = serde_json::from_str(body)
        .map_err(|error| EuropepmcError::Malformed(format!("JSON 解析失败：{error}")))?;

    if let Some(raw_code) = value.get("errCode") {
        let code = match raw_code {
            Value::Number(number) => number.as_i64(),
            Value::String(text) => text.trim().parse::<i64>().ok(),
            _ => None,
        }
        .ok_or_else(|| EuropepmcError::Malformed("errCode 非数字".to_string()))?;
        if code != 200 {
            let message = value
                .get("errMsg")
                .and_then(Value::as_str)
                .unwrap_or("Europe PMC 返回错误")
                .to_string();
            return Err(EuropepmcError::ErrCode { code, message });
        }
    }

    let hit_count = value.get("hitCount").and_then(|count| match count {
        Value::Number(number) => number.as_i64(),
        Value::String(text) => text.trim().parse::<i64>().ok(),
        _ => None,
    });
    let next_cursor_mark = value
        .get("nextCursorMark")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|mark| !mark.is_empty())
        .map(str::to_string);

    let items = match value.pointer("/resultList/result") {
        Some(Value::Array(items)) => items.clone(),
        Some(_) => {
            return Err(EuropepmcError::Malformed(
                "resultList.result 不是数组".to_string(),
            ))
        }
        None => {
            // 0 条时允许整个 resultList 缺失；有命中数却缺结果列表才算结构变化。
            if hit_count.unwrap_or(0) > 0 {
                return Err(EuropepmcError::Malformed(
                    "有命中数但缺少 resultList.result".to_string(),
                ));
            }
            Vec::new()
        }
    };

    Ok(EuropepmcPage {
        hit_count,
        next_cursor_mark,
        items,
    })
}

/// 单条 Europe PMC 记录归一化结果。
#[derive(Debug, Clone)]
pub struct EuropepmcItem {
    pub source: String,
    pub id: String,
    pub pmid: Option<String>,
    pub pmcid: Option<String>,
    pub doi: Option<String>,
    pub title: String,
    pub year: Option<i32>,
    pub journal: Option<String>,
    pub authors_short: Option<String>,
    pub license: LicenseCode,
    pub license_raw: Option<String>,
    pub snippet: String,
    pub is_open_access: bool,
    pub in_epmc: bool,
}

fn string_field(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

/// 解析单条结果；缺 `source`/`id` 返回 Err（主键无法构造，跳过该条）。
pub fn parse_europepmc_item(value: &Value) -> Result<EuropepmcItem, String> {
    let id = string_field(value, "id").ok_or_else(|| "缺少 id".to_string())?;
    let source = string_field(value, "source").ok_or_else(|| "缺少 source".to_string())?;
    let pmid = string_field(value, "pmid");
    let pmcid = util::normalize_pmcid(string_field(value, "pmcid").as_deref());
    let doi = util::normalize_doi(string_field(value, "doi").as_deref());
    let title = string_field(value, "title")
        .map(|title| util::strip_markup(&title))
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| format!("Europe PMC 记录 {source}/{id}"));
    let year = value
        .get("pubYear")
        .and_then(|raw| match raw {
            Value::String(text) => Some(text.trim().to_string()),
            Value::Number(number) => Some(number.to_string()),
            _ => None,
        })
        .as_deref()
        .and_then(util::year_from_text)
        .or_else(|| {
            string_field(value, "firstPublicationDate")
                .as_deref()
                .and_then(util::year_from_text)
        });
    let journal = value
        .pointer("/journalInfo/journal/title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .map(str::to_string)
        .or_else(|| string_field(value, "journalTitle"));
    let authors_short = string_field(value, "authorString").and_then(|raw| util::short_authors(&raw));

    let (license, license_raw) =
        LicenseCode::from_raw(value.get("license").and_then(Value::as_str), SourceId::Europepmc);

    let abstract_text = string_field(value, "abstractText").unwrap_or_default();
    let snippet = if abstract_text.trim().is_empty() {
        let title_prefix = util::first_chars(&title, TITLE_FALLBACK_CHARS);
        if title_prefix.trim().is_empty() {
            format!("（Europe PMC 无摘要）{source}/{id}")
        } else {
            format!("{title_prefix}（Europe PMC 无摘要）")
        }
    } else {
        util::truncate_snippet(&abstract_text, SNIPPET_MAX_CHARS)
    };

    Ok(EuropepmcItem {
        source,
        id,
        pmid,
        pmcid,
        doi,
        title,
        year,
        journal,
        authors_short,
        license,
        license_raw,
        snippet,
        is_open_access: value.get("isOpenAccess").and_then(Value::as_str) == Some("Y"),
        in_epmc: value.get("inEPMC").and_then(Value::as_str) == Some("Y"),
    })
}

/// 由归一化记录构造 `SearchHit` + `HitSidecar`。
pub fn hit_from_item(item: &EuropepmcItem, retrieved_at: &str) -> (SearchHit, HitSidecar) {
    let hit = SearchHit {
        source: SourceId::Europepmc,
        id: format!("europepmc:{}/{}", item.source, item.id),
        title: item.title.clone(),
        year: item.year,
        url: format!("https://europepmc.org/article/{}/{}", item.source, item.id),
        snippet: item.snippet.clone(),
        retrieved_at: retrieved_at.to_string(),
        license: item.license,
    };
    let sidecar = HitSidecar {
        hit_id: hit.id.clone(),
        cluster_id: String::new(),
        doi: item.doi.clone(),
        pmid: item.pmid.clone(),
        pmcid: item.pmcid.clone(),
        nct_id: None,
        authors_short: item.authors_short.clone(),
        journal: item.journal.clone(),
        citation_count: None,
        is_retracted: None,
        license_raw: item.license_raw.clone(),
        license_inferred: Some(false),
        data_license: None,
    };
    (hit, sidecar)
}

// ---------------------------------------------------------------------------
// 检索式与 URL
// ---------------------------------------------------------------------------

/// 构造 Europe PMC 检索式：原问句 + 同义词扩展 + 时间窗。
pub fn build_query(query: &SearchQuery) -> String {
    let text = query.text.trim();
    let mut expression = if text.is_empty() {
        "*".to_string()
    } else {
        format!("({text})")
    };
    let expanded: Vec<String> = query
        .expanded
        .iter()
        .map(|item| item.trim())
        .filter(|item| !item.is_empty())
        .map(|item| format!("({item})"))
        .collect();
    if !expanded.is_empty() {
        expression = format!("({expression}) OR ({})", expanded.join(" OR "));
    }
    let date_from = query
        .date_from
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty());
    let date_to = query
        .date_to
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty());
    if date_from.is_some() || date_to.is_some() {
        let from = date_from.unwrap_or("1900-01-01");
        let to = date_to.unwrap_or("3000-12-31");
        expression = format!("({expression}) AND (FIRST_PDATE:[{from} TO {to}])");
    }
    expression
}

fn page_size(limit: usize) -> usize {
    limit.clamp(1, PAGE_SIZE_MAX)
}

fn search_url(query: &str, cursor: &str, size: usize) -> Option<String> {
    let size = size.to_string();
    util::build_url(
        SEARCH_BASE,
        &[
            ("query", query),
            ("format", "json"),
            ("resultType", "core"),
            ("pageSize", size.as_str()),
            ("cursorMark", cursor),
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

/// 取一页：HTTP 层按通用策略重试，体内 `errCode` 5xx 也重试一次（B1 §5.4）。
async fn fetch_page(
    client: &reqwest::Client,
    pacing: &mut Pacing,
    url: &str,
    deadline: &Deadline,
    max_retries: u32,
) -> Result<(EuropepmcPage, u32, u16), RequestFailure> {
    let mut attempts_used: u32 = 0;
    let mut round: u32 = 0;
    loop {
        let inner_retries = if round == 0 { max_retries } else { 0 };
        pacing.wait().await;
        match util::send_with_retries(client, SOURCE_LABEL, url, deadline, inner_retries, None).await {
            Ok(outcome) => {
                attempts_used = attempts_used.saturating_add(outcome.attempts);
                match parse_europepmc_response(&outcome.body) {
                    Ok(page) => return Ok((page, attempts_used, outcome.http_status)),
                    Err(EuropepmcError::ErrCode { code, message }) if (500..600).contains(&code) => {
                        if round < max_retries {
                            let delay = util::backoff_delay(round);
                            if deadline.remaining() > delay + Duration::from_millis(500) {
                                log::warn!(
                                    "{SOURCE_LABEL} 体内 errCode {code}，{}ms 后重试",
                                    delay.as_millis()
                                );
                                tokio::time::sleep(delay).await;
                                round += 1;
                                continue;
                            }
                        }
                        return Err(RequestFailure {
                            kind: util::FailureKind::ServerError,
                            attempts: attempts_used,
                            http_status: Some(outcome.http_status),
                            retry_after_sec: None,
                            detail: format!("体内 errCode {code}：{message}"),
                            body: outcome.body,
                            elapsed_ms: outcome.elapsed_ms,
                        });
                    }
                    // 参数错返回 HTTP 200：按 schema_changed 处理，不重试（B1 §5.4）。
                    Err(EuropepmcError::ErrCode { code, message }) => {
                        return Err(RequestFailure {
                            kind: util::FailureKind::ClientError,
                            attempts: attempts_used,
                            http_status: Some(outcome.http_status),
                            retry_after_sec: None,
                            detail: format!("体内 errCode {code}：{message}"),
                            body: outcome.body,
                            elapsed_ms: outcome.elapsed_ms,
                        });
                    }
                    Err(EuropepmcError::Malformed(message)) => {
                        return Err(schema_failure(format!("Europe PMC 结构变化：{message}")));
                    }
                }
            }
            Err(failure) => {
                attempts_used = attempts_used.saturating_add(failure.attempts);
                return Err(RequestFailure {
                    attempts: attempts_used,
                    ..failure
                });
            }
        }
    }
}

pub async fn search(
    client: &reqwest::Client,
    query: &SearchQuery,
    options: &SearchOptions,
) -> SourceResult {
    let started = Instant::now();
    let deadline = Deadline::after(options.per_source_timeout);
    let mut pacing = Pacing::new(RATE_INTERVAL);
    let effective_query = build_query(query);
    let limit = options.limit_per_source.clamp(1, 10_000);
    let size = page_size(limit);
    let retrieved_at = util::now_utc_rfc3339();

    let mut hits: Vec<SearchHit> = Vec::new();
    let mut sidecars: Vec<HitSidecar> = Vec::new();
    let mut attempts: u32 = 0;
    let mut hit_count: Option<i64> = None;
    let mut http_status: u16 = 0;
    let mut pages_fetched: usize = 0;
    let mut cursor = "*".to_string();
    let mut partial_note: Option<String> = None;

    for page_index in 0..MAX_PAGES {
        let Some(url) = search_url(&effective_query, &cursor, size) else {
            let mut result = util::failure_result(
                SourceId::Europepmc,
                &schema_failure("Europe PMC 请求地址构造失败".to_string()),
                effective_query.clone(),
            );
            result.status.elapsed_ms = util::elapsed_ms(started);
            return result;
        };
        match fetch_page(client, &mut pacing, &url, &deadline, options.max_retries).await {
            Ok((page, used, status)) => {
                attempts = attempts.saturating_add(used);
                http_status = status;
                pages_fetched += 1;
                if page.hit_count.is_some() {
                    hit_count = page.hit_count;
                }
                let mut parse_failures = 0usize;
                for value in &page.items {
                    match parse_europepmc_item(value) {
                        Ok(item) => {
                            let (hit, sidecar) = hit_from_item(&item, &retrieved_at);
                            hits.push(hit);
                            sidecars.push(sidecar);
                        }
                        Err(_) => parse_failures += 1,
                    }
                }
                if page.items.len() > 0 && parse_failures * 5 > page.items.len() {
                    let failure = schema_failure(format!(
                        "Europe PMC 记录缺失 {parse_failures}/{}，判定结构变化",
                        page.items.len()
                    ));
                    let mut result = util::failure_result(
                        SourceId::Europepmc,
                        &failure,
                        effective_query.clone(),
                    );
                    result.status.attempts = attempts;
                    result.status.elapsed_ms = util::elapsed_ms(started);
                    result.status.http_status = Some(http_status);
                    return result;
                }
                if parse_failures > 0 {
                    log::warn!(
                        "{SOURCE_LABEL} 解析失败 {parse_failures} 条（未超 20% 阈值，已跳过）"
                    );
                }

                if hits.len() >= limit {
                    break;
                }
                let next = page.next_cursor_mark.clone();
                match next {
                    Some(mark) if mark != cursor && page_index + 1 < MAX_PAGES => {
                        cursor = mark;
                    }
                    _ => break,
                }
            }
            Err(failure) => {
                attempts = attempts.saturating_add(failure.attempts);
                let note = util::failure_note(&failure);
                if hits.is_empty() {
                    let mut result =
                        util::failure_result(SourceId::Europepmc, &failure, effective_query.clone());
                    result.status.elapsed_ms = util::elapsed_ms(started);
                    return result;
                }
                // 已有部分结果：保持 partial，别的源不受影响（B1 §5.2）。
                partial_note = Some(format!("第 {} 页失败：{note}", pages_fetched + 1));
                break;
            }
        }
    }

    hits.truncate(limit);
    sidecars.truncate(limit);

    let returned = hits.len();
    let mut status = SourceStatus::new(SourceId::Europepmc);
    let state = if let Some(note) = partial_note {
        status.note = Some(note);
        SourceState::Partial
    } else if returned == 0 && hit_count.unwrap_or(0) == 0 {
        SourceState::Empty
    } else if returned == 0 {
        // 有命中数却一条没解析出来，说明结构变化，不能假装成功。
        SourceState::SchemaChanged
    } else {
        SourceState::Ok
    };
    status.state = state;
    status.hits = hit_count.unwrap_or(returned as i64);
    status.hits_known = hit_count.is_some();
    status.returned = returned;
    status.attempts = attempts;
    status.elapsed_ms = util::elapsed_ms(started);
    status.http_status = if http_status > 0 { Some(http_status) } else { None };
    if status.note.is_none() {
        status.note = Some(format!("翻页 {pages_fetched} 次，pageSize={size}"));
    }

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
