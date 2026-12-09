//! 档案库仓储层（M2 档案库 + A3 会话 + M4 文档）。
//!
//! 只在这里写 SQL；命令层不做 SQL，UI 只拿 DTO。

use rusqlite::{params, OptionalExtension};
use serde::Serialize;

use crate::error::{db_error, AppError};
use crate::search::types::{HitSidecar, SearchHit};
use crate::vault::Vault;

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn rfc3339_to_ms(value: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(value)
        .map(|dt| dt.timestamp_millis())
        .unwrap_or_else(|_| now_ms())
}

fn ms_to_rfc3339(value: i64) -> String {
    chrono::DateTime::from_timestamp_millis(value)
        .map(|dt| dt.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// DTO
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionRow {
    pub id: String,
    pub title: String,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub project_id: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub message_count: i64,
    pub preview: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageRow {
    pub id: String,
    pub session_id: Option<String>,
    pub project_id: String,
    pub role: String,
    pub content: String,
    pub model: Option<String>,
    pub input_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
    pub status: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectRow {
    pub id: String,
    pub name: String,
    pub summary: String,
    pub status: String,
    pub color: Option<String>,
    pub tags: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub note_count: i64,
    pub source_count: i64,
    pub plan_count: i64,
    pub document_count: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NoteRow {
    pub id: String,
    pub project_id: String,
    pub title: String,
    pub body: String,
    pub note_type: String,
    pub tags: String,
    pub pinned: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceRow {
    pub id: String,
    pub project_id: String,
    pub title: String,
    pub authors: String,
    pub journal: Option<String>,
    pub year: Option<i64>,
    pub doi: Option<String>,
    pub pmid: Option<String>,
    pub pmcid: Option<String>,
    pub nct_id: Option<String>,
    pub url: Option<String>,
    pub source_type: String,
    pub abstract_text: String,
    pub license: String,
    pub is_retracted: bool,
    pub fetched_at: Option<i64>,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanRow {
    pub id: String,
    pub project_id: String,
    pub title: String,
    pub detail: String,
    pub status: String,
    pub priority: i64,
    pub due_at: Option<i64>,
    pub start_at: Option<i64>,
    pub finish_at: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentRow {
    pub id: String,
    pub project_id: String,
    pub template_id: String,
    pub title: String,
    pub answers_json: String,
    pub rendered_md: String,
    pub version: i64,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveSearch {
    pub projects: Vec<ProjectRow>,
    pub notes: Vec<NoteRow>,
    pub sources: Vec<SourceRow>,
    pub plans: Vec<PlanRow>,
    pub documents: Vec<DocumentRow>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveStats {
    pub projects: i64,
    pub notes: i64,
    pub sources: i64,
    pub plans: i64,
    pub documents: i64,
    pub sessions: i64,
    pub messages: i64,
}

fn like_pattern(search: &str) -> String {
    format!("%{}%", search.trim())
}

/// 标签归一化：空 → `[]`；已是 JSON 数组 → 原样；否则按逗号拆成 JSON 数组，
/// 避免 UI 里手填「a,b」触发 `CHECK(json_valid(tags))` 失败。
fn normalize_tags(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "[]".to_string();
    }
    if serde_json::from_str::<Vec<String>>(trimmed).is_ok() {
        return trimmed.to_string();
    }
    let items: Vec<String> = trimmed
        .split([',', '，', ';'])
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_string)
        .collect();
    serde_json::to_string(&items).unwrap_or_else(|_| "[]".to_string())
}

// ---------------------------------------------------------------------------
// M2 项目
// ---------------------------------------------------------------------------

impl Vault {
    pub fn ensure_default_project(&self) -> Result<String, AppError> {
        let conn = self.lock()?;
        let existing: Option<String> = conn
            .query_row(
                "SELECT id FROM projects WHERE deleted_at IS NULL ORDER BY created_at ASC LIMIT 1",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| db_error("查询默认项目", error))?;
        if let Some(id) = existing {
            return Ok(id);
        }
        let id = new_id();
        let now = now_ms();
        conn.execute(
            "INSERT INTO projects (id, name, summary, created_at, updated_at) VALUES (?1, ?2, '', ?3, ?3)",
            params![id, "我的项目", now],
        )
        .map_err(|error| db_error("创建默认项目", error))?;
        Ok(id)
    }

    pub fn list_projects(&self, search: Option<&str>) -> Result<Vec<ProjectRow>, AppError> {
        let conn = self.lock()?;
        let pattern = search.map(like_pattern);
        let mut statement = conn
            .prepare(
                "SELECT p.id, p.name, p.summary, p.status, p.color, p.tags, p.created_at, p.updated_at,
                        (SELECT count(*) FROM notes n WHERE n.project_id = p.id AND n.deleted_at IS NULL),
                        (SELECT count(*) FROM sources s WHERE s.project_id = p.id AND s.deleted_at IS NULL),
                        (SELECT count(*) FROM plans pl WHERE pl.project_id = p.id AND pl.deleted_at IS NULL),
                        (SELECT count(*) FROM documents d WHERE d.project_id = p.id AND d.deleted_at IS NULL)
                 FROM projects p
                 WHERE p.deleted_at IS NULL AND (?1 IS NULL OR p.name LIKE ?1 OR p.summary LIKE ?1)
                 ORDER BY p.updated_at DESC, p.created_at DESC
                 LIMIT 500",
            )
            .map_err(|error| db_error("准备项目列表", error))?;
        let rows = statement
            .query_map(params![pattern], |row| {
                Ok(ProjectRow {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    summary: row.get(2)?,
                    status: row.get(3)?,
                    color: row.get(4)?,
                    tags: row.get(5)?,
                    created_at: row.get(6)?,
                    updated_at: row.get(7)?,
                    note_count: row.get(8)?,
                    source_count: row.get(9)?,
                    plan_count: row.get(10)?,
                    document_count: row.get(11)?,
                })
            })
            .map_err(|error| db_error("查询项目列表", error))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| db_error("读取项目行", error))?;
        Ok(rows)
    }

    pub fn create_project(&self, name: &str, summary: &str) -> Result<ProjectRow, AppError> {
        let name = name.trim();
        if name.is_empty() {
            return Err(AppError::invalid_request("项目名不能为空"));
        }
        let id = new_id();
        let now = now_ms();
        {
            let conn = self.lock()?;
            conn.execute(
                "INSERT INTO projects (id, name, summary, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?4)",
                params![id, name, summary.trim(), now],
            )
            .map_err(|error| db_error("创建项目", error))?;
        }
        self.get_project(&id)?
            .ok_or_else(|| AppError::internal("项目创建后读取失败"))
    }

    pub fn get_project(&self, id: &str) -> Result<Option<ProjectRow>, AppError> {
        let projects = self.list_projects(None)?;
        Ok(projects.into_iter().find(|project| project.id == id))
    }

    pub fn update_project(
        &self,
        id: &str,
        name: Option<&str>,
        summary: Option<&str>,
        status: Option<&str>,
        color: Option<&str>,
    ) -> Result<(), AppError> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE projects SET
                name = COALESCE(?2, name),
                summary = COALESCE(?3, summary),
                status = COALESCE(?4, status),
                color = COALESCE(?5, color),
                updated_at = ?6
             WHERE id = ?1 AND deleted_at IS NULL",
            params![id, name.map(str::trim), summary, status, color, now_ms()],
        )
        .map_err(|error| db_error("更新项目", error))?;
        Ok(())
    }

    pub fn delete_project(&self, id: &str) -> Result<(), AppError> {
        let conn = self.lock()?;
        let now = now_ms();
        conn.execute(
            "UPDATE projects SET deleted_at = ?2, updated_at = ?2 WHERE id = ?1 AND deleted_at IS NULL",
            params![id, now],
        )
        .map_err(|error| db_error("删除项目", error))?;
        // 软删项目下内容，避免「删了项目但资料还挂在列表里」
        for table in ["notes", "sources", "plans", "documents"] {
            conn.execute(
                &format!(
                    "UPDATE {table} SET deleted_at = ?2, updated_at = ?2 WHERE project_id = ?1 AND deleted_at IS NULL"
                ),
                params![id, now],
            )
            .map_err(|error| db_error("级联软删项目内容", error))?;
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // M2 笔记
    // -----------------------------------------------------------------------

    pub fn list_notes(
        &self,
        project_id: Option<&str>,
        search: Option<&str>,
    ) -> Result<Vec<NoteRow>, AppError> {
        let conn = self.lock()?;
        let pattern = search.map(like_pattern);
        let mut statement = conn
            .prepare(
                "SELECT id, project_id, title, body, note_type, tags, pinned, created_at, updated_at
                 FROM notes
                 WHERE deleted_at IS NULL
                   AND (?1 IS NULL OR project_id = ?1)
                   AND (?2 IS NULL OR title LIKE ?2 OR body LIKE ?2 OR tags LIKE ?2)
                 ORDER BY pinned DESC, updated_at DESC
                 LIMIT 500",
            )
            .map_err(|error| db_error("准备笔记列表", error))?;
        let rows = statement
            .query_map(params![project_id, pattern], |row| {
                Ok(NoteRow {
                    id: row.get(0)?,
                    project_id: row.get(1)?,
                    title: row.get(2)?,
                    body: row.get(3)?,
                    note_type: row.get(4)?,
                    tags: row.get(5)?,
                    pinned: row.get::<_, i64>(6)? != 0,
                    created_at: row.get(7)?,
                    updated_at: row.get(8)?,
                })
            })
            .map_err(|error| db_error("查询笔记列表", error))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| db_error("读取笔记行", error))?;
        Ok(rows)
    }

    pub fn create_note(
        &self,
        project_id: &str,
        title: &str,
        body: &str,
        tags: &str,
    ) -> Result<String, AppError> {
        let id = new_id();
        let now = now_ms();
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO notes (id, project_id, title, body, tags, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
            params![id, project_id, title.trim(), body, normalize_tags(tags), now],
        )
        .map_err(|error| db_error("创建笔记", error))?;
        Ok(id)
    }

    pub fn update_note(
        &self,
        id: &str,
        title: Option<&str>,
        body: Option<&str>,
        tags: Option<&str>,
        pinned: Option<bool>,
    ) -> Result<(), AppError> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE notes SET
                title = COALESCE(?2, title),
                body = COALESCE(?3, body),
                tags = COALESCE(?4, tags),
                pinned = COALESCE(?5, pinned),
                updated_at = ?6
             WHERE id = ?1 AND deleted_at IS NULL",
            params![
                id,
                title.map(str::trim),
                body,
                tags.map(normalize_tags),
                pinned.map(|value| if value { 1i64 } else { 0 }),
                now_ms()
            ],
        )
        .map_err(|error| db_error("更新笔记", error))?;
        Ok(())
    }

    pub fn delete_note(&self, id: &str) -> Result<(), AppError> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE notes SET deleted_at = ?2, updated_at = ?2 WHERE id = ?1 AND deleted_at IS NULL",
            params![id, now_ms()],
        )
        .map_err(|error| db_error("删除笔记", error))?;
        Ok(())
    }

    // -----------------------------------------------------------------------
    // M2 / M3 资料（sources）
    // -----------------------------------------------------------------------

    pub fn list_sources(
        &self,
        project_id: Option<&str>,
        search: Option<&str>,
    ) -> Result<Vec<SourceRow>, AppError> {
        let conn = self.lock()?;
        let pattern = search.map(like_pattern);
        let mut statement = conn
            .prepare(
                "SELECT id, project_id, title, authors, journal, year, doi, pmid, pmcid,
                        json_extract(raw_meta, '$.sidecar.nctId'), url, source_type, abstract, license,
                        is_retracted, fetched_at, created_at
                 FROM sources
                 WHERE deleted_at IS NULL
                   AND (?1 IS NULL OR project_id = ?1)
                   AND (?2 IS NULL OR title LIKE ?2 OR abstract LIKE ?2 OR journal LIKE ?2 OR doi LIKE ?2)
                 ORDER BY is_retracted DESC, year DESC, created_at DESC
                 LIMIT 500",
            )
            .map_err(|error| db_error("准备资料列表", error))?;
        let rows = statement
            .query_map(params![project_id, pattern], |row| {
                Ok(SourceRow {
                    id: row.get(0)?,
                    project_id: row.get(1)?,
                    title: row.get(2)?,
                    authors: row.get(3)?,
                    journal: row.get(4)?,
                    year: row.get(5)?,
                    doi: row.get(6)?,
                    pmid: row.get(7)?,
                    pmcid: row.get(8)?,
                    nct_id: row.get(9)?,
                    url: row.get(10)?,
                    source_type: row.get(11)?,
                    abstract_text: row.get(12)?,
                    license: row.get(13)?,
                    is_retracted: row.get::<_, i64>(14)? != 0,
                    fetched_at: row.get(15)?,
                    created_at: row.get(16)?,
                })
            })
            .map_err(|error| db_error("查询资料列表", error))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| db_error("读取资料行", error))?;
        Ok(rows)
    }

    pub fn delete_source(&self, id: &str) -> Result<(), AppError> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE sources SET deleted_at = ?2, updated_at = ?2 WHERE id = ?1 AND deleted_at IS NULL",
            params![id, now_ms()],
        )
        .map_err(|error| db_error("删除资料", error))?;
        Ok(())
    }

    /// 把检索结果存入 sources（M3 → M2）。返回新插入条数（已存在同 DOI 的不重复插）。
    pub fn save_search_hits(
        &self,
        project_id: &str,
        hits: &[SearchHit],
        sidecars: &[HitSidecar],
    ) -> Result<usize, AppError> {
        let conn = self.lock()?;
        let now = now_ms();
        let mut inserted = 0usize;
        for hit in hits {
            let sidecar = sidecars.iter().find(|sidecar| sidecar.hit_id == hit.id);
            let doi = sidecar
                .and_then(|value| value.doi.clone())
                .map(|value| value.to_lowercase());
            let authors_json = serde_json::json!([{
                "authorsShort": sidecar.and_then(|value| value.authors_short.clone()),
                "journal": sidecar.and_then(|value| value.journal.clone()),
            }])
            .to_string();
            let raw_meta = serde_json::json!({
                "source": hit.source.as_str(),
                "sidecar": sidecar,
                "retrievedAt": hit.retrieved_at,
            })
            .to_string();
            let source_type = match hit.source.as_str() {
                "clinicaltrials" => "trial",
                "arxiv" => "preprint",
                _ => "paper",
            };
            let result = conn.execute(
                "INSERT INTO sources (id, project_id, title, authors, journal, year, doi, pmid, pmcid, url,
                                      source_type, abstract, raw_meta, license, is_retracted, fetched_at, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?17)",
                params![
                    new_id(),
                    project_id,
                    hit.title,
                    authors_json,
                    sidecar.and_then(|value| value.journal.clone()),
                    hit.year,
                    doi,
                    sidecar.and_then(|value| value.pmid.clone()),
                    sidecar.and_then(|value| value.pmcid.clone()),
                    hit.url,
                    source_type,
                    hit.snippet,
                    raw_meta,
                    hit.license.as_str(),
                    sidecar.and_then(|value| value.is_retracted).map(|value| if value { 1i64 } else { 0 }).unwrap_or(0),
                    rfc3339_to_ms(&hit.retrieved_at),
                    now
                ],
            );
            match result {
                Ok(_) => inserted += 1,
                Err(rusqlite::Error::SqliteFailure(error, _))
                    if error.code == rusqlite::ErrorCode::ConstraintViolation =>
                {
                    // 同项目下同 DOI 已存在：跳过，不重复入库
                    continue;
                }
                Err(error) => return Err(db_error("保存检索结果", error)),
            }
        }
        Ok(inserted)
    }

    // -----------------------------------------------------------------------
    // M2 计划（plans）
    // -----------------------------------------------------------------------

    pub fn list_plans(
        &self,
        project_id: Option<&str>,
        status: Option<&str>,
    ) -> Result<Vec<PlanRow>, AppError> {
        let conn = self.lock()?;
        let mut statement = conn
            .prepare(
                "SELECT id, project_id, title, detail, status, priority, due_at, started_at, finished_at,
                        created_at, updated_at
                 FROM plans
                 WHERE deleted_at IS NULL
                   AND (?1 IS NULL OR project_id = ?1)
                   AND (?2 IS NULL OR status = ?2)
                 ORDER BY priority ASC, due_at ASC, updated_at DESC
                 LIMIT 500",
            )
            .map_err(|error| db_error("准备计划列表", error))?;
        let rows = statement
            .query_map(params![project_id, status], |row| {
                Ok(PlanRow {
                    id: row.get(0)?,
                    project_id: row.get(1)?,
                    title: row.get(2)?,
                    detail: row.get(3)?,
                    status: row.get(4)?,
                    priority: row.get(5)?,
                    due_at: row.get(6)?,
                    start_at: row.get(7)?,
                    finish_at: row.get(8)?,
                    created_at: row.get(9)?,
                    updated_at: row.get(10)?,
                })
            })
            .map_err(|error| db_error("查询计划列表", error))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| db_error("读取计划行", error))?;
        Ok(rows)
    }

    pub fn create_plan(
        &self,
        project_id: &str,
        title: &str,
        detail: &str,
        status: &str,
        priority: i64,
    ) -> Result<String, AppError> {
        let id = new_id();
        let now = now_ms();
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO plans (id, project_id, title, detail, status, priority, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
            params![id, project_id, title.trim(), detail, status, priority.clamp(1, 5), now],
        )
        .map_err(|error| db_error("创建计划", error))?;
        Ok(id)
    }

    pub fn update_plan(
        &self,
        id: &str,
        title: Option<&str>,
        detail: Option<&str>,
        status: Option<&str>,
        priority: Option<i64>,
    ) -> Result<(), AppError> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE plans SET
                title = COALESCE(?2, title),
                detail = COALESCE(?3, detail),
                status = COALESCE(?4, status),
                priority = COALESCE(?5, priority),
                updated_at = ?6
             WHERE id = ?1 AND deleted_at IS NULL",
            params![id, title.map(str::trim), detail, status, priority, now_ms()],
        )
        .map_err(|error| db_error("更新计划", error))?;
        Ok(())
    }

    pub fn delete_plan(&self, id: &str) -> Result<(), AppError> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE plans SET deleted_at = ?2, updated_at = ?2 WHERE id = ?1 AND deleted_at IS NULL",
            params![id, now_ms()],
        )
        .map_err(|error| db_error("删除计划", error))?;
        Ok(())
    }

    // -----------------------------------------------------------------------
    // M4 文档（documents）
    // -----------------------------------------------------------------------

    pub fn list_documents(&self, project_id: Option<&str>) -> Result<Vec<DocumentRow>, AppError> {
        let conn = self.lock()?;
        let mut statement = conn
            .prepare(
                "SELECT id, project_id, template_id, title, answers_json, rendered_md, version,
                        created_at, updated_at
                 FROM documents
                 WHERE deleted_at IS NULL AND (?1 IS NULL OR project_id = ?1)
                 ORDER BY updated_at DESC
                 LIMIT 200",
            )
            .map_err(|error| db_error("准备文档列表", error))?;
        let rows = statement
            .query_map(params![project_id], map_document_row)
            .map_err(|error| db_error("查询文档列表", error))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| db_error("读取文档行", error))?;
        Ok(rows)
    }

    pub fn get_document(&self, id: &str) -> Result<Option<DocumentRow>, AppError> {
        let conn = self.lock()?;
        conn.query_row(
            "SELECT id, project_id, template_id, title, answers_json, rendered_md, version,
                    created_at, updated_at
             FROM documents WHERE id = ?1 AND deleted_at IS NULL",
            params![id],
            map_document_row,
        )
        .optional()
        .map_err(|error| db_error("查询文档", error))
    }

    pub fn save_document(
        &self,
        project_id: &str,
        template_id: &str,
        title: &str,
        answers_json: &str,
        rendered_md: &str,
    ) -> Result<String, AppError> {
        let id = new_id();
        let now = now_ms();
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO documents (id, project_id, template_id, title, answers_json, rendered_md, version, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1, ?7, ?7)",
            params![id, project_id, template_id, title.trim(), answers_json, rendered_md, now],
        )
        .map_err(|error| db_error("保存文档", error))?;
        Ok(id)
    }

    pub fn update_document(
        &self,
        id: &str,
        title: Option<&str>,
        answers_json: Option<&str>,
        rendered_md: Option<&str>,
    ) -> Result<(), AppError> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE documents SET
                title = COALESCE(?2, title),
                answers_json = COALESCE(?3, answers_json),
                rendered_md = COALESCE(?4, rendered_md),
                version = version + 1,
                updated_at = ?5
             WHERE id = ?1 AND deleted_at IS NULL",
            params![id, title.map(str::trim), answers_json, rendered_md, now_ms()],
        )
        .map_err(|error| db_error("更新文档", error))?;
        Ok(())
    }

    pub fn delete_document(&self, id: &str) -> Result<(), AppError> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE documents SET deleted_at = ?2, updated_at = ?2 WHERE id = ?1 AND deleted_at IS NULL",
            params![id, now_ms()],
        )
        .map_err(|error| db_error("删除文档", error))?;
        Ok(())
    }

    // -----------------------------------------------------------------------
    // A3 会话与消息
    // -----------------------------------------------------------------------

    pub fn list_sessions(&self, search: Option<&str>) -> Result<Vec<SessionRow>, AppError> {
        let conn = self.lock()?;
        let pattern = search.map(like_pattern);
        let mut statement = conn
            .prepare(
                "SELECT s.id, s.title, s.provider, s.model, s.project_id, s.created_at, s.updated_at,
                        (SELECT count(*) FROM messages m WHERE m.session_id = s.id AND m.deleted_at IS NULL),
                        (SELECT m.content FROM messages m WHERE m.session_id = s.id AND m.deleted_at IS NULL
                         ORDER BY m.created_at DESC LIMIT 1)
                 FROM sessions s
                 WHERE s.deleted_at IS NULL
                   AND (?1 IS NULL OR s.title LIKE ?1
                        OR EXISTS (SELECT 1 FROM messages m2 WHERE m2.session_id = s.id
                                   AND m2.deleted_at IS NULL AND m2.content LIKE ?1))
                 ORDER BY s.updated_at DESC
                 LIMIT 300",
            )
            .map_err(|error| db_error("准备会话列表", error))?;
        let rows = statement
            .query_map(params![pattern], |row| {
                Ok(SessionRow {
                    id: row.get(0)?,
                    title: row.get(1)?,
                    provider: row.get(2)?,
                    model: row.get(3)?,
                    project_id: row.get(4)?,
                    created_at: row.get(5)?,
                    updated_at: row.get(6)?,
                    message_count: row.get(7)?,
                    preview: row.get(8)?,
                })
            })
            .map_err(|error| db_error("查询会话列表", error))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| db_error("读取会话行", error))?;
        Ok(rows)
    }

    pub fn create_session(
        &self,
        title: Option<&str>,
        provider: Option<&str>,
        model: Option<&str>,
    ) -> Result<SessionRow, AppError> {
        let project_id = self.ensure_default_project()?;
        let id = new_id();
        let now = now_ms();
        let title = title
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("新对话");
        {
            let conn = self.lock()?;
            conn.execute(
                "INSERT INTO sessions (id, title, provider, model, project_id, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
                params![id, title, provider, model, project_id, now],
            )
            .map_err(|error| db_error("创建会话", error))?;
        }
        self.get_session(&id)?
            .ok_or_else(|| AppError::internal("会话创建后读取失败"))
    }

    pub fn get_session(&self, id: &str) -> Result<Option<SessionRow>, AppError> {
        let sessions = self.list_sessions(None)?;
        Ok(sessions.into_iter().find(|session| session.id == id))
    }

    pub fn rename_session(&self, id: &str, title: &str) -> Result<(), AppError> {
        let title = title.trim();
        if title.is_empty() {
            return Err(AppError::invalid_request("会话标题不能为空"));
        }
        let conn = self.lock()?;
        conn.execute(
            "UPDATE sessions SET title = ?2, updated_at = ?3 WHERE id = ?1 AND deleted_at IS NULL",
            params![id, title, now_ms()],
        )
        .map_err(|error| db_error("重命名会话", error))?;
        Ok(())
    }

    pub fn delete_session(&self, id: &str) -> Result<(), AppError> {
        let conn = self.lock()?;
        let now = now_ms();
        conn.execute(
            "UPDATE sessions SET deleted_at = ?2, updated_at = ?2 WHERE id = ?1 AND deleted_at IS NULL",
            params![id, now],
        )
        .map_err(|error| db_error("删除会话", error))?;
        conn.execute(
            "UPDATE messages SET deleted_at = ?2 WHERE session_id = ?1 AND deleted_at IS NULL",
            params![id, now],
        )
        .map_err(|error| db_error("级联软删会话消息", error))?;
        Ok(())
    }

    pub fn list_messages(&self, session_id: &str) -> Result<Vec<MessageRow>, AppError> {
        let conn = self.lock()?;
        let mut statement = conn
            .prepare(
                "SELECT id, session_id, project_id, role, content, model, input_tokens, output_tokens,
                        status, created_at
                 FROM messages
                 WHERE session_id = ?1 AND deleted_at IS NULL
                 ORDER BY created_at ASC, id ASC
                 LIMIT 5000",
            )
            .map_err(|error| db_error("准备消息列表", error))?;
        let rows = statement
            .query_map(params![session_id], |row| {
                Ok(MessageRow {
                    id: row.get(0)?,
                    session_id: row.get(1)?,
                    project_id: row.get(2)?,
                    role: row.get(3)?,
                    content: row.get(4)?,
                    model: row.get(5)?,
                    input_tokens: row.get(6)?,
                    output_tokens: row.get(7)?,
                    status: row.get(8)?,
                    created_at: row.get(9)?,
                })
            })
            .map_err(|error| db_error("查询消息列表", error))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| db_error("读取消息行", error))?;
        Ok(rows)
    }

    /// 追加一条消息（会话不存在时报错，不静默落库到孤儿）。
    pub fn append_message(
        &self,
        session_id: &str,
        role: &str,
        content: &str,
        model: Option<&str>,
        status: &str,
        input_tokens: Option<u32>,
        output_tokens: Option<u32>,
    ) -> Result<MessageRow, AppError> {
        let (project_id, provider, model_from_session) = {
            let conn = self.lock()?;
            let row: Option<(Option<String>, Option<String>, Option<String>)> = conn
                .query_row(
                    "SELECT project_id, provider, model FROM sessions WHERE id = ?1 AND deleted_at IS NULL",
                    params![session_id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()
                .map_err(|error| db_error("读取会话", error))?;
            match row {
                Some(row) => row,
                None => return Err(AppError::invalid_request("会话不存在或已删除")),
            }
        };
        let project_id = match project_id {
            Some(id) => id,
            None => {
                let id = self.ensure_default_project()?;
                let conn = self.lock()?;
                conn.execute(
                    "UPDATE sessions SET project_id = ?2 WHERE id = ?1",
                    params![session_id, id],
                )
                .map_err(|error| db_error("补会话 project_id", error))?;
                id
            }
        };

        let model_value = match (provider.as_deref(), model_from_session.as_deref(), model) {
            (Some(provider), Some(model), _) => Some(format!("{provider}:{model}")),
            (None, None, Some(model)) => Some(model.to_string()),
            (None, Some(model), _) => Some(format!(":{model}")),
            _ => model.map(str::to_string),
        };

        let id = new_id();
        let now = now_ms();
        {
            let conn = self.lock()?;
            conn.execute(
                "INSERT INTO messages (id, project_id, session_id, role, content, model, input_tokens,
                                       output_tokens, status, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10)",
                params![
                    id,
                    project_id,
                    session_id,
                    role,
                    content,
                    model_value,
                    input_tokens.map(|value| value as i64),
                    output_tokens.map(|value| value as i64),
                    status,
                    now
                ],
            )
            .map_err(|error| db_error("写入消息", error))?;
            conn.execute(
                "UPDATE sessions SET updated_at = ?2 WHERE id = ?1",
                params![session_id, now],
            )
            .map_err(|error| db_error("更新会话时间", error))?;
        }
        Ok(MessageRow {
            id,
            session_id: Some(session_id.to_string()),
            project_id,
            role: role.to_string(),
            content: content.to_string(),
            model: model_value,
            input_tokens: input_tokens.map(|value| value as i64),
            output_tokens: output_tokens.map(|value| value as i64),
            status: status.to_string(),
            created_at: now,
        })
    }

    /// 首条用户消息自动生成会话标题（不超过 30 个字符）。
    pub fn maybe_auto_title(&self, session_id: &str, first_text: &str) -> Result<(), AppError> {
        let title: String = {
            let conn = self.lock()?;
            conn.query_row(
                "SELECT title FROM sessions WHERE id = ?1",
                params![session_id],
                |row| row.get(0),
            )
            .map_err(|error| db_error("读取会话标题", error))?
        };
        if title != "新对话" && !title.trim().is_empty() {
            return Ok(());
        }
        let mut title = first_text.trim().replace('\n', " ");
        let mut clipped = String::new();
        for ch in title.chars() {
            if clipped.chars().count() >= 30 {
                break;
            }
            clipped.push(ch);
        }
        title = clipped;
        if title.is_empty() {
            return Ok(());
        }
        let conn = self.lock()?;
        conn.execute(
            "UPDATE sessions SET title = ?2 WHERE id = ?1",
            params![session_id, title],
        )
        .map_err(|error| db_error("自动命名会话", error))?;
        Ok(())
    }

    pub fn update_session_provider(
        &self,
        session_id: &str,
        provider: &str,
        model: &str,
    ) -> Result<(), AppError> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE sessions SET provider = ?2, model = ?3 WHERE id = ?1",
            params![session_id, provider, model],
        )
        .map_err(|error| db_error("更新会话模型", error))?;
        Ok(())
    }

    // -----------------------------------------------------------------------
    // 全局搜索与统计
    // -----------------------------------------------------------------------

    pub fn archive_search(&self, query: &str) -> Result<ArchiveSearch, AppError> {
        let term = query.trim();
        if term.is_empty() {
            return Ok(ArchiveSearch {
                projects: Vec::new(),
                notes: Vec::new(),
                sources: Vec::new(),
                plans: Vec::new(),
                documents: Vec::new(),
            });
        }
        let pattern = like_pattern(term);
        let documents = {
            let conn = self.lock()?;
            let mut statement = conn
                .prepare(
                    "SELECT id, project_id, template_id, title, answers_json, rendered_md, version,
                            created_at, updated_at
                     FROM documents
                     WHERE deleted_at IS NULL AND (title LIKE ?1 OR rendered_md LIKE ?1)
                     ORDER BY updated_at DESC LIMIT 20",
                )
                .map_err(|error| db_error("准备文档搜索", error))?;
            let rows = statement
                .query_map(params![pattern], map_document_row)
                .map_err(|error| db_error("搜索文档", error))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|error| db_error("读取文档搜索结果", error))?;
            rows
        };
        Ok(ArchiveSearch {
            projects: self.list_projects(Some(term))?,
            notes: self.list_notes(None, Some(term))?,
            sources: self.list_sources(None, Some(term))?,
            plans: {
                let plans = self.list_plans(None, None)?;
                plans
                    .into_iter()
                    .filter(|plan| {
                        plan.title.contains(term)
                            || plan.detail.contains(term)
                    })
                    .take(20)
                    .collect()
            },
            documents,
        })
    }

    pub fn archive_stats(&self) -> Result<ArchiveStats, AppError> {
        let conn = self.lock()?;
        let count = |table: &str| -> Result<i64, AppError> {
            let sql = if table == "messages" || table == "sessions" {
                format!("SELECT count(*) FROM {table} WHERE deleted_at IS NULL")
            } else {
                format!("SELECT count(*) FROM {table} WHERE deleted_at IS NULL")
            };
            conn.query_row(&sql, [], |row| row.get(0))
                .map_err(|error| db_error("统计表行数", error))
        };
        Ok(ArchiveStats {
            projects: count("projects")?,
            notes: count("notes")?,
            sources: count("sources")?,
            plans: count("plans")?,
            documents: count("documents")?,
            sessions: count("sessions")?,
            messages: count("messages")?,
        })
    }
}

fn map_document_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<DocumentRow> {
    Ok(DocumentRow {
        id: row.get(0)?,
        project_id: row.get(1)?,
        template_id: row.get(2)?,
        title: row.get(3)?,
        answers_json: row.get(4)?,
        rendered_md: row.get(5)?,
        version: row.get(6)?,
        created_at: row.get(7)?,
        updated_at: row.get(8)?,
    })
}

#[allow(dead_code)]
fn _unused(ms: i64) -> String {
    ms_to_rfc3339(ms)
}

/// 导入统计（文献导入命令返回给前端）。
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportStats {
    pub parsed: usize,
    pub inserted: usize,
    pub duplicates: usize,
    pub skipped: usize,
}

impl Vault {
    /// 把解析好的导入候选写入 sources（B2 唯一 DOI 语义 + 批内归一化去重）。
    ///
    /// 返回 (解析数, 新插入, 重复跳过, 无标题跳过)；只写非敏感元数据。
    pub fn import_sources(
        &self,
        project_id: &str,
        candidates: &[crate::biblio::ImportCandidate],
    ) -> Result<ImportStats, AppError> {
        let conn = self.lock()?;
        let now = now_ms();
        let mut existing: std::collections::HashSet<String> = std::collections::HashSet::new();
        {
            let mut stmt = conn
                .prepare(
                    "SELECT doi, pmid, title, year FROM sources
                     WHERE project_id = ?1 AND deleted_at IS NULL",
                )
                .map_err(|error| db_error("读取已导入文献键", error))?;
            let rows = stmt
                .query_map(params![project_id], |row| {
                    Ok((
                        row.get::<_, Option<String>>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Option<i64>>(3)?,
                    ))
                })
                .map_err(|error| db_error("读取已导入文献键", error))?;
            for row in rows {
                let (doi, pmid, title, year) =
                    row.map_err(|error| db_error("读取已导入文献键", error))?;
                existing.insert(dedupe_key_parts(
                    doi.as_deref(),
                    pmid.as_deref(),
                    &title,
                    year,
                ));
            }
        }

        let mut inserted = 0usize;
        let mut duplicates = 0usize;
        let mut skipped = 0usize;
        for candidate in candidates {
            if candidate.title.trim().is_empty() {
                skipped += 1;
                continue;
            }
            let key = dedupe_key(candidate);
            if existing.contains(&key) {
                duplicates += 1;
                continue;
            }
            existing.insert(key);
            let result = conn.execute(
                "INSERT INTO sources (id, project_id, title, authors, journal, year, doi, pmid, pmcid, url,
                                      source_type, abstract, raw_meta, license, is_retracted, fetched_at, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 'unknown', 0, ?14, ?14, ?14)",
                params![
                    new_id(),
                    project_id,
                    candidate.title.trim(),
                    candidate.authors_json,
                    candidate.journal,
                    candidate.year,
                    candidate.doi,
                    candidate.pmid,
                    candidate.pmcid,
                    candidate.url,
                    candidate.source_type,
                    candidate.abstract_text.clone().unwrap_or_default(),
                    candidate.raw_meta,
                    now,
                ],
            );
            match result {
                Ok(_) => inserted += 1,
                Err(error) => return Err(db_error("导入文献", error)),
            }
        }
        log::info!(
            "文献导入完成：project={} 解析 {} / 新增 {} / 重复 {} / 无标题 {}",
            project_id,
            candidates.len(),
            inserted,
            duplicates,
            skipped
        );
        Ok(ImportStats {
            parsed: candidates.len(),
            inserted,
            duplicates,
            skipped,
        })
    }
}

fn dedupe_key(candidate: &crate::biblio::ImportCandidate) -> String {
    dedupe_key_parts(
        candidate.doi.as_deref(),
        candidate.pmid.as_deref(),
        &candidate.title,
        candidate.year,
    )
}

fn dedupe_key_parts(
    doi: Option<&str>,
    pmid: Option<&str>,
    title: &str,
    year: Option<i64>,
) -> String {
    if let Some(doi) = doi.filter(|value| !value.trim().is_empty()) {
        return format!("doi:{}", doi.to_lowercase());
    }
    if let Some(pmid) = pmid.filter(|value| !value.trim().is_empty()) {
        return format!("pmid:{pmid}");
    }
    let mut normalized = String::new();
    for ch in title.chars() {
        if ch.is_alphanumeric() {
            normalized.extend(ch.to_lowercase());
        }
    }
    format!(
        "title:{}:{}",
        normalized,
        year.map(|value| value.to_string()).unwrap_or_default()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::types::{SearchHit, SourceId};
    use crate::vault::Vault;

    fn open_vault() -> (tempfile::TempDir, Vault) {
        let dir = tempfile::tempdir().expect("临时目录");
        let path = dir.path().join("starchart.db");
        let vault = Vault::open(&path).expect("打开数据库");
        (dir, vault)
    }

    #[test]
    fn project_and_default_project() {
        let (_dir, vault) = open_vault();
        let default_id = vault.ensure_default_project().expect("默认项目");
        assert!(!default_id.is_empty());
        assert_eq!(vault.list_projects(None).unwrap().len(), 1);
        let project = vault.create_project("PD-1 耐药", "一句话摘要").unwrap();
        assert_eq!(project.name, "PD-1 耐药");
        vault
            .update_project(&project.id, Some("改名后"), None, Some("paused"), None)
            .unwrap();
        let rows = vault.list_projects(Some("改名")).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].status, "paused");
        vault.delete_project(&project.id).unwrap();
        assert!(vault.get_project(&project.id).unwrap().is_none());
        // 删除项目后默认项目仍可兜底
        assert!(vault.ensure_default_project().is_ok());
    }

    #[test]
    fn session_and_message_roundtrip() {
        let (_dir, vault) = open_vault();
        let session = vault.create_session(Some("新对话"), Some("deepseek"), Some("deepseek-chat")).unwrap();
        vault.append_message(&session.id, "user", "你好，星图", None, "ok", None, None).unwrap();
        vault.maybe_auto_title(&session.id, "你好，星图").unwrap();
        vault
            .append_message(&session.id, "assistant", "你好！", None, "ok", Some(10), Some(2))
            .unwrap();
        let messages = vault.list_messages(&session.id).unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[1].status, "ok");
        assert_eq!(messages[1].input_tokens, Some(10));
        let sessions = vault.list_sessions(None).unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].title, "你好，星图");
        assert_eq!(sessions[0].message_count, 2);
        assert_eq!(
            vault.list_sessions(Some("星图")).unwrap().len(),
            1,
            "会话搜索应命中消息正文"
        );
        vault.rename_session(&session.id, "改名字").unwrap();
        assert_eq!(vault.get_session(&session.id).unwrap().unwrap().title, "改名字");
        vault.delete_session(&session.id).unwrap();
        assert!(vault.get_session(&session.id).unwrap().is_none());
        assert!(vault.list_messages(&session.id).unwrap().is_empty());
    }

    #[test]
    fn note_plan_document_crud() {
        let (_dir, vault) = open_vault();
        let project_id = vault.ensure_default_project().unwrap();
        let note_id = vault.create_note(&project_id, "笔记标题", "正文 **md**", "[]").unwrap();
        assert_eq!(vault.list_notes(Some(&project_id), Some("正文")).unwrap().len(), 1);
        vault.update_note(&note_id, Some("新标题"), None, None, Some(true)).unwrap();
        assert!(vault.list_notes(Some(&project_id), Some("新标题")).unwrap()[0].pinned);
        vault.delete_note(&note_id).unwrap();
        assert!(vault.list_notes(Some(&project_id), None).unwrap().is_empty());

        let plan_id = vault.create_plan(&project_id, "做实验", "细节", "draft", 2).unwrap();
        assert_eq!(vault.list_plans(Some(&project_id), Some("draft")).unwrap().len(), 1);
        vault.update_plan(&plan_id, None, None, Some("done"), None).unwrap();
        assert_eq!(vault.list_plans(Some(&project_id), Some("done")).unwrap().len(), 1);
        vault.delete_plan(&plan_id).unwrap();

        let doc_id = vault
            .save_document(&project_id, "research_proposal", "立项", "{\"title\":\"T\"}", "# 草稿")
            .unwrap();
        let document = vault.get_document(&doc_id).unwrap().expect("文档存在");
        assert_eq!(document.rendered_md, "# 草稿");
        vault.update_document(&doc_id, None, None, Some("# 草稿 v2")).unwrap();
        assert_eq!(vault.get_document(&doc_id).unwrap().unwrap().version, 2);

        let stats = vault.archive_stats().unwrap();
        assert_eq!(stats.projects, 1);
        assert_eq!(stats.documents, 1);
    }

    #[test]
    fn save_search_hits_dedups_by_doi() {
        let (_dir, vault) = open_vault();
        let project_id = vault.ensure_default_project().unwrap();
        let hit = SearchHit {
            source: SourceId::Pubmed,
            id: "pubmed:40133478".to_string(),
            title: "A Title".to_string(),
            year: Some(2025),
            url: "https://pubmed.ncbi.nlm.nih.gov/40133478/".to_string(),
            snippet: "snippet".to_string(),
            retrieved_at: "2026-12-08T15:50:12Z".to_string(),
            license: crate::search::types::LicenseCode::PublisherCopyright,
        };
        let sidecar = HitSidecar {
            hit_id: hit.id.clone(),
            cluster_id: String::new(),
            doi: Some("10.1007/S00408-025-00801-X".to_string()),
            pmid: Some("40133478".to_string()),
            ..Default::default()
        };
        assert_eq!(vault.save_search_hits(&project_id, &[hit.clone()], &[sidecar.clone()]).unwrap(), 1);
        // 同 DOI 再存一次应跳过
        assert_eq!(vault.save_search_hits(&project_id, &[hit], &[sidecar]).unwrap(), 0);
        let sources = vault.list_sources(Some(&project_id), None).unwrap();
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].license, "publisher-copyright");
        assert_eq!(sources[0].doi.as_deref(), Some("10.1007/s00408-025-00801-x"));
        assert!(sources[0].fetched_at.is_some());
    }

    #[test]
    fn import_sources_inserts_and_dedups() {
        let (_dir, vault) = open_vault();
        let project_id = vault.ensure_default_project().unwrap();
        let ris = "TY  - JOUR\nTI  - First Paper\nAU  - Smith, John\nPY  - 2023\nDO  - 10.1000/ABC\nER  -\n\nTY  - JOUR\nTI  - Second Paper\nPY  - 2024\nDO  - 10.1000/def\nER  -\n\nTY  - JOUR\nTI  - First Paper Duplicate\nPY  - 2024\nDO  - 10.1000/abc\nER  -\n";
        let parsed = crate::biblio::parse_bibliography(ris).expect("RIS 解析");
        assert_eq!(parsed.candidates.len(), 3);
        let stats = vault.import_sources(&project_id, &parsed.candidates).unwrap();
        assert_eq!(stats.parsed, 3);
        assert_eq!(stats.inserted, 2, "同 DOI 只应插入一条");
        assert_eq!(stats.duplicates, 1);
        let again = vault.import_sources(&project_id, &parsed.candidates).unwrap();
        assert_eq!(again.inserted, 0);
        assert_eq!(again.duplicates, 3);
        let sources = vault.list_sources(Some(&project_id), None).unwrap();
        assert_eq!(sources.len(), 2);
        assert_eq!(sources[0].source_type, "paper");
        assert!(sources
            .iter()
            .any(|source| source.doi.as_deref() == Some("10.1000/abc")));
    }
}
