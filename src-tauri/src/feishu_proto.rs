use std::collections::HashMap;
use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use prost::Message;
use serde_json::{json, Value};

pub const FRAME_METHOD_CONTROL: i32 = 0;
pub const FRAME_METHOD_DATA: i32 = 1;

pub const HEADER_TYPE: &str = "type";
pub const HEADER_MESSAGE_ID: &str = "message_id";
pub const HEADER_SUM: &str = "sum";
pub const HEADER_SEQ: &str = "seq";
pub const HEADER_BIZ_RT: &str = "biz_rt";

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct Header {
    #[prost(string, required, tag = "1")]
    pub key: String,
    #[prost(string, required, tag = "2")]
    pub value: String,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct Frame {
    #[prost(uint64, required, tag = "1")]
    pub seq_id: u64,
    #[prost(uint64, required, tag = "2")]
    pub log_id: u64,
    #[prost(int32, required, tag = "3")]
    pub service: i32,
    #[prost(int32, required, tag = "4")]
    pub method: i32,
    #[prost(message, repeated, tag = "5")]
    pub headers: Vec<Header>,
    #[prost(string, optional, tag = "6")]
    pub payload_encoding: Option<String>,
    #[prost(string, optional, tag = "7")]
    pub payload_type: Option<String>,
    #[prost(bytes = "vec", optional, tag = "8")]
    pub payload: Option<Vec<u8>>,
    #[prost(string, optional, tag = "9")]
    pub log_id_new: Option<String>,
}

impl Frame {
    pub fn get_header(&self, key: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|h| h.key == key)
            .map(|h| h.value.as_str())
    }
}

pub fn build_ping_frame(service_id: i32) -> Frame {
    Frame {
        seq_id: 0,
        log_id: 0,
        service: service_id,
        method: FRAME_METHOD_CONTROL,
        headers: vec![Header {
            key: HEADER_TYPE.to_string(),
            value: "ping".to_string(),
        }],
        payload_encoding: None,
        payload_type: None,
        payload: None,
        log_id_new: None,
    }
}

pub fn encode_frame(frame: &Frame) -> Vec<u8> {
    frame.encode_to_vec()
}

pub fn decode_frame(bytes: &[u8]) -> Result<Frame, String> {
    Frame::decode(bytes).map_err(|e| format!("protobuf decode failed: {}", e))
}

pub fn build_event_ack_frame(
    incoming: &Frame,
    biz_rt_ms: u128,
    callback_data: Option<&Value>,
) -> Frame {
    let mut out = incoming.clone();
    out.headers.push(Header {
        key: HEADER_BIZ_RT.to_string(),
        value: biz_rt_ms.to_string(),
    });

    let resp_obj = if let Some(cb) = callback_data {
        let encoded = BASE64.encode(cb.to_string().as_bytes());
        json!({
            "code": 200,
            "data": encoded
        })
    } else {
        json!({
            "code": 200
        })
    };

    out.payload = Some(resp_obj.to_string().into_bytes());
    out
}

struct PartialSlot {
    created: Instant,
    chunks: Vec<Option<Vec<u8>>>,
}

pub struct FrameCombiner {
    pending: HashMap<String, PartialSlot>,
}

impl Default for FrameCombiner {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameCombiner {
    pub fn new() -> Self {
        Self {
            pending: HashMap::new(),
        }
    }

    pub fn push(
        &mut self,
        msg_id: &str,
        sum: usize,
        seq: usize,
        chunk: Vec<u8>,
    ) -> Option<Vec<u8>> {
        if sum <= 1 {
            return Some(chunk);
        }
        if seq >= sum {
            return None;
        }

        let now = Instant::now();
        self.pending
            .retain(|_, slot| now.duration_since(slot.created) < Duration::from_secs(15));

        let slot = self
            .pending
            .entry(msg_id.to_string())
            .or_insert_with(|| PartialSlot {
                created: now,
                chunks: vec![None; sum],
            });

        if slot.chunks.len() != sum {
            *slot = PartialSlot {
                created: now,
                chunks: vec![None; sum],
            };
        }
        slot.chunks[seq] = Some(chunk);

        if slot.chunks.iter().all(|c| c.is_some()) {
            let removed = self.pending.remove(msg_id)?;
            let mut combined = Vec::new();
            for part in removed.chunks.into_iter().flatten() {
                combined.extend_from_slice(&part);
            }
            return Some(combined);
        }
        None
    }
}

fn strip_feishu_mentions(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(idx) = rest.find("@_user_") {
        out.push_str(&rest[..idx]);
        let after = &rest[idx + "@_user_".len()..];
        let digits_len = after.chars().take_while(|c| c.is_ascii_digit()).count();
        rest = after[digits_len..].trim_start();
    }
    out.push_str(rest);
    out.trim().to_string()
}

pub fn clean_feishu_text_content(raw_content: &str) -> String {
    if raw_content.is_empty() {
        return String::new();
    }
    let text = if let Ok(v) = serde_json::from_str::<Value>(raw_content) {
        v.get("text")
            .and_then(|t| t.as_str())
            .unwrap_or(raw_content)
            .to_string()
    } else {
        raw_content.to_string()
    };

    strip_feishu_mentions(&text)
}

fn extract_post_body(body: &Value) -> String {
    let mut lines = Vec::new();
    if let Some(title) = body.get("title").and_then(|v| v.as_str()) {
        let t = title.trim();
        if !t.is_empty() {
            lines.push(t.to_string());
        }
    }
    if let Some(paragraphs) = body.get("content").and_then(|v| v.as_array()) {
        for para in paragraphs {
            let Some(elems) = para.as_array() else {
                continue;
            };
            let mut line = String::new();
            for el in elems {
                let tag = el.get("tag").and_then(|v| v.as_str()).unwrap_or("");
                match tag {
                    "text" | "a" | "md" | "code_block" => {
                        if let Some(t) = el.get("text").and_then(|v| v.as_str()) {
                            line.push_str(t);
                        }
                    }
                    _ => {}
                }
            }
            let cleaned = strip_feishu_mentions(&line);
            if !cleaned.is_empty() {
                lines.push(cleaned);
            }
        }
    }
    lines.join("\n").trim().to_string()
}

pub fn extract_feishu_message_text(msg_type: &str, raw_content: &str) -> Option<String> {
    match msg_type {
        "text" => {
            let cleaned = clean_feishu_text_content(raw_content);
            if cleaned.is_empty() {
                None
            } else {
                Some(cleaned)
            }
        }
        "post" => {
            let parsed = serde_json::from_str::<Value>(raw_content).ok()?;
            let body = if parsed.get("content").is_some() {
                &parsed
            } else {
                parsed
                    .get("zh_cn")
                    .or_else(|| parsed.get("en_us"))
                    .or_else(|| parsed.get("ja_jp"))
                    .or_else(|| {
                        parsed
                            .as_object()
                            .and_then(|map| map.values().find(|val| val.get("content").is_some()))
                    })
                    .unwrap_or(&parsed)
            };
            let text = extract_post_body(body);
            if text.is_empty() {
                None
            } else {
                Some(text)
            }
        }
        _ => None,
    }
}

pub fn extract_feishu_image_key(raw_content: &str) -> Option<String> {
    let parsed = serde_json::from_str::<Value>(raw_content).ok()?;
    parsed
        .get("image_key")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub fn extract_feishu_post_images(raw_content: &str) -> Vec<String> {
    let Ok(parsed) = serde_json::from_str::<Value>(raw_content) else {
        return Vec::new();
    };
    let body = if parsed.get("content").is_some() {
        &parsed
    } else {
        parsed
            .get("zh_cn")
            .or_else(|| parsed.get("en_us"))
            .or_else(|| parsed.get("ja_jp"))
            .or_else(|| {
                parsed
                    .as_object()
                    .and_then(|map| map.values().find(|val| val.get("content").is_some()))
            })
            .unwrap_or(&parsed)
    };
    let mut keys = Vec::new();
    if let Some(paragraphs) = body.get("content").and_then(|v| v.as_array()) {
        for para in paragraphs {
            let Some(elems) = para.as_array() else {
                continue;
            };
            for el in elems {
                if el.get("tag").and_then(|v| v.as_str()) == Some("img") {
                    if let Some(k) = el
                        .get("image_key")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        keys.push(k.to_string());
                    }
                }
            }
        }
    }
    keys
}
