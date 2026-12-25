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
    let req_header = format!(
        "POST {} HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        path,
        host_port,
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
