// 前后端共享的数据契约（与 Rust 侧 serde 定义一一对应）
// 对齐：B1 检索层 / B2 档案库 / B3 provider+template。
// 注意：这里没有任何 API key 字段——key 只存在于 Rust 层与 Windows 凭据管理器。

// ---------------------------------------------------------------------------
// Provider（A2 / B3）
// ---------------------------------------------------------------------------

export type ProviderKind = "openai" | "anthropic";

export interface ModelInfo {
  id: string;
  name: string;
  contextWindow?: number;
  capabilities?: string[];
  default?: boolean;
}

export interface ModelOverride {
  id: string;
  name: string;
  enabled: boolean;
  source: string;
}

export interface ProviderModelList {
  provider: string;
  builtin: ModelInfo[];
  overrides: ModelOverride[];
  selected?: string | null;
}

export interface ProviderInfo {
  id: string;
  name: string;
  kind: ProviderKind;
  requiresKey: boolean;
  baseUrl: string;
  defaultBaseUrl: string;
  models: ModelInfo[];
  keyConfigured: boolean;
  customBaseUrl: boolean;
  customModels: boolean;
}

export interface AppStatus {
  version: string;
  platform: string;
  dataDir: string;
  dbPath: string;
  dbSizeBytes: number;
  schemaVersion: number;
  logPath: string;
}

export type ProviderErrorCode =
  | "AUTH_FAILED"
  | "RATE_LIMITED"
  | "INSUFFICIENT_BALANCE"
  | "TIMEOUT"
  | "CONTENT_REFUSED"
  | "UNKNOWN";

export type ErrorReason =
  | "auth_failed"
  | "insufficient_balance"
  | "rate_limited"
  | "timeout"
  | "network"
  | "server_error"
  | "content_refused"
  | "invalid_request"
  | "model_not_found"
  | "no_api_key"
  | "config_error"
  | "unsupported"
  | "cancelled"
  | "internal";

export type IpcErrorCode = ProviderErrorCode | "IPC_ERROR";

export interface AppErrorPayload {
  code: ProviderErrorCode;
  reason: ErrorReason;
  message: string;
  hint: string | null;
  detail: string | null;
  retryable: boolean;
  httpStatus: number | null;
  provider: string | null;
  model: string | null;
}

export type ChatRole = "system" | "user" | "assistant";

export interface ChatMessage {
  role: ChatRole;
  content: string;
}

export interface ChatRequest {
  providerId: string;
  model: string;
  messages: ChatMessage[];
  system?: string | null;
  temperature?: number | null;
  maxTokens?: number | null;
}

export interface TokenUsage {
  promptTokens: number;
  completionTokens: number;
  totalTokens: number;
}

export type FinishReason = "stop" | "length" | "refusal" | "tool" | "interrupted" | "error";

export type ChatEvent =
  | { type: "delta"; sequence: number; model: string; content: string }
  | { type: "done"; finishReason: FinishReason; usage: TokenUsage | null }
  | { type: "error"; error: AppErrorPayload };

export interface KeyValidationResult {
  valid: boolean;
  models: ModelInfo[];
  provider: string;
  latencyMs: number;
  error: AppErrorPayload | null;
}

// ---------------------------------------------------------------------------
// A3 会话 / 消息
// ---------------------------------------------------------------------------

export interface SessionRow {
  id: string;
  title: string;
  provider: string | null;
  model: string | null;
  projectId: string | null;
  createdAt: number;
  updatedAt: number;
  messageCount: number;
  preview: string | null;
}

export interface MessageRow {
  id: string;
  sessionId: string | null;
  projectId: string;
  role: string;
  content: string;
  model: string | null;
  inputTokens: number | null;
  outputTokens: number | null;
  status: string;
  createdAt: number;
}

export interface SessionDetail {
  session: SessionRow;
  messages: MessageRow[];
}

// ---------------------------------------------------------------------------
// M2 档案库
// ---------------------------------------------------------------------------

export interface ProjectRow {
  id: string;
  name: string;
  summary: string;
  status: string;
  color: string | null;
  tags: string;
  createdAt: number;
  updatedAt: number;
  noteCount: number;
  sourceCount: number;
  planCount: number;
  documentCount: number;
}

export interface NoteRow {
  id: string;
  projectId: string;
  title: string;
  body: string;
  noteType: string;
  tags: string;
  pinned: boolean;
  createdAt: number;
  updatedAt: number;
}

export interface SourceRow {
  id: string;
  projectId: string;
  title: string;
  authors: string;
  journal: string | null;
  year: number | null;
  doi: string | null;
  pmid: string | null;
  pmcid: string | null;
  nctId: string | null;
  url: string | null;
  sourceType: string;
  abstractText: string;
  license: string;
  isRetracted: boolean;
  fetchedAt: number | null;
  createdAt: number;
}

export interface PlanRow {
  id: string;
  projectId: string;
  title: string;
  detail: string;
  status: string;
  priority: number;
  dueAt: number | null;
  startAt: number | null;
  finishAt: number | null;
  createdAt: number;
  updatedAt: number;
}

export interface DocumentRow {
  id: string;
  projectId: string;
  templateId: string;
  title: string;
  answersJson: string;
  renderedMd: string;
  version: number;
  createdAt: number;
  updatedAt: number;
}

export interface ArchiveSearch {
  projects: ProjectRow[];
  notes: NoteRow[];
  sources: SourceRow[];
  plans: PlanRow[];
  documents: DocumentRow[];
}

export interface ArchiveStats {
  projects: number;
  notes: number;
  sources: number;
  plans: number;
  documents: number;
  sessions: number;
  messages: number;
}

// ---------------------------------------------------------------------------
// M3 检索（B1）
// ---------------------------------------------------------------------------

export type SourceId =
  | "pubmed"
  | "europepmc"
  | "clinicaltrials"
  | "openalex"
  | "crossref"
  | "arxiv"
  | "semanticscholar"
  | "dblp";

export type LicenseCode =
  | "cc0-1.0"
  | "cc-by-4.0"
  | "cc-by-nc-4.0"
  | "cc-by-nc-nd-4.0"
  | "publisher-copyright"
  | "public-domain-with-terms"
  | "unknown";

export interface SearchHit {
  source: SourceId;
  id: string;
  title: string;
  year: number | null;
  url: string;
  snippet: string;
  retrievedAt: string;
  license: LicenseCode;
}

export interface HitSidecar {
  hitId: string;
  clusterId: string;
  doi?: string;
  pmid?: string;
  pmcid?: string;
  nctId?: string;
  authorsShort?: string;
  journal?: string;
  citationCount?: number;
  isRetracted?: boolean;
  licenseRaw?: string;
  licenseInferred?: boolean;
  dataLicense?: string;
}

export interface SearchQuery {
  text: string;
  expanded?: string[];
  dateFrom?: string | null;
  dateTo?: string | null;
  limitPerSource?: number | null;
}

export type SourceState =
  | "ok"
  | "empty"
  | "partial"
  | "timeout"
  | "rate_limited"
  | "auth_required"
  | "schema_changed"
  | "network_error"
  | "circuit_open"
  | "enrich";

export interface SourceStatus {
  source: SourceId;
  state: SourceState;
  hits: number;
  hitsKnown: boolean;
  returned: number;
  attempts: number;
  elapsedMs: number;
  httpStatus?: number;
  retryAfterSec?: number;
  note?: string;
  cached?: boolean;
  cachedAt?: string;
  mode: string;
}

export interface Cluster {
  clusterId: string;
  hitIds: string[];
}

export interface SearchOutcome {
  query: SearchQuery;
  executedAt: string;
  effectiveQuery: Record<string, string>;
  hits: SearchHit[];
  sidecars: HitSidecar[];
  clusters: Cluster[];
  coverage: SourceStatus[];
  rawCount: number;
  clusterCount: number;
}

export type NotSearchedReason =
  | "paywall"
  | "institution_auth"
  | "api_key_missing"
  | "not_in_mvp"
  | "auth_required"
  | "failed_this_run";

export interface NotSearched {
  name: string;
  reason: NotSearchedReason;
  whatItWouldAdd: string;
  howToEnable: string;
  requiresCost?: boolean;
}

export interface ClosestItem {
  rank: number;
  hit: SearchHit;
  why: string[];
  unlike: string;
}

export interface CoverageRow {
  source: SourceId;
  sourceLabel: string;
  state: SourceState;
  hits: number;
  hitsKnown: boolean;
  returned: number;
  elapsedMs: number;
  effectiveQuery: string;
  retryAfterSec?: number;
  note?: string;
  mode: string;
}

export interface ReportTotals {
  rawCount: number;
  clusterCount: number;
  bySource: Record<string, number>;
}

export interface EvidenceReport {
  schemaVersion: string;
  generatedAt: string;
  query: SearchQuery;
  coverage: CoverageRow[];
  totals: ReportTotals;
  closest: ClosestItem[];
  conclusion: null;
  notSearched: NotSearched[];
  gaps: string[];
}

export interface SearchRunResult {
  outcome: SearchOutcome;
  report: EvidenceReport;
  markdown: string;
}

export interface SearchConfig {
  tool: string;
  email: string;
  openalexConfigured: boolean;
}

// ---------------------------------------------------------------------------
// M4 策划模板（B3）
// ---------------------------------------------------------------------------

export type TemplateFieldType = "text" | "textarea" | "string-list" | "stage-list";
export type DowngradeMode = "ask" | "default" | "blank";

export interface TimelineStage {
  stage: string;
  duration: string;
  milestone: string;
}

export interface TemplateField {
  key: string;
  label: string;
  type: TemplateFieldType;
  required: boolean;
  placeholder: string;
  help: string;
  default: string | string[] | TimelineStage[];
  skipWhen: string;
  downgrade: DowngradeMode;
  itemSchema?: Record<string, string>;
}

export interface TemplateAnswer {
  title: string;
  summary: string;
  problem: string;
  status: string;
  hypothesis: string;
  mechanism: string;
  validation: string;
  risk: string;
  resources: string[];
  timeline: TimelineStage[];
  references: string[];
  [key: string]: unknown;
}

export interface ProposalTemplate {
  id: string;
  name: string;
  version: string;
  description: string;
  fields: TemplateField[];
  emptyAnswer: TemplateAnswer;
}

// ---------------------------------------------------------------------------
// 接入层 v3
// ---------------------------------------------------------------------------

export type IntegrationKind = "free" | "paid" | "auth" | "import";
export type CredentialType = "none" | "api_key" | "proxy" | "institution" | "import";
export type IntegrationStatus =
  | "ready"
  | "needs_credential"
  | "disabled"
  | "apply_only"
  | "credential_saved"
  | "import_ready";

export interface IntegrationInfo {
  id: string;
  name: string;
  kind: IntegrationKind;
  description: string;
  applyUrl: string | null;
  credential: CredentialType;
  credentialConfigured: boolean;
  adapterReady: boolean;
  enabled: boolean;
  status: IntegrationStatus;
  testable: boolean;
}

export interface IntegrationTestResult {
  ok: boolean;
  message: string;
  latencyMs?: number;
  detail?: string | null;
}

export interface ImportBibliographyResult {
  format: string;
  encoding: string;
  parsed: number;
  inserted: number;
  duplicates: number;
  skipped: number;
}