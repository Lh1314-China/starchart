pub mod biblio;
pub mod commands;
pub mod error;
pub mod integrations;
pub mod logging;
pub mod net;
pub mod provider;
pub mod search;
pub mod secret;
pub mod state;
pub mod vault;

use std::sync::Arc;

use tauri::Manager;

pub fn run() {
    // WebView2 用户数据目录：默认在系统目录，开发/沙箱验收可用环境变量指到工作区。
    // 必须在窗口创建之前设置，WebView2 运行时才会读取它。
    if std::env::var_os("WEBVIEW2_USER_DATA_FOLDER").is_none() {
        if let Ok(dir) = std::env::var("STARCHART_WEBVIEW_DIR") {
            if !dir.trim().is_empty() {
                std::env::set_var("WEBVIEW2_USER_DATA_FOLDER", dir.trim());
            }
        }
    }

    tauri::Builder::default()
        .setup(|app| {
            let paths = state::resolve_paths(app.handle())?;
            logging::init(&paths.log_dir)?;
            log::info!(
                "星图启动 version={} data_dir={}",
                env!("CARGO_PKG_VERSION"),
                paths.data_dir.display()
            );

            let vault = Arc::new(vault::Vault::open(&paths.db_path)?);
            log::info!("数据库就绪：{}（schema v{}）", paths.db_path.display(), vault.schema_version()?);

            let client = net::build_client()?;
            app.manage(state::AppState::new(client, vault, paths)?);
            log::info!("启动完成，等待前端连接");
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_app_status,
            commands::list_providers,
            commands::list_models,
            commands::set_api_key,
            commands::delete_api_key,
            commands::set_provider_base_url,
            commands::set_provider_models,
            commands::validate_key,
            commands::chat_stream,
            commands::cancel_chat,
            commands::read_log_tail,
            // A3 会话
            commands::list_sessions,
            commands::create_session,
            commands::rename_session,
            commands::delete_session,
            commands::load_session,
            // M2 档案库
            commands::list_projects,
            commands::create_project,
            commands::update_project,
            commands::delete_project,
            commands::ensure_default_project,
            commands::list_notes,
            commands::create_note,
            commands::update_note,
            commands::delete_note,
            commands::list_sources,
            commands::delete_source,
            commands::list_plans,
            commands::create_plan,
            commands::update_plan,
            commands::delete_plan,
            commands::list_documents,
            commands::get_document,
            commands::save_document,
            commands::update_document,
            commands::delete_document,
            commands::export_document_md,
            commands::archive_search,
            commands::archive_stats,
            // M3 检索
            commands::search_run,
            commands::save_search_hits,
            commands::import_bibliography,
            commands::list_integrations,
            commands::set_integration_enabled,
            commands::save_integration_key,
            commands::delete_integration_key,
            commands::test_integration,
            commands::get_search_config,
            commands::save_search_config,
            commands::save_openalex_key,
            commands::delete_openalex_key,
        ])
        .run(tauri::generate_context!())
        .expect("星图窗口启动失败");
}
