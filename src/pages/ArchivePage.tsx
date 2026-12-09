import { useCallback, useEffect, useRef, useState } from "react";
import ErrorBanner from "../components/ErrorBanner";
import Markdown from "../components/Markdown";
import { api, IpcError, toIpcError } from "../lib/ipc";
import type {
  ArchiveSearch,
  ArchiveStats,
  DocumentRow,
  NoteRow,
  PlanRow,
  ProjectRow,
  SourceRow,
} from "../types";

type TabId = "projects" | "notes" | "sources" | "plans" | "documents";

const TABS: { id: TabId; label: string }[] = [
  { id: "projects", label: "项目" },
  { id: "notes", label: "笔记" },
  { id: "sources", label: "资料" },
  { id: "plans", label: "计划" },
  { id: "documents", label: "文档" },
];

const PLAN_STATUS: Record<string, string> = {
  draft: "草稿",
  active: "进行中",
  blocked: "受阻",
  done: "完成",
  abandoned: "放弃",
};

function formatDate(ms: number | null): string {
  if (!ms) return "—";
  return new Date(ms).toLocaleDateString("zh-CN");
}

function shortAuthors(json: string): string {
  try {
    const parsed = JSON.parse(json) as { authorsShort?: string; journal?: string }[];
    const value = parsed.find((item) => item.authorsShort)?.authorsShort;
    return value ?? "";
  } catch {
    return "";
  }
}

export default function ArchivePage() {
  const [tab, setTab] = useState<TabId>("projects");
  const [projects, setProjects] = useState<ProjectRow[]>([]);
  const [notes, setNotes] = useState<NoteRow[]>([]);
  const [sources, setSources] = useState<SourceRow[]>([]);
  const [plans, setPlans] = useState<PlanRow[]>([]);
  const [documents, setDocuments] = useState<DocumentRow[]>([]);
  const [stats, setStats] = useState<ArchiveStats | null>(null);
  const [projectFilter, setProjectFilter] = useState<string>("");
  const [search, setSearch] = useState("");
  const [globalQuery, setGlobalQuery] = useState("");
  const [globalResult, setGlobalResult] = useState<ArchiveSearch | null>(null);
  const [error, setError] = useState<IpcError | null>(null);
  const [importMsg, setImportMsg] = useState<string | null>(null);
  const [importing, setImporting] = useState(false);
  const importInputRef = useRef<HTMLInputElement | null>(null);
  const [busy, setBusy] = useState(false);
  const [selectedDocument, setSelectedDocument] = useState<DocumentRow | null>(null);

  // 表单状态
  const [projectForm, setProjectForm] = useState({ id: "", name: "", summary: "", status: "active" });
  const [noteForm, setNoteForm] = useState({ id: "", title: "", body: "", tags: "" });
  const [planForm, setPlanForm] = useState({ title: "", detail: "", priority: 3, status: "draft" });

  const report = (err: unknown) => setError(toIpcError(err));

  const refreshProjects = useCallback(async () => {
    const rows = await api.listProjects();
    setProjects(rows);
    if (!projectFilter && rows.length > 0) setProjectFilter(rows[0].id);
    setStats(await api.archiveStats());
  }, [projectFilter]);

  const refreshTab = useCallback(async () => {
    const projectId = projectFilter || null;
    if (tab === "notes") setNotes(await api.listNotes(projectId, search || null));
    if (tab === "sources") setSources(await api.listSources(projectId, search || null));
    if (tab === "plans") setPlans(await api.listPlans(projectId, null));
    if (tab === "documents") setDocuments(await api.listDocuments(projectId));
  }, [tab, projectFilter, search]);

  useEffect(() => {
    void (async () => {
      try {
        await api.ensureDefaultProject();
        await refreshProjects();
      } catch (err) {
        report(err);
      }
    })();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  useEffect(() => {
    void (async () => {
      try {
        await refreshTab();
      } catch (err) {
        report(err);
      }
    })();
  }, [refreshTab]);

  const run = async (action: () => Promise<void>) => {
    setBusy(true);
    setError(null);
    try {
      await action();
    } catch (err) {
      report(err);
    } finally {
      setBusy(false);
    }
  };

  const importFile = async (file: File) => {
    if (!projectFilter) {
      setImportMsg("先在筛选里选择项目，再导入文献");
      return;
    }
    setImporting(true);
    setError(null);
    try {
      const bytes = Array.from(new Uint8Array(await file.arrayBuffer()));
      const result = await api.importBibliography(projectFilter, bytes);
      setImportMsg(
        `${result.format.toUpperCase()}（${result.encoding}）：解析 ${result.parsed} 条 · 新增 ${result.inserted} · 重复跳过 ${result.duplicates} · 无标题跳过 ${result.skipped}`,
      );
      await refreshTab();
      await refreshProjects();
    } catch (err) {
      setError(toIpcError(err));
    } finally {
      setImporting(false);
    }
  };

  const doGlobalSearch = async () => {
    if (!globalQuery.trim()) {
      setGlobalResult(null);
      return;
    }
    await run(async () => setGlobalResult(await api.archiveSearch(globalQuery.trim())));
  };

  const projectName = (id: string) => projects.find((item) => item.id === id)?.name ?? "未命名项目";

  return (
    <section className="page archive-page">
      <header className="page-head archive-head">
        <h1>档案库</h1>
        <div className="muted small">
          {stats
            ? `${stats.projects} 项目 · ${stats.notes} 笔记 · ${stats.sources} 资料 · ${stats.plans} 计划 · ${stats.documents} 文档 · ${stats.sessions} 会话`
            : "读取中…"}
        </div>
        <div className="archive-global-search">
          <input
            value={globalQuery}
            placeholder="全局搜索（项目/笔记/资料/计划/文档）"
            onChange={(e) => setGlobalQuery(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter") void doGlobalSearch();
            }}
          />
          <button type="button" className="btn" onClick={() => void doGlobalSearch()} disabled={busy}>
            搜索
          </button>
        </div>
      </header>

      {error && <ErrorBanner error={error} onDismiss={() => setError(null)} />}

      {globalResult && (
        <div className="card global-result">
          <div className="card-head">
            <h3>全局结果：{globalQuery}</h3>
            <button type="button" className="btn ghost" onClick={() => setGlobalResult(null)}>
              关闭
            </button>
          </div>
          {(
            [
              ["项目", globalResult.projects.map((item) => item.name)],
              ["笔记", globalResult.notes.map((item) => item.title || item.body.slice(0, 30))],
              ["资料", globalResult.sources.map((item) => item.title)],
              ["计划", globalResult.plans.map((item) => item.title)],
              ["文档", globalResult.documents.map((item) => item.title)],
            ] as [string, string[]][]
          ).map(([label, items]) => (
            <div key={label} className="global-result-row">
              <span className="muted small">{label}（{items.length}）</span>
              <span>{items.slice(0, 8).join(" / ") || "—"}</span>
            </div>
          ))}
        </div>
      )}

      <div className="tabs">
        {TABS.map((item) => (
          <button
            key={item.id}
            type="button"
            className={`tab${tab === item.id ? " active" : ""}`}
            onClick={() => {
              setTab(item.id);
              setSearch("");
            }}
          >
            {item.label}
          </button>
        ))}
        <span className="tabs-spacer" />
        {tab !== "projects" && (
          <>
            <select value={projectFilter} onChange={(e) => setProjectFilter(e.target.value)}>
              <option value="">全部项目</option>
              {projects.map((project) => (
                <option key={project.id} value={project.id}>
                  {project.name}
                </option>
              ))}
            </select>
            <input
              className="tab-search"
              value={search}
              placeholder="在本类中搜索…"
              onChange={(e) => setSearch(e.target.value)}
            />
          </>
        )}
      </div>

      {tab === "projects" && (
        <div className="archive-grid">
          <div className="card">
            <div className="card-head">
              <h3>{projectForm.id ? "编辑项目" : "新建项目"}</h3>
              {projectForm.id && (
                <button
                  type="button"
                  className="link"
                  onClick={() => setProjectForm({ id: "", name: "", summary: "", status: "active" })}
                >
                  取消编辑
                </button>
              )}
            </div>
            <label className="field">
              <span>项目名</span>
              <input value={projectForm.name} onChange={(e) => setProjectForm({ ...projectForm, name: e.target.value })} />
            </label>
            <label className="field">
              <span>一句话摘要</span>
              <textarea
                rows={2}
                value={projectForm.summary}
                onChange={(e) => setProjectForm({ ...projectForm, summary: e.target.value })}
              />
            </label>
            <label className="field">
              <span>状态</span>
              <select value={projectForm.status} onChange={(e) => setProjectForm({ ...projectForm, status: e.target.value })}>
                <option value="active">进行中</option>
                <option value="paused">暂停</option>
                <option value="archived">归档</option>
              </select>
            </label>
            <button
              type="button"
              className="btn primary"
              disabled={busy || !projectForm.name.trim()}
              onClick={() =>
                void run(async () => {
                  if (projectForm.id) {
                    await api.updateProject(projectForm.id, {
                      name: projectForm.name,
                      summary: projectForm.summary,
                      status: projectForm.status,
                    });
                  } else {
                    await api.createProject(projectForm.name, projectForm.summary);
                  }
                  setProjectForm({ id: "", name: "", summary: "", status: "active" });
                  await refreshProjects();
                })
              }
            >
              {projectForm.id ? "保存修改" : "创建项目"}
            </button>
          </div>

          <div className="list-panel">
            {projects.length === 0 && <div className="muted small">还没有项目，先建一个。</div>}
            {projects.map((project) => (
              <article key={project.id} className="card list-card">
                <div className="card-head">
                  <div>
                    <h3>{project.name}</h3>
                    <div className="muted small">{project.summary || "（无摘要）"}</div>
                  </div>
                  <span className={`badge ${project.status === "active" ? "badge-ok" : ""}`}>
                    {project.status === "active" ? "进行中" : project.status === "paused" ? "暂停" : "归档"}
                  </span>
                </div>
                <div className="muted small">
                  笔记 {project.noteCount} · 资料 {project.sourceCount} · 计划 {project.planCount} · 文档{" "}
                  {project.documentCount} · 更新于 {formatDate(project.updatedAt)}
                </div>
                <div className="row">
                  <button
                    type="button"
                    className="btn ghost"
                    onClick={() =>
                      setProjectForm({
                        id: project.id,
                        name: project.name,
                        summary: project.summary,
                        status: project.status,
                      })
                    }
                  >
                    编辑
                  </button>
                  <button
                    type="button"
                    className="btn ghost"
                    onClick={() => {
                      setProjectFilter(project.id);
                      setTab("notes");
                    }}
                  >
                    进入笔记
                  </button>
                  <button
                    type="button"
                    className="btn danger"
                    onClick={() => {
                      if (window.confirm(`删除项目「${project.name}」？其下笔记/资料/计划/文档会一起软删。`)) {
                        void run(async () => {
                          await api.deleteProject(project.id);
                          await refreshProjects();
                        });
                      }
                    }}
                  >
                    删除
                  </button>
                </div>
              </article>
            ))}
          </div>
        </div>
      )}

      {tab === "notes" && (
        <div className="archive-grid">
          <div className="card">
            <div className="card-head">
              <h3>{noteForm.id ? "编辑笔记" : "新建笔记"}</h3>
              {noteForm.id && (
                <button
                  type="button"
                  className="link"
                  onClick={() => setNoteForm({ id: "", title: "", body: "", tags: "" })}
                >
                  取消编辑
                </button>
              )}
            </div>
            <label className="field">
              <span>标题</span>
              <input value={noteForm.title} onChange={(e) => setNoteForm({ ...noteForm, title: e.target.value })} />
            </label>
            <label className="field">
              <span>正文（Markdown）</span>
              <textarea
                rows={8}
                value={noteForm.body}
                onChange={(e) => setNoteForm({ ...noteForm, body: e.target.value })}
              />
            </label>
            <label className="field">
              <span>标签（JSON 数组或逗号分隔）</span>
              <input value={noteForm.tags} onChange={(e) => setNoteForm({ ...noteForm, tags: e.target.value })} />
            </label>
            <button
              type="button"
              className="btn primary"
              disabled={busy || !projectFilter}
              onClick={() =>
                void run(async () => {
                  if (noteForm.id) {
                    await api.updateNote(noteForm.id, {
                      title: noteForm.title,
                      body: noteForm.body,
                      tags: noteForm.tags || null,
                    });
                  } else {
                    await api.createNote(projectFilter, noteForm.title || "未命名笔记", noteForm.body, noteForm.tags || null);
                  }
                  setNoteForm({ id: "", title: "", body: "", tags: "" });
                  await refreshTab();
                  await refreshProjects();
                })
              }
            >
              {noteForm.id ? "保存修改" : "写笔记"}
            </button>
          </div>
          <div className="list-panel">
            {notes.length === 0 && <div className="muted small">该筛选下没有笔记。</div>}
            {notes.map((note) => (
              <article key={note.id} className="card list-card">
                <div className="card-head">
                  <div>
                    <h3>
                      {note.pinned ? "📌 " : ""}
                      {note.title || "未命名笔记"}
                    </h3>
                    <div className="muted small">
                      {projectName(note.projectId)} · {formatDate(note.updatedAt)}
                    </div>
                  </div>
                  <button
                    type="button"
                    className="link"
                    onClick={() =>
                      void run(async () => {
                        await api.updateNote(note.id, { pinned: !note.pinned });
                        await refreshTab();
                      })
                    }
                  >
                    {note.pinned ? "取消置顶" : "置顶"}
                  </button>
                </div>
                <div className="note-body markdown-preview">
                  <Markdown content={note.body.slice(0, 600) + (note.body.length > 600 ? "\n\n…" : "")} />
                </div>
                <div className="row">
                  <button
                    type="button"
                    className="btn ghost"
                    onClick={() => setNoteForm({ id: note.id, title: note.title, body: note.body, tags: note.tags })}
                  >
                    编辑
                  </button>
                  <button
                    type="button"
                    className="btn danger"
                    onClick={() => {
                      if (window.confirm(`删除笔记「${note.title}」？`)) {
                        void run(async () => {
                          await api.deleteNote(note.id);
                          await refreshTab();
                        });
                      }
                    }}
                  >
                    删除
                  </button>
                </div>
              </article>
            ))}
          </div>
        </div>
      )}

      {tab === "sources" && (
        <>
          <div className="import-bar">
            <input
              ref={importInputRef}
              type="file"
              accept=".ris,.bib,.bibtex,.txt"
              style={{ display: "none" }}
              onChange={(e) => {
                const file = e.target.files?.[0];
                e.target.value = "";
                if (file) void importFile(file);
              }}
            />
            <button
              type="button"
              className="btn primary small"
              disabled={importing || !projectFilter}
              onClick={() => importInputRef.current?.click()}
              title={projectFilter ? "" : "先在筛选里选择项目"}
            >
              {importing ? "导入中…" : "导入文献（RIS / BibTeX）"}
            </button>
            <span className="muted small">
              用 biblib 解析；按 DOI 去重（同项目同 DOI 只留一条）{projectFilter ? "" : "；先在筛选里选项目"}
            </span>
            {importMsg && <span className="inline-note ok">{importMsg}</span>}
          </div>
          <div className="list-panel">
          {sources.length === 0 && <div className="muted small">该筛选下没有资料。去「检索」页搜索并存入档案库。</div>}
          {sources.map((source) => (
            <article key={source.id} className={`card list-card${source.isRetracted ? " retracted" : ""}`}>
              <div className="card-head">
                <div>
                  <h3>
                    {source.isRetracted && <span className="retract-badge">已撤稿</span>}
                    {source.title}
                  </h3>
                  <div className="muted small">
                    {[source.journal, source.year, shortAuthors(source.authors)].filter(Boolean).join(" · ") || "—"}
                    {" · "}
                    {projectName(source.projectId)}
                  </div>
                </div>
                <div className="row-tight">
                  <span className="badge">{source.sourceType}</span>
                  <span className="badge">{source.license}</span>
                </div>
              </div>
              <div className="source-abstract">{source.abstractText || "（无摘要）"}</div>
              <div className="row">
                {source.url && (
                  <a className="btn ghost" href={source.url} target="_blank" rel="noreferrer noopener">
                    打开原文/落地页
                  </a>
                )}
                {source.doi && <span className="muted small">DOI {source.doi}</span>}
                <button
                  type="button"
                  className="btn danger"
                  onClick={() => {
                    if (window.confirm("从档案库删除这条资料？")) {
                      void run(async () => {
                        await api.deleteSource(source.id);
                        await refreshTab();
                        await refreshProjects();
                      });
                    }
                  }}
                >
                  删除
                </button>
              </div>
            </article>
          ))}
          </div>
        </>
      )}

      {tab === "plans" && (
        <div className="archive-grid">
          <div className="card">
            <div className="card-head">
              <h3>新建计划/待办</h3>
            </div>
            <label className="field">
              <span>标题</span>
              <input value={planForm.title} onChange={(e) => setPlanForm({ ...planForm, title: e.target.value })} />
            </label>
            <label className="field">
              <span>详情</span>
              <textarea rows={3} value={planForm.detail} onChange={(e) => setPlanForm({ ...planForm, detail: e.target.value })} />
            </label>
            <div className="row">
              <label className="field">
                <span>优先级（1 最高）</span>
                <select
                  value={planForm.priority}
                  onChange={(e) => setPlanForm({ ...planForm, priority: Number(e.target.value) })}
                >
                  {[1, 2, 3, 4, 5].map((value) => (
                    <option key={value} value={value}>
                      {value}
                    </option>
                  ))}
                </select>
              </label>
              <label className="field">
                <span>状态</span>
                <select value={planForm.status} onChange={(e) => setPlanForm({ ...planForm, status: e.target.value })}>
                  {Object.entries(PLAN_STATUS).map(([value, label]) => (
                    <option key={value} value={value}>
                      {label}
                    </option>
                  ))}
                </select>
              </label>
            </div>
            <button
              type="button"
              className="btn primary"
              disabled={busy || !projectFilter || !planForm.title.trim()}
              onClick={() =>
                void run(async () => {
                  await api.createPlan(projectFilter, planForm.title, planForm.detail, planForm.status, planForm.priority);
                  setPlanForm({ title: "", detail: "", priority: 3, status: "draft" });
                  await refreshTab();
                  await refreshProjects();
                })
              }
            >
              创建
            </button>
          </div>
          <div className="list-panel">
            {plans.length === 0 && <div className="muted small">没有计划。</div>}
            {plans.map((plan) => (
              <article key={plan.id} className="card list-card">
                <div className="card-head">
                  <div>
                    <h3>{plan.title}</h3>
                    <div className="muted small">
                      P{plan.priority} · {projectName(plan.projectId)} · 更新于 {formatDate(plan.updatedAt)}
                    </div>
                  </div>
                  <select
                    value={plan.status}
                    onChange={(e) =>
                      void run(async () => {
                        await api.updatePlan(plan.id, { status: e.target.value });
                        await refreshTab();
                      })
                    }
                  >
                    {Object.entries(PLAN_STATUS).map(([value, label]) => (
                      <option key={value} value={value}>
                        {label}
                      </option>
                    ))}
                  </select>
                </div>
                {plan.detail && <div className="note-body">{plan.detail}</div>}
                <div className="row">
                  <button
                    type="button"
                    className="btn danger"
                    onClick={() => {
                      if (window.confirm(`删除计划「${plan.title}」？`)) {
                        void run(async () => {
                          await api.deletePlan(plan.id);
                          await refreshTab();
                        });
                      }
                    }}
                  >
                    删除
                  </button>
                </div>
              </article>
            ))}
          </div>
        </div>
      )}

      {tab === "documents" && (
        <div className="archive-grid">
          <div className="list-panel">
            {documents.length === 0 && <div className="muted small">还没有策划文档。去「策划」页生成并保存。</div>}
            {documents.map((document) => (
              <article key={document.id} className="card list-card">
                <div className="card-head">
                  <div>
                    <h3>{document.title}</h3>
                    <div className="muted small">
                      {document.templateId} · v{document.version} · {formatDate(document.updatedAt)}
                    </div>
                  </div>
                  <div className="row-tight">
                    <button type="button" className="btn ghost" onClick={() => void run(async () => setSelectedDocument(await api.getDocument(document.id)))}>
                      预览
                    </button>
                    <button
                      type="button"
                      className="btn"
                      onClick={() =>
                        void run(async () => {
                          const path = await api.exportDocumentMd(document.id);
                          window.alert(`已导出 Markdown：\n${path}`);
                        })
                      }
                    >
                      导出 md
                    </button>
                    <button
                      type="button"
                      className="btn danger"
                      onClick={() => {
                        if (window.confirm(`删除文档「${document.title}」？`)) {
                          void run(async () => {
                            await api.deleteDocument(document.id);
                            if (selectedDocument?.id === document.id) setSelectedDocument(null);
                            await refreshTab();
                          });
                        }
                      }}
                    >
                      删除
                    </button>
                  </div>
                </div>
              </article>
            ))}
          </div>
          {selectedDocument && (
            <div className="card document-preview">
              <div className="card-head">
                <h3>{selectedDocument.title}</h3>
                <button type="button" className="link" onClick={() => setSelectedDocument(null)}>
                  关闭
                </button>
              </div>
              <Markdown content={selectedDocument.renderedMd} />
            </div>
          )}
        </div>
      )}
    </section>
  );
}
