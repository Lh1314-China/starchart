import { useEffect, useState } from "react";
import { api, toIpcError } from "../lib/ipc";
import type { KeyValidationResult, ModelInfo, ProviderInfo } from "../types";
import { useProviders } from "../stores/providers";

function modelsToText(models: ModelInfo[]): string {
  return models.map((m) => (m.id === m.name ? m.id : `${m.id}|${m.name}`)).join("\n");
}

function parseModels(text: string): ModelInfo[] {
  return text
    .split("\n")
    .map((line) => line.trim())
    .filter((line) => line.length > 0)
    .map((line) => {
      const [idPart, ...nameParts] = line.split("|");
      const id = (idPart ?? "").trim();
      const name = nameParts.join("|").trim() || id;
      return { id, name };
    })
    .filter((m) => m.id.length > 0);
}

interface CardProps {
  provider: ProviderInfo;
  onChanged: () => Promise<void>;
}

function ProviderCard({ provider, onChanged }: CardProps) {
  const [keyInput, setKeyInput] = useState("");
  const [baseInput, setBaseInput] = useState(provider.baseUrl);
  const [modelsText, setModelsText] = useState(modelsToText(provider.models));
  const [busy, setBusy] = useState<string | null>(null);
  const [note, setNote] = useState<{ kind: "ok" | "error"; text: string } | null>(null);
  const [testResult, setTestResult] = useState<KeyValidationResult | null>(null);

  useEffect(() => {
    setBaseInput(provider.baseUrl);
    setModelsText(modelsToText(provider.models));
  }, [provider.baseUrl, provider.models]);

  const run = async (kind: string, action: () => Promise<void>, okText: string) => {
    setBusy(kind);
    setNote(null);
    try {
      await action();
      setNote({ kind: "ok", text: okText });
    } catch (error) {
      const err = toIpcError(error);
      setNote({ kind: "error", text: `${err.message}${err.hint ? `（${err.hint}）` : ""}` });
    } finally {
      setBusy(null);
    }
  };

  const test = async () => {
    setBusy("test");
    setTestResult(null);
    setNote(null);
    try {
      const result = await api.validateKey(provider.id, provider.models[0]?.id ?? null);
      setTestResult(result);
      if (!result.valid && result.error) {
        setNote({
          kind: "error",
          text: `${result.error.message}${result.error.hint ? `（${result.error.hint}）` : ""}`,
        });
      }
    } catch (error) {
      const err = toIpcError(error);
      setNote({ kind: "error", text: `${err.message}${err.hint ? `（${err.hint}）` : ""}` });
    } finally {
      setBusy(null);
    }
  };

  return (
    <article className="card provider-card">
      <header className="card-head">
        <div>
          <h3>{provider.name}</h3>
          <div className="muted small">
            {provider.kind === "openai" ? "OpenAI 兼容" : "Anthropic 原生"} · <code>{provider.id}</code>
          </div>
        </div>
        <span className={`badge ${provider.requiresKey ? (provider.keyConfigured ? "badge-ok" : "badge-warn") : "badge-ok"}`}>
          {provider.requiresKey ? (provider.keyConfigured ? "key 已配置" : "未配置 key") : "无需 key"}
        </span>
      </header>

      {provider.requiresKey && (
        <div className="row">
          <label className="field grow">
            <span>API key（只传给 Rust，落 Windows 凭据管理器）</span>
            <input
              type="password"
              autoComplete="off"
              spellCheck={false}
              value={keyInput}
              placeholder={provider.keyConfigured ? "已保存，如需更换请重新输入" : "粘贴 key，例如 sk-…"}
              onChange={(e) => setKeyInput(e.target.value)}
            />
          </label>
          <button
            type="button"
            className="btn primary"
            disabled={busy !== null || keyInput.trim().length === 0}
            onClick={() =>
              void run(
                "save-key",
                async () => {
                  await useProviders.getState().saveKey(provider.id, keyInput);
                  setKeyInput("");
                },
                "key 已保存",
              )
            }
          >
            保存 key
          </button>
          <button
            type="button"
            className="btn ghost"
            disabled={busy !== null || !provider.keyConfigured}
            onClick={() => void run("del-key", () => useProviders.getState().deleteKey(provider.id), "key 已删除")}
          >
            删除 key
          </button>
        </div>
      )}

      <div className="row">
        <label className="field grow">
          <span>Base URL{provider.customBaseUrl ? "（已覆盖默认）" : "（默认）"}</span>
          <input
            value={baseInput}
            spellCheck={false}
            onChange={(e) => setBaseInput(e.target.value)}
            placeholder={provider.defaultBaseUrl}
          />
        </label>
        <button
          type="button"
          className="btn ghost"
          disabled={busy !== null}
          onClick={() => void run("save-base", () => useProviders.getState().saveBaseUrl(provider.id, baseInput), "Base URL 已保存")}
        >
          保存
        </button>
        <button
          type="button"
          className="btn ghost"
          disabled={busy !== null || (!provider.customBaseUrl && baseInput === provider.defaultBaseUrl)}
          onClick={() => void run("reset-base", () => useProviders.getState().saveBaseUrl(provider.id, null), "已恢复默认 Base URL")}
        >
          恢复默认
        </button>
      </div>

      <div className="row align-start">
        <label className="field grow">
          <span>模型清单（每行一个：<code>模型id</code> 或 <code>模型id|显示名</code>）</span>
          <textarea
            rows={Math.min(Math.max(modelsText.split("\n").length, 2), 6)}
            value={modelsText}
            spellCheck={false}
            placeholder="留空 = 使用内置默认清单"
            onChange={(e) => setModelsText(e.target.value)}
          />
        </label>
      </div>

      <div className="row">
        <button
          type="button"
          className="btn ghost"
          disabled={busy !== null}
          onClick={() =>
            void run(
              "save-models",
              () => useProviders.getState().saveModels(provider.id, parseModels(modelsText)),
              "模型清单已保存",
            )
          }
        >
          保存模型清单
        </button>
        <button
          type="button"
          className="btn ghost"
          disabled={busy !== null || !provider.customModels}
          onClick={() => void run("reset-models", () => useProviders.getState().saveModels(provider.id, null), "已恢复默认模型清单")}
        >
          恢复默认
        </button>
        <button type="button" className="btn" disabled={busy !== null} onClick={() => void test()}>
          {busy === "test" ? "测试中…" : "测试连接"}
        </button>
        {testResult && (
          <span className={`test-result ${testResult.valid ? "ok" : "error"}`}>
            {testResult.valid ? "✓ 连接正常" : "✗ 连接失败"}（{testResult.latencyMs} ms）
          </span>
        )}
      </div>

      {note && <div className={`inline-note ${note.kind}`}>{note.text}</div>}
      {busy === "save-key" || busy === "del-key" || busy === "save-base" || busy === "save-models" ? (
        <div className="inline-note muted small">处理中…</div>
      ) : null}

      <div className="muted small">
        {provider.models.length > 0 ? `${provider.models.length} 个模型` : "模型清单为空，可在对话页手动输入模型名"}
        {provider.customModels ? " · 已自定义" : " · 内置默认"}
      </div>
      <button type="button" className="link" onClick={() => void onChanged()}>
        刷新列表
      </button>
    </article>
  );
}

export default function SettingsPage() {
  const providers = useProviders((s) => s.providers);
  const loading = useProviders((s) => s.loading);
  const error = useProviders((s) => s.error);
  const load = useProviders((s) => s.load);
  const setError = useProviders((s) => s.setError);

  const [statusText, setStatusText] = useState<string>("");
  const [logs, setLogs] = useState<string>("");
  const [logNote, setLogNote] = useState<string>("");

  useEffect(() => {
    void load();
    void (async () => {
      try {
        const status = await api.getAppStatus();
        setStatusText(
          [
            `版本：${status.version}`,
            `平台：${status.platform}`,
            `数据目录：${status.dataDir}`,
            `数据库：${status.dbPath}（${(status.dbSizeBytes / 1024).toFixed(1)} KB，schema v${status.schemaVersion}）`,
            `日志：${status.logPath}`,
          ].join("\n"),
        );
      } catch (e) {
        setStatusText(`读取应用状态失败：${toIpcError(e).message}`);
      }
    })();
  }, [load]);

  return (
    <section className="page settings-page">
      <header className="page-head">
        <h1>设置</h1>
        <p className="muted">key 只进入 Rust 层；这里只显示「已配置/未配置」。</p>
      </header>

      {error && (
        <div className="error-banner" role="alert">
          <div className="error-main">
            <span className="error-code">{error.code}</span>
            <span className="error-message">{error.message}</span>
          </div>
          {error.hint && <div className="error-hint">💡 {error.hint}</div>}
          <button type="button" className="error-close" onClick={() => setError(null)}>
            ✕
          </button>
        </div>
      )}

      <div className="section-title">
        <h2>模型厂商</h2>
        {loading && <span className="muted small">加载中…</span>}
      </div>
      <div className="cards">
        {providers.map((p) => (
          <ProviderCard key={p.id} provider={p} onChanged={load} />
        ))}
      </div>

      <div className="card">
        <header className="card-head">
          <h3>本机信息</h3>
        </header>
        <pre className="status-block">{statusText || "读取中…"}</pre>
      </div>

      <div className="card">
        <header className="card-head">
          <h3>日志（已脱敏）</h3>
          <button
            type="button"
            className="btn ghost"
            onClick={() =>
              void (async () => {
                try {
                  const text = await api.readLogTail(200);
                  setLogs(text);
                  setLogNote(text ? "" : "日志为空");
                } catch (e) {
                  setLogNote(`读取日志失败：${toIpcError(e).message}`);
                }
              })()
            }
          >
            读取最近 200 行
          </button>
        </header>
        <pre className="status-block logs">{logNote || logs || "点击按钮读取日志"}</pre>
        <p className="muted small">日志在写入前会经过脱敏器，key 应该永远搜不到。验收见 README。</p>
      </div>
    </section>
  );
}
