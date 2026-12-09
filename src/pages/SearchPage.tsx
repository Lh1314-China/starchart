import { useEffect, useState } from "react";
import ErrorBanner from "../components/ErrorBanner";
import Markdown from "../components/Markdown";
import { api, IpcError, toIpcError } from "../lib/ipc";
import type {
  IntegrationInfo,
  ProjectRow,
  SearchConfig,
  SearchRunResult,
  SourceId,
  SourceState,
} from "../types";

const SOURCES: { id: SourceId; label: string }[] = [
  { id: "pubmed", label: "PubMed" },
  { id: "europepmc", label: "Europe PMC" },
  { id: "clinicaltrials", label: "ClinicalTrials.gov" },
  { id: "openalex", label: "OpenAlex" },
];

// 接入层 v3：扩展免费源（启停由接入页控制）
const EXTENDED_SOURCES: { id: SourceId; label: string }[] = [
  { id: "crossref", label: "Crossref" },
  { id: "arxiv", label: "arXiv" },
  { id: "semanticscholar", label: "Semantic Scholar" },
  { id: "dblp", label: "DBLP" },
];

const STATE_LABEL: Record<SourceState, string> = {
  ok: "正常",
  empty: "该源 0 条",
  partial: "部分结果",
  timeout: "超时",
  rate_limited: "被限流",
  auth_required: "需要 key",
  schema_changed: "接口结构变化",
  network_error: "网络不可达",
  circuit_open: "已暂停该源",
  enrich: "仅补字段",
};

const STATE_CLASS: Record<SourceState, string> = {
  ok: "state-ok",
  empty: "state-muted",
  partial: "state-warn",
  timeout: "state-warn",
  rate_limited: "state-warn",
  auth_required: "state-warn",
  schema_changed: "state-warn",
  network_error: "state-error",
  circuit_open: "state-error",
  enrich: "state-muted",
};

const REASON_LABEL: Record<string, string> = {
  paywall: "需订阅",
  institution_auth: "需机构授权",
  api_key_missing: "免费 key 未配置",
  not_in_mvp: "免费但本期未接入",
  auth_required: "需授权（本次未查成）",
  failed_this_run: "本次未查成",
};

const SOURCE_LABEL: Record<string, string> = {
  pubmed: "PubMed",
  europepmc: "Europe PMC",
  clinicaltrials: "ClinicalTrials.gov",
  openalex: "OpenAlex",
};

export default function SearchPage() {
  const [config, setConfig] = useState<SearchConfig | null>(null);
  const [toolInput, setToolInput] = useState("starchart");
  const [emailInput, setEmailInput] = useState("");
  const [openalexInput, setOpenalexInput] = useState("");
  const [showConfig, setShowConfig] = useState(false);
  const [query, setQuery] = useState("");
  const [selectedSources, setSelectedSources] = useState<SourceId[]>(SOURCES.map((source) => source.id));
  const [limit, setLimit] = useState(20);
  const [result, setResult] = useState<SearchRunResult | null>(null);
  const [projects, setProjects] = useState<ProjectRow[]>([]);
  const [projectId, setProjectId] = useState("");
  const [busy, setBusy] = useState(false);
  const [saveNote, setSaveNote] = useState("");
  const [error, setError] = useState<IpcError | null>(null);
  const [integrations, setIntegrations] = useState<IntegrationInfo[]>([]);

  useEffect(() => {
    void (async () => {
      try {
        const [configValue, projectRows, integrationRows] = await Promise.all([
          api.getSearchConfig(),
          api.listProjects(),
          api.listIntegrations(),
        ]);
        setIntegrations(integrationRows);
        setConfig(configValue);
        setToolInput(configValue.tool);
        setEmailInput(configValue.email);
        setProjects(projectRows);
        if (projectRows.length > 0) setProjectId(projectRows[0].id);
      } catch (err) {
        setError(toIpcError(err));
      }
    })();
  }, []);

  const toggleSource = (source: SourceId) => {
    setSelectedSources((prev) =>
      prev.includes(source) ? prev.filter((item) => item !== source) : [...prev, source],
    );
  };

  const runSearch = async () => {
    if (!query.trim()) return;
    setBusy(true);
    setError(null);
    setSaveNote("");
    try {
      const value = await api.searchRun(
        { text: query.trim(), limitPerSource: limit },
        selectedSources.length > 0 ? selectedSources : SOURCES.map((source) => source.id),
      );
      setResult(value);
      await api.listProjects().then((rows) => {
        setProjects(rows);
        if (!projectId && rows.length > 0) setProjectId(rows[0].id);
      });
    } catch (err) {
      setError(toIpcError(err));
    } finally {
      setBusy(false);
    }
  };

  const saveHits = async () => {
    if (!result || !projectId) return;
    setBusy(true);
    setError(null);
    try {
      const inserted = await api.saveSearchHits(projectId, result.outcome.hits, result.outcome.sidecars);
      setSaveNote(`已存入档案库：新增 ${inserted} 条（同 DOI 已存在的会跳过）`);
    } catch (err) {
      setError(toIpcError(err));
    } finally {
      setBusy(false);
    }
  };

  const saveConfig = async () => {
    setBusy(true);
    setError(null);
    try {
      await api.saveSearchConfig(toolInput, emailInput);
      if (openalexInput.trim().length > 0) {
        await api.saveOpenalexKey(openalexInput.trim());
        setOpenalexInput("");
      }
      const value = await api.getSearchConfig();
      setConfig(value);
      setToolInput(value.tool);
      setEmailInput(value.email);
    } catch (err) {
      setError(toIpcError(err));
    } finally {
      setBusy(false);
    }
  };

  const deleteOpenalexKey = async () => {
    setBusy(true);
    try {
      await api.deleteOpenalexKey();
      setConfig(await api.getSearchConfig());
    } catch (err) {
      setError(toIpcError(err));
    } finally {
      setBusy(false);
    }
  };

  const sidecarFor = (hitId: string) => result?.outcome.sidecars.find((sidecar) => sidecar.hitId === hitId);
  const hitClusters = new Map<string, number>();
  if (result) {
    for (const cluster of result.outcome.clusters) {
      for (const hitId of cluster.hitIds) hitClusters.set(hitId, cluster.hitIds.length);
    }
  }

  return (
    <section className="page search-page">
      <header className="page-head search-head">
        <h1>检索</h1>
        <div className="muted small">
          四源聚合：只给证据，不替你下结论（conclusion 恒为 null）
        </div>
        <button type="button" className="btn ghost" onClick={() => setShowConfig((value) => !value)}>
          {showConfig ? "收起检索配置" : "检索配置"}
        </button>
      </header>

      {error && <ErrorBanner error={error} onDismiss={() => setError(null)} />}

      {showConfig && (
        <div className="card">
          <div className="card-head">
            <h3>检索配置</h3>
            <span className="muted small">OpenAlex key 存在 Windows 凭据管理器，不进日志/数据库</span>
          </div>
          <div className="row">
            <label className="field grow">
              <span>NCBI tool 标识</span>
              <input value={toolInput} onChange={(e) => setToolInput(e.target.value)} />
            </label>
            <label className="field grow">
              <span>NCBI 联系邮箱（建议填真实邮箱）</span>
              <input value={emailInput} onChange={(e) => setEmailInput(e.target.value)} placeholder="you@example.com" />
            </label>
          </div>
          <div className="row">
            <label className="field grow">
              <span>OpenAlex key（可选；不填则只做 enrich，不计入检索命中）</span>
              <input
                type="password"
                value={openalexInput}
                onChange={(e) => setOpenalexInput(e.target.value)}
                placeholder={config?.openalexConfigured ? "已配置，如需更换请重新输入" : "粘贴 OpenAlex 免费 key"}
              />
            </label>
            <button type="button" className="btn primary" onClick={() => void saveConfig()} disabled={busy}>
              保存配置
            </button>
            <button
              type="button"
              className="btn ghost"
              onClick={() => void deleteOpenalexKey()}
              disabled={busy || !config?.openalexConfigured}
            >
              删除 OpenAlex key
            </button>
          </div>
          <div className="muted small">
            OpenAlex：{config?.openalexConfigured ? "已配置（参与检索计数）" : "未配置（enrich-only，不参与计数）"}
          </div>
        </div>
      )}

      <div className="card search-form">
        <label className="field">
          <span>检索式（自然语言或 PubMed 语法都行）</span>
          <textarea
            rows={3}
            value={query}
            placeholder="例：PD-1 inhibitor resistance non-small cell lung cancer"
            onChange={(e) => setQuery(e.target.value)}
          />
        </label>
        <div className="row search-row">
          {SOURCES.map((source) => (
            <label key={source.id} className="check">
              <input
                type="checkbox"
                checked={selectedSources.includes(source.id)}
                onChange={() => toggleSource(source.id)}
              />
              <span>{source.label}</span>
            </label>
          ))}
          {EXTENDED_SOURCES.map((source) => {
            const integration = integrations.find((item) => item.id === source.id);
            const available = integration ? integration.enabled : true;
            return (
              <label key={source.id} className={`check${available ? "" : " check-disabled"}`} title={available ? "" : "已在接入页停用"}>
                <input
                  type="checkbox"
                  disabled={!available}
                  checked={selectedSources.includes(source.id)}
                  onChange={() => toggleSource(source.id)}
                />
                <span>{source.label}</span>
              </label>
            );
          })}
          <label className="field">
            <span>每源条数</span>
            <select value={limit} onChange={(e) => setLimit(Number(e.target.value))}>
              {[5, 10, 20, 30].map((value) => (
                <option key={value} value={value}>
                  {value}
                </option>
              ))}
            </select>
          </label>
          <button type="button" className="btn primary" onClick={() => void runSearch()} disabled={busy || !query.trim()}>
            {busy ? "检索中…" : "开始检索"}
          </button>
        </div>
      </div>

      {result && (
        <>
          <div className="search-summary">
            <div className="stat">
              <div className="stat-value">{result.report.totals.rawCount}</div>
              <div className="stat-label">各源合计命中</div>
            </div>
            <div className="stat">
              <div className="stat-value">{result.report.totals.clusterCount}</div>
              <div className="stat-label">合并后篇数</div>
            </div>
            <div className="stat">
              <div className="stat-value">{result.report.closest.length}</div>
              <div className="stat-label">最接近证据</div>
            </div>
            <div className="stat">
              <div className="stat-value">{result.report.notSearched.length}</div>
              <div className="stat-label">未查源</div>
            </div>
            <div className="grow" />
            {projects.length > 0 && (
              <div className="row save-hits">
                <select value={projectId} onChange={(e) => setProjectId(e.target.value)}>
                  {projects.map((project) => (
                    <option key={project.id} value={project.id}>
                      {project.name}
                    </option>
                  ))}
                </select>
                <button type="button" className="btn" onClick={() => void saveHits()} disabled={busy || !projectId}>
                  把结果存入档案库
                </button>
              </div>
            )}
          </div>
          {saveNote && <div className="inline-note ok">{saveNote}</div>}

          <div className="card">
            <div className="card-head">
              <h3>覆盖情况（数字全部来自各源回报，不重新数）</h3>
            </div>
            <table className="coverage-table">
              <thead>
                <tr>
                  <th>源</th>
                  <th>状态</th>
                  <th>命中</th>
                  <th>取回</th>
                  <th>用时</th>
                  <th>备注</th>
                </tr>
              </thead>
              <tbody>
                {result.report.coverage.map((row) => (
                  <tr key={row.source}>
                    <td>{row.sourceLabel}</td>
                    <td>
                      <span className={`state-pill ${STATE_CLASS[row.state]}`}>{STATE_LABEL[row.state]}</span>
                      {row.mode === "loose" && (
                        <span className="state-pill state-warn loose-pill">宽松模式（去掉低权重概念）</span>
                      )}
                    </td>
                    <td>{row.hitsKnown ? row.hits : "—"}</td>
                    <td>{row.returned}</td>
                    <td>{row.elapsedMs}ms</td>
                    <td className="muted small">{row.note ?? row.effectiveQuery ?? ""}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>

          <div className="card">
            <div className="card-head">
              <h3>最接近的 {result.report.closest.length} 条</h3>
              <span className="muted small">只给证据与「像/不像」，判断留给你</span>
            </div>
            {result.report.closest.length === 0 && <div className="muted small">没有可展示的证据条目。</div>}
            {result.report.closest.map((item) => (
              <article key={item.hit.id} className={`closest-card${sidecarFor(item.hit.id)?.isRetracted ? " retracted" : ""}`}>
                <div className="closest-rank">#{item.rank}</div>
                <div className="closest-main">
                  <h4>
                    {sidecarFor(item.hit.id)?.isRetracted && <span className="retract-badge">已撤稿</span>}
                    {item.hit.title}
                  </h4>
                  <div className="muted small">
                    {SOURCE_LABEL[item.hit.source]} · {item.hit.year ?? "年份未知"} · {item.hit.license}
                    {sidecarFor(item.hit.id)?.journal ? ` · ${sidecarFor(item.hit.id)?.journal}` : ""}
                  </div>
                  <div className="snippet">{item.hit.snippet}</div>
                  <div className="why">
                    <span className="muted small">像在哪：</span>
                    <ul>
                      {item.why.map((reason) => (
                        <li key={reason}>{reason}</li>
                      ))}
                    </ul>
                    <span className="muted small">不像在哪：</span> {item.unlike}
                  </div>
                  <a href={item.hit.url} target="_blank" rel="noreferrer noopener" className="link">
                    打开原文/落地页 ↗
                  </a>
                </div>
              </article>
            ))}
          </div>

          <div className="card">
            <div className="card-head">
              <h3>全部结果（{result.outcome.hits.length} 条）</h3>
            </div>
            {result.outcome.hits.map((hit) => {
              const sidecar = sidecarFor(hit.id);
              const clusterSize = hitClusters.get(hit.id) ?? 1;
              return (
                <article key={hit.id} className={`hit-row${sidecar?.isRetracted ? " retracted" : ""}`}>
                  <div className="hit-top">
                    <span className="badge">{SOURCE_LABEL[hit.source]}</span>
                    <span className="badge">{hit.license}</span>
                    {sidecar?.isRetracted && <span className="retract-badge">已撤稿</span>}
                    {clusterSize > 1 && <span className="badge">多源合并 ×{clusterSize}</span>}
                    <a href={hit.url} target="_blank" rel="noreferrer noopener" className="hit-title">
                      {hit.title}
                    </a>
                  </div>
                  <div className="muted small">
                    {hit.year ?? "年份未知"}
                    {sidecar?.journal ? ` · ${sidecar.journal}` : ""}
                    {sidecar?.citationCount != null ? ` · 被引 ${sidecar.citationCount}` : ""}
                    {sidecar?.doi ? ` · DOI ${sidecar.doi}` : ""}
                    {sidecar?.pmid ? ` · PMID ${sidecar.pmid}` : ""}
                  </div>
                  <div className="snippet">{hit.snippet}</div>
                </article>
              );
            })}
          </div>

          <div className="card">
            <div className="card-head">
              <h3>没查的源（{result.report.notSearched.length}）</h3>
              <span className="muted small">缺什么、怎么补，写清楚</span>
            </div>
            {result.report.notSearched.map((item) => (
              <div key={`${item.name}-${item.reason}`} className="not-searched">
                <strong>{item.name}</strong>
                <span className="muted small">（{REASON_LABEL[item.reason] ?? item.reason}）</span>
                <div className="muted small">{item.whatItWouldAdd}</div>
                <div className="muted small">开通方式：{item.howToEnable}</div>
              </div>
            ))}
          </div>

          <details className="card evidence-details">
            <summary>证据清单 Markdown（可直接复制到策划书）</summary>
            <Markdown content={result.markdown} />
          </details>
        </>
      )}
    </section>
  );
}
