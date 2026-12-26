use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkMode {
    Remote,
    NotifyOnly,
    Paused,
}

impl Default for WorkMode {
    fn default() -> Self {
        Self::Remote
    }
}

impl WorkMode {
    pub fn label(&self) -> &'static str {
        match self {
            WorkMode::Remote => "📱 远程值守（等待手机确认下一步）",
            WorkMode::NotifyOnly => "🔔 仅通知（推送进度但不阻塞电脑）",
            WorkMode::Paused => "💻 电脑前模式（暂停飞书推送与拦截）",
        }
    }
}

fn default_continuation_model() -> String {
    "pro".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfigDto {
    pub feishu_app_id: String,
    pub feishu_app_secret: String,
    pub feishu_domain: String,
    pub pairing_code: String,
    pub wait_timeout_sec: u64,
    pub bridge_port: u16,
    pub prevent_sleep: bool,
    pub auto_start: bool,
    pub close_to_tray: bool,
    pub command_guard: bool,
    #[serde(default = "default_continuation_model")]
    pub continuation_model: String,
}

impl Default for AppConfigDto {
    fn default() -> Self {
        Self {
            feishu_app_id: String::new(),
            feishu_app_secret: String::new(),
            feishu_domain: "https://open.feishu.cn".to_string(),
            pairing_code: String::new(),
            wait_timeout_sec: 1800,
            bridge_port: 18765,
            prevent_sleep: true,
            auto_start: false,
            close_to_tray: true,
            command_guard: false,
            continuation_model: default_continuation_model(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistedStore {
    #[serde(default)]
    pub mode: WorkMode,
    #[serde(default)]
    pub bound_open_id: String,
    #[serde(default)]
    pub bound_chat_id: String,
    #[serde(default)]
    pub total_synced: u64,
    #[serde(default)]
    pub total_questions: u64,
    #[serde(default)]
    pub config: AppConfigDto,
}

impl Default for PersistedStore {
    fn default() -> Self {
        Self {
            mode: WorkMode::Remote,
            bound_open_id: String::new(),
            bound_chat_id: String::new(),
            total_synced: 0,
            total_questions: 0,
            config: AppConfigDto::default(),
        }
    }
}

impl PersistedStore {
    pub fn load(path: &Path) -> Self {
        if let Ok(raw) = fs::read_to_string(path) {
            if let Ok(mut parsed) = serde_json::from_str::<PersistedStore>(&raw) {
                if parsed.config.feishu_domain.trim().is_empty() {
                    parsed.config.feishu_domain = "https://open.feishu.cn".to_string();
                }
                if parsed.config.bridge_port == 0 {
                    parsed.config.bridge_port = 18765;
                }
                if parsed.config.wait_timeout_sec < 10 {
                    parsed.config.wait_timeout_sec = 1800;
                }
                if parsed.config.continuation_model.trim().is_empty() {
                    parsed.config.continuation_model = default_continuation_model();
                }
                return parsed;
            }
        }
        Self::default()
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, json).map_err(|e| e.to_string())?;
        fs::rename(&tmp, path).map_err(|e| e.to_string())
    }
}

pub fn default_store_path() -> PathBuf {
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home)
        .join(".gemini")
        .join("feishu_remote_sync")
        .join("config.json")
}
