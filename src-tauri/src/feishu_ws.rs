use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::watch;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use url::Url;

use crate::coordinator::{BridgeCoordinator, CardActionEvent};
use crate::feishu_api::FeishuCredentials;
use crate::feishu_proto::{
    build_event_ack_frame, build_ping_frame, decode_frame, encode_frame,
    extract_feishu_image_key, extract_feishu_message_text, extract_feishu_post_images,
    FrameCombiner, FRAME_METHOD_CONTROL, FRAME_METHOD_DATA, HEADER_MESSAGE_ID, HEADER_SEQ,
    HEADER_SUM, HEADER_TYPE,
};

pub struct FeishuWsController {
    tx: watch::Sender<FeishuCredentials>,
}

impl FeishuWsController {
    pub fn spawn(initial: FeishuCredentials, coordinator: Arc<BridgeCoordinator>) -> Self {
        let (tx, rx) = watch::channel(initial);
        tokio::spawn(ws_supervisor_loop(rx, coordinator));
        Self { tx }
    }

    pub fn reload(&self, creds: FeishuCredentials) {
        let _ = self.tx.send(creds);
    }
}

async fn discover_ws_endpoint(
    http: &reqwest::Client,
    creds: &FeishuCredentials,
) -> Result<(String, i32, u64), String> {
    let domain = creds.domain.trim_end_matches('/');
    let url = format!("{}/callback/ws/endpoint", domain);
    let resp = http
        .post(&url)
        .header("locale", "zh")
        .json(&json!({
            "AppID": creds.app_id,
            "AppSecret": creds.app_secret
        }))
        .send()
        .await
        .map_err(|e| format!("请求飞书长连接节点失败: {}", e))?;

    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("解析飞书长连接节点响应失败: {}", e))?;
    let code = body.get("code").and_then(|c| c.as_i64()).unwrap_or(-1);
    if code != 0 {
        let msg = body.get("msg").and_then(|m| m.as_str()).unwrap_or("凭证无效或未开启机器人");
        return Err(format!("飞书握手鉴权失败 (code={}): {}", code, msg));
    }

    let ws_url = body
        .get("data")
        .and_then(|d| d.get("URL"))
        .and_then(|u| u.as_str())
        .ok_or_else(|| "飞书未返回长连接 URL".to_string())?
        .to_string();

    let ping_sec = body
        .get("data")
        .and_then(|d| d.get("ClientConfig"))
        .and_then(|c| c.get("PingInterval"))
        .and_then(|p| p.as_u64())
        .unwrap_or(90)
        .max(15);

    let parsed = Url::parse(&ws_url).map_err(|e| format!("非法 WS URL: {}", e))?;
    let service_id = parsed
        .query_pairs()
        .find(|(k, _)| k == "service_id")
        .and_then(|(_, v)| v.parse::<i32>().ok())
        .unwrap_or(0);

    Ok((ws_url, service_id, ping_sec))
}

async fn ws_supervisor_loop(
    mut rx: watch::Receiver<FeishuCredentials>,
    coord: Arc<BridgeCoordinator>,
) {
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap_or_default();
    let mut backoff_sec: u64 = 3;

    loop {
        let creds = rx.borrow_and_update().clone();
        if creds.app_id.trim().is_empty() || creds.app_secret.trim().is_empty() {
            backoff_sec = 3;
            coord.set_ws_status(
                "disconnected",
                "请在「飞书机器人配置」页面填入 App ID 与 App Secret",
            );
            if rx.changed().await.is_err() {
                break;
            }
            continue;
        }

        coord.set_ws_status("connecting", "正在向 open.feishu.cn 申请长连接隧道...");
        let endpoint = tokio::select! {
            _ = rx.changed() => { backoff_sec = 3; continue; },
            res = discover_ws_endpoint(&http, &creds) => res,
        };

        let (ws_url, service_id, mut ping_sec) = match endpoint {
            Ok(v) => v,
            Err(err) => {
                let wait = backoff_sec.max(5);
                backoff_sec = (backoff_sec * 2).min(30);
                coord.set_ws_status("error", &err);
                coord.log("ERROR", "feishu", format!("{}（{}s 后重试）", err, wait));
                tokio::select! {
                    _ = rx.changed() => { backoff_sec = 3; continue; },
                    _ = tokio::time::sleep(Duration::from_secs(wait)) => continue,
                }
            }
        };

        let conn_res = tokio::select! {
            _ = rx.changed() => { backoff_sec = 3; continue; },
            res = tokio_tungstenite::connect_async(&ws_url) => res,
        };

        let (ws_stream, _) = match conn_res {
            Ok(pair) => pair,
            Err(e) => {
                let wait = backoff_sec;
                backoff_sec = (backoff_sec * 2).min(30);
                let msg = format!("建立飞书 WebSocket 失败: {}（{}s 后重试）", e, wait);
                coord.set_ws_status("error", &msg);
                coord.log("ERROR", "feishu", &msg);
                tokio::select! {
                    _ = rx.changed() => { backoff_sec = 3; continue; },
                    _ = tokio::time::sleep(Duration::from_secs(wait)) => continue,
                }
            }
        };

        backoff_sec = 3;
        coord.set_ws_status("connected", "飞书官方 WebSocket 长连接实时在线");
        coord.log(
            "INFO",
            "feishu",
            format!("已成功连接飞书长连接通道 (service_id={})", service_id),
        );

        let (mut sink, mut stream) = ws_stream.split();
        let mut combiner = FrameCombiner::new();
        let mut ping_ticker = tokio::time::interval(Duration::from_secs(ping_sec));
        ping_ticker.tick().await; // skip immediate tick
        let mut last_activity = Instant::now();

        let mut reload_triggered = false;
        loop {
            tokio::select! {
                changed = rx.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    reload_triggered = true;
                    let _ = sink.close().await;
                    break;
                }
                _ = ping_ticker.tick() => {
                    let stale_limit = Duration::from_secs(ping_sec.saturating_mul(2).saturating_add(30));
                    if last_activity.elapsed() > stale_limit {
                        coord.log(
                            "WARN",
                            "feishu",
                            format!(
                                "飞书长连接超过 {}s 未收到心跳响应，判定假在线并主动重连",
                                last_activity.elapsed().as_secs()
                            ),
                        );
                        let _ = sink.close().await;
                        break;
                    }
                    let ping_bytes = encode_frame(&build_ping_frame(service_id));
                    if let Err(e) = sink.send(WsMessage::Binary(ping_bytes)).await {
                        coord.log("WARN", "feishu", format!("飞书心跳发送断开，准备重连: {}", e));
                        break;
                    }
                }
                maybe_msg = stream.next() => {
                    let Some(msg_res) = maybe_msg else {
                        coord.log("WARN", "feishu", "飞书长连接被远端关闭，正在自动重连...");
                        break;
                    };
                    let msg = match msg_res {
                        Ok(m) => m,
                        Err(e) => {
                            coord.log("WARN", "feishu", format!("飞书长连接读取中断，准备重连: {}", e));
                            break;
                        }
                    };
                    last_activity = Instant::now();

                    if let WsMessage::Binary(bin) = msg {
                        let Ok(frame) = decode_frame(&bin) else {
                            continue;
                        };
                        if frame.method == FRAME_METHOD_CONTROL {
                            if frame.get_header(HEADER_TYPE) == Some("pong") {
                                if let Some(pl) = frame.payload.as_ref() {
                                    if let Ok(cfg) = serde_json::from_slice::<Value>(pl) {
                                        if let Some(new_ping) = cfg.get("PingInterval").and_then(|p| p.as_u64()) {
                                            if new_ping >= 15 && new_ping != ping_sec {
                                                ping_sec = new_ping;
                                                ping_ticker = tokio::time::interval(Duration::from_secs(ping_sec));
                                                ping_ticker.tick().await;
                                            }
                                        }
                                    }
                                }
                            }
                        } else if frame.method == FRAME_METHOD_DATA {
                            let msg_id = frame.get_header(HEADER_MESSAGE_ID).unwrap_or("").to_string();
                            let sum = frame.get_header(HEADER_SUM).and_then(|s| s.parse::<usize>().ok()).unwrap_or(1);
                            let seq = frame.get_header(HEADER_SEQ).and_then(|s| s.parse::<usize>().ok()).unwrap_or(0);
                            let msg_type = frame.get_header(HEADER_TYPE).unwrap_or("").to_string();
                            let chunk = frame.payload.clone().unwrap_or_default();

                            let Some(full_payload) = combiner.push(&msg_id, sum, seq, chunk) else {
                                continue;
                            };

                            let start_ts = Instant::now();
                            let mut callback_resp: Option<Value> = None;

                            if msg_type == "event" || msg_type == "card" {
                                if let Ok(ev_json) = serde_json::from_slice::<Value>(&full_payload) {
                                    let ev_type = ev_json
                                        .get("header")
                                        .and_then(|h| h.get("event_type"))
                                        .and_then(|t| t.as_str())
                                        .unwrap_or("");

                                    if ev_type == "im.message.receive_v1" {
                                        let open_id = ev_json
                                            .pointer("/event/sender/sender_id/open_id")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("")
                                            .to_string();
                                        let chat_id = ev_json
                                            .pointer("/event/message/chat_id")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("")
                                            .to_string();
                                        let im_msg_id = ev_json
                                            .pointer("/event/message/message_id")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("")
                                            .to_string();
                                        let parent_id = ev_json
                                            .pointer("/event/message/parent_id")
                                            .or_else(|| ev_json.pointer("/event/message/root_id"))
                                            .and_then(|v| v.as_str())
                                            .map(str::trim)
                                            .filter(|s| !s.is_empty())
                                            .map(|s| s.to_string());
                                        let im_type = ev_json
                                            .pointer("/event/message/message_type")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("");
                                        let raw_content = ev_json
                                            .pointer("/event/message/content")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("");

                                        let im_type_owned = im_type.to_string();
                                        if im_type == "image" {
                                            if let Some(img_key) = extract_feishu_image_key(raw_content) {
                                                let c_clone = Arc::clone(&coord);
                                                tokio::spawn(async move {
                                                    c_clone
                                                        .handle_feishu_image(
                                                            &open_id,
                                                            &chat_id,
                                                            &im_msg_id,
                                                            &img_key,
                                                            None,
                                                            parent_id.as_deref(),
                                                        )
                                                        .await;
                                                });
                                            }
                                        } else if im_type == "post" {
                                            let text = extract_feishu_message_text(im_type, raw_content);
                                            let imgs = extract_feishu_post_images(raw_content);
                                            let c_clone = Arc::clone(&coord);
                                            if let Some(first_img) = imgs.into_iter().next() {
                                                tokio::spawn(async move {
                                                    c_clone
                                                        .handle_feishu_image(
                                                            &open_id,
                                                            &chat_id,
                                                            &im_msg_id,
                                                            &first_img,
                                                            text.as_deref(),
                                                            parent_id.as_deref(),
                                                        )
                                                        .await;
                                                });
                                            } else if let Some(t) = text {
                                                tokio::spawn(async move {
                                                    c_clone
                                                        .handle_feishu_text_with_reply(
                                                            &open_id,
                                                            &chat_id,
                                                            &t,
                                                            &im_msg_id,
                                                            parent_id.as_deref(),
                                                        )
                                                        .await;
                                                });
                                            }
                                        } else if let Some(text) = extract_feishu_message_text(im_type, raw_content) {
                                            let c_clone = Arc::clone(&coord);
                                            tokio::spawn(async move {
                                                c_clone
                                                    .handle_feishu_text_with_reply(
                                                        &open_id,
                                                        &chat_id,
                                                        &text,
                                                        &im_msg_id,
                                                        parent_id.as_deref(),
                                                    )
                                                    .await;
                                            });
                                        } else {
                                            let c_clone = Arc::clone(&coord);
                                            tokio::spawn(async move {
                                                c_clone
                                                    .handle_feishu_unsupported_message(
                                                        &open_id,
                                                        &chat_id,
                                                        &im_msg_id,
                                                        &im_type_owned,
                                                    )
                                                    .await;
                                            });
                                        }
                                    } else if ev_type == "card.action.trigger" || msg_type == "card" {
                                        let event_id = ev_json
                                            .pointer("/header/event_id")
                                            .or_else(|| ev_json.pointer("/event/token"))
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("")
                                            .to_string();
                                        let open_id = ev_json
                                            .pointer("/event/operator/open_id")
                                            .or_else(|| ev_json.pointer("/open_id"))
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("")
                                            .to_string();
                                        let chat_id = ev_json
                                            .pointer("/event/context/open_chat_id")
                                            .or_else(|| ev_json.pointer("/open_chat_id"))
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("")
                                            .to_string();
                                        let open_message_id = ev_json
                                            .pointer("/event/context/open_message_id")
                                            .or_else(|| ev_json.pointer("/event/open_message_id"))
                                            .or_else(|| ev_json.pointer("/open_message_id"))
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("")
                                            .to_string();
                                        let action_name = ev_json
                                            .pointer("/event/action/name")
                                            .or_else(|| ev_json.pointer("/action/name"))
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("")
                                            .to_string();
                                        let raw_val = ev_json
                                            .pointer("/event/action/value")
                                            .or_else(|| ev_json.pointer("/action/value"))
                                            .cloned()
                                            .unwrap_or_else(|| json!({}));
                                        let parsed_val = if let Some(s) = raw_val.as_str() {
                                            serde_json::from_str::<Value>(s).unwrap_or_else(|_| json!({}))
                                        } else {
                                            raw_val
                                        };
                                        let raw_form = ev_json
                                            .pointer("/event/action/form_value")
                                            .or_else(|| ev_json.pointer("/event/form_value"))
                                            .or_else(|| ev_json.pointer("/action/form_value"))
                                            .cloned()
                                            .unwrap_or_else(|| json!({}));
                                        let parsed_form = if let Some(s) = raw_form.as_str() {
                                            serde_json::from_str::<Value>(s).unwrap_or_else(|_| json!({}))
                                        } else {
                                            raw_form
                                        };
                                        let input_value = ev_json
                                            .pointer("/event/action/input_value")
                                            .or_else(|| ev_json.pointer("/action/input_value"))
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("")
                                            .to_string();

                                        callback_resp = Some(coord.handle_card_event(CardActionEvent {
                                            event_id,
                                            open_id,
                                            chat_id,
                                            open_message_id,
                                            action_name,
                                            action_value: parsed_val,
                                            form_value: parsed_form,
                                            input_value,
                                        }));
                                    }
                                }
                            }

                            let ack = build_event_ack_frame(
                                &frame,
                                start_ts.elapsed().as_millis(),
                                callback_resp.as_ref(),
                            );
                            let _ = sink.send(WsMessage::Binary(encode_frame(&ack))).await;
                        }
                    } else if let WsMessage::Ping(p) = msg {
                        let _ = sink.send(WsMessage::Pong(p)).await;
                    } else if let WsMessage::Close(_) = msg {
                        break;
                    }
                }
            }
        }

        if !reload_triggered {
            let wait = backoff_sec;
            backoff_sec = (backoff_sec * 2).min(30);
            coord.set_ws_status("connecting", format!("连接中断，{} 秒后自动重连飞书...", wait));
            tokio::select! {
                _ = rx.changed() => { backoff_sec = 3; continue; },
                _ = tokio::time::sleep(Duration::from_secs(wait)) => continue,
            }
        } else {
            backoff_sec = 3;
        }
    }
}
