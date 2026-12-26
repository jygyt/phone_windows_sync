use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::oneshot;
use uuid::Uuid;

use crate::agy_api::{
    ConversationLauncher, HttpConversationLauncher, LaunchConversationRequest, LsEndpoint,
};
use crate::cards::{
    build_alert_card, build_ask_question_card, build_command_guard_card, build_stop_card,
    build_welcome_card,
};
use crate::config::{AppConfigDto, PersistedStore, WorkMode};
use crate::transcript::{extract_turn_context, TurnContext};

#[async_trait::async_trait]
pub trait Notifier: Send + Sync {
    async fn send_card(&self, chat_id: &str, card: &Value) -> Result<String, String>;
    async fn send_text(&self, chat_id: &str, text: &str) -> Result<String, String>;
}

#[derive(Debug, Clone, Default)]
pub struct CardActionEvent {
    pub open_id: String,
    pub chat_id: String,
    pub open_message_id: String,
    pub action_name: String,
    pub action_value: Value,
    pub form_value: Value,
    pub input_value: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingSnapshot {
    pub request_id: String,
    pub kind: String,
    pub workspace_name: String,
    pub summary: String,
    pub waiting_seconds: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryRecord {
    pub id: String,
    pub timestamp: String,
    pub workspace: String,
    pub event_kind: String,
    pub outcome: String,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogEntry {
    pub id: u64,
    pub timestamp: String,
    pub level: String,
    pub category: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DashboardState {
    pub mode: WorkMode,
    pub ws_state: String,
    pub ws_message: String,
    pub bound_open_id: String,
    pub bound_chat_id: String,
    pub pending: Option<PendingSnapshot>,
    pub pending_list: Vec<PendingSnapshot>,
    pub ls_connected: bool,
    pub queued_instruction: Option<String>,
    pub total_synced: u64,
    pub total_questions: u64,
    pub plugin_installed: bool,
    pub plugin_path: String,
    pub hook_exe_path: String,
    pub config: AppConfigDto,
    pub history: Vec<HistoryRecord>,
    pub logs: Vec<LogEntry>,
}

#[derive(Debug, Clone)]
pub struct StatusSnapshot {
    pub mode: WorkMode,
    pub bound_open_id: String,
    pub bound_chat_id: String,
    pub pending: Option<PendingSnapshot>,
    pub pending_list: Vec<PendingSnapshot>,
}

struct PendingSlot {
    request_id: String,
    conversation_id: String,
    kind: String,
    workspace_name: String,
    summary: String,
    card_message_id: Option<String>,
    created_at: Instant,
    tx: oneshot::Sender<Value>,
}

#[derive(Debug, Clone)]
struct SessionRecord {
    request_id: String,
    card_message_id: Option<String>,
    conversation_id: String,
    workspace_name: String,
    workspace_path: String,
    project_id: Option<String>,
    environment_id: Option<String>,
    model_name: String,
    turn_context: TurnContext,
}

#[derive(Debug, Clone, Default)]
struct HookEnvMeta {
    ls_endpoint: Option<LsEndpoint>,
    project_id: Option<String>,
    conversation_id: Option<String>,
    root_conversation_id: Option<String>,
}

struct ResolvedSlotInfo {
    workspace_name: String,
    kind: String,
}

struct InnerState {
    store: PersistedStore,
    ws_state: String,
    ws_message: String,
    seen_messages: VecDeque<String>,
    pending_slots: Vec<PendingSlot>,
    recent_sessions: VecDeque<SessionRecord>,
    ls_endpoint: Option<LsEndpoint>,
    queued_instruction: Option<String>,
    last_context: Option<TurnContext>,
    history: VecDeque<HistoryRecord>,
    logs: VecDeque<LogEntry>,
    next_log_id: u64,
}

fn now_hms() -> String {
    Local::now().format("%H:%M:%S").to_string()
}

fn workspace_path_str(payload: &Value) -> String {
    if let Some(arr) = payload.get("workspacePaths").and_then(|v| v.as_array()) {
        if let Some(first) = arr.first().and_then(|v| v.as_str()) {
            let trimmed = first.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    if let Some(cwd) = payload.get("cwd").and_then(|v| v.as_str()) {
        let trimmed = cwd.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    String::new()
}

fn workspace_label(payload: &Value) -> String {
    let raw = workspace_path_str(payload);
    if !raw.is_empty() {
        let trimmed = raw.trim_end_matches(&['/', '\\'][..]);
        if let Some(name) = Path::new(trimmed).file_name().and_then(|n| n.to_str()) {
            if !name.is_empty() {
                return name.to_string();
            }
        }
        return trimmed.to_string();
    }
    "默认工作区".to_string()
}

fn extract_hook_env(payload: &Value) -> HookEnvMeta {
    let non_empty = |v: Option<&Value>| -> Option<String> {
        v.and_then(|x| x.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
    };
    let Some(env) = payload.get("_agyEnv") else {
        return HookEnvMeta::default();
    };
    let ls_address = non_empty(env.get("lsAddress"));
    let csrf_token = non_empty(env.get("csrfToken"));
    let ls_endpoint = match (ls_address, csrf_token) {
        (Some(address), Some(csrf_token)) => Some(LsEndpoint {
            address,
            csrf_token,
        }),
        _ => None,
    };
    HookEnvMeta {
        ls_endpoint,
        project_id: non_empty(env.get("projectId")),
        conversation_id: non_empty(env.get("conversationId")),
        root_conversation_id: non_empty(env.get("rootConversationId")),
    }
}

fn chunk_chars(text: &str, max_chars: usize) -> Vec<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return vec!["（空内容）".to_string()];
    }
    let chars: Vec<char> = trimmed.chars().collect();
    chars
        .chunks(max_chars)
        .map(|c| c.iter().collect::<String>())
        .collect()
}

fn continue_json(instruction: &str) -> Value {
    json!({
        "decision": "continue",
        "reason": format!("用户在手机飞书端回复了下一步指令：\n{}\n请直接按照用户的上述指令继续执行下一步计划。", instruction)
    })
}

fn answer_question_json(answer: &str) -> Value {
    json!({
        "decision": "deny",
        "reason": format!("用户已通过手机飞书回答了该问题：{}\n请直接采用该回答继续推进任务，不要再次调用 ask_question。", answer)
    })
}

fn build_continuation_prompt(session: Option<&SessionRecord>, instruction: &str) -> String {
    let Some(s) = session else {
        return format!(
            "[来自手机飞书的下阶段执行计划]\n\n{}\n\n请直接按照上述指令开始执行。",
            instruction.trim()
        );
    };

    let mut parts = vec![format!(
        "[来自手机飞书的下阶段执行计划]\n工作区：{}{}",
        s.workspace_name,
        if s.workspace_path.is_empty() {
            String::new()
        } else {
            format!(" ({})", s.workspace_path)
        }
    )];
    if !s.turn_context.user_request.trim().is_empty() {
        let req_preview: String = s.turn_context.user_request.chars().take(300).collect();
        parts.push(format!("上一阶段任务：{}", req_preview));
    }
    if !s.turn_context.latest_response.trim().is_empty() {
        let resp_preview: String = s.turn_context.latest_response.chars().take(900).collect();
        parts.push(format!("上一阶段结果摘要：\n{}", resp_preview));
    }
    if !s.turn_context.artifacts.is_empty() {
        let names = s
            .turn_context
            .artifacts
            .iter()
            .take(4)
            .map(|a| a.path.as_str())
            .collect::<Vec<_>>()
            .join("、");
        parts.push(format!("上一阶段相关文档：{}", names));
    }
    parts.push(format!(
        "---\n用户输入的下阶段执行计划：\n{}\n\n请基于当前工作区最新状态和上一阶段产出，直接按上述下阶段计划继续执行。",
        instruction.trim()
    ));
    parts.join("\n\n")
}

pub struct BridgeCoordinator {
    store_path: PathBuf,
    notifier: Arc<dyn Notifier>,
    launcher: Arc<dyn ConversationLauncher>,
    inner: Mutex<InnerState>,
}

impl BridgeCoordinator {
    pub fn new(store_path: PathBuf, notifier: Arc<dyn Notifier>) -> Self {
        Self::with_launcher(store_path, notifier, Arc::new(HttpConversationLauncher::new()))
    }

    pub fn with_launcher(
        store_path: PathBuf,
        notifier: Arc<dyn Notifier>,
        launcher: Arc<dyn ConversationLauncher>,
    ) -> Self {
        let store = PersistedStore::load(&store_path);
        let ws_msg = if store.config.feishu_app_id.is_empty() {
            "请在「飞书机器人配置」填入 App ID 与 App Secret".to_string()
        } else {
            "准备连接飞书长连接通道...".to_string()
        };
        let mut inner = InnerState {
            store,
            ws_state: "disconnected".to_string(),
            ws_message: ws_msg,
            seen_messages: VecDeque::with_capacity(500),
            pending_slots: Vec::new(),
            recent_sessions: VecDeque::with_capacity(48),
            ls_endpoint: None,
            queued_instruction: None,
            last_context: None,
            history: VecDeque::with_capacity(80),
            logs: VecDeque::with_capacity(250),
            next_log_id: 1,
        };
        Self::push_log_locked(&mut inner, "INFO", "system", "本地同步协调器已初始化");
        Self {
            store_path,
            notifier,
            launcher,
            inner: Mutex::new(inner),
        }
    }

    fn push_log_locked(inner: &mut InnerState, level: &str, category: &str, msg: impl Into<String>) {
        let entry = LogEntry {
            id: inner.next_log_id,
            timestamp: now_hms(),
            level: level.to_string(),
            category: category.to_string(),
            message: msg.into(),
        };
        inner.next_log_id += 1;
        inner.logs.push_front(entry);
        while inner.logs.len() > 250 {
            inner.logs.pop_back();
        }
    }

    fn push_history_locked(
        inner: &mut InnerState,
        workspace: &str,
        event_kind: &str,
        outcome: &str,
        detail: &str,
    ) {
        inner.history.push_front(HistoryRecord {
            id: Uuid::new_v4().simple().to_string()[..10].to_string(),
            timestamp: now_hms(),
            workspace: workspace.to_string(),
            event_kind: event_kind.to_string(),
            outcome: outcome.to_string(),
            detail: detail.chars().take(120).collect(),
        });
        while inner.history.len() > 80 {
            inner.history.pop_back();
        }
    }

    fn record_session_locked(inner: &mut InnerState, rec: SessionRecord) {
        if !rec.request_id.is_empty() {
            inner
                .recent_sessions
                .retain(|s| s.request_id != rec.request_id);
        } else if !rec.conversation_id.is_empty() {
            if let Some(existing) = inner
                .recent_sessions
                .iter_mut()
                .find(|s| s.conversation_id == rec.conversation_id && s.request_id.is_empty())
            {
                if rec.project_id.is_some() {
                    existing.project_id = rec.project_id;
                }
                if rec.environment_id.is_some() {
                    existing.environment_id = rec.environment_id;
                }
                if !rec.workspace_name.is_empty() {
                    existing.workspace_name = rec.workspace_name;
                }
                if !rec.workspace_path.is_empty() {
                    existing.workspace_path = rec.workspace_path;
                }
                if !rec.model_name.is_empty() {
                    existing.model_name = rec.model_name;
                }
                return;
            }
        }
        inner.recent_sessions.push_front(rec);
        while inner.recent_sessions.len() > 48 {
            inner.recent_sessions.pop_back();
        }
    }

    fn insert_pending_locked(inner: &mut InnerState, slot: PendingSlot) {
        if !slot.conversation_id.is_empty() {
            let conv_id = slot.conversation_id.clone();
            let mut idx = 0;
            while idx < inner.pending_slots.len() {
                if inner.pending_slots[idx].conversation_id == conv_id {
                    let old = inner.pending_slots.remove(idx);
                    let _ = old.tx.send(json!({}));
                } else {
                    idx += 1;
                }
            }
        }
        inner.pending_slots.push(slot);
    }

    fn pending_snapshots_locked(inner: &InnerState) -> Vec<PendingSnapshot> {
        inner
            .pending_slots
            .iter()
            .rev()
            .map(|p| PendingSnapshot {
                request_id: p.request_id.clone(),
                kind: p.kind.clone(),
                workspace_name: p.workspace_name.clone(),
                summary: p.summary.clone(),
                waiting_seconds: p.created_at.elapsed().as_secs(),
            })
            .collect()
    }

    fn pending_desc_locked(inner: &InnerState) -> String {
        if inner.pending_slots.is_empty() {
            return "无".to_string();
        }
        inner
            .pending_slots
            .iter()
            .rev()
            .map(|p| format!("{} ({})", p.workspace_name, p.kind))
            .collect::<Vec<_>>()
            .join("、")
    }

    fn resolve_slot_locked(
        &self,
        guard: &mut InnerState,
        idx: usize,
        instruction: &str,
        outcome_label: &str,
        log_source: &str,
    ) -> ResolvedSlotInfo {
        let slot = guard.pending_slots.remove(idx);
        let out = match slot.kind.as_str() {
            "ask_question" => {
                guard.store.total_questions += 1;
                answer_question_json(instruction)
            }
            "run_command" => {
                let lower = instruction.trim().to_lowercase();
                if matches!(lower.as_str(), "y" | "yes" | "允许" | "同意" | "继续" | "ok") {
                    json!({"decision": "allow"})
                } else {
                    json!({"decision": "deny", "reason": format!("用户拒绝命令并指示：{}", instruction)})
                }
            }
            _ => {
                guard.store.total_synced += 1;
                continue_json(instruction)
            }
        };
        let _ = guard.store.save(&self.store_path);
        Self::push_history_locked(
            guard,
            &slot.workspace_name,
            &slot.kind,
            outcome_label,
            instruction,
        );
        Self::push_log_locked(
            guard,
            "INFO",
            log_source,
            format!("下发下一步指令至 {}：{}", slot.workspace_name, instruction),
        );
        let info = ResolvedSlotInfo {
            workspace_name: slot.workspace_name,
            kind: slot.kind,
        };
        let _ = slot.tx.send(out);
        info
    }

    fn find_pending_index_locked(
        inner: &InnerState,
        request_id: Option<&str>,
        card_message_id: Option<&str>,
        allow_latest_fallback: bool,
    ) -> Option<usize> {
        if let Some(req_id) = request_id.map(str::trim).filter(|s| !s.is_empty()) {
            if let Some(idx) = inner
                .pending_slots
                .iter()
                .position(|p| p.request_id == req_id)
            {
                return Some(idx);
            }
        }
        if let Some(msg_id) = card_message_id.map(str::trim).filter(|s| !s.is_empty()) {
            if let Some(idx) = inner
                .pending_slots
                .iter()
                .position(|p| p.card_message_id.as_deref() == Some(msg_id))
            {
                return Some(idx);
            }
        }
        if allow_latest_fallback && !inner.pending_slots.is_empty() {
            return Some(inner.pending_slots.len() - 1);
        }
        None
    }

    fn find_session_locked(
        inner: &InnerState,
        request_id: Option<&str>,
        card_message_id: Option<&str>,
    ) -> Option<SessionRecord> {
        if let Some(req_id) = request_id.map(str::trim).filter(|s| !s.is_empty()) {
            if let Some(s) = inner
                .recent_sessions
                .iter()
                .find(|s| s.request_id == req_id)
            {
                return Some(s.clone());
            }
        }
        if let Some(msg_id) = card_message_id.map(str::trim).filter(|s| !s.is_empty()) {
            if let Some(s) = inner
                .recent_sessions
                .iter()
                .find(|s| s.card_message_id.as_deref() == Some(msg_id))
            {
                return Some(s.clone());
            }
        }
        inner.recent_sessions.front().cloned()
    }

    pub fn log(&self, level: &str, category: &str, msg: impl Into<String>) {
        if let Ok(mut guard) = self.inner.lock() {
            Self::push_log_locked(&mut guard, level, category, msg);
        }
    }

    pub fn clear_logs(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.logs.clear();
        }
    }

    pub fn set_ws_status(&self, state: &str, message: impl Into<String>) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.ws_state = state.to_string();
            guard.ws_message = message.into();
        }
    }

    pub fn register_ls_context(
        &self,
        ls: LsEndpoint,
        project_id: Option<String>,
        workspace_name: Option<String>,
        workspace_path: Option<String>,
        conversation_id: Option<String>,
    ) {
        if let Ok(mut guard) = self.inner.lock() {
            let has_addr = !ls.address.trim().is_empty() && !ls.csrf_token.trim().is_empty();
            if has_addr {
                guard.ls_endpoint = Some(ls);
                Self::push_log_locked(
                    &mut guard,
                    "INFO",
                    "system",
                    "已同步 Antigravity 本地会话服务连接（支持任务结束后从手机拉起新会话）",
                );
            }
            if project_id.is_some() || workspace_name.is_some() || conversation_id.is_some() {
                Self::record_session_locked(
                    &mut guard,
                    SessionRecord {
                        request_id: String::new(),
                        card_message_id: None,
                        conversation_id: conversation_id.unwrap_or_default(),
                        workspace_name: workspace_name.unwrap_or_else(|| "默认工作区".to_string()),
                        workspace_path: workspace_path.unwrap_or_default(),
                        project_id,
                        environment_id: None,
                        model_name: String::new(),
                        turn_context: TurnContext::default(),
                    },
                );
            }
        }
    }

    pub fn get_config(&self) -> AppConfigDto {
        self.inner
            .lock()
            .map(|g| g.store.config.clone())
            .unwrap_or_default()
    }

    pub fn update_config(&self, mut next: AppConfigDto) -> Result<(), String> {
        if next.feishu_domain.trim().is_empty() {
            next.feishu_domain = "https://open.feishu.cn".to_string();
        }
        if next.wait_timeout_sec < 10 {
            next.wait_timeout_sec = 1800;
        }
        if next.bridge_port == 0 {
            next.bridge_port = 18765;
        }
        let mut guard = self.inner.lock().map_err(|_| "lock poisoned")?;
        guard.store.config = next;
        guard.store.save(&self.store_path)?;
        Self::push_log_locked(&mut guard, "INFO", "system", "配置已更新并保存");
        Ok(())
    }

    pub fn set_mode(&self, mode: WorkMode) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.store.mode = mode;
            let _ = guard.store.save(&self.store_path);
            Self::push_log_locked(
                &mut guard,
                "INFO",
                "system",
                format!("切换工作模式为：{}", mode.label()),
            );
            if matches!(mode, WorkMode::Paused | WorkMode::NotifyOnly) {
                for slot in guard.pending_slots.drain(..) {
                    let _ = slot.tx.send(json!({}));
                }
            }
        }
    }

    pub fn release_pending(&self) -> bool {
        self.release_pending_by_id(None)
    }

    pub fn release_pending_by_id(&self, request_id: Option<&str>) -> bool {
        if let Ok(mut guard) = self.inner.lock() {
            let idx = Self::find_pending_index_locked(&guard, request_id, None, request_id.is_none());
            if let Some(i) = idx {
                let slot = guard.pending_slots.remove(i);
                Self::push_history_locked(
                    &mut guard,
                    &slot.workspace_name,
                    &slot.kind,
                    "释放回电脑",
                    "手动释放挂起等待",
                );
                Self::push_log_locked(
                    &mut guard,
                    "INFO",
                    "hook",
                    format!("已释放工作区 {} 的等待任务", slot.workspace_name),
                );
                let _ = slot.tx.send(json!({}));
                return true;
            }
        }
        false
    }

    pub fn resolve_pending_with_instruction(&self, instruction: &str) -> bool {
        self.resolve_pending_by_id(None, instruction)
    }

    pub fn resolve_pending_by_id(&self, request_id: Option<&str>, instruction: &str) -> bool {
        let mut guard = match self.inner.lock() {
            Ok(g) => g,
            Err(_) => return false,
        };
        let idx = Self::find_pending_index_locked(&guard, request_id, None, request_id.is_none());
        if let Some(i) = idx {
            self.resolve_slot_locked(&mut guard, i, instruction, "批准继续", "hook");
            return true;
        }
        false
    }

    pub fn clear_queued_instruction(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.queued_instruction = None;
        }
    }

    pub fn unbind_user(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.store.bound_open_id.clear();
            guard.store.bound_chat_id.clear();
            let _ = guard.store.save(&self.store_path);
            Self::push_log_locked(&mut guard, "WARN", "feishu", "已解除飞书手机账号绑定");
        }
    }

    pub fn snapshot(&self) -> StatusSnapshot {
        let guard = self.inner.lock().unwrap();
        let pending_list = Self::pending_snapshots_locked(&guard);
        StatusSnapshot {
            mode: guard.store.mode,
            bound_open_id: guard.store.bound_open_id.clone(),
            bound_chat_id: guard.store.bound_chat_id.clone(),
            pending: pending_list.first().cloned(),
            pending_list,
        }
    }

    pub fn dashboard_state(
        &self,
        plugin_installed: bool,
        plugin_path: String,
        hook_exe_path: String,
    ) -> DashboardState {
        let guard = self.inner.lock().unwrap();
        let pending_list = Self::pending_snapshots_locked(&guard);
        DashboardState {
            mode: guard.store.mode,
            ws_state: guard.ws_state.clone(),
            ws_message: guard.ws_message.clone(),
            bound_open_id: guard.store.bound_open_id.clone(),
            bound_chat_id: guard.store.bound_chat_id.clone(),
            pending: pending_list.first().cloned(),
            pending_list,
            ls_connected: guard.ls_endpoint.is_some(),
            queued_instruction: guard.queued_instruction.clone(),
            total_synced: guard.store.total_synced,
            total_questions: guard.store.total_questions,
            plugin_installed,
            plugin_path,
            hook_exe_path,
            config: guard.store.config.clone(),
            history: guard.history.iter().cloned().collect(),
            logs: guard.logs.iter().cloned().collect(),
        }
    }

    pub async fn send_test_card(&self) -> Result<String, String> {
        let (chat_id, card) = {
            let guard = self.inner.lock().map_err(|_| "lock poisoned")?;
            if guard.store.bound_chat_id.is_empty() {
                return Err("尚未绑定手机会话：请先在安卓飞书找到你的机器人并发送任意消息（如“你好”）完成自动绑定".to_string());
            }
            let pending_desc = Self::pending_desc_locked(&guard);
            let c = build_welcome_card(
                guard.store.mode,
                guard.store.config.command_guard,
                &pending_desc,
                guard.queued_instruction.as_deref(),
            );
            (guard.store.bound_chat_id.clone(), c)
        };
        self.notifier.send_card(&chat_id, &card).await?;
        self.log("INFO", "feishu", "已向安卓飞书发送测试控制卡片");
        Ok("测试控制卡片已推送至你的安卓飞书！".to_string())
    }

    // ------------------------------------------------------------------
    // Antigravity Hook Entry Point
    // ------------------------------------------------------------------
    pub async fn handle_hook_event(&self, payload: Value) -> Value {
        let event_name = payload
            .get("hookEventName")
            .and_then(|v| v.as_str())
            .unwrap_or("");

        let env_meta = extract_hook_env(&payload);
        if let Some(ls) = env_meta.ls_endpoint.clone() {
            if let Ok(mut guard) = self.inner.lock() {
                guard.ls_endpoint = Some(ls);
            }
        }

        if event_name == "SessionStart" {
            let conv_id = payload
                .get("conversationId")
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .or(env_meta.conversation_id.clone())
                .unwrap_or_default();
            let workspace = workspace_label(&payload);
            let ws_path = workspace_path_str(&payload);
            let model_name = payload
                .get("modelName")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let is_subagent = env_meta
                .root_conversation_id
                .as_deref()
                .map(|root| !root.is_empty() && !conv_id.is_empty() && root != conv_id)
                .unwrap_or(false);
            if !is_subagent {
                if let Ok(mut guard) = self.inner.lock() {
                    Self::record_session_locked(
                        &mut guard,
                        SessionRecord {
                            request_id: String::new(),
                            card_message_id: None,
                            conversation_id: conv_id,
                            workspace_name: workspace,
                            workspace_path: ws_path,
                            project_id: env_meta.project_id,
                            environment_id: None,
                            model_name,
                            turn_context: TurnContext::default(),
                        },
                    );
                }
            }
            return json!({});
        }

        let (mode, chat_id, command_guard, timeout_sec) = {
            let guard = self.inner.lock().unwrap();
            (
                guard.store.mode,
                guard.store.bound_chat_id.clone(),
                guard.store.config.command_guard,
                guard.store.config.wait_timeout_sec,
            )
        };

        if mode == WorkMode::Paused || chat_id.is_empty() {
            return json!({});
        }

        match event_name {
            "Stop" => {
                self.handle_stop_hook(&payload, &env_meta, mode, &chat_id, timeout_sec)
                    .await
            }
            "PreToolUse" if mode == WorkMode::Remote => {
                self.handle_pre_tool_hook(&payload, &chat_id, command_guard, timeout_sec)
                    .await
            }
            _ => json!({}),
        }
    }

    async fn handle_stop_hook(
        &self,
        payload: &Value,
        env_meta: &HookEnvMeta,
        mode: WorkMode,
        chat_id: &str,
        timeout_sec: u64,
    ) -> Value {
        if payload.get("fullyIdle").and_then(|v| v.as_bool()) == Some(false) {
            return json!({});
        }
        let term_reason = payload
            .get("terminationReason")
            .and_then(|v| v.as_str())
            .unwrap_or("NO_TOOL_CALL");
        if term_reason == "USER_CANCELED" {
            return json!({});
        }

        let conv_id = payload
            .get("conversationId")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .or_else(|| env_meta.conversation_id.clone())
            .unwrap_or_default();

        // Subagent detection #1: explicit parentConversationId or root != current conversation
        let explicit_parent = payload
            .get("parentConversationId")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_some();
        let root_mismatch = env_meta
            .root_conversation_id
            .as_deref()
            .map(|root| !root.is_empty() && !conv_id.is_empty() && root != conv_id)
            .unwrap_or(false);
        if explicit_parent || root_mismatch {
            self.log(
                "INFO",
                "hook",
                format!("跳过子 Agent 的 Stop 钩子 ({})，避免阻塞父任务", conv_id),
            );
            return json!({});
        }

        // Subagent detection #2 + projectId resolution via GetConversation
        let mut resolved_project_id = env_meta.project_id.clone();
        let mut resolved_env_id: Option<String> = None;
        let ls_opt = self.inner.lock().ok().and_then(|g| g.ls_endpoint.clone());
        if let (Some(ls), true) = (ls_opt, !conv_id.is_empty()) {
            if let Ok(meta) = self.launcher.get_conversation(&ls, &conv_id).await {
                if meta.parent_conversation_id.is_some() {
                    self.log(
                        "INFO",
                        "hook",
                        format!("经会话元数据识别为子 Agent ({})，直接放行不阻塞", conv_id),
                    );
                    return json!({});
                }
                if resolved_project_id.is_none() {
                    resolved_project_id = meta.project_id;
                }
                resolved_env_id = meta.environment_id;
            }
        }

        let workspace = workspace_label(payload);
        let ws_path = workspace_path_str(payload);
        let model_name = payload
            .get("modelName")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        if term_reason != "NO_TOOL_CALL" {
            let mut msg = format!("对话因 `{}` 停止。", term_reason);
            if let Some(err) = payload.get("error").and_then(|e| e.as_str()) {
                if !err.trim().is_empty() {
                    msg.push_str(&format!("\n错误信息：{}", err.trim()));
                }
            }
            if term_reason == "MAX_FORCED_INVOCATIONS" {
                msg.push_str("\n已达到单轮连续远程推进上限，可直接在聊天框输入下阶段计划拉起新会话继续。");
            }
            if let Ok(mut guard) = self.inner.lock() {
                Self::record_session_locked(
                    &mut guard,
                    SessionRecord {
                        request_id: String::new(),
                        card_message_id: None,
                        conversation_id: conv_id,
                        workspace_name: workspace.clone(),
                        workspace_path: ws_path,
                        project_id: resolved_project_id,
                        environment_id: resolved_env_id,
                        model_name,
                        turn_context: TurnContext::default(),
                    },
                );
            }
            let _ = self
                .notifier
                .send_card(
                    chat_id,
                    &build_alert_card("⚠️ Antigravity 任务停止提醒", &workspace, &msg),
                )
                .await;
            return json!({});
        }

        let ctx = extract_turn_context(
            payload
                .get("transcriptPath")
                .and_then(|v| v.as_str())
                .unwrap_or(""),
            payload
                .get("artifactDirectoryPath")
                .and_then(|v| v.as_str())
                .unwrap_or(""),
            payload
                .get("lastUserInput")
                .and_then(|v| v.as_str())
                .unwrap_or(""),
        );

        let maybe_queued = {
            let mut guard = self.inner.lock().unwrap();
            guard.last_context = Some(ctx.clone());
            if mode == WorkMode::Remote {
                if let Some(q) = guard.queued_instruction.take() {
                    guard.store.total_synced += 1;
                    let _ = guard.store.save(&self.store_path);
                    Self::push_history_locked(&mut guard, &workspace, "Stop", "排队自动继续", &q);
                    Self::push_log_locked(
                        &mut guard,
                        "INFO",
                        "hook",
                        format!("自动消费排队指令至 {}：{}", workspace, q),
                    );
                    Some(q)
                } else {
                    None
                }
            } else {
                None
            }
        };

        if let Some(queued) = maybe_queued {
            let _ = self
                .notifier
                .send_text(
                    chat_id,
                    &format!("🚀 当前步骤已完成，自动下发你预设的排队指令：\n「{}」", queued),
                )
                .await;
            return continue_json(&queued);
        }

        let req_id = format!("req_{}", &Uuid::new_v4().simple().to_string()[..10]);
        let artifact_names: Vec<String> = ctx.artifacts.iter().map(|a| a.name.clone()).collect();

        if mode == WorkMode::NotifyOnly {
            {
                let mut guard = self.inner.lock().unwrap();
                Self::record_session_locked(
                    &mut guard,
                    SessionRecord {
                        request_id: req_id.clone(),
                        card_message_id: None,
                        conversation_id: conv_id,
                        workspace_name: workspace.clone(),
                        workspace_path: ws_path,
                        project_id: resolved_project_id,
                        environment_id: resolved_env_id,
                        model_name,
                        turn_context: ctx.clone(),
                    },
                );
            }
            let card = build_stop_card(
                &req_id,
                &workspace,
                &ctx.user_request,
                &ctx.latest_response,
                &artifact_names,
                false,
            );
            let sent_msg_id = self.notifier.send_card(chat_id, &card).await.ok();
            if let Ok(mut guard) = self.inner.lock() {
                if let Some(mid) = sent_msg_id.filter(|s| !s.is_empty()) {
                    if let Some(s) = guard
                        .recent_sessions
                        .iter_mut()
                        .find(|s| s.request_id == req_id)
                    {
                        s.card_message_id = Some(mid);
                    }
                }
                Self::push_history_locked(
                    &mut guard,
                    &workspace,
                    "Stop",
                    "仅通知",
                    &ctx.latest_response,
                );
                Self::push_log_locked(
                    &mut guard,
                    "INFO",
                    "feishu",
                    format!("已推送 {} 完成通知卡片（仅通知模式，可在卡片输入下阶段计划）", workspace),
                );
            }
            return json!({});
        }

        // Remote wait mode — multi-workspace non-overwriting slot
        let (tx, rx) = oneshot::channel();
        {
            let mut guard = self.inner.lock().unwrap();
            Self::record_session_locked(
                &mut guard,
                SessionRecord {
                    request_id: req_id.clone(),
                    card_message_id: None,
                    conversation_id: conv_id.clone(),
                    workspace_name: workspace.clone(),
                    workspace_path: ws_path,
                    project_id: resolved_project_id,
                    environment_id: resolved_env_id,
                    model_name,
                    turn_context: ctx.clone(),
                },
            );
            Self::insert_pending_locked(
                &mut guard,
                PendingSlot {
                    request_id: req_id.clone(),
                    conversation_id: conv_id,
                    kind: "stop".to_string(),
                    workspace_name: workspace.clone(),
                    summary: ctx.latest_response.chars().take(280).collect(),
                    card_message_id: None,
                    created_at: Instant::now(),
                    tx,
                },
            );
            Self::push_log_locked(
                &mut guard,
                "INFO",
                "hook",
                format!("工作区 {} 完成当前步，已推送飞书并挂起等待手机指令", workspace),
            );
        }

        let card = build_stop_card(
            &req_id,
            &workspace,
            &ctx.user_request,
            &ctx.latest_response,
            &artifact_names,
            true,
        );
        match self.notifier.send_card(chat_id, &card).await {
            Ok(msg_id) => {
                if !msg_id.is_empty() {
                    if let Ok(mut guard) = self.inner.lock() {
                        if let Some(slot) = guard
                            .pending_slots
                            .iter_mut()
                            .find(|p| p.request_id == req_id)
                        {
                            slot.card_message_id = Some(msg_id.clone());
                        }
                        if let Some(sess) = guard
                            .recent_sessions
                            .iter_mut()
                            .find(|s| s.request_id == req_id)
                        {
                            sess.card_message_id = Some(msg_id);
                        }
                    }
                }
            }
            Err(e) => {
                self.log("ERROR", "feishu", format!("推送飞书卡片失败，自动放行：{}", e));
                if let Ok(mut guard) = self.inner.lock() {
                    guard.pending_slots.retain(|p| p.request_id != req_id);
                }
                return json!({});
            }
        }

        match tokio::time::timeout(Duration::from_secs(timeout_sec), rx).await {
            Ok(Ok(val)) => val,
            _ => {
                let removed = if let Ok(mut guard) = self.inner.lock() {
                    let before = guard.pending_slots.len();
                    guard.pending_slots.retain(|p| p.request_id != req_id);
                    let was_present = guard.pending_slots.len() < before;
                    if was_present {
                        Self::push_history_locked(
                            &mut guard,
                            &workspace,
                            "Stop",
                            "等待超时",
                            "自动释放回电脑端",
                        );
                    }
                    was_present
                } else {
                    false
                };
                if removed {
                    let _ = self
                        .notifier
                        .send_text(
                            chat_id,
                            &format!(
                                "⏰ 工作区 `{}` 等待手机回复超时，已自动释放回电脑端（后续仍可直接在原卡片输入下阶段计划拉起新会话）。",
                                workspace
                            ),
                        )
                        .await;
                }
                json!({})
            }
        }
    }

    async fn handle_pre_tool_hook(
        &self,
        payload: &Value,
        chat_id: &str,
        command_guard: bool,
        timeout_sec: u64,
    ) -> Value {
        let Some(tc) = payload.get("toolCall") else {
            return json!({});
        };
        let tool_name = tc.get("name").and_then(|v| v.as_str()).unwrap_or("");
        let args = tc.get("args").cloned().unwrap_or_else(|| json!({}));
        let workspace = workspace_label(payload);
        let conv_id = payload
            .get("conversationId")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        if tool_name == "ask_question" {
            let questions = args
                .get("questions")
                .and_then(|q| q.as_array())
                .cloned()
                .unwrap_or_default();
            let req_id = format!("req_{}", &Uuid::new_v4().simple().to_string()[..10]);
            let first_q = questions
                .first()
                .and_then(|q| q.get("question"))
                .and_then(|v| v.as_str())
                .unwrap_or("AI 提问等待选择")
                .to_string();

            let (tx, rx) = oneshot::channel();
            {
                let mut guard = self.inner.lock().unwrap();
                Self::insert_pending_locked(
                    &mut guard,
                    PendingSlot {
                        request_id: req_id.clone(),
                        conversation_id: conv_id,
                        kind: "ask_question".to_string(),
                        workspace_name: workspace.clone(),
                        summary: first_q,
                        card_message_id: None,
                        created_at: Instant::now(),
                        tx,
                    },
                );
                Self::push_log_locked(
                    &mut guard,
                    "INFO",
                    "hook",
                    format!("拦截 ask_question 推送至手机选择 ({})", workspace),
                );
            }

            let card = build_ask_question_card(&req_id, &workspace, &questions);
            match self.notifier.send_card(chat_id, &card).await {
                Ok(msg_id) => {
                    if !msg_id.is_empty() {
                        if let Ok(mut guard) = self.inner.lock() {
                            if let Some(slot) = guard
                                .pending_slots
                                .iter_mut()
                                .find(|p| p.request_id == req_id)
                            {
                                slot.card_message_id = Some(msg_id);
                            }
                        }
                    }
                }
                Err(_) => {
                    if let Ok(mut guard) = self.inner.lock() {
                        guard.pending_slots.retain(|p| p.request_id != req_id);
                    }
                    return json!({});
                }
            }
            return match tokio::time::timeout(Duration::from_secs(timeout_sec), rx).await {
                Ok(Ok(val)) => val,
                _ => {
                    if let Ok(mut guard) = self.inner.lock() {
                        guard.pending_slots.retain(|p| p.request_id != req_id);
                    }
                    json!({})
                }
            };
        }

        if tool_name == "run_command" && command_guard {
            let cmd_line = args
                .get("CommandLine")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let summary = args
                .get("toolSummary")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let req_id = format!("req_{}", &Uuid::new_v4().simple().to_string()[..10]);

            let (tx, rx) = oneshot::channel();
            {
                let mut guard = self.inner.lock().unwrap();
                Self::insert_pending_locked(
                    &mut guard,
                    PendingSlot {
                        request_id: req_id.clone(),
                        conversation_id: conv_id,
                        kind: "run_command".to_string(),
                        workspace_name: workspace.clone(),
                        summary: format!("待审批命令: {}", cmd_line),
                        card_message_id: None,
                        created_at: Instant::now(),
                        tx,
                    },
                );
            }

            let card = build_command_guard_card(&req_id, &workspace, cmd_line, summary);
            match self.notifier.send_card(chat_id, &card).await {
                Ok(msg_id) => {
                    if !msg_id.is_empty() {
                        if let Ok(mut guard) = self.inner.lock() {
                            if let Some(slot) = guard
                                .pending_slots
                                .iter_mut()
                                .find(|p| p.request_id == req_id)
                            {
                                slot.card_message_id = Some(msg_id);
                            }
                        }
                    }
                }
                Err(_) => {
                    if let Ok(mut guard) = self.inner.lock() {
                        guard.pending_slots.retain(|p| p.request_id != req_id);
                    }
                    return json!({});
                }
            }
            return match tokio::time::timeout(Duration::from_secs(timeout_sec), rx).await {
                Ok(Ok(val)) => val,
                _ => {
                    if let Ok(mut guard) = self.inner.lock() {
                        guard.pending_slots.retain(|p| p.request_id != req_id);
                    }
                    json!({"decision": "ask", "reason": "手机审批超时"})
                }
            };
        }

        json!({})
    }

    // ------------------------------------------------------------------
    // Launch New Conversation After Previous Turn Ended
    // ------------------------------------------------------------------
    async fn launch_continuation_conversation(
        &self,
        chat_id: &str,
        request_id: Option<&str>,
        card_message_id: Option<&str>,
        instruction: &str,
    ) -> bool {
        let (ls_opt, session_opt, mode) = {
            let guard = self.inner.lock().unwrap();
            let sess = Self::find_session_locked(&guard, request_id, card_message_id);
            (guard.ls_endpoint.clone(), sess, guard.store.mode)
        };

        let Some(ls) = ls_opt else {
            {
                let mut guard = self.inner.lock().unwrap();
                guard.queued_instruction = Some(instruction.to_string());
                Self::push_log_locked(
                    &mut guard,
                    "WARN",
                    "feishu",
                    format!("原任务已结束且未捕获 Antigravity 会话接口，暂存排队指令：{}", instruction),
                );
            }
            let tip = if mode == WorkMode::Remote {
                format!(
                    "📌 原任务回合已结束，暂未获取到 Antigravity 本地会话接口凭证，已暂存至【下一步排队队列】：\n「{}」\n请先确保插件已更新为最新版并在电脑端触发一次会话（重启或发一句任意消息），此后任务结束后即可直接从手机拉起新会话执行。",
                    instruction
                )
            } else {
                format!(
                    "📌 原任务回合已结束，暂未获取到 Antigravity 本地会话接口凭证，已暂存指令「{}」。建议发 `/remote` 开启远程值守模式，或在电脑端触发一次新会话以自动同步连接。",
                    instruction
                )
            };
            if !chat_id.is_empty() {
                let _ = self.notifier.send_text(chat_id, &tip).await;
            }
            return false;
        };

        let mut project_id = session_opt.as_ref().and_then(|s| s.project_id.clone());
        let mut environment_id = session_opt.as_ref().and_then(|s| s.environment_id.clone());
        if project_id.is_none() {
            if let Some(conv_id) = session_opt
                .as_ref()
                .map(|s| s.conversation_id.as_str())
                .filter(|c| !c.is_empty())
            {
                if let Ok(meta) = self.launcher.get_conversation(&ls, conv_id).await {
                    project_id = meta.project_id;
                    environment_id = meta.environment_id;
                }
            }
        }

        let ws_name = session_opt
            .as_ref()
            .map(|s| s.workspace_name.clone())
            .filter(|w| !w.is_empty())
            .unwrap_or_else(|| "默认工作区".to_string());
        let model = session_opt
            .as_ref()
            .map(|s| s.model_name.clone())
            .filter(|m| !m.trim().is_empty() && !m.eq_ignore_ascii_case("auto"));

        let short_preview: String = instruction.trim().chars().take(28).collect();
        let title = format!("[飞书续接] {}: {}", ws_name, short_preview);
        let prompt_text = build_continuation_prompt(session_opt.as_ref(), instruction);

        match self
            .launcher
            .create_conversation(
                &ls,
                LaunchConversationRequest {
                    project_id,
                    environment_id,
                    title: Some(title),
                    model,
                    prompt_text,
                },
            )
            .await
        {
            Ok(new_conv_id) => {
                if let Ok(mut guard) = self.inner.lock() {
                    guard.store.total_synced += 1;
                    let _ = guard.store.save(&self.store_path);
                    Self::push_history_locked(
                        &mut guard,
                        &ws_name,
                        "Continue",
                        "新建会话继续",
                        instruction,
                    );
                    Self::push_log_locked(
                        &mut guard,
                        "INFO",
                        "feishu",
                        format!(
                            "已为工作区 {} 拉起新会话 ({}) 执行下阶段计划：{}",
                            ws_name, new_conv_id, instruction
                        ),
                    );
                }
                if !chat_id.is_empty() {
                    let preview: String = instruction.trim().chars().take(80).collect();
                    let _ = self
                        .notifier
                        .send_text(
                            chat_id,
                            &format!(
                                "🚀 原任务回合已结束，已为你自动拉起新的 Antigravity 会话继续执行！\n工作区：`{}`\n下阶段计划：「{}」",
                                ws_name, preview
                            ),
                        )
                        .await;
                }
                true
            }
            Err(err) => {
                if let Ok(mut guard) = self.inner.lock() {
                    guard.queued_instruction = Some(instruction.to_string());
                    Self::push_log_locked(
                        &mut guard,
                        "ERROR",
                        "feishu",
                        format!("拉起新 Antigravity 会话失败：{}", err),
                    );
                }
                if !chat_id.is_empty() {
                    let _ = self
                        .notifier
                        .send_text(
                            chat_id,
                            &format!(
                                "⚠️ 自动拉起新会话失败（{}），已暂存指令至排队队列：「{}」",
                                err, instruction
                            ),
                        )
                        .await;
                }
                false
            }
        }
    }

    // ------------------------------------------------------------------
    // Feishu Text & Card Callback Handlers
    // ------------------------------------------------------------------
    pub async fn handle_feishu_text(
        &self,
        open_id: &str,
        chat_id: &str,
        text: &str,
        msg_id: &str,
    ) {
        self.handle_feishu_text_with_reply(open_id, chat_id, text, msg_id, None)
            .await;
    }

    pub async fn handle_feishu_text_with_reply(
        &self,
        open_id: &str,
        chat_id: &str,
        text: &str,
        msg_id: &str,
        parent_id: Option<&str>,
    ) {
        let cleaned = text.trim();
        if cleaned.is_empty() {
            return;
        }

        enum AuthOutcome {
            WelcomeBind(Value),
            NeedPairing,
            WrongPairing,
            Intruder,
            Authorized,
        }

        let auth = {
            let mut guard = self.inner.lock().unwrap();
            if !msg_id.is_empty() {
                if guard.seen_messages.iter().any(|m| m == msg_id) {
                    return;
                }
                guard.seen_messages.push_back(msg_id.to_string());
                while guard.seen_messages.len() > 500 {
                    guard.seen_messages.pop_front();
                }
            }

            if guard.store.bound_open_id.is_empty() {
                let code = guard.store.config.pairing_code.trim().to_string();
                if !code.is_empty() {
                    if let Some(rest) = cleaned
                        .strip_prefix("/bind ")
                        .or_else(|| cleaned.strip_prefix("绑定 "))
                    {
                        if rest.trim() == code {
                            guard.store.bound_open_id = open_id.to_string();
                            guard.store.bound_chat_id = chat_id.to_string();
                            let _ = guard.store.save(&self.store_path);
                            Self::push_log_locked(
                                &mut guard,
                                "INFO",
                                "feishu",
                                format!("配对成功，已绑定手机会话 {}", chat_id),
                            );
                            let p_desc = Self::pending_desc_locked(&guard);
                            let card = build_welcome_card(
                                guard.store.mode,
                                guard.store.config.command_guard,
                                &p_desc,
                                guard.queued_instruction.as_deref(),
                            );
                            AuthOutcome::WelcomeBind(card)
                        } else {
                            AuthOutcome::WrongPairing
                        }
                    } else {
                        AuthOutcome::NeedPairing
                    }
                } else {
                    guard.store.bound_open_id = open_id.to_string();
                    guard.store.bound_chat_id = chat_id.to_string();
                    let _ = guard.store.save(&self.store_path);
                    Self::push_log_locked(
                        &mut guard,
                        "INFO",
                        "feishu",
                        format!("首次发消息自动绑定手机会话 {}", chat_id),
                    );
                    let p_desc = Self::pending_desc_locked(&guard);
                    let card = build_welcome_card(
                        guard.store.mode,
                        guard.store.config.command_guard,
                        &p_desc,
                        guard.queued_instruction.as_deref(),
                    );
                    AuthOutcome::WelcomeBind(card)
                }
            } else if guard.store.bound_open_id != open_id {
                AuthOutcome::Intruder
            } else {
                if !chat_id.is_empty() && guard.store.bound_chat_id != chat_id {
                    guard.store.bound_chat_id = chat_id.to_string();
                    let _ = guard.store.save(&self.store_path);
                }
                AuthOutcome::Authorized
            }
        };

        match auth {
            AuthOutcome::WelcomeBind(card) => {
                let _ = self.notifier.send_card(chat_id, &card).await;
                return;
            }
            AuthOutcome::NeedPairing => {
                let _ = self
                    .notifier
                    .send_text(chat_id, "🔒 当前客户端启用了配对码，请发送 `/bind 你的配对码` 完成绑定。")
                    .await;
                return;
            }
            AuthOutcome::WrongPairing => {
                let _ = self
                    .notifier
                    .send_text(chat_id, "❌ 配对码不正确，请核对桌面端设置。")
                    .await;
                return;
            }
            AuthOutcome::Intruder => {
                let _ = self
                    .notifier
                    .send_text(chat_id, "⛔ 当前电脑客户端已绑定其他飞书账号，拒绝操作。")
                    .await;
                return;
            }
            AuthOutcome::Authorized => {}
        }

        self.log("INFO", "feishu", format!("收到手机飞书消息：{}", cleaned));
        let lower = cleaned.to_lowercase();

        if matches!(lower.as_str(), "/help" | "帮助" | "/status" | "状态") {
            let card = {
                let guard = self.inner.lock().unwrap();
                let p_desc = Self::pending_desc_locked(&guard);
                build_welcome_card(
                    guard.store.mode,
                    guard.store.config.command_guard,
                    &p_desc,
                    guard.queued_instruction.as_deref(),
                )
            };
            let _ = self.notifier.send_card(chat_id, &card).await;
            return;
        }

        if matches!(lower.as_str(), "/remote" | "值守" | "开启值守" | "远程模式") {
            self.set_mode(WorkMode::Remote);
            let _ = self
                .notifier
                .send_text(chat_id, "📱 已切换为【远程值守模式】：电脑每完成一步都会推送并等待你的下一步指令。")
                .await;
            return;
        }

        if matches!(lower.as_str(), "/notify" | "仅通知" | "通知模式") {
            self.set_mode(WorkMode::NotifyOnly);
            let _ = self
                .notifier
                .send_text(chat_id, "🔔 已切换为【仅通知模式】：推送完成进度但不阻塞电脑端，可直接在卡片输入下阶段计划拉起新会话。")
                .await;
            return;
        }

        if matches!(lower.as_str(), "/pc" | "/pause" | "电脑" | "电脑模式" | "暂停") {
            self.set_mode(WorkMode::Paused);
            let _ = self
                .notifier
                .send_text(chat_id, "💻 已切换为【电脑前模式】：已释放挂起任务并暂停推送，离开时发 `/remote` 即可恢复。")
                .await;
            return;
        }

        if matches!(lower.as_str(), "/stop" | "停止" | "结束本轮") {
            let msg = if self.release_pending() {
                "⏸️ 已结束本轮等待，电脑停留在当前步。"
            } else {
                "ℹ️ 当前没有正在等待确认的任务。"
            };
            let _ = self.notifier.send_text(chat_id, msg).await;
            return;
        }

        if matches!(lower.as_str(), "/clear" | "清空队列") {
            self.clear_queued_instruction();
            let _ = self
                .notifier
                .send_text(chat_id, "🗑️ 已清空排队中的下一步指令。")
                .await;
            return;
        }

        if matches!(lower.as_str(), "/guard on" | "开启审批") {
            if let Ok(mut guard) = self.inner.lock() {
                guard.store.config.command_guard = true;
                let _ = guard.store.save(&self.store_path);
            }
            let _ = self
                .notifier
                .send_text(chat_id, "🛡️ 已开启终端命令手机远程审批。")
                .await;
            return;
        }

        if matches!(lower.as_str(), "/guard off" | "关闭审批") {
            if let Ok(mut guard) = self.inner.lock() {
                guard.store.config.command_guard = false;
                let _ = guard.store.save(&self.store_path);
            }
            let _ = self
                .notifier
                .send_text(chat_id, "✅ 已关闭终端命令手机远程审批。")
                .await;
            return;
        }

        if matches!(lower.as_str(), "/full" | "全文") {
            self.send_full_context(chat_id, false, None, parent_id).await;
            return;
        }

        if matches!(lower.as_str(), "/plan" | "计划") {
            self.send_full_context(chat_id, true, None, parent_id).await;
            return;
        }

        let explicit_queue = cleaned
            .strip_prefix("/queue ")
            .or_else(|| cleaned.strip_prefix("排队 "))
            .map(|s| s.trim());

        if let Some(q_text) = explicit_queue {
            if !q_text.is_empty() {
                let mode = {
                    let mut guard = self.inner.lock().unwrap();
                    guard.queued_instruction = Some(q_text.to_string());
                    Self::push_log_locked(
                        &mut guard,
                        "INFO",
                        "feishu",
                        format!("手动存入下一步排队指令：{}", q_text),
                    );
                    guard.store.mode
                };
                let reply = if mode == WorkMode::Remote {
                    format!(
                        "📌 已加入【下一步指令队列】：\n「{}」\n待电脑当前步骤一结束将自动下发执行（发 `/clear` 可取消）。",
                        q_text
                    )
                } else {
                    format!(
                        "📌 已暂存指令「{}」，但当前处于非值守模式，如需自动接力请发送 `/remote`。",
                        q_text
                    )
                };
                let _ = self.notifier.send_text(chat_id, &reply).await;
                return;
            }
        }

        let effective = cleaned;
        let clean_parent = parent_id.map(str::trim).filter(|s| !s.is_empty());

        // 1. Check whether user explicitly quoted a known card message
        let (quoted_known_session, resolved_info) = {
            let mut guard = self.inner.lock().unwrap();
            let quoted_is_known = clean_parent
                .map(|pid| {
                    guard
                        .pending_slots
                        .iter()
                        .any(|p| p.card_message_id.as_deref() == Some(pid))
                        || guard
                            .recent_sessions
                            .iter()
                            .any(|s| s.card_message_id.as_deref() == Some(pid))
                })
                .unwrap_or(false);

            let idx = if quoted_is_known {
                Self::find_pending_index_locked(&guard, None, clean_parent, false)
            } else {
                Self::find_pending_index_locked(&guard, None, None, true)
            };

            let info = idx.map(|i| {
                self.resolve_slot_locked(&mut guard, i, effective, "批准继续", "feishu")
            });
            (quoted_is_known, info)
        };

        if let Some(info) = resolved_info {
            let preview: String = effective.chars().take(70).collect();
            let _ = self
                .notifier
                .send_text(
                    chat_id,
                    &format!(
                        "⚡ 已传回工作区 `{}` 继续执行（{}）：「{}」",
                        info.workspace_name, info.kind, preview
                    ),
                )
                .await;
            return;
        }

        // 2. If user quoted a completed card -> directly launch continuation for THAT card
        if quoted_known_session {
            self.launch_continuation_conversation(chat_id, None, clean_parent, effective)
                .await;
            return;
        }

        // 3. No active pending slot: check if latest conversation is currently RUNNING or IDLE
        let (ls_opt, latest_conv_id, mode) = {
            let guard = self.inner.lock().unwrap();
            (
                guard.ls_endpoint.clone(),
                guard
                    .recent_sessions
                    .front()
                    .map(|s| s.conversation_id.clone())
                    .unwrap_or_default(),
                guard.store.mode,
            )
        };

        if let Some(ls) = ls_opt {
            let is_running = if !latest_conv_id.is_empty() {
                match self.launcher.get_conversation(&ls, &latest_conv_id).await {
                    Ok(meta) => meta.run_state == "RUN_STATE_RUNNING",
                    Err(_) => false,
                }
            } else {
                false
            };

            if !is_running {
                self.launch_continuation_conversation(chat_id, None, None, effective)
                    .await;
                return;
            }
        }

        // 4. AI is still running (or no LS endpoint captured yet) -> queue for next Stop hook
        {
            let mut guard = self.inner.lock().unwrap();
            guard.queued_instruction = Some(effective.to_string());
            Self::push_log_locked(
                &mut guard,
                "INFO",
                "feishu",
                format!("已存入下一步排队指令：{}", effective),
            );
        }

        let reply = if mode == WorkMode::Remote {
            format!(
                "📌 检测到电脑端任务正在执行中，已加入【下一步指令队列】：\n「{}」\n当前步骤一结束将自动下发执行（发 `/clear` 可取消）。",
                effective
            )
        } else {
            format!(
                "📌 已暂存指令「{}」，但当前处于非值守模式（如需自动接力请发 `/remote`）。",
                effective
            )
        };
        let _ = self.notifier.send_text(chat_id, &reply).await;
    }

    pub async fn send_full_context(
        &self,
        chat_id: &str,
        artifacts_only: bool,
        request_id: Option<&str>,
        card_message_id: Option<&str>,
    ) {
        let ctx = self.inner.lock().ok().and_then(|g| {
            if request_id.is_some() || card_message_id.is_some() {
                Self::find_session_locked(&g, request_id, card_message_id)
                    .map(|s| s.turn_context)
                    .or_else(|| g.last_context.clone())
            } else {
                g.last_context.clone()
            }
        });
        let Some(ctx) = ctx else {
            let _ = self
                .notifier
                .send_text(chat_id, "ℹ️ 暂无最近一轮的对话或计划文档记录。")
                .await;
            return;
        };

        if artifacts_only && !ctx.artifacts.is_empty() {
            for art in ctx.artifacts.iter().take(2) {
                for (i, part) in chunk_chars(&art.content, 3000).into_iter().enumerate() {
                    let title = if i == 0 {
                        format!("📋 【{}】\n", art.name)
                    } else {
                        format!("📋 【{} ({})】\n", art.name, i + 1)
                    };
                    let _ = self.notifier.send_text(chat_id, &(title + &part)).await;
                }
            }
            return;
        }

        if !ctx.latest_response.is_empty() {
            for (i, part) in chunk_chars(&ctx.latest_response, 3000)
                .into_iter()
                .enumerate()
            {
                let title = if i == 0 {
                    "📄 【最新回复全文】\n".to_string()
                } else {
                    format!("📄 【最新回复全文 ({})】\n", i + 1)
                };
                let _ = self.notifier.send_text(chat_id, &(title + &part)).await;
            }
        } else {
            let _ = self
                .notifier
                .send_text(chat_id, "ℹ️ 当前会话暂无长文本或独立计划文档。")
                .await;
        }
    }

    /// Backward-compatible card callback entrypoint.
    pub fn handle_card_action(self: &Arc<Self>, open_id: &str, action_value: &Value) -> Value {
        self.handle_card_event(CardActionEvent {
            open_id: open_id.to_string(),
            action_value: action_value.clone(),
            ..Default::default()
        })
    }

    /// Synchronous <1ms card callback handler satisfying Feishu's strict 3-second callback SLA.
    /// Supports both legacy callback buttons and Card JSON 2.0 `form` submissions (`form_value`).
    pub fn handle_card_event(self: &Arc<Self>, ev: CardActionEvent) -> Value {
        let bound_chat_id = {
            let guard = self.inner.lock().unwrap();
            if !guard.store.bound_open_id.is_empty()
                && !ev.open_id.is_empty()
                && guard.store.bound_open_id != ev.open_id
            {
                return json!({"toast": {"type": "error", "content": "无权操作：该电脑已绑定其他飞书账号"}});
            }
            if !ev.chat_id.is_empty() {
                ev.chat_id.clone()
            } else {
                guard.store.bound_chat_id.clone()
            }
        };

        let action = ev
            .action_value
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let action_name = ev.action_name.trim();

        // Check form submission first (Stop card next_plan, AskQuestion custom_answer, Welcome quick plan)
        let form_text = ev
            .form_value
            .get("next_plan")
            .or_else(|| ev.form_value.get("custom_answer"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let iv = ev.input_value.trim();
                if iv.is_empty() {
                    None
                } else {
                    Some(iv)
                }
            })
            .map(str::to_string);

        let is_form_submit = action_name.starts_with("submit_plan_")
            || action_name.starts_with("submit_answer_")
            || action_name == "submit_new_task"
            || action == "submit_next_plan"
            || ev
                .form_value
                .as_object()
                .map(|m| !m.is_empty())
                .unwrap_or(false);

        if is_form_submit {
            let Some(instruction) = form_text else {
                return json!({"toast": {"type": "warning", "content": "请先在输入框填写下阶段要执行的计划"}});
            };

            let req_id_from_name = action_name
                .strip_prefix("submit_plan_")
                .or_else(|| action_name.strip_prefix("submit_answer_"))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let req_id_from_val = ev
                .action_value
                .get("request_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let req_id = req_id_from_name.or(req_id_from_val);
            let msg_id = if ev.open_message_id.trim().is_empty() {
                None
            } else {
                Some(ev.open_message_id.trim().to_string())
            };
            let allow_fallback = action_name == "submit_new_task";

            let (resolved, has_ls) = {
                let mut guard = self.inner.lock().unwrap();
                let idx = Self::find_pending_index_locked(
                    &guard,
                    req_id.as_deref(),
                    msg_id.as_deref(),
                    allow_fallback,
                );
                let resolved = idx.map(|i| {
                    self.resolve_slot_locked(&mut guard, i, &instruction, "卡片输入继续", "feishu")
                });
                (resolved, guard.ls_endpoint.is_some())
            };

            if let Some(info) = resolved {
                if !bound_chat_id.is_empty() {
                    let this = Arc::clone(self);
                    let chat = bound_chat_id;
                    let ws = info.workspace_name;
                    let preview: String = instruction.chars().take(80).collect();
                    tokio::spawn(async move {
                        let _ = this
                            .notifier
                            .send_text(
                                &chat,
                                &format!("⚡ 已提交下阶段计划至工作区 `{}` 继续执行：「{}」", ws, preview),
                            )
                            .await;
                    });
                }
                return json!({"toast": {"type": "success", "content": "已提交！电脑正在按你的计划继续执行"}});
            }

            // Task already ended -> spawn async continuation conversation launcher!
            let this = Arc::clone(self);
            let chat = bound_chat_id;
            tokio::spawn(async move {
                this.launch_continuation_conversation(
                    &chat,
                    req_id.as_deref(),
                    msg_id.as_deref(),
                    &instruction,
                )
                .await;
            });

            if has_ls {
                return json!({"toast": {"type": "success", "content": "原回合已结束，正在为你拉起新会话执行下阶段计划"}});
            }
            return json!({"toast": {"type": "info", "content": "原回合已结束，已暂存指令（详见聊天框说明）"}});
        }

        if action == "set_mode" {
            let target = match ev.action_value.get("mode").and_then(|v| v.as_str()) {
                Some("notify_only") => WorkMode::NotifyOnly,
                Some("paused") => WorkMode::Paused,
                _ => WorkMode::Remote,
            };
            self.set_mode(target);
            return json!({"toast": {"type": "success", "content": format!("已切换为：{}", target.label())}});
        }

        let req_id = ev
            .action_value
            .get("request_id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let msg_id = if ev.open_message_id.trim().is_empty() {
            None
        } else {
            Some(ev.open_message_id.trim().to_string())
        };

        if action == "send_full" {
            if !bound_chat_id.is_empty() {
                let this = Arc::clone(self);
                let chat = bound_chat_id;
                tokio::spawn(async move {
                    this.send_full_context(&chat, false, req_id.as_deref(), msg_id.as_deref())
                        .await;
                    this.send_full_context(&chat, true, req_id.as_deref(), msg_id.as_deref())
                        .await;
                });
            }
            return json!({"toast": {"type": "info", "content": "正在向聊天框发送完整回复与计划文档..."}});
        }

        let mut guard = self.inner.lock().unwrap();
        let allow_latest = req_id.is_none() && msg_id.is_none();
        let Some(idx) =
            Self::find_pending_index_locked(&guard, req_id.as_deref(), msg_id.as_deref(), allow_latest)
        else {
            return json!({"toast": {"type": "warning", "content": "该任务回合已结束，可在上方输入框填写下阶段计划直接拉起新会话"}});
        };

        match action {
            "continue" => {
                let slot = guard.pending_slots.remove(idx);
                guard.store.total_synced += 1;
                let _ = guard.store.save(&self.store_path);
                Self::push_history_locked(
                    &mut guard,
                    &slot.workspace_name,
                    "Stop",
                    "卡片批准继续",
                    "点击批准并继续执行下一步",
                );
                Self::push_log_locked(
                    &mut guard,
                    "INFO",
                    "feishu",
                    format!("手机点击卡片批准继续 ({})", slot.workspace_name),
                );
                let _ = slot
                    .tx
                    .send(continue_json("批准当前方案/结果，请继续执行下一步计划。"));
                json!({"toast": {"type": "success", "content": "已批准！电脑正在继续执行下一步"}})
            }
            "stop_turn" => {
                let slot = guard.pending_slots.remove(idx);
                Self::push_history_locked(
                    &mut guard,
                    &slot.workspace_name,
                    &slot.kind,
                    "结束本轮",
                    "手机点击本轮结束",
                );
                let _ = slot.tx.send(json!({}));
                json!({"toast": {"type": "info", "content": "已结束本轮等待，停留在当前步骤"}})
            }
            "switch_pc" => {
                guard.store.mode = WorkMode::Paused;
                let _ = guard.store.save(&self.store_path);
                for slot in guard.pending_slots.drain(..) {
                    let _ = slot.tx.send(json!({}));
                }
                json!({"toast": {"type": "info", "content": "已释放并切回电脑前模式"}})
            }
            "answer_option" => {
                let ans = ev
                    .action_value
                    .get("answer")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let slot = guard.pending_slots.remove(idx);
                guard.store.total_questions += 1;
                let _ = guard.store.save(&self.store_path);
                Self::push_history_locked(
                    &mut guard,
                    &slot.workspace_name,
                    "ask_question",
                    "手机已回答",
                    ans,
                );
                let _ = slot.tx.send(answer_question_json(ans));
                json!({"toast": {"type": "success", "content": "已提交选择！电脑继续执行中"}})
            }
            "approve_cmd" => {
                let slot = guard.pending_slots.remove(idx);
                Self::push_history_locked(
                    &mut guard,
                    &slot.workspace_name,
                    "run_command",
                    "允许执行",
                    &slot.summary,
                );
                let _ = slot.tx.send(json!({"decision": "allow"}));
                json!({"toast": {"type": "success", "content": "已允许电脑执行该命令"}})
            }
            "deny_cmd" => {
                let slot = guard.pending_slots.remove(idx);
                Self::push_history_locked(
                    &mut guard,
                    &slot.workspace_name,
                    "run_command",
                    "拒绝执行",
                    &slot.summary,
                );
                let _ = slot.tx.send(
                    json!({"decision": "deny", "reason": "用户在手机飞书拒绝执行该终端命令。"}),
                );
                json!({"toast": {"type": "warning", "content": "已拒绝该命令执行"}})
            }
            _ => json!({"toast": {"type": "info", "content": "操作已收到"}}),
        }
    }
}
