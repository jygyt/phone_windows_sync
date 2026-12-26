use std::io::{self, Read, Write};
use std::path::Path;
use std::time::Duration;

use feishu_sync_core::hook_client::{
    enrich_hook_payload_from_process_env, resolve_default_bridge_token, resolve_default_hook_url,
    run_hook_over_tcp_with_token,
};
use serde_json::json;

fn run_sync_ls_mode() {
    let ls_address = std::env::var("ANTIGRAVITY_LS_ADDRESS").unwrap_or_default();
    let csrf_token = std::env::var("ANTIGRAVITY_CSRF_TOKEN").unwrap_or_default();
    if ls_address.trim().is_empty() || csrf_token.trim().is_empty() {
        eprintln!("ANTIGRAVITY_LS_ADDRESS or ANTIGRAVITY_CSRF_TOKEN not present in environment");
        std::process::exit(1);
    }
    let project_id = std::env::var("ANTIGRAVITY_PROJECT_ID").ok();
    let conversation_id = std::env::var("ANTIGRAVITY_CONVERSATION_ID").ok();
    let cwd = std::env::current_dir()
        .ok()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    let ws_name = Path::new(cwd.trim_end_matches(&['/', '\\'][..]))
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_string();

    let hook_url = resolve_default_hook_url();
    let ls_url = hook_url.replace("/api/hook", "/api/ls_context");
    let token = resolve_default_bridge_token();
    let body = json!({
        "ls_address": ls_address,
        "csrf_token": csrf_token,
        "project_id": project_id,
        "workspace_name": ws_name,
        "workspace_path": cwd,
        "conversation_id": conversation_id,
    })
    .to_string();
    let out = run_hook_over_tcp_with_token(
        &ls_url,
        &body,
        Duration::from_millis(400),
        Duration::from_secs(3),
        token.as_deref(),
    );
    println!("{}", out);
}

fn main() {
    if std::env::args().any(|a| a == "--sync-ls") {
        run_sync_ls_mode();
        return;
    }

    let mut input = String::new();
    let _ = io::stdin().read_to_string(&mut input);
    let trimmed = input.trim_start_matches('\u{feff}');
    let enriched = enrich_hook_payload_from_process_env(trimmed);
    let url = resolve_default_hook_url();
    let token = resolve_default_bridge_token();
    let out = run_hook_over_tcp_with_token(
        &url,
        &enriched,
        Duration::from_millis(250),
        Duration::from_secs(3550),
        token.as_deref(),
    );
    let mut stdout = io::stdout().lock();
    let _ = stdout.write_all(out.as_bytes());
    let _ = stdout.write_all(b"\n");
    let _ = stdout.flush();
}
