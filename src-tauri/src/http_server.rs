use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderValue, Method, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

use crate::agy_api::LsEndpoint;
use crate::config::{AppConfigDto, WorkMode};
use crate::coordinator::BridgeCoordinator;
use crate::win_sys::{install_global_plugin, locate_sibling_hook_exe, plugin_status};

#[derive(Clone)]
struct ServerCtx {
    coord: Arc<BridgeCoordinator>,
    on_show_window: Option<Arc<dyn Fn() + Send + Sync>>,
    on_config_saved: Option<Arc<dyn Fn(AppConfigDto) + Send + Sync>>,
    bridge_token: Option<Arc<String>>,
}

pub async fn spawn_local_http_server(
    bind_addr: &str,
    coord: Arc<BridgeCoordinator>,
    on_show_window: Option<Arc<dyn Fn() + Send + Sync>>,
) -> Result<(SocketAddr, oneshot::Sender<()>), String> {
    spawn_local_http_server_with_token(bind_addr, coord, on_show_window, None, None).await
}

pub async fn spawn_local_http_server_with_callbacks(
    bind_addr: &str,
    coord: Arc<BridgeCoordinator>,
    on_show_window: Option<Arc<dyn Fn() + Send + Sync>>,
    on_config_saved: Option<Arc<dyn Fn(AppConfigDto) + Send + Sync>>,
) -> Result<(SocketAddr, oneshot::Sender<()>), String> {
    spawn_local_http_server_with_token(bind_addr, coord, on_show_window, on_config_saved, None)
        .await
}

pub async fn spawn_local_http_server_with_token(
    bind_addr: &str,
    coord: Arc<BridgeCoordinator>,
    on_show_window: Option<Arc<dyn Fn() + Send + Sync>>,
    on_config_saved: Option<Arc<dyn Fn(AppConfigDto) + Send + Sync>>,
    bridge_token: Option<String>,
) -> Result<(SocketAddr, oneshot::Sender<()>), String> {
    let listener = TcpListener::bind(bind_addr)
        .await
        .map_err(|e| format!("无法监听本地端口 {}: {}", bind_addr, e))?;
    let local_addr = listener.local_addr().map_err(|e| e.to_string())?;

    let token_arc = bridge_token
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .map(Arc::new);

    let ctx = ServerCtx {
        coord,
        on_show_window,
        on_config_saved,
        bridge_token: token_arc,
    };

    let api_routes = Router::new()
        .route("/api/dashboard", get(handle_dashboard))
        .route("/api/status", get(handle_dashboard))
        .route("/api/hook", post(handle_hook))
        .route("/api/ls_context", post(handle_ls_context))
        .route("/api/control", post(handle_control))
        .route("/api/config", post(handle_save_config))
        .route("/api/show", post(handle_show_window))
        .layer(axum::middleware::from_fn_with_state(
            ctx.clone(),
            bridge_token_auth_middleware,
        ));

    let app = Router::new()
        .route(
            "/health",
            get(|| async {
                Json(json!({
                    "ok": true,
                    "app": "feishu-sync-admin",
                    "version": env!("CARGO_PKG_VERSION")
                }))
            }),
        )
        .merge(api_routes)
        .layer(axum::middleware::from_fn(cors_middleware))
        .with_state(ctx);

    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .await;
    });

    Ok((local_addr, shutdown_tx))
}

async fn bridge_token_auth_middleware(
    State(ctx): State<ServerCtx>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> impl IntoResponse {
    if req.method() == Method::OPTIONS {
        return next.run(req).await;
    }
    if let Some(expected) = ctx.bridge_token.as_ref() {
        let provided = req
            .headers()
            .get("x-bridge-token")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .unwrap_or("");
        if provided != expected.as_str() {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({
                    "ok": false,
                    "message": "缺少或无效的 X-Bridge-Token 鉴权头"
                })),
            )
                .into_response();
        }
    }
    next.run(req).await
}

fn is_allowed_local_origin(origin: &str) -> bool {
    let trimmed = origin.trim();
    if matches!(
        trimmed,
        "tauri://localhost" | "http://tauri.localhost" | "https://tauri.localhost"
    ) {
        return true;
    }
    for prefix in ["http://localhost", "http://127.0.0.1"] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            if rest.is_empty()
                || (rest.starts_with(':')
                    && rest.len() > 1
                    && rest[1..].chars().all(|c| c.is_ascii_digit()))
            {
                return true;
            }
        }
    }
    false
}

async fn cors_middleware(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> impl IntoResponse {
    let origin = req
        .headers()
        .get("origin")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);

    if req.method() == Method::OPTIONS {
        if let Some(ref orig) = origin {
            if !is_allowed_local_origin(orig) {
                return StatusCode::FORBIDDEN.into_response();
            }
        }
        let mut resp = StatusCode::NO_CONTENT.into_response();
        if let Some(orig) = origin.as_deref().filter(|o| is_allowed_local_origin(o)) {
            add_cors_headers(resp.headers_mut(), orig);
        }
        return resp;
    }

    let mut resp = next.run(req).await;
    if let Some(orig) = origin.as_deref().filter(|o| is_allowed_local_origin(o)) {
        add_cors_headers(resp.headers_mut(), orig);
    }
    resp
}

fn add_cors_headers(headers: &mut axum::http::HeaderMap, origin: &str) {
    if let Ok(val) = HeaderValue::from_str(origin) {
        headers.insert("Access-Control-Allow-Origin", val);
    }
    headers.insert("Vary", HeaderValue::from_static("Origin"));
    headers.insert(
        "Access-Control-Allow-Methods",
        HeaderValue::from_static("GET, POST, OPTIONS"),
    );
    headers.insert(
        "Access-Control-Allow-Headers",
        HeaderValue::from_static("Content-Type, X-Bridge-Token"),
    );
}

async fn handle_dashboard(State(ctx): State<ServerCtx>) -> Json<Value> {
    let (installed, p_dir, h_exe) = plugin_status();
    let st = ctx.coord.dashboard_state(
        installed,
        p_dir.to_string_lossy().to_string(),
        h_exe.to_string_lossy().to_string(),
    );
    Json(serde_json::to_value(st).unwrap_or_else(|_| json!({})))
}

async fn handle_hook(State(ctx): State<ServerCtx>, Json(payload): Json<Value>) -> Json<Value> {
    Json(ctx.coord.handle_hook_event(payload).await)
}

async fn handle_ls_context(
    State(ctx): State<ServerCtx>,
    Json(payload): Json<Value>,
) -> impl IntoResponse {
    let get_str = |k: &str| -> Option<String> {
        payload
            .get(k)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
    };
    let address = get_str("ls_address")
        .or_else(|| get_str("lsAddress"))
        .unwrap_or_default();
    let csrf_token = get_str("csrf_token")
        .or_else(|| get_str("csrfToken"))
        .unwrap_or_default();
    if address.is_empty() || csrf_token.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"ok": false, "message": "缺少 ls_address 或 csrf_token"})),
        );
    }
    ctx.coord.register_ls_context(
        LsEndpoint {
            address,
            csrf_token,
        },
        get_str("project_id").or_else(|| get_str("projectId")),
        get_str("workspace_name").or_else(|| get_str("workspaceName")),
        get_str("workspace_path").or_else(|| get_str("workspacePath")),
        get_str("conversation_id").or_else(|| get_str("conversationId")),
    );
    (
        StatusCode::OK,
        Json(json!({"ok": true, "message": "已注册 Antigravity 会话连接"})),
    )
}

async fn handle_show_window(State(ctx): State<ServerCtx>) -> Json<Value> {
    if let Some(cb) = ctx.on_show_window.as_ref() {
        cb();
    }
    Json(json!({"ok": true}))
}

async fn handle_save_config(
    State(ctx): State<ServerCtx>,
    Json(cfg): Json<AppConfigDto>,
) -> impl IntoResponse {
    match ctx.coord.update_config(cfg) {
        Ok(()) => {
            let effective = ctx.coord.get_config();
            if let Some(cb) = ctx.on_config_saved.as_ref() {
                cb(effective);
            }
            (
                StatusCode::OK,
                Json(json!({"ok": true, "message": "配置已保存并重连飞书长连接"})),
            )
        }
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({"ok": false, "message": e})),
        ),
    }
}

async fn handle_control(
    State(ctx): State<ServerCtx>,
    Json(payload): Json<Value>,
) -> impl IntoResponse {
    let action = payload.get("action").and_then(|v| v.as_str()).unwrap_or("");
    match action {
        "set_mode" => {
            let mode = match payload.get("mode").and_then(|v| v.as_str()) {
                Some("notify_only") => WorkMode::NotifyOnly,
                Some("paused") => WorkMode::Paused,
                _ => WorkMode::Remote,
            };
            ctx.coord.set_mode(mode);
            (
                StatusCode::OK,
                Json(json!({"ok": true, "message": format!("已切换为 {}", mode.label())})),
            )
        }
        "send_test" => match ctx.coord.send_test_card().await {
            Ok(msg) => (StatusCode::OK, Json(json!({"ok": true, "message": msg}))),
            Err(e) => (
                StatusCode::BAD_REQUEST,
                Json(json!({"ok": false, "message": e})),
            ),
        },
        "release" => {
            let req_id = payload.get("request_id").and_then(|v| v.as_str());
            let ok = ctx.coord.release_pending_by_id(req_id);
            let msg = if ok {
                "已释放当前挂起任务回电脑端"
            } else {
                "当前没有挂起中的任务"
            };
            (StatusCode::OK, Json(json!({"ok": true, "message": msg})))
        }
        "resolve_text" => {
            let req_id = payload.get("request_id").and_then(|v| v.as_str());
            let instr = payload
                .get("instruction")
                .and_then(|v| v.as_str())
                .unwrap_or("批准并继续执行下一步计划");
            let ok = ctx.coord.resolve_pending_by_id(req_id, instr);
            let msg = if ok {
                "已下发下一步指令至电脑会话"
            } else {
                "当前没有等待中的任务"
            };
            (StatusCode::OK, Json(json!({"ok": true, "message": msg})))
        }
        "clear_queue" => {
            let ws = payload.get("workspace").and_then(|v| v.as_str());
            ctx.coord.clear_queued_instruction_for(ws);
            (StatusCode::OK, Json(json!({"ok": true, "message": "已清空排队指令"})))
        }
        "unbind" => {
            ctx.coord.unbind_user();
            (
                StatusCode::OK,
                Json(json!({"ok": true, "message": "已解除飞书手机绑定"})),
            )
        }
        "reinstall_plugin" => {
            if let Some(hook_exe) = locate_sibling_hook_exe() {
                match install_global_plugin(None, &hook_exe) {
                    Ok(dir) => (
                        StatusCode::OK,
                        Json(json!({"ok": true, "message": format!("已安装全局插件至 {}", dir.display())})),
                    ),
                    Err(e) => (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({"ok": false, "message": e})),
                    ),
                }
            } else {
                (
                    StatusCode::NOT_FOUND,
                    Json(json!({"ok": false, "message": "未找到同目录下的 agy-feishu-hook.exe"})),
                )
            }
        }
        "clear_logs" => {
            ctx.coord.clear_logs();
            (StatusCode::OK, Json(json!({"ok": true})))
        }
        _ => (
            StatusCode::BAD_REQUEST,
            Json(json!({"ok": false, "message": "未知操作"})),
        ),
    }
}
