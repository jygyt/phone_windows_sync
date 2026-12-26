use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LsEndpoint {
    pub address: String,
    pub csrf_token: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConversationMeta {
    pub project_id: Option<String>,
    pub environment_id: Option<String>,
    pub parent_conversation_id: Option<String>,
    pub run_state: String,
    pub summary: String,
    pub update_time: String,
}

#[derive(Debug, Clone)]
pub struct LaunchConversationRequest {
    pub project_id: Option<String>,
    pub environment_id: Option<String>,
    pub title: Option<String>,
    pub model: Option<String>,
    pub prompt_text: String,
}

#[async_trait::async_trait]
pub trait ConversationLauncher: Send + Sync {
    async fn get_conversation(
        &self,
        ls: &LsEndpoint,
        conversation_id: &str,
    ) -> Result<ConversationMeta, String>;

    async fn create_conversation(
        &self,
        ls: &LsEndpoint,
        req: LaunchConversationRequest,
    ) -> Result<String, String>;
}

pub struct HttpConversationLauncher {
    http: reqwest::Client,
}

impl Default for HttpConversationLauncher {
    fn default() -> Self {
        Self::new()
    }
}

impl HttpConversationLauncher {
    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap_or_default();
        Self { http }
    }

    fn normalize_base(address: &str) -> String {
        let trimmed = address.trim().trim_end_matches('/');
        if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            trimmed.to_string()
        } else {
            format!("http://{}", trimmed)
        }
    }
}

#[async_trait::async_trait]
impl ConversationLauncher for HttpConversationLauncher {
    async fn get_conversation(
        &self,
        ls: &LsEndpoint,
        conversation_id: &str,
    ) -> Result<ConversationMeta, String> {
        if ls.address.trim().is_empty() || ls.csrf_token.trim().is_empty() {
            return Err("Antigravity 本地服务地址或令牌为空".to_string());
        }
        let url = format!(
            "{}/product.v1.ConversationService/GetConversation",
            Self::normalize_base(&ls.address)
        );
        let resp = self
            .http
            .post(&url)
            .header("Content-Type", "application/json")
            .header("Connect-Protocol-Version", "1")
            .header("x-antigravity-csrf-token", &ls.csrf_token)
            .json(&json!({ "conversationId": conversation_id }))
            .send()
            .await
            .map_err(|e| format!("请求 GetConversation 失败: {}", e))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let txt = resp.text().await.unwrap_or_default();
            return Err(format!("GetConversation 返回 HTTP {}: {}", status, txt));
        }

        let body: Value = resp
            .json()
            .await
            .map_err(|e| format!("解析 GetConversation 响应失败: {}", e))?;

        let non_empty = |s: Option<&str>| -> Option<String> {
            s.map(str::trim)
                .filter(|v| !v.is_empty())
                .map(|v| v.to_string())
        };

        Ok(ConversationMeta {
            project_id: non_empty(body.pointer("/metadata/projectId").and_then(|v| v.as_str())),
            environment_id: non_empty(
                body.pointer("/metadata/environmentId")
                    .and_then(|v| v.as_str()),
            ),
            parent_conversation_id: non_empty(
                body.pointer("/metadata/parentConversationId")
                    .and_then(|v| v.as_str()),
            ),
            run_state: body
                .pointer("/state/runState")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            summary: body
                .pointer("/state/summary")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            update_time: body
                .pointer("/state/updateTime")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
        })
    }

    async fn create_conversation(
        &self,
        ls: &LsEndpoint,
        req: LaunchConversationRequest,
    ) -> Result<String, String> {
        if ls.address.trim().is_empty() || ls.csrf_token.trim().is_empty() {
            return Err("Antigravity 本地服务地址或令牌未就绪".to_string());
        }
        let url = format!(
            "{}/product.v1.ConversationService/CreateConversation",
            Self::normalize_base(&ls.address)
        );

        let mut payload = serde_json::Map::new();
        if let Some(pid) = req.project_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            payload.insert("projectId".to_string(), Value::String(pid.to_string()));
            if let Some(eid) = req
                .environment_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                payload.insert("environmentId".to_string(), Value::String(eid.to_string()));
            }
        }
        if let Some(title) = req.title.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            payload.insert("title".to_string(), Value::String(title.to_string()));
        }
        if let Some(model) = req
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto"))
        {
            payload.insert("model".to_string(), Value::String(model.to_string()));
        }
        payload.insert("tags".to_string(), json!(["feishu-remote"]));
        payload.insert("prompt".to_string(), json!([{ "text": req.prompt_text }]));

        let resp = self
            .http
            .post(&url)
            .header("Content-Type", "application/json")
            .header("Connect-Protocol-Version", "1")
            .header("x-antigravity-csrf-token", &ls.csrf_token)
            .json(&Value::Object(payload))
            .send()
            .await
            .map_err(|e| format!("请求 CreateConversation 失败: {}", e))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let txt = resp.text().await.unwrap_or_default();
            return Err(format!("CreateConversation 返回 HTTP {}: {}", status, txt));
        }

        let body: Value = resp
            .json()
            .await
            .map_err(|e| format!("解析 CreateConversation 响应失败: {}", e))?;
        let new_id = body
            .pointer("/conversation/id")
            .or_else(|| body.get("id"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        Ok(new_id)
    }
}
