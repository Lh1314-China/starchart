//! ClinicalTrials.gov v2 适配器。
//!
//! 每次运行先读一次 `/api/v2/version`（`apiVersion` / `dataTimestamp` 进 `SourceStatus.note`），
//! 再走 `studies?query.term=…&pageSize=…`，用 `nextPageToken` 翻页。
//!
//! 坑位处理（B1 §2.3）：
//! - 没有现成「标题 + 摘要」结构：标题在 `identificationModule`，正文在 `descriptionModule`，
//!   `snippet` 自己拼（摘要截断 + 结构化尾巴，字段缺失不丢条目）；
//! - `pageSize` 超上限会静默截断，工程上自己 clamp；
//! - 返回条数 < 请求数且 `nextPageToken` 非空 → 继续翻页；
//! - 年份取 `startDateStruct.date`，无则 `studyFirstPostDate`（**不用 lastUpdatePostDate**）。

use std::time::{Duration, Instant};

use serde_json::Value;

use crate::search::types::{
    HitSidecar, LicenseCode, SearchHit, SearchOptions, SearchQuery, SourceId, SourceResult, SourceState,
    SourceStatus,
};
use crate::search::util::{self, Deadline, Pacing, RequestFailure};

const VERSION_BASE: &str = "https://clinicaltrials.gov/api/v2/version";
const STUDIES_BASE: &str = "https://clinicaltrials.gov/api/v2/studies";
/// 工程上按 5 请求/秒、并发 ≤4 起步（B1 §2.3）。
const RATE_INTERVAL: Duration = Duration::from_millis(200);
const PAGE_SIZE_MAX: usize = 1000;
const MAX_PAGES: usize = 5;
const SNIPPET_MAX_CHARS: usize = 320;
const TITLE_FALLBACK_CHARS: usize = 120;
const MAX_INTERVENTIONS_IN_SNIPPET: usize = 3;
const SOURCE_LABEL: &str = "ClinicalTrials.gov";
/// 只取我们解析用得到的字段，减少响应体积。

// ---------------------------------------------------------------------------
// 解析（纯函数）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CtVersion {
    pub api_version: Option<String>,
    pub data_timestamp: Option<String>,
}

/// 解析 `/api/v2/version` 响应。
pub fn parse_version(value: &Value) -> CtVersion {
    CtVersion {
        api_version: string_field(value, "apiVersion"),
        data_timestamp: string_field(value, "dataTimestamp"),
    }
}

fn string_field(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

fn i64_field(value: &Value, key: &str) -> Option<i64> {
    value.get(key).and_then(|raw| match raw {
        Value::Number(number) => number.as_i64(),
        Value::String(text) => text.trim().parse::<i64>().ok(),
        _ => None,
    })
}

/// 单条研究归一化结果。
#[derive(Debug, Clone, Default)]
pub struct CtStudy {
    pub nct_id: String,
    pub title: String,
    pub year: Option<i32>,
    pub url: String,
    pub snippet: String,
    pub snippet_truncated: bool,
    pub brief_summary: Option<String>,
    pub overall_status: Option<String>,
    pub phases: Vec<String>,
    pub enrollment: Option<i64>,
    pub version_holder: Option<String>,
    pub conditions: Vec<String>,
    pub interventions: Vec<String>,
}

/// 分期显示：`PHASE2` → `II 期`。
pub fn phase_label(phase: &str) -> Option<&'static str> {
    match phase.trim().to_ascii_uppercase().as_str() {
        "EARLY_PHASE1" => Some("早期 I 期"),
        "PHASE1" => Some("I 期"),
        "PHASE2" => Some("II 期"),
        "PHASE3" => Some("III 期"),
        "PHASE4" => Some("IV 期"),
        _ => None,
    }
}

fn collect_strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_string)
                .collect::<Vec<String>>()
        })
        .unwrap_or_default()
}

fn collect_interventions(protocol: &Value) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    let module = protocol.get("armsInterventionsModule");
    if let Some(array) = module
        .and_then(|module| module.get("interventionNames"))
        .and_then(Value::as_array)
    {
        for item in array {
            // 样例里是 "DRUG: Pembrolizumab"；真实接口是 {type,name} 对象，两种都收。
            let name = item
                .as_str()
                .map(|raw| {
                    raw.split_once(':')
                        .map(|(_, name)| name.trim().to_string())
                        .unwrap_or_else(|| raw.trim().to_string())
                })
                .or_else(|| item.get("name").and_then(Value::as_str).map(str::trim).map(str::to_string))
                .filter(|name| !name.is_empty());
            if let Some(name) = name {
                if !names.contains(&name) {
                    names.push(name);
                }
            }
        }
    }
    if let Some(array) = module
        .and_then(|module| module.get("interventions"))
        .and_then(Value::as_array)
    {
        for item in array {
            let name = item
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_string);
            if let Some(name) = name {
                if !names.contains(&name) {
                    names.push(name);
                }
            }
        }
    }
    names
}

/// 结构化尾巴：`｜II 期｜RECRUITING｜计划入组 105｜干预：Pembrolizumab、…`。
pub fn build_tail(study: &CtStudy) -> String {
    let mut parts: Vec<String> = Vec::new();
    let phases: Vec<&str> = study.phases.iter().filter_map(|phase| phase_label(phase)).collect();
    if !phases.is_empty() {
        parts.push(phases.join("、"));
    }
    if let Some(status) = study.overall_status.as_deref().map(str::trim).filter(|text| !text.is_empty()) {
        parts.push(status.to_string());
    }
    if let Some(enrollment) = study.enrollment {
        parts.push(format!("计划入组 {enrollment}"));
    }
    if !study.interventions.is_empty() {
        let names: Vec<&str> = study
            .interventions
            .iter()
            .take(MAX_INTERVENTIONS_IN_SNIPPET)
            .map(String::as_str)
            .collect();
        let mut text = format!("干预：{}", names.join("、"));
        if study.interventions.len() > MAX_INTERVENTIONS_IN_SNIPPET {
            text.push('…');
        }
        parts.push(text);
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!("｜{}", parts.join("｜"))
    }
}

/// snippet：`briefSummary` 句界截断 + 结构化尾巴；摘要缺失时只有尾巴（B1 §3.3）。
pub fn build_snippet(study: &CtStudy) -> (String, bool) {
    let tail = build_tail(study);
    let tail_chars = tail.chars().count();
    let mut truncated = false;
    let body = match study.brief_summary.as_deref().map(str::trim).filter(|text| !text.is_empty()) {
        Some(summary) => {
            let budget = SNIPPET_MAX_CHARS.saturating_sub(tail_chars).max(60);
            let snippet = util::truncate_snippet(summary, budget);
            let summary_chars = util::strip_markup(summary).chars().count();
            truncated = summary_chars + tail_chars > SNIPPET_MAX_CHARS;
            format!("{snippet}{tail}")
        }
        None => {
            if tail.is_empty() {
                util::first_chars(&study.title, TITLE_FALLBACK_CHARS)
            } else {
                tail.trim_start_matches('｜').to_string()
            }
        }
    };
    let body = if body.chars().count() > SNIPPET_MAX_CHARS {
        truncated = true;
        util::truncate_snippet(&body, SNIPPET_MAX_CHARS)
    } else {
        body
    };
    (body, truncated)
}

/// 解析单条 `study`；缺 `nctId` 返回 Err（无法构造 id）。
pub fn parse_clinicaltrials_study(value: &Value) -> Result<CtStudy, String> {
    let protocol = value
        .get("protocolSection")
        .ok_or_else(|| "缺少 protocolSection".to_string())?;
    let identification = protocol
        .get("identificationModule")
        .ok_or_else(|| "缺少 identificationModule".to_string())?;
    let nct_id = string_field(identification, "nctId").ok_or_else(|| "缺少 nctId".to_string())?;

    let brief_title = string_field(identification, "briefTitle");
    let official_title = string_field(identification, "officialTitle");
    let title = brief_title
        .or(official_title)
        .map(|title| util::strip_markup(&title))
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| format!("ClinicalTrials.gov 记录 {nct_id}"));

    let status_module = protocol.get("statusModule");
    let overall_status = status_module.and_then(|module| string_field(module, "overallStatus"));
    let start_date = status_module
        .and_then(|module| module.get("startDateStruct"))
        .and_then(|date| string_field(date, "date"));
    let first_post_date = status_module
        .and_then(|module| module.get("studyFirstPostDateStruct"))
        .and_then(|date| string_field(date, "date"))
        .or_else(|| status_module.and_then(|module| string_field(module, "studyFirstPostDate")));
    // 首次公开年：startDateStruct → studyFirstPostDate；绝不用 lastUpdatePostDate（B1 §3.1）。
    let year = start_date
        .as_deref()
        .and_then(util::year_from_text)
        .or_else(|| first_post_date.as_deref().and_then(util::year_from_text));

    let design_module = protocol.get("designModule");
    let mut phases = design_module
        .and_then(|module| module.get("phases"))
        .map(collect_strings)
        .unwrap_or_default();
    if phases.is_empty() {
        if let Some(phase) = design_module.and_then(|module| string_field(module, "phase")) {
            phases.push(phase);
        }
    }
    let enrollment = design_module
        .and_then(|module| module.get("enrollmentInfo"))
        .and_then(|info| i64_field(info, "count"));

    let brief_summary = protocol
        .get("descriptionModule")
        .and_then(|module| string_field(module, "briefSummary"))
        .map(|summary| util::strip_markup(&summary))
        .filter(|summary| !summary.is_empty());
    let conditions = protocol
        .get("conditionsModule")
        .and_then(|module| module.get("conditions"))
        .map(collect_strings)
        .unwrap_or_default();
    let interventions = collect_interventions(protocol);
    let version_holder = value
        .pointer("/derivedSection/miscInfoModule/versionHolder")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string);

    let mut study = CtStudy {
        nct_id: nct_id.clone(),
        title,
        year,
        url: format!("https://clinicaltrials.gov/study/{nct_id}"),
        snippet: String::new(),
        snippet_truncated: false,
        brief_summary,
        overall_status,
        phases,
        enrollment,
        version_holder,
        conditions,
        interventions,
    };
    let (snippet, truncated) = build_snippet(&study);
    study.snippet = snippet;
    study.snippet_truncated = truncated;
    Ok(study)
}

/// 由归一化记录构造 `SearchHit` + `HitSidecar`。
pub fn hit_from_study(study: &CtStudy, retrieved_at: &str) -> (SearchHit, HitSidecar) {
    let hit = SearchHit {
        source: SourceId::Clinicaltrials,
        id: format!("clinicaltrials:{}", study.nct_id),
        title: study.title.clone(),
        year: study.year,
        url: study.url.clone(),
        snippet: study.snippet.clone(),
        retrieved_at: retrieved_at.to_string(),
        license: LicenseCode::PublicDomainWithTerms,
    };
    let sidecar = HitSidecar {
        hit_id: hit.id.clone(),
        cluster_id: String::new(),
        doi: None,
        pmid: None,
        pmcid: None,
        nct_id: Some(study.nct_id.clone()),
        authors_short: None,
        journal: None,
        citation_count: None,
        is_retracted: None,
        license_raw: None,
        license_inferred: Some(false),
        data_license: Some("public-domain-with-terms".to_string()),
    };
    (hit, sidecar)
}

// ---------------------------------------------------------------------------
// 检索式与 URL
// ---------------------------------------------------------------------------

/// 构造 CT.gov 的 `query.term`（含时间窗）。
pub fn build_term(query: &SearchQuery) -> String {
    let text = query.text.trim();
    let mut term = if text.is_empty() { "AREA[StudyType]INTERVENTIONAL".to_string() } else { text.to_string() };
    let expanded: Vec<&str> = query
        .expanded
        .iter()
        .map(|item| item.trim())
        .filter(|item| !item.is_empty())
        .collect();
    if !expanded.is_empty() {
        term = format!("({term}) OR ({})", expanded.join(" OR "));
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
    match (date_from, date_to) {
        (Some(from), Some(to)) => {
            term = format!("({term}) AND AREA[StartDate]RANGE[{from}, {to}]");
        }
        (Some(from), None) => {
            term = format!("({term}) AND AREA[StartDate]RANGE[{from}, MAX]");
        }
        (None, Some(to)) => {
            term = format!("({term}) AND AREA[StartDate]RANGE[MIN, {to}]");
        }
        (None, None) => {}
    }
    term
}

fn studies_url(term: &str, size: usize, page_token: Option<&str>) -> Option<String> {
    let size = size.to_string();
    let mut params: Vec<(&str, &str)> = vec![
        ("query.term", term),
        ("pageSize", size.as_str()),
    ];
    if let Some(token) = page_token {
        params.push(("pageToken", token));
    }
    util::build_url(STUDIES_BASE, &params)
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

fn status_note(version: &CtVersion) -> String {
    let api_version = version.api_version.clone().unwrap_or_else(|| "未知".to_string());
    let data_timestamp = version
        .data_timestamp
        .clone()
        .unwrap_or_else(|| "未知".to_string());
    format!("apiVersion={api_version}；dataTimestamp={data_timestamp}；数据取自 ClinicalTrials.gov，处理于 {data_timestamp}")
}

pub async fn search(
    client: &reqwest::Client,
    query: &SearchQuery,
    options: &SearchOptions,
) -> SourceResult {
    let started = Instant::now();
    let deadline = Deadline::after(options.per_source_timeout);
    let mut pacing = Pacing::new(RATE_INTERVAL);
    let limit = options.limit_per_source.clamp(1, 10_000);
    let page_size = limit.clamp(1, PAGE_SIZE_MAX);
    let term = build_term(query);
    let retrieved_at = util::now_utc_rfc3339();
    let mut attempts: u32 = 0;

    // ---- 版本信息（失败不阻塞检索）----
    let mut version = CtVersion::default();
    let mut version_note: Option<String> = None;
    let mut version_ok = false;
    if let Some(url) = util::build_url(VERSION_BASE, &[]) {
        pacing.wait().await;
        match util::send_with_retries(client, SOURCE_LABEL, &url, &deadline, options.max_retries, None).await {
            Ok(outcome) => {
                attempts = attempts.saturating_add(outcome.attempts);
                version_ok = true;
                if let Ok(value) = serde_json::from_str::<Value>(&outcome.body) {
                    version = parse_version(&value);
                }
            }
            Err(failure) => {
                attempts = attempts.saturating_add(failure.attempts);
                version_note = Some(format!("版本接口失败：{}", util::failure_note(&failure)));
            }
        }
    }

    // ---- studies 翻页 ----
    let mut hits: Vec<SearchHit> = Vec::new();
    let mut sidecars: Vec<HitSidecar> = Vec::new();
    let mut http_status: u16 = 0;
    let mut pages_fetched: usize = 0;
    let mut page_token: Option<String> = None;
    let mut partial_note: Option<String> = None;
    let mut any_truncated = false;

    loop {
        let Some(url) = studies_url(&term, page_size, page_token.as_deref()) else {
            let failure = schema_failure("ClinicalTrials.gov 请求地址构造失败".to_string());
            let mut result = util::failure_result(SourceId::Clinicaltrials, &failure, term);
            result.status.attempts = attempts.saturating_add(1);
            result.status.elapsed_ms = util::elapsed_ms(started);
            return result;
        };
        pacing.wait().await;
        let outcome =
            match util::send_with_retries(client, SOURCE_LABEL, &url, &deadline, options.max_retries, None)
                .await
            {
                Ok(outcome) => outcome,
                Err(failure) => {
                    attempts = attempts.saturating_add(failure.attempts);
                    let note = util::failure_note(&failure);
                    if hits.is_empty() {
                        let mut result = util::failure_result(
                            SourceId::Clinicaltrials,
                            &failure,
                            term.clone(),
                        );
                        result.status.attempts = attempts;
                        result.status.elapsed_ms = util::elapsed_ms(started);
                        return result;
                    }
                    partial_note = Some(format!("第 {} 页失败：{note}", pages_fetched + 1));
                    break;
                }
            };
        attempts = attempts.saturating_add(outcome.attempts);
        http_status = outcome.http_status;
        pages_fetched += 1;

        let value: Value = match serde_json::from_str(&outcome.body) {
            Ok(value) => value,
            Err(error) => {
                let failure = schema_failure(format!("studies JSON 解析失败：{error}"));
                let mut result =
                    util::failure_result(SourceId::Clinicaltrials, &failure, term.clone());
                result.status.attempts = attempts;
                result.status.elapsed_ms = util::elapsed_ms(started);
                result.status.http_status = Some(http_status);
                return result;
            }
        };
        let studies = match value.get("studies") {
            Some(Value::Array(studies)) => studies,
            Some(_) => {
                let failure = schema_failure("studies 不是数组".to_string());
                let mut result =
                    util::failure_result(SourceId::Clinicaltrials, &failure, term.clone());
                result.status.attempts = attempts;
                result.status.elapsed_ms = util::elapsed_ms(started);
                return result;
            }
            None => {
                let failure = schema_failure("响应缺少 studies 数组".to_string());
                let mut result =
                    util::failure_result(SourceId::Clinicaltrials, &failure, term.clone());
                result.status.attempts = attempts;
                result.status.elapsed_ms = util::elapsed_ms(started);
                return result;
            }
        };

        let mut parse_failures = 0usize;
        let page_len = studies.len();
        for study in studies {
            match parse_clinicaltrials_study(study) {
                Ok(study) => {
                    any_truncated |= study.snippet_truncated;
                    let (hit, sidecar) = hit_from_study(&study, &retrieved_at);
                    hits.push(hit);
                    sidecars.push(sidecar);
                }
                Err(_) => parse_failures += 1,
            }
        }
        if page_len > 0 && parse_failures * 5 > page_len {
            let failure = schema_failure(format!(
                "ClinicalTrials.gov 记录缺失 {parse_failures}/{page_len}，判定结构变化"
            ));
            let mut result = util::failure_result(SourceId::Clinicaltrials, &failure, term.clone());
            result.status.attempts = attempts;
            result.status.elapsed_ms = util::elapsed_ms(started);
            result.status.http_status = Some(http_status);
            return result;
        }
        if parse_failures > 0 {
            log::warn!("{SOURCE_LABEL} 解析失败 {parse_failures} 条（未超 20% 阈值，已跳过）");
        }

        // 静默截断：返回条数 < 请求数且 token 非空 → 继续翻页（B1 §2.3 坑 3）。
        let next_token = value
            .get("nextPageToken")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|token| !token.is_empty())
            .map(str::to_string);
        let continue_paging = hits.len() < limit && next_token.is_some() && pages_fetched < MAX_PAGES;
        if continue_paging {
            page_token = next_token;
            continue;
        }
        break;
    }

    hits.truncate(limit);
    sidecars.truncate(limit);

    let returned = hits.len();
    let mut status = SourceStatus::new(SourceId::Clinicaltrials);
    let state = if partial_note.is_some() {
        SourceState::Partial
    } else if returned == 0 {
        SourceState::Empty
    } else {
        SourceState::Ok
    };
    status.state = state;
    status.hits = returned as i64;
    status.hits_known = false;
    status.returned = returned;
    status.attempts = attempts;
    status.elapsed_ms = util::elapsed_ms(started);
    status.http_status = if http_status > 0 { Some(http_status) } else { None };

    let mut notes: Vec<String> = Vec::new();
    if version_ok {
        notes.push(status_note(&version));
    } else if let Some(note) = version_note {
        notes.push(note);
    }
    if any_truncated {
        notes.push("摘要已截断".to_string());
    } else {
        // 合规：必须声明是否对内容做过修改（B1 §2.3 条款③）。
        notes.push("本方未作修改".to_string());
    }
    if let Some(note) = partial_note {
        notes.push(note);
    }
    notes.push(format!("翻页 {pages_fetched} 次，pageSize={page_size}"));
    status.note = Some(notes.join("；"));

    log::info!(
        "{SOURCE_LABEL} 完成：返回 {returned} 条，状态 {:?}，{}ms",
        status.state,
        util::elapsed_ms(started)
    );

    SourceResult {
        status,
        effective_query: term,
        hits,
        sidecars,
    }
}
