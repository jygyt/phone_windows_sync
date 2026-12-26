use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::Duration;

/// Ultra-lightweight pure-stdlib HTTP/1.1 POST client used by `agy-feishu-hook.exe`.
/// Uses a fast connect timeout (e.g. 250ms) so an inactive bridge fails open in milliseconds,
/// and switches the connected socket to a long read timeout (e.g. 3550s) to wait for phone replies.
pub fn run_hook_over_tcp(
    url: &str,
    raw_input: &str,
    connect_timeout: Duration,
    read_timeout: Duration,
) -> String {
    run_hook_over_tcp_with_token(url, raw_input, connect_timeout, read_timeout, None)
}

pub fn run_hook_over_tcp_with_token(
    url: &str,
    raw_input: &str,
    connect_timeout: Duration,
    read_timeout: Duration,
    bridge_token: Option<&str>,
) -> String {
    if raw_input.trim().is_empty() {
        return "{}".to_string();
    }

    let stripped = url.strip_prefix("http://").unwrap_or(url);
    let (host_port, path) = match stripped.find('/') {
        Some(idx) => (&stripped[..idx], &stripped[idx..]),
        None => (stripped, "/api/hook"),
    };

    let addr: SocketAddr = match host_port
        .to_socket_addrs()
        .ok()
        .and_then(|mut it| it.next())
    {
        Some(a) => a,
        None => return "{}".to_string(),
    };

    let mut stream = match TcpStream::connect_timeout(&addr, connect_timeout) {
        Ok(s) => s,
        Err(_) => return "{}".to_string(),
    };

    let _ = stream.set_read_timeout(Some(read_timeout));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

    let body_bytes = raw_input.as_bytes();
    let token_hdr = bridge_token
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|t| format!("X-Bridge-Token: {}\r\n", t))
        .unwrap_or_default();
    let req_header = format!(
        "POST {} HTTP/1.1\r\nHost: {}\r\n{}Content-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        path,
        host_port,
        token_hdr,
        body_bytes.len()
    );

    if stream.write_all(req_header.as_bytes()).is_err() || stream.write_all(body_bytes).is_err() {
        return "{}".to_string();
    }
    let _ = stream.flush();

    let mut resp_buf = Vec::new();
    if stream.read_to_end(&mut resp_buf).is_err() {
        return "{}".to_string();
    }

    let resp_str = String::from_utf8_lossy(&resp_buf);
    let Some(split_idx) = resp_str.find("\r\n\r\n") else {
        return "{}".to_string();
    };
    let (headers_part, body_part) = resp_str.split_at(split_idx + 4);
    if !headers_part.starts_with("HTTP/1.1 200") && !headers_part.starts_with("HTTP/1.0 200") {
        return "{}".to_string();
    }

    // Handle chunked or plain body cleanly: locate outermost JSON object
    let trimmed = body_part.trim();
    if let (Some(first_brace), Some(last_brace)) = (trimmed.find('{'), trimmed.rfind('}')) {
        if first_brace <= last_brace {
            let candidate = &trimmed[first_brace..=last_brace];
            if serde_json::from_str::<serde_json::Value>(candidate).is_ok() {
                return candidate.to_string();
            }
        }
    }
    "{}".to_string()
}

/// Probes `GET http://127.0.0.1:<port>/health` to identify whether the port is owned by
/// an existing Feishu Sync Admin instance (`"feishu-sync-admin"`) or a third-party app.
pub fn probe_health_app(port: u16, timeout: Duration) -> Option<String> {
    let addr: SocketAddr = format!("127.0.0.1:{}", port).parse().ok()?;
    let mut stream = TcpStream::connect_timeout(&addr, timeout).ok()?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let req = format!(
        "GET /health HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
        port
    );
    stream.write_all(req.as_bytes()).ok()?;
    let _ = stream.flush();
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);
    let idx = text.find("\r\n\r\n")?;
    let body = text[idx + 4..].trim();
    let (fb, lb) = (body.find('{')?, body.rfind('}')?);
    if fb > lb {
        return None;
    }
    let val: serde_json::Value = serde_json::from_str(&body[fb..=lb]).ok()?;
    val.get("app")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
}

/// Attaches documented Antigravity environment metadata (`_agyEnv`) to the hook JSON payload
/// before forwarding it to the local Feishu Sync bridge so the coordinator can detect subagents
/// and launch follow-up conversations via `ConversationService` after a turn completes.
pub fn enrich_hook_payload_with_env<F>(raw_input: &str, mut get_env: F) -> String
where
    F: FnMut(&str) -> Option<String>,
{
    let trimmed = raw_input.trim();
    if trimmed.is_empty() {
        return raw_input.to_string();
    }
    let Ok(mut parsed) = serde_json::from_str::<serde_json::Value>(trimmed) else {
        return raw_input.to_string();
    };
    let Some(obj) = parsed.as_object_mut() else {
        return raw_input.to_string();
    };

    let mut env_obj = serde_json::Map::new();
    for (env_key, json_key) in [
        ("ANTIGRAVITY_LS_ADDRESS", "lsAddress"),
        ("ANTIGRAVITY_CSRF_TOKEN", "csrfToken"),
        ("ANTIGRAVITY_PROJECT_ID", "projectId"),
        ("ANTIGRAVITY_CONVERSATION_ID", "conversationId"),
        ("ANTIGRAVITY_ROOT_CONVERSATION_ID", "rootConversationId"),
    ] {
        if let Some(val) = get_env(env_key) {
            let v = val.trim();
            if !v.is_empty() {
                env_obj.insert(json_key.to_string(), serde_json::Value::String(v.to_string()));
            }
        }
    }

    if !env_obj.is_empty() {
        obj.insert("_agyEnv".to_string(), serde_json::Value::Object(env_obj));
    }
    parsed.to_string()
}

pub fn enrich_hook_payload_from_process_env(raw_input: &str) -> String {
    enrich_hook_payload_with_env(raw_input, |key| std::env::var(key).ok())
}

pub fn resolve_default_hook_url() -> String {
    if let Ok(explicit) = std::env::var("PHONE_SYNC_BRIDGE_URL") {
        if !explicit.trim().is_empty() {
            return explicit.trim().to_string();
        }
    }
    let store_path = crate::config::default_store_path();
    let port = std::fs::read_to_string(store_path)
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|v| v.get("config")?.get("bridge_port")?.as_u64())
        .unwrap_or(18765);
    format!("http://127.0.0.1:{}/api/hook", port)
}

pub fn resolve_default_bridge_token() -> Option<String> {
    if let Ok(explicit) = std::env::var("PHONE_SYNC_BRIDGE_TOKEN") {
        let t = explicit.trim();
        if !t.is_empty() {
            return Some(t.to_string());
        }
    }
    crate::config::read_bridge_token(&crate::config::default_store_path())
}
