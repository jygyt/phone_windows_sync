#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use feishu_sync_core::config::{
    default_store_path, load_or_create_bridge_token, AppConfigDto, PersistedStore, WorkMode,
};
use feishu_sync_core::coordinator::{BridgeCoordinator, DashboardState};
use feishu_sync_core::feishu_api::{FeishuCredentials, FeishuHttpNotifier};
use feishu_sync_core::feishu_ws::FeishuWsController;
use feishu_sync_core::hook_client::{probe_health_app, run_hook_over_tcp_with_token};
use feishu_sync_core::http_server::spawn_local_http_server_with_token;
use feishu_sync_core::updater::{
    compile_allow_http_update, current_arch, current_version_code, launch_verified_update,
    UpdateClient, UpdateConfig, UpdateStateSnapshot,
};
use feishu_sync_core::win_sys::{
    apply_auto_start, apply_prevent_sleep, install_global_plugin, locate_sibling_hook_exe,
    plugin_status, show_error_dialog,
};
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, State, WindowEvent};

struct AppRuntime {
    coord: Arc<BridgeCoordinator>,
    notifier: Arc<FeishuHttpNotifier>,
    ws_ctrl: Arc<FeishuWsController>,
    updater: Arc<UpdateClient>,
    update_state: Arc<Mutex<UpdateStateSnapshot>>,
    update_cancel: Arc<Mutex<Arc<AtomicBool>>>,
    data_dir: PathBuf,
}

fn show_main_window(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.show();
        let _ = win.unminimize();
        let _ = win.set_focus();
    }
}

fn build_update_config(cfg: &AppConfigDto) -> UpdateConfig {
    UpdateConfig {
        base_url: cfg.update_base_url.trim().to_string(),
        slug: if cfg.update_app_slug.trim().is_empty() {
            "feishu-sync-admin".to_string()
        } else {
            cfg.update_app_slug.trim().to_string()
        },
        channel: if cfg.update_channel.eq_ignore_ascii_case("beta") {
            "beta".to_string()
        } else {
            "stable".to_string()
        },
        allow_http: compile_allow_http_update(),
    }
}

async fn perform_check_update(
    coord: &Arc<BridgeCoordinator>,
    updater: &Arc<UpdateClient>,
    update_state: &Arc<Mutex<UpdateStateSnapshot>>,
) -> Result<UpdateStateSnapshot, String> {
    let cfg = coord.get_config();
    let ucfg = build_update_config(&cfg);
    if ucfg.base_url.is_empty() {
        let mut st = update_state.lock().unwrap_or_else(|e| e.into_inner());
        st.status = "idle".to_string();
        st.message = "尚未配置 jygyt_web 更新服务地址".to_string();
        return Err(st.message.clone());
    }

    {
        let mut st = update_state.lock().unwrap_or_else(|e| e.into_inner());
        st.status = "checking".to_string();
        st.message = format!("正在检查 {} 通道更新...", ucfg.channel);
    }

    match updater
        .check_update(&ucfg, current_version_code(), current_arch())
        .await
    {
        Ok(data) => {
            let mut st = update_state.lock().unwrap_or_else(|e| e.into_inner());
            if data.has_update {
                let ver = data.latest_version.as_deref().unwrap_or("新版本");
                st.status = "available".to_string();
                st.message = if data.force_update {
                    format!("发现必须升级的新版本 v{}（强制更新）", ver)
                } else {
                    format!("发现可用新版本 v{}", ver)
                };
                coord.log("INFO", "system", st.message.clone());
            } else {
                st.status = "up_to_date".to_string();
                st.message = format!("当前已是最新版本 (v{})", st.current_version);
            }
            st.downloaded_bytes = 0;
            st.total_bytes = data.file_size.unwrap_or(0).max(0) as u64;
            st.percent = 0.0;
            st.downloaded_path = None;
            st.release = Some(data);
            Ok(st.clone())
        }
        Err(err) => {
            let mut st = update_state.lock().unwrap_or_else(|e| e.into_inner());
            st.status = "error".to_string();
            st.message = err.clone();
            coord.log("WARN", "system", format!("检查更新失败：{}", err));
            Err(err)
        }
    }
}

#[tauri::command]
fn get_dashboard_state(rt: State<'_, AppRuntime>) -> DashboardState {
    let (installed, p_dir, h_exe) = plugin_status();
    rt.coord.dashboard_state(
        installed,
        p_dir.to_string_lossy().to_string(),
        h_exe.to_string_lossy().to_string(),
    )
}

#[tauri::command]
fn get_update_state(rt: State<'_, AppRuntime>) -> UpdateStateSnapshot {
    rt.update_state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

#[tauri::command]
async fn check_for_updates(rt: State<'_, AppRuntime>) -> Result<UpdateStateSnapshot, String> {
    perform_check_update(&rt.coord, &rt.updater, &rt.update_state).await
}

#[tauri::command]
async fn download_update(rt: State<'_, AppRuntime>) -> Result<UpdateStateSnapshot, String> {
    let release = {
        let st = rt.update_state.lock().unwrap_or_else(|e| e.into_inner());
        if st.status == "downloading" || st.status == "verifying" {
            return Ok(st.clone());
        }
        st.release
            .clone()
            .filter(|r| r.has_update)
            .ok_or_else(|| "当前没有可下载的新版本，请先检查更新".to_string())?
    };

    let cfg = rt.coord.get_config();
    let ucfg = build_update_config(&cfg);
    let cancel_flag = Arc::new(AtomicBool::new(false));
    {
        let mut slot = rt.update_cancel.lock().unwrap_or_else(|e| e.into_inner());
        slot.store(true, Ordering::Relaxed);
        *slot = Arc::clone(&cancel_flag);
    }

    {
        let mut st = rt.update_state.lock().unwrap_or_else(|e| e.into_inner());
        st.status = "downloading".to_string();
        st.message = "正在断点续传下载更新包...".to_string();
        st.downloaded_bytes = 0;
        st.total_bytes = release.file_size.unwrap_or(0).max(0) as u64;
        st.percent = 0.0;
        st.downloaded_path = None;
    }

    let state_for_cb = Arc::clone(&rt.update_state);
    let res = rt
        .updater
        .download_and_verify(&ucfg, &release, cancel_flag, move |downloaded, total| {
            let mut st = state_for_cb.lock().unwrap_or_else(|e| e.into_inner());
            st.downloaded_bytes = downloaded;
            st.total_bytes = total;
            st.percent = if total > 0 {
                ((downloaded as f64 / total as f64) * 100.0).clamp(0.0, 100.0)
            } else {
                0.0
            };
            st.status = if total > 0 && downloaded >= total {
                "verifying".to_string()
            } else {
                "downloading".to_string()
            };
            st.message = if st.status == "verifying" {
                "正在执行 SHA-256 完整性校验...".to_string()
            } else {
                format!(
                    "正在下载更新包 ({:.1} MB / {:.1} MB)...",
                    downloaded as f64 / (1024.0 * 1024.0),
                    total as f64 / (1024.0 * 1024.0)
                )
            };
        })
        .await;

    match res {
        Ok(path) => {
            let mut st = rt.update_state.lock().unwrap_or_else(|e| e.into_inner());
            st.status = "ready".to_string();
            st.percent = 100.0;
            st.downloaded_path = Some(path.to_string_lossy().to_string());
            st.message = "SHA-256 校验通过，更新包已就绪，点击「立即安装并重启」生效".to_string();
            rt.coord.log("INFO", "system", st.message.clone());
            Ok(st.clone())
        }
        Err(err) => {
            let mut st = rt.update_state.lock().unwrap_or_else(|e| e.into_inner());
            st.status = if err.contains("取消") {
                "available".to_string()
            } else {
                "error".to_string()
            };
            st.message = err.clone();
            rt.coord.log("WARN", "system", format!("下载更新中断：{}", err));
            Err(err)
        }
    }
}

#[tauri::command]
fn cancel_update_download(rt: State<'_, AppRuntime>) {
    let slot = rt.update_cancel.lock().unwrap_or_else(|e| e.into_inner());
    slot.store(true, Ordering::Relaxed);
}

#[tauri::command]
fn install_downloaded_update(
    app: AppHandle,
    rt: State<'_, AppRuntime>,
) -> Result<String, String> {
    let (artifact_path, release_id) = {
        let mut st = rt.update_state.lock().unwrap_or_else(|e| e.into_inner());
        let p = st
            .downloaded_path
            .clone()
            .ok_or_else(|| "尚未完成更新包下载与 SHA-256 校验".to_string())?;
        let rid = st
            .release
            .as_ref()
            .and_then(|r| r.release_id)
            .unwrap_or(0);
        st.status = "installing".to_string();
        st.message = "正在启动更新安装流程...".to_string();
        (PathBuf::from(p), rid)
    };

    let current_exe =
        std::env::current_exe().map_err(|e| format!("无法获取当前程序路径: {}", e))?;
    let msg = launch_verified_update(&artifact_path, &current_exe, &rt.data_dir, release_id)?;

    rt.coord.log("INFO", "system", msg.clone());
    apply_prevent_sleep(false);
    let app_handle = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(350)).await;
        app_handle.exit(0);
    });
    Ok(msg)
}

#[tauri::command]
fn set_work_mode(mode: WorkMode, rt: State<'_, AppRuntime>) {
    rt.coord.set_mode(mode);
}

#[tauri::command]
fn save_app_config(config: AppConfigDto, rt: State<'_, AppRuntime>) -> Result<String, String> {
    rt.coord.update_config(config)?;
    let effective = rt.coord.get_config();
    apply_prevent_sleep(effective.prevent_sleep);
    if let Ok(exe) = std::env::current_exe() {
        let _ = apply_auto_start(effective.auto_start, &exe);
    }

    let creds = FeishuCredentials {
        app_id: effective.feishu_app_id,
        app_secret: effective.feishu_app_secret,
        domain: effective.feishu_domain,
    };
    rt.notifier.update_credentials(creds.clone());
    rt.ws_ctrl.reload(creds);
    Ok("配置已保存并自动应用至飞书长连接与系统策略".to_string())
}

#[tauri::command]
async fn send_test_card(rt: State<'_, AppRuntime>) -> Result<String, String> {
    rt.coord.send_test_card().await
}

#[tauri::command]
fn release_pending_task(request_id: Option<String>, rt: State<'_, AppRuntime>) -> String {
    if rt.coord.release_pending_by_id(request_id.as_deref()) {
        "已释放当前挂起任务回电脑端".to_string()
    } else {
        "当前没有正在挂起等待的任务".to_string()
    }
}

#[tauri::command]
fn resolve_pending_from_pc(
    instruction: String,
    request_id: Option<String>,
    rt: State<'_, AppRuntime>,
) -> String {
    if rt
        .coord
        .resolve_pending_by_id(request_id.as_deref(), &instruction)
    {
        "已下发下一步指令至当前电脑会话".to_string()
    } else {
        "当前没有等待确认的任务".to_string()
    }
}

#[tauri::command]
fn clear_queued_instruction(workspace: Option<String>, rt: State<'_, AppRuntime>) {
    rt.coord.clear_queued_instruction_for(workspace.as_deref());
}

#[tauri::command]
fn unbind_feishu_user(rt: State<'_, AppRuntime>) -> String {
    rt.coord.unbind_user();
    "已解除当前飞书手机账号绑定，可由新手机重新发消息绑定".to_string()
}

#[tauri::command]
fn reinstall_agy_plugin(rt: State<'_, AppRuntime>) -> Result<String, String> {
    let hook_exe = locate_sibling_hook_exe().ok_or_else(|| {
        "未在客户端同目录找到 agy-feishu-hook.exe，请先完成完整构建".to_string()
    })?;
    let dir = install_global_plugin(None, &hook_exe)?;
    rt.coord.log(
        "INFO",
        "system",
        format!("已安装/修复 Antigravity 全局插件至 {}", dir.display()),
    );
    Ok(format!("已成功安装并激活全局钩子插件：{}", dir.display()))
}

#[tauri::command]
fn clear_logs(rt: State<'_, AppRuntime>) {
    rt.coord.clear_logs();
}

fn setup_system_tray(app: &AppHandle) -> tauri::Result<()> {
    let i_open = MenuItem::with_id(app, "open", "打开主控制台", true, None::<&str>)?;
    let sep1 = PredefinedMenuItem::separator(app)?;
    let i_remote = MenuItem::with_id(
        app,
        "mode_remote",
        "📱 切换：远程值守模式（离开电脑）",
        true,
        None::<&str>,
    )?;
    let i_notify = MenuItem::with_id(
        app,
        "mode_notify",
        "🔔 切换：仅通知模式（不阻塞）",
        true,
        None::<&str>,
    )?;
    let i_pc = MenuItem::with_id(
        app,
        "mode_pc",
        "💻 切换：电脑前模式（暂停并释放）",
        true,
        None::<&str>,
    )?;
    let sep2 = PredefinedMenuItem::separator(app)?;
    let i_test = MenuItem::with_id(app, "send_test", "📨 发送手机测试卡片", true, None::<&str>)?;
    let i_release = MenuItem::with_id(app, "release", "⏸️ 释放当前挂起等待", true, None::<&str>)?;
    let sep3 = PredefinedMenuItem::separator(app)?;
    let i_quit = MenuItem::with_id(app, "quit", "退出 Feishu Sync", true, None::<&str>)?;

    let menu = Menu::with_items(
        app,
        &[
            &i_open, &sep1, &i_remote, &i_notify, &i_pc, &sep2, &i_test, &i_release, &sep3,
            &i_quit,
        ],
    )?;

    let mut builder = TrayIconBuilder::with_id("main_tray")
        .menu(&menu)
        .tooltip("Feishu Sync Admin — Antigravity 手机远程联动")
        .show_menu_on_left_click(false)
        .on_menu_event(|app_handle, event| {
            let rt = app_handle.state::<AppRuntime>();
            match event.id.as_ref() {
                "open" => show_main_window(app_handle),
                "mode_remote" => rt.coord.set_mode(WorkMode::Remote),
                "mode_notify" => rt.coord.set_mode(WorkMode::NotifyOnly),
                "mode_pc" => rt.coord.set_mode(WorkMode::Paused),
                "release" => {
                    rt.coord.release_pending();
                }
                "send_test" => {
                    let c = Arc::clone(&rt.coord);
                    tauri::async_runtime::spawn(async move {
                        let _ = c.send_test_card().await;
                    });
                }
                "quit" => {
                    apply_prevent_sleep(false);
                    app_handle.exit(0);
                }
                _ => {}
            }
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main_window(tray.app_handle());
            }
        });

    if let Some(icon) = app.default_window_icon().cloned() {
        builder = builder.icon(icon);
    }

    builder.build(app)?;

    let app_clone = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut last_tip = String::new();
        loop {
            tokio::time::sleep(Duration::from_secs(3)).await;
            let rt = app_clone.state::<AppRuntime>();
            let snap = rt.coord.snapshot();
            let mode_short = match snap.mode {
                WorkMode::Remote => "远程值守",
                WorkMode::NotifyOnly => "仅通知",
                WorkMode::Paused => "电脑前",
            };
            let ws_short = match snap.ws_state.as_str() {
                "connected" => "飞书在线",
                "connecting" => "飞书连接中",
                "error" => "飞书异常",
                _ => "待配置",
            };
            let tip = if snap.pending_list.is_empty() {
                format!("Feishu Sync · {} · {}", mode_short, ws_short)
            } else {
                format!(
                    "Feishu Sync · {} · {} · {} 个任务待确认",
                    mode_short,
                    ws_short,
                    snap.pending_list.len()
                )
            };
            if tip != last_tip {
                if let Some(tray) = app_clone.tray_by_id("main_tray") {
                    let _ = tray.set_tooltip(Some(&tip));
                }
                last_tip = tip;
            }
        }
    });

    Ok(())
}

fn main() {
    let store_path = default_store_path();
    let data_dir = store_path
        .parent()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let initial_store = PersistedStore::load(&store_path);
    let port = initial_store.config.bridge_port;
    let bridge_token = load_or_create_bridge_token(&store_path);

    let app_handle_slot: Arc<OnceLock<AppHandle>> = Arc::new(OnceLock::new());
    let init_creds = FeishuCredentials {
        app_id: initial_store.config.feishu_app_id.clone(),
        app_secret: initial_store.config.feishu_app_secret.clone(),
        domain: initial_store.config.feishu_domain.clone(),
    };

    let notifier = Arc::new(FeishuHttpNotifier::new(init_creds.clone()));
    let coord = Arc::new(BridgeCoordinator::new(
        store_path.clone(),
        notifier.clone(),
    ));
    let ws_ctrl_slot: Arc<OnceLock<Arc<FeishuWsController>>> = Arc::new(OnceLock::new());

    // Bind local HTTP port immediately at process start (<5ms) BEFORE WebView2 initialization.
    // Distinguish existing Feishu Sync Admin instance vs third-party port conflict cleanly!
    let show_slot = Arc::clone(&app_handle_slot);
    let notifier_for_http = Arc::clone(&notifier);
    let ws_slot_for_http = Arc::clone(&ws_ctrl_slot);
    let token_for_server = bridge_token.clone();
    let bind_res = tauri::async_runtime::block_on(async {
        let show_cb: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            if let Some(h) = show_slot.get() {
                show_main_window(h);
            }
        });
        let cfg_cb: Arc<dyn Fn(AppConfigDto) + Send + Sync> = Arc::new(move |cfg| {
            apply_prevent_sleep(cfg.prevent_sleep);
            if let Ok(exe) = std::env::current_exe() {
                let _ = apply_auto_start(cfg.auto_start, &exe);
            }
            let creds = FeishuCredentials {
                app_id: cfg.feishu_app_id,
                app_secret: cfg.feishu_app_secret,
                domain: cfg.feishu_domain,
            };
            notifier_for_http.update_credentials(creds.clone());
            if let Some(ws) = ws_slot_for_http.get() {
                ws.reload(creds);
            }
        });
        let bind_str = format!("127.0.0.1:{}", port);
        spawn_local_http_server_with_token(
            &bind_str,
            coord.clone(),
            Some(show_cb),
            Some(cfg_cb),
            Some(token_for_server),
        )
        .await
    });

    if bind_res.is_err() {
        if probe_health_app(port, Duration::from_millis(250)).as_deref()
            == Some("feishu-sync-admin")
        {
            let _ = run_hook_over_tcp_with_token(
                &format!("http://127.0.0.1:{}/api/show", port),
                "{}",
                Duration::from_millis(200),
                Duration::from_millis(800),
                Some(&bridge_token),
            );
        } else {
            show_error_dialog(
                "Feishu Sync Admin 启动失败（端口被占用）",
                &format!(
                    "本地端口 127.0.0.1:{} 已被其他程序占用，无法启动 Feishu Sync Admin。\n\n请关闭占用该端口的程序，或在以下配置文件中修改 bridge_port 后重试：\n{}",
                    port,
                    store_path.display()
                ),
            );
        }
        return;
    }

    let ws_ctrl = Arc::new(tauri::async_runtime::block_on(async {
        FeishuWsController::spawn(init_creds, coord.clone())
    }));
    let _ = ws_ctrl_slot.set(Arc::clone(&ws_ctrl));

    if let Some(hook_exe) = locate_sibling_hook_exe() {
        if let Err(err) = install_global_plugin(None, &hook_exe) {
            coord.log(
                "WARN",
                "system",
                format!("启动时更新全局钩子失败（可在系统页点一键修复）：{}", err),
            );
        }
    }
    apply_prevent_sleep(initial_store.config.prevent_sleep);

    let updater = Arc::new(UpdateClient::new(data_dir.clone()));
    let update_state = Arc::new(Mutex::new(UpdateStateSnapshot::default()));
    let update_cancel = Arc::new(Mutex::new(Arc::new(AtomicBool::new(false))));

    // Periodic background update checker (checks 5s after startup and every 6 hours)
    {
        let bg_coord = Arc::clone(&coord);
        let bg_updater = Arc::clone(&updater);
        let bg_state = Arc::clone(&update_state);
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_secs(5)).await;
            loop {
                let cfg = bg_coord.get_config();
                if cfg.auto_check_update && !cfg.update_base_url.trim().is_empty() {
                    let _ = perform_check_update(&bg_coord, &bg_updater, &bg_state).await;
                }
                tokio::time::sleep(Duration::from_secs(6 * 3600)).await;
            }
        });
    }

    let start_minimized = std::env::args().any(|a| a == "--minimized");
    let headless_smoke = std::env::args().any(|a| a == "--headless-test");
    if headless_smoke {
        std::thread::sleep(Duration::from_secs(3));
        return;
    }

    tauri::Builder::default()
        .manage(AppRuntime {
            coord,
            notifier,
            ws_ctrl,
            updater,
            update_state,
            update_cancel,
            data_dir,
        })
        .setup(move |app| {
            let _ = app_handle_slot.set(app.handle().clone());
            setup_system_tray(app.handle())?;

            if start_minimized {
                if let Some(win) = app.get_webview_window("main") {
                    let _ = win.hide();
                }
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                let rt = window.state::<AppRuntime>();
                if rt.coord.get_config().close_to_tray {
                    api.prevent_close();
                    let _ = window.hide();
                } else {
                    apply_prevent_sleep(false);
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            get_dashboard_state,
            get_update_state,
            check_for_updates,
            download_update,
            cancel_update_download,
            install_downloaded_update,
            set_work_mode,
            save_app_config,
            send_test_card,
            release_pending_task,
            resolve_pending_from_pc,
            clear_queued_instruction,
            unbind_feishu_user,
            reinstall_agy_plugin,
            clear_logs,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Feishu Sync Admin Tauri client");
}
