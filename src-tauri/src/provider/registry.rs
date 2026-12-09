//! 厂商注册表：内置默认（base URL / 模型）+ 用户可覆盖（存 settings 表）。

use crate::error::AppError;
use crate::net;
use crate::provider::anthropic::AnthropicProvider;
use crate::provider::openai::OpenAiCompatProvider;
use crate::provider::types::{
    provider_not_found, ModelInfo, ModelOverride, Provider, ProviderInfo, ProviderKind,
    ProviderModelList, ProviderSpec,
};
use crate::secret;
use crate::vault::Vault;

pub static SPECS: &[ProviderSpec] = &[
    ProviderSpec {
        id: "deepseek",
        name: "DeepSeek",
        kind: ProviderKind::OpenAiCompatible,
        base_url: "https://api.deepseek.com/v1",
        requires_key: true,
        models: &[
            ("deepseek-chat", "DeepSeek Chat"),
            ("deepseek-reasoner", "DeepSeek Reasoner"),
        ],
    },
    ProviderSpec {
        id: "kimi",
        name: "Kimi（月之暗面）",
        kind: ProviderKind::OpenAiCompatible,
        base_url: "https://api.moonshot.cn/v1",
        requires_key: true,
        models: &[
            ("kimi-k2-turbo-preview", "Kimi K2 Turbo"),
            ("moonshot-v1-8k", "Moonshot v1 8K"),
            ("moonshot-v1-32k", "Moonshot v1 32K"),
            ("moonshot-v1-128k", "Moonshot v1 128K"),
        ],
    },
    ProviderSpec {
        id: "qwen",
        name: "千问（DashScope 兼容）",
        kind: ProviderKind::OpenAiCompatible,
        base_url: "https://dashscope.aliyuncs.com/compatible-mode/v1",
        requires_key: true,
        models: &[
            ("qwen-plus", "Qwen Plus"),
            ("qwen-max", "Qwen Max"),
            ("qwen-turbo", "Qwen Turbo"),
            ("qwen-long", "Qwen Long"),
        ],
    },
    ProviderSpec {
        id: "doubao",
        name: "豆包（火山方舟）",
        kind: ProviderKind::OpenAiCompatible,
        base_url: "https://ark.cn-beijing.volces.com/api/v3",
        requires_key: true,
        // 方舟用「推理接入点 ID」当 model，没有固定模型名，必须手动填。
        models: &[],
    },
    ProviderSpec {
        id: "grok",
        name: "Grok（xAI）",
        kind: ProviderKind::OpenAiCompatible,
        base_url: "https://api.x.ai/v1",
        requires_key: true,
        models: &[("grok-3", "Grok 3"), ("grok-3-mini", "Grok 3 mini")],
    },
    ProviderSpec {
        id: "openai",
        name: "OpenAI",
        kind: ProviderKind::OpenAiCompatible,
        base_url: "https://api.openai.com/v1",
        requires_key: true,
        models: &[
            ("gpt-4o", "GPT-4o"),
            ("gpt-4o-mini", "GPT-4o mini"),
            ("o3-mini", "o3-mini"),
        ],
    },
    ProviderSpec {
        id: "ollama",
        name: "本地 Ollama",
        kind: ProviderKind::OpenAiCompatible,
        base_url: "http://127.0.0.1:11434/v1",
        requires_key: false,
        // 模型取决于本机 `ollama pull` 了什么，留空让用户手动填。
        models: &[],
    },
    ProviderSpec {
        id: "anthropic",
        name: "Claude（Anthropic）",
        kind: ProviderKind::Anthropic,
        base_url: "https://api.anthropic.com",
        requires_key: true,
        models: &[
            ("claude-sonnet-4-5", "Claude Sonnet 4.5"),
            ("claude-opus-4-1", "Claude Opus 4.1"),
            ("claude-haiku-4-5", "Claude Haiku 4.5"),
        ],
    },
];

pub fn spec(id: &str) -> Option<&'static ProviderSpec> {
    SPECS.iter().find(|spec| spec.id == id)
}

fn base_url_key(provider_id: &str) -> String {
    format!("provider.{provider_id}.baseUrl")
}

/// 已定（2026-12-09 评审）：B2 已合入 settings 表（app 级配置，严禁放密钥），
/// provider 的 baseUrl / 模型覆盖 diff 存这里。
fn models_key(provider_id: &str) -> String {
    format!("provider.{provider_id}.models")
}

pub fn resolve_base_url(spec: &ProviderSpec, vault: &Vault) -> Result<String, AppError> {
    match vault.get_setting(&base_url_key(spec.id))? {
        Some(raw) => net::normalize_base_url(&raw).map_err(|error| {
            error.with_hint(format!(
                "{} 的自定义 base URL 不合法，可在设置页恢复默认",
                spec.name
            ))
        }),
        None => Ok(spec.base_url.to_string()),
    }
}

/// 读取存量覆盖（B3 `ModelOverride[]`，只存「用户改过的项」= diff）。
fn read_overrides(spec: &ProviderSpec, vault: &Vault) -> Result<Vec<ModelOverride>, AppError> {
    match vault.get_setting(&models_key(spec.id))? {
        Some(raw) => {
            let overrides: Vec<ModelOverride> = serde_json::from_str(&raw).map_err(|error| {
                AppError::config(format!("{} 的模型覆盖数据已损坏", spec.name))
                    .with_hint("到设置页点「恢复默认」")
                    .with_detail(error.to_string())
            })?;
            Ok(overrides
                .into_iter()
                .filter(|item| !item.id.trim().is_empty())
                .collect())
        }
        None => Ok(Vec::new()),
    }
}

/// B3 增量语义：内置只读 + overrides(diff) 合并。
///
/// - 内置项只能 `enabled=false` 隐藏，不能删除（厂商上新模型后用户仍能看到）；
/// - 同名 override 可改显示名；
/// - builtin 里没有的 override 视为用户手动添加的模型。
fn merge_models(builtin: &[ModelInfo], overrides: &[ModelOverride]) -> Vec<ModelInfo> {
    let mut merged: Vec<ModelInfo> = builtin.to_vec();
    for item in overrides {
        if let Some(index) = merged.iter().position(|model| model.id == item.id) {
            if item.enabled {
                if !item.name.trim().is_empty() {
                    merged[index].name = item.name.clone();
                }
                merged[index].default = false;
            } else {
                merged.remove(index);
            }
        } else if item.enabled && !item.name.trim().is_empty() {
            merged.push(ModelInfo {
                id: item.id.clone(),
                name: item.name.clone(),
                context_window: None,
                capabilities: Vec::new(),
                default: false,
            });
        }
    }
    merged
}

pub fn resolve_models(spec: &ProviderSpec, vault: &Vault) -> Result<Vec<ModelInfo>, AppError> {
    let builtin = spec.default_models();
    let overrides = read_overrides(spec, vault)?;
    Ok(merge_models(&builtin, &overrides))
}

pub fn provider_for(provider_id: &str, vault: &Vault) -> Result<Box<dyn Provider>, AppError> {
    let spec = spec(provider_id).ok_or_else(|| provider_not_found(provider_id))?;
    let base_url = resolve_base_url(spec, vault)?;
    Ok(match spec.kind {
        ProviderKind::OpenAiCompatible => {
            Box::new(OpenAiCompatProvider::new(spec, base_url)) as Box<dyn Provider>
        }
        ProviderKind::Anthropic => Box::new(AnthropicProvider::new(spec, base_url)) as Box<dyn Provider>,
    })
}

pub fn provider_infos(vault: &Vault) -> Result<Vec<ProviderInfo>, AppError> {
    let mut infos = Vec::with_capacity(SPECS.len());
    for spec in SPECS {
        let base_url = resolve_base_url(spec, vault)?;
        let models = resolve_models(spec, vault)?;
        let custom_models = vault.get_setting(&models_key(spec.id))?.is_some();
        let key_configured = if spec.requires_key {
            match secret::exists(spec.id) {
                Ok(exists) => exists,
                Err(error) => {
                    log::warn!("读取 {} 的 key 状态失败：{}", spec.id, error);
                    false
                }
            }
        } else {
            true
        };
        infos.push(ProviderInfo {
            id: spec.id.to_string(),
            name: spec.name.to_string(),
            kind: spec.kind,
            requires_key: spec.requires_key,
            base_url: base_url.clone(),
            default_base_url: spec.base_url.to_string(),
            models,
            key_configured,
            custom_base_url: base_url != spec.base_url,
            custom_models,
        });
    }
    Ok(infos)
}

/// B3 `listModels()`：内置默认（只读）+ 用户覆盖（diff）+ 当前选中。
///
/// 前端列表 = builtin 与 overrides 合并结果；overrides 只包含用户改过的项。
pub fn model_list(provider_id: &str, vault: &Vault) -> Result<ProviderModelList, AppError> {
    let spec = spec(provider_id).ok_or_else(|| provider_not_found(provider_id))?;
    let builtin = spec.default_models();
    let overrides = read_overrides(spec, vault)?;
    let merged = merge_models(&builtin, &overrides);
    let selected = merged.first().map(|model| model.id.clone());
    Ok(ProviderModelList {
        provider: spec.id.to_string(),
        builtin,
        overrides,
        selected,
    })
}

pub fn set_base_url_override(
    vault: &Vault,
    provider_id: &str,
    base_url: Option<String>,
) -> Result<(), AppError> {
    let spec = spec(provider_id).ok_or_else(|| provider_not_found(provider_id))?;
    match base_url {
        Some(raw) => {
            let normalized = net::normalize_base_url(&raw)?;
            log::info!("覆盖 {} 的 base URL（保存到 settings）", spec.id);
            vault.set_setting(&base_url_key(spec.id), &normalized)
        }
        None => {
            log::info!("恢复 {} 的默认 base URL", spec.id);
            vault.delete_setting(&base_url_key(spec.id))
        }
    }
}

/// 保存模型清单（B3 增量语义）：前端给的是「合并后的期望清单」，
/// 这里与 builtin 对比，**只把差异写成 overrides diff**：
/// - 输入里缺失的内置项 → `enabled=false`（隐藏，不删除）；
/// - 内置项改了显示名 → 写一条改名 override；
/// - builtin 里没有的 id → 新增 override。
pub fn set_models_override(
    vault: &Vault,
    provider_id: &str,
    models: Option<Vec<ModelInfo>>,
) -> Result<(), AppError> {
    let spec = spec(provider_id).ok_or_else(|| provider_not_found(provider_id))?;
    let Some(models) = models else {
        log::info!("恢复 {} 的默认模型清单", spec.id);
        return vault.delete_setting(&models_key(spec.id));
    };

    let mut cleaned: Vec<ModelInfo> = Vec::new();
    for model in models {
        let id = model.id.trim().to_string();
        if id.is_empty() {
            continue;
        }
        if id.len() > 200 {
            return Err(AppError::invalid_request("模型 id 过长（上限 200 字符）"));
        }
        if cleaned.iter().any(|existing| existing.id == id) {
            continue;
        }
        cleaned.push(ModelInfo {
            id: id.clone(),
            name: if model.name.trim().is_empty() {
                id
            } else {
                model.name.trim().to_string()
            },
            context_window: model.context_window,
            capabilities: model.capabilities,
            default: model.default,
        });
    }
    if cleaned.is_empty() {
        return Err(AppError::invalid_request("模型清单不能为空")
            .with_hint("如要使用内置默认清单，请点「恢复默认」"));
    }

    let builtin = spec.default_models();
    let mut overrides: Vec<ModelOverride> = Vec::new();
    // 1) 被隐藏的内置项
    for base in &builtin {
        if !cleaned.iter().any(|model| model.id == base.id) {
            overrides.push(ModelOverride {
                id: base.id.clone(),
                name: base.name.clone(),
                enabled: false,
                source: "manual".to_string(),
            });
        }
    }
    // 2) 改名 / 新增
    for model in &cleaned {
        match builtin.iter().find(|base| base.id == model.id) {
            Some(base) => {
                if model.name != base.name {
                    overrides.push(ModelOverride {
                        id: model.id.clone(),
                        name: model.name.clone(),
                        enabled: true,
                        source: "manual".to_string(),
                    });
                }
            }
            None => overrides.push(ModelOverride {
                id: model.id.clone(),
                name: model.name.clone(),
                enabled: true,
                source: "manual".to_string(),
            }),
        }
    }

    if overrides.len() > 200 {
        return Err(AppError::invalid_request("模型数量过多（上限 200）"));
    }
    if overrides.is_empty() {
        // 与 builtin 完全一致 → 不存 diff
        log::info!("{} 的模型清单与内置一致，清除覆盖", spec.id);
        return vault.delete_setting(&models_key(spec.id));
    }
    let json = serde_json::to_string(&overrides).map_err(|error| {
        AppError::internal("序列化模型覆盖失败").with_detail(error.to_string())
    })?;
    log::info!(
        "保存 {} 的模型覆盖 diff（{} 项：隐藏 {} / 改名或新增 {}）",
        spec.id,
        overrides.len(),
        overrides.iter().filter(|item| !item.enabled).count(),
        overrides.iter().filter(|item| item.enabled).count()
    );
    vault.set_setting(&models_key(spec.id), &json)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vault::Vault;

    fn open_vault() -> (tempfile::TempDir, Vault) {
        let dir = tempfile::tempdir().expect("临时目录");
        let path = dir.path().join("starchart.db");
        let vault = Vault::open(&path).expect("打开数据库");
        (dir, vault)
    }

    #[test]
    fn model_overrides_are_incremental_diff() {
        let (_dir, vault) = open_vault();
        let deepseek = spec("deepseek").expect("deepseek 注册表");
        assert_eq!(resolve_models(deepseek, &vault).unwrap().len(), 2);

        // 隐藏内置的一条：只写一条 enabled=false 的 diff，不写整表
        let mut models = resolve_models(deepseek, &vault).unwrap();
        models.remove(1);
        set_models_override(&vault, "deepseek", Some(models)).unwrap();
        let stored = vault
            .get_setting(&models_key("deepseek"))
            .unwrap()
            .expect("应有 diff");
        let parsed: Vec<ModelOverride> = serde_json::from_str(&stored).unwrap();
        assert_eq!(parsed.len(), 1, "diff 只应存被改过的项");
        assert!(!parsed[0].enabled);
        assert_eq!(resolve_models(deepseek, &vault).unwrap().len(), 1);

        // 厂商上新模型：builtin 仍然完整（不因覆盖而丢失）
        let list = model_list("deepseek", &vault).unwrap();
        assert_eq!(list.builtin.len(), 2);
        assert_eq!(list.overrides.len(), 1);

        // 改名 + 手动新增
        let mut models = resolve_models(deepseek, &vault).unwrap();
        models[0].name = "改名后的 chat".to_string();
        models.push(ModelInfo::new("deepseek-v9", "未来模型"));
        set_models_override(&vault, "deepseek", Some(models)).unwrap();
        let merged = resolve_models(deepseek, &vault).unwrap();
        assert_eq!(merged.len(), 2);
        assert_eq!(
            merged.iter().find(|model| model.id == "deepseek-chat").unwrap().name,
            "改名后的 chat"
        );
        assert!(merged
            .iter()
            .any(|model| model.id == "deepseek-v9" && model.name == "未来模型"));

        // 恢复默认
        set_models_override(&vault, "deepseek", None).unwrap();
        assert!(vault.get_setting(&models_key("deepseek")).unwrap().is_none());
        assert_eq!(resolve_models(deepseek, &vault).unwrap().len(), 2);
    }

    #[test]
    fn identical_model_list_clears_override() {
        let (_dir, vault) = open_vault();
        let models = spec("deepseek").unwrap().default_models();
        set_models_override(&vault, "deepseek", Some(models)).unwrap();
        assert!(
            vault.get_setting(&models_key("deepseek")).unwrap().is_none(),
            "与内置一致时不写 diff"
        );
    }

    #[test]
    fn disabled_builtin_is_hidden_but_still_in_builtin() {
        let (_dir, vault) = open_vault();
        // 把两条内置都隐藏（模拟用户只想手填模型）
        set_models_override(&vault, "deepseek", Some(vec![ModelInfo::new("my-model", "手填模型")]))
            .unwrap();
        let merged = resolve_models(spec("deepseek").unwrap(), &vault).unwrap();
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].id, "my-model");
        // builtin 仍是完整内置清单（只读、可恢复）
        let list = model_list("deepseek", &vault).unwrap();
        assert_eq!(list.builtin.len(), 2);
        assert_eq!(list.overrides.iter().filter(|item| !item.enabled).count(), 2);
    }
}