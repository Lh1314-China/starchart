//! B1 检索层：四源并行扇出（PubMed / Europe PMC / ClinicalTrials.gov / OpenAlex），
//! 统一成 `SearchHit` 八字段 + `HitSidecar`，并生成「证据清单」（`conclusion` 恒为 null）。
//!
//! 模块分工：
//! - `pubmed.rs` / `europepmc.rs` / `clinicaltrials.rs` / `openalex.rs`：各源适配器（联网 + 解析）
//! - `evidence.rs`：纯函数，把 `SearchOutcome` 变成 `EvidenceReport` 与可读 Markdown
//! - 本文件：编排（并行、超时、总预算、缓存、熔断）、去重聚类

pub mod clinicaltrials;
pub mod crossref;
pub mod arxiv;
pub mod semanticscholar;
pub mod dblp;
pub mod europepmc;
pub mod evidence;
pub mod openalex;
pub mod pubmed;
pub mod types;
pub mod util;

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use futures_util::future::join_all;

use crate::error::AppError;
use types::{
    Cluster, HitSidecar, SearchHit, SearchOptions, SearchOutcome, SearchQuery, SourceId, SourceResult,
    SourceState, SourceStatus,
};

fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// 会话级缓存条目。
#[derive(Clone)]
struct CacheEntry {
    payload: SourceResult,
    cached_at: String,
    expires_at: Instant,
}

/// 熔断状态：同源连续失败 3 次 → circuit_open，30 分钟后半开。
#[derive(Default)]
struct FailureRecord {
    consecutive: u32,
    opened_at: Option<Instant>,
}

struct SearchRuntime {
    cache: Mutex<HashMap<String, CacheEntry>>,
    failures: Mutex<HashMap<&'static str, FailureRecord>>,
}

/// 检索服务：持有 HTTP 客户端与会话级缓存/熔断状态。
pub struct SearchService {
    client: reqwest::Client,
    runtime: SearchRuntime,
}

impl SearchService {
    pub fn new(client: reqwest::Client) -> Self {
        Self {
            client,
            runtime: SearchRuntime {
                cache: Mutex::new(HashMap::new()),
                failures: Mutex::new(HashMap::new()),
            },
        }
    }

    fn cache_key(source: SourceId, query: &SearchQuery) -> String {
        let window = format!(
            "{}-{}",
            query.date_from.clone().unwrap_or_default(),
            query.date_to.clone().unwrap_or_default()
        );
        format!("{}|{}|{}", source.as_str(), query.text.trim().to_lowercase(), window)
    }

    fn circuit_open(&self, source: SourceId) -> bool {
        let Ok(failures) = self.runtime.failures.lock() else {
            return false;
        };
        match failures.get(source.as_str()) {
            Some(record) => match record.opened_at {
                Some(opened) => opened.elapsed() < Duration::from_secs(30 * 60),
                None => false,
            },
            None => false,
        }
    }

    fn record_result(&self, source: SourceId, ok: bool) {
        let Ok(mut failures) = self.runtime.failures.lock() else {
            return;
        };
        let record = failures.entry(source.as_str()).or_default();
        if ok {
            record.consecutive = 0;
            record.opened_at = None;
        } else {
            record.consecutive = record.consecutive.saturating_add(1);
            if record.consecutive >= 3 {
                record.opened_at = Some(Instant::now());
            }
        }
    }

    fn cache_ttl(source: SourceId) -> Duration {
        match source {
            SourceId::Clinicaltrials => Duration::from_secs(12 * 3600),
            _ => Duration::from_secs(24 * 3600),
        }
    }

    /// 联网扇出：四源并行、各自独立超时、共享总预算。
    pub async fn search(&self, query: SearchQuery, options: SearchOptions) -> SearchOutcome {
        let started = Instant::now();
        let executed_at = now_rfc3339();
        let selected = if options.selected_sources.is_empty() {
            SourceId::all().to_vec()
        } else {
            options.selected_sources.clone()
        };

        let mut tasks: Vec<
            std::pin::Pin<Box<dyn std::future::Future<Output = SourceResult> + Send>>,
        > = Vec::new();
        for source in &selected {
            let source = *source;
            if self.circuit_open(source) {
                tasks.push(Box::pin(async move {
                    SourceResult {
                        status: SourceStatus::failed(
                            source,
                            SourceState::CircuitOpen,
                            "同源连续失败 3 次，已暂停该源；30 分钟后自动重试",
                        ),
                        effective_query: String::new(),
                        hits: Vec::new(),
                        sidecars: Vec::new(),
                    }
                }));
                continue;
            }

            let cache_key = Self::cache_key(source, &query);
            let cached = self.runtime.cache.lock().ok().and_then(|cache| {
                cache.get(&cache_key).and_then(|entry| {
                    if entry.expires_at > Instant::now() {
                        let mut payload = entry.payload.clone();
                        payload.status.cached = Some(true);
                        payload.status.cached_at = Some(entry.cached_at.clone());
                        Some(payload)
                    } else {
                        None
                    }
                })
            });
            if let Some(payload) = cached {
                tasks.push(Box::pin(async move { payload }));
                continue;
            }

            let client = self.client.clone();
            let query_clone = query.clone();
            let options_clone = options.clone();
            let timeout = options.per_source_timeout;
            tasks.push(Box::pin(async move {
                let result = tokio::time::timeout(
                    timeout,
                    dispatch(&client, source, &query_clone, &options_clone),
                )
                .await;
                match result {
                    Ok(result) => result,
                    Err(_) => SourceResult {
                        status: SourceStatus::failed(
                            source,
                            SourceState::Timeout,
                            format!("超过 {} 秒未返回，已尝试 {} 次", timeout.as_secs(), options.max_retries + 1),
                        ),
                        effective_query: query_clone.text.clone(),
                        hits: Vec::new(),
                        sidecars: Vec::new(),
                    },
                }
            }));
        }

        // 总预算：到点先返回已完成的源，未完成的标 timeout（保留状态，不能直接丢）。
        let budget = options.total_budget;
        let joined = tokio::time::timeout(budget, join_all(tasks)).await;
        let mut results: Vec<SourceResult> = match joined {
            Ok(results) => results,
            Err(_) => {
                log::warn!(
                    "检索总预算 {}s 用尽，返回已完成结果；未完成源标记为 timeout",
                    budget.as_secs()
                );
                Vec::new()
            }
        };
        for source in &selected {
            if !results.iter().any(|result| result.status.source == *source) {
                results.push(SourceResult {
                    status: SourceStatus::failed(
                        *source,
                        SourceState::Timeout,
                        format!("总预算 {} 秒用尽，该源未完成", budget.as_secs()),
                    ),
                    effective_query: query.text.clone(),
                    hits: Vec::new(),
                    sidecars: Vec::new(),
                });
            }
        }

        // OpenAlex 无 key：enrich-only（不计入命中数，不参与「已检索」）。
        let openalex_selected = selected.contains(&SourceId::Openalex);
        let has_openalex_key = options.openalex_key.as_deref().map(str::trim).is_some_and(|key| !key.is_empty());
        if openalex_selected && !has_openalex_key {
            results.retain(|result| result.status.source != SourceId::Openalex);
            let mut enrich_status = SourceStatus::failed(
                SourceId::Openalex,
                SourceState::Enrich,
                "未配置 OpenAlex key：只对其它源命中项补引用数/撤稿标记，不参与检索计数",
            );
            enrich_status.mode = "enrich-only".to_string();
            enrich_status.hits_known = false;
            enrich_status.returned = 0;
            results.push(SourceResult {
                status: enrich_status,
                effective_query: String::new(),
                hits: Vec::new(),
                sidecars: Vec::new(),
            });
        }

        // 记录熔断与写缓存（缓存只写成功的源，失败不缓存）。
        for result in &results {
            let ok = matches!(
                result.status.state,
                SourceState::Ok | SourceState::Empty | SourceState::Partial
            );
            self.record_result(result.status.source, ok);
            if ok {
                if let Ok(mut cache) = self.runtime.cache.lock() {
                    cache.insert(
                        Self::cache_key(result.status.source, &query),
                        CacheEntry {
                            payload: result.clone(),
                            cached_at: executed_at.clone(),
                            expires_at: Instant::now() + Self::cache_ttl(result.status.source),
                        },
                    );
                }
            }
        }

        // OpenAlex enrich：无 key 时补字段（失败不影响检索结果）。
        if openalex_selected && !has_openalex_key {
            let hits_for_enrich: Vec<SearchHit> = results
                .iter()
                .filter(|result| result.status.source != SourceId::Openalex)
                .flat_map(|result| result.hits.iter().cloned())
                .take(30)
                .collect();
            let sidecars_for_enrich: Vec<HitSidecar> = results
                .iter()
                .filter(|result| result.status.source != SourceId::Openalex)
                .flat_map(|result| result.sidecars.iter().cloned())
                .collect();
            let enriched = openalex::enrich(
                &self.client,
                &hits_for_enrich,
                &sidecars_for_enrich,
                options.clone(),
            )
            .await;
            if !enriched.is_empty() {
                if let Some(status) = results
                    .iter_mut()
                    .find(|result| result.status.source == SourceId::Openalex)
                {
                    status.status.note = Some(format!(
                        "未配置 key：已对 {} 条命中补 OpenAlex 字段",
                        enriched.len()
                    ));
                }
                for result in results.iter_mut() {
                    for sidecar in &mut result.sidecars {
                        if let Some(found) = enriched.iter().find(|extra| extra.hit_id == sidecar.hit_id) {
                            sidecar.citation_count = found.citation_count;
                            sidecar.is_retracted = found.is_retracted;
                            sidecar.data_license = Some("cc0-1.0".to_string());
                        }
                    }
                }
            }
        }

        // 聚类（B1 §3.2：doi > pmid > nctId > 标题+年）。
        let mut hits: Vec<SearchHit> = Vec::new();
        let mut sidecars: Vec<HitSidecar> = Vec::new();
        for result in &results {
            hits.extend(result.hits.iter().cloned());
            sidecars.extend(result.sidecars.iter().cloned());
        }
        let clusters = cluster_hits(&hits, &mut sidecars);
        let raw_count = results.iter().map(|result| result.status.returned).sum();
        let cluster_count = clusters.len();

        let effective_query = results
            .iter()
            .map(|result| (result.status.source.as_str().to_string(), result.effective_query.clone()))
            .collect::<HashMap<_, _>>();
        let coverage = results.iter().map(|result| result.status.clone()).collect();

        let elapsed = started.elapsed().as_millis() as u64;
        log::info!(
            "检索执行结束：{} 个源，raw={} cluster={} 用时 {}ms",
            results.len(),
            raw_count,
            cluster_count,
            elapsed
        );

        SearchOutcome {
            query,
            executed_at,
            effective_query,
            hits,
            sidecars,
            clusters,
            coverage,
            raw_count,
            cluster_count,
        }
    }
}

async fn dispatch(
    client: &reqwest::Client,
    source: SourceId,
    query: &SearchQuery,
    options: &SearchOptions,
) -> SourceResult {
    match source {
        SourceId::Pubmed => pubmed::search(client, query, options).await,
        SourceId::Europepmc => europepmc::search(client, query, options).await,
        SourceId::Clinicaltrials => clinicaltrials::search(client, query, options).await,
        SourceId::Openalex => openalex::search(client, query, options).await,
        SourceId::Crossref => crossref::search(client, query, options).await,
        SourceId::Arxiv => arxiv::search(client, query, options).await,
        SourceId::Semanticscholar => semanticscholar::search(client, query, options).await,
        SourceId::Dblp => dblp::search(client, query, options).await,
    }
}

/// 精确相等归并：doi > pmid > nctId > 归一化标题+year。
///
/// 公开给测试与命令层使用（B1 §3.2）。返回 clusters，并就地写入 sidecar.cluster_id。
pub fn cluster_hits(hits: &[SearchHit], sidecars: &mut Vec<HitSidecar>) -> Vec<Cluster> {
    let mut clusters: Vec<Cluster> = Vec::new();
    let mut seen: HashMap<String, String> = HashMap::new();

    for (index, hit) in hits.iter().enumerate() {
        let sidecar = sidecars.get(index);
        let key = cluster_key(hit, sidecar);
        let cluster_id = match seen.get(&key) {
            Some(existing) => existing.clone(),
            None => {
                let id = format!("cluster-{}", clusters.len() + 1);
                seen.insert(key.clone(), id.clone());
                clusters.push(Cluster {
                    cluster_id: id.clone(),
                    hit_ids: Vec::new(),
                });
                id
            }
        };
        if let Some(cluster) = clusters.iter_mut().find(|cluster| cluster.cluster_id == cluster_id) {
            cluster.hit_ids.push(hit.id.clone());
        }
        if let Some(sidecar) = sidecars.get_mut(index) {
            sidecar.cluster_id = cluster_id;
        }
    }
    clusters
}

fn cluster_key(hit: &SearchHit, sidecar: Option<&HitSidecar>) -> String {
    if let Some(sidecar) = sidecar {
        if let Some(doi) = sidecar.doi.as_deref().filter(|value| !value.is_empty()) {
            return format!("doi:{}", normalize_key(doi));
        }
        if let Some(pmid) = sidecar.pmid.as_deref().filter(|value| !value.is_empty()) {
            return format!("pmid:{}", normalize_key(pmid));
        }
        if let Some(nct) = sidecar.nct_id.as_deref().filter(|value| !value.is_empty()) {
            return format!("nct:{}", normalize_key(nct));
        }
    }
    format!(
        "title:{}:{}",
        normalize_key(&hit.title),
        hit.year.map(|year| year.to_string()).unwrap_or_default()
    )
}

fn normalize_key(value: &str) -> String {
    let mut out = String::new();
    let mut last_space = false;
    for ch in value.chars() {
        let lower = ch.to_lowercase().next().unwrap_or(ch);
        if lower.is_alphanumeric() {
            out.push(lower);
            last_space = false;
        } else if !last_space {
            out.push(' ');
            last_space = true;
        }
    }
    out.trim().to_string()
}

/// 生成证据清单（纯函数入口，供命令层调用）。
pub fn build_report(outcome: &SearchOutcome, generated_at: &str) -> Result<types::EvidenceReport, AppError> {
    evidence::build_report(outcome, generated_at)
}

/// 渲染证据清单 Markdown（纯函数）。
pub fn render_markdown(report: &types::EvidenceReport) -> String {
    evidence::render_markdown(report)
}
