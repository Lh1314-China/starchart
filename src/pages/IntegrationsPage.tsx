import { useCallback, useEffect, useState } from "react";
import ErrorBanner from "../components/ErrorBanner";
import { api, IpcError, toIpcError } from "../lib/ipc";
import type { IntegrationInfo, IntegrationTestResult } from "../types";

interface Props {
  onOpenArchive: () => void;
}

const KIND_LABEL: Record<string, string> = {
  free: "免费",
  paid: "付费",
  auth: "机构授权",
  import: "本地导入",
};

const CREDENTIAL_LABEL: Record<string, string> = {
  none: "无需凭据",
  api_key: "API key",
  proxy: "代理 / 机构凭据",
  institution: "机构账号 / IP 授权",
  import: "本地文件",
};

const STATUS_LABEL: Record<string, string> = {
  ready: "就绪",
  needs_credential: "待填凭据",
  disabled: "已停用",
  apply_only: "待申请",
  credential_saved: "凭据已存（适配器未接）",
  import_ready: "可用",
};

const STATUS_CLASS: Record<string, string> = {
  ready: "state-ok",
  needs_credential: "state-warn",
  disabled: "state-muted",
  apply_only: "state-muted",
  credential_saved: "state-warn",
  import_ready: "state-ok",
};

export default function IntegrationsPage({ onOpenArchive }: Props) {
  const [items, setItems] = useState<IntegrationInfo[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<IpcError | null>(null);
  const [keyDrafts, setKeyDrafts] = useState<Record<string, string>>({});
  const [busy, setBusy] = useState<string | null>(null);
  const [tests, setTests] = useState<Record<string, IntegrationTestResult>>({});
  const [note, setNote] = useState<string | null>(null);

  const refresh = useCallback(async () => {
    setLoading(true);
    try {
      setItems(await api.listIntegrations());
      setError(null);
    } catch (err) {
      setError(toIpcError(err));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  const run = async (id: string, action: () => Promise<void>) => {
    setBusy(id);
    setError(null);
    setNote(null);
    try {
      await action();
    } catch (err) {
      setError(toIpcError(err));
    } finally {
      setBusy(null);
    }
  };

  const saveKey = (item: IntegrationInfo) =>
    run(item.id, async () => {
      const draft = keyDrafts[item.id]?.trim() ?? "";
      if (!draft) {
        setNote("请先粘贴 key/凭据");
        return;
      }
      await api.saveIntegrationKey(item.id, draft);
      setKeyDrafts((prev) => ({ ...prev, [item.id]: "" }));
      setNote(`${item.name}：凭据已保存到 Windows 凭据管理器（日志/前端不落明文）`);
      await refresh();
    });

  const deleteKey = (item: IntegrationInfo) =>
    run(item.id, async () => {
      await api.deleteIntegrationKey(item.id);
      setNote(`${item.name}：凭据已删除`);
      await refresh();
    });

  const test = (item: IntegrationInfo) =>
    run(item.id, async () => {
      const result = await api.testIntegration(item.id);
      setTests((prev) => ({ ...prev, [item.id]: result }));
    });

  const toggle = (item: IntegrationInfo) =>
    run(item.id, async () => {
      await api.setIntegrationEnabled(item.id, !item.enabled);
      await refresh();
    });

  const free = items.filter((item) => item.kind === "free");
  const gated = items.filter((item) => item.kind === "paid" || item.kind === "auth");
  const imports = items.filter((item) => item.kind === "import");
  const readyCount = free.filter((item) => item.status === "ready").length;
  const credentialCount = items.filter((item) => item.credentialConfigured).length;

  return (
    <section className="page integrations-page">
      <header className="page-head integrations-head">
        <h1>接入</h1>
        <div className="muted small">
          免费源开箱即用；付费/授权源先登记申请与凭据，适配器后续接入。凭据只存 Windows 凭据管理器。
        </div>
        <button type="button" className="btn ghost" onClick={() => void refresh()} disabled={loading}>
          刷新
        </button>
      </header>

      {error && <ErrorBanner error={error} onDismiss={() => setError(null)} />}
      {note && <div className="inline-note ok">{note}</div>}

      <div className="integration-summary">
        <span>免费源就绪 {readyCount}/{free.length}</span>
        <span>已保存凭据 {credentialCount} 项</span>
        <span>付费/授权待接 {gated.length} 项</span>
      </div>

      <h2 className="section-title">免费源（已接入检索）</h2>
      <div className="integration-grid">
        {free.map((item) => (
          <article key={item.id} className={`card integration-card${item.enabled ? "" : " disabled"}`}>
            <header className="integration-head">
              <div>
                <h3>
                  {item.name}
                  <span className="pill pill-free">{KIND_LABEL[item.kind]}</span>
                </h3>
                <div className={`state-pill ${STATUS_CLASS[item.status] ?? "state-muted"}`}>
                  {STATUS_LABEL[item.status] ?? item.status}
                </div>
              </div>
              <label className="switch" title={item.enabled ? "停用后检索页不再展示" : "启用"}>
                <input type="checkbox" checked={item.enabled} disabled={busy === item.id} onChange={() => void toggle(item)} />
                <span>{item.enabled ? "启用" : "停用"}</span>
              </label>
            </header>
            <p className="integration-desc">{item.description}</p>
            <div className="integration-meta">
              <span>凭据：{CREDENTIAL_LABEL[item.credential] ?? item.credential}</span>
              {item.applyUrl && (
                <a href={item.applyUrl} target="_blank" rel="noreferrer noopener" className="link">
                  文档/申请入口 ↗
                </a>
              )}
            </div>
            {item.credential !== "none" && (
              <div className="credential-row">
                <input
                  type="password"
                  autoComplete="off"
                  value={keyDrafts[item.id] ?? ""}
                  placeholder={item.credentialConfigured ? "已保存，如需更换请重新输入" : "粘贴 key（可选，不填走公共限流）"}
                  onChange={(e) => setKeyDrafts((prev) => ({ ...prev, [item.id]: e.target.value }))}
                />
                <button
                  type="button"
                  className="btn primary small"
                  disabled={busy === item.id}
                  onClick={() => void saveKey(item)}
                >
                  保存凭据
                </button>
                <button
                  type="button"
                  className="btn ghost small"
                  disabled={busy === item.id || !item.credentialConfigured}
                  onClick={() => void deleteKey(item)}
                >
                  删除
                </button>
              </div>
            )}
            <div className="integration-actions">
              <button type="button" className="btn small" disabled={busy === item.id} onClick={() => void test(item)}>
                {busy === item.id ? "测试中…" : "测试连接"}
              </button>
              {item.credentialConfigured && item.credential !== "none" && (
                <span className="badge badge-ok">凭据已配置</span>
              )}
            </div>
            {tests[item.id] && (
              <div className={`test-result ${tests[item.id].ok ? "ok" : "error"}`}>
                {tests[item.id].ok ? "✓ " : "✗ "}
                {tests[item.id].message}
                {tests[item.id].latencyMs != null ? `（${tests[item.id].latencyMs} ms）` : ""}
                {tests[item.id].detail ? <div className="muted small">{tests[item.id].detail}</div> : null}
              </div>
            )}
          </article>
        ))}
      </div>

      <h2 className="section-title">付费 / 机构授权（先申请 + 存凭据）</h2>
      <div className="integration-grid">
        {gated.map((item) => (
          <article key={item.id} className="card integration-card">
            <header className="integration-head">
              <div>
                <h3>
                  {item.name}
                  <span className={`pill ${item.kind === "paid" ? "pill-paid" : "pill-auth"}`}>
                    {KIND_LABEL[item.kind]}
                  </span>
                </h3>
                <div className={`state-pill ${STATUS_CLASS[item.status] ?? "state-muted"}`}>
                  {STATUS_LABEL[item.status] ?? item.status}
                </div>
              </div>
            </header>
            <p className="integration-desc">{item.description}</p>
            <div className="integration-meta">
              <span>凭据：{CREDENTIAL_LABEL[item.credential] ?? item.credential}</span>
              {item.applyUrl && (
                <a href={item.applyUrl} target="_blank" rel="noreferrer noopener" className="link">
                  去申请/查看入口 ↗
                </a>
              )}
            </div>
            <div className="credential-row">
              <input
                type="password"
                autoComplete="off"
                value={keyDrafts[item.id] ?? ""}
                placeholder={item.credentialConfigured ? "已保存（更换请重新输入）" : "申请后粘贴 key / 代理地址"}
                onChange={(e) => setKeyDrafts((prev) => ({ ...prev, [item.id]: e.target.value }))}
              />
              <button
                type="button"
                className="btn primary small"
                disabled={busy === item.id}
                onClick={() => void saveKey(item)}
              >
                保存
              </button>
              <button
                type="button"
                className="btn ghost small"
                disabled={busy === item.id || !item.credentialConfigured}
                onClick={() => void deleteKey(item)}
              >
                删除
              </button>
            </div>
            <div className="integration-actions">
              <button type="button" className="btn small" disabled={busy === item.id} onClick={() => void test(item)}>
                检查凭据
              </button>
              <span className="muted small">适配器尚未接入：本轮只做申请入口与凭据保存</span>
            </div>
            {tests[item.id] && (
              <div className={`test-result ${tests[item.id].ok ? "ok" : "error"}`}>
                {tests[item.id].ok ? "✓ " : "✗ "}
                {tests[item.id].message}
              </div>
            )}
          </article>
        ))}
      </div>

      {imports.map((item) => (
        <div key={item.id} className="card integration-card import-card">
          <header className="integration-head">
            <div>
              <h3>
                {item.name}
                <span className="pill pill-import">{KIND_LABEL[item.kind]}</span>
              </h3>
              <div className={`state-pill ${STATUS_CLASS[item.status] ?? "state-muted"}`}>
                {STATUS_LABEL[item.status] ?? item.status}
              </div>
            </div>
          </header>
          <p className="integration-desc">{item.description}</p>
          <div className="integration-actions">
            <button type="button" className="btn primary small" onClick={onOpenArchive}>
              去档案库导入
            </button>
            <span className="muted small">解析用 biblib（MIT/Apache-2.0），DOI 去重由 B2 唯一索引保证</span>
          </div>
        </div>
      ))}
    </section>
  );
}
