use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::win_sys::{protect_secret, unprotect_secret};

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

fn default_update_base_url() -> String {
    option_env!("FEISHU_SYNC_UPDATE_BASE_URL")
        .or(option_env!("UPDATE_BASE_URL"))
        .unwrap_or("")
        .trim()
        .to_string()
}

fn default_update_app_slug() -> String {
    let raw = option_env!("FEISHU_SYNC_UPDATE_APP_SLUG")
        .or(option_env!("UPDATE_APP_SLUG"))
        .unwrap_or("feishu-sync-admin")
        .trim();
    if raw.is_empty() {
        "feishu-sync-admin".to_string()
    } else {
        raw.to_string()
    }
}

fn default_update_channel() -> String {
    "stable".to_string()
}

fn default_true() -> bool {
    true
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
    #[serde(default = "default_update_base_url")]
    pub update_base_url: String,
    #[serde(default = "default_update_app_slug")]
    pub update_app_slug: String,
    #[serde(default = "default_update_channel")]
    pub update_channel: String,
    #[serde(default = "default_true")]
    pub auto_check_update: bool,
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
            update_base_url: default_update_base_url(),
            update_app_slug: default_update_app_slug(),
            update_channel: default_update_channel(),
            auto_check_update: true,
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
                if parsed.config.update_base_url.trim().is_empty() {
                    parsed.config.update_base_url = default_update_base_url();
                }
                if parsed.config.update_app_slug.trim().is_empty() {
                    parsed.config.update_app_slug = default_update_app_slug();
                }
                if !matches!(parsed.config.update_channel.as_str(), "stable" | "beta") {
                    parsed.config.update_channel = default_update_channel();
                }
                parsed.config.feishu_app_secret =
                    unprotect_secret(&parsed.config.feishu_app_secret);
                return parsed;
            }
        }
        Self::default()
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let mut to_write = self.clone();
        if !to_write.config.feishu_app_secret.trim().is_empty() {
            to_write.config.feishu_app_secret =
                protect_secret(&to_write.config.feishu_app_secret);
        }
        let json = serde_json::to_string_pretty(&to_write).map_err(|e| e.to_string())?;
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

pub fn bridge_token_path(store_path: &Path) -> PathBuf {
    store_path.with_file_name("bridge.token")
}

pub fn read_bridge_token(store_path: &Path) -> Option<String> {
    fs::read_to_string(bridge_token_path(store_path))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn load_or_create_bridge_token(store_path: &Path) -> String {
    if let Some(existing) = read_bridge_token(store_path) {
        return existing;
    }
    let token = format!(
        "fsb_{}{}",
        Uuid::new_v4().simple(),
        Uuid::new_v4().simple()
    );
    let path = bridge_token_path(store_path);
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(&path, &token);
    token
}

pub fn append_rotating_log(log_path: &Path, line: &str, max_bytes: u64) {
    if let Some(parent) = log_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(meta) = fs::metadata(log_path) {
        if meta.len() >= max_bytes {
            let p1 = log_path.with_extension("log.1");
            let p2 = log_path.with_extension("log.2");
            let _ = fs::remove_file(&p2);
            if p1.is_file() {
                let _ = fs::rename(&p1, &p2);
            }
            let _ = fs::rename(log_path, &p1);
        }
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(log_path) {
        let _ = writeln!(file, "{}", line);
    }
}

pub fn cleanup_old_files(dir: &Path, max_age: Duration) -> usize {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let now = SystemTime::now();
    let mut removed = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let is_old = if max_age.is_zero() {
            true
        } else {
            fs::metadata(&path)
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|mtime| now.duration_since(mtime).ok())
                .map(|age| age >= max_age)
                .unwrap_or(false)
        };
        if is_old && fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}
