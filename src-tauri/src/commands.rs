//! Tauri IPC 命令层：前端能调用的全部能力。
//!
//! 铁律：key 只在这里从凭据管理器取、交给 Rust 适配器，绝不回传前端、绝不进日志。

use std::time::Instant;

use futures_util::StreamExt;
use serde::Serialize;
use tauri::ipc::Channel;
use tauri::State;

use crate::error::AppError;
use crate::integrations;
use crate::provider::registry;
use crate::provider::types::{
    provider_not_found, AppStatus, ChatContext, ChatEvent, ChatRequest, ErrorChunk, FinishReason,
    KeyValidationResult, ModelInfo, ProviderInfo, ProviderModelList, Role, TokenUsage,
};
use crate::search::types::{
    EvidenceReport, HitSidecar, SearchHit, SearchOutcome, SearchQuery, SourceId,
};
use crate::secret;
use crate::state::AppState;
use crate::vault::repo::{
    ArchiveSearch, ArchiveStats, DocumentRow, MessageRow, NoteRow, PlanRow, ProjectRow,
    SessionRow, SourceRow,
};

// ---------------------------------------------------------------------------
// 应用状态 / Provider（A1/A2）
// ---------------------------------------------------------------------------

#[tauri::command]
pub fn get_app_status(state: State<'_, AppState>) -> Result<AppStatus, AppError> {
    let log_path = crate::logging::log_path()
        .cloned()
        .unwrap_or_else(|| state.paths.log_dir.join("starchart.log"));

    Ok(AppStatus {
        version: env!("CARGO_PKG_VERSION").to_string(),
        platform: format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
        data_dir: state.paths.data_dir.display().to_string(),
        db_path: state.vault.path().display().to_string(),
        db_size_bytes: state.vault.file_size(),
        schema_version: state.vault.schema_version()?,
        log_path: log_path.display().to_string(),
    })
}

#[tauri::command]
pub fn list_providers(state: State<'_, AppState>) -> Result<Vec<ProviderInfo>, AppError> {
    registry::provider_infos(&state.vault)
}

/// B3 `listModels()` 对齐版：内置 + 覆盖 + 当前选中。
#[tauri::command]
pub fn list_models(
    state: State<'_, AppState>,
    provider_id: String,
) -> Result<ProviderModelList, AppError> {
    registry::model_list(&provider_id, &state.vault)
}

#[tauri::command]
pub fn set_api_key(
    state: State<'_, AppState>,
    provider_id: String,
    api_key: String,
) -> Result<(), AppError> {
    let spec = registry::spec(&provider_id).ok_or_else(|| provider_not_found(&provider_id))?;
    if !spec.requires_key {
        return Err(AppError::invalid_request(format!(
            "{} 是本地服务，不需要 API key",
            spec.name
        )));
    }
    let trimmed = api_key.trim();
    if trimmed.len() < 8 {
        return Err(AppError::invalid_request("API key 太短（至少 8 个字符）")
            .with_hint("请粘贴厂商控制台里完整的 key"));
    }
    if trimmed.len() > 4096 {
        return Err(AppError::invalid_request("API key 过长（上限 4096 字符）"));
    }

    // 只写凭据管理器；不打印、不落库、不回传。
    secret::set(spec.id, trimmed)?;
    let _ = state;
    log::info!(
        "已保存 {} 的 API key（存储位置：Windows 凭据管理器，日志不含明文）",
        spec.id
    );
    Ok(())
}

#[tauri::command]
pub fn delete_api_key(state: State<'_, AppState>, provider_id: String) -> Result<(), AppError> {
    let spec = registry::spec(&provider_id).ok_or_else(|| provider_not_found(&provider_id))?;
    secret::delete(spec.id)?;
    let _ = state;
    log::info!("已删除 {} 的 API key", spec.id);
    Ok(())
}

#[tauri::command]
pub fn set_provider_base_url(
    state: State<'_, AppState>,
    provider_id: String,
    base_url: Option<String>,
) -> Result<(), AppError> {
    registry::set_base_url_override(&state.vault, &provider_id, base_url)
}

#[tauri::command]
pub fn set_provider_models(
    state: State<'_, AppState>,
    provider_id: String,
    models: Option<Vec<ModelInfo>>,
) -> Result<(), AppError> {
    registry::set_models_override(&state.vault, &provider_id, models)
}

/// B3 `validateKey()` 对齐版。
#[tauri::command]
pub async fn validate_key(
    state: State<'_, AppState>,
    provider_id: String,
    model: Option<String>,
) -> Result<KeyValidationResult, AppError> {
    let started = Instant::now();
    let spec = registry::spec(&provider_id).ok_or_else(|| provider_not_found(&provider_id))?;
    let provider = state.provider(&provider_id)?;
    let key = state.api_key(spec)?;
    let resolved_model = model
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .or_else(|| spec.models.first().map(|(id, _)| (*id).to_string()))
        .unwrap_or_default();

    let ctx = ChatContext::new(state.client.clone(), key, None);
    let models = registry::resolve_models(spec, &state.vault)?;
    let latency_ms = started.elapsed().as_millis() as u64;

    match provider.validate_key(&ctx, &resolved_model).await {
        Ok(()) => {
            log::info!(
                "连接测试成功 provider={} latency={}ms",
                spec.id,
                started.elapsed().as_millis()
            );
            Ok(KeyValidationResult {
                valid: true,
                models,
                provider: spec.id.to_string(),
                latency_ms,
                error: None,
            })
        }
        Err(error) => {
            log::warn!(
                "连接测试失败 provider={} code={:?} reason={:?} error={}",
                spec.id,
                error.code,
                error.reason,
                error
            );
            Ok(KeyValidationResult {
                valid: false,
                models: Vec::new(),
                provider: spec.id.to_string(),
                latency_ms,
                error: Some(error.with_provider(spec.id, Some(resolved_model.as_str()))),
            })
        }
    }
}

#[tauri::command]
pub async fn chat_stream(
    state: State<'_, AppState>,
    req: ChatRequest,
    request_id: String,
    session_id: Option<String>,
    on_event: Channel<ChatEvent>,
) -> Result<(), AppError> {
    req.validate()?;
    if request_id.trim().is_empty() {
        return Err(AppError::invalid_request("requestId 不能为空"));
    }

    let spec = registry::spec(&req.provider_id).ok_or_else(|| provider_not_found(&req.provider_id))?;
    let provider = state.provider(&req.provider_id)?;
    let key = state.api_key(spec)?;
    let cancel = state.begin_request(&request_id)?;
    let ctx = ChatContext::new(state.client.clone(), key, Some(cancel));

    // A3：会话存在则先落用户消息（并自动命名会话）
    let persist_session = match session_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(session) => {
            if state.vault.get_session(session)?.is_none() {
                state.finish_request(&request_id);
                return Err(AppError::invalid_request("会话不存在或已删除"));
            }
            state
                .vault
                .update_session_provider(session, spec.id, req.model.as_str())?;
            if let Some(last_user) = req.messages.iter().rev().find(|message| message.role == Role::User) {
                state
                    .vault
                    .append_message(session, "user", &last_user.content, None, "ok", None, None)?;
                let _ = state.vault.maybe_auto_title(session, &last_user.content);
            }
            Some(session.to_string())
        }
        None => None,
    };

    let mut assistant_text = String::new();
    let mut usage: Option<TokenUsage> = None;
    let mut finish_reason: Option<FinishReason> = None;
    let mut persisted_status = "error";

    let outcome: Result<(), AppError> = async {
        // 连接阶段错误（认证/余额/网络）直接返回给前端，并写日志，不静默。
        let mut stream = match provider.chat(&ctx, &req).await {
            Ok(stream) => stream,
            Err(error) => {
                let error = error.with_provider(spec.id, Some(req.model.as_str()));
                log::warn!(
                    "对话启动失败 provider={} model={} code={:?} reason={:?} http={:?} detail={:?}",
                    spec.id,
                    req.model,
                    error.code,
                    error.reason,
                    error.http_status,
                    error.detail
                );
                return Err(error);
            }
        };

        while let Some(item) = stream.next().await {
            match item {
                Ok(event) => {
                    match &event {
                        ChatEvent::Delta(delta) => assistant_text.push_str(&delta.content),
                        ChatEvent::Done(done) => {
                            usage = done.usage.clone();
                            finish_reason = Some(done.finish_reason);
                        }
                        ChatEvent::Error(_) => {}
                    }
                    on_event.send(event).map_err(|error| {
                        AppError::internal("向前端推送流式数据失败").with_detail(error.to_string())
                    })?;
                }
                Err(error) => {
                    log::warn!(
                        "流式对话失败 provider={} model={} code={:?} reason={:?} http={:?} detail={:?}",
                        spec.id,
                        req.model,
                        error.code,
                        error.reason,
                        error.http_status,
                        error.detail
                    );
                    let _ = on_event.send(ChatEvent::Error(ErrorChunk {
                        error: error.clone(),
                    }));
                    return Err(error);
                }
            }
        }
        persisted_status = match finish_reason {
            Some(FinishReason::Interrupted) => "cancelled",
            _ => "ok",
        };
        Ok(())
    }
    .await;

    // A3：落助手消息（成功 / 取消 / 失败都留痕，含已生成的部分内容）
    if let Some(session) = persist_session.as_deref() {
        let status = if outcome.is_ok() { persisted_status } else { "error" };
        if let Err(error) = state.vault.append_message(
            session,
            "assistant",
            &assistant_text,
            None,
            status,
            usage.as_ref().map(|value| value.prompt_tokens),
            usage.as_ref().map(|value| value.completion_tokens),
        ) {
            log::warn!("消息落库失败 session={} error={}", session, error);
        }
    }

    state.finish_request(&request_id);
    outcome
}

#[tauri::command]
pub fn cancel_chat(state: State<'_, AppState>, request_id: String) -> Result<(), AppError> {
    let hit = state.cancel_request(&request_id)?;
    log::info!("收到停止生成请求 request_id={request_id} 命中={hit}");
    Ok(())
}

#[tauri::command]
pub fn read_log_tail(lines: usize) -> Result<String, AppError> {
    crate::logging::tail(lines.clamp(1, 2000))
}

// ---------------------------------------------------------------------------
// A3 会话
// ---------------------------------------------------------------------------

#[tauri::command]
pub fn list_sessions(
    state: State<'_, AppState>,
    search: Option<String>,
) -> Result<Vec<SessionRow>, AppError> {
    state.vault.list_sessions(search.as_deref().filter(|value| !value.trim().is_empty()))
}

#[tauri::command]
pub fn create_session(
    state: State<'_, AppState>,
    title: Option<String>,
    provider: Option<String>,
    model: Option<String>,
) -> Result<SessionRow, AppError> {
    state.vault.create_session(
        title.as_deref(),
        provider.as_deref(),
        model.as_deref(),
    )
}

#[tauri::command]
pub fn rename_session(
    state: State<'_, AppState>,
    session_id: String,
    title: String,
) -> Result<(), AppError> {
    state.vault.rename_session(&session_id, &title)
}

#[tauri::command]
pub fn delete_session(state: State<'_, AppState>, session_id: String) -> Result<(), AppError> {
    state.vault.delete_session(&session_id)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionDetail {
    pub session: SessionRow,
    pub messages: Vec<MessageRow>,
}

#[tauri::command]
pub fn load_session(
    state: State<'_, AppState>,
    session_id: String,
) -> Result<SessionDetail, AppError> {
    let session = state
        .vault
        .get_session(&session_id)?
        .ok_or_else(|| AppError::invalid_request("会话不存在或已删除"))?;
    let messages = state.vault.list_messages(&session_id)?;
    Ok(SessionDetail { session, messages })
}

// ---------------------------------------------------------------------------
// M2 档案库：项目 / 笔记 / 资料 / 计划 / 文档
// ---------------------------------------------------------------------------

#[tauri::command]
pub fn list_projects(
    state: State<'_, AppState>,
    search: Option<String>,
) -> Result<Vec<ProjectRow>, AppError> {
    state.vault.list_projects(search.as_deref().filter(|value| !value.trim().is_empty()))
}

#[tauri::command]
pub fn create_project(
    state: State<'_, AppState>,
    name: String,
    summary: Option<String>,
) -> Result<ProjectRow, AppError> {
    state
        .vault
        .create_project(&name, summary.as_deref().unwrap_or_default())
}

#[tauri::command]
pub fn update_project(
    state: State<'_, AppState>,
    project_id: String,
    name: Option<String>,
    summary: Option<String>,
    status: Option<String>,
    color: Option<String>,
) -> Result<(), AppError> {
    state.vault.update_project(
        &project_id,
        name.as_deref(),
        summary.as_deref(),
        status.as_deref(),
        color.as_deref(),
    )
}

#[tauri::command]
pub fn delete_project(state: State<'_, AppState>, project_id: String) -> Result<(), AppError> {
    state.vault.delete_project(&project_id)
}

#[tauri::command]
pub fn ensure_default_project(state: State<'_, AppState>) -> Result<String, AppError> {
    state.vault.ensure_default_project()
}

#[tauri::command]
pub fn list_notes(
    state: State<'_, AppState>,
    project_id: Option<String>,
    search: Option<String>,
) -> Result<Vec<NoteRow>, AppError> {
    state.vault.list_notes(
        project_id.as_deref().filter(|value| !value.is_empty()),
        search.as_deref().filter(|value| !value.trim().is_empty()),
    )
}

#[tauri::command]
pub fn create_note(
    state: State<'_, AppState>,
    project_id: String,
    title: String,
    body: String,
    tags: Option<String>,
) -> Result<String, AppError> {
    state
        .vault
        .create_note(&project_id, &title, &body, tags.as_deref().unwrap_or("[]"))
}

#[tauri::command]
pub fn update_note(
    state: State<'_, AppState>,
    note_id: String,
    title: Option<String>,
    body: Option<String>,
    tags: Option<String>,
    pinned: Option<bool>,
) -> Result<(), AppError> {
    state.vault.update_note(
        &note_id,
        title.as_deref(),
        body.as_deref(),
        tags.as_deref(),
        pinned,
    )
}

#[tauri::command]
pub fn delete_note(state: State<'_, AppState>, note_id: String) -> Result<(), AppError> {
    state.vault.delete_note(&note_id)
}

#[tauri::command]
pub fn list_sources(
    state: State<'_, AppState>,
    project_id: Option<String>,
    search: Option<String>,
) -> Result<Vec<SourceRow>, AppError> {
    state.vault.list_sources(
        project_id.as_deref().filter(|value| !value.is_empty()),
        search.as_deref().filter(|value| !value.trim().is_empty()),
    )
}

#[tauri::command]
pub fn delete_source(state: State<'_, AppState>, source_id: String) -> Result<(), AppError> {
    state.vault.delete_source(&source_id)
}

#[tauri::command]
pub fn list_plans(
    state: State<'_, AppState>,
    project_id: Option<String>,
    status: Option<String>,
) -> Result<Vec<PlanRow>, AppError> {
    state.vault.list_plans(
        project_id.as_deref().filter(|value| !value.is_empty()),
        status.as_deref().filter(|value| !value.is_empty()),
    )
}

#[tauri::command]
pub fn create_plan(
    state: State<'_, AppState>,
    project_id: String,
    title: String,
    detail: Option<String>,
    status: Option<String>,
    priority: Option<i64>,
) -> Result<String, AppError> {
    state.vault.create_plan(
        &project_id,
        &title,
        detail.as_deref().unwrap_or_default(),
        status.as_deref().unwrap_or("draft"),
        priority.unwrap_or(3),
    )
}

#[tauri::command]
pub fn update_plan(
    state: State<'_, AppState>,
    plan_id: String,
    title: Option<String>,
    detail: Option<String>,
    status: Option<String>,
    priority: Option<i64>,
) -> Result<(), AppError> {
    state.vault.update_plan(
        &plan_id,
        title.as_deref(),
        detail.as_deref(),
        status.as_deref(),
        priority,
    )
}

#[tauri::command]
pub fn delete_plan(state: State<'_, AppState>, plan_id: String) -> Result<(), AppError> {
    state.vault.delete_plan(&plan_id)
}

#[tauri::command]
pub fn list_documents(
    state: State<'_, AppState>,
    project_id: Option<String>,
) -> Result<Vec<DocumentRow>, AppError> {
    state
        .vault
        .list_documents(project_id.as_deref().filter(|value| !value.is_empty()))
}

#[tauri::command]
pub fn get_document(
    state: State<'_, AppState>,
    document_id: String,
) -> Result<Option<DocumentRow>, AppError> {
    state.vault.get_document(&document_id)
}

#[tauri::command]
pub fn save_document(
    state: State<'_, AppState>,
    project_id: String,
    template_id: String,
    title: String,
    answers_json: String,
    rendered_md: String,
) -> Result<String, AppError> {
    state
        .vault
        .save_document(&project_id, &template_id, &title, &answers_json, &rendered_md)
}

#[tauri::command]
pub fn update_document(
    state: State<'_, AppState>,
    document_id: String,
    title: Option<String>,
    answers_json: Option<String>,
    rendered_md: Option<String>,
) -> Result<(), AppError> {
    state.vault.update_document(
        &document_id,
        title.as_deref(),
        answers_json.as_deref(),
        rendered_md.as_deref(),
    )
}

#[tauri::command]
pub fn delete_document(state: State<'_, AppState>, document_id: String) -> Result<(), AppError> {
    state.vault.delete_document(&document_id)
}

/// 导出文档为 Markdown 文件（写到数据目录 exports/ 下，返回绝对路径）。
#[tauri::command]
pub fn export_document_md(
    state: State<'_, AppState>,
    document_id: String,
) -> Result<String, AppError> {
    let document = state
        .vault
        .get_document(&document_id)?
        .ok_or_else(|| AppError::invalid_request("文档不存在或已删除"))?;
    let dir = state.exports_dir()?;
    let safe_title: String = document
        .title
        .chars()
        .map(|ch| {
            if ch.is_alphanumeric() || matches!(ch, '-' | '_' | ' ') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    let filename = format!(
        "{}-{}.md",
        if safe_title.trim().is_empty() {
            "文档"
        } else {
            safe_title.trim()
        },
        &document.id[..8.min(document.id.len())]
    );
    let path = dir.join(filename);
    std::fs::write(&path, &document.rendered_md)?;
    log::info!("已导出文档 {} -> {}", document.id, path.display());
    Ok(path.display().to_string())
}

#[tauri::command]
pub fn archive_search(
    state: State<'_, AppState>,
    query: String,
) -> Result<ArchiveSearch, AppError> {
    state.vault.archive_search(&query)
}

#[tauri::command]
pub fn archive_stats(state: State<'_, AppState>) -> Result<ArchiveStats, AppError> {
    state.vault.archive_stats()
}

// ---------------------------------------------------------------------------
// M3 检索
// ---------------------------------------------------------------------------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchRunResult {
    pub outcome: SearchOutcome,
    pub report: EvidenceReport,
    pub markdown: String,
}

#[tauri::command]
pub async fn search_run(
    state: State<'_, AppState>,
    query: SearchQuery,
    sources: Option<Vec<String>>,
) -> Result<SearchRunResult, AppError> {
    if query.text.trim().is_empty() {
        return Err(AppError::invalid_request("检索词不能为空"));
    }
    let selected: Vec<SourceId> = sources
        .unwrap_or_default()
        .iter()
        .filter_map(|raw| SourceId::parse(raw))
        .collect();
    let limit = query.limit_per_source.unwrap_or(20).clamp(1, 50);
    let options = state.search_options(selected, limit);
    log::info!(
        "开始检索 query={:?} sources={:?} limit={}",
        query.text,
        options.selected_sources.iter().map(|source| source.as_str()).collect::<Vec<_>>(),
        limit
    );
    let outcome = state.search.search(query, options).await;
    let report = crate::search::build_report(&outcome, &outcome.executed_at)?;
    let markdown = crate::search::render_markdown(&report);
    Ok(SearchRunResult {
        outcome,
        report,
        markdown,
    })
}

/// 把检索结果存入档案库 sources 表（返回新插入条数）。
#[tauri::command]
pub fn save_search_hits(
    state: State<'_, AppState>,
    project_id: String,
    hits: Vec<SearchHit>,
    sidecars: Vec<HitSidecar>,
) -> Result<usize, AppError> {
    if state.vault.get_project(&project_id)?.is_none() {
        return Err(AppError::invalid_request("项目不存在或已删除"));
    }
    state.vault.save_search_hits(&project_id, &hits, &sidecars)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportBibliographyResult {
    pub format: String,
    pub encoding: String,
    pub parsed: usize,
    pub inserted: usize,
    pub duplicates: usize,
    pub skipped: usize,
}

/// 导入文献（RIS / BibTeX）：解析走 biblib（UTF-8 → GBK 编码探测），去重与入库走归档仓储层。
#[tauri::command]
pub fn import_bibliography(
    state: State<'_, AppState>,
    project_id: String,
    bytes: Vec<u8>,
) -> Result<ImportBibliographyResult, AppError> {
    if state.vault.get_project(&project_id)?.is_none() {
        return Err(AppError::invalid_request("项目不存在或已删除"));
    }
    let parsed = crate::biblio::parse_bibliography_bytes(&bytes)?;
    let stats = state.vault.import_sources(&project_id, &parsed.candidates)?;
    Ok(ImportBibliographyResult {
        format: parsed.format.to_string(),
        encoding: parsed.encoding.to_string(),
        parsed: stats.parsed,
        inserted: stats.inserted,
        duplicates: stats.duplicates,
        skipped: stats.skipped + parsed.skipped_no_title,
    })
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchConfig {
    pub tool: String,
    pub email: String,
    pub openalex_configured: bool,
}

#[tauri::command]
pub fn get_search_config(state: State<'_, AppState>) -> Result<SearchConfig, AppError> {
    let tool = state
        .vault
        .get_setting("search.pubmedTool")?
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "starchart".to_string());
    let email = state
        .vault
        .get_setting("search.contactEmail")?
        .unwrap_or_default();
    let openalex_configured = secret::exists("openalex").unwrap_or(false);
    Ok(SearchConfig {
        tool,
        email,
        openalex_configured,
    })
}

#[tauri::command]
pub fn save_search_config(
    state: State<'_, AppState>,
    tool: Option<String>,
    email: Option<String>,
) -> Result<(), AppError> {
    if let Some(tool) = tool {
        state
            .vault
            .set_setting("search.pubmedTool", tool.trim())?;
    }
    if let Some(email) = email {
        state
            .vault
            .set_setting("search.contactEmail", email.trim())?;
    }
    log::info!("已更新检索配置（NCBI tool/email，不含密钥）");
    Ok(())
}

// ---------------------------------------------------------------------------
// 接入层 v3：目录 / 启停 / 凭据 / 测试连接
// ---------------------------------------------------------------------------

#[tauri::command]
pub fn list_integrations(state: State<'_, AppState>) -> Result<Vec<integrations::IntegrationInfo>, AppError> {
    integrations::list(&state.vault)
}

#[tauri::command]
pub fn set_integration_enabled(state: State<'_, AppState>, id: String, enabled: bool) -> Result<(), AppError> {
    let def = integrations::find(&id).ok_or_else(|| AppError::invalid_request(format!("未知接入项：{id}")))?;
    integrations::set_enabled(def, &state.vault, enabled)
}

#[tauri::command]
pub fn save_integration_key(_state: State<'_, AppState>, id: String, api_key: String) -> Result<(), AppError> {
    let def = integrations::find(&id).ok_or_else(|| AppError::invalid_request(format!("未知接入项：{id}")))?;
    let credential_id = def
        .credential_id
        .ok_or_else(|| AppError::invalid_request("该接入项不需要凭据"))?;
    let trimmed = api_key.trim();
    if trimmed.len() < 4 {
        return Err(AppError::invalid_request("凭据太短"));
    }
    secret::set(credential_id, trimmed)?;
    log::info!("已保存接入凭据：{}（Windows 凭据管理器，日志不含明文）", def.id);
    Ok(())
}

#[tauri::command]
pub fn delete_integration_key(_state: State<'_, AppState>, id: String) -> Result<(), AppError> {
    let def = integrations::find(&id).ok_or_else(|| AppError::invalid_request(format!("未知接入项：{id}")))?;
    if let Some(credential_id) = def.credential_id {
        secret::delete(credential_id)?;
        log::info!("已删除接入凭据：{}", def.id);
    }
    Ok(())
}

/// 测试连接：免费源真发一次轻量检索（每源 1 条）；付费/授权源只验证凭据存在。
#[tauri::command]
pub async fn test_integration(
    state: State<'_, AppState>,
    id: String,
) -> Result<integrations::IntegrationTestResult, AppError> {
    let def = integrations::find(&id).ok_or_else(|| AppError::invalid_request(format!("未知接入项：{id}")))?;
    if !def.adapter_ready {
        let configured = integrations::credential_configured(def);
        return Ok(integrations::IntegrationTestResult {
            ok: configured,
            message: if configured {
                "凭据已保存；适配器尚未接入，本轮只能验证凭据存在".to_string()
            } else {
                "尚未保存凭据：先去官网申请，再在下方填入 key/代理".to_string()
            },
            latency_ms: None,
            detail: None,
        });
    }
    let Some(source) = def.source else {
        return Ok(integrations::IntegrationTestResult {
            ok: true,
            message: "导入通道不需要联网测试，去档案库 → 资料 → 导入文献".to_string(),
            latency_ms: None,
            detail: None,
        });
    };

    let started = std::time::Instant::now();
    let query = crate::search::types::SearchQuery {
        text: "machine learning".to_string(),
        expanded: Vec::new(),
        date_from: None,
        date_to: None,
        limit_per_source: Some(1),
    };
    let options = state.search_options(vec![source], 1);
    let outcome = state.search.search(query, options).await;
    let latency_ms = started.elapsed().as_millis() as u64;
    match outcome.coverage.first() {
        Some(status) if matches!(status.state, crate::search::types::SourceState::Ok | crate::search::types::SourceState::Empty | crate::search::types::SourceState::Partial) => {
            Ok(integrations::IntegrationTestResult {
                ok: true,
                message: format!("连接正常（{}，返回 {} 条）", status.source.label(), status.returned),
                latency_ms: Some(latency_ms),
                detail: status.note.clone(),
            })
        }
        Some(status) => Ok(integrations::IntegrationTestResult {
            ok: false,
            message: format!("连接失败：{}（{}）", status.source.label(), crate::search::types::SourceState::label(status.state)),
            latency_ms: Some(latency_ms),
            detail: status.note.clone(),
        }),
        None => Ok(integrations::IntegrationTestResult {
            ok: false,
            message: "没有拿到该源的返回状态".to_string(),
            latency_ms: Some(latency_ms),
            detail: None,
        }),
    }
}
#[tauri::command]
pub fn save_openalex_key(state: State<'_, AppState>, api_key: String) -> Result<(), AppError> {
    let trimmed = api_key.trim();
    if trimmed.len() < 8 {
        return Err(AppError::invalid_request("OpenAlex key 太短"));
    }
    secret::set("openalex", trimmed)?;
    log::info!("已保存 OpenAlex key（Windows 凭据管理器，日志不含明文）");
    let _ = state;
    Ok(())
}

#[tauri::command]
pub fn delete_openalex_key(state: State<'_, AppState>) -> Result<(), AppError> {
    secret::delete("openalex")?;
    let _ = state;
    log::info!("已删除 OpenAlex key");
    Ok(())
}
