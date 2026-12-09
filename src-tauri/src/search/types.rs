//! B1 检索层数据契约（严格按《检索层设计》§3.5 / §4.3）。
//!
//! 注意：`SearchHit` 只有 8 个字段，其余信息一律外挂到 `HitSidecar`。

use serde::{Deserialize, Serialize};

use crate::error::AppError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceId {
    Pubmed,
    Europepmc,
    Clinicaltrials,
    Openalex,
    // 扩展免费源（v3 接入层）
    Crossref,
    Arxiv,
    Semanticscholar,
    Dblp,
}

impl SourceId {
    pub fn label(self) -> &'static str {
        match self {
            Self::Pubmed => "PubMed",
            Self::Europepmc => "Europe PMC",
            Self::Clinicaltrials => "ClinicalTrials.gov",
            Self::Openalex => "OpenAlex",
            Self::Crossref => "Crossref",
            Self::Arxiv => "arXiv",
            Self::Semanticscholar => "Semantic Scholar",
            Self::Dblp => "DBLP",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pubmed => "pubmed",
            Self::Europepmc => "europepmc",
            Self::Clinicaltrials => "clinicaltrials",
            Self::Openalex => "openalex",
            Self::Crossref => "crossref",
            Self::Arxiv => "arxiv",
            Self::Semanticscholar => "semanticscholar",
            Self::Dblp => "dblp",
        }
    }

    /// B1 MVP 四源（默认检索集合，保持不变）。
    pub fn all() -> [SourceId; 4] {
        [
            Self::Pubmed,
            Self::Europepmc,
            Self::Clinicaltrials,
            Self::Openalex,
        ]
    }

    /// 接入层 v3 的四个免费扩展源（检索页可选，默认不勾选）。
    pub fn extended() -> [SourceId; 4] {
        [
            Self::Crossref,
            Self::Arxiv,
            Self::Semanticscholar,
            Self::Dblp,
        ]
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "pubmed" => Some(Self::Pubmed),
            "europepmc" => Some(Self::Europepmc),
            "clinicaltrials" => Some(Self::Clinicaltrials),
            "openalex" => Some(Self::Openalex),
            "crossref" => Some(Self::Crossref),
            "arxiv" => Some(Self::Arxiv),
            "semanticscholar" => Some(Self::Semanticscholar),
            "dblp" => Some(Self::Dblp),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LicenseCode {
    #[serde(rename = "cc0-1.0")]
    Cc0,
    #[serde(rename = "cc-by-4.0")]
    CcBy,
    #[serde(rename = "cc-by-nc-4.0")]
    CcByNc,
    #[serde(rename = "cc-by-nc-nd-4.0")]
    CcByNcNd,
    #[serde(rename = "publisher-copyright")]
    PublisherCopyright,
    #[serde(rename = "public-domain-with-terms")]
    PublicDomainWithTerms,
    #[serde(rename = "unknown")]
    Unknown,
}

impl LicenseCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cc0 => "cc0-1.0",
            Self::CcBy => "cc-by-4.0",
            Self::CcByNc => "cc-by-nc-4.0",
            Self::CcByNcNd => "cc-by-nc-nd-4.0",
            Self::PublisherCopyright => "publisher-copyright",
            Self::PublicDomainWithTerms => "public-domain-with-terms",
            Self::Unknown => "unknown",
        }
    }

    /// 合规规则：只有 CC0 / CC-BY 才允许给全文入口。
    pub fn allows_fulltext_link(self) -> bool {
        matches!(self, Self::Cc0 | Self::CcBy)
    }

    /// 归一化各家原始许可值（B1 §3.4）。
    pub fn from_raw(raw: Option<&str>, source: SourceId) -> (Self, Option<String>) {
        let raw_value = raw.map(str::trim).filter(|value| !value.is_empty()).map(str::to_string);
        let normalized = raw_value.as_deref().map(|value| value.to_lowercase());
        let code = match normalized.as_deref() {
            Some(value) if value.contains("cc0") => Self::Cc0,
            Some(value) if value.contains("cc by-nc-nd") || value.contains("by-nc-nd") => Self::CcByNcNd,
            Some(value) if value.contains("cc by-nc") || value.contains("by-nc") => Self::CcByNc,
            Some(value) if value.contains("cc by") || value.contains("by 4.0") || value.contains("cc-by") => {
                Self::CcBy
            }
            Some(value) if value.contains("public domain") => Self::PublicDomainWithTerms,
            _ => match source {
                SourceId::Clinicaltrials => Self::PublicDomainWithTerms,
                SourceId::Pubmed => Self::PublisherCopyright,
                _ => Self::Unknown,
            },
        };
        (code, raw_value)
    }
}

/// SearchHit：8 个字段，一个都不多（B1 §3.1）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchHit {
    pub source: SourceId,
    pub id: String,
    pub title: String,
    pub year: Option<i32>,
    pub url: String,
    pub snippet: String,
    pub retrieved_at: String,
    pub license: LicenseCode,
}

/// HitSidecar：其余信息全放这里（B1 §3.5）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HitSidecar {
    pub hit_id: String,
    pub cluster_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doi: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pmid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pmcid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nct_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub authors_short: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub journal: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub citation_count: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_retracted: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub license_raw: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub license_inferred: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data_license: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchQuery {
    pub text: String,
    #[serde(default)]
    pub expanded: Vec<String>,
    #[serde(default)]
    pub date_from: Option<String>,
    #[serde(default)]
    pub date_to: Option<String>,
    #[serde(default)]
    pub limit_per_source: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceState {
    Ok,
    Empty,
    Partial,
    Timeout,
    RateLimited,
    AuthRequired,
    SchemaChanged,
    NetworkError,
    CircuitOpen,
    Enrich,
}

impl SourceState {
    pub fn is_ok(self) -> bool {
        matches!(self, Self::Ok | Self::Empty | Self::Partial | Self::Enrich)
    }

    /// 界面文案：原因 + 何时能好（B1 §5.5，禁用「未找到相关研究」类表述）。
    pub fn label(self) -> &'static str {
        match self {
            Self::Ok => "正常",
            Self::Empty => "该源 0 条",
            Self::Partial => "部分结果",
            Self::Timeout => "超时",
            Self::RateLimited => "被限流",
            Self::AuthRequired => "需要 key",
            Self::SchemaChanged => "接口结构变化",
            Self::NetworkError => "网络不可达",
            Self::CircuitOpen => "已暂停该源",
            Self::Enrich => "仅补字段，未参与检索",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceStatus {
    pub source: SourceId,
    pub state: SourceState,
    /// 该源报告的总命中数（未知时用 returned，且 hits_known=false）
    pub hits: i64,
    pub hits_known: bool,
    pub returned: usize,
    pub attempts: u32,
    pub elapsed_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after_sec: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cached: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cached_at: Option<String>,
    pub mode: String,
}

impl SourceStatus {
    pub fn new(source: SourceId) -> Self {
        Self {
            source,
            state: SourceState::Ok,
            hits: 0,
            hits_known: false,
            returned: 0,
            attempts: 1,
            elapsed_ms: 0,
            http_status: None,
            retry_after_sec: None,
            note: None,
            cached: None,
            cached_at: None,
            mode: "search".to_string(),
        }
    }

    pub fn failed(source: SourceId, state: SourceState, note: impl Into<String>) -> Self {
        let mut status = Self::new(source);
        status.state = state;
        status.note = Some(note.into());
        status
    }
}

/// 单个源适配器的返回。
#[derive(Debug, Clone)]
pub struct SourceResult {
    pub status: SourceStatus,
    pub effective_query: String,
    pub hits: Vec<SearchHit>,
    pub sidecars: Vec<HitSidecar>,
}

impl SourceResult {
    pub fn empty(source: SourceId, effective_query: String) -> Self {
        Self {
            status: SourceStatus::new(source),
            effective_query,
            hits: Vec::new(),
            sidecars: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Cluster {
    pub cluster_id: String,
    pub hit_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchOutcome {
    pub query: SearchQuery,
    pub executed_at: String,
    pub effective_query: std::collections::HashMap<String, String>,
    pub hits: Vec<SearchHit>,
    pub sidecars: Vec<HitSidecar>,
    pub clusters: Vec<Cluster>,
    pub coverage: Vec<SourceStatus>,
    pub raw_count: usize,
    pub cluster_count: usize,
}

/// 检索运行参数（对应 B1 RunOptions 的工程版）。
#[derive(Debug, Clone)]
pub struct SearchOptions {
    pub per_source_timeout: std::time::Duration,
    pub total_budget: std::time::Duration,
    pub max_retries: u32,
    pub limit_per_source: usize,
    pub tool: String,
    pub email: String,
    pub openalex_key: Option<String>,
    /// Semantic Scholar 可选 key（S2_API_KEY；无 key 走共享池限流）。
    pub semanticscholar_key: Option<String>,
    pub selected_sources: Vec<SourceId>,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            per_source_timeout: std::time::Duration::from_millis(15_000),
            total_budget: std::time::Duration::from_millis(25_000),
            max_retries: 2,
            limit_per_source: 20,
            tool: "starchart".to_string(),
            email: String::new(),
            openalex_key: None,
            semanticscholar_key: None,
            selected_sources: SourceId::all().to_vec(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotSearchedReason {
    Paywall,
    InstitutionAuth,
    ApiKeyMissing,
    NotInMvp,
    /// 源接入了但本次需要授权（key 无效/未激活）
    AuthRequired,
    /// 源接入了、本次也查了，但没查成（超时/限流/网络/接口变化/熔断）
    FailedThisRun,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotSearched {
    pub name: String,
    pub reason: NotSearchedReason,
    pub what_it_would_add: String,
    pub how_to_enable: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requires_cost: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClosestItem {
    pub rank: u8,
    pub hit: SearchHit,
    pub why: Vec<String>,
    pub unlike: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoverageRow {
    pub source: SourceId,
    pub source_label: String,
    pub state: SourceState,
    pub hits: i64,
    pub hits_known: bool,
    pub returned: usize,
    pub elapsed_ms: u64,
    pub effective_query: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after_sec: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub mode: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReportTotals {
    pub raw_count: usize,
    pub cluster_count: usize,
    pub by_source: std::collections::HashMap<String, usize>,
}

/// 证据清单（B1 §4.3）。conclusion 恒为 null。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceReport {
    pub schema_version: String,
    pub generated_at: String,
    pub query: SearchQuery,
    pub coverage: Vec<CoverageRow>,
    pub totals: ReportTotals,
    pub closest: Vec<ClosestItem>,
    /// 恒为 None，序列化后就是 `null`；构建函数拒绝任何非空值。
    pub conclusion: Option<serde_json::Value>,
    pub not_searched: Vec<NotSearched>,
    pub gaps: Vec<String>,
}

pub fn search_error(message: impl Into<String>) -> AppError {
    AppError::invalid_request(message)
}
