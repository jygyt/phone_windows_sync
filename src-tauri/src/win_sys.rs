use std::fs;
use std::path::{Path, PathBuf};

use serde_json::json;

pub const PLUGIN_DIR_NAME: &str = "feishu-remote-sync";

const LOGO_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 128 128" width="128" height="128">
  <rect x="14" y="14" width="100" height="100" rx="24" fill="#2563EB"/>
  <path d="M38 46h52a6 6 0 0 1 6 6v26a6 6 0 0 1-6 6H56l-14 12V84h-4a6 6 0 0 1-6-6V52a6 6 0 0 1 6-6z" fill="#FFFFFF"/>
  <circle cx="52" cy="65" r="5" fill="#2563EB"/>
  <circle cx="64" cy="65" r="5" fill="#2563EB"/>
  <circle cx="76" cy="65" r="5" fill="#2563EB"/>
</svg>"##;

#[cfg(windows)]
pub fn apply_prevent_sleep(enabled: bool) {
    use windows_sys::Win32::System::Power::{
        SetThreadExecutionState, ES_CONTINUOUS, ES_SYSTEM_REQUIRED,
    };
    unsafe {
        if enabled {
            SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED);
        } else {
            SetThreadExecutionState(ES_CONTINUOUS);
        }
    }
}

#[cfg(not(windows))]
pub fn apply_prevent_sleep(_enabled: bool) {}

#[cfg(windows)]
pub fn apply_auto_start(enabled: bool, client_exe: &Path) -> Result<(), String> {
    use winreg::enums::{HKEY_CURRENT_USER, KEY_WRITE};
    use winreg::RegKey;

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let run_key = hkcu
        .open_subkey_with_flags(
            "Software\\Microsoft\\Windows\\CurrentVersion\\Run",
            KEY_WRITE,
        )
        .map_err(|e| format!("打开启动项注册表失败: {}", e))?;

    if enabled {
        let cmd = format!("\"{}\" --minimized", client_exe.to_string_lossy());
        run_key
            .set_value("FeishuAgySyncAdmin", &cmd)
            .map_err(|e| format!("写入开机自启失败: {}", e))?;
    } else {
        let _ = run_key.delete_value("FeishuAgySyncAdmin");
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn apply_auto_start(_enabled: bool, _client_exe: &Path) -> Result<(), String> {
    Ok(())
}

pub fn default_plugins_root() -> PathBuf {
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home)
        .join(".gemini")
        .join("config")
        .join("plugins")
}

pub fn locate_sibling_hook_exe() -> Option<PathBuf> {
    let current = std::env::current_exe().ok()?;
    let dir = current.parent()?;
    let candidate = dir.join("agy-feishu-hook.exe");
    if candidate.is_file() {
        return Some(candidate);
    }
    None
}

pub fn plugin_status() -> (bool, PathBuf, PathBuf) {
    let plugin_dir = default_plugins_root().join(PLUGIN_DIR_NAME);
    let bundled_hook = plugin_dir.join("agy-feishu-hook.exe");
    let installed = plugin_dir.join("plugin.json").is_file()
        && plugin_dir.join("hooks.json").is_file()
        && bundled_hook.is_file();
    (installed, plugin_dir, bundled_hook)
}

pub fn install_global_plugin(
    plugins_root: Option<&Path>,
    source_hook_exe: &Path,
) -> Result<PathBuf, String> {
    let root = plugins_root
        .map(|p| p.to_path_buf())
        .unwrap_or_else(default_plugins_root);
    let plugin_dir = root.join(PLUGIN_DIR_NAME);
    let assets_dir = plugin_dir.join("assets");
    let skill_dir = plugin_dir.join("skills").join("feishu-sync");

    fs::create_dir_all(&assets_dir).map_err(|e| e.to_string())?;
    fs::create_dir_all(&skill_dir).map_err(|e| e.to_string())?;

    // Copy native Rust hook binary directly into the plugin folder so it is 100% self-contained
    let target_hook_exe = plugin_dir.join("agy-feishu-hook.exe");
    if source_hook_exe.is_file() && source_hook_exe != target_hook_exe {
        // Ignore busy error if already running during a hook call; existing binary remains valid
        let _ = fs::copy(source_hook_exe, &target_hook_exe);
    }

    // Remove legacy Python wrapper if left over from earlier setup
    let _ = fs::remove_file(plugin_dir.join("run_hook.cmd"));

    let manifest = json!({
        "name": PLUGIN_DIR_NAME,
        "displayName": "Feishu Sync Admin (飞书桌面联动客户端)",
        "description": "通过 Rust + Tauri 原生飞书长连接客户端，在安卓手机飞书上实时接收 Antigravity 任务进度与计划并直接在卡片或聊天框回复指令、发截图或远程刹停。",
        "version": "0.4.0",
        "logo": "assets/logo.svg",
        "suggestedPrompts": [
            "查看当前飞书手机远程值守状态",
            "切换飞书同步为远程值守模式",
            "切换飞书同步回电脑前模式"
        ]
    });
    fs::write(
        plugin_dir.join("plugin.json"),
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .map_err(|e| e.to_string())?;

    fs::write(assets_dir.join("logo.svg"), LOGO_SVG).map_err(|e| e.to_string())?;

    // Pure relative binary name inside plugin_dir — zero quotes, zero spaces, ~2ms cold start!
    let hooks_cfg = json!({
        PLUGIN_DIR_NAME: {
            "enabled": true,
            "SessionStart": [
                {
                    "type": "command",
                    "command": "agy-feishu-hook.exe",
                    "timeout": 10
                }
            ],
            "PreInvocation": [
                {
                    "type": "command",
                    "command": "agy-feishu-hook.exe",
                    "timeout": 10
                }
            ],
            "Stop": [
                {
                    "type": "command",
                    "command": "agy-feishu-hook.exe",
                    "timeout": 3600
                }
            ],
            "PreToolUse": [
                {
                    "matcher": "ask_question|run_command",
                    "hooks": [
                        {
                            "type": "command",
                            "command": "agy-feishu-hook.exe",
                            "timeout": 3600
                        }
                    ]
                }
            ]
        }
    });
    fs::write(
        plugin_dir.join("hooks.json"),
        serde_json::to_string_pretty(&hooks_cfg).unwrap(),
    )
    .map_err(|e| e.to_string())?;

    let skill_md = "---\nname: feishu-sync\ndescription: 查看或切换 Windows 桌面端与安卓飞书远程值守联动状态（开启远程值守、仅通知、切回电脑前模式、发送手机测试卡片）。当用户提到“飞书同步”、“手机通知”、“远程值守”、“离开电脑”时使用。\n---\n\n# 飞书桌面客户端联动接口\n\n本地客户端监听 `http://127.0.0.1:18765`：\n- 查询状态：`GET http://127.0.0.1:18765/api/dashboard`\n- 切换模式：`POST http://127.0.0.1:18765/api/control` 请求体 `{\"action\":\"set_mode\",\"mode\":\"remote\" | \"notify_only\" | \"paused\"}`\n- 发送测试卡片：`POST http://127.0.0.1:18765/api/control` 请求体 `{\"action\":\"send_test\"}`\n- 注册当前会话接口（供任务结束后从手机拉起新会话）：`POST http://127.0.0.1:18765/api/ls_context` 请求体 `{\"ls_address\":\"$ANTIGRAVITY_LS_ADDRESS\",\"csrf_token\":\"$ANTIGRAVITY_CSRF_TOKEN\",\"project_id\":\"$ANTIGRAVITY_PROJECT_ID\",\"conversation_id\":\"$ANTIGRAVITY_CONVERSATION_ID\"}`\n";
    fs::write(skill_dir.join("SKILL.md"), skill_md).map_err(|e| e.to_string())?;

    let readme = "# Feishu Sync Admin 全局插件\n\n由 Rust + React (Shadcn Admin) 桌面客户端自动安装维护。原生钩子 `agy-feishu-hook.exe` 冷启动 <3ms，客户端未运行时自动无感放行。\n";
    fs::write(plugin_dir.join("README.md"), readme).map_err(|e| e.to_string())?;

    Ok(plugin_dir)
}
