export type WorkMode = "remote" | "notify_only" | "paused";

export type WsConnectionState = "disconnected" | "connecting" | "connected" | "error";

export interface PendingItem {
  request_id: string;
  kind: "stop" | "ask_question" | "run_command";
  workspace_name: string;
  summary: string;
  waiting_seconds: number;
}

export interface HistoryRecord {
  id: string;
  timestamp: string;
  workspace: string;
  event_kind: string;
  outcome: string;
  detail: string;
}

export interface LogEntry {
  id: number;
  timestamp: string;
  level: "INFO" | "WARN" | "ERROR";
  category: "feishu" | "hook" | "system";
  message: string;
}

export interface QueuedInstruction {
  workspace_name: string;
  instruction: string;
}

export interface AppConfigDto {
  feishu_app_id: string;
  feishu_app_secret: string;
  feishu_domain: string;
  pairing_code: string;
  wait_timeout_sec: number;
  bridge_port: number;
  prevent_sleep: boolean;
  auto_start: boolean;
  close_to_tray: boolean;
  command_guard: boolean;
  continuation_model: string;
  update_base_url: string;
  update_app_slug: string;
  update_channel: "stable" | "beta" | string;
  auto_check_update: boolean;
}

export interface DashboardState {
  app_version: string;
  app_version_code: number;
  mode: WorkMode;
  ws_state: WsConnectionState;
  ws_message: string;
  bound_open_id: string;
  bound_chat_id: string;
  pending: PendingItem | null;
  pending_list: PendingItem[];
  ls_connected: boolean;
  has_feishu_app_secret: boolean;
  queued_instruction: string | null;
  queued_list: QueuedInstruction[];
  total_synced: number;
  total_questions: number;
  plugin_installed: boolean;
  plugin_path: string;
  hook_exe_path: string;
  config: AppConfigDto;
  history: HistoryRecord[];
  logs: LogEntry[];
}

export interface CheckUpdateData {
  hasUpdate: boolean;
  forceUpdate: boolean;
  channel: string;
  latestVersion: string | null;
  versionCode: number | null;
  minSupportedCode: number | null;
  platform: string | null;
  arch: string | null;
  releaseId: number | null;
  fileName: string | null;
  fileSize: number | null;
  sha256: string | null;
  changelog: string | null;
  downloadPath: string | null;
  publishedAt: string | null;
}

export type UpdateStatus =
  | "idle"
  | "checking"
  | "up_to_date"
  | "available"
  | "downloading"
  | "verifying"
  | "ready"
  | "installing"
  | "error";

export interface UpdateStateSnapshot {
  status: UpdateStatus;
  current_version: string;
  current_version_code: number;
  current_arch: string;
  message: string;
  downloaded_bytes: number;
  total_bytes: number;
  percent: number;
  downloaded_path: string | null;
  release: CheckUpdateData | null;
}
