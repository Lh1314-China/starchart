import { create } from "zustand";
import { api, IpcError, toIpcError } from "../lib/ipc";
import type { ChatEvent, SessionRow, TokenUsage } from "../types";
import { useProviders } from "./providers";

let seq = 0;
function nextId(prefix: string): string {
  seq += 1;
  return `${prefix}-${Date.now().toString(36)}-${seq}`;
}

export interface UiMessage {
  id: string;
  role: "user" | "assistant" | "system";
  content: string;
  status: "streaming" | "done" | "error" | "cancelled";
  error?: IpcError;
  usage?: TokenUsage;
}

interface ChatState {
  sessions: SessionRow[];
  sessionsLoading: boolean;
  sessionSearch: string;
  activeSessionId: string | null;
  messages: UiMessage[];
  messagesLoading: boolean;
  streaming: boolean;
  activeRequestId: string | null;
  error: IpcError | null;
  loadSessions: (search?: string) => Promise<void>;
  setSessionSearch: (text: string) => void;
  createSession: () => Promise<void>;
  selectSession: (sessionId: string) => Promise<void>;
  renameSession: (sessionId: string, title: string) => Promise<void>;
  deleteSession: (sessionId: string) => Promise<void>;
  send: (text: string) => Promise<void>;
  stop: () => Promise<void>;
  clearError: () => void;
}

function toUiMessages(rows: {
  id: string;
  role: string;
  content: string;
  status: string;
  inputTokens: number | null;
  outputTokens: number | null;
}[]): UiMessage[] {
  return rows.map((row) => {
    const status: UiMessage["status"] =
      row.status === "error" ? "error" : row.status === "cancelled" ? "cancelled" : "done";
    const usage =
      row.inputTokens != null || row.outputTokens != null
        ? {
            promptTokens: row.inputTokens ?? 0,
            completionTokens: row.outputTokens ?? 0,
            totalTokens: (row.inputTokens ?? 0) + (row.outputTokens ?? 0),
          }
        : undefined;
    const role: UiMessage["role"] =
      row.role === "user" || row.role === "assistant" ? row.role : "system";
    return { id: row.id, role, content: row.content, status, usage };
  });
}

export const useChat = create<ChatState>((set, get) => ({
  sessions: [],
  sessionsLoading: false,
  sessionSearch: "",
  activeSessionId: null,
  messages: [],
  messagesLoading: false,
  streaming: false,
  activeRequestId: null,
  error: null,

  loadSessions: async (search) => {
    set({ sessionsLoading: true });
    try {
      const sessions = await api.listSessions(search ?? get().sessionSearch);
      set({ sessions, sessionsLoading: false });
      if (!get().activeSessionId && sessions.length > 0) {
        // 首次进入自动打开最近会话
        const first = sessions[0];
        await get().selectSession(first.id);
      }
    } catch (error) {
      set({ sessionsLoading: false, error: toIpcError(error) });
    }
  },

  setSessionSearch: (text) => set({ sessionSearch: text }),

  createSession: async () => {
    try {
      await api.ensureDefaultProject();
      const session = await api.createSession("新对话");
      set({ activeSessionId: session.id, messages: [], error: null });
      await get().loadSessions();
    } catch (error) {
      set({ error: toIpcError(error) });
    }
  },

  selectSession: async (sessionId) => {
    if (get().streaming) return;
    set({ activeSessionId: sessionId, messagesLoading: true, error: null });
    try {
      const detail = await api.loadSession(sessionId);
      set({ messages: toUiMessages(detail.messages), messagesLoading: false });
    } catch (error) {
      set({ messagesLoading: false, error: toIpcError(error) });
    }
  },

  renameSession: async (sessionId, title) => {
    try {
      await api.renameSession(sessionId, title);
      await get().loadSessions();
    } catch (error) {
      set({ error: toIpcError(error) });
    }
  },

  deleteSession: async (sessionId) => {
    try {
      await api.deleteSession(sessionId);
      if (get().activeSessionId === sessionId) {
        set({ activeSessionId: null, messages: [] });
      }
      await get().loadSessions();
    } catch (error) {
      set({ error: toIpcError(error) });
    }
  },

  send: async (text) => {
    const content = text.trim();
    if (!content || get().streaming) return;

    const providerState = useProviders.getState();
    const provider = providerState.providers.find((p) => p.id === providerState.selectedProviderId);
    const model = providerState.selectedModel.trim();
    if (!provider) {
      set({
        error: new IpcError({ code: "UNKNOWN", reason: "config_error", message: "还没有选择厂商", hint: "到设置页选择厂商并保存 key" }),
      });
      return;
    }
    if (!model) {
      set({ error: new IpcError({ code: "UNKNOWN", reason: "config_error", message: "还没有选择模型" }) });
      return;
    }
    if (provider.requiresKey && !provider.keyConfigured) {
      set({
        error: new IpcError({
          code: "UNKNOWN",
          reason: "no_api_key",
          message: `${provider.name} 还没有配置 API key`,
          hint: "到设置页填入 key 并保存",
        }),
      });
      return;
    }

    let sessionId = get().activeSessionId;
    if (!sessionId) {
      await get().createSession();
      sessionId = get().activeSessionId;
      if (!sessionId) return;
    }

    const history = get()
      .messages.filter((message) => message.status !== "error" && message.content.trim().length > 0)
      .map((message) => ({ role: message.role as "user" | "assistant" | "system", content: message.content }));

    const userItem: UiMessage = { id: nextId("u"), role: "user", content, status: "done" };
    const assistantId = nextId("a");
    const assistantItem: UiMessage = { id: assistantId, role: "assistant", content: "", status: "streaming" };
    const requestId = nextId("req");
    set({
      messages: [...get().messages, userItem, assistantItem],
      streaming: true,
      activeRequestId: requestId,
      error: null,
    });

    const updateAssistant = (fn: (item: UiMessage) => UiMessage) => {
      set((state) => ({ messages: state.messages.map((item) => (item.id === assistantId ? fn(item) : item)) }));
    };

    const onEvent = (event: ChatEvent) => {
      switch (event.type) {
        case "delta":
          updateAssistant((item) => ({ ...item, content: item.content + event.content }));
          break;
        case "done":
          updateAssistant((item) => ({
            ...item,
            status: event.finishReason === "interrupted" ? "cancelled" : "done",
            usage: event.usage ?? item.usage,
          }));
          break;
        case "error": {
          const error = toIpcError(event.error);
          updateAssistant((item) => ({ ...item, status: "error", error }));
          set({ error });
          break;
        }
      }
    };

    try {
      await api.chatStream(
        {
          providerId: provider.id,
          model,
          messages: [...history, { role: "user", content }],
          system: null,
          temperature: null,
          maxTokens: null,
        },
        requestId,
        sessionId,
        onEvent,
      );
    } catch (error) {
      const err = toIpcError(error);
      updateAssistant((item) => ({ ...item, status: "error", error: err }));
      set({ error: err });
    } finally {
      set({ streaming: false, activeRequestId: null });
      // 服务端已落库；重新加载以拿到真实消息 id / status / token 用量
      const active = get().activeSessionId;
      if (active) {
        try {
          const detail = await api.loadSession(active);
          set({ messages: toUiMessages(detail.messages) });
        } catch {
          /* 落库读取失败不覆盖界面已有内容 */
        }
      }
      await get().loadSessions();
    }
  },

  stop: async () => {
    const requestId = get().activeRequestId;
    if (!requestId) return;
    try {
      await api.cancelChat(requestId);
    } catch (error) {
      set({ error: toIpcError(error) });
    }
  },

  clearError: () => set({ error: null }),
}));
