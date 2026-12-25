use std::sync::{Mutex, RwLock};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::coordinator::Notifier;

#[derive(Clone, Default)]
pub struct FeishuCredentials {
    pub app_id: String,
    pub app_secret: String,
    pub domain: String,
}

struct CachedToken {
    token: String,
    expires_at: Instant,
}

pub struct FeishuHttpNotifier {
    http: reqwest::Client,
    creds: RwLock<FeishuCredentials>,
    token_cache: Mutex<Option<CachedToken>>,
}

impl FeishuHttpNotifier {
    pub fn new(creds: FeishuCredentials) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(12))
            .build()
            .unwrap_or_default();
        Self {
            http,
            creds: RwLock::new(creds),
            token_cache: Mutex::new(None),
        }
    }

    pub fn update_credentials(&self, creds: FeishuCredentials) {
        if let Ok(mut w) = self.creds.write() {
            *w = creds;
        }
        if let Ok(mut tc) = self.token_cache.lock() {
            *tc = None;
        }
    }

    async fn get_tenant_token(&self) -> Result<(String, String), String> {
        let creds = self.creds.read().map_err(|_| "lock poisoned")?.clone();
        if creds.app_id.trim().is_empty() || creds.app_secret.trim().is_empty() {
            return Err("尚未配置飞书 App ID 或 App Secret".to_string());
        }
        let domain = creds.domain.trim_end_matches('/').to_string();

        if let Ok(guard) = self.token_cache.lock() {
            if let Some(cached) = guard.as_ref() {
                if Instant::now() < cached.expires_at {
                    return Ok((domain, cached.token.clone()));
                }
            }
        }

        let url = format!("{}/open-apis/auth/v3/tenant_access_token/internal", domain);
        let resp = self
            .http
            .post(&url)
            .json(&json!({
                "app_id": creds.app_id,
                "app_secret": creds.app_secret
            }))
            .send()
            .await
            .map_err(|e| format!("请求飞书 token 失败: {}", e))?;

        let body: Value = resp
            .json()
            .await
            .map_err(|e| format!("解析飞书 token 响应失败: {}", e))?;
        let code = body.get("code").and_then(|c| c.as_i64()).unwrap_or(-1);
        if code != 0 {
            let msg = body.get("msg").and_then(|m| m.as_str()).unwrap_or("unknown");
            return Err(format!("获取飞书 token 错误 (code={}): {}", code, msg));
        }

        let token = body
            .get("tenant_access_token")
            .and_then(|t| t.as_str())
            .ok_or_else(|| "响应缺少 tenant_access_token".to_string())?
            .to_string();
        let expire_sec = body.get("expire").and_then(|e| e.as_u64()).unwrap_or(7200);
        let ttl = expire_sec.saturating_sub(120).max(60);

        if let Ok(mut guard) = self.token_cache.lock() {
            *guard = Some(CachedToken {
                token: token.clone(),
                expires_at: Instant::now() + Duration::from_secs(ttl),
            });
        }
        Ok((domain, token))
    }

    async fn send_im_message(
        &self,
        chat_id: &str,
        msg_type: &str,
        content_json_str: String,
    ) -> Result<String, String> {
        let (domain, token) = self.get_tenant_token().await?;
        let url = format!(
            "{}/open-apis/im/v1/messages?receive_id_type=chat_id",
            domain
        );
        let resp = self
            .http
            .post(&url)
            .bearer_auth(token)
            .json(&json!({
                "receive_id": chat_id,
                "msg_type": msg_type,
                "content": content_json_str
            }))
            .send()
            .await
            .map_err(|e| format!("发送飞书消息网络错误: {}", e))?;

        let body: Value = resp
            .json()
            .await
            .map_err(|e| format!("解析飞书发送响应失败: {}", e))?;
        let code = body.get("code").and_then(|c| c.as_i64()).unwrap_or(-1);
        if code != 0 {
            let msg = body.get("msg").and_then(|m| m.as_str()).unwrap_or("unknown");
            return Err(format!("飞书发消息失败 (code={}): {}", code, msg));
        }
        let msg_id = body
            .get("data")
            .and_then(|d| d.get("message_id"))
            .and_then(|m| m.as_str())
            .unwrap_or("")
            .to_string();
        Ok(msg_id)
    }
}

#[async_trait::async_trait]
impl Notifier for FeishuHttpNotifier {
    async fn send_card(&self, chat_id: &str, card: &Value) -> Result<String, String> {
        self.send_im_message(chat_id, "interactive", card.to_string())
            .await
    }

    async fn send_text(&self, chat_id: &str, text: &str) -> Result<String, String> {
        self.send_im_message(chat_id, "text", json!({ "text": text }).to_string())
            .await
    }
}
