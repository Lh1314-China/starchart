//! 接入层 v3：数据源/凭据目录。
//!
//! 这一层只做「元数据 + 凭据 + 启停 + 轻量测试连接」；真正的检索适配器在 `search/`。
//! 凭据一律存 Windows 凭据管理器（`secret` 模块），本文件与日志都不接触明文 key。

use serde::Serialize;

use crate::error::AppError;
use crate::search::types::SourceId;
use crate::secret;
use crate::vault::Vault;

/// 凭据类型（B3 provider.d.ts 的 credential 语义，扩展 import）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialType {
    None,
    ApiKey,
    Proxy,
    Institution,
    Import,
}

impl CredentialType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::ApiKey => "api_key",
            Self::Proxy => "proxy",
            Self::Institution => "institution",
            Self::Import => "import",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IntegrationKind {
    Free,
    Paid,
    Auth,
    Import,
}

pub struct IntegrationDef {
    pub id: &'static str,
    pub name: &'static str,
    pub kind: IntegrationKind,
    pub description: &'static str,
    pub apply_url: Option<&'static str>,
    pub credential: CredentialType,
    /// 凭据在 Windows 凭据管理器里的 id（`secret::set/get/delete`）。
    pub credential_id: Option<&'static str>,
    /// 是否已有检索适配器（免费四源 + 导入通道 = true；付费/授权源先只走「申请 + 存 key」）。
    pub adapter_ready: bool,
    /// 对应检索层 SourceId（只有 adapter_ready 的检索源有）。
    pub source: Option<SourceId>,
    /// 默认是否启用（免费源/导入默认启用，付费源默认关闭，避免误导「已接入」）。
    pub enabled_by_default: bool,
}

pub const INTEGRATIONS: &[IntegrationDef] = &[
    IntegrationDef {
        id: "crossref",
        name: "Crossref",
        kind: IntegrationKind::Free,
        description: "DOI 注册库，覆盖全学科期刊/会议元数据；无 key，礼貌限速 5 req/s。",
        apply_url: Some("https://api.crossref.org/"),
        credential: CredentialType::None,
        credential_id: None,
        adapter_ready: true,
        source: Some(SourceId::Crossref),
        enabled_by_default: true,
    },
    IntegrationDef {
        id: "arxiv",
        name: "arXiv",
        kind: IntegrationKind::Free,
        description: "预印本库（物理/数学/CS/生物等）；无 key，1 req/3s。",
        apply_url: Some("https://info.arxiv.org/help/api/index.html"),
        credential: CredentialType::None,
        credential_id: None,
        adapter_ready: true,
        source: Some(SourceId::Arxiv),
        enabled_by_default: true,
    },
    IntegrationDef {
        id: "semanticscholar",
        name: "Semantic Scholar",
        kind: IntegrationKind::Free,
        description: "学术图谱（引用数/撤稿标记/开放获取链接）；无 key 走共享池限流，可选 S2_API_KEY。",
        apply_url: Some("https://www.semanticscholar.org/product/api"),
        credential: CredentialType::ApiKey,
        credential_id: Some("semanticscholar"),
        adapter_ready: true,
        source: Some(SourceId::Semanticscholar),
        enabled_by_default: true,
    },
    IntegrationDef {
        id: "dblp",
        name: "DBLP",
        kind: IntegrationKind::Free,
        description: "计算机领域文献库（会议/期刊目录）；无 key，约 1 req/2s。",
        apply_url: Some("https://dblp.org/faq/How+can+I+download+the+whole+dblp+dataset.html"),
        credential: CredentialType::None,
        credential_id: None,
        adapter_ready: true,
        source: Some(SourceId::Dblp),
        enabled_by_default: true,
    },
    IntegrationDef {
        id: "embase",
        name: "Embase",
        kind: IntegrationKind::Paid,
        description: "生物医学/药学期刊库（爱思唯尔），需机构订阅；先走申请与代理/凭据通道。",
        apply_url: Some("https://www.elsevier.com/products/embase"),
        credential: CredentialType::Proxy,
        credential_id: Some("embase"),
        adapter_ready: false,
        source: None,
        enabled_by_default: false,
    },
    IntegrationDef {
        id: "scopus_wos",
        name: "Scopus / Web of Science",
        kind: IntegrationKind::Paid,
        description: "引文索引库，需机构订阅；支持官方 API key（待接适配器）。",
        apply_url: Some("https://dev.elsevier.com/"),
        credential: CredentialType::ApiKey,
        credential_id: Some("scopus_wos"),
        adapter_ready: false,
        source: None,
        enabled_by_default: false,
    },
    IntegrationDef {
        id: "cnki_wanfang",
        name: "CNKI / 万方 / 维普",
        kind: IntegrationKind::Auth,
        description: "中文文献库，需机构账号或 IP 授权；先登记凭据类型，适配器后续接。",
        apply_url: Some("https://www.cnki.net/"),
        credential: CredentialType::Institution,
        credential_id: Some("cnki_wanfang"),
        adapter_ready: false,
        source: None,
        enabled_by_default: false,
    },
    IntegrationDef {
        id: "cochrane",
        name: "Cochrane Library",
        kind: IntegrationKind::Paid,
        description: "系统综述/循证医学数据库，需订阅；先走申请通道。",
        apply_url: Some("https://www.cochranelibrary.com/"),
        credential: CredentialType::Institution,
        credential_id: Some("cochrane"),
        adapter_ready: false,
        source: None,
        enabled_by_default: false,
    },
    IntegrationDef {
        id: "asco_esmo",
        name: "ASCO / ESMO 会议摘要",
        kind: IntegrationKind::Paid,
        description: "肿瘤学会议摘要库，访问权限随会议订阅；仅登记申请入口。",
        apply_url: Some("https://meetings.asco.org/"),
        credential: CredentialType::Institution,
        credential_id: Some("asco_esmo"),
        adapter_ready: false,
        source: None,
        enabled_by_default: false,
    },
    IntegrationDef {
        id: "adisinsight",
        name: "AdisInsight / Cortellis",
        kind: IntegrationKind::Paid,
        description: "药物管线/交易数据库，需商业订阅；先登记申请入口。",
        apply_url: Some("https://adisinsight.springer.com/"),
        credential: CredentialType::ApiKey,
        credential_id: Some("adisinsight"),
        adapter_ready: false,
        source: None,
        enabled_by_default: false,
    },
    IntegrationDef {
        id: "import_ris",
        name: "导入文献（RIS / BibTeX）",
        kind: IntegrationKind::Import,
        description: "用 biblib 解析本地 RIS/BibTeX 文件写入档案库；DOI 去重，无需联网。入口：档案库 → 资料 → 导入文献。",
        apply_url: None,
        credential: CredentialType::Import,
        credential_id: None,
        adapter_ready: true,
        source: None,
        enabled_by_default: true,
    },
];

pub fn find(id: &str) -> Option<&'static IntegrationDef> {
    INTEGRATIONS.iter().find(|item| item.id == id)
}

/// 启停状态（设置表 key：`integration.<id>.enabled`，值 "1"/"0"）。
pub fn is_enabled(def: &IntegrationDef, vault: &Vault) -> bool {
    match vault.get_setting(&format!("integration.{}.enabled", def.id)) {
        Ok(Some(value)) => value.trim() != "0",
        _ => def.enabled_by_default,
    }
}

pub fn set_enabled(def: &IntegrationDef, vault: &Vault, enabled: bool) -> Result<(), AppError> {
    vault.set_setting(
        &format!("integration.{}.enabled", def.id),
        if enabled { "1" } else { "0" },
    )?;
    log::info!("接入源 {} 启停：{}", def.id, if enabled { "启用" } else { "停用" });
    Ok(())
}

pub fn credential_configured(def: &IntegrationDef) -> bool {
    match def.credential_id {
        Some(id) => secret::exists(id).unwrap_or(false),
        None => true,
    }
}

/// 前端展示用的接入项（不含任何密钥）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IntegrationInfo {
    pub id: String,
    pub name: String,
    pub kind: &'static str,
    pub description: String,
    pub apply_url: Option<String>,
    pub credential: &'static str,
    pub credential_configured: bool,
    pub adapter_ready: bool,
    pub enabled: bool,
    pub status: &'static str,
    pub testable: bool,
}

pub fn list(vault: &Vault) -> Result<Vec<IntegrationInfo>, AppError> {
    let mut infos = Vec::with_capacity(INTEGRATIONS.len());
    for def in INTEGRATIONS {
        let configured = credential_configured(def);
        let status = if !def.adapter_ready {
            if configured {
                "credential_saved"
            } else {
                "apply_only"
            }
        } else if !is_enabled(def, vault) {
            "disabled"
        } else if def.credential == CredentialType::Import {
            "import_ready"
        } else if def.credential != CredentialType::None && !configured {
            "needs_credential"
        } else {
            "ready"
        };
        infos.push(IntegrationInfo {
            id: def.id.to_string(),
            name: def.name.to_string(),
            kind: match def.kind {
                IntegrationKind::Free => "free",
                IntegrationKind::Paid => "paid",
                IntegrationKind::Auth => "auth",
                IntegrationKind::Import => "import",
            },
            description: def.description.to_string(),
            apply_url: def.apply_url.map(str::to_string),
            credential: def.credential.as_str(),
            credential_configured: configured,
            adapter_ready: def.adapter_ready,
            enabled: is_enabled(def, vault),
            status,
            testable: def.adapter_ready,
        });
    }
    Ok(infos)
}

/// 测试连接结果。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IntegrationTestResult {
    pub ok: bool,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_ids_are_unique_and_well_formed() {
        let mut seen = std::collections::HashSet::new();
        for def in INTEGRATIONS {
            assert!(seen.insert(def.id), "接入项 id 重复：{}", def.id);
            assert!(!def.name.trim().is_empty());
            match def.credential {
                CredentialType::None | CredentialType::Import => {
                    assert!(def.credential_id.is_none(), "{} 无凭据却配了 credential_id", def.id)
                }
                _ => assert!(
                    def.credential_id.is_some(),
                    "{} 需要凭据但缺 credential_id",
                    def.id
                ),
            }
            if def.adapter_ready && def.source.is_some() {
                assert_eq!(
                    def.source.unwrap().as_str(),
                    def.id,
                    "检索源 id 应与接入项 id 对齐"
                );
            }
        }
    }

    #[test]
    fn free_extended_sources_are_registered() {
        for id in ["crossref", "arxiv", "semanticscholar", "dblp"] {
            let def = find(id).unwrap_or_else(|| panic!("{id} 必须在目录里"));
            assert!(def.adapter_ready);
            assert!(def.enabled_by_default, "{id} 免费源默认启用");
            assert!(def.source.is_some(), "{id} 必须注册进检索层");
        }
    }

    #[test]
    fn paid_sources_are_apply_only_placeholders() {
        for def in INTEGRATIONS.iter().filter(|item| item.kind == IntegrationKind::Paid) {
            assert!(!def.adapter_ready, "{} 本轮只做申请/凭据通道", def.id);
            assert!(!def.enabled_by_default);
            assert!(def.apply_url.is_some(), "{} 需要给出申请入口", def.id);
        }
    }
}
