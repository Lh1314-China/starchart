//! 档案库：SQLite（M1 阶段不加密，A4 再上 SQLCipher）。
//!
//! 表结构对齐 B2 `建表.sql`（含五处接口缝的建议处理）：
//! - 时间统一 INTEGER 毫秒（缝 1）
//! - sources.authors 存 JSON 数组（缝 2）
//! - sources.license 独立列（缝 3）
//! - sources.is_retracted 独立列（缝 4）
//! - 新增 documents 表放策划书成品（缝 5）
//! - 另加 settings 表存 app 级配置（缝 6，等 B2 定稿）
//!
//! schema 版本走 SQLite 内建 `PRAGMA user_version`（B2 选择）。

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use rusqlite::{params, Connection};

use crate::error::{db_error, AppError};

const SCHEMA_VERSION: i64 = 2;

/// v1 → v2 迁移（只加表/加列，不删任何已有数据）。
///
/// - sessions：A3 多会话
/// - messages.session_id：消息归属会话（B2 的 messages 表原设计只有 project_id）
/// - search_cache：M3 检索结果缓存（键 = source + 归一化检索式 + 时间窗）
const SCHEMA_V2: &str = r#"
CREATE TABLE IF NOT EXISTS sessions (
    id         TEXT PRIMARY KEY NOT NULL,
    title      TEXT NOT NULL DEFAULT '',
    provider   TEXT,
    model      TEXT,
    project_id TEXT REFERENCES projects(id) ON DELETE SET NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    deleted_at INTEGER
);

CREATE INDEX IF NOT EXISTS ix_sessions_alive ON sessions (deleted_at, updated_at DESC);

CREATE TABLE IF NOT EXISTS search_cache (
    cache_key TEXT PRIMARY KEY NOT NULL,
    source    TEXT NOT NULL,
    query     TEXT NOT NULL,
    payload   TEXT NOT NULL,
    cached_at INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS ix_search_cache_cached ON search_cache (cached_at);
"#;

/// 开发期旧库（M0 占位结构）的清理语句；M1 还没有用户数据，允许直接重建。
const DROP_LEGACY: &str = r#"
DROP TRIGGER IF EXISTS trg_projects_touch;
DROP TRIGGER IF EXISTS trg_notes_touch;
DROP TRIGGER IF EXISTS trg_sources_touch;
DROP TRIGGER IF EXISTS trg_plans_touch;
DROP TRIGGER IF EXISTS trg_messages_touch;
DROP TRIGGER IF EXISTS trg_notes_fts_ai;
DROP TRIGGER IF EXISTS trg_notes_fts_ad;
DROP TRIGGER IF EXISTS trg_notes_fts_au;
DROP TRIGGER IF EXISTS trg_sources_fts_ai;
DROP TRIGGER IF EXISTS trg_sources_fts_ad;
DROP TRIGGER IF EXISTS trg_sources_fts_au;
DROP TABLE IF EXISTS notes_fts;
DROP TABLE IF EXISTS sources_fts;
DROP TABLE IF EXISTS documents;
DROP TABLE IF EXISTS sources;
DROP TABLE IF EXISTS messages;
DROP TABLE IF EXISTS plans;
DROP TABLE IF EXISTS notes;
DROP TABLE IF EXISTS projects;
DROP TABLE IF EXISTS settings;
"#;

/// B2 建表.sql 主表部分 + 五处缝的处理（标了 TODO(design-gap-N) 的地方等砚确认）。
const SCHEMA_MAIN: &str = r#"
CREATE TABLE projects (
    id           TEXT    PRIMARY KEY NOT NULL,
    name         TEXT    NOT NULL,
    summary      TEXT    NOT NULL DEFAULT '',
    status       TEXT    NOT NULL DEFAULT 'active'
                 CHECK (status IN ('active', 'paused', 'archived')),
    color        TEXT,
    tags         TEXT    NOT NULL DEFAULT '[]',
    settings     TEXT    NOT NULL DEFAULT '{}',  -- 严禁放密钥
    sort_order   INTEGER NOT NULL DEFAULT 0,
    created_at   INTEGER NOT NULL DEFAULT (CAST((julianday('now') - 2440587.5) * 86400000 AS INTEGER)),
    updated_at   INTEGER NOT NULL DEFAULT (CAST((julianday('now') - 2440587.5) * 86400000 AS INTEGER)),
    deleted_at   INTEGER,
    CHECK (name <> ''),
    CHECK (json_valid(tags)),
    CHECK (json_valid(settings))
);

CREATE TABLE notes (
    id           TEXT    PRIMARY KEY NOT NULL,
    project_id   TEXT    NOT NULL
                 REFERENCES projects (id) ON DELETE CASCADE ON UPDATE CASCADE,
    title        TEXT    NOT NULL DEFAULT '',
    body         TEXT    NOT NULL DEFAULT '',
    body_format  TEXT    NOT NULL DEFAULT 'markdown'
                 CHECK (body_format IN ('markdown', 'plain')),
    note_type    TEXT    NOT NULL DEFAULT 'note'
                 CHECK (note_type IN ('note', 'insight', 'hypothesis', 'question', 'experiment')),
    tags         TEXT    NOT NULL DEFAULT '[]',
    pinned       INTEGER NOT NULL DEFAULT 0 CHECK (pinned IN (0, 1)),
    created_at   INTEGER NOT NULL DEFAULT (CAST((julianday('now') - 2440587.5) * 86400000 AS INTEGER)),
    updated_at   INTEGER NOT NULL DEFAULT (CAST((julianday('now') - 2440587.5) * 86400000 AS INTEGER)),
    deleted_at   INTEGER,
    CHECK (json_valid(tags))
);

CREATE TABLE sources (
    id           TEXT    PRIMARY KEY NOT NULL,
    project_id   TEXT    NOT NULL
                 REFERENCES projects (id) ON DELETE CASCADE ON UPDATE CASCADE,
    title        TEXT    NOT NULL,
    authors      TEXT    NOT NULL DEFAULT '[]',  -- JSON 数组 [{family,given,orcid}]
    journal      TEXT,
    year         INTEGER CHECK (year IS NULL OR (year BETWEEN 1800 AND 2200)),
    doi          TEXT,
    pmid         TEXT,
    pmcid        TEXT,
    url          TEXT,
    source_type  TEXT    NOT NULL DEFAULT 'paper'
                 CHECK (source_type IN ('paper', 'preprint', 'trial', 'review', 'web', 'pdf', 'dataset')),
    abstract     TEXT    NOT NULL DEFAULT '',
    raw_meta     TEXT    NOT NULL DEFAULT '{}',
    -- TODO(design-gap-3)：许可决定 UI 是否给全文入口，独立列，不埋 raw_meta
    license      TEXT,
    -- TODO(design-gap-4)：撤回标记，true 时 UI 必须标红
    is_retracted INTEGER NOT NULL DEFAULT 0 CHECK (is_retracted IN (0, 1)),
    fetched_at   INTEGER,  -- 抓取时刻（ms）
    created_at   INTEGER NOT NULL DEFAULT (CAST((julianday('now') - 2440587.5) * 86400000 AS INTEGER)),
    updated_at   INTEGER NOT NULL DEFAULT (CAST((julianday('now') - 2440587.5) * 86400000 AS INTEGER)),
    deleted_at   INTEGER,
    CHECK (json_valid(authors)),
    CHECK (json_valid(raw_meta)),
    CHECK (doi IS NULL OR doi = lower(doi))
);

CREATE TABLE plans (
    id           TEXT    PRIMARY KEY NOT NULL,
    project_id   TEXT    NOT NULL
                 REFERENCES projects (id) ON DELETE CASCADE ON UPDATE CASCADE,
    title        TEXT    NOT NULL,
    detail       TEXT    NOT NULL DEFAULT '',
    status       TEXT    NOT NULL DEFAULT 'draft'
                 CHECK (status IN ('draft', 'active', 'blocked', 'done', 'abandoned')),
    priority     INTEGER NOT NULL DEFAULT 3 CHECK (priority BETWEEN 1 AND 5),
    due_at       INTEGER,
    started_at   INTEGER,
    finished_at  INTEGER,
    sort_order   INTEGER NOT NULL DEFAULT 0,
    created_at   INTEGER NOT NULL DEFAULT (CAST((julianday('now') - 2440587.5) * 86400000 AS INTEGER)),
    updated_at   INTEGER NOT NULL DEFAULT (CAST((julianday('now') - 2440587.5) * 86400000 AS INTEGER)),
    deleted_at   INTEGER,
    CHECK (title <> '')
);

CREATE TABLE messages (
    id            TEXT    PRIMARY KEY NOT NULL,
    project_id    TEXT    NOT NULL
                  REFERENCES projects (id) ON DELETE CASCADE ON UPDATE CASCADE,
    parent_id     TEXT    REFERENCES messages (id) ON DELETE SET NULL ON UPDATE CASCADE,
    role          TEXT    NOT NULL CHECK (role IN ('system', 'user', 'assistant', 'tool')),
    content       TEXT    NOT NULL DEFAULT '',
    reasoning     TEXT,
    model         TEXT,                                   -- 'provider:model'
    tool_name     TEXT,
    tool_call_id  TEXT,
    input_tokens  INTEGER CHECK (input_tokens  IS NULL OR input_tokens  >= 0),
    output_tokens INTEGER CHECK (output_tokens IS NULL OR output_tokens >= 0),
    status        TEXT    NOT NULL DEFAULT 'ok'
                  CHECK (status IN ('ok', 'error', 'cancelled', 'streaming')),
    error_code    TEXT,
    meta          TEXT    NOT NULL DEFAULT '{}',
    created_at    INTEGER NOT NULL DEFAULT (CAST((julianday('now') - 2440587.5) * 86400000 AS INTEGER)),
    updated_at    INTEGER NOT NULL DEFAULT (CAST((julianday('now') - 2440587.5) * 86400000 AS INTEGER)),
    deleted_at    INTEGER,
    CHECK (json_valid(meta))
);

-- TODO(design-gap-5)：B2 的 plans 是「待办/排期」，不是长文档；策划书成品单独一张表。
CREATE TABLE documents (
    id            TEXT PRIMARY KEY NOT NULL,
    project_id    TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    template_id   TEXT NOT NULL,
    title         TEXT NOT NULL,
    answers_json  TEXT NOT NULL DEFAULT '{}',
    rendered_md   TEXT NOT NULL DEFAULT '',
    version       INTEGER NOT NULL DEFAULT 1,
    created_at    INTEGER NOT NULL,
    updated_at    INTEGER NOT NULL,
    deleted_at    INTEGER
);

-- TODO(design-gap-6)：app 级配置（provider baseUrl / 模型覆盖 / 窗口状态）。
-- B2 建表.sql 没有这张表；它不存密钥，仅存非敏感配置。
CREATE TABLE settings (
    key        TEXT PRIMARY KEY NOT NULL,
    value_json TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE INDEX ix_projects_alive    ON projects (deleted_at, updated_at DESC);
CREATE INDEX ix_notes_project     ON notes    (project_id, deleted_at, updated_at DESC);
CREATE INDEX ix_notes_type        ON notes    (project_id, note_type, deleted_at);
CREATE INDEX ix_notes_pinned      ON notes    (project_id, pinned)
                                  WHERE pinned = 1 AND deleted_at IS NULL;
CREATE INDEX ix_messages_project  ON messages (project_id, deleted_at, created_at);
CREATE INDEX ix_messages_thread   ON messages (parent_id);
CREATE INDEX ix_messages_model    ON messages (project_id, model, created_at);
CREATE INDEX ix_sources_project   ON sources  (project_id, deleted_at, created_at DESC);
CREATE INDEX ix_sources_year      ON sources  (project_id, year DESC);
CREATE INDEX ix_sources_pmid      ON sources  (pmid) WHERE pmid IS NOT NULL;
CREATE INDEX ix_plans_project     ON plans    (project_id, deleted_at, status, priority);
CREATE INDEX ix_plans_due         ON plans    (project_id, due_at)
                                  WHERE due_at IS NOT NULL AND deleted_at IS NULL;
CREATE INDEX ix_documents_project ON documents (project_id, deleted_at, updated_at DESC);

CREATE UNIQUE INDEX ux_sources_doi ON sources (project_id, doi)
    WHERE doi IS NOT NULL AND doi <> '' AND deleted_at IS NULL;

CREATE INDEX ix_purge_projects ON projects (deleted_at) WHERE deleted_at IS NOT NULL;
CREATE INDEX ix_purge_notes    ON notes    (deleted_at) WHERE deleted_at IS NOT NULL;
CREATE INDEX ix_purge_sources  ON sources  (deleted_at) WHERE deleted_at IS NOT NULL;
CREATE INDEX ix_purge_plans    ON plans    (deleted_at) WHERE deleted_at IS NOT NULL;
CREATE INDEX ix_purge_messages ON messages (deleted_at) WHERE deleted_at IS NOT NULL;

CREATE TRIGGER trg_projects_touch AFTER UPDATE ON projects FOR EACH ROW
WHEN NEW.updated_at = OLD.updated_at
BEGIN
    UPDATE projects SET updated_at = CAST((julianday('now') - 2440587.5) * 86400000 AS INTEGER) WHERE id = NEW.id;
END;

CREATE TRIGGER trg_notes_touch AFTER UPDATE ON notes FOR EACH ROW
WHEN NEW.updated_at = OLD.updated_at
BEGIN
    UPDATE notes SET updated_at = CAST((julianday('now') - 2440587.5) * 86400000 AS INTEGER) WHERE id = NEW.id;
END;

CREATE TRIGGER trg_sources_touch AFTER UPDATE ON sources FOR EACH ROW
WHEN NEW.updated_at = OLD.updated_at
BEGIN
    UPDATE sources SET updated_at = CAST((julianday('now') - 2440587.5) * 86400000 AS INTEGER) WHERE id = NEW.id;
END;

CREATE TRIGGER trg_plans_touch AFTER UPDATE ON plans FOR EACH ROW
WHEN NEW.updated_at = OLD.updated_at
BEGIN
    UPDATE plans SET updated_at = CAST((julianday('now') - 2440587.5) * 86400000 AS INTEGER) WHERE id = NEW.id;
END;

CREATE TRIGGER trg_messages_touch AFTER UPDATE ON messages FOR EACH ROW
WHEN NEW.updated_at = OLD.updated_at
BEGIN
    UPDATE messages SET updated_at = CAST((julianday('now') - 2440587.5) * 86400000 AS INTEGER) WHERE id = NEW.id;
END;
"#;

/// FTS5 全文索引（需要 SQLite 编译启用 FTS5；不可用则跳过，A4 再处理）。
const SCHEMA_FTS: &str = r#"
CREATE VIRTUAL TABLE notes_fts USING fts5(
    title, body,
    content = 'notes',
    content_rowid = 'rowid',
    tokenize = 'trigram'
);

CREATE VIRTUAL TABLE sources_fts USING fts5(
    title, abstract,
    content = 'sources',
    content_rowid = 'rowid',
    tokenize = 'trigram'
);

CREATE TRIGGER trg_notes_fts_ai AFTER INSERT ON notes BEGIN
    INSERT INTO notes_fts (rowid, title, body) VALUES (new.rowid, new.title, new.body);
END;
CREATE TRIGGER trg_notes_fts_ad AFTER DELETE ON notes BEGIN
    INSERT INTO notes_fts (notes_fts, rowid, title, body) VALUES ('delete', old.rowid, old.title, old.body);
END;
CREATE TRIGGER trg_notes_fts_au AFTER UPDATE ON notes BEGIN
    INSERT INTO notes_fts (notes_fts, rowid, title, body) VALUES ('delete', old.rowid, old.title, old.body);
    INSERT INTO notes_fts (rowid, title, body) VALUES (new.rowid, new.title, new.body);
END;
CREATE TRIGGER trg_sources_fts_ai AFTER INSERT ON sources BEGIN
    INSERT INTO sources_fts (rowid, title, abstract) VALUES (new.rowid, new.title, new.abstract);
END;
CREATE TRIGGER trg_sources_fts_ad AFTER DELETE ON sources BEGIN
    INSERT INTO sources_fts (sources_fts, rowid, title, abstract) VALUES ('delete', old.rowid, old.title, old.abstract);
END;
CREATE TRIGGER trg_sources_fts_au AFTER UPDATE ON sources BEGIN
    INSERT INTO sources_fts (sources_fts, rowid, title, abstract) VALUES ('delete', old.rowid, old.title, old.abstract);
    INSERT INTO sources_fts (rowid, title, abstract) VALUES (new.rowid, new.title, new.abstract);
END;
"#;

fn column_exists(conn: &Connection, table: &str, column: &str) -> Result<bool, AppError> {
    let mut statement = conn
        .prepare(&format!("PRAGMA table_info({table})"))
        .map_err(|error| db_error("读取表结构", error))?;
    let names = statement
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(|error| db_error("读取列名", error))?;
    for name in names {
        if name.map_err(|error| db_error("读取列名", error))? == column {
            return Ok(true);
        }
    }
    Ok(false)
}

pub mod repo;

pub struct Vault {
    conn: Mutex<Connection>,
    path: PathBuf,
}

impl Vault {
    pub fn open(path: &Path) -> Result<Self, AppError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path).map_err(|error| db_error("打开 SQLite 数据库", error))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;",
        )
        .map_err(|error| db_error("设置 SQLite PRAGMA", error))?;

        let vault = Self {
            conn: Mutex::new(conn),
            path: path.to_path_buf(),
        };
        vault.migrate()?;
        Ok(vault)
    }

    fn migrate(&self) -> Result<(), AppError> {
        let conn = self.lock()?;
        let current: i64 = conn
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .map_err(|error| db_error("读取 schema 版本", error))?;

        if current > SCHEMA_VERSION {
            return Err(AppError::internal(format!(
                "数据库 schema v{current} 比当前程序（v{SCHEMA_VERSION}）更新，请升级星图"
            )));
        }
        if current == SCHEMA_VERSION {
            return Ok(());
        }

        // ---- v0 → v1：全新库或开发期旧库 ----
        if current == 0 {
            // 开发期旧库（M0 占位结构）：检测到就重建。
            // 保护：release 构建绝不静默删库，必须显式同意（STARCHART_ALLOW_DB_RESET=1）。
            let legacy_tables: i64 = conn
                .query_row(
                    "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name IN ('projects', 'settings')",
                    [],
                    |row| row.get(0),
                )
                .map_err(|error| db_error("检查旧表", error))?;
            if legacy_tables > 0 {
                let allow_reset = cfg!(debug_assertions)
                    || std::env::var("STARCHART_ALLOW_DB_RESET").as_deref() == Ok("1");
                if !allow_reset {
                    return Err(AppError::internal(
                        "检测到旧版数据库结构（M0 占位）。请备份后删除 starchart.db 再启动，\
                         或设置 STARCHART_ALLOW_DB_RESET=1 允许重建",
                    ));
                }
                log::warn!("检测到旧版开发库，重建为 B2 结构（M1 尚无用户数据）");
                conn.execute_batch(DROP_LEGACY)
                    .map_err(|error| db_error("清理旧结构", error))?;
            }

            conn.execute_batch(SCHEMA_MAIN)
                .map_err(|error| db_error("创建 B2 主表", error))?;

            // FTS5 可能未编译进 SQLite；不可用就跳过（A4 换 SQLCipher 构建时再启用）。
            let fts5_available: i64 = conn
                .query_row(
                    "SELECT sqlite_compileoption_used('ENABLE_FTS5')",
                    [],
                    |row| row.get(0),
                )
                .unwrap_or(0);
            if fts5_available == 1 {
                conn.execute_batch(SCHEMA_FTS)
                    .map_err(|error| db_error("创建 FTS5 索引", error))?;
            } else {
                log::warn!("当前 SQLite 未启用 FTS5，跳过全文索引（A4 加密库会启用）");
            }

            conn.pragma_update(None, "user_version", 1)
                .map_err(|error| db_error("写入 schema 版本 v1", error))?;
            log::info!("数据库 schema 初始化：v0 -> v1");
        }

        // ---- v1 → v2：只加表/加列，不删任何已有数据 ----
        if current <= 1 {
            if !column_exists(&conn, "messages", "session_id")? {
                conn.execute_batch(
                    "ALTER TABLE messages ADD COLUMN session_id TEXT REFERENCES sessions(id) ON DELETE SET NULL;",
                )
                .map_err(|error| db_error("messages 加 session_id 列", error))?;
            }
            conn.execute_batch(SCHEMA_V2)
                .map_err(|error| db_error("创建 v2 表（sessions / search_cache）", error))?;
            conn.execute_batch(
                "CREATE INDEX IF NOT EXISTS ix_messages_session ON messages (session_id, created_at);",
            )
            .map_err(|error| db_error("创建 messages.session_id 索引", error))?;
            conn.pragma_update(None, "user_version", 2)
                .map_err(|error| db_error("写入 schema 版本 v2", error))?;
            log::info!("数据库 schema 迁移：v1 -> v2（sessions / search_cache / messages.session_id）");
        }

        Ok(())
    }

    fn lock(&self) -> Result<MutexGuard<'_, Connection>, AppError> {
        self.conn.lock().map_err(|poisoned| {
            AppError::internal("数据库连接锁已污染").with_detail(poisoned.to_string())
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn file_size(&self) -> u64 {
        std::fs::metadata(&self.path)
            .map(|meta| meta.len())
            .unwrap_or(0)
    }

    pub fn schema_version(&self) -> Result<i64, AppError> {
        let conn = self.lock()?;
        conn.pragma_query_value(None, "user_version", |row| row.get(0))
            .map_err(|error| db_error("读取 schema 版本", error))
    }

    pub fn get_setting(&self, key: &str) -> Result<Option<String>, AppError> {
        let conn = self.lock()?;
        let mut statement = conn
            .prepare("SELECT value_json FROM settings WHERE key = ?1")
            .map_err(|error| db_error("准备读取设置", error))?;
        let mut rows = statement
            .query([key])
            .map_err(|error| db_error("读取设置", error))?;
        match rows.next().map_err(|error| db_error("读取设置行", error))? {
            Some(row) => {
                let value: String = row.get(0).map_err(|error| db_error("读取设置值", error))?;
                Ok(Some(value))
            }
            None => Ok(None),
        }
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<(), AppError> {
        let now = chrono::Utc::now().timestamp_millis();
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO settings (key, value_json, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json, updated_at = excluded.updated_at",
            params![key, value, now],
        )
        .map_err(|error| db_error("写入设置", error))?;
        Ok(())
    }

    pub fn delete_setting(&self, key: &str) -> Result<(), AppError> {
        let conn = self.lock()?;
        conn.execute("DELETE FROM settings WHERE key = ?1", [key])
            .map_err(|error| db_error("删除设置", error))?;
        Ok(())
    }

    /// 给验收用：返回所有表名，确认 B2 结构落库。
    pub fn table_names(&self) -> Result<Vec<String>, AppError> {
        let conn = self.lock()?;
        let mut statement = conn
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name")
            .map_err(|error| db_error("读取表清单", error))?;
        let names = statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|error| db_error("读取表清单", error))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| db_error("读取表清单", error))?;
        Ok(names)
    }
}

#[cfg(test)]
mod tests {
    use super::Vault;

    #[test]
    fn opens_migrates_and_roundtrips_settings() {
        let dir = tempfile::tempdir().expect("临时目录");
        let path = dir.path().join("starchart.db");
        let vault = Vault::open(&path).expect("打开数据库");
        assert_eq!(vault.schema_version().unwrap(), 2);

        let tables = vault.table_names().unwrap();
        for expected in [
            "projects",
            "notes",
            "sources",
            "plans",
            "messages",
            "documents",
            "settings",
            "sessions",
            "search_cache",
        ] {
            assert!(
                tables.iter().any(|name| name == expected),
                "缺少表 {expected}，实际：{tables:?}"
            );
        }

        vault
            .set_setting("provider.deepseek.baseUrl", "http://127.0.0.1:8787/v1")
            .unwrap();
        assert_eq!(
            vault
                .get_setting("provider.deepseek.baseUrl")
                .unwrap()
                .as_deref(),
            Some("http://127.0.0.1:8787/v1")
        );
        vault.delete_setting("provider.deepseek.baseUrl").unwrap();
        assert!(vault
            .get_setting("provider.deepseek.baseUrl")
            .unwrap()
            .is_none());
        assert!(vault.file_size() > 0);
    }

    #[test]
    fn reopens_existing_database() {
        let dir = tempfile::tempdir().expect("临时目录");
        let path = dir.path().join("starchart.db");
        {
            let vault = Vault::open(&path).expect("首次打开");
            vault.set_setting("k", "v").unwrap();
        }
        let vault = Vault::open(&path).expect("再次打开");
        assert_eq!(vault.schema_version().unwrap(), 2);
        assert_eq!(vault.get_setting("k").unwrap().as_deref(), Some("v"));
    }

    #[test]
    fn sources_has_license_and_retracted_columns() {
        // 五处缝 3/4：sources 必须有独立 license / is_retracted 列
        let dir = tempfile::tempdir().expect("临时目录");
        let path = dir.path().join("starchart.db");
        let vault = Vault::open(&path).expect("打开数据库");
        let conn = vault.lock().expect("锁");
        let mut statement = conn.prepare("PRAGMA table_info(sources)").expect("prepare");
        let columns: Vec<String> = statement
            .query_map([], |row| row.get::<_, String>(1))
            .expect("query")
            .collect::<Result<Vec<_>, _>>()
            .expect("collect");
        drop(statement);
        drop(conn);
        assert!(columns.iter().any(|name| name == "license"), "缺 license 列：{columns:?}");
        assert!(
            columns.iter().any(|name| name == "is_retracted"),
            "缺 is_retracted 列：{columns:?}"
        );
    }

    #[test]
    fn sources_doi_is_unique_per_project() {
        let dir = tempfile::tempdir().expect("临时目录");
        let path = dir.path().join("starchart.db");
        let vault = Vault::open(&path).expect("打开数据库");
        let conn = vault.lock().expect("锁");
        conn.execute("INSERT INTO projects (id, name) VALUES ('p1', 'P')", [])
            .expect("插入 project");
        conn.execute(
            "INSERT INTO sources (id, project_id, title, doi) VALUES ('s1', 'p1', 'A', '10.1000/x')",
            [],
        )
        .expect("插入第一条");
        let second = conn.execute(
            "INSERT INTO sources (id, project_id, title, doi) VALUES ('s2', 'p1', 'B', '10.1000/x')",
            [],
        );
        assert!(second.is_err(), "同 project 下重复 doi 应被唯一索引拒绝");
    }

    #[test]
    fn documents_roundtrip() {
        let dir = tempfile::tempdir().expect("临时目录");
        let path = dir.path().join("starchart.db");
        let vault = Vault::open(&path).expect("打开数据库");
        let conn = vault.lock().expect("锁");
        conn.execute("INSERT INTO projects (id, name) VALUES ('p1', 'P')", [])
            .expect("插入 project");
        conn.execute(
            "INSERT INTO documents (id, project_id, template_id, title, answers_json, rendered_md, created_at, updated_at)
             VALUES ('d1', 'p1', 'research_proposal', '提案草稿', '{\"title\":\"T\"}', '# 提案', 1, 1)",
            [],
        )
        .expect("插入 document");
        let (title, md): (String, String) = conn
            .query_row(
                "SELECT title, rendered_md FROM documents WHERE id = 'd1'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("查询 document");
        assert_eq!(title, "提案草稿");
        assert_eq!(md, "# 提案");
    }

    #[test]
    fn fts_syncs_when_available() {
        let dir = tempfile::tempdir().expect("临时目录");
        let path = dir.path().join("starchart.db");
        let vault = Vault::open(&path).expect("打开数据库");
        let conn = vault.lock().expect("锁");
        let fts5: i64 = conn
            .query_row("SELECT sqlite_compileoption_used('ENABLE_FTS5')", [], |row| {
                row.get(0)
            })
            .unwrap_or(0);
        if fts5 != 1 {
            eprintln!("SQLite 未启用 FTS5，跳过同步测试");
            return;
        }
        conn.execute("INSERT INTO projects (id, name) VALUES ('p1', 'P')", [])
            .expect("插入 project");
        conn.execute(
            "INSERT INTO sources (id, project_id, title, abstract) VALUES ('s1', 'p1', 'Alpha cancer', 'EGFR pathway')",
            [],
        )
        .expect("插入 source");
        let hits: i64 = conn
            .query_row(
                "SELECT count(*) FROM sources_fts WHERE sources_fts MATCH 'cancer'",
                [],
                |row| row.get(0),
            )
            .expect("FTS 查询");
        assert_eq!(hits, 1, "FTS5 应同步到插入的 sources 行");
    }

    #[test]
    fn recreates_legacy_database_in_debug() {
        // 旧 M0 结构：projects + settings，user_version=0。
        // debug 构建下 DROP_LEGACY 允许直接重建（release 需 STARCHART_ALLOW_DB_RESET=1，见 migrate）。
        let dir = tempfile::tempdir().expect("临时目录");
        let path = dir.path().join("starchart.db");
        {
            let conn = rusqlite::Connection::open(&path).expect("建旧库");
            conn.execute_batch(
                "CREATE TABLE projects (id TEXT PRIMARY KEY, name TEXT NOT NULL);
                 CREATE TABLE settings (key TEXT PRIMARY KEY, value_json TEXT, updated_at TEXT);
                 PRAGMA user_version = 0;",
            )
            .expect("写旧结构");
        }
        let vault = Vault::open(&path).expect("debug 下应重建旧库");
        assert_eq!(vault.schema_version().unwrap(), 2);
        let tables = vault.table_names().unwrap();
        assert!(tables.iter().any(|name| name == "documents"), "重建后应有 documents 表");
    }

    #[test]
    fn migrates_v1_db_to_v2_without_losing_data() {
        // 构造一个真实 v1 库（B2 主表 + user_version=1），写入数据，再让 Vault 迁移到 v2。
        let dir = tempfile::tempdir().expect("临时目录");
        let path = dir.path().join("starchart.db");
        {
            let conn = rusqlite::Connection::open(&path).expect("建 v1 库");
            conn.execute_batch(super::SCHEMA_MAIN).expect("v1 主表");
            conn.execute_batch(
                "INSERT INTO projects (id, name) VALUES ('p1', '迁移前项目');
                 INSERT INTO notes (id, project_id, title, body) VALUES ('n1', 'p1', '笔记', '正文');
                 PRAGMA user_version = 1;",
            )
            .expect("写 v1 数据");
        }
        let vault = Vault::open(&path).expect("v1 应迁移到 v2");
        assert_eq!(vault.schema_version().unwrap(), 2);
        let conn = vault.lock().expect("锁");
        // 数据没丢
        let (name, title): (String, String) = conn
            .query_row(
                "SELECT p.name, n.title FROM projects p JOIN notes n ON n.project_id = p.id WHERE p.id = 'p1'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("迁移后旧数据应仍在");
        assert_eq!(name, "迁移前项目");
        assert_eq!(title, "笔记");
        // v2 结构到位（不删表、不加列重建）
        let has_session_id = super::column_exists(&conn, "messages", "session_id").unwrap();
        assert!(has_session_id, "messages 应新增 session_id 列");
        let sessions: i64 = conn
            .query_row("SELECT count(*) FROM sessions", [], |row| row.get(0))
            .unwrap();
        assert_eq!(sessions, 0);
    }
}
