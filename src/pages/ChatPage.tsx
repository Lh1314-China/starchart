import { useEffect, useRef, useState } from "react";
import ErrorBanner from "../components/ErrorBanner";
import MessageBubble from "../components/MessageBubble";
import type { SessionRow } from "../types";
import { useChat } from "../stores/chat";
import { useProviders } from "../stores/providers";

function formatTime(ms: number): string {
  if (!ms) return "";
  const date = new Date(ms);
  const today = new Date();
  if (date.toDateString() === today.toDateString()) {
    return date.toLocaleTimeString("zh-CN", { hour: "2-digit", minute: "2-digit" });
  }
  return date.toLocaleDateString("zh-CN", { month: "2-digit", day: "2-digit" });
}

export default function ChatPage() {
  const providers = useProviders((s) => s.providers);
  const selectedProviderId = useProviders((s) => s.selectedProviderId);
  const selectedModel = useProviders((s) => s.selectedModel);
  const selectProvider = useProviders((s) => s.selectProvider);
  const selectModel = useProviders((s) => s.selectModel);

  const sessions = useChat((s) => s.sessions);
  const sessionsLoading = useChat((s) => s.sessionsLoading);
  const sessionSearch = useChat((s) => s.sessionSearch);
  const setSessionSearch = useChat((s) => s.setSessionSearch);
  const activeSessionId = useChat((s) => s.activeSessionId);
  const messages = useChat((s) => s.messages);
  const messagesLoading = useChat((s) => s.messagesLoading);
  const streaming = useChat((s) => s.streaming);
  const error = useChat((s) => s.error);
  const loadSessions = useChat((s) => s.loadSessions);
  const createSession = useChat((s) => s.createSession);
  const selectSession = useChat((s) => s.selectSession);
  const renameSession = useChat((s) => s.renameSession);
  const deleteSession = useChat((s) => s.deleteSession);
  const send = useChat((s) => s.send);
  const stop = useChat((s) => s.stop);
  const clearError = useChat((s) => s.clearError);

  const [draft, setDraft] = useState("");
  const [editingId, setEditingId] = useState<string | null>(null);
  const [editingTitle, setEditingTitle] = useState("");
  const listRef = useRef<HTMLDivElement>(null);
  const loadedRef = useRef(false);

  const provider = providers.find((p) => p.id === selectedProviderId) ?? null;
  const keyReady = provider ? !provider.requiresKey || provider.keyConfigured : false;
  const activeSession = sessions.find((session) => session.id === activeSessionId) ?? null;

  useEffect(() => {
    if (loadedRef.current) return;
    loadedRef.current = true;
    void loadSessions();
  }, [loadSessions]);

  useEffect(() => {
    const el = listRef.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [messages]);

  const submit = async () => {
    if (!draft.trim() || streaming) return;
    const text = draft;
    setDraft("");
    await send(text);
  };

  const startRename = (session: SessionRow) => {
    setEditingId(session.id);
    setEditingTitle(session.title);
  };

  const commitRename = async () => {
    if (editingId && editingTitle.trim()) {
      await renameSession(editingId, editingTitle.trim());
    }
    setEditingId(null);
    setEditingTitle("");
  };

  return (
    <section className="page chat-page chat-with-sessions">
      <aside className="session-sidebar">
        <div className="session-head">
          <input
            className="session-search"
            value={sessionSearch}
            placeholder="搜索会话 / 消息…"
            onChange={(e) => {
              setSessionSearch(e.target.value);
              void loadSessions(e.target.value);
            }}
          />
          <button type="button" className="btn primary small" onClick={() => void createSession()} disabled={streaming}>
            ＋ 新对话
          </button>
        </div>
        <div className="session-list">
          {sessionsLoading && <div className="muted small session-hint">加载中…</div>}
          {!sessionsLoading && sessions.length === 0 && (
            <div className="muted small session-hint">还没有会话，点「＋ 新对话」开始。</div>
          )}
          {sessions.map((session) => (
            <div
              key={session.id}
              className={`session-item${session.id === activeSessionId ? " active" : ""}`}
              onClick={() => {
                if (editingId !== session.id) void selectSession(session.id);
              }}
            >
              <div className="session-item-top">
                {editingId === session.id ? (
                  <input
                    className="session-rename"
                    autoFocus
                    value={editingTitle}
                    onChange={(e) => setEditingTitle(e.target.value)}
                    onBlur={() => void commitRename()}
                    onKeyDown={(e) => {
                      if (e.key === "Enter") void commitRename();
                      if (e.key === "Escape") setEditingId(null);
                    }}
                    onClick={(e) => e.stopPropagation()}
                  />
                ) : (
                  <span className="session-title">{session.title || "未命名"}</span>
                )}
                <span className="session-time">{formatTime(session.updatedAt)}</span>
              </div>
              <div className="session-preview">{session.preview ? session.preview.replace(/\s+/g, " ").slice(0, 44) : "（空会话）"}</div>
              <div className="session-actions">
                <button
                  type="button"
                  className="link"
                  onClick={(e) => {
                    e.stopPropagation();
                    startRename(session);
                  }}
                >
                  重命名
                </button>
                <button
                  type="button"
                  className="link danger-link"
                  onClick={(e) => {
                    e.stopPropagation();
                    if (window.confirm(`删除会话「${session.title}」？（软删，可在档案库恢复策略中处理）`)) {
                      void deleteSession(session.id);
                    }
                  }}
                >
                  删除
                </button>
              </div>
            </div>
          ))}
        </div>
        <div className="session-foot muted small">{sessions.length} 个会话 · 消息自动落库</div>
      </aside>

      <div className="chat-main">
        <header className="chat-header">
          <div className="chat-title">
            <h1>{activeSession?.title ?? "对话"}</h1>
            <span className={`badge ${keyReady ? "badge-ok" : "badge-warn"}`}>
              {provider
                ? provider.requiresKey
                  ? provider.keyConfigured
                    ? "key 已配置"
                    : "key 未配置"
                  : "本地服务 · 无需 key"
                : "未选择厂商"}
            </span>
          </div>
          <div className="chat-controls">
            <label className="field">
              <span>厂商</span>
              <select value={selectedProviderId ?? ""} onChange={(e) => selectProvider(e.target.value)}>
                {providers.map((p) => (
                  <option key={p.id} value={p.id}>
                    {p.name}
                  </option>
                ))}
              </select>
            </label>
            <label className="field">
              <span>模型</span>
              <input
                list="model-options"
                value={selectedModel}
                onChange={(e) => selectModel(e.target.value)}
                placeholder="选择或输入模型名"
              />
              <datalist id="model-options">
                {provider?.models.map((m) => (
                  <option key={m.id} value={m.id}>
                    {m.name}
                  </option>
                ))}
              </datalist>
            </label>
          </div>
        </header>

        {error && <ErrorBanner error={error} onDismiss={clearError} />}

        <div className="chat-list" ref={listRef}>
          {messagesLoading ? (
            <div className="empty">加载会话消息…</div>
          ) : messages.length === 0 ? (
            <div className="empty">
              <div className="empty-mark">✦</div>
              <p>在左侧新建或选择一个会话，然后直接提问。</p>
              <p className="muted small">消息会自动落库到 SQLite；key 只保存在 Windows 凭据管理器。</p>
            </div>
          ) : (
            messages.map((message) => <MessageBubble key={message.id} item={message} />)
          )}
        </div>

        <div className="composer">
          <textarea
            value={draft}
            rows={3}
            placeholder="输入问题…（Enter 发送，Shift+Enter 换行）"
            disabled={streaming}
            onChange={(e) => setDraft(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) {
                e.preventDefault();
                void submit();
              }
            }}
          />
          <div className="composer-actions">
            <span className="muted small">Markdown 渲染 · 流式输出 · 消息自动落库</span>
            {streaming ? (
              <button type="button" className="btn danger" onClick={() => void stop()}>
                停止生成
              </button>
            ) : (
              <button type="button" className="btn primary" onClick={() => void submit()} disabled={!draft.trim()}>
                发送
              </button>
            )}
          </div>
        </div>
      </div>
    </section>
  );
}
