import { invoke } from "@tauri-apps/api/core";
import type { AppConfigDto, DashboardState, WorkMode } from "./types";

function isTauriRuntime(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

async function httpFallback<T>(path: string, method = "GET", body?: unknown): Promise<T> {
  const res = await fetch(`http://127.0.0.1:18765${path}`, {
    method,
    headers: body ? { "Content-Type": "application/json" } : undefined,
    body: body ? JSON.stringify(body) : undefined,
  });
  if (!res.ok) {
    const txt = await res.text();
    throw new Error(txt || `HTTP ${res.status}`);
  }
  return res.json() as Promise<T>;
}

export const bridgeApi = {
  async getDashboardState(): Promise<DashboardState> {
    if (isTauriRuntime()) {
      return invoke<DashboardState>("get_dashboard_state");
    }
    return httpFallback<DashboardState>("/api/dashboard");
  },

  async setWorkMode(mode: WorkMode): Promise<void> {
    if (isTauriRuntime()) {
      await invoke("set_work_mode", { mode });
      return;
    }
    await httpFallback("/api/control", "POST", { action: "set_mode", mode });
  },

  async saveConfig(config: AppConfigDto): Promise<string> {
    if (isTauriRuntime()) {
      return invoke<string>("save_app_config", { config });
    }
    const r = await httpFallback<{ message: string }>("/api/config", "POST", config);
    return r.message;
  },

  async sendTestCard(): Promise<string> {
    if (isTauriRuntime()) {
      return invoke<string>("send_test_card");
    }
    const r = await httpFallback<{ message: string }>("/api/control", "POST", { action: "send_test" });
    return r.message;
  },

  async releasePending(requestId?: string): Promise<string> {
    if (isTauriRuntime()) {
      return invoke<string>("release_pending_task", { requestId: requestId ?? null });
    }
    const r = await httpFallback<{ message: string }>("/api/control", "POST", {
      action: "release",
      request_id: requestId,
    });
    return r.message;
  },

  async resolvePendingWithText(instruction: string, requestId?: string): Promise<string> {
    if (isTauriRuntime()) {
      return invoke<string>("resolve_pending_from_pc", {
        instruction,
        requestId: requestId ?? null,
      });
    }
    const r = await httpFallback<{ message: string }>("/api/control", "POST", {
      action: "resolve_text",
      instruction,
      request_id: requestId,
    });
    return r.message;
  },

  async clearQueuedInstruction(workspace?: string): Promise<void> {
    if (isTauriRuntime()) {
      await invoke("clear_queued_instruction", { workspace: workspace ?? null });
      return;
    }
    await httpFallback("/api/control", "POST", {
      action: "clear_queue",
      workspace,
    });
  },

  async unbindFeishuUser(): Promise<string> {
    if (isTauriRuntime()) {
      return invoke<string>("unbind_feishu_user");
    }
    const r = await httpFallback<{ message: string }>("/api/control", "POST", { action: "unbind" });
    return r.message;
  },

  async reinstallPlugin(): Promise<string> {
    if (isTauriRuntime()) {
      return invoke<string>("reinstall_agy_plugin");
    }
    const r = await httpFallback<{ message: string }>("/api/control", "POST", { action: "reinstall_plugin" });
    return r.message;
  },

  async clearLogs(): Promise<void> {
    if (isTauriRuntime()) {
      await invoke("clear_logs");
      return;
    }
    await httpFallback("/api/control", "POST", { action: "clear_logs" });
  },
};
