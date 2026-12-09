//! PubMed（NCBI E-utilities）适配器。
//!
//! 两阶段（B1 §2.1）：`esearch` 拿 PMID / count / querytranslation → `esummary` 拿元数据 →
//! **只对最终展示的前 K≤10 条** `efetch`（XML）补摘要。
//!
//! 坑位处理：
//! - `articleids` 只认 `idtype=doi` 与 `idtype=pmc`，**不把 `pii` 当第二标识**；
//! - `efetch` 首行是 `<ERROR>` 或 XML 解析失败 → `schema_changed`，不当 0 条；
//! - 摘要、版权声明只从 `efetch` 取；没取到的条目用标题前 120 字符兜底（禁止占位符）。

use std::time::{Duration, Instant};

use quick_xml::events::{BytesStart, Event};
use quick_xml::{Reader, XmlVersion};
use serde_json::Value;

use crate::search::types::{
    HitSidecar, LicenseCode, SearchHit, SearchOptions, SearchQuery, SourceId, SourceResult, SourceState,
    SourceStatus,
};
use crate::search::util::{self, Deadline, Pacing, RequestFailure};

const ESEARCH_BASE: &str = "https://eutils.ncbi.nlm.nih.gov/entrez/eutils/esearch.fcgi";
const ESUMMARY_BASE: &str = "https://eutils.ncbi.nlm.nih.gov/entrez/eutils/esummary.fcgi";
const EFETCH_BASE: &str = "https://eutils.ncbi.nlm.nih.gov/entrez/eutils/efetch.fcgi";
/// 无 key 时 NCBI 限 3 请求/秒 → 340ms 最小间隔。
const RATE_INTERVAL: Duration = Duration::from_millis(340);
/// 只对前 K 条补摘要（B1 §2.1 坑 1）。
const EFETCH_TOP_K: usize = 10;
const SNIPPET_MAX_CHARS: usize = 320;
const TITLE_FALLBACK_CHARS: usize = 120;
const SOURCE_LABEL: &str = "PubMed";

// ---------------------------------------------------------------------------
// 解析（纯函数，供单测直接用 fixture 调用）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EsearchResult {
    pub count: i64,
    pub idlist: Vec<String>,
    pub querytranslation: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EsearchError {
    /// 体内限流（HTTP 200 + `{"error":"API rate limit exceeded"}`）。
    RateLimited,
    /// 体内其它错误（参数/库名错等）。
    BodyError(String),
    /// JSON 结构变化或解析失败。
    Malformed(String),
}

/// 解析 `esearch.fcgi?retmode=json` 响应。
pub fn parse_esearch_json(body: &str) -> Result<EsearchResult, EsearchError> {
    let value: Value = serde_json::from_str(body)
        .map_err(|error| EsearchError::Malformed(format!("JSON 解析失败：{error}")))?;

    // NCBI 限流不一定给 HTTP 429，可能 200 + 体内 error（B1 §5.4）。
    if let Some(error) = value.get("error").and_then(Value::as_str) {
        let lower = error.to_lowercase();
        if lower.contains("rate limit") || lower.contains("too many requests") || lower.contains("exceeded") {
            return Err(EsearchError::RateLimited);
        }
        return Err(EsearchError::BodyError(error.to_string()));
    }

    let result = value
        .get("esearchresult")
        .ok_or_else(|| EsearchError::Malformed("缺少 esearchresult".to_string()))?;
    let count = as_i64(result.get("count"))
        .ok_or_else(|| EsearchError::Malformed("esearchresult.count 缺失或非数字".to_string()))?;
    let idlist = result
        .get("idlist")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_string)
                .collect::<Vec<String>>()
        })
        .ok_or_else(|| EsearchError::Malformed("esearchresult.idlist 缺失".to_string()))?;
    let querytranslation = result
        .get("querytranslation")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string);

    Ok(EsearchResult {
        count,
        idlist,
        querytranslation,
    })
}

fn as_i64(value: Option<&Value>) -> Option<i64> {
    match value? {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.to_string().parse().ok()),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

/// 单条 `esummary` 记录（`result.<pmid>` 对象）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EsummaryItem {
    pub pmid: String,
    pub title: String,
    pub sort_pubdate: Option<String>,
    pub pubdate: Option<String>,
    pub epubdate: Option<String>,
    pub journal: Option<String>,
    pub authors: Vec<String>,
    pub doi: Option<String>,
    pub pmcid: Option<String>,
    pub pub_types: Vec<String>,
}

/// 解析单条 `esummary` 记录；缺 `uid` 视为结构变化。
pub fn parse_esummary_item(value: &Value) -> Result<EsummaryItem, String> {
    let pmid = value
        .get("uid")
        .and_then(|uid| match uid {
            Value::String(text) => Some(text.trim().to_string()),
            Value::Number(number) => Some(number.to_string()),
            _ => None,
        })
        .filter(|uid| !uid.is_empty())
        .ok_or_else(|| "esummary 记录缺少 uid".to_string())?;

    let title = value
        .get("title")
        .and_then(Value::as_str)
        .map(util::strip_markup)
        .unwrap_or_default();
    let journal = string_field(value, "fulljournalname").or_else(|| string_field(value, "source"));

    let mut authors: Vec<String> = Vec::new();
    if let Some(items) = value.get("authors").and_then(Value::as_array) {
        for item in items {
            // 样例里是姓名数组；真实接口是对象数组，两种都收。
            let name = item
                .as_str()
                .map(str::trim)
                .or_else(|| item.get("name").and_then(Value::as_str).map(str::trim))
                .filter(|name| !name.is_empty());
            if let Some(name) = name {
                authors.push(name.to_string());
            }
        }
    }

    let mut doi = None;
    let mut pmcid = None;
    if let Some(ids) = value.get("articleids").and_then(Value::as_array) {
        for id in ids {
            let id_type = id.get("idtype").and_then(Value::as_str).map(str::trim).unwrap_or_default();
            let raw = id.get("value").and_then(Value::as_str);
            match id_type.to_ascii_lowercase().as_str() {
                "doi" => {
                    if doi.is_none() {
                        doi = util::normalize_doi(raw);
                    }
                }
                // 只认 pmc；`pmcid` 形态是 "pmc-id: PMC…;"，同样归一到 PMC 号。
                "pmc" | "pmcid" => {
                    if pmcid.is_none() {
                        pmcid = util::normalize_pmcid(raw);
                    }
                }
                // pii 与 doi 可能同值，按设计不当作第二标识（B1 §2.1 坑 2）。
                _ => {}
            }
        }
    }

    let pub_types = value
        .get("pubtype")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect::<Vec<String>>()
        })
        .unwrap_or_default();

    Ok(EsummaryItem {
        pmid,
        title,
        sort_pubdate: string_field(value, "sortpubdate"),
        pubdate: string_field(value, "pubdate"),
        epubdate: string_field(value, "epubdate"),
        journal,
        authors,
        doi,
        pmcid,
        pub_types,
    })
}

fn string_field(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

/// 解析整个 `esummary` 响应，返回按 `uids` 顺序排列的记录。
pub fn parse_esummary_response(body: &str) -> Result<Vec<EsummaryItem>, String> {
    let value: Value = serde_json::from_str(body).map_err(|error| format!("JSON 解析失败：{error}"))?;
    if let Some(error) = value.get("error").and_then(Value::as_str) {
        return Err(format!("esummary 返回错误：{error}"));
    }
    let result = value
        .get("result")
        .and_then(Value::as_object)
        .ok_or_else(|| "esummary 缺少 result 对象".to_string())?;
    let mut items = Vec::new();
    if let Some(uids) = result.get("uids").and_then(Value::as_array) {
        for uid in uids {
            let Some(uid) = uid.as_str() else { continue };
            if let Some(entry) = result.get(uid) {
                if let Ok(item) = parse_esummary_item(entry) {
                    items.push(item);
                }
            }
        }
    } else {
        // 没有 uids 时退化为遍历 result 里的对象键（跳过 "uids"）。
        for (key, entry) in result {
            if key == "uids" || !entry.is_object() {
                continue;
            }
            if let Ok(item) = parse_esummary_item(entry) {
                items.push(item);
            }
        }
    }
    Ok(items)
}

/// 首次公开年：优先 `sortpubdate`，其次 `pubdate`、`epubdate`（B1 §3.1）。
pub fn summary_year(item: &EsummaryItem) -> Option<i32> {
    item.sort_pubdate
        .as_deref()
        .and_then(util::year_from_text)
        .or_else(|| item.pubdate.as_deref().and_then(util::year_from_text))
        .or_else(|| item.epubdate.as_deref().and_then(util::year_from_text))
}

/// 由 `esummary` 记录构造 `SearchHit` + `HitSidecar`（无摘要时的兜底也在这一步）。
pub fn hit_from_summary(item: &EsummaryItem, retrieved_at: &str) -> (SearchHit, HitSidecar) {
    let pmid = item.pmid.clone();
    let title = if item.title.trim().is_empty() {
        format!("PubMed 记录 {pmid}")
    } else {
        item.title.trim().to_string()
    };
    let fallback = util::first_chars(&title, TITLE_FALLBACK_CHARS);
    let snippet = if fallback.trim().is_empty() {
        format!("PMID：{pmid}")
    } else {
        fallback
    };
    let hit = SearchHit {
        source: SourceId::Pubmed,
        id: format!("pubmed:{pmid}"),
        title,
        year: summary_year(item),
        url: format!("https://pubmed.ncbi.nlm.nih.gov/{pmid}/"),
        snippet,
        retrieved_at: retrieved_at.to_string(),
        // 无 license 字段：推定 publisher-copyright（B1 §3.4），版权原文由 efetch 补。
        license: LicenseCode::PublisherCopyright,
    };
    let sidecar = HitSidecar {
        hit_id: hit.id.clone(),
        cluster_id: String::new(),
        doi: item.doi.clone(),
        pmid: Some(pmid),
        pmcid: item.pmcid.clone(),
        nct_id: None,
        authors_short: util::short_authors(&item.authors.join(", ")),
        journal: item.journal.clone(),
        citation_count: None,
        is_retracted: None,
        license_raw: None,
        license_inferred: Some(true),
        data_license: None,
    };
    (hit, sidecar)
}

/// PubMed 许可推定：恒为 `publisher-copyright`；`CopyrightInformation` 原样进 `licenseRaw`。
pub fn pubmed_license(copyright: Option<&str>) -> (LicenseCode, Option<String>, bool) {
    let raw = copyright
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string);
    (LicenseCode::PublisherCopyright, raw, true)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AbstractSegment {
    pub label: Option<String>,
    pub text: String,
}

/// `efetch`（XML）里我们关心的字段。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EfetchArticle {
    pub pmid: Option<String>,
    pub title: Option<String>,
    /// 多段摘要，保留 `Label`（实测只有 1 段，但结构允许多段）。
    pub abstract_segments: Vec<AbstractSegment>,
    pub copyright: Option<String>,
}

impl EfetchArticle {
    /// 拼多段摘要：有 `Label` 时写成 "LABEL: text"。
    pub fn abstract_text(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        for segment in &self.abstract_segments {
            let text = segment.text.trim();
            if text.is_empty() {
                continue;
            }
            match segment
                .label
                .as_deref()
                .map(str::trim)
                .filter(|label| !label.is_empty())
            {
                Some(label) => parts.push(format!("{label}: {text}")),
                None => parts.push(text.to_string()),
            }
        }
        parts.join(" ")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EfetchParseError {
    /// 首行（或首个元素）是 `<ERROR>`：参数/库名错也会这样，判 `schema_changed`。
    XmlError(String),
    /// XML 解析失败。
    Malformed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextTarget {
    Title,
    Abstract,
    Copyright,
    Pmid,
}

struct ActiveText {
    tag: &'static str,
    target: TextTarget,
    label: Option<String>,
    buffer: String,
}

fn local_name(start: &BytesStart<'_>) -> String {
    start.local_name().as_ref().to_string()
}

fn start_label(start: &BytesStart<'_>) -> Option<String> {
    for attribute in start.attributes().flatten() {
        if attribute.key.as_ref() == "Label" {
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

fn error_text(xml: &str) -> String {
    let inner = xml
        .find("<ERROR>")
        .map(|start| &xml[start + "<ERROR>".len()..])
        .unwrap_or(xml);
    let inner = inner.split("</ERROR>").next().unwrap_or(inner);
    util::strip_markup(inner)
}

/// `efetch` 永远返回 XML（B1 §2.1 坑 3）。
///
/// 首行是 `<ERROR>` → `XmlError`；解析失败 → `Malformed`。两者都**不得**当成 0 条。
pub fn parse_efetch_xml(xml: &str) -> Result<Vec<EfetchArticle>, EfetchParseError> {
    let trimmed = xml.trim_start();
    if trimmed.to_ascii_uppercase().starts_with("<ERROR") {
        return Err(EfetchParseError::XmlError(error_text(xml)));
    }

    let mut reader = Reader::from_str(xml);
    // 不开启 trim_text：文本会被实体引用 / 内联标签切段，逐段 trim 会把词间空格吃掉。
    // 空白统一交给 `util::strip_markup`（collapse + 解实体）处理。

    let mut articles: Vec<EfetchArticle> = Vec::new();
    let mut current: Option<EfetchArticle> = None;
    let mut active: Option<ActiveText> = None;

    loop {
        match reader.read_event() {
            Err(error) => {
                return Err(EfetchParseError::Malformed(format!("XML 解析失败：{error}")));
            }
            Ok(Event::Eof) => break,
            Ok(Event::Start(start)) => {
                let name = local_name(&start);
                if name.eq_ignore_ascii_case("ERROR") {
                    return Err(EfetchParseError::XmlError("efetch 返回 <ERROR>".to_string()));
                }
                match name.as_str() {
                    "PubmedArticle" => current = Some(EfetchArticle::default()),
                    "ArticleTitle" => {
                        active = Some(ActiveText {
                            tag: "ArticleTitle",
                            target: TextTarget::Title,
                            label: None,
                            buffer: String::new(),
                        })
                    }
                    "AbstractText" => {
                        active = Some(ActiveText {
                            tag: "AbstractText",
                            target: TextTarget::Abstract,
                            label: start_label(&start),
                            buffer: String::new(),
                        })
                    }
                    "CopyrightInformation" => {
                        active = Some(ActiveText {
                            tag: "CopyrightInformation",
                            target: TextTarget::Copyright,
                            label: None,
                            buffer: String::new(),
                        })
                    }
                    "PMID" => {
                        active = Some(ActiveText {
                            tag: "PMID",
                            target: TextTarget::Pmid,
                            label: None,
                            buffer: String::new(),
                        })
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(start)) => {
                let name = local_name(&start);
                if name.eq_ignore_ascii_case("ERROR") {
                    return Err(EfetchParseError::XmlError("efetch 返回 <ERROR/>".to_string()));
                }
            }
            Ok(Event::Text(text)) => {
                if let Some(active) = active.as_mut() {
                    active.buffer.push_str(text.into_inner().as_ref());
                }
            }
            Ok(Event::CData(cdata)) => {
                if let Some(active) = active.as_mut() {
                    active.buffer.push_str(cdata.as_ref());
                }
            }
            Ok(Event::GeneralRef(reference)) => {
                // quick-xml 0.42 把 `&amp;` / `&#8211;` 作为独立事件送出，
                // 这里还原成 `&name;` 交给统一的实体解码。
                if let Some(active) = active.as_mut() {
                    let content = reference.into_inner();
                    let raw = format!("&{content};");
                    active.buffer.push_str(&util::decode_entities(&raw));
                }
            }
            Ok(Event::End(end)) => {
                let name = end.local_name().as_ref().to_string();
                if let Some(pending) = active.take() {
                    if pending.tag == name {
                        if let Some(article) = current.as_mut() {
                            let text = util::strip_markup(&pending.buffer);
                            match pending.target {
                                TextTarget::Title => {
                                    if article.title.is_none() && !text.is_empty() {
                                        article.title = Some(text);
                                    }
                                }
                                TextTarget::Abstract => {
                                    if !text.is_empty() {
                                        article.abstract_segments.push(AbstractSegment {
                                            label: pending.label,
                                            text,
                                        });
                                    }
                                }
                                TextTarget::Copyright => {
                                    if article.copyright.is_none() && !text.is_empty() {
                                        article.copyright = Some(text);
                                    }
                                }
                                TextTarget::Pmid => {
                                    if article.pmid.is_none() && !text.is_empty() {
                                        article.pmid = Some(text);
                                    }
                                }
                            }
                        }
                    } else {
                        active = Some(pending);
                    }
                }
                if name == "PubmedArticle" {
                    if let Some(article) = current.take() {
                        articles.push(article);
                    }
                }
            }
            _ => {}
        }
    }

    if let Some(article) = current.take() {
        articles.push(article);
    }
    Ok(articles)
}

/// 单测用：解析 `samples/pubmed_3_efetch_fields.json` 这种「从 XML 抽出的字段」结构。
pub fn parse_efetch_fields(value: &Value) -> Result<EfetchArticle, String> {
    let pmid = value
        .get("pmid")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string);
    let title = value
        .get("articleTitle")
        .and_then(Value::as_str)
        .map(str::to_string);
    let copyright = value
        .get("copyrightInformation")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string);
    let mut abstract_segments = Vec::new();
    if let Some(items) = value.get("abstract").and_then(Value::as_array) {
        for item in items {
            if let Some(text) = item.get("text").and_then(Value::as_str) {
                abstract_segments.push(AbstractSegment {
                    label: item
                        .get("label")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|label| !label.is_empty())
                        .map(str::to_string),
                    text: text.to_string(),
                });
            }
        }
    }
    if pmid.is_none() && title.is_none() && abstract_segments.is_empty() && copyright.is_none() {
        return Err("efetch 字段为空".to_string());
    }
    Ok(EfetchArticle {
        pmid,
        title,
        abstract_segments,
        copyright,
    })
}

/// 把 `efetch` 拿到的摘要 / 版权声明补进 hit 与 sidecar。
pub fn apply_efetch(hit: &mut SearchHit, sidecar: &mut HitSidecar, article: &EfetchArticle) {
    let abstract_text = article.abstract_text();
    if !abstract_text.trim().is_empty() {
        hit.snippet = util::truncate_snippet(&abstract_text, SNIPPET_MAX_CHARS);
    }
    if let Some(title) = article.title.as_deref().map(str::trim).filter(|title| !title.is_empty()) {
        // esummary 标题缺失时才用 efetch 的；正常路径保持 esummary 原样。
        if hit.title.starts_with("PubMed 记录") {
            hit.title = title.to_string();
        }
    }
    let (code, raw, inferred) = pubmed_license(article.copyright.as_deref());
    hit.license = code;
    sidecar.license_raw = raw;
    sidecar.license_inferred = Some(inferred);
}

// ---------------------------------------------------------------------------
// 检索式与 URL
// ---------------------------------------------------------------------------

/// 构造 PubMed term：原问句 + 同义词扩展 + 时间窗。
pub fn build_term(query: &SearchQuery) -> String {
    let text = query.text.trim();
    let mut term = if text.is_empty() {
        "all[sb]".to_string()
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
        term = format!("({term}) OR ({})", expanded.join(" OR "));
    }

    let date_from = query
        .date_from
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(|text| text.replace('-', "/"));
    let date_to = query
        .date_to
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(|text| text.replace('-', "/"));
    if date_from.is_some() || date_to.is_some() {
        let from = date_from.unwrap_or_else(|| "1900/01/01".to_string());
        let to = date_to.unwrap_or_else(|| "3000/12/31".to_string());
        term = format!("({term}) AND (\"{from}\"[Date - Publication] : \"{to}\"[Date - Publication])");
    }
    term
}

// ---------------------------------------------------------------------------
// 宽松模式（首轮 0 条时去掉低权重概念）
// ---------------------------------------------------------------------------

/// 低权重概念：出现在问句里会显著收窄命中，首轮 0 条时优先去掉。
/// 只做「去掉」，不伪造命中数；实际放宽 query 会写进覆盖表 note。
const LOW_WEIGHT_CONCEPTS: [&str; 6] = ["in vivo", "in vitro", "ex vivo", "car-t", "car t", "liver"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelaxedQuery {
    pub query: String,
    pub dropped: Vec<String>,
    pub original_tokens: usize,
}

/// 生成宽松模式查询：去掉低权重概念 + 连字符拆词（hepatocyte-secreted → hepatocyte secreted）。
///
/// 只有在真的去掉了概念时才返回 `Some`；普通查询不受影响。
pub fn relaxed_query(text: &str) -> Option<RelaxedQuery> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let original_tokens = trimmed.split_whitespace().count();
    let mut working = trimmed.to_string();
    let mut dropped: Vec<String> = Vec::new();

    for concept in LOW_WEIGHT_CONCEPTS {
        let mut search_from = 0usize;
        loop {
            let haystack = working.to_ascii_lowercase();
            let Some(relative) = haystack[search_from.min(haystack.len())..].find(concept) else {
                break;
            };
            let start = search_from + relative;
            let end = start + concept.len();
            let before_ok = working[..start]
                .chars()
                .next_back()
                .map(|ch| !ch.is_alphanumeric() && ch != '-')
                .unwrap_or(true);
            let after_ok = working[end..]
                .chars()
                .next()
                .map(|ch| !ch.is_alphanumeric() && ch != '-')
                .unwrap_or(true);
            if before_ok && after_ok {
                working.replace_range(start..end, " ");
                if !dropped.iter().any(|item| item == concept) {
                    dropped.push(concept.to_string());
                }
                search_from = start + 1;
            } else {
                search_from = end;
            }
            if search_from >= working.len() {
                break;
            }
        }
    }
    if dropped.is_empty() {
        return None;
    }

    // 连字符/斜杠拆词：PubMed 对带连字符的短语匹配更严，拆开后更宽松。
    let relaxed = working
        .replace(['-', '/'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let relaxed = relaxed.trim_matches(|ch: char| !ch.is_alphanumeric()).to_string();
    if relaxed.is_empty() || relaxed == trimmed.to_lowercase() {
        return None;
    }
    Some(RelaxedQuery {
        query: relaxed,
        dropped,
        original_tokens,
    })
}

/// 宽松模式的覆盖表 note：必须写清「首轮 0、去掉哪些词、放宽后的 query」。
pub fn loose_note(relaxed: &RelaxedQuery) -> String {
    format!(
        "宽松模式（去掉 {}/{} 个概念：{}；首轮 0 条；放宽 query={}）",
        relaxed.dropped.len(),
        relaxed.original_tokens.max(relaxed.dropped.len()),
        relaxed.dropped.join("、"),
        relaxed.query
    )
}

fn esearch_url(term: &str, limit: usize, options: &SearchOptions) -> Option<String> {
    let retmax = limit.to_string();
    let tool = if options.tool.trim().is_empty() {
        "starchart".to_string()
    } else {
        options.tool.trim().to_string()
    };
    let mut params: Vec<(&str, &str)> = vec![
        ("db", "pubmed"),
        ("term", term),
        ("retmode", "json"),
        ("retmax", retmax.as_str()),
        ("sort", "relevance"),
        ("tool", tool.as_str()),
    ];
    let email = options.email.trim();
    if !email.is_empty() {
        params.push(("email", email));
    }
    util::build_url(ESEARCH_BASE, &params)
}

fn esummary_url(pmids: &[String]) -> Option<String> {
    let ids = pmids.join(",");
    util::build_url(
        ESUMMARY_BASE,
        &[("db", "pubmed"), ("id", ids.as_str()), ("retmode", "json")],
    )
}

fn efetch_url(pmids: &[String]) -> Option<String> {
    let ids = pmids.join(",");
    util::build_url(
        EFETCH_BASE,
        &[("db", "pubmed"), ("id", ids.as_str()), ("retmode", "xml")],
    )
}

// ---------------------------------------------------------------------------
// 联网编排
// ---------------------------------------------------------------------------

fn failed_result(
    failure: &RequestFailure,
    effective_query: String,
    prior_attempts: u32,
    started: Instant,
) -> SourceResult {
    let mut result = util::failure_result(SourceId::Pubmed, failure, effective_query);
    result.status.attempts = result.status.attempts.saturating_add(prior_attempts);
    result.status.elapsed_ms = util::elapsed_ms(started);
    result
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

/// 一次 esearch，带体内限流重试（HTTP 200 + 体内 error 也要退避重试，B1 §5.4）。
async fn fetch_esearch(
    client: &reqwest::Client,
    pacing: &mut Pacing,
    url: &str,
    deadline: &Deadline,
    max_retries: u32,
) -> Result<(EsearchResult, u32, u16), RequestFailure> {
    let mut attempts_used: u32 = 0;
    let mut round: u32 = 0;
    loop {
        let inner_retries = if round == 0 { max_retries } else { 0 };
        pacing.wait().await;
        let outcome = util::send_with_retries(client, SOURCE_LABEL, url, deadline, inner_retries, None).await;
        match outcome {
            Ok(outcome) => {
                attempts_used = attempts_used.saturating_add(outcome.attempts);
                match parse_esearch_json(&outcome.body) {
                    Ok(parsed) => return Ok((parsed, attempts_used, outcome.http_status)),
                    Err(EsearchError::RateLimited) => {
                        if round < max_retries && attempts_used <= max_retries {
                            let delay = util::backoff_delay(round);
                            if deadline.remaining() > delay + Duration::from_millis(500) {
                                log::warn!("{SOURCE_LABEL} 体内限流，{}ms 后重试", delay.as_millis());
                                tokio::time::sleep(delay).await;
                                round += 1;
                                continue;
                            }
                        }
                        return Err(RequestFailure {
                            kind: util::FailureKind::RateLimited,
                            attempts: attempts_used,
                            http_status: Some(outcome.http_status),
                            retry_after_sec: outcome.retry_after_sec,
                            detail: "NCBI 体内限流：API rate limit exceeded".to_string(),
                            body: outcome.body,
                            elapsed_ms: outcome.elapsed_ms,
                        });
                    }
                    Err(EsearchError::BodyError(message)) => {
                        return Err(schema_failure(format!("esearch 返回错误：{message}")));
                    }
                    Err(EsearchError::Malformed(message)) => {
                        return Err(schema_failure(format!("esearch 结构变化：{message}")));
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
    let limit = options.limit_per_source.clamp(1, 10_000);
    let term = build_term(query);
    let retrieved_at = util::now_utc_rfc3339();
    let mut attempts: u32 = 0;

    // ---- 1) esearch：拿 count / idlist / querytranslation ----
    let Some(url) = esearch_url(&term, limit, options) else {
        return failed_result(
            &schema_failure("esearch 请求地址构造失败".to_string()),
            term,
            0,
            started,
        );
    };
    let (mut esearch, mut esearch_status) =
        match fetch_esearch(client, &mut pacing, &url, &deadline, options.max_retries).await {
            Ok((esearch, used, status)) => {
                attempts = attempts.saturating_add(used);
                (esearch, status)
            }
            Err(failure) => return failed_result(&failure, term, 0, started),
        };
    let mut effective_query = esearch.querytranslation.clone().unwrap_or_else(|| term.clone());
    let mut loose: Option<RelaxedQuery> = None;

    // ---- 1b) 宽松模式：仅当首轮 0 条时触发，去掉低权重概念重查一次 ----
    if esearch.idlist.is_empty() {
        if let Some(relaxed) = relaxed_query(&query.text) {
            if let Some(relaxed_url) = esearch_url(&relaxed.query, limit, options) {
                match fetch_esearch(
                    client,
                    &mut pacing,
                    &relaxed_url,
                    &deadline,
                    options.max_retries,
                )
                .await
                {
                    Ok((second, used, status)) => {
                        attempts = attempts.saturating_add(used);
                        esearch_status = status;
                        effective_query = second
                            .querytranslation
                            .clone()
                            .unwrap_or_else(|| relaxed.query.clone());
                        log::info!(
                            "{SOURCE_LABEL} 首轮 0 条，宽松模式去掉 [{}] 后重查，命中 {} 条",
                            relaxed.dropped.join("、"),
                            second.count.max(0)
                        );
                        esearch = second;
                        loose = Some(relaxed);
                    }
                    Err(failure) => {
                        // 宽松重查本身失败：按失败上报，不能把首轮 0 条当成「无结果」。
                        return failed_result(&failure, effective_query, attempts, started);
                    }
                }
            }
        }
    }
    let count = esearch.count.max(0);

    if esearch.idlist.is_empty() {
        let mut status = SourceStatus::new(SourceId::Pubmed);
        status.state = SourceState::Empty;
        status.hits = count;
        status.hits_known = true;
        status.returned = 0;
        status.attempts = attempts;
        status.elapsed_ms = util::elapsed_ms(started);
        status.http_status = Some(esearch_status);
        if let Some(relaxed) = &loose {
            status.mode = "loose".to_string();
            status.note = Some(format!("{}；放宽后仍 0 条", loose_note(relaxed)));
        }
        log::info!("{SOURCE_LABEL} 命中 {count} 条，返回 0 条（esearch idlist 为空）");
        return SourceResult {
            status,
            effective_query,
            hits: Vec::new(),
            sidecars: Vec::new(),
        };
    }

    let ids: Vec<String> = esearch.idlist.iter().take(limit).cloned().collect();

    // ---- 2) esummary：拿元数据 ----
    let Some(url) = esummary_url(&ids) else {
        return failed_result(
            &schema_failure("esummary 请求地址构造失败".to_string()),
            effective_query,
            attempts,
            started,
        );
    };
    pacing.wait().await;
    let summary = util::send_with_retries(
        client,
        SOURCE_LABEL,
        &url,
        &deadline,
        options.max_retries,
        None,
    )
    .await;
    let summary = match summary {
        Ok(outcome) => {
            attempts = attempts.saturating_add(outcome.attempts);
            outcome
        }
        Err(failure) => return failed_result(&failure, effective_query, attempts, started),
    };
    let items = match parse_esummary_response(&summary.body) {
        Ok(items) => items,
        Err(message) => {
            let failure = schema_failure(format!("esummary 结构变化：{message}"));
            let mut result = failed_result(&failure, effective_query, attempts, started);
            result.status.http_status = Some(summary.http_status);
            return result;
        }
    };
    let total_items = ids.len().max(1);
    if items.is_empty() {
        let failure = schema_failure("esummary 没有可解析的记录".to_string());
        let mut result = failed_result(&failure, effective_query, attempts, started);
        result.status.http_status = Some(summary.http_status);
        return result;
    }
    let parse_failed = ids.len().saturating_sub(items.len());
    if parse_failed * 5 > total_items {
        // 必需字段缺失率 > 20% → schema_changed（B1 §5.2）。
        let failure = schema_failure(format!(
            "esummary 记录缺失 {parse_failed}/{total_items}，判定结构变化"
        ));
        let mut result = failed_result(&failure, effective_query, attempts, started);
        result.status.http_status = Some(summary.http_status);
        return result;
    }
    if parse_failed > 0 {
        log::warn!("{SOURCE_LABEL} esummary 解析失败 {parse_failed} 条（未超 20% 阈值，已跳过）");
    }

    let mut hits: Vec<SearchHit> = Vec::with_capacity(items.len());
    let mut sidecars: Vec<HitSidecar> = Vec::with_capacity(items.len());
    for item in &items {
        let (hit, sidecar) = hit_from_summary(item, &retrieved_at);
        hits.push(hit);
        sidecars.push(sidecar);
    }

    // ---- 3) efetch：只补前 K≤10 条摘要 ----
    let top_k = EFETCH_TOP_K.min(hits.len()).min(limit);
    let mut efetch_status = None;
    if top_k > 0 {
        let top_ids: Vec<String> = items.iter().take(top_k).map(|item| item.pmid.clone()).collect();
        if let Some(url) = efetch_url(&top_ids) {
            pacing.wait().await;
            match util::send_with_retries(
                client,
                SOURCE_LABEL,
                &url,
                &deadline,
                options.max_retries,
                None,
            )
            .await
            {
                Ok(outcome) => {
                    attempts = attempts.saturating_add(outcome.attempts);
                    efetch_status = Some(outcome.http_status);
                    match parse_efetch_xml(&outcome.body) {
                        Ok(articles) => {
                            for article in &articles {
                                let Some(pmid) = article.pmid.as_deref() else { continue };
                                if let Some(index) = sidecars.iter().position(|sidecar| {
                                    sidecar.pmid.as_deref() == Some(pmid)
                                }) {
                                    apply_efetch(&mut hits[index], &mut sidecars[index], article);
                                }
                            }
                        }
                        Err(EfetchParseError::XmlError(message)) => {
                            let failure = schema_failure(format!("efetch 返回 <ERROR>：{message}"));
                            let mut result = failed_result(&failure, effective_query, attempts, started);
                            result.status.http_status = Some(outcome.http_status);
                            return result;
                        }
                        Err(EfetchParseError::Malformed(message)) => {
                            let failure = schema_failure(format!("efetch 结构变化：{message}"));
                            let mut result = failed_result(&failure, effective_query, attempts, started);
                            result.status.http_status = Some(outcome.http_status);
                            return result;
                        }
                    }
                }
                Err(failure) => {
                    // 摘要补全失败就整体降级：不能拿「只有标题」伪装成完整结果。
                    return failed_result(&failure, effective_query, attempts, started);
                }
            }
        }
    }

    let mut notes: Vec<String> = vec![format!("efetch 补摘要 {top_k}/{} 条", hits.len())];
    if let Some(relaxed) = &loose {
        notes.insert(0, loose_note(relaxed));
    }
    let mut status = SourceStatus::new(SourceId::Pubmed);
    status.state = if hits.is_empty() {
        SourceState::Empty
    } else {
        SourceState::Ok
    };
    status.hits = count;
    status.hits_known = true;
    status.returned = hits.len();
    status.attempts = attempts;
    status.elapsed_ms = util::elapsed_ms(started);
    status.http_status = efetch_status.or(Some(summary.http_status)).or(Some(esearch_status));
    status.note = Some(notes.join("；"));
    if loose.is_some() {
        status.mode = "loose".to_string();
    }

    log::info!(
        "{SOURCE_LABEL} 完成：命中 {count} 条，返回 {} 条，补摘要 {top_k} 条，{}ms",
        hits.len(),
        util::elapsed_ms(started)
    );

    SourceResult {
        status,
        effective_query,
        hits,
        sidecars,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relaxed_query_keeps_core_terms_and_drops_low_weight() {
        let relaxed = relaxed_query(
            "hepatocyte-secreted bispecific T cell engager liver in vivo CAR-T",
        )
        .expect("含低权重概念应触发宽松模式");
        assert_eq!(
            relaxed.query,
            "hepatocyte secreted bispecific t cell engager",
            "应保留核心词并把连字符拆开"
        );
        assert!(relaxed.dropped.contains(&"liver".to_string()));
        assert!(relaxed.dropped.contains(&"in vivo".to_string()));
        assert!(relaxed.dropped.contains(&"car-t".to_string()));
        assert_eq!(relaxed.original_tokens, 9);
        let note = loose_note(&relaxed);
        assert!(note.contains("宽松模式"));
        assert!(note.contains("首轮 0 条"));
        assert!(note.contains("放宽 query=hepatocyte secreted bispecific"));
    }

    #[test]
    fn relaxed_query_does_not_trigger_without_low_weight_terms() {
        assert!(relaxed_query("PD-1 inhibitor resistance").is_none());
        assert!(relaxed_query("").is_none());
    }

    #[test]
    fn relaxed_query_respects_word_boundaries() {
        // "liver" 不能误伤 "delivery"
        assert!(relaxed_query("drug delivery system").is_none());
        let relaxed = relaxed_query("liver cancer immunotherapy").expect("独立 liver 应触发");
        assert!(relaxed.dropped.contains(&"liver".to_string()));
        assert!(!relaxed.query.contains("liver"));
    }
}