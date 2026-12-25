use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::oneshot;
use uuid::Uuid;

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
}

struct PendingSlot {
    request_id: String,
    kind: String,
    workspace_name: String,
    summary: String,
    created_at: Instant,
    tx: oneshot::Sender<Value>,
}

struct InnerState {
    store: PersistedStore,
    ws_state: String,
    ws_message: String,
    seen_messages: VecDeque<String>,
    pending: Option<PendingSlot>,
    queued_instruction: Option<String>,
    last_context: Option<TurnContext>,
    history: VecDeque<HistoryRecord>,
    logs: VecDeque<LogEntry>,
    next_log_id: u64,
}

fn now_hms() -> String {
    Local::now().format("%H:%M:%S").to_string()
}

fn workspace_label(payload: &Value) -> String {
    if let Some(arr) = payload.get("workspacePaths").and_then(|v| v.as_array()) {
        if let Some(first) = arr.first().and_then(|v| v.as_str()) {
            let trimmed = first.trim_end_matches(&['/', '\\'][..]);
            if let Some(name) = Path::new(trimmed).file_name().and_then(|n| n.to_str()) {
                if !name.is_empty() {
                    return name.to_string();
                }
            }
            return trimmed.to_string();
        }
    }
    if let Some(cwd) = payload.get("cwd").and_then(|v| v.as_str()) {
        let trimmed = cwd.trim_end_matches(&['/', '\\'][..]);
        if let Some(name) = Path::new(trimmed).file_name().and_then(|n| n.to_str()) {
            if !name.is_empty() {
                return name.to_string();
            }
        }
    }
    "默认工作区".to_string()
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

pub struct BridgeCoordinator {
    store_path: PathBuf,
    notifier: Arc<dyn Notifier>,
    inner: Mutex<InnerState>,
}

impl BridgeCoordinator {
    pub fn new(store_path: PathBuf, notifier: Arc<dyn Notifier>) -> Self {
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
            pending: None,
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
                if let Some(slot) = guard.pending.take() {
                    let _ = slot.tx.send(json!({}));
                }
            }
        }
    }

    pub fn release_pending(&self) -> bool {
        if let Ok(mut guard) = self.inner.lock() {
            if let Some(slot) = guard.pending.take() {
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
        let mut guard = match self.inner.lock() {
            Ok(g) => g,
            Err(_) => return false,
        };
        if let Some(slot) = guard.pending.take() {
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
                &mut guard,
                &slot.workspace_name,
                &slot.kind,
                "批准继续",
                instruction,
            );
            Self::push_log_locked(
                &mut guard,
                "INFO",
                "hook",
                format!("下发下一步指令至 {}：{}", slot.workspace_name, instruction),
            );
            let _ = slot.tx.send(out);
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
        let pending = guard.pending.as_ref().map(|p| PendingSnapshot {
            request_id: p.request_id.clone(),
            kind: p.kind.clone(),
            workspace_name: p.workspace_name.clone(),
            summary: p.summary.clone(),
            waiting_seconds: p.created_at.elapsed().as_secs(),
        });
        StatusSnapshot {
            mode: guard.store.mode,
            bound_open_id: guard.store.bound_open_id.clone(),
            bound_chat_id: guard.store.bound_chat_id.clone(),
            pending,
        }
    }

    pub fn dashboard_state(
        &self,
        plugin_installed: bool,
        plugin_path: String,
        hook_exe_path: String,
    ) -> DashboardState {
        let guard = self.inner.lock().unwrap();
        let pending = guard.pending.as_ref().map(|p| PendingSnapshot {
            request_id: p.request_id.clone(),
            kind: p.kind.clone(),
            workspace_name: p.workspace_name.clone(),
            summary: p.summary.clone(),
            waiting_seconds: p.created_at.elapsed().as_secs(),
        });
        DashboardState {
            mode: guard.store.mode,
            ws_state: guard.ws_state.clone(),
            ws_message: guard.ws_message.clone(),
            bound_open_id: guard.store.bound_open_id.clone(),
            bound_chat_id: guard.store.bound_chat_id.clone(),
            pending,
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
            let pending_desc = guard
                .pending
                .as_ref()
                .map(|p| format!("{} ({})", p.workspace_name, p.kind))
                .unwrap_or_else(|| "无".to_string());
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
            "Stop" => self.handle_stop_hook(&payload, mode, &chat_id, timeout_sec).await,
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

        let workspace = workspace_label(payload);
        if term_reason != "NO_TOOL_CALL" {
            let mut msg = format!("对话因 `{}` 停止。", term_reason);
            if let Some(err) = payload.get("error").and_then(|e| e.as_str()) {
                if !err.trim().is_empty() {
                    msg.push_str(&format!("\n错误信息：{}", err.trim()));
                }
            }
            if term_reason == "MAX_FORCED_INVOCATIONS" {
                msg.push_str("\n已达到单轮连续远程推进上限，请在电脑端开启新一轮对话。");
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
            let card = build_stop_card(
                &req_id,
                &workspace,
                &ctx.user_request,
                &ctx.latest_response,
                &artifact_names,
                false,
            );
            let _ = self.notifier.send_card(chat_id, &card).await;
            if let Ok(mut guard) = self.inner.lock() {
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
                    format!("已推送 {} 完成通知卡片（仅通知模式）", workspace),
                );
            }
            return json!({});
        }

        // Remote wait mode
        let (tx, rx) = oneshot::channel();
        {
            let mut guard = self.inner.lock().unwrap();
            if let Some(old) = guard.pending.take() {
                let _ = old.tx.send(json!({}));
            }
            guard.pending = Some(PendingSlot {
                request_id: req_id.clone(),
                kind: "stop".to_string(),
                workspace_name: workspace.clone(),
                summary: ctx.latest_response.chars().take(280).collect(),
                created_at: Instant::now(),
                tx,
            });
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
        if let Err(e) = self.notifier.send_card(chat_id, &card).await {
            self.log("ERROR", "feishu", format!("推送飞书卡片失败，自动放行：{}", e));
            if let Ok(mut guard) = self.inner.lock() {
                if guard.pending.as_ref().map(|p| p.request_id.as_str()) == Some(req_id.as_str()) {
                    guard.pending = None;
                }
            }
            return json!({});
        }

        match tokio::time::timeout(Duration::from_secs(timeout_sec), rx).await {
            Ok(Ok(val)) => val,
            _ => {
                if let Ok(mut guard) = self.inner.lock() {
                    if guard.pending.as_ref().map(|p| p.request_id.as_str()) == Some(req_id.as_str())
                    {
                        guard.pending = None;
                    }
                    Self::push_history_locked(&mut guard, &workspace, "Stop", "等待超时", "自动释放回电脑端");
                }
                let _ = self
                    .notifier
                    .send_text(
                        chat_id,
                        &format!("⏰ 工作区 `{}` 等待手机回复超时，已自动释放回电脑端。", workspace),
                    )
                    .await;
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
                if let Some(old) = guard.pending.take() {
                    let _ = old.tx.send(json!({}));
                }
                guard.pending = Some(PendingSlot {
                    request_id: req_id.clone(),
                    kind: "ask_question".to_string(),
                    workspace_name: workspace.clone(),
                    summary: first_q,
                    created_at: Instant::now(),
                    tx,
                });
                Self::push_log_locked(
                    &mut guard,
                    "INFO",
                    "hook",
                    format!("拦截 ask_question 推送至手机选择 ({})", workspace),
                );
            }

            let card = build_ask_question_card(&req_id, &workspace, &questions);
            if self.notifier.send_card(chat_id, &card).await.is_err() {
                return json!({});
            }
            return tokio::time::timeout(Duration::from_secs(timeout_sec), rx)
                .await
                .ok()
                .and_then(|r| r.ok())
                .unwrap_or_else(|| json!({}));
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
                if let Some(old) = guard.pending.take() {
                    let _ = old.tx.send(json!({}));
                }
                guard.pending = Some(PendingSlot {
                    request_id: req_id.clone(),
                    kind: "run_command".to_string(),
                    workspace_name: workspace.clone(),
                    summary: format!("待审批命令: {}", cmd_line),
                    created_at: Instant::now(),
                    tx,
                });
            }

            let card = build_command_guard_card(&req_id, &workspace, cmd_line, summary);
            if self.notifier.send_card(chat_id, &card).await.is_err() {
                return json!({});
            }
            return tokio::time::timeout(Duration::from_secs(timeout_sec), rx)
                .await
                .ok()
                .and_then(|r| r.ok())
                .unwrap_or_else(|| json!({"decision": "ask", "reason": "手机审批超时"}));
        }

        json!({})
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
                            let card = build_welcome_card(
                                guard.store.mode,
                                guard.store.config.command_guard,
                                "无",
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
                    let card = build_welcome_card(
                        guard.store.mode,
                        guard.store.config.command_guard,
                        "无",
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
                let p_desc = guard
                    .pending
                    .as_ref()
                    .map(|p| format!("{} ({})", p.workspace_name, p.kind))
                    .unwrap_or_else(|| "无".to_string());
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
                .send_text(chat_id, "🔔 已切换为【仅通知模式】：推送完成进度但不阻塞电脑端。")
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
            self.send_full_context(chat_id, false).await;
            return;
        }

        if matches!(lower.as_str(), "/plan" | "计划") {
            self.send_full_context(chat_id, true).await;
            return;
        }

        let effective = cleaned
            .strip_prefix("/queue ")
            .or_else(|| cleaned.strip_prefix("排队 "))
            .map(|s| s.trim())
            .unwrap_or(cleaned);

        if self.resolve_pending_with_instruction(effective) {
            let preview: String = effective.chars().take(70).collect();
            let _ = self
                .notifier
                .send_text(chat_id, &format!("⚡ 已传回电脑继续执行：「{}」", preview))
                .await;
            return;
        }

        let mode = {
            let mut guard = self.inner.lock().unwrap();
            guard.queued_instruction = Some(effective.to_string());
            Self::push_log_locked(
                &mut guard,
                "INFO",
                "feishu",
                format!("已存入下一步排队指令：{}", effective),
            );
            guard.store.mode
        };

        let reply = if mode == WorkMode::Remote {
            format!(
                "📌 已加入【下一步指令队列】：\n「{}」\n待电脑当前步骤一结束将自动下发执行（发 `/clear` 可取消）。",
                effective
            )
        } else {
            format!(
                "📌 已暂存指令「{}」，但当前处于非值守模式，如需自动接力请发送 `/remote`。",
                effective
            )
        };
        let _ = self.notifier.send_text(chat_id, &reply).await;
    }

    pub async fn send_full_context(&self, chat_id: &str, artifacts_only: bool) {
        let ctx = self.inner.lock().ok().and_then(|g| g.last_context.clone());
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
            for (i, part) in chunk_chars(&ctx.latest_response, 3000).into_iter().enumerate() {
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

    /// Synchronous <1ms card callback handler satisfying Feishu's strict 3-second callback SLA.
    pub fn handle_card_action(self: &Arc<Self>, open_id: &str, action_value: &Value) -> Value {
        let action = action_value
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let req_id = action_value
            .get("request_id")
            .and_then(|v| v.as_str())
            .unwrap_or("");

        {
            let guard = self.inner.lock().unwrap();
            if !guard.store.bound_open_id.is_empty()
                && !open_id.is_empty()
                && guard.store.bound_open_id != open_id
            {
                return json!({"toast": {"type": "error", "content": "无权操作：该电脑已绑定其他飞书账号"}});
            }
        }

        if action == "set_mode" {
            let target = match action_value.get("mode").and_then(|v| v.as_str()) {
                Some("notify_only") => WorkMode::NotifyOnly,
                Some("paused") => WorkMode::Paused,
                _ => WorkMode::Remote,
            };
            self.set_mode(target);
            return json!({"toast": {"type": "success", "content": format!("已切换为：{}", target.label())}});
        }

        if action == "send_full" {
            let chat_id = self
                .inner
                .lock()
                .ok()
                .map(|g| g.store.bound_chat_id.clone())
                .unwrap_or_default();
            if !chat_id.is_empty() {
                let this = Arc::clone(self);
                tokio::spawn(async move {
                    this.send_full_context(&chat_id, false).await;
                    this.send_full_context(&chat_id, true).await;
                });
            }
            return json!({"toast": {"type": "info", "content": "正在向聊天框发送完整回复与计划文档..."}});
        }

        let mut guard = self.inner.lock().unwrap();
        let matches_pending = guard
            .pending
            .as_ref()
            .map(|p| req_id.is_empty() || p.request_id == req_id)
            .unwrap_or(false);
        if !matches_pending {
            return json!({"toast": {"type": "warning", "content": "该卡片任务已处理或已过期"}});
        }

        match action {
            "continue" => {
                if let Some(slot) = guard.pending.take() {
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
                }
                json!({"toast": {"type": "success", "content": "已批准！电脑正在继续执行下一步"}})
            }
            "stop_turn" => {
                if let Some(slot) = guard.pending.take() {
                    Self::push_history_locked(
                        &mut guard,
                        &slot.workspace_name,
                        &slot.kind,
                        "结束本轮",
                        "手机点击本轮结束",
                    );
                    let _ = slot.tx.send(json!({}));
                }
                json!({"toast": {"type": "info", "content": "已结束本轮等待，停留在当前步骤"}})
            }
            "switch_pc" => {
                guard.store.mode = WorkMode::Paused;
                let _ = guard.store.save(&self.store_path);
                if let Some(slot) = guard.pending.take() {
                    let _ = slot.tx.send(json!({}));
                }
                json!({"toast": {"type": "info", "content": "已释放并切回电脑前模式"}})
            }
            "answer_option" => {
                let ans = action_value
                    .get("answer")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if let Some(slot) = guard.pending.take() {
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
                }
                json!({"toast": {"type": "success", "content": "已提交选择！电脑继续执行中"}})
            }
            "approve_cmd" => {
                if let Some(slot) = guard.pending.take() {
                    Self::push_history_locked(
                        &mut guard,
                        &slot.workspace_name,
                        "run_command",
                        "允许执行",
                        &slot.summary,
                    );
                    let _ = slot.tx.send(json!({"decision": "allow"}));
                }
                json!({"toast": {"type": "success", "content": "已允许电脑执行该命令"}})
            }
            "deny_cmd" => {
                if let Some(slot) = guard.pending.take() {
                    Self::push_history_locked(
                        &mut guard,
                        &slot.workspace_name,
                        "run_command",
                        "拒绝执行",
                        &slot.summary,
                    );
                    let _ = slot.tx.send(json!({"decision": "deny", "reason": "用户在手机飞书拒绝执行该终端命令。"}));
                }
                json!({"toast": {"type": "warning", "content": "已拒绝该命令执行"}})
            }
            _ => json!({"toast": {"type": "info", "content": "操作已收到"}}),
        }
    }
}
