import { Channel, invoke } from "@tauri-apps/api/core";
import type {
  AppErrorPayload,
  AppStatus,
  ArchiveSearch,
  ArchiveStats,
  ChatEvent,
  ChatRequest,
  DocumentRow,
  EvidenceReport,
  HitSidecar,
  KeyValidationResult,
  ModelInfo,
  NoteRow,
  PlanRow,
  ProjectRow,
  ProviderInfo,
  ProviderModelList,
  IntegrationInfo,
  IntegrationTestResult,
  ImportBibliographyResult,
  SearchConfig,
  SearchHit,
  SearchQuery,
  SearchRunResult,
  SessionDetail,
  SessionRow,
  SourceRow,
} from "../types";

/** 统一错误类型：把 Rust 侧 AppError 转成可展示、可分类的 JS 错误。 */
export class IpcError extends Error {
  readonly code: string;
  readonly reason: string;
  readonly hint: string | null;
  readonly detail: string | null;
  readonly retryable: boolean;
  readonly httpStatus: number | null;
  readonly provider: string | null;
  readonly model: string | null;

  constructor(payload: {
    code: string;
    reason?: string;
    message: string;
    hint?: string | null;
    detail?: string | null;
    retryable?: boolean;
    httpStatus?: number | null;
    provider?: string | null;
    model?: string | null;
  }) {
    super(payload.message);
    this.name = "IpcError";
    this.code = payload.code;
    this.reason = payload.reason ?? "internal";
    this.hint = payload.hint ?? null;
    this.detail = payload.detail ?? null;
    this.retryable = payload.retryable ?? false;
    this.httpStatus = payload.httpStatus ?? null;
    this.provider = payload.provider ?? null;
    this.model = payload.model ?? null;
  }
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

function isAppErrorPayload(value: unknown): value is AppErrorPayload {
  return (
    isRecord(value) &&
    typeof value.code === "string" &&
    typeof value.message === "string" &&
    typeof value.retryable === "boolean"
  );
}

/** 不静默吞异常：任何失败都必须转成带 code/message 的 IpcError 抛给界面。 */
export function toIpcError(error: unknown): IpcError {
  if (error instanceof IpcError) return error;
  if (isAppErrorPayload(error)) {
    return new IpcError({
      code: error.code,
      reason: error.reason,
      message: error.message,
      hint: error.hint,
      detail: error.detail,
      retryable: error.retryable,
      httpStatus: error.httpStatus,
      provider: error.provider,
      model: error.model,
    });
  }
  if (typeof error === "string") {
    return new IpcError({ code: "IPC_ERROR", message: error });
  }
  if (error instanceof Error) {
    return new IpcError({ code: "IPC_ERROR", message: error.message });
  }
  return new IpcError({ code: "IPC_ERROR", message: "未知错误：IPC 调用失败" });
}

export const api = {
  // ---- A1/A2 ----
  getAppStatus(): Promise<AppStatus> {
    return invoke<AppStatus>("get_app_status");
  },
  listProviders(): Promise<ProviderInfo[]> {
    return invoke<ProviderInfo[]>("list_providers");
  },
  listModels(providerId: string): Promise<ProviderModelList> {
    return invoke<ProviderModelList>("list_models", { providerId });
  },
  setApiKey(providerId: string, apiKey: string): Promise<void> {
    return invoke<void>("set_api_key", { providerId, apiKey });
  },
  deleteApiKey(providerId: string): Promise<void> {
    return invoke<void>("delete_api_key", { providerId });
  },
  setProviderBaseUrl(providerId: string, baseUrl: string | null): Promise<void> {
    return invoke<void>("set_provider_base_url", { providerId, baseUrl });
  },
  setProviderModels(providerId: string, models: ModelInfo[] | null): Promise<void> {
    return invoke<void>("set_provider_models", { providerId, models });
  },
  validateKey(providerId: string, model?: string | null): Promise<KeyValidationResult> {
    return invoke<KeyValidationResult>("validate_key", { providerId, model: model ?? null });
  },
  chatStream(
    req: ChatRequest,
    requestId: string,
    sessionId: string | null,
    onEvent: (event: ChatEvent) => void,
  ): Promise<void> {
    const channel = new Channel<ChatEvent>();
    channel.onmessage = onEvent;
    return invoke<void>("chat_stream", { req, requestId, sessionId, onEvent: channel });
  },
  cancelChat(requestId: string): Promise<void> {
    return invoke<void>("cancel_chat", { requestId });
  },
  readLogTail(lines: number): Promise<string> {
    return invoke<string>("read_log_tail", { lines });
  },

  // ---- A3 会话 ----
  listSessions(search?: string | null): Promise<SessionRow[]> {
    return invoke<SessionRow[]>("list_sessions", { search: search ?? null });
  },
  createSession(title?: string | null, provider?: string | null, model?: string | null): Promise<SessionRow> {
    return invoke<SessionRow>("create_session", {
      title: title ?? null,
      provider: provider ?? null,
      model: model ?? null,
    });
  },
  renameSession(sessionId: string, title: string): Promise<void> {
    return invoke<void>("rename_session", { sessionId, title });
  },
  deleteSession(sessionId: string): Promise<void> {
    return invoke<void>("delete_session", { sessionId });
  },
  loadSession(sessionId: string): Promise<SessionDetail> {
    return invoke<SessionDetail>("load_session", { sessionId });
  },

  // ---- M2 档案库 ----
  listProjects(search?: string | null): Promise<ProjectRow[]> {
    return invoke<ProjectRow[]>("list_projects", { search: search ?? null });
  },
  createProject(name: string, summary?: string | null): Promise<ProjectRow> {
    return invoke<ProjectRow>("create_project", { name, summary: summary ?? null });
  },
  updateProject(
    projectId: string,
    patch: { name?: string | null; summary?: string | null; status?: string | null; color?: string | null },
  ): Promise<void> {
    return invoke<void>("update_project", {
      projectId,
      name: patch.name ?? null,
      summary: patch.summary ?? null,
      status: patch.status ?? null,
      color: patch.color ?? null,
    });
  },
  deleteProject(projectId: string): Promise<void> {
    return invoke<void>("delete_project", { projectId });
  },
  ensureDefaultProject(): Promise<string> {
    return invoke<string>("ensure_default_project");
  },
  listNotes(projectId?: string | null, search?: string | null): Promise<NoteRow[]> {
    return invoke<NoteRow[]>("list_notes", { projectId: projectId ?? null, search: search ?? null });
  },
  createNote(projectId: string, title: string, body: string, tags?: string | null): Promise<string> {
    return invoke<string>("create_note", { projectId, title, body, tags: tags ?? null });
  },
  updateNote(
    noteId: string,
    patch: { title?: string | null; body?: string | null; tags?: string | null; pinned?: boolean | null },
  ): Promise<void> {
    return invoke<void>("update_note", {
      noteId,
      title: patch.title ?? null,
      body: patch.body ?? null,
      tags: patch.tags ?? null,
      pinned: patch.pinned ?? null,
    });
  },
  deleteNote(noteId: string): Promise<void> {
    return invoke<void>("delete_note", { noteId });
  },
  listSources(projectId?: string | null, search?: string | null): Promise<SourceRow[]> {
    return invoke<SourceRow[]>("list_sources", { projectId: projectId ?? null, search: search ?? null });
  },
  deleteSource(sourceId: string): Promise<void> {
    return invoke<void>("delete_source", { sourceId });
  },
  listPlans(projectId?: string | null, status?: string | null): Promise<PlanRow[]> {
    return invoke<PlanRow[]>("list_plans", { projectId: projectId ?? null, status: status ?? null });
  },
  createPlan(
    projectId: string,
    title: string,
    detail?: string | null,
    status?: string | null,
    priority?: number | null,
  ): Promise<string> {
    return invoke<string>("create_plan", {
      projectId,
      title,
      detail: detail ?? null,
      status: status ?? null,
      priority: priority ?? null,
    });
  },
  updatePlan(
    planId: string,
    patch: { title?: string | null; detail?: string | null; status?: string | null; priority?: number | null },
  ): Promise<void> {
    return invoke<void>("update_plan", {
      planId,
      title: patch.title ?? null,
      detail: patch.detail ?? null,
      status: patch.status ?? null,
      priority: patch.priority ?? null,
    });
  },
  deletePlan(planId: string): Promise<void> {
    return invoke<void>("delete_plan", { planId });
  },
  listDocuments(projectId?: string | null): Promise<DocumentRow[]> {
    return invoke<DocumentRow[]>("list_documents", { projectId: projectId ?? null });
  },
  getDocument(documentId: string): Promise<DocumentRow | null> {
    return invoke<DocumentRow | null>("get_document", { documentId });
  },
  saveDocument(
    projectId: string,
    templateId: string,
    title: string,
    answersJson: string,
    renderedMd: string,
  ): Promise<string> {
    return invoke<string>("save_document", { projectId, templateId, title, answersJson, renderedMd });
  },
  updateDocument(
    documentId: string,
    patch: { title?: string | null; answersJson?: string | null; renderedMd?: string | null },
  ): Promise<void> {
    return invoke<void>("update_document", {
      documentId,
      title: patch.title ?? null,
      answersJson: patch.answersJson ?? null,
      renderedMd: patch.renderedMd ?? null,
    });
  },
  deleteDocument(documentId: string): Promise<void> {
    return invoke<void>("delete_document", { documentId });
  },
  exportDocumentMd(documentId: string): Promise<string> {
    return invoke<string>("export_document_md", { documentId });
  },
  archiveSearch(query: string): Promise<ArchiveSearch> {
    return invoke<ArchiveSearch>("archive_search", { query });
  },
  archiveStats(): Promise<ArchiveStats> {
    return invoke<ArchiveStats>("archive_stats");
  },

  // ---- M3 检索 ----
  searchRun(query: SearchQuery, sources?: string[] | null): Promise<SearchRunResult> {
    return invoke<SearchRunResult>("search_run", { query, sources: sources ?? null });
  },
  saveSearchHits(projectId: string, hits: SearchHit[], sidecars: HitSidecar[]): Promise<number> {
    return invoke<number>("save_search_hits", { projectId, hits, sidecars });
  },
  getSearchConfig(): Promise<SearchConfig> {
    return invoke<SearchConfig>("get_search_config");
  },
  saveSearchConfig(tool?: string | null, email?: string | null): Promise<void> {
    return invoke<void>("save_search_config", { tool: tool ?? null, email: email ?? null });
  },
  saveOpenalexKey(apiKey: string): Promise<void> {
    return invoke<void>("save_openalex_key", { apiKey });
  },
  deleteOpenalexKey(): Promise<void> {
    return invoke<void>("delete_openalex_key");
  },

  // ---- 接入层 v3 ----
  listIntegrations(): Promise<IntegrationInfo[]> {
    return invoke<IntegrationInfo[]>("list_integrations");
  },
  setIntegrationEnabled(id: string, enabled: boolean): Promise<void> {
    return invoke<void>("set_integration_enabled", { id, enabled });
  },
  saveIntegrationKey(id: string, apiKey: string): Promise<void> {
    return invoke<void>("save_integration_key", { id, apiKey });
  },
  deleteIntegrationKey(id: string): Promise<void> {
    return invoke<void>("delete_integration_key", { id });
  },
  testIntegration(id: string): Promise<IntegrationTestResult> {
    return invoke<IntegrationTestResult>("test_integration", { id });
  },
  importBibliography(projectId: string, bytes: number[]): Promise<ImportBibliographyResult> {
    return invoke<ImportBibliographyResult>("import_bibliography", { projectId, bytes });
  },
};

export type { EvidenceReport };
