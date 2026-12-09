//! B1 检索层解析与证据清单单测。
//!
//! 断言值全部来自《工程方实现检查表》§10，fixture 是 `samples/` 的逐字节副本
//! （`src-tauri/tests/fixtures/b1/`），**只读、不许改值**。

use std::collections::HashMap;

use serde_json::Value;

use starchart_lib::search::clinicaltrials::{
    hit_from_study, parse_clinicaltrials_study, parse_version,
};
use starchart_lib::search::europepmc::{
    hit_from_item, parse_europepmc_item, parse_europepmc_response, EuropepmcError,
};
use starchart_lib::search::evidence::find_forbidden_phrases;
use starchart_lib::search::openalex::{
    hit_from_work, openalex_429_status, parse_openalex_429, parse_openalex_work,
};
use starchart_lib::search::pubmed::{
    apply_efetch, hit_from_summary, parse_efetch_fields, parse_efetch_xml, parse_esearch_json,
    parse_esummary_item, EfetchParseError,
};
use starchart_lib::search::types::{
    Cluster, HitSidecar, LicenseCode, NotSearchedReason, SearchHit, SearchOptions, SearchOutcome,
    SearchQuery, SourceId, SourceState, SourceStatus,
};
use starchart_lib::search::{build_report, cluster_hits, render_markdown};

const PUBMED_ESEARCH: &str = include_str!("../tests/fixtures/b1/pubmed_1_esearch.json");
const PUBMED_ESUMMARY: &str = include_str!("../tests/fixtures/b1/pubmed_2_esummary_item.json");
const PUBMED_EFETCH: &str = include_str!("../tests/fixtures/b1/pubmed_3_efetch_fields.json");
const EUROPEPMC_SEARCH: &str = include_str!("../tests/fixtures/b1/europepmc_search.json");
const CLINICALTRIALS_STUDY: &str = include_str!("../tests/fixtures/b1/clinicaltrials_v2_study.json");
const OPENALEX_WORK: &str = include_str!("../tests/fixtures/b1/openalex_work.json");
const OPENALEX_429: &str = include_str!("../tests/fixtures/b1/openalex_429_budget.json");

const RETRIEVED_AT: &str = "2026-12-08T15:50:12Z";
const GENERATED_AT: &str = "2026-12-08T15:52:00Z";

fn json(text: &str) -> Value {
    serde_json::from_str(text).expect("fixture 必须是合法 JSON")
}

fn sample_query() -> SearchQuery {
    SearchQuery {
        text: "PD-1 inhibitor resistance non-small cell lung cancer".to_string(),
        expanded: Vec::new(),
        date_from: None,
        date_to: None,
        limit_per_source: Some(20),
    }
}

// ---------------------------------------------------------------------------
// #1 PubMed esearch
// ---------------------------------------------------------------------------

#[test]
fn pubmed_esearch_matches_checklist() {
    let parsed = parse_esearch_json(PUBMED_ESEARCH).expect("esearch fixture 应可解析");
    assert_eq!(parsed.count, 1490, "count 必须来自 esearchresult.count");
    assert_eq!(parsed.idlist.len(), 5);
    assert_eq!(parsed.idlist[0], "40133478");
    assert!(
        parsed
            .querytranslation
            .as_deref()
            .unwrap_or_default()
            .contains("immune checkpoint inhibitors"),
        "querytranslation 要原样存下来，用于证据清单的「实际检索式」"
    );
}

#[test]
fn pubmed_esearch_indicates_rate_limit_in_body() {
    // 体内限流（HTTP 200 + error 字段）必须识别成 rate_limited，不能当空结果（B1 §5.4）。
    let body = r#"{"error":"API rate limit exceeded","count":"11"}"#;
    let parsed = parse_esearch_json(body);
    assert!(matches!(
        parsed,
        Err(starchart_lib::search::pubmed::EsearchError::RateLimited)
    ));
}

// ---------------------------------------------------------------------------
// #2 PubMed esummary
// ---------------------------------------------------------------------------

#[test]
fn pubmed_esummary_item_matches_checklist() {
    let item = parse_esummary_item(&json(PUBMED_ESUMMARY)).expect("esummary fixture 应可解析");
    let (hit, sidecar) = hit_from_summary(&item, RETRIEVED_AT);

    assert_eq!(hit.source, SourceId::Pubmed);
    assert_eq!(hit.id, "pubmed:40133478");
    assert_eq!(hit.year, Some(2025), "年份取 sortpubdate");
    assert_eq!(hit.url, "https://pubmed.ncbi.nlm.nih.gov/40133478/");
    assert!(
        hit.title.contains("Non\u{2011}Small-Cell"),
        "标题里的非断连字符 U+2011 不能被规范化掉：{}",
        hit.title
    );
    assert_eq!(
        sidecar.doi.as_deref(),
        Some("10.1007/s00408-025-00801-x"),
        "doi 要取 articleids 里 idtype=doi 的值"
    );
    assert_eq!(sidecar.pmid.as_deref(), Some("40133478"));
    assert_eq!(sidecar.pmcid.as_deref(), Some("PMC11937135"));
    // pii 与 doi 同值，不得被当作第二个标识。
    let serialized = serde_json::to_string(&sidecar).expect("sidecar 可序列化");
    assert!(!serialized.contains("pii"), "sidecar 里不应出现 pii 标识");
    assert_eq!(
        serialized.matches("10.1007/s00408-025-00801-x").count(),
        1,
        "doi 只允许出现一次（pii 不得重复计入）"
    );
}

// ---------------------------------------------------------------------------
// #3 PubMed efetch（摘要 + 许可推定）
// ---------------------------------------------------------------------------

#[test]
fn pubmed_efetch_fields_matches_checklist() {
    let article = parse_efetch_fields(&json(PUBMED_EFETCH)).expect("efetch fixture 应可解析");
    assert!(!article.abstract_text().trim().is_empty(), "摘要文本不能为空");

    let item = parse_esummary_item(&json(PUBMED_ESUMMARY)).expect("esummary fixture 应可解析");
    let (mut hit, mut sidecar) = hit_from_summary(&item, RETRIEVED_AT);
    apply_efetch(&mut hit, &mut sidecar, &article);

    assert_eq!(hit.license, LicenseCode::PublisherCopyright);
    let license_raw = sidecar.license_raw.as_deref().unwrap_or_default();
    assert!(
        license_raw.contains("© 2025. The Author(s)."),
        "licenseRaw 要原样保存 CopyrightInformation：{license_raw}"
    );
    assert_eq!(sidecar.license_inferred, Some(true), "PubMed 许可是推定值");
    assert!(!hit.snippet.trim().is_empty());
    assert!(hit.snippet.chars().count() <= 320, "snippet 必须 ≤320 字符");
}

#[test]
fn pubmed_efetch_xml_parses_multi_segment_abstract() {
    let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<PubmedArticleSet>
  <PubmedArticle>
    <MedlineCitation>
      <PMID>40133478</PMID>
      <Article>
        <ArticleTitle>Update 2025: Management of Non&#8211;Small-Cell Lung Cancer.</ArticleTitle>
        <Abstract>
          <AbstractText Label="BACKGROUND">Lung cancer remains the leading cause of cancer-related mortality.</AbstractText>
          <AbstractText Label="METHODS">Patients with advanced NSCLC were randomized.</AbstractText>
        </Abstract>
        <CopyrightInformation>© 2025. The Author(s).</CopyrightInformation>
      </Article>
    </MedlineCitation>
  </PubmedArticle>
</PubmedArticleSet>"#;
    let articles = parse_efetch_xml(xml).expect("合法 efetch XML 应可解析");
    assert_eq!(articles.len(), 1);
    assert_eq!(articles[0].pmid.as_deref(), Some("40133478"));
    let abstract_text = articles[0].abstract_text();
    assert!(abstract_text.contains("BACKGROUND: Lung cancer remains"));
    assert!(abstract_text.contains("METHODS: Patients with advanced NSCLC"));
    assert_eq!(articles[0].copyright.as_deref(), Some("© 2025. The Author(s)."));
    assert!(
        articles[0].title.as_deref().unwrap_or_default().contains('\u{2013}'),
        "数字实体 &#8211; 要解码成 en dash"
    );
}

#[test]
fn pubmed_efetch_error_is_schema_changed_not_zero_hits() {
    let error_xml = "<ERROR>Invalid db name specified: wrongdb</ERROR>";
    match parse_efetch_xml(error_xml) {
        Err(EfetchParseError::XmlError(message)) => assert!(message.contains("Invalid db name")),
        other => panic!("XML 首行是 <ERROR> 时必须判 schema_changed，实际：{other:?}"),
    }
}

// ---------------------------------------------------------------------------
// #4 / #5 Europe PMC
// ---------------------------------------------------------------------------

#[test]
fn europepmc_first_item_matches_checklist() {
    let page = parse_europepmc_response(EUROPEPMC_SEARCH).expect("fixture 应可解析");
    assert_eq!(page.hit_count, Some(64_210));
    assert_eq!(page.items.len(), 2);

    let item = parse_europepmc_item(&page.items[0]).expect("第 1 条应可解析");
    let (hit, _sidecar) = hit_from_item(&item, RETRIEVED_AT);
    assert_eq!(hit.source, SourceId::Europepmc);
    assert_eq!(hit.id, "europepmc:MED/43141517");
    assert_eq!(hit.year, Some(2026), "年份取 pubYear");
    assert_eq!(hit.license, LicenseCode::Unknown, "license=null → unknown");
    assert!(!hit.snippet.trim().is_empty());
    assert!(hit.snippet.chars().count() <= 320);
}

#[test]
fn europepmc_second_item_matches_checklist() {
    let page = parse_europepmc_response(EUROPEPMC_SEARCH).expect("fixture 应可解析");
    let item = parse_europepmc_item(&page.items[1]).expect("第 2 条应可解析");
    let (hit, sidecar) = hit_from_item(&item, RETRIEVED_AT);
    assert_eq!(hit.license, LicenseCode::CcBy, "「cc by」要归一成 cc-by-4.0");
    assert_eq!(sidecar.license_raw.as_deref(), Some("cc by"));
    assert_eq!(hit.url, "https://europepmc.org/article/MED/43105783");
}

#[test]
fn europepmc_err_code_in_body_is_rejected() {
    // HTTP 200 + errCode=404（参数错）不能当空结果（B1 §5.4）。
    let body = r#"{"errCode":404,"errMsg":"Invalid page size provided. Valid size is between 1 and 1000"}"#;
    match parse_europepmc_response(body) {
        Err(EuropepmcError::ErrCode { code, message }) => {
            assert_eq!(code, 404);
            assert!(message.contains("Invalid page size"));
        }
        other => panic!("体内 errCode 必须被校验，实际：{other:?}"),
    }
}

// ---------------------------------------------------------------------------
// #6 ClinicalTrials.gov
// ---------------------------------------------------------------------------

#[test]
fn clinicaltrials_study_matches_checklist() {
    let study = parse_clinicaltrials_study(&json(CLINICALTRIALS_STUDY)).expect("fixture 应可解析");
    let (hit, sidecar) = hit_from_study(&study, RETRIEVED_AT);

    assert_eq!(hit.source, SourceId::Clinicaltrials);
    assert_eq!(hit.id, "clinicaltrials:NCT04253964");
    assert_eq!(hit.year, Some(2020), "年份取 startDateStruct.date");
    assert_eq!(hit.url, "https://clinicaltrials.gov/study/NCT04253964");
    assert_eq!(hit.license, LicenseCode::PublicDomainWithTerms);
    assert_eq!(sidecar.nct_id.as_deref(), Some("NCT04253964"));

    let matched = ["II 期", "RECRUITING", "105"]
        .iter()
        .filter(|needle| hit.snippet.contains(**needle))
        .count();
    assert!(
        matched >= 2,
        "snippet 至少要含「II 期」「RECRUITING」「105」中的两项：{}",
        hit.snippet
    );
    assert!(hit.snippet.chars().count() <= 320);
}

#[test]
fn clinicaltrials_version_parses_data_timestamp() {
    let value = json(r#"{"apiVersion":"2.0.5","dataTimestamp":"2026-12-08T10:00:05"}"#);
    let version = parse_version(&value);
    assert_eq!(version.api_version.as_deref(), Some("2.0.5"));
    assert_eq!(version.data_timestamp.as_deref(), Some("2026-12-08T10:00:05"));
}

// ---------------------------------------------------------------------------
// #7 OpenAlex work
// ---------------------------------------------------------------------------

#[test]
fn openalex_work_matches_checklist() {
    let value = json(OPENALEX_WORK);
    let work = parse_openalex_work(&value).expect("fixture 应可解析");
    let (hit, sidecar) = hit_from_work(&work, RETRIEVED_AT);

    assert_eq!(hit.source, SourceId::Openalex);
    assert_eq!(hit.id, "openalex:W2156353875", "Work ID 要去掉 URL 前缀");
    assert_eq!(hit.year, Some(2015));
    assert_eq!(hit.url, "https://doi.org/10.1056/nejmoa1504627");
    assert_eq!(sidecar.citation_count, Some(8821));
    assert_eq!(sidecar.is_retracted, Some(false));
    assert_eq!(hit.license, LicenseCode::Unknown, "primary_location.license=null → unknown");
    assert_eq!(sidecar.data_license.as_deref(), Some("cc0-1.0"));

    // 倒排索引：295 个词、最大 position 294、以 BACKGROUND: 开头，三项同时成立才算排序正确。
    let abstract_text = work.abstract_text.as_deref().expect("摘要应重建成功");
    let tokens: Vec<&str> = abstract_text.split_whitespace().collect();
    assert_eq!(tokens.len(), 295, "重建后应有 295 个词");
    assert_eq!(tokens[0], "BACKGROUND:");

    let index = value
        .get("abstract_inverted_index")
        .and_then(Value::as_object)
        .expect("fixture 应有 abstract_inverted_index");
    let max_position = index
        .values()
        .flat_map(|positions| positions.as_array().into_iter().flatten())
        .filter_map(Value::as_u64)
        .max();
    assert_eq!(max_position, Some(294), "最大 position 应为 294");
}

#[test]
fn openalex_abstract_rebuild_rejects_gaps() {
    let broken = json(r#"{"BACKGROUND:":[0],"gapped":[2]}"#);
    assert!(
        starchart_lib::search::openalex::rebuild_abstract(&broken).is_err(),
        "位置不连续必须判重建失败，不许硬拼"
    );
}

// ---------------------------------------------------------------------------
// #8 OpenAlex 429
// ---------------------------------------------------------------------------

#[test]
fn openalex_429_budget_matches_checklist() {
    let parsed = parse_openalex_429(OPENALEX_429, None);
    assert_eq!(parsed.reason, "daily_budget");
    assert_eq!(parsed.retry_after_sec, Some(29_320));
    assert!(!parsed.retryable, "daily_budget 不重试");

    let status = openalex_429_status(OPENALEX_429, None, 1, 200);
    assert_eq!(status.state, SourceState::RateLimited);
    assert_eq!(status.retry_after_sec, Some(29_320));
    assert!(!status.hits_known);
    assert_eq!(status.returned, 0);
    assert_eq!(status.http_status, Some(429));
    assert_eq!(status.mode, "search");
}

#[test]
fn openalex_429_per_second_is_retryable() {
    let body = r#"{"error":"Rate limit exceeded","message":"per second","reason":"requests_per_second","retryAfter":1}"#;
    let parsed = parse_openalex_429(body, None);
    assert_eq!(parsed.reason, "requests_per_second");
    assert_eq!(parsed.retry_after_sec, Some(1));
    assert!(parsed.retryable, "requests_per_second 应按 Retry-After 重试");
}

// ---------------------------------------------------------------------------
// #9 空结果源：empty 状态 + 清单显示「0 条」
// ---------------------------------------------------------------------------

fn make_status(source: SourceId, state: SourceState, hits: i64, returned: usize) -> SourceStatus {
    let mut status = SourceStatus::new(source);
    status.state = state;
    status.hits = hits;
    status.hits_known = true;
    status.returned = returned;
    status.elapsed_ms = 120;
    status.mode = "search".to_string();
    status
}

fn make_outcome(
    query: SearchQuery,
    coverage: Vec<SourceStatus>,
    hits: Vec<SearchHit>,
    sidecars: Vec<HitSidecar>,
    clusters: Vec<Cluster>,
    raw_count: usize,
    cluster_count: usize,
) -> SearchOutcome {
    let effective_query = coverage
        .iter()
        .map(|status| (status.source.as_str().to_string(), query.text.clone()))
        .collect::<HashMap<String, String>>();
    SearchOutcome {
        query,
        executed_at: RETRIEVED_AT.to_string(),
        effective_query,
        hits,
        sidecars,
        clusters,
        coverage,
        raw_count,
        cluster_count,
    }
}

#[test]
fn empty_source_renders_zero_hits_not_no_results() {
    let outcome = make_outcome(
        sample_query(),
        vec![make_status(SourceId::Pubmed, SourceState::Empty, 0, 0)],
        Vec::new(),
        Vec::new(),
        Vec::new(),
        0,
        0,
    );
    let report = build_report(&outcome, GENERATED_AT).expect("空结果也要能生成清单");

    assert_eq!(report.coverage.len(), 1);
    assert_eq!(report.coverage[0].state, SourceState::Empty);
    assert_eq!(report.coverage[0].hits, 0);
    assert!(report.totals.raw_count == 0 && report.totals.cluster_count == 0);
    assert!(report.conclusion.is_none(), "conclusion 恒为 null");
    assert!(
        serde_json::to_string(&report)
            .expect("清单可序列化")
            .contains("\"conclusion\":null")
    );

    let markdown = render_markdown(&report);
    assert!(markdown.contains("该源 0 条"), "empty 状态文案应为「该源 0 条」");
    assert!(!markdown.contains("无结果"));
    assert!(find_forbidden_phrases(&markdown).is_empty());

    // 非 MVP 源必须全部出现在未查清单；OpenAlex 无 key → api_key_missing。
    let openalex = report
        .not_searched
        .iter()
        .find(|entry| entry.name.contains("OpenAlex"))
        .expect("OpenAlex 无 key 时必须出现在未查清单");
    assert_eq!(openalex.reason, NotSearchedReason::ApiKeyMissing);
    let medrxiv = report
        .not_searched
        .iter()
        .find(|entry| entry.name.contains("medRxiv"))
        .expect("medRxiv/bioRxiv 必须在未查清单");
    assert_eq!(medrxiv.reason, NotSearchedReason::NotInMvp, "免费源理由写 not_in_mvp");
    assert!(!medrxiv.what_it_would_add.is_empty());
    assert!(!medrxiv.how_to_enable.is_empty());
    assert!(!medrxiv.how_to_enable.contains("需授权"), "免费源不许写「需授权」");
    assert_has_required_sections(&markdown);
    assert!(markdown.trim_end().ends_with("（留空，由你判断）"));
}

fn assert_has_required_sections(markdown: &str) {
    for heading in [
        "## 检索证据清单",
        "### 已查",
        "### 最接近的",
        "### 没查的源",
        "### 结论",
    ] {
        assert!(markdown.contains(heading), "缺少小节：{heading}\n{markdown}");
    }
    assert!(markdown.contains("**问题**："));
    assert!(markdown.contains("**生成于**："));
}

// ---------------------------------------------------------------------------
// #10 同一篇文献从 3 个源返回：clusterCount=1、rawCount=3
// ---------------------------------------------------------------------------

fn three_source_hits() -> (Vec<SearchHit>, Vec<HitSidecar>) {
    let doi = "10.1007/s00408-025-00801-x";
    let title = "Update 2025: Management of Non-Small-Cell Lung Cancer".to_string();
    let snippet =
        "Lung cancer remains the leading cause of cancer-related mortality worldwide.".to_string();
    let make_hit = |source: SourceId, id: &str, url: &str| SearchHit {
        source,
        id: id.to_string(),
        title: title.clone(),
        year: Some(2025),
        url: url.to_string(),
        snippet: snippet.clone(),
        retrieved_at: RETRIEVED_AT.to_string(),
        license: LicenseCode::PublisherCopyright,
    };
    let hits = vec![
        make_hit(
            SourceId::Pubmed,
            "pubmed:40133478",
            "https://pubmed.ncbi.nlm.nih.gov/40133478/",
        ),
        make_hit(
            SourceId::Europepmc,
            "europepmc:MED/40133478",
            "https://europepmc.org/article/MED/40133478",
        ),
        make_hit(
            SourceId::Openalex,
            "openalex:W2156353875",
            "https://doi.org/10.1007/s00408-025-00801-x",
        ),
    ];
    let sidecars = hits
        .iter()
        .map(|hit| HitSidecar {
            hit_id: hit.id.clone(),
            doi: Some(doi.to_string()),
            pmid: Some("40133478".to_string()),
            journal: Some("Lung".to_string()),
            license_inferred: Some(true),
            ..HitSidecar::default()
        })
        .collect::<Vec<HitSidecar>>();
    (hits, sidecars)
}

#[test]
fn three_sources_same_doi_cluster_into_one() {
    let (hits, mut sidecars) = three_source_hits();
    let clusters = cluster_hits(&hits, &mut sidecars);
    assert_eq!(clusters.len(), 1, "同一 DOI 应归并成一个 cluster");
    assert_eq!(clusters[0].hit_ids.len(), 3);

    let coverage = vec![
        make_status(SourceId::Pubmed, SourceState::Ok, 1490, 1),
        make_status(SourceId::Europepmc, SourceState::Ok, 64_210, 1),
        make_status(SourceId::Openalex, SourceState::Ok, 500, 1),
    ];
    let raw_count = coverage.iter().map(|status| status.returned).sum::<usize>();
    let outcome = make_outcome(
        sample_query(),
        coverage,
        hits,
        sidecars,
        clusters,
        raw_count,
        // clusterCount 来自编排层（mod.rs 的 cluster_hits 结果）。
        1,
    );
    let report = build_report(&outcome, GENERATED_AT).expect("清单应可生成");

    assert_eq!(report.totals.raw_count, 3);
    assert_eq!(report.totals.cluster_count, 1);
    assert_eq!(
        report.totals.by_source.get("pubmed"),
        Some(&1usize),
        "bySource 必须搬 coverage.returned"
    );
    assert_eq!(report.totals.by_source.get("europepmc"), Some(&1usize));
    assert_eq!(report.totals.by_source.get("openalex"), Some(&1usize));

    // 每个 cluster 最多取一条：3 条命中归并后 closest 只有 1 条。
    assert_eq!(report.closest.len(), 1);
    assert!(!report.not_searched.is_empty());

    let markdown = render_markdown(&report);
    assert!(
        markdown.contains("合并后 1 篇，各源原始 3 条"),
        "两个数必须同时出现在清单里：{markdown}"
    );
    assert!(find_forbidden_phrases(&markdown).is_empty());
    assert!(markdown.trim_end().ends_with("（留空，由你判断）"));
}

#[test]
fn closest_why_are_field_level_facts_and_all_have_unlike() {
    let (hits, mut sidecars) = three_source_hits();
    let clusters = cluster_hits(&hits, &mut sidecars);
    let coverage = vec![make_status(SourceId::Pubmed, SourceState::Ok, 1490, 1)];
    let outcome = make_outcome(
        sample_query(),
        coverage,
        hits,
        sidecars,
        clusters,
        1,
        1,
    );
    let report = build_report(&outcome, GENERATED_AT).expect("清单应可生成");
    assert_eq!(report.closest.len(), 1);
    let item = &report.closest[0];
    assert!(item.why.len() >= 2, "why 至少 2 条字段级事实");
    assert!(!item.unlike.trim().is_empty(), "unlike 至少 1 条事实");
    for why in &item.why {
        for word in ["高度相关", "非常匹配", "重要", "值得"] {
            assert!(!why.contains(word), "why 不允许判断词「{word}」：{why}");
        }
    }
    // 至少一条 why 必须是可核对的事实（检索词命中/年份/期刊/被引/撤稿标记/来源）。
    assert!(
        item.why.iter().any(|why| {
            why.contains("检索词命中")
                || why.contains("年发表")
                || why.contains("期刊：")
                || why.contains("被引")
                || why.contains("撤稿标记")
                || why.contains("来源：")
        }),
        "why 必须是字段级事实：{:?}",
        item.why
    );
}

// ---------------------------------------------------------------------------
// 契约与降级（补充断言）
// ---------------------------------------------------------------------------

#[test]
fn openalex_without_key_is_not_a_searched_source() {
    let mut status = SourceStatus::new(SourceId::Openalex);
    status.state = SourceState::Enrich;
    status.mode = "enrich-only".to_string();
    status.hits_known = false;
    status.returned = 0;
    let outcome = make_outcome(sample_query(), vec![status], Vec::new(), Vec::new(), Vec::new(), 0, 0);
    let report = build_report(&outcome, GENERATED_AT).expect("清单应可生成");
    assert_eq!(report.totals.by_source.get("openalex"), Some(&0usize));
    let entry = report
        .not_searched
        .iter()
        .find(|entry| entry.name.contains("OpenAlex"))
        .expect("enrich-only 时 OpenAlex 必须写进未查清单");
    assert_eq!(entry.reason, NotSearchedReason::ApiKeyMissing);
    assert!(entry.how_to_enable.contains("设置"), "howToEnable 要写「在设置里填免费 API key」");
}

#[test]
fn budget_exhausted_outcome_still_lists_unsearched_sources() {
    // 编排层在总预算耗尽时会返回空 coverage：四个 MVP 源都要写「本次未查成」。
    let outcome = make_outcome(sample_query(), Vec::new(), Vec::new(), Vec::new(), Vec::new(), 0, 0);
    let report = build_report(&outcome, GENERATED_AT).expect("空 coverage 也要能生成清单");
    assert!(report.coverage.is_empty());
    for label in ["PubMed", "Europe PMC", "ClinicalTrials.gov", "OpenAlex"] {
        assert!(
            report.not_searched.iter().any(|entry| entry.name == label),
            "{label} 本次未查成，必须出现在未查清单"
        );
    }
    let markdown = render_markdown(&report);
    assert!(markdown.contains("### 已查 0 个源"));
    assert!(markdown.trim_end().ends_with("（留空，由你判断）"));
}

#[test]
fn failed_source_is_listed_with_recovery() {
    let mut status = make_status(SourceId::Clinicaltrials, SourceState::Timeout, 0, 0);
    status.hits_known = false;
    status.note = Some("超过 15 秒未返回，已尝试 3 次".to_string());
    let outcome = make_outcome(
        sample_query(),
        vec![make_status(SourceId::Pubmed, SourceState::Ok, 1490, 1), status],
        Vec::new(),
        Vec::new(),
        Vec::new(),
        1,
        1,
    );
    let report = build_report(&outcome, GENERATED_AT).expect("一源失败不影响清单生成");
    let entry = report
        .not_searched
        .iter()
        .find(|entry| entry.name == "ClinicalTrials.gov")
        .expect("超时源必须出现在未查清单");
    assert_eq!(entry.reason, NotSearchedReason::FailedThisRun, "失败源理由=本次未查成");
    assert!(!entry.how_to_enable.is_empty());
}

#[test]
fn search_options_defaults_match_b1() {
    let options = SearchOptions::default();
    assert_eq!(options.per_source_timeout.as_millis(), 15_000);
    assert_eq!(options.total_budget.as_millis(), 25_000);
    assert_eq!(options.max_retries, 2);
    assert_eq!(options.limit_per_source, 20);
    assert!(options.openalex_key.is_none());
}

#[test]
fn network_outage_failed_sources_are_failed_this_run_not_not_in_mvp() {
    // 拔网线场景（2026-12-09 拍板验收）：四源全 network_error →
    // 未查清单里四个源都写「本次未查成」(failed_this_run) + 「重试或稍后再查」，
    // 绝不写成 not_in_mvp / 需授权；而免费未接的源仍写 not_in_mvp。
    let statuses = vec![
        make_status(SourceId::Pubmed, SourceState::NetworkError, 0, 0),
        make_status(SourceId::Europepmc, SourceState::NetworkError, 0, 0),
        make_status(SourceId::Clinicaltrials, SourceState::NetworkError, 0, 0),
        make_status(SourceId::Openalex, SourceState::NetworkError, 0, 0),
    ];
    let outcome = make_outcome(
        sample_query(),
        statuses,
        Vec::new(),
        Vec::new(),
        Vec::new(),
        0,
        0,
    );
    let report = build_report(&outcome, GENERATED_AT).expect("断网也要能生成清单");

    for label in ["PubMed", "Europe PMC", "ClinicalTrials.gov", "OpenAlex"] {
        let failures: Vec<_> = report
            .not_searched
            .iter()
            .filter(|entry| entry.name == label)
            .collect();
        assert!(!failures.is_empty(), "{label} 断网后必须出现在未查清单");
        assert!(
            failures.iter().any(|entry| entry.reason == NotSearchedReason::FailedThisRun),
            "{label} 的理由必须是 failed_this_run（本次未查成），实际：{:?}",
            failures
        );
        assert!(
            failures.iter().all(|entry| {
                entry.reason != NotSearchedReason::NotInMvp
                    && entry.reason != NotSearchedReason::AuthRequired
            }),
            "{label} 是「没查成」，不能混成「没接/没授权」"
        );
        assert!(
            failures.iter().any(|entry| entry.how_to_enable.contains("重试")),
            "{label} 必须说明重试或稍后再查"
        );
    }

    // 未接的免费源仍然写 not_in_mvp，且不与失败源混用
    let medrxiv = report
        .not_searched
        .iter()
        .find(|entry| entry.name.contains("medRxiv"))
        .expect("免费未接源应在未查清单");
    assert_eq!(medrxiv.reason, NotSearchedReason::NotInMvp);

    let markdown = render_markdown(&report);
    assert!(markdown.contains("本次未查成"), "清单必须写明本次未查成");
    assert!(!markdown.contains("未找到相关研究"), "禁止「未找到相关研究」类表述");
}