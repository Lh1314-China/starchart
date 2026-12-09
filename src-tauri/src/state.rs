//! 应用运行状态：HTTP 客户端、数据库、取消令牌表。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use tauri::Manager;
use tokio_util::sync::CancellationToken;

use crate::error::AppError;
use crate::provider::registry;
use crate::provider::types::{Provider, ProviderSpec};
use crate::secret;
use crate::vault::Vault;

pub struct AppPaths {
    pub data_dir: PathBuf,
    pub db_path: PathBuf,
    pub log_dir: PathBuf,
}

pub struct AppState {
    pub client: reqwest::Client,
    pub vault: Arc<Vault>,
    pub paths: AppPaths,
    pub search: crate::search::SearchService,
    cancels: Mutex<HashMap<String, CancellationToken>>,
}

impl AppState {
    pub fn new(client: reqwest::Client, vault: Arc<Vault>, paths: AppPaths) -> Result<Self, AppError> {
        let search = crate::search::SearchService::new(client.clone());
        Ok(Self {
            client,
            vault,
            paths,
            search,
            cancels: Mutex::new(HashMap::new()),
        })
    }

    /// 检索配置：NCBI tool/email 与（可选）OpenAlex key。
    pub fn search_options(&self, selected: Vec<crate::search::types::SourceId>, limit: usize) -> crate::search::types::SearchOptions {
        let tool = self
            .vault
            .get_setting("search.pubmedTool")
            .ok()
            .flatten()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| "starchart".to_string());
        let email = self
            .vault
            .get_setting("search.contactEmail")
            .ok()
            .flatten()
            .unwrap_or_default();
        let openalex_key = crate::secret::get("openalex").ok().flatten();
        let semanticscholar_key = crate::secret::get("semanticscholar").ok().flatten();
        // 接入层扩展源有 2–3s 级限速，给它们更宽的总预算；B1 默认仍是 25s。
        let has_extended = selected.iter().any(|source| {
            matches!(
                source,
                crate::search::types::SourceId::Crossref
                    | crate::search::types::SourceId::Arxiv
                    | crate::search::types::SourceId::Semanticscholar
                    | crate::search::types::SourceId::Dblp
            )
        });
        crate::search::types::SearchOptions {
            per_source_timeout: std::time::Duration::from_millis(15_000),
            total_budget: std::time::Duration::from_millis(if has_extended { 45_000 } else { 25_000 }),
            max_retries: 2,
            limit_per_source: limit.clamp(1, 50),
            tool,
            email,
            openalex_key,
            semanticscholar_key,
            selected_sources: selected,
        }
    }

    pub fn exports_dir(&self) -> Result<PathBuf, AppError> {
        let dir = self.paths.data_dir.join("exports");
        std::fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    pub fn provider(&self, provider_id: &str) -> Result<Box<dyn Provider>, AppError> {
        registry::provider_for(provider_id, &self.vault)
    }

    /// 取 key：只有 Rust 层能拿到明文，且只在单次请求内使用。
    pub fn api_key(&self, spec: &ProviderSpec) -> Result<String, AppError> {
        if !spec.requires_key {
            return Ok(String::new());
        }
        match secret::get(spec.id)? {
            Some(key) if !key.trim().is_empty() => Ok(key),
            _ => Err(AppError::no_api_key(spec.name)),
        }
    }

    pub fn begin_request(&self, request_id: &str) -> Result<CancellationToken, AppError> {
        let token = CancellationToken::new();
        let mut map = self
            .cancels
            .lock()
            .map_err(|poisoned| AppError::internal("取消令牌表已污染").with_detail(poisoned.to_string()))?;
        map.insert(request_id.to_string(), token.clone());
        Ok(token)
    }

    pub fn finish_request(&self, request_id: &str) {
        if let Ok(mut map) = self.cancels.lock() {
            map.remove(request_id);
        }
    }

    /// 返回是否命中正在进行的请求。
    pub fn cancel_request(&self, request_id: &str) -> Result<bool, AppError> {
        let map = self
            .cancels
            .lock()
            .map_err(|poisoned| AppError::internal("取消令牌表已污染").with_detail(poisoned.to_string()))?;
        match map.get(request_id) {
            Some(token) => {
                token.cancel();
                Ok(true)
            }
            None => Ok(false),
        }
    }
}

/// 解析数据目录。
///
/// 默认用系统应用数据目录（%APPDATA%\com.starchart.desktop）；
/// 开发/验收时可用环境变量 `STARCHART_DATA_DIR` 指到任意目录（对应规划书「数据目录可设」）。
pub fn resolve_paths(app: &tauri::AppHandle) -> Result<AppPaths, AppError> {
    let data_dir = match std::env::var("STARCHART_DATA_DIR") {
        Ok(value) if !value.trim().is_empty() => PathBuf::from(value.trim()),
        _ => app
            .path()
            .app_data_dir()
            .map_err(|error| AppError::internal("无法确定应用数据目录").with_detail(error.to_string()))?,
    };

    std::fs::create_dir_all(&data_dir)?;
    let log_dir = data_dir.join("logs");
    std::fs::create_dir_all(&log_dir)?;

    Ok(AppPaths {
        db_path: data_dir.join("starchart.db"),
        data_dir,
        log_dir,
    })
}
