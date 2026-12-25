use std::fs;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use feishu_sync_core::cards::{build_ask_question_card, build_stop_card};
use feishu_sync_core::config::WorkMode;
use feishu_sync_core::coordinator::{BridgeCoordinator, Notifier};
use feishu_sync_core::feishu_proto::{
    build_event_ack_frame, build_ping_frame, clean_feishu_text_content, decode_frame, encode_frame,
    Frame, FrameCombiner, Header, FRAME_METHOD_CONTROL, FRAME_METHOD_DATA,
};
use feishu_sync_core::hook_client::run_hook_over_tcp;
use feishu_sync_core::http_server::spawn_local_http_server;
use feishu_sync_core::transcript::{extract_turn_context, strip_user_request_tags};
use serde_json::{json, Value};
use tempfile::tempdir;

#[derive(Default)]
struct MockNotifier {
    cards: Mutex<Vec<(String, Value)>>,
    texts: Mutex<Vec<(String, String)>>,
}

#[async_trait::async_trait]
impl Notifier for MockNotifier {
    async fn send_card(&self, chat_id: &str, card: &Value) -> Result<String, String> {
        let mut guard = self.cards.lock().unwrap();
        guard.push((chat_id.to_string(), card.clone()));
        Ok(format!("om_card_{}", guard.len()))
    }

    async fn send_text(&self, chat_id: &str, text: &str) -> Result<String, String> {
        let mut guard = self.texts.lock().unwrap();
        guard.push((chat_id.to_string(), text.to_string()));
        Ok(format!("om_txt_{}", guard.len()))
    }
}

#[test]
fn transcript_strips_tags_and_resolves_truncated_full_jsonl_and_artifacts() {
    let raw = "<USER_REQUEST>\n重构订单状态机并输出计划\n</USER_REQUEST>\n<ADDITIONAL_METADATA>...</ADDITIONAL_METADATA>";
    assert_eq!(strip_user_request_tags(raw), "重构订单状态机并输出计划");

    let dir = tempdir().unwrap();
    let brain = dir.path().join("brain_1");
    let logs = brain.join(".system_generated").join("logs");
    let scratch = brain.join("scratch");
    fs::create_dir_all(&logs).unwrap();
    fs::create_dir_all(&scratch).unwrap();

    fs::write(logs.join("sys.md"), "ignore me").unwrap();
    fs::write(scratch.join("tmp.md"), "ignore me too").unwrap();
    fs::write(brain.join("implementation_plan.md"), "# 状态机改造计划\n- 第一步").unwrap();

    let compact = [
        json!({"step_index": 0, "type": "USER_INPUT", "content": raw}),
        json!({"step_index": 3, "type": "PLANNER_RESPONSE", "content": "截断内容...", "truncated_fields": ["content"]}),
    ];
    let full = [
        compact[0].clone(),
        json!({"step_index": 3, "type": "PLANNER_RESPONSE", "content": "完整版三千字架构改造方案，请确认是否继续。"}),
    ];

    fs::write(
        logs.join("transcript.jsonl"),
        compact.iter().map(|v| v.to_string()).collect::<Vec<_>>().join("\n"),
    )
    .unwrap();
    fs::write(
        logs.join("transcript_full.jsonl"),
        full.iter().map(|v| v.to_string()).collect::<Vec<_>>().join("\n"),
    )
    .unwrap();

    let ctx = extract_turn_context(
        logs.join("transcript.jsonl").to_str().unwrap(),
        brain.to_str().unwrap(),
        "",
    );
    assert_eq!(ctx.user_request, "重构订单状态机并输出计划");
    assert_eq!(ctx.latest_response, "完整版三千字架构改造方案，请确认是否继续。");
    assert_eq!(ctx.artifacts.len(), 1);
    assert_eq!(ctx.artifacts[0].name, "implementation_plan.md");
}

#[test]
fn feishu_protobuf_frame_roundtrip_multipart_combiner_and_ack_base64() {
    let ping = build_ping_frame(12345);
    let bytes = encode_frame(&ping);
    let decoded = decode_frame(&bytes).unwrap();
    assert_eq!(decoded.method, FRAME_METHOD_CONTROL);
    assert_eq!(decoded.service, 12345);

    let mut combiner = FrameCombiner::new();
    assert!(combiner.push("msg_split", 2, 0, b"{\"hello\":".to_vec()).is_none());
    let merged = combiner.push("msg_split", 2, 1, b"\"world\"}".to_vec()).unwrap();
    assert_eq!(String::from_utf8(merged).unwrap(), "{\"hello\":\"world\"}");

    let incoming = Frame {
        seq_id: 99,
        log_id: 88,
        service: 7,
        method: FRAME_METHOD_DATA,
        headers: vec![Header {
            key: "type".into(),
            value: "event".into(),
        }],
        payload_encoding: None,
        payload_type: None,
        payload: Some(b"{}".to_vec()),
        log_id_new: None,
    };
    let toast = json!({"toast": {"type": "success", "content": "已批准"}});
    let ack = build_event_ack_frame(&incoming, 12, Some(&toast));
    assert!(ack.headers.iter().any(|h| h.key == "biz_rt" && h.value == "12"));
    let ack_json: Value = serde_json::from_slice(ack.payload.as_ref().unwrap()).unwrap();
    assert_eq!(ack_json["code"], 200);
    assert!(ack_json["data"].as_str().unwrap().len() > 8);

    assert_eq!(
        clean_feishu_text_content("{\"text\":\"@_user_1  继续下一步 \"}"),
        "继续下一步"
    );
}

#[test]
fn feishu_cards_use_v2_schema_and_callback_behaviors() {
    let stop_card = build_stop_card(
        "req_1",
        "phone_windows_sync",
        "构建客户端",
        "已完成第一阶段",
        &["plan.md".to_string()],
        true,
    );
    assert_eq!(stop_card["schema"], "2.0");
    let s = stop_card.to_string();
    assert!(s.contains("\"type\":\"callback\""));
    assert!(s.contains("req_1"));

    let ask_card = build_ask_question_card(
        "req_2",
        "demo",
        &[json!({"question": "选哪个主题？", "options": ["深色", "浅色"]})],
    );
    assert_eq!(ask_card["schema"], "2.0");
    assert!(ask_card.to_string().contains("深色"));
}

#[tokio::test]
async fn coordinator_and_http_hook_end_to_end_chinese_utf8_roundtrip() {
    let dir = tempdir().unwrap();
    let notifier = Arc::new(MockNotifier::default());
    let coord = Arc::new(BridgeCoordinator::new(
        dir.path().join("config.json"),
        notifier.clone(),
    ));

    // 1. Auto-binds first user and rejects intruder
    coord
        .handle_feishu_text("ou_owner", "oc_owner", "你好", "m1")
        .await;
    assert_eq!(coord.snapshot().bound_open_id, "ou_owner");

    coord
        .handle_feishu_text("ou_hacker", "oc_hacker", "/pc", "m2")
        .await;
    assert_eq!(coord.snapshot().mode, WorkMode::Remote);

    // 2. Spawn real Axum local HTTP server and test pure-Rust TCP hook client round-trip
    let (addr, shutdown_tx) = spawn_local_http_server("127.0.0.1:0", coord.clone(), None)
        .await
        .unwrap();

    let hook_coord = coord.clone();
    let reply_task = tokio::spawn(async move {
        for _ in 0..50 {
            if hook_coord.snapshot().pending.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        hook_coord
            .handle_feishu_text(
                "ou_owner",
                "oc_owner",
                "同意计划，开始编译 Tauri 客户端",
                "m_reply_utf8",
            )
            .await;
    });

    let hook_input = json!({
        "hookEventName": "Stop",
        "conversationId": "conv_rust_1",
        "workspacePaths": ["c:/Users/yunzai/gitSpace/phone_windows_sync"],
        "terminationReason": "NO_TOOL_CALL",
        "fullyIdle": true,
        "lastUserInput": "<USER_REQUEST>构建 Rust 客户端</USER_REQUEST>"
    })
    .to_string();

    let hook_out = tokio::task::spawn_blocking(move || {
        run_hook_over_tcp(
            &format!("http://{}/api/hook", addr),
            &hook_input,
            Duration::from_millis(500),
            Duration::from_secs(5),
        )
    })
    .await
    .unwrap();

    reply_task.await.unwrap();
    let parsed: Value = serde_json::from_str(&hook_out).unwrap();
    assert_eq!(parsed["decision"], "continue");
    assert!(parsed["reason"]
        .as_str()
        .unwrap()
        .contains("同意计划，开始编译 Tauri 客户端"));

    // 3. Offline port fails open immediately with {}
    let offline_out = run_hook_over_tcp(
        "http://127.0.0.1:19/api/hook",
        "{\"hookEventName\":\"Stop\"}",
        Duration::from_millis(100),
        Duration::from_secs(1),
    );
    assert_eq!(offline_out.trim(), "{}");

    let _ = shutdown_tx.send(());
}

#[test]
fn plugin_installer_writes_valid_manifest_and_self_contained_hook_config() {
    let dir = tempdir().unwrap();
    let fake_hook = dir.path().join("agy-feishu-hook.exe");
    fs::write(&fake_hook, b"MZ_DUMMY").unwrap();

    let plugins_root = dir.path().join("plugins");
    let installed_dir =
        feishu_sync_core::win_sys::install_global_plugin(Some(&plugins_root), &fake_hook).unwrap();

    assert!(installed_dir.join("agy-feishu-hook.exe").is_file());
    let manifest: Value =
        serde_json::from_str(&fs::read_to_string(installed_dir.join("plugin.json")).unwrap())
            .unwrap();
    assert_eq!(manifest["name"], "feishu-remote-sync");

    let hooks: Value =
        serde_json::from_str(&fs::read_to_string(installed_dir.join("hooks.json")).unwrap())
            .unwrap();
    assert_eq!(
        hooks["feishu-remote-sync"]["Stop"][0]["command"],
        "agy-feishu-hook.exe"
    );
}

#[test]
fn tauri_context_uses_embedded_custom_protocol_not_dev_server() {
    let ctx: tauri::Context<tauri::Wry> = tauri::generate_context!();
    assert!(
        !tauri::is_dev(),
        "tauri::is_dev() must be false when custom-protocol feature is enabled"
    );
    let win_url = format!("{:?}", ctx.config().app.windows[0].url);
    assert!(
        !win_url.contains("127.0.0.1:1420"),
        "main window url must not point to dev server, got: {}",
        win_url
    );
    let index_bytes = ctx
        .assets()
        .get(&"/index.html".into())
        .expect("dist/index.html must be embedded inside binary via tauri/custom-protocol");
    let html = String::from_utf8_lossy(index_bytes.as_ref());
    assert!(
        html.contains("/assets/index-"),
        "embedded index.html must contain compiled Vite bundle, got: {}",
        html
    );
}
