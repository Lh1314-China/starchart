//! 证据清单：**纯函数**（不联网、不读时钟、不调模型，B1 §4 / 检查表 §6）。
//!
//! 三条铁律：
//! 1. `conclusion` 恒为 `None`，schema 校验拒收字符串；
//! 2. 清单里的数字只能搬 `coverage`（`totals.bySource` 来自 `status.returned`，
//!    `rawCount` / `clusterCount` 来自 `SearchOutcome`），**没有一处重新数 `hits.len()`**；
//! 3. `notSearched` 由内置 registry 按本次 query 与配置动态生成，非空且每项都说清「缺什么、怎么补」。

use std::collections::HashMap;

use crate::error::AppError;
use crate::search::types::{
    ClosestItem, CoverageRow, EvidenceReport, HitSidecar, NotSearched, NotSearchedReason, ReportTotals,
    SearchHit, SearchOutcome, SearchQuery, SourceId, SourceState, SourceStatus,
};
use crate::search::util;

const SCHEMA_VERSION: &str = "1.0";

/// 「为什么像」里禁止出现的判断词（B1 §4.4 / 检查表 §6）。
const JUDGEMENT_WORDS: [&str; 9] = [
    "高度相关",
    "非常匹配",
    "重要",
    "值得",
    "相关性强",
    "高度匹配",
    "很有价值",
    "足够",
    "覆盖全面",
];

/// 全项目禁用文案（检查表 §7 / §12）。渲染与生成都不允许出现。
const FORBIDDEN_PHRASES: [&str; 8] = [
    "未找到相关研究",
    "检索完成",
    "覆盖全面",
    "数据可能不完整",
    "暂无",
    "N/A",
    "无结果",
    "服务暂时不可用",
];

// ---------------------------------------------------------------------------
// 入口
// ---------------------------------------------------------------------------

/// 把 `SearchOutcome` 变成证据清单（纯函数，时间从入参进，不读系统时钟）。
pub fn build_report(outcome: &SearchOutcome, generated_at: &str) -> Result<EvidenceReport, AppError> {
    let coverage = build_coverage(outcome);
    let totals = build_totals(outcome, &coverage);
    let closest = build_closest(outcome, generated_at);
    let not_searched = build_not_searched(outcome);

    let report = EvidenceReport {
        schema_version: SCHEMA_VERSION.to_string(),
        generated_at: generated_at.to_string(),
        query: outcome.query.clone(),
        coverage,
        totals,
        closest,
        // 恒为 null：结论属于用户，检索层不判断「有没有价值」（B1 §4.2）。
        conclusion: None,
        not_searched,
        gaps: build_gaps(outcome),
    };
    validate_report(&report)?;
    Ok(report)
}

/// schema 校验：`conclusion` 必须为 null、why/unlike 合规、未查清单非空或 MVP 源全 ok。
pub fn validate_report(report: &EvidenceReport) -> Result<(), AppError> {
    if report.conclusion.is_some() {
        return Err(AppError::internal(
            "证据清单 conclusion 必须为 null（检索层不给结论）",
        ));
    }
    for item in &report.closest {
        if item.why.len() < 2 {
            return Err(AppError::internal(format!(
                "第 {} 条 closest 的 why 少于 2 条字段级事实",
                item.rank
            )));
        }
        if item.unlike.trim().is_empty() {
            return Err(AppError::internal(format!(
                "第 {} 条 closest 缺少 unlike（防过度暗示）",
                item.rank
            )));
        }
        for why in &item.why {
            if let Some(word) = find_judgement(why) {
                return Err(AppError::internal(format!(
                    "closest 的 why 出现判断词「{word}」，只能用字段级事实"
                )));
            }
        }
        if let Some(word) = find_judgement(&item.unlike) {
            return Err(AppError::internal(format!(
                "closest 的 unlike 出现判断词「{word}」"
            )));
        }
    }
    if report.not_searched.is_empty() {
        // 空数组只有在「registry 里所有 mvp=true 的源都 ok」时才允许（B1 §4.5）。
        let all_mvp_ok = [SourceId::Pubmed, SourceId::Europepmc, SourceId::Clinicaltrials, SourceId::Openalex]
            .iter()
            .all(|source| {
                report
                    .coverage
                    .iter()
                    .any(|row| row.source == *source && row.state == SourceState::Ok)
            });
        if !all_mvp_ok {
            return Err(AppError::internal(
                "未查清单为空，但并非所有 MVP 源都正常；不允许「看起来都查了」",
            ));
        }
    } else {
        for item in &report.not_searched {
            if item.name.trim().is_empty()
                || item.what_it_would_add.trim().is_empty()
                || item.how_to_enable.trim().is_empty()
            {
                return Err(AppError::internal(
                    "未查清单的每一项都要写清「缺什么、怎么补」",
                ));
            }
        }
    }
    Ok(())
}

fn find_judgement(text: &str) -> Option<&'static str> {
    JUDGEMENT_WORDS
        .iter()
        .find(|word| text.contains(**word))
        .copied()
}

/// 渲染文本里是否含禁用文案（单测用；生产不依赖它）。
pub fn find_forbidden_phrases(text: &str) -> Vec<&'static str> {
    FORBIDDEN_PHRASES
        .iter()
        .filter(|phrase| text.contains(**phrase))
        .copied()
        .collect()
}

// ---------------------------------------------------------------------------
// coverage / totals：数字一律搬，不重新数
// ---------------------------------------------------------------------------

fn build_coverage(outcome: &SearchOutcome) -> Vec<CoverageRow> {
    outcome
        .coverage
        .iter()
        .map(|status| CoverageRow {
            source: status.source,
            source_label: status.source.label().to_string(),
            state: status.state,
            hits: status.hits,
            hits_known: status.hits_known,
            returned: status.returned,
            elapsed_ms: status.elapsed_ms,
            effective_query: outcome
                .effective_query
                .get(status.source.as_str())
                .cloned()
                .unwrap_or_default(),
            retry_after_sec: status.retry_after_sec,
            note: status.note.clone(),
            mode: status.mode.clone(),
        })
        .collect()
}

fn build_totals(outcome: &SearchOutcome, coverage: &[CoverageRow]) -> ReportTotals {
    // 先给 4 个源都放 0（Record<SourceId, number> 的键齐全），再逐行搬 coverage.returned。
    let mut by_source: HashMap<String, usize> = SourceId::all()
        .iter()
        .map(|source| (source.as_str().to_string(), 0))
        .collect();
    for row in coverage {
        by_source.insert(row.source.as_str().to_string(), row.returned);
    }
    ReportTotals {
        raw_count: outcome.raw_count,
        cluster_count: outcome.cluster_count,
        by_source,
    }
}

// ---------------------------------------------------------------------------
// closest：min(3, 可展示条数)，每个 cluster 最多一条
// ---------------------------------------------------------------------------

fn is_displayable(hit: &SearchHit) -> bool {
    !hit.title.trim().is_empty()
        && !hit.snippet.trim().is_empty()
        && (hit.url.starts_with("https://") || hit.url.starts_with("http://"))
}

fn build_closest(outcome: &SearchOutcome, generated_at: &str) -> Vec<ClosestItem> {
    let mut picked: Vec<usize> = Vec::new(); // hits 下标，每个 cluster 至多一个

    // 优先按 clusters 顺序取：每个 cluster 取第一条可展示的 hit。
    let mut cluster_seen: Vec<&str> = Vec::new();
    for cluster in &outcome.clusters {
        if picked.len() >= 3 {
            break;
        }
        if cluster_seen.contains(&cluster.cluster_id.as_str()) {
            continue;
        }
        for hit_id in &cluster.hit_ids {
            if let Some((index, hit)) = outcome
                .hits
                .iter()
                .enumerate()
                .find(|(_, hit)| &hit.id == hit_id)
            {
                if is_displayable(hit) {
                    cluster_seen.push(cluster.cluster_id.as_str());
                    picked.push(index);
                    break;
                }
            }
        }
    }

    // clusters 缺失（例如手工构造的 outcome）时，退化为按 sidecar.cluster_id / hit id 去重。
    if picked.is_empty() {
        let mut keys: Vec<String> = Vec::new();
        for (index, hit) in outcome.hits.iter().enumerate() {
            if picked.len() >= 3 {
                break;
            }
            if !is_displayable(hit) {
                continue;
            }
            let key = outcome
                .sidecars
                .iter()
                .find(|sidecar| sidecar.hit_id == hit.id)
                .map(|sidecar| sidecar.cluster_id.clone())
                .filter(|cluster_id| !cluster_id.is_empty())
                .unwrap_or_else(|| format!("hit:{}", hit.id));
            if keys.contains(&key) {
                continue;
            }
            keys.push(key);
            picked.push(index);
        }
    }

    picked
        .iter()
        .enumerate()
        .map(|(rank, index)| {
            let hit = &outcome.hits[*index];
            let sidecar = outcome
                .sidecars
                .iter()
                .find(|sidecar| sidecar.hit_id == hit.id);
            ClosestItem {
                rank: (rank + 1) as u8,
                hit: hit.clone(),
                why: build_why(hit, sidecar, &outcome.query),
                unlike: build_unlike(hit, sidecar, generated_at),
            }
        })
        .collect()
}

const STOPWORDS: [&str; 21] = [
    "in", "of", "the", "and", "or", "a", "an", "for", "with", "to", "on", "by", "vs", "via", "at",
    "as", "from", "is", "are", "be", "this",
];

/// 把检索词切成可比对的词元；返回 (原始写法, 归一化写法)。
fn query_terms(query: &SearchQuery) -> Vec<(String, String)> {
    let mut terms: Vec<(String, String)> = Vec::new();
    let mut sources: Vec<&str> = vec![query.text.as_str()];
    for item in &query.expanded {
        sources.push(item.as_str());
    }
    for source in sources {
        for token in source.split_whitespace() {
            let raw: String = token
                .trim_matches(|ch: char| !ch.is_alphanumeric() && ch != '-' && ch != '+')
                .to_string();
            let normalized = normalize_for_match(&raw);
            if normalized.chars().count() < 2 {
                continue;
            }
            if STOPWORDS.contains(&normalized.as_str()) {
                continue;
            }
            if terms.iter().any(|(_, existing)| existing == &normalized) {
                continue;
            }
            terms.push((raw, normalized));
            if terms.len() >= 6 {
                return terms;
            }
        }
    }
    terms
}

/// 比对用归一：小写、各种连字符统一成 `-`（保留 `Non‑Small-Cell` 这类非断连字符的语义）。
fn normalize_for_match(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        let mapped = if matches!(
            ch,
            '\u{2010}' | '\u{2011}' | '\u{2012}' | '\u{2013}' | '\u{2014}' | '\u{2015}'
        ) {
            '-'
        } else {
            ch
        };
        for lower in mapped.to_lowercase() {
            out.push(lower);
        }
    }
    out
}

/// 「为什么像」：只允许字段级事实（B1 §4.4）。
pub fn build_why(hit: &SearchHit, sidecar: Option<&HitSidecar>, query: &SearchQuery) -> Vec<String> {
    let mut facts: Vec<String> = Vec::new();

    let terms = query_terms(query);
    if !terms.is_empty() {
        let haystack = normalize_for_match(&format!("{} {}", hit.title, hit.snippet));
        let matched: Vec<&(String, String)> = terms
            .iter()
            .filter(|(_, normalized)| haystack.contains(normalized.as_str()))
            .collect();
        if !matched.is_empty() {
            let labels: Vec<&str> = matched.iter().map(|(raw, _)| raw.as_str()).collect();
            facts.push(format!(
                "检索词命中 {}/{}：{}",
                matched.len(),
                terms.len(),
                labels.join("、")
            ));
        }
    }

    if let Some(tail) = clinical_tail_fact(&hit.snippet) {
        facts.push(tail);
    }
    if let Some(year) = hit.year {
        facts.push(format!("{year} 年发表"));
    }
    if let Some(sidecar) = sidecar {
        if let Some(journal) = sidecar
            .journal
            .as_deref()
            .map(str::trim)
            .filter(|journal| !journal.is_empty())
        {
            facts.push(format!("期刊：{journal}"));
        }
        if let Some(citation_count) = sidecar.citation_count {
            facts.push(format!("被引 {citation_count}"));
        }
        if let Some(is_retracted) = sidecar.is_retracted {
            facts.push(format!("撤稿标记：{}", if is_retracted { "是" } else { "否" }));
        }
    }

    // 至少 2 条字段级事实：不足时用来源 / 记录 ID / PMID 这类纯字段补齐（不编判断）。
    if let Some(sidecar) = sidecar {
        if facts.len() < 2 {
            if let Some(pmid) = sidecar.pmid.as_deref() {
                facts.push(format!("PMID：{pmid}"));
            }
            if let Some(nct_id) = sidecar.nct_id.as_deref() {
                facts.push(format!("NCT 号：{nct_id}"));
            }
        }
    }
    if facts.len() < 2 {
        facts.push(format!("来源：{}", hit.source.label()));
    }
    if facts.len() < 2 {
        facts.push(format!("记录 ID：{}", hit.id));
    }
    facts.truncate(5);
    facts
}

/// 从 ClinicalTrials.gov 的结构化尾巴里取字段级事实（B1 §4.4 示例）。
fn clinical_tail_fact(snippet: &str) -> Option<String> {
    let parts: Vec<&str> = snippet.split('｜').skip(1).collect();
    if parts.is_empty() {
        return None;
    }
    let mut intervention: Option<String> = None;
    let mut phases: Option<String> = None;
    let mut status: Option<String> = None;
    let mut enrollment: Option<String> = None;
    for part in parts {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if let Some(rest) = part.strip_prefix("干预：") {
            if !rest.trim().is_empty() {
                intervention = Some(format!("干预：{}", rest.trim()));
            }
        } else if part.starts_with("计划入组") {
            enrollment = Some(part.to_string());
        } else if part.contains('期') && part.chars().count() <= 16 {
            phases = Some(part.to_string());
        } else if part.chars().all(|ch| {
            ch.is_ascii_uppercase() || ch.is_ascii_digit() || ch == '_' || ch == '-' || ch == ' '
        }) && part.chars().count() >= 3
        {
            status = Some(part.to_string());
        }
    }
    let mut segments: Vec<String> = Vec::new();
    if let Some(intervention) = intervention {
        segments.push(intervention);
    }
    if let Some(phases) = phases {
        segments.push(phases);
    }
    if let Some(status) = status {
        segments.push(status);
    }
    if let Some(enrollment) = enrollment {
        segments.push(enrollment);
    }
    if segments.is_empty() {
        None
    } else {
        Some(segments.join("；"))
    }
}

/// 「哪里不像」：至少 1 条，防过度暗示（B1 §4.4）。
pub fn build_unlike(hit: &SearchHit, sidecar: Option<&HitSidecar>, generated_at: &str) -> String {
    let mut facts: Vec<String> = Vec::new();

    if sidecar.and_then(|sidecar| sidecar.is_retracted) == Some(true) {
        facts.push("已被撤稿".to_string());
    }
    match hit.source {
        SourceId::Clinicaltrials => facts.push("是注册试验信息，不是同行评议结论".to_string()),
        SourceId::Openalex => facts.push("引用数与撤稿标记来自元数据，需回原文核对".to_string()),
        _ => {}
    }
    let title_lower = normalize_for_match(&hit.title);
    if title_lower.contains("review") || title_lower.contains("综述") {
        facts.push("是综述，非原始研究".to_string());
    }
    if let Some(year) = hit.year {
        if let Some(current_year) = year_of_timestamp(generated_at) {
            let age = current_year - year;
            if age >= 5 {
                facts.push(format!("发表于 {age} 年前，可能不是最新进展"));
            }
        }
    }
    // 摘要没取到：snippet 退化成标题前缀（PubMed K 条之外 / Europe PMC 无摘要）。
    let title_prefix = util::first_chars(&hit.title, 120);
    let snippet_is_title = !title_prefix.trim().is_empty() && hit.snippet == title_prefix;
    if snippet_is_title || hit.snippet.ends_with("（Europe PMC 无摘要）") {
        facts.push("仅凭标题判断，摘要未取到".to_string());
    }
    let no_doi = sidecar.map(|sidecar| sidecar.doi.is_none()).unwrap_or(true);
    if no_doi && hit.source != SourceId::Clinicaltrials {
        facts.push("无 DOI，正式出版信息未确认".to_string());
    }
    if facts.is_empty() {
        facts.push("仅提供摘要片段，未核验全文".to_string());
    }
    facts.truncate(2);
    facts.join("；")
}

fn year_of_timestamp(timestamp: &str) -> Option<i32> {
    timestamp.get(0..4)?.parse::<i32>().ok()
}

// ---------------------------------------------------------------------------
// notSearched：内置 registry 动态生成（B1 §4.5）
// ---------------------------------------------------------------------------

struct RegistryEntry {
    name: &'static str,
    reason: NotSearchedReason,
    mvp: bool,
    requires_cost: Option<bool>,
    what_it_would_add: &'static str,
    how_to_enable: &'static str,
}

/// B1 §4.5 那张表的 11 个源（顺序即表序）。
const REGISTRY: [RegistryEntry; 11] = [
    RegistryEntry {
        name: "Embase",
        reason: NotSearchedReason::Paywall,
        mvp: false,
        requires_cost: Some(true),
        what_it_would_add: "药学研究与药物机制/剂量方案的专门文献，可能漏掉关键药物评价",
        how_to_enable: "机构订阅 Embase 后接入其检索接口",
    },
    RegistryEntry {
        name: "Cochrane Library",
        reason: NotSearchedReason::Paywall,
        mvp: false,
        requires_cost: Some(true),
        what_it_would_add: "已发表的系统综述与 Meta 分析，可能漏掉已汇总的疗效证据",
        how_to_enable: "机构订阅 Cochrane Library 后接入",
    },
    RegistryEntry {
        name: "Scopus / Web of Science",
        reason: NotSearchedReason::Paywall,
        mvp: false,
        requires_cost: Some(true),
        what_it_would_add: "引文网络与跨学科引用，可能漏掉被引关系里的关键原始研究",
        how_to_enable: "机构订阅 Scopus 或 Web of Science 后接入",
    },
    RegistryEntry {
        name: "CNKI / 万方 / 维普",
        reason: NotSearchedReason::InstitutionAuth,
        mvp: false,
        requires_cost: Some(true),
        what_it_would_add: "中文临床研究，尤其中国人群的队列与真实世界数据",
        how_to_enable: "接入机构账号或购买镜像库访问权",
    },
    RegistryEntry {
        name: "medRxiv / bioRxiv",
        reason: NotSearchedReason::NotInMvp,
        mvp: false,
        requires_cost: Some(false),
        what_it_would_add: "尚未正式发表的预印本，可能漏掉最新机制与早期结果",
        how_to_enable: "接入 Europe PMC 的预印本子集（查询式加 SRC:PPR）",
    },
    RegistryEntry {
        name: "ASCO / ESMO 会议摘要库",
        reason: NotSearchedReason::Paywall,
        mvp: false,
        requires_cost: Some(true),
        what_it_would_add: "最新结果常先出现在会议摘要，可能漏掉近一年的关键数据",
        how_to_enable: "通过会员或机构订阅获得会议摘要库访问权",
    },
    RegistryEntry {
        name: "FDA / EMA 审评文件",
        reason: NotSearchedReason::NotInMvp,
        mvp: false,
        requires_cost: Some(false),
        what_it_would_add: "审评报告里的试验细节与安全性数据，可能漏掉未在论文中发表的细节",
        how_to_enable: "接入 FDA / EMA 的公开审评文件渠道",
    },
    RegistryEntry {
        name: "AdisInsight / Cortellis 管线库",
        reason: NotSearchedReason::Paywall,
        mvp: false,
        requires_cost: Some(true),
        what_it_would_add: "在研药物管线与竞争格局，可能漏掉尚未发表的在研项目",
        how_to_enable: "机构订阅 AdisInsight 或 Cortellis 后接入",
    },
    RegistryEntry {
        name: "WHO ICTRP",
        reason: NotSearchedReason::NotInMvp,
        mvp: false,
        requires_cost: Some(false),
        what_it_would_add: "全球试验注册库汇总，可能漏掉非美国注册的临床试验",
        how_to_enable: "接入 WHO ICTRP 的公开检索接口",
    },
    RegistryEntry {
        name: "ChiCTR（中国临床试验注册中心）",
        reason: NotSearchedReason::NotInMvp,
        mvp: false,
        requires_cost: Some(false),
        what_it_would_add: "中国注册的临床试验，可能漏掉国内开展的临床研究",
        how_to_enable: "接入 ChiCTR 的公开检索接口",
    },
    RegistryEntry {
        name: "OpenAlex（无 key 环境）",
        reason: NotSearchedReason::ApiKeyMissing,
        mvp: true,
        requires_cost: Some(false),
        what_it_would_add: "引用数与撤稿标记，可能漏掉论文的影响力与撤稿信息",
        how_to_enable: "在设置里填免费 API key（注册后去邮箱点激活链接）",
    },
];

/// 本次是否处于「OpenAlex 无 key / 未检索」状态。
fn openalex_enrich_only(outcome: &SearchOutcome) -> bool {
    match outcome
        .coverage
        .iter()
        .find(|status| status.source == SourceId::Openalex)
    {
        Some(status) => status.state == SourceState::Enrich || status.mode == "enrich-only",
        None => true,
    }
}

fn mvp_source_what_it_would_add(source: SourceId) -> &'static str {
    match source {
        SourceId::Pubmed => "PubMed 的文献主索引与 MeSH 主题词，可能漏掉关键原始研究",
        SourceId::Europepmc => "Europe PMC 的摘要与许可信息，可能漏掉可读摘要的条目",
        SourceId::Clinicaltrials => "在研/已完成试验的分期、状态与干预信息，可能漏掉注册试验",
        SourceId::Openalex => "引用数与撤稿标记，可能漏掉论文的影响力与撤稿信息",
        SourceId::Crossref => "Crossref 的 DOI 元数据与更宽的期刊覆盖，可能漏掉非生物医学文献",
        SourceId::Arxiv => "arXiv 预印本与方法细节，可能漏掉最新未正式发表的工作",
        SourceId::Semanticscholar => "Semantic Scholar 的引用关系与撤稿信号，可能漏掉跨领域引用",
        SourceId::Dblp => "DBLP 的计算机领域会议/期刊记录，可能漏掉 CS 文献",
    }
}

fn failure_not_searched(status: &SourceStatus) -> Option<NotSearched> {
    // 文案分流（2026-12-09 拍板）：
    // - 失败源 = 「本次未查成」（重试或稍后再查），不是「未接」；
    // - 授权类失败 = auth_required（怎么授权）；
    // - 未接来源由 registry 用 not_in_mvp / paywall / institution_auth 表达。
    let reason = match status.state {
        SourceState::AuthRequired => NotSearchedReason::AuthRequired,
        SourceState::Timeout
        | SourceState::NetworkError
        | SourceState::SchemaChanged
        | SourceState::RateLimited
        | SourceState::CircuitOpen => NotSearchedReason::FailedThisRun,
        _ => return None,
    };
    let recovery = match status.state {
        SourceState::AuthRequired => "在设置页填写或激活对应 key 后重试本次检索".to_string(),
        SourceState::RateLimited => match status.retry_after_sec {
            Some(seconds) => format!(
                "重试本次检索或稍后再查（约 {} 后恢复）",
                humanize_seconds(seconds)
            ),
            None => "重试本次检索或稍后再查".to_string(),
        },
        SourceState::CircuitOpen => "重试本次检索或稍后再查（该源本次已暂停，约 30 分钟后半开）".to_string(),
        _ => "重试本次检索或稍后再查".to_string(),
    };
    Some(NotSearched {
        name: status.source.label().to_string(),
        reason,
        what_it_would_add: mvp_source_what_it_would_add(status.source).to_string(),
        how_to_enable: recovery,
        requires_cost: Some(false),
    })
}

fn build_not_searched(outcome: &SearchOutcome) -> Vec<NotSearched> {
    let mut entries: Vec<NotSearched> = Vec::new();
    let coverage_empty = outcome.coverage.is_empty();

    if coverage_empty {
        // 总预算耗尽 / 编排层没拿到任何源的结果：四个 MVP 源都要如实写「本次未查成」。
        for source in SourceId::all() {
            entries.push(NotSearched {
                name: source.label().to_string(),
                reason: NotSearchedReason::FailedThisRun,
                what_it_would_add: mvp_source_what_it_would_add(source).to_string(),
                how_to_enable: "本次未取回结果（总预算或超时），重试本次检索或稍后再查".to_string(),
                requires_cost: Some(false),
            });
        }
    }

    // 本次运行里失败的 MVP 源：如实列进未查清单（检查表 §11「本次未查成」）。
    for status in &outcome.coverage {
        if let Some(entry) = failure_not_searched(status) {
            entries.push(entry);
        }
    }

    let enrich_only = openalex_enrich_only(outcome);
    for registry in &REGISTRY {
        if registry.mvp {
            // OpenAlex 只在「无 key / enrich-only」时才算未参与检索（检查表 §12）。
            if !coverage_empty && enrich_only {
                entries.push(NotSearched {
                    name: registry.name.to_string(),
                    reason: registry.reason,
                    what_it_would_add: registry.what_it_would_add.to_string(),
                    how_to_enable: registry.how_to_enable.to_string(),
                    requires_cost: registry.requires_cost,
                });
            }
            continue;
        }
        entries.push(NotSearched {
            name: registry.name.to_string(),
            reason: registry.reason,
            what_it_would_add: registry.what_it_would_add.to_string(),
            how_to_enable: registry.how_to_enable.to_string(),
            requires_cost: registry.requires_cost,
        });
    }
    entries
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

// ---------------------------------------------------------------------------
// gaps：检索边界
// ---------------------------------------------------------------------------

fn build_gaps(outcome: &SearchOutcome) -> Vec<String> {
    let mut gaps: Vec<String> = Vec::new();
    match (
        outcome.query.date_from.as_deref().filter(|text| !text.is_empty()),
        outcome.query.date_to.as_deref().filter(|text| !text.is_empty()),
    ) {
        (Some(from), Some(to)) => gaps.push(format!("仅检索 {from} 至 {to} 发表的记录")),
        (Some(from), None) => gaps.push(format!("仅检索 {from} 之后发表的记录")),
        (None, Some(to)) => gaps.push(format!("仅检索 {to} 之前发表的记录")),
        (None, None) => {}
    }
    if let Some(limit) = outcome.query.limit_per_source {
        gaps.push(format!("每源最多取回 {limit} 条，更靠后的命中未列出"));
    }
    for status in &outcome.coverage {
        if !status.state.is_ok() && status.state != SourceState::Enrich {
            gaps.push(format!(
                "{} 本次未查成（{}），该源可能存在的条目未进入清单",
                status.source.label(),
                status.state.label()
            ));
        }
    }
    if !outcome.coverage.is_empty() && openalex_enrich_only(outcome) {
        gaps.push("OpenAlex 未参与检索，引用数与撤稿标记只对已有命中补全".to_string());
    }
    gaps
}

// ---------------------------------------------------------------------------
// render_markdown（B1 §4.6 模板；结论留空）
// ---------------------------------------------------------------------------

fn escape_cell(text: &str) -> String {
    let collapsed = util::collapse_whitespace(text);
    let escaped = collapsed.replace('|', "\\|");
    compact(&escaped, 220)
}

fn compact(text: &str, max_chars: usize) -> String {
    let collapsed = util::collapse_whitespace(text);
    if collapsed.chars().count() <= max_chars {
        return collapsed;
    }
    let mut out: String = collapsed.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn format_elapsed(elapsed_ms: u64) -> String {
    if elapsed_ms >= 1_000 {
        format!("{:.1}s", elapsed_ms as f64 / 1_000.0)
    } else {
        format!("{elapsed_ms}ms")
    }
}

fn reason_text(reason: NotSearchedReason) -> &'static str {
    match reason {
        NotSearchedReason::Paywall => "需订阅",
        NotSearchedReason::InstitutionAuth => "需机构授权",
        NotSearchedReason::ApiKeyMissing => "免费 key 未配置",
        // 免费可接但本期未实现：绝不写「需授权」（检查表 §6）。
        NotSearchedReason::NotInMvp => "免费但本期未接入",
        NotSearchedReason::AuthRequired => "需授权（本次未查成）",
        NotSearchedReason::FailedThisRun => "本次未查成",
    }
}

/// 人读 Markdown（B1 §4.6）。最后一行固定是「（留空，由你判断）」。
pub fn render_markdown(report: &EvidenceReport) -> String {
    let mut out = String::new();
    out.push_str("## 检索证据清单\n\n");
    out.push_str(&format!("**问题**：{}\n", report.query.text.trim()));
    out.push_str(&format!(
        "**生成于**：{}｜合并后 {} 篇，各源原始 {} 条\n\n",
        report.generated_at, report.totals.cluster_count, report.totals.raw_count
    ));

    out.push_str(&format!("### 已查 {} 个源\n\n", report.coverage.len()));
    out.push_str("| 源 | 状态 | 命中 | 取回 | 用时 | 备注 |\n");
    out.push_str("|---|---|---|---|---|---|\n");
    for row in &report.coverage {
        let hits = if row.hits_known {
            row.hits.to_string()
        } else {
            "—".to_string()
        };
        let mut notes: Vec<String> = Vec::new();
        if !row.effective_query.trim().is_empty() {
            notes.push(format!("检索式：{}", compact(&row.effective_query, 90)));
        }
        if let Some(note) = row.note.as_deref().filter(|note| !note.trim().is_empty()) {
            notes.push(compact(note, 180));
        }
        if let Some(seconds) = row.retry_after_sec {
            notes.push(format!("Retry-After {seconds}s"));
        }
        if row.state == SourceState::Enrich {
            notes.push("enrich-only，不参与命中计数".to_string());
        }
        out.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} |\n",
            escape_cell(&row.source_label),
            row.state.label(),
            hits,
            row.returned,
            format_elapsed(row.elapsed_ms),
            escape_cell(&notes.join("；"))
        ));
    }
    out.push('\n');
    out.push_str(
        "> 署名：PubMed/NCBI、Europe PMC、ClinicalTrials.gov、OpenAlex（数据许可 CC0）。\
仅缓存元数据与 ≤320 字符摘要片段，全文请跳原文链接。\n\n",
    );
    let gaps = &report.gaps;
    if !gaps.is_empty() {
        out.push_str(&format!("> 检索边界：{}\n\n", gaps.join("；")));
    }

    out.push_str(&format!("### 最接近的 {} 条\n\n", report.closest.len()));
    for item in &report.closest {
        out.push_str(&format!("**{}. {}**\n", item.rank, escape_cell(&item.hit.title)));
        out.push_str(&format!("- 链接：{}\n", item.hit.url));
        out.push_str(&format!("- 像在哪：{}\n", item.why.join("；")));
        out.push_str(&format!("- 不像：{}\n", item.unlike));
        out.push_str(&format!(
            "- 许可：{}（全文入口仅在 cc0-1.0 / cc-by-* 时提供）\n\n",
            item.hit.license.as_str()
        ));
    }

    out.push_str(&format!("### 没查的源（{} 项）\n\n", report.not_searched.len()));
    for item in &report.not_searched {
        out.push_str(&format!(
            "- **{}**：{}。缺它可能漏掉{}。开通方式：{}。\n",
            item.name,
            reason_text(item.reason),
            item.what_it_would_add.trim_end_matches('。'),
            item.how_to_enable.trim_end_matches('。')
        ));
    }
    out.push('\n');

    out.push_str("### 结论\n\n");
    out.push_str("（留空，由你判断）\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_report() -> EvidenceReport {
        EvidenceReport {
            schema_version: SCHEMA_VERSION.to_string(),
            generated_at: "2026-12-08T15:52:00Z".to_string(),
            query: SearchQuery {
                text: "PD-1 inhibitor resistance NSCLC".to_string(),
                expanded: Vec::new(),
                date_from: None,
                date_to: None,
                limit_per_source: Some(20),
            },
            coverage: vec![CoverageRow {
                source: SourceId::Pubmed,
                source_label: "PubMed".to_string(),
                state: SourceState::Ok,
                hits: 1490,
                hits_known: true,
                returned: 1,
                elapsed_ms: 1800,
                effective_query: "\"PD-1\"[All Fields]".to_string(),
                retry_after_sec: None,
                note: None,
                mode: "search".to_string(),
            }],
            totals: ReportTotals {
                raw_count: 1,
                cluster_count: 1,
                by_source: HashMap::new(),
            },
            closest: vec![ClosestItem {
                rank: 1,
                hit: SearchHit {
                    source: SourceId::Pubmed,
                    id: "pubmed:40133478".to_string(),
                    title: "Update 2025: Management of Non-Small-Cell Lung Cancer".to_string(),
                    year: Some(2025),
                    url: "https://pubmed.ncbi.nlm.nih.gov/40133478/".to_string(),
                    snippet: "Lung cancer remains the leading cause of cancer-related mortality.".to_string(),
                    retrieved_at: "2026-12-08T15:50:12Z".to_string(),
                    license: crate::search::types::LicenseCode::PublisherCopyright,
                },
                why: vec![
                    "检索词命中 2/3：PD-1、NSCLC".to_string(),
                    "2025 年发表".to_string(),
                ],
                unlike: "无 DOI，正式出版信息未确认".to_string(),
            }],
            conclusion: None,
            not_searched: vec![NotSearched {
                name: "Cochrane Library".to_string(),
                reason: NotSearchedReason::Paywall,
                what_it_would_add: "系统综述与 Meta 分析".to_string(),
                how_to_enable: "机构订阅后接入".to_string(),
                requires_cost: Some(true),
            }],
            gaps: vec!["每源最多取回 20 条".to_string()],
        }
    }

    #[test]
    fn rejects_string_conclusion() {
        let mut report = sample_report();
        report.conclusion = Some(serde_json::json!("值得深入研究"));
        assert!(validate_report(&report).is_err());
    }

    #[test]
    fn rejects_judgement_words_in_why() {
        let mut report = sample_report();
        report.closest[0].why[0] = "高度相关".to_string();
        assert!(validate_report(&report).is_err());
    }

    #[test]
    fn rejects_empty_not_searched_without_all_mvp_ok() {
        let mut report = sample_report();
        report.not_searched.clear();
        assert!(validate_report(&report).is_err());
    }

    #[test]
    fn render_ends_with_blank_conclusion() {
        let markdown = render_markdown(&sample_report());
        assert!(markdown.trim_end().ends_with("（留空，由你判断）"));
        assert!(find_forbidden_phrases(&markdown).is_empty());
    }
}
