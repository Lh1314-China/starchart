import { create } from "zustand";
import { api, IpcError, toIpcError } from "../lib/ipc";
import type { KeyValidationResult, ModelInfo, ProviderInfo } from "../types";

interface ProvidersState {
  providers: ProviderInfo[];
  loading: boolean;
  error: IpcError | null;
  selectedProviderId: string | null;
  selectedModel: string;
  load: () => Promise<void>;
  selectProvider: (id: string) => void;
  selectModel: (model: string) => void;
  saveKey: (id: string, key: string) => Promise<void>;
  deleteKey: (id: string) => Promise<void>;
  saveBaseUrl: (id: string, baseUrl: string | null) => Promise<void>;
  saveModels: (id: string, models: ModelInfo[] | null) => Promise<void>;
  validate: (id: string, model?: string | null) => Promise<KeyValidationResult>;
  setError: (error: IpcError | null) => void;
}

function firstModel(provider: ProviderInfo | undefined): string {
  return provider?.models[0]?.id ?? "";
}

export const useProviders = create<ProvidersState>((set, get) => ({
  providers: [],
  loading: false,
  error: null,
  selectedProviderId: null,
  selectedModel: "",

  load: async () => {
    set({ loading: true, error: null });
    try {
      const providers = await api.listProviders();
      const { selectedProviderId, selectedModel } = get();
      const current = providers.find((p) => p.id === selectedProviderId) ?? providers[0];
      const keepModel =
        current && current.id === selectedProviderId && current.models.some((m) => m.id === selectedModel)
          ? selectedModel
          : firstModel(current);
      set({
        providers,
        selectedProviderId: current?.id ?? null,
        selectedModel: keepModel,
        loading: false,
      });
    } catch (error) {
      set({ error: toIpcError(error), loading: false });
    }
  },

  selectProvider: (id) => {
    const provider = get().providers.find((p) => p.id === id);
    set({ selectedProviderId: id, selectedModel: firstModel(provider) });
  },

  selectModel: (model) => set({ selectedModel: model }),

  saveKey: async (id, key) => {
    const trimmed = key.trim();
    if (!trimmed) {
      set({ error: new IpcError({ code: "UNKNOWN", reason: "config_error", message: "API key 不能为空" }) });
      return;
    }
    try {
      await api.setApiKey(id, trimmed);
      await get().load();
    } catch (error) {
      set({ error: toIpcError(error) });
      throw toIpcError(error);
    }
  },

  deleteKey: async (id) => {
    try {
      await api.deleteApiKey(id);
      await get().load();
    } catch (error) {
      set({ error: toIpcError(error) });
      throw toIpcError(error);
    }
  },

  saveBaseUrl: async (id, baseUrl) => {
    const trimmed = baseUrl === null ? null : baseUrl.trim();
    if (trimmed !== null && trimmed !== "" && !/^https?:\/\//i.test(trimmed)) {
      set({
        error: new IpcError({
          code: "UNKNOWN",
          reason: "config_error",
          message: "base URL 必须以 http:// 或 https:// 开头",
          hint: "本地 Ollama 用 http://127.0.0.1:11434/v1",
        }),
      });
      return;
    }
    try {
      await api.setProviderBaseUrl(id, trimmed === "" ? null : trimmed);
      await get().load();
    } catch (error) {
      set({ error: toIpcError(error) });
      throw toIpcError(error);
    }
  },

  saveModels: async (id, models) => {
    try {
      await api.setProviderModels(id, models && models.length > 0 ? models : null);
      await get().load();
    } catch (error) {
      set({ error: toIpcError(error) });
      throw toIpcError(error);
    }
  },

  validate: async (id, model) => {
    try {
      return await api.validateKey(id, model ?? null);
    } catch (error) {
      const err = toIpcError(error);
      set({ error: err });
      throw err;
    }
  },

  setError: (error) => set({ error }),
}));
