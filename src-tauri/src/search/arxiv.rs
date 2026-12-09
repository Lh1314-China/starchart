//! arXiv 适配器（v3 接入层免费源，无需 key）。
//!
//! 契约要点：
//! - 端点 `GET https://export.arxiv.org/api/query`，Atom XML 响应；
//! - 速率：arXiv 官方要求 1 req/3s → 相邻请求间隔 ≥3s（`util::Pacing`）；
//! - 重试：429 / 5xx / 超时走 `util::send_with_retries`（退避 1s→3s±20%，
//!   `Retry-After` 优先、超过 120s 不等待；4xx 不重试）；
//! - 解析：quick-xml 流式解析；命名空间用 local name 匹配，实体（`&amp;` / `&lt;` /
//!   `&#8211;`）先按原样缓冲、最后交给 `util::strip_markup` 统一解实体，避免提前把
//!   `&lt;` 解成 `<` 被当成标签误删；summary 多段/换行由 `collapse_whitespace` 归一；
//! - 语义：arXiv 是预印本库，`HitSidecar` 没有 source_type 字段，这里用
//!   `journal = "arXiv"` 标明来源；license 接口不提供 → `LicenseCode::Unknown`；
//! - 损坏 XML / 有命中数却无 entry → `SchemaChanged`，绝不静默当 0 条。

use std::time::{Duration, Instant};

use quick_xml::events::{BytesStart, Event};
use quick_xml::{Reader, XmlVersion};

use crate::search::types::{
    HitSidecar, LicenseCode, SearchHit, SearchOptions, SearchQuery, SourceId, SourceResult,
    SourceState, SourceStatus,
};
use crate::search::util::{self, Deadline, Pacing, RequestFailure};

const SEARCH_BASE: &str = "https://export.arxiv.org/api/query";
/// arXiv 官方要求 1 请求 / 3 秒。
const RATE_INTERVAL: Duration = Duration::from_secs(3);
/// arXiv API 的 max_results 上限。
const MAX_RESULTS_MAX: usize = 2000;
const SNIPPET_MAX_CHARS: usize = 320;
const TITLE_FALLBACK_CHARS: usize = 120;
const SOURCE_LABEL: &str = "arXiv";
const JOURNAL_NAME: &str = "arXiv";

// ---------------------------------------------------------------------------
// 解析（纯函数，供适配器与集成测试共用）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct ArxivFeed {
    /// `<opensearch:totalResults>`；未知时 None。
    pub total_results: Option<i64>,
    pub entries: Vec<ArxivItem>,
    /// 有 `<entry>` 但缺 id/title 而被跳过的条数。
    pub skipped_entries: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArxivError {
    /// XML 损坏 / 根元素不是 feed / 标签未闭合：判 `schema_changed`，不当 0 条。
    Malformed(String),
}

/// 单条 arXiv 记录归一化结果。
#[derive(Debug, Clone)]
pub struct ArxivItem {
    /// 归一化后的 arXiv 编号（去版本号；老式编号保留 `math/0505548` 的斜杠）。
    pub arxiv_id: String,
    pub title: String,
    pub year: Option<i32>,
    pub url: String,
    pub snippet: String,
    pub authors_short: Option<String>,
    pub doi: Option<String>,
}

#[derive(Default)]
struct EntryDraft {
    id: Option<String>,
    title: Option<String>,
    published: Option<String>,
    summary: Option<String>,
    authors: Vec<String>,
    url: Option<String>,
    doi: Option<String>,
}

struct ActiveText {
    tag: &'static str,
    buffer: String,
}

fn local_name(start: &BytesStart<'_>) -> String {
    start.local_name().as_ref().to_string()
}

fn attr_value(start: &BytesStart<'_>, key: &str) -> Option<String> {
    for attribute in start.attributes().flatten() {
        if attribute.key.as_ref() == key {
            if let Ok(value) = attribute.normalized_value(XmlVersion::Implicit1_0) {
                let value = value.trim().to_string();
                if !value.is_empty() {
                    return Some(value);
                }
            }
        }
    }
    None
}

/// 记录 `<link …/>`：alternate 是正文页，`title="doi"`/`rel="related"` 是 DOI。
fn apply_link(draft: &mut EntryDraft, start: &BytesStart<'_>) {
    let Some(href) = attr_value(start, "href") else {
        return;
    };
    let rel = attr_value(start, "rel").unwrap_or_default();
    let title = attr_value(start, "title").unwrap_or_default();
    if rel == "alternate" && draft.url.is_none() {
        draft.url = Some(href.clone());
    }
    if title.eq_ignore_ascii_case("doi") && draft.doi.is_none() {
        draft.doi = Some(href);
    }
}

fn finish_text(draft: &mut EntryDraft, pending: &ActiveText) {
    if pending.buffer.trim().is_empty() {
        return;
    }
    match pending.tag {
        "id" => {
            if draft.id.is_none() {
                draft.id = Some(util::strip_markup(&pending.buffer));
            }
        }
        "title" => {
            if draft.title.is_none() {
                // 标题保持原样（含实体），到 into_item 时只 strip 一次：
                // 提前解实体再 strip 会把正文里的 `<` 误当标签。
                draft.title = Some(pending.buffer.clone());
            }
        }
        "published" => {
            if draft.published.is_none() {
                draft.published = Some(util::strip_markup(&pending.buffer));
            }
        }
        "summary" => {
            if draft.summary.is_none() {
                // 摘要保持原样，由 truncate_snippet 统一 strip+解实体（只做一次）。
                draft.summary = Some(pending.buffer.clone());
            }
        }
        "name" => draft.authors.push(util::strip_markup(&pending.buffer)),
        "doi" => {
            if draft.doi.is_none() {
                draft.doi = Some(util::strip_markup(&pending.buffer));
            }
        }
        _ => {}
    }
}

/// 去掉 abs URL 前缀与版本号：`http://arxiv.org/abs/2312.10793v3` → `2312.10793`。
///
/// 版本号不稳定（同一论文会返回 v2/v3），hit id 用去版本号的规范编号；`url` 仍用
/// API 给的 abs 链接。
pub fn normalize_arxiv_id(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let without_scheme = raw
        .strip_prefix("http://")
        .or_else(|| raw.strip_prefix("https://"))
        .unwrap_or(raw);
    let id = match without_scheme.find("/abs/") {
        Some(position) => &without_scheme[position + "/abs/".len()..],
        None => without_scheme,
    };
    let id = id
        .split(['?', '#'])
        .next()
        .unwrap_or(id)
        .trim_end_matches('/')
        .trim();
    if id.is_empty() {
        return None;
    }
    Some(strip_version(id))
}

fn strip_version(id: &str) -> String {
    if let Some(position) = id.rfind('v') {
        let tail = &id[position + 1..];
        let before = id[..position].chars().next_back();
        if !tail.is_empty()
            && tail.chars().all(|ch| ch.is_ascii_digit())
            && before.is_some_and(|ch| ch.is_ascii_digit())
        {
            return id[..position].to_string();
        }
    }
    id.to_string()
}

impl EntryDraft {
    fn into_item(self) -> Option<ArxivItem> {
        // 缺 id / title 的 entry 跳过（arXiv 偶尔返回空的占位 entry）。
        let arxiv_id = normalize_arxiv_id(self.id.as_deref()?)?;
        let raw_title = self.title?;
        let title = util::strip_markup(&raw_title);
        if title.is_empty() {
            return None;
        }
        let year = self.published.as_deref().and_then(util::year_from_text);
        let url = self
            .url
            .unwrap_or_else(|| format!("https://arxiv.org/abs/{arxiv_id}"));

        // summary 以原始形式保存（含实体），truncate_snippet 只 strip/解实体一次；
        // 若提前解实体，正文里的 `k<n` 会被下一次 strip 误当标签吞掉后续内容。
        let snippet = match self.summary.as_deref().map(|raw| {
            util::truncate_snippet(raw, SNIPPET_MAX_CHARS)
        }) {
            Some(snippet) if !snippet.is_empty() => snippet,
            _ => {
                let title_prefix = util::first_chars(&raw_title, TITLE_FALLBACK_CHARS);
                format!("{title_prefix}（arXiv 无摘要）")
            }
        };

        let authors_short = if self.authors.is_empty() {
            None
        } else {
            util::short_authors(&self.authors.join(", "))
        };
        let doi = util::normalize_doi(self.doi.as_deref());

        Some(ArxivItem {
            arxiv_id,
            title,
            year,
            url,
            snippet,
            authors_short,
            doi,
        })
    }
}

/// 解析 arXiv Atom feed。
pub fn parse_arxiv_feed(xml: &str) -> Result<ArxivFeed, ArxivError> {
    let mut reader = Reader::from_str(xml);
    let mut total_results: Option<i64> = None;
    let mut entries: Vec<ArxivItem> = Vec::new();
    let mut skipped_entries: usize = 0;
    let mut current: Option<EntryDraft> = None;
    let mut active: Option<ActiveText> = None;
    let mut saw_feed = false;
    // 追踪标签嵌套深度：EOF 时深度不为 0 = XML 不完整（quick-xml 对未闭合标签
    // 不一定会报错，这里显式兜住，避免把截断的 XML 当 0 条）。
    let mut depth: i32 = 0;

    loop {
        match reader.read_event() {
            Err(error) => {
                return Err(ArxivError::Malformed(format!("XML 解析失败：{error}")));
            }
            Ok(Event::Eof) => break,
            Ok(Event::Start(start)) => {
                depth = depth.saturating_add(1);
                let name = local_name(&start);
                if name == "feed" {
                    saw_feed = true;
                } else if name == "entry" {
                    current = Some(EntryDraft::default());
                } else if name == "totalResults" {
                    active = Some(ActiveText {
                        tag: "totalResults",
                        buffer: String::new(),
                    });
                } else if let Some(draft) = current.as_mut() {
                    let tag: Option<&'static str> = match name.as_str() {
                        "id" => Some("id"),
                        "title" => Some("title"),
                        "published" => Some("published"),
                        "summary" => Some("summary"),
                        "name" => Some("name"),
                        "doi" => Some("doi"),
                        _ => None,
                    };
                    if let Some(tag) = tag {
                        active = Some(ActiveText {
                            tag,
                            buffer: String::new(),
                        });
                    } else if name == "link" {
                        apply_link(draft, &start);
                    }
                }
            }
            Ok(Event::Empty(start)) => {
                let name = local_name(&start);
                if name == "link" {
                    if let Some(draft) = current.as_mut() {
                        apply_link(draft, &start);
                    }
                }
            }
            Ok(Event::Text(text)) => {
                if let Some(active) = active.as_mut() {
                    active.buffer.push_str(&text.into_inner());
                }
            }
            Ok(Event::CData(cdata)) => {
                if let Some(active) = active.as_mut() {
                    active.buffer.push_str(cdata.as_ref());
                }
            }
            Ok(Event::GeneralRef(reference)) => {
                // 保留实体原样（`&name;`），最后统一由 strip_markup 解码：
                // 若提前解成 `<`，strip_markup 会把它误当标签起点，吞掉后续正文。
                if let Some(active) = active.as_mut() {
                    active.buffer.push('&');
                    active.buffer.push_str(&reference.into_inner());
                    active.buffer.push(';');
                }
            }
            Ok(Event::End(end)) => {
                depth = depth.saturating_sub(1);
                let name = end.local_name().as_ref().to_string();
                if let Some(pending) = active.take() {
                    if pending.tag == name {
                        if pending.tag == "totalResults" {
                            total_results = util::strip_markup(&pending.buffer)
                                .trim()
                                .parse::<i64>()
                                .ok();
                        } else if let Some(draft) = current.as_mut() {
                            finish_text(draft, &pending);
                        }
                    } else {
                        // 不是我们跟踪的字段（例如 </author>），把缓冲放回去继续等。
                        active = Some(pending);
                    }
                }
                if name == "entry" {
                    if let Some(draft) = current.take() {
                        match draft.into_item() {
                            Some(item) => entries.push(item),
                            None => skipped_entries += 1,
                        }
                    }
                }
            }
            _ => {}
        }
    }

    if !saw_feed {
        return Err(ArxivError::Malformed(
            "缺少 <feed> 根元素（不是 Atom feed）".to_string(),
        ));
    }
    if depth != 0 || current.is_some() {
        return Err(ArxivError::Malformed(format!(
            "XML 不完整：仍有 {} 层标签未闭合",
            depth.max(0)
        )));
    }

    Ok(ArxivFeed {
        total_results,
        entries,
        skipped_entries,
    })
}

/// 由归一化记录构造 `SearchHit` + `HitSidecar`。
pub fn hit_from_item(item: &ArxivItem, retrieved_at: &str) -> (SearchHit, HitSidecar) {
    let hit = SearchHit {
        source: SourceId::Arxiv,
        id: format!("arxiv:{}", item.arxiv_id),
        title: item.title.clone(),
        year: item.year,
        url: item.url.clone(),
        snippet: item.snippet.clone(),
        retrieved_at: retrieved_at.to_string(),
        // arXiv 检索接口不返回逐条 license；元数据许可不能替论文正文授权。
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
        journal: Some(JOURNAL_NAME.to_string()),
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

/// 构造 `search_query=all:{text}`（任务契约的固定写法；不做同义词扩展）。
pub fn build_query(query: &SearchQuery) -> String {
    let text = query.text.trim();
    if text.is_empty() {
        "all:*".to_string()
    } else {
        format!("all:{text}")
    }
}

fn search_url(base: &str, search_query: &str, max_results: usize) -> Option<String> {
    let max_results_value = max_results.to_string();
    util::build_url(
        base,
        &[
            ("search_query", search_query),
            ("start", "0"),
            ("max_results", max_results_value.as_str()),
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
    let max_results = options.limit_per_source.clamp(1, MAX_RESULTS_MAX);
    let retrieved_at = util::now_utc_rfc3339();

    let Some(url) = search_url(base, &effective_query, max_results) else {
        let failure = schema_failure("arXiv 请求地址构造失败".to_string());
        let mut result = util::failure_result(SourceId::Arxiv, &failure, effective_query);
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
            let mut result = util::failure_result(SourceId::Arxiv, &failure, effective_query.clone());
            result.status.elapsed_ms = util::elapsed_ms(started);
            return result;
        }
    };

    let feed = match parse_arxiv_feed(&outcome.body) {
        Ok(feed) => feed,
        Err(ArxivError::Malformed(message)) => {
            // 损坏 XML 绝不当 0 条：按 schema_changed 上报（B1 §5.4）。
            let failure = schema_failure(format!("arXiv 结构变化：{message}"));
            let mut result = util::failure_result(SourceId::Arxiv, &failure, effective_query.clone());
            result.status.attempts = outcome.attempts;
            result.status.elapsed_ms = util::elapsed_ms(started);
            result.status.http_status = Some(outcome.http_status);
            return result;
        }
    };

    let mut hits: Vec<SearchHit> = Vec::new();
    let mut sidecars: Vec<HitSidecar> = Vec::new();
    for item in &feed.entries {
        let (hit, sidecar) = hit_from_item(item, &retrieved_at);
        hits.push(hit);
        sidecars.push(sidecar);
    }
    hits.truncate(max_results);
    sidecars.truncate(max_results);

    let returned = hits.len();
    let known_total = feed.total_results;
    let mut status = SourceStatus::new(SourceId::Arxiv);
    status.state = if returned == 0 && known_total.unwrap_or(0) > 0 {
        // 有命中数却一条没解析出来：不能假装 Empty。
        SourceState::SchemaChanged
    } else if returned == 0 {
        SourceState::Empty
    } else {
        SourceState::Ok
    };
    status.hits = known_total.unwrap_or(returned as i64);
    status.hits_known = known_total.is_some();
    status.returned = returned;
    status.attempts = outcome.attempts;
    status.elapsed_ms = util::elapsed_ms(started);
    status.http_status = Some(outcome.http_status);
    status.note = Some(format!(
        "search_query={effective_query}；max_results={max_results}"
    ));
    if status.state == SourceState::SchemaChanged {
        status.note = Some(format!(
            "arXiv 报告 {} 条命中但未解析出 entry，判定结构变化",
            known_total.unwrap_or(0)
        ));
    } else if feed.skipped_entries > 0 {
        status.note = Some(format!(
            "search_query={effective_query}；跳过 {} 条缺 id/title 的 entry",
            feed.skipped_entries
        ));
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
