use std::fs;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use feishu_sync_core::agy_api::{ConversationLauncher, ConversationMeta, LaunchConversationRequest, LsEndpoint};
use feishu_sync_core::cards::{
    build_ask_question_card, build_resolved_card, build_stop_card, build_welcome_card,
};
use feishu_sync_core::config::WorkMode;
use feishu_sync_core::coordinator::{BridgeCoordinator, CardActionEvent, Notifier};
use feishu_sync_core::feishu_proto::{
    build_event_ack_frame, build_ping_frame, clean_feishu_text_content, decode_frame, encode_frame,
    extract_feishu_image_key, extract_feishu_message_text, extract_feishu_post_images, Frame,
    FrameCombiner, Header, FRAME_METHOD_CONTROL, FRAME_METHOD_DATA,
};
use feishu_sync_core::hook_client::{enrich_hook_payload_with_env, run_hook_over_tcp};
use feishu_sync_core::http_server::spawn_local_http_server;
use feishu_sync_core::transcript::{extract_turn_context, strip_user_request_tags};
use serde_json::{json, Value};
use tempfile::tempdir;

#[derive(Default)]
struct MockNotifier {
    cards: Mutex<Vec<(String, Value)>>,
    texts: Mutex<Vec<(String, String)>>,
    fail_cards: Mutex<bool>,
    fake_image: Mutex<Option<(Vec<u8>, String)>>,
}

#[async_trait::async_trait]
impl Notifier for MockNotifier {
    async fn send_card(&self, chat_id: &str, card: &Value) -> Result<String, String> {
        if *self.fail_cards.lock().unwrap() {
            return Err("simulated feishu card size error".to_string());
        }
        let mut guard = self.cards.lock().unwrap();
        guard.push((chat_id.to_string(), card.clone()));
        Ok(format!("om_card_{}", guard.len()))
    }

    async fn send_text(&self, chat_id: &str, text: &str) -> Result<String, String> {
        let mut guard = self.texts.lock().unwrap();
        guard.push((chat_id.to_string(), text.to_string()));
        Ok(format!("om_txt_{}", guard.len()))
    }

    async fn download_image(
        &self,
        _message_id: &str,
        _image_key: &str,
    ) -> Result<(Vec<u8>, String), String> {
        if let Some(img) = self.fake_image.lock().unwrap().clone() {
            return Ok(img);
        }
        Ok((b"\x89PNG\r\n\x1a\nFAKEPNG".to_vec(), "png".to_string()))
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
    assert_eq!(
        hooks["feishu-remote-sync"]["SessionStart"][0]["command"],
        "agy-feishu-hook.exe"
    );
    assert_eq!(
        hooks["feishu-remote-sync"]["PreInvocation"][0]["command"],
        "agy-feishu-hook.exe"
    );
}

#[derive(Default)]
struct MockLauncher {
    metas: Mutex<std::collections::HashMap<String, ConversationMeta>>,
    launched: Mutex<Vec<(LsEndpoint, LaunchConversationRequest)>>,
}

#[async_trait::async_trait]
impl ConversationLauncher for MockLauncher {
    async fn get_conversation(
        &self,
        _ls: &LsEndpoint,
        conversation_id: &str,
    ) -> Result<ConversationMeta, String> {
        let guard = self.metas.lock().unwrap();
        Ok(guard.get(conversation_id).cloned().unwrap_or_default())
    }

    async fn create_conversation(
        &self,
        ls: &LsEndpoint,
        req: LaunchConversationRequest,
    ) -> Result<String, String> {
        let mut guard = self.launched.lock().unwrap();
        guard.push((ls.clone(), req));
        Ok(format!("conv_new_{}", guard.len()))
    }
}

#[test]
fn stop_cards_include_v2_form_input_in_both_remote_and_notify_only_modes() {
    for waiting in [true, false] {
        let card = build_stop_card(
            "req_abc123",
            "rust_wvp",
            "完成阶段一",
            "阶段一全部测试通过",
            &["plan.md".to_string()],
            waiting,
        );
        assert_eq!(card["schema"], "2.0");
        let elements = card["body"]["elements"].as_array().unwrap();
        let form = elements
            .iter()
            .find(|el| el["tag"] == "form")
            .expect("stop card must contain a top-level form container");
        let form_els = form["elements"].as_array().unwrap();
        let input = form_els
            .iter()
            .find(|el| el["tag"] == "input" && el["name"] == "next_plan")
            .expect("form must include next_plan input");
        assert_eq!(input["input_type"], "multiline_text");
        let submit_btn = form_els
            .iter()
            .find(|el| el["tag"] == "button" && el["form_action_type"] == "submit")
            .expect("form must include form_action_type=submit button");
        assert_eq!(submit_btn["name"], "submit_plan_req_abc123");
        assert!(
            submit_btn.get("behaviors").is_none(),
            "form submit button in Card JSON 2.0 must not set conflicting behaviors"
        );
    }

    let ask_card = build_ask_question_card(
        "req_q1",
        "demo",
        &[json!({"question": "选方案？", "options": ["方案A", "方案B"]})],
    );
    let ask_form = ask_card["body"]["elements"]
        .as_array()
        .unwrap()
        .iter()
        .find(|el| el["tag"] == "form")
        .expect("ask_question card should contain custom answer form");
    assert!(ask_form["elements"]
        .as_array()
        .unwrap()
        .iter()
        .any(|el| el["tag"] == "input" && el["name"] == "custom_answer"));

    let welcome = build_welcome_card(
        WorkMode::Remote,
        false,
        "无",
        &[],
        &["rust_wvp".to_string(), "yz_easy_iot".to_string()],
    );
    let welcome_form = welcome["body"]["elements"]
        .as_array()
        .unwrap()
        .iter()
        .find(|el| el["tag"] == "form")
        .expect("welcome card must have quick plan form");
    assert!(welcome_form["elements"]
        .as_array()
        .unwrap()
        .iter()
        .any(|el| el["tag"] == "select_static" && el["name"] == "target_workspace"));
}

#[test]
fn feishu_message_extractor_handles_text_and_post_rich_text() {
    assert_eq!(
        extract_feishu_message_text("text", "{\"text\":\"@_user_1 继续执行阶段二\"}"),
        Some("继续执行阶段二".to_string())
    );

    let post_zh = json!({
        "zh_cn": {
            "title": "下阶段计划",
            "content": [
                [
                    {"tag": "text", "text": "1. 优化卡片输入框"},
                    {"tag": "a", "text": "参考文档", "href": "https://example.com"}
                ],
                [
                    {"tag": "at", "user_id": "ou_bot", "user_name": "bot"},
                    {"tag": "text", "text": "2. 跑通所有单元测试"}
                ]
            ]
        }
    })
    .to_string();
    let extracted = extract_feishu_message_text("post", &post_zh).unwrap();
    assert!(extracted.contains("下阶段计划"));
    assert!(extracted.contains("1. 优化卡片输入框"));
    assert!(extracted.contains("2. 跑通所有单元测试"));

    let post_flat = json!({
        "title": "",
        "content": [[{"tag": "text", "text": "直接继续执行"}]]
    })
    .to_string();
    assert_eq!(
        extract_feishu_message_text("post", &post_flat),
        Some("直接继续执行".to_string())
    );
    assert_eq!(extract_feishu_message_text("image", "{}"), None);
}

#[test]
fn hook_payload_enrichment_injects_documented_antigravity_env() {
    let raw = json!({"hookEventName": "Stop", "conversationId": "conv_1"}).to_string();
    let enriched = enrich_hook_payload_with_env(&raw, |key| match key {
        "ANTIGRAVITY_LS_ADDRESS" => Some("localhost:62387".to_string()),
        "ANTIGRAVITY_CSRF_TOKEN" => Some("tok_123".to_string()),
        "ANTIGRAVITY_PROJECT_ID" => Some("proj_abc".to_string()),
        "ANTIGRAVITY_CONVERSATION_ID" => Some("conv_1".to_string()),
        "ANTIGRAVITY_ROOT_CONVERSATION_ID" => Some("conv_1".to_string()),
        _ => None,
    });
    let parsed: Value = serde_json::from_str(&enriched).unwrap();
    assert_eq!(parsed["hookEventName"], "Stop");
    assert_eq!(parsed["_agyEnv"]["lsAddress"], "localhost:62387");
    assert_eq!(parsed["_agyEnv"]["csrfToken"], "tok_123");
    assert_eq!(parsed["_agyEnv"]["projectId"], "proj_abc");
    assert_eq!(parsed["_agyEnv"]["rootConversationId"], "conv_1");
}

#[tokio::test]
async fn multi_workspace_pending_slots_do_not_overwrite_and_route_by_form_and_quote() {
    let dir = tempdir().unwrap();
    let notifier = Arc::new(MockNotifier::default());
    let coord = Arc::new(BridgeCoordinator::new(
        dir.path().join("config.json"),
        notifier.clone(),
    ));
    coord
        .handle_feishu_text("ou_owner", "oc_owner", "你好", "m_bind")
        .await;

    let c1 = coord.clone();
    let h1 = tokio::spawn(async move {
        c1.handle_hook_event(json!({
            "hookEventName": "Stop",
            "conversationId": "conv_a",
            "workspacePaths": ["c:/work/rust_wvp"],
            "terminationReason": "NO_TOOL_CALL",
            "fullyIdle": true,
            "lastUserInput": "实现模块 A"
        }))
        .await
    });

    for _ in 0..50 {
        if coord.snapshot().pending_list.len() == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let c2 = coord.clone();
    let h2 = tokio::spawn(async move {
        c2.handle_hook_event(json!({
            "hookEventName": "Stop",
            "conversationId": "conv_b",
            "workspacePaths": ["c:/work/yz_easy_iot"],
            "terminationReason": "NO_TOOL_CALL",
            "fullyIdle": true,
            "lastUserInput": "实现模块 B"
        }))
        .await
    });

    for _ in 0..50 {
        if coord.snapshot().pending_list.len() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let snap = coord.snapshot();
    assert_eq!(snap.pending_list.len(), 2, "second workspace must NOT kill first workspace pending slot");
    let slot_a = snap
        .pending_list
        .iter()
        .find(|p| p.workspace_name == "rust_wvp")
        .unwrap()
        .clone();
    let slot_b = snap
        .pending_list
        .iter()
        .find(|p| p.workspace_name == "yz_easy_iot")
        .unwrap()
        .clone();

    // Submit form directly on Workspace A's card
    let toast = coord.handle_card_event(CardActionEvent {
        event_id: "ev_ws_a_1".to_string(),
        open_id: "ou_owner".to_string(),
        chat_id: "oc_owner".to_string(),
        open_message_id: String::new(),
        action_name: format!("submit_plan_{}", slot_a.request_id),
        action_value: json!({}),
        form_value: json!({"next_plan": "继续实现 rust_wvp 阶段二"}),
        input_value: String::new(),
    });
    assert_eq!(toast["toast"]["type"], "success");
    assert_eq!(toast["card"]["type"], "raw");
    assert_eq!(toast["card"]["data"]["schema"], "2.0");

    let res_a = tokio::time::timeout(Duration::from_secs(3), h1)
        .await
        .expect("rust_wvp hook must resolve immediately via sticky @workspace")
        .unwrap();
    assert_eq!(res_a["decision"], "continue");
    assert!(res_a["reason"]
        .as_str()
        .unwrap()
        .contains("继续实现 rust_wvp 阶段二"));

    // Workspace B must STILL be pending!
    assert_eq!(coord.snapshot().pending_list.len(), 1);
    assert_eq!(coord.snapshot().pending_list[0].request_id, slot_b.request_id);

    // Quote/reply to Workspace B's card message id (om_card_3: welcome=1, card_a=2, card_b=3)
    coord
        .handle_feishu_text_with_reply(
            "ou_owner",
            "oc_owner",
            "请开始修复 yz_easy_iot 表单校验",
            "m_quote_b",
            Some("om_card_3"),
        )
        .await;

    let res_b = h2.await.unwrap();
    assert_eq!(res_b["decision"], "continue");
    assert!(res_b["reason"]
        .as_str()
        .unwrap()
        .contains("请开始修复 yz_easy_iot 表单校验"));
    assert!(coord.snapshot().pending_list.is_empty());
}

#[tokio::test]
async fn subagent_stop_hook_returns_immediately_without_blocking_parent() {
    let dir = tempdir().unwrap();
    let notifier = Arc::new(MockNotifier::default());
    let launcher = Arc::new(MockLauncher::default());
    launcher.metas.lock().unwrap().insert(
        "conv_sub_2".to_string(),
        ConversationMeta {
            project_id: Some("proj_1".to_string()),
            environment_id: None,
            parent_conversation_id: Some("conv_parent".to_string()),
            run_state: "RUN_STATE_RUNNING".to_string(),
            ..Default::default()
        },
    );
    let coord = Arc::new(BridgeCoordinator::with_launcher(
        dir.path().join("config.json"),
        notifier.clone(),
        launcher.clone(),
    ));
    coord
        .handle_feishu_text("ou_owner", "oc_owner", "你好", "m_bind")
        .await;
    let initial_cards = notifier.cards.lock().unwrap().len();

    // Case 1: detected via _agyEnv.rootConversationId != conversationId
    let out1 = coord
        .handle_hook_event(json!({
            "hookEventName": "Stop",
            "conversationId": "conv_sub_1",
            "workspacePaths": ["c:/work/yz_easy_iot"],
            "terminationReason": "NO_TOOL_CALL",
            "fullyIdle": true,
            "_agyEnv": {
                "conversationId": "conv_sub_1",
                "rootConversationId": "conv_parent"
            }
        }))
        .await;
    assert_eq!(out1, json!({}));

    // Case 2: detected via GetConversation parentConversationId
    let out2 = coord
        .handle_hook_event(json!({
            "hookEventName": "Stop",
            "conversationId": "conv_sub_2",
            "workspacePaths": ["c:/work/yz_easy_iot"],
            "terminationReason": "NO_TOOL_CALL",
            "fullyIdle": true,
            "_agyEnv": {
                "lsAddress": "localhost:62387",
                "csrfToken": "tok_xyz"
            }
        }))
        .await;
    assert_eq!(out2, json!({}));

    assert!(coord.snapshot().pending_list.is_empty());
    assert_eq!(notifier.cards.lock().unwrap().len(), initial_cards);
}

#[tokio::test]
async fn completed_task_form_and_idle_chat_launch_new_conversation_while_running_queues() {
    let dir = tempdir().unwrap();
    let notifier = Arc::new(MockNotifier::default());
    let launcher = Arc::new(MockLauncher::default());
    launcher.metas.lock().unwrap().insert(
        "conv_done".to_string(),
        ConversationMeta {
            project_id: Some("proj_rust_wvp".to_string()),
            environment_id: Some("env_default".to_string()),
            parent_conversation_id: None,
            run_state: "RUN_STATE_IDLE".to_string(),
            ..Default::default()
        },
    );

    let coord = Arc::new(BridgeCoordinator::with_launcher(
        dir.path().join("config.json"),
        notifier.clone(),
        launcher.clone(),
    ));
    coord
        .handle_feishu_text("ou_owner", "oc_owner", "你好", "m_bind")
        .await;
    coord.set_mode(WorkMode::NotifyOnly);

    // Stop hook in NotifyOnly mode finishes immediately (no pending slot)
    let out = coord
        .handle_hook_event(json!({
            "hookEventName": "Stop",
            "conversationId": "conv_done",
            "workspacePaths": ["c:/work/rust_wvp"],
            "terminationReason": "NO_TOOL_CALL",
            "fullyIdle": true,
            "modelName": "pro",
            "lastUserInput": "完成 T10 节点调度",
            "_agyEnv": {
                "lsAddress": "localhost:62387",
                "csrfToken": "tok_live",
                "projectId": "proj_rust_wvp",
                "conversationId": "conv_done",
                "rootConversationId": "conv_done"
            }
        }))
        .await;
    assert_eq!(out, json!({}));
    assert!(coord.snapshot().pending_list.is_empty());

    // 1. User submits next-phase plan directly on the completed NotifyOnly card (om_card_2)
    let toast = coord.handle_card_event(CardActionEvent {
        event_id: "ev_done_1".to_string(),
        open_id: "ou_owner".to_string(),
        chat_id: "oc_owner".to_string(),
        open_message_id: "om_card_2".to_string(),
        action_name: "submit_plan_any".to_string(),
        action_value: json!({}),
        form_value: json!({"next_plan": "开始实施 T11 监控告警模块"}),
        input_value: String::new(),
    });
    assert_eq!(toast["toast"]["type"], "success");

    for _ in 0..50 {
        if !launcher.launched.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    {
        let launched = launcher.launched.lock().unwrap();
        assert_eq!(launched.len(), 1);
        assert_eq!(launched[0].0.address, "localhost:62387");
        assert_eq!(launched[0].1.project_id.as_deref(), Some("proj_rust_wvp"));
        assert!(launched[0].1.prompt_text.contains("开始实施 T11 监控告警模块"));
    }

    // 2. User types directly in chat while latest conversation is IDLE -> launches new conversation
    coord
        .handle_feishu_text("ou_owner", "oc_owner", "顺便补一份接口文档", "m_idle_txt")
        .await;
    assert_eq!(launcher.launched.lock().unwrap().len(), 2);

    // 3. If latest conversation (conv_new_2) is RUNNING -> queues instead of spawning duplicate conversation
    launcher.metas.lock().unwrap().insert(
        "conv_new_2".to_string(),
        ConversationMeta {
            project_id: Some("proj_rust_wvp".to_string()),
            environment_id: None,
            parent_conversation_id: None,
            run_state: "RUN_STATE_RUNNING".to_string(),
            ..Default::default()
        },
    );
    coord
        .handle_feishu_text("ou_owner", "oc_owner", "等跑完后再运行 clippy", "m_running_txt")
        .await;
    assert_eq!(launcher.launched.lock().unwrap().len(), 2);
    assert_eq!(
        coord.dashboard_state(true, "".into(), "".into()).queued_instruction.as_deref(),
        Some("等跑完后再运行 clippy")
    );
}

#[tokio::test]
async fn http_conversation_launcher_sends_connect_protocol_headers_and_ls_context_api_works() {
    use axum::http::HeaderMap;
    use axum::routing::post;
    use axum::{Json, Router};
    use feishu_sync_core::agy_api::HttpConversationLauncher;
    use tokio::net::TcpListener;

    let captured = Arc::new(Mutex::new(Vec::<(String, String, Value)>::new()));
    let cap_get = captured.clone();
    let cap_create = captured.clone();

    let mock_ls = Router::new()
        .route(
            "/product.v1.ConversationService/GetConversation",
            post(move |headers: HeaderMap, Json(body): Json<Value>| {
                let cap = cap_get.clone();
                async move {
                    let csrf = headers
                        .get("x-antigravity-csrf-token")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    let proto = headers
                        .get("connect-protocol-version")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    cap.lock()
                        .unwrap()
                        .push((format!("get:{}:{}", proto, csrf), body.to_string(), body));
                    Json(json!({
                        "id": "conv_live_1",
                        "metadata": {
                            "projectId": "proj_live_1",
                            "environmentId": "env_live_1"
                        },
                        "state": { "runState": "RUN_STATE_IDLE" }
                    }))
                }
            }),
        )
        .route(
            "/product.v1.ConversationService/CreateConversation",
            post(move |headers: HeaderMap, Json(body): Json<Value>| {
                let cap = cap_create.clone();
                async move {
                    let csrf = headers
                        .get("x-antigravity-csrf-token")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    let proto = headers
                        .get("connect-protocol-version")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    cap.lock()
                        .unwrap()
                        .push((format!("create:{}:{}", proto, csrf), body.to_string(), body));
                    Json(json!({ "conversation": { "id": "conv_created_99" } }))
                }
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ls_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, mock_ls).await;
    });

    let launcher = HttpConversationLauncher::new();
    let ep = LsEndpoint {
        address: ls_addr.to_string(),
        csrf_token: "csrf_secret_99".to_string(),
    };

    let meta = launcher.get_conversation(&ep, "conv_live_1").await.unwrap();
    assert_eq!(meta.project_id.as_deref(), Some("proj_live_1"));
    assert_eq!(meta.environment_id.as_deref(), Some("env_live_1"));
    assert_eq!(meta.run_state, "RUN_STATE_IDLE");

    let new_id = launcher
        .create_conversation(
            &ep,
            LaunchConversationRequest {
                project_id: Some("proj_live_1".to_string()),
                environment_id: Some("env_live_1".to_string()),
                title: Some("测试续接".to_string()),
                model: Some("auto".to_string()),
                prompt_text: "继续执行第三阶段".to_string(),
            },
        )
        .await
        .unwrap();
    assert_eq!(new_id, "conv_created_99");

    let log = captured.lock().unwrap();
    assert_eq!(log.len(), 2);
    assert_eq!(log[0].0, "get:1:csrf_secret_99");
    assert_eq!(log[1].0, "create:1:csrf_secret_99");
    assert_eq!(log[1].2["projectId"], "proj_live_1");
    assert_eq!(log[1].2["environmentId"], "env_live_1");
    assert!(log[1].2.get("model").is_none(), "auto model should be omitted");
    assert_eq!(log[1].2["prompt"][0]["text"], "继续执行第三阶段");

    // Also verify POST /api/ls_context updates dashboard ls_connected
    let dir = tempdir().unwrap();
    let notifier = Arc::new(MockNotifier::default());
    let coord = Arc::new(BridgeCoordinator::new(
        dir.path().join("config.json"),
        notifier,
    ));
    let (bridge_addr, shutdown_tx) = spawn_local_http_server("127.0.0.1:0", coord.clone(), None)
        .await
        .unwrap();
    assert!(!coord.dashboard_state(true, "".into(), "".into()).ls_connected);

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("http://{}/api/ls_context", bridge_addr))
        .json(&json!({
            "ls_address": ls_addr.to_string(),
            "csrf_token": "csrf_secret_99",
            "project_id": "proj_live_1",
            "workspace_name": "phone_windows_sync"
        }))
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success());
    assert!(coord.dashboard_state(true, "".into(), "".into()).ls_connected);

    let _ = shutdown_tx.send(());
}

#[tokio::test]
async fn security_cors_restricts_untrusted_origins_and_dashboard_masks_secret() {
    let dir = tempdir().unwrap();
    let notifier = Arc::new(MockNotifier::default());
    let coord = Arc::new(BridgeCoordinator::new(
        dir.path().join("config.json"),
        notifier,
    ));

    let mut cfg = coord.get_config();
    cfg.feishu_app_id = "cli_test_id".to_string();
    cfg.feishu_app_secret = "super_secret_xyz".to_string();
    coord.update_config(cfg).unwrap();

    let (addr, shutdown_tx) = spawn_local_http_server("127.0.0.1:0", coord.clone(), None)
        .await
        .unwrap();
    let client = reqwest::Client::new();

    // 1. Dashboard API must NOT expose raw secret
    let dash_resp = client
        .get(format!("http://{}/api/dashboard", addr))
        .header("Origin", "http://tauri.localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(
        dash_resp
            .headers()
            .get("access-control-allow-origin")
            .and_then(|v| v.to_str().ok()),
        Some("http://tauri.localhost")
    );
    let dash_json: Value = dash_resp.json().await.unwrap();
    assert_eq!(dash_json["has_feishu_app_secret"], true);
    assert_eq!(dash_json["config"]["feishu_app_secret"], "");

    // 2. Untrusted external origin must NOT receive CORS allow header
    let evil_resp = client
        .get(format!("http://{}/api/dashboard", addr))
        .header("Origin", "https://evil.example.com")
        .send()
        .await
        .unwrap();
    assert!(evil_resp.headers().get("access-control-allow-origin").is_none());

    // 3. Updating config with empty secret preserves existing secret
    let mut next_cfg = coord.get_config();
    next_cfg.feishu_app_secret = String::new();
    next_cfg.wait_timeout_sec = 2400;
    coord.update_config(next_cfg).unwrap();
    assert_eq!(coord.get_config().feishu_app_secret, "super_secret_xyz");
    assert_eq!(coord.get_config().wait_timeout_sec, 2400);

    let _ = shutdown_tx.send(());
}

#[tokio::test]
async fn card_callback_event_id_dedup_prevents_duplicate_launches() {
    let dir = tempdir().unwrap();
    let notifier = Arc::new(MockNotifier::default());
    let launcher = Arc::new(MockLauncher::default());
    let coord = Arc::new(BridgeCoordinator::with_launcher(
        dir.path().join("config.json"),
        notifier,
        launcher.clone(),
    ));
    coord
        .handle_feishu_text("ou_owner", "oc_owner", "你好", "m_bind")
        .await;
    coord.set_mode(WorkMode::NotifyOnly);
    coord
        .handle_hook_event(json!({
            "hookEventName": "Stop",
            "conversationId": "conv_1",
            "workspacePaths": ["c:/work/rust_wvp"],
            "terminationReason": "NO_TOOL_CALL",
            "fullyIdle": true,
            "_agyEnv": {
                "lsAddress": "localhost:62387",
                "csrfToken": "tok_1",
                "projectId": "proj_1"
            }
        }))
        .await;

    let ev = CardActionEvent {
        event_id: "ev_retry_same_001".to_string(),
        open_id: "ou_owner".to_string(),
        chat_id: "oc_owner".to_string(),
        open_message_id: "om_card_2".to_string(),
        action_name: "submit_plan_any".to_string(),
        action_value: json!({}),
        form_value: json!({"next_plan": "开始阶段二开发"}),
        input_value: String::new(),
    };

    let r1 = coord.handle_card_event(ev.clone());
    assert_eq!(r1["toast"]["type"], "success");
    assert_eq!(r1["card"]["type"], "raw");

    let r2 = coord.handle_card_event(ev);
    assert_eq!(r2["toast"]["type"], "info");
    assert!(r2.get("card").is_none());

    for _ in 0..50 {
        if !launcher.launched.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert_eq!(
        launcher.launched.lock().unwrap().len(),
        1,
        "duplicate event_id must NOT trigger second CreateConversation"
    );
}

#[tokio::test]
async fn workspace_scoped_queue_and_multi_pending_ambiguity_guard() {
    let dir = tempdir().unwrap();
    let notifier = Arc::new(MockNotifier::default());
    let coord = Arc::new(BridgeCoordinator::new(
        dir.path().join("config.json"),
        notifier.clone(),
    ));
    coord
        .handle_feishu_text("ou_owner", "oc_owner", "你好", "m_bind")
        .await;

    // 1. Queue instruction specifically for yz_easy_iot
    coord
        .handle_feishu_text(
            "ou_owner",
            "oc_owner",
            "/queue yz_easy_iot 完成后执行打包",
            "m_q1",
        )
        .await;

    // rust_wvp finishes -> must NOT steal yz_easy_iot's queued instruction!
    let c1 = coord.clone();
    let h_rust = tokio::spawn(async move {
        c1.handle_hook_event(json!({
            "hookEventName": "Stop",
            "conversationId": "conv_rust",
            "workspacePaths": ["c:/work/rust_wvp"],
            "terminationReason": "NO_TOOL_CALL",
            "fullyIdle": true
        }))
        .await
    });
    for _ in 0..50 {
        if coord.snapshot().pending_list.len() == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(coord.snapshot().pending_list[0].workspace_name, "rust_wvp");

    // yz_easy_iot finishes -> DOES consume its own queued instruction!
    let out_iot = coord
        .handle_hook_event(json!({
            "hookEventName": "Stop",
            "conversationId": "conv_iot",
            "workspacePaths": ["c:/work/yz_easy_iot"],
            "terminationReason": "NO_TOOL_CALL",
            "fullyIdle": true
        }))
        .await;
    assert_eq!(out_iot["decision"], "continue");
    assert!(out_iot["reason"].as_str().unwrap().contains("完成后执行打包"));

    // 2. Now make jiapu-app pending too (2 pending workspaces: rust_wvp + jiapu-app)
    let c2 = coord.clone();
    let h_jiapu = tokio::spawn(async move {
        c2.handle_hook_event(json!({
            "hookEventName": "Stop",
            "conversationId": "conv_jiapu",
            "workspacePaths": ["c:/work/jiapu-app"],
            "terminationReason": "NO_TOOL_CALL",
            "fullyIdle": true
        }))
        .await
    });
    for _ in 0..50 {
        if coord.snapshot().pending_list.len() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Untargeted chat text must NOT guess when 2 workspaces are pending!
    coord
        .handle_feishu_text("ou_owner", "oc_owner", "继续下一步", "m_ambig")
        .await;
    assert_eq!(coord.snapshot().pending_list.len(), 2);

    // Explicit `@rust_wvp` routing resolves ONLY rust_wvp
    coord
        .handle_feishu_text("ou_owner", "oc_owner", "@rust_wvp 跑集成测试", "m_target_rust")
        .await;
    let res_rust = h_rust.await.unwrap();
    assert_eq!(res_rust["decision"], "continue");
    assert!(res_rust["reason"].as_str().unwrap().contains("跑集成测试"));
    assert_eq!(coord.snapshot().pending_list.len(), 1);
    assert_eq!(coord.snapshot().pending_list[0].workspace_name, "jiapu-app");

    // Release remaining jiapu-app cleanly
    coord.release_pending();
    let _ = h_jiapu.await;
}

#[tokio::test]
async fn sessions_persist_across_restart_and_apply_configured_continuation_model() {
    let dir = tempdir().unwrap();
    let store_path = dir.path().join("config.json");

    {
        let notifier = Arc::new(MockNotifier::default());
        let coord1 = Arc::new(BridgeCoordinator::new(store_path.clone(), notifier));
        let mut cfg = coord1.get_config();
        cfg.continuation_model = "pro".to_string();
        coord1.update_config(cfg).unwrap();
        coord1
            .handle_feishu_text("ou_owner", "oc_owner", "你好", "m_bind")
            .await;
        coord1.set_mode(WorkMode::NotifyOnly);
        coord1
            .handle_hook_event(json!({
                "hookEventName": "Stop",
                "conversationId": "conv_persist_1",
                "workspacePaths": ["c:/work/jiapu-app"],
                "terminationReason": "NO_TOOL_CALL",
                "fullyIdle": true,
                "modelName": "auto",
                "lastUserInput": "实现农历选择",
                "_agyEnv": {
                    "projectId": "proj_jiapu"
                }
            }))
            .await;
    }

    // Restart coordinator from disk!
    let notifier2 = Arc::new(MockNotifier::default());
    let launcher2 = Arc::new(MockLauncher::default());
    let coord2 = Arc::new(BridgeCoordinator::with_launcher(
        store_path,
        notifier2,
        launcher2.clone(),
    ));
    coord2.register_ls_context(
        LsEndpoint {
            address: "localhost:62387".to_string(),
            csrf_token: "tok_restarted".to_string(),
        },
        None,
        None,
        None,
        None,
    );

    // Submit historical card om_card_2 after restart!
    let resp = coord2.handle_card_event(CardActionEvent {
        event_id: "ev_after_restart_1".to_string(),
        open_id: "ou_owner".to_string(),
        chat_id: "oc_owner".to_string(),
        open_message_id: "om_card_2".to_string(),
        action_name: "submit_plan_old".to_string(),
        action_value: json!({}),
        form_value: json!({"next_plan": "补全族谱导出 PDF"}),
        input_value: String::new(),
    });
    assert_eq!(resp["toast"]["type"], "success");

    for _ in 0..50 {
        if !launcher2.launched.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let launched = launcher2.launched.lock().unwrap();
    assert_eq!(launched.len(), 1);
    assert_eq!(launched[0].1.project_id.as_deref(), Some("proj_jiapu"));
    assert_eq!(launched[0].1.model.as_deref(), Some("pro"));
    assert!(launched[0].1.prompt_text.contains("jiapu-app"));
    assert!(launched[0].1.prompt_text.contains("补全族谱导出 PDF"));
}

#[test]
fn transcript_artifacts_load_content_lazily_on_demand() {
    let dir = tempdir().unwrap();
    let brain = dir.path().join("brain_lazy");
    fs::create_dir_all(&brain).unwrap();
    fs::write(brain.join("spec.md"), "# 延迟读取测试\n详细内容").unwrap();

    let ctx = extract_turn_context("", brain.to_str().unwrap(), "");
    assert_eq!(ctx.artifacts.len(), 1);
    assert_eq!(ctx.artifacts[0].name, "spec.md");
    assert!(
        ctx.artifacts[0].content.is_empty(),
        "artifact markdown body should be lazy-loaded on demand"
    );
    assert!(ctx.artifacts[0].load_content().contains("延迟读取测试"));
}

#[test]
fn resolved_card_preserves_original_ai_summary_and_full_button() {
    let card = build_resolved_card(
        "✅ 已提交下阶段计划",
        "green",
        "rust_wvp",
        "已回传原会话继续执行",
        "按方案 B 实现并跑测试",
        Some("完成后推送新卡片"),
        Some("AI 原方案 B 摘要：重构连接池与状态机"),
        Some("req_keep_1"),
    );
    assert_eq!(card["schema"], "2.0");
    let elems = card["body"]["elements"].as_array().unwrap();
    let panel = elems
        .iter()
        .find(|e| e["tag"] == "collapsible_panel")
        .expect("resolved card must preserve original AI summary in collapsible_panel");
    assert_eq!(panel["expanded"], false);
    assert!(panel.to_string().contains("AI 原方案 B 摘要：重构连接池与状态机"));
    let full_btn = elems
        .iter()
        .find(|e| e["tag"] == "button" && e.to_string().contains("\"send_full\""))
        .expect("resolved card must retain send_full button when request_id is present");
    assert!(full_btn.to_string().contains("req_keep_1"));
}

#[tokio::test]
async fn newly_launched_conversation_is_tracked_immediately_so_followup_queues() {
    let dir = tempdir().unwrap();
    let notifier = Arc::new(MockNotifier::default());
    let launcher = Arc::new(MockLauncher::default());
    launcher.metas.lock().unwrap().insert(
        "conv_old".to_string(),
        ConversationMeta {
            project_id: Some("proj_wvp".to_string()),
            environment_id: None,
            parent_conversation_id: None,
            run_state: "RUN_STATE_IDLE".to_string(),
            summary: "旧任务已结束".to_string(),
            update_time: "2026-12-26T07:00:00Z".to_string(),
        },
    );
    launcher.metas.lock().unwrap().insert(
        "conv_new_1".to_string(),
        ConversationMeta {
            project_id: Some("proj_wvp".to_string()),
            environment_id: None,
            parent_conversation_id: None,
            run_state: "RUN_STATE_RUNNING".to_string(),
            summary: "正在执行下阶段".to_string(),
            update_time: "2026-12-26T07:05:00Z".to_string(),
        },
    );

    let coord = Arc::new(BridgeCoordinator::with_launcher(
        dir.path().join("config.json"),
        notifier,
        launcher.clone(),
    ));
    coord
        .handle_feishu_text("ou_owner", "oc_owner", "你好", "m_bind")
        .await;
    coord.set_mode(WorkMode::NotifyOnly);
    coord
        .handle_hook_event(json!({
            "hookEventName": "Stop",
            "conversationId": "conv_old",
            "workspacePaths": ["c:/work/rust_wvp"],
            "terminationReason": "NO_TOOL_CALL",
            "fullyIdle": true,
            "_agyEnv": {
                "lsAddress": "localhost:62387",
                "csrfToken": "tok_1",
                "projectId": "proj_wvp"
            }
        }))
        .await;

    // Submit form -> spawns conv_new_1
    coord.handle_card_event(CardActionEvent {
        event_id: "ev_launch_race_1".to_string(),
        open_id: "ou_owner".to_string(),
        chat_id: "oc_owner".to_string(),
        open_message_id: "om_card_2".to_string(),
        action_name: "submit_plan_any".to_string(),
        action_value: json!({}),
        form_value: json!({"next_plan": "开始阶段二"}),
        input_value: String::new(),
    });
    for _ in 0..50 {
        if !launcher.launched.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(launcher.launched.lock().unwrap().len(), 1);

    // Immediately send follow-up text BEFORE any hook from conv_new_1 fires!
    coord
        .handle_feishu_text("ou_owner", "oc_owner", "顺便把日志级别调成 debug", "m_followup")
        .await;

    assert_eq!(
        launcher.launched.lock().unwrap().len(),
        1,
        "follow-up message while new conversation is RUNNING must queue, not launch a duplicate"
    );
    let dash = coord.dashboard_state(true, "".into(), "".into());
    assert_eq!(dash.queued_list.len(), 1);
    assert_eq!(dash.queued_list[0].workspace_name, "rust_wvp");
    assert_eq!(dash.queued_list[0].instruction, "顺便把日志级别调成 debug");
}

#[tokio::test]
async fn feishu_screenshot_downloads_local_file_and_unsupported_replies_politely() {
    assert_eq!(
        extract_feishu_image_key("{\"image_key\":\"img_v3_abc\"}"),
        Some("img_v3_abc".to_string())
    );
    let post_with_img = json!({
        "zh_cn": {
            "content": [
                [{"tag": "text", "text": "看这张报错图"}],
                [{"tag": "img", "image_key": "img_post_1"}]
            ]
        }
    })
    .to_string();
    assert_eq!(
        extract_feishu_post_images(&post_with_img),
        vec!["img_post_1".to_string()]
    );

    let dir = tempdir().unwrap();
    let notifier = Arc::new(MockNotifier::default());
    let coord = Arc::new(BridgeCoordinator::new(
        dir.path().join("config.json"),
        notifier.clone(),
    ));
    coord
        .handle_feishu_text("ou_owner", "oc_owner", "你好", "m_bind")
        .await;

    let c1 = coord.clone();
    let h1 = tokio::spawn(async move {
        c1.handle_hook_event(json!({
            "hookEventName": "Stop",
            "conversationId": "conv_img",
            "workspacePaths": ["c:/work/jiapu-app"],
            "terminationReason": "NO_TOOL_CALL",
            "fullyIdle": true
        }))
        .await
    });
    for _ in 0..50 {
        if coord.snapshot().pending_list.len() == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    coord
        .handle_feishu_image(
            "ou_owner",
            "oc_owner",
            "om_img_1",
            "img_v3_abc",
            Some("这里按钮样式错位了"),
            None,
        )
        .await;

    let res = h1.await.unwrap();
    assert_eq!(res["decision"], "continue");
    let reason = res["reason"].as_str().unwrap();
    assert!(reason.contains("read_file"));
    assert!(reason.contains("这里按钮样式错位了"));
    assert!(reason.contains(".png"));

    // Verify image file actually exists on disk under store_dir/images
    let images_dir = dir.path().join("images");
    let saved_files: Vec<_> = fs::read_dir(&images_dir)
        .unwrap()
        .flatten()
        .collect();
    assert_eq!(saved_files.len(), 1);

    // Unsupported message type gets a polite reply instead of silence
    let texts_before = notifier.texts.lock().unwrap().len();
    coord
        .handle_feishu_unsupported_message("ou_owner", "oc_owner", "om_audio_1", "audio")
        .await;
    let texts = notifier.texts.lock().unwrap();
    assert_eq!(texts.len(), texts_before + 1);
    assert!(texts.last().unwrap().1.contains("暂不支持"));
}

#[tokio::test]
async fn stop_hook_falls_back_to_plain_text_when_send_card_fails() {
    let dir = tempdir().unwrap();
    let notifier = Arc::new(MockNotifier::default());
    let coord = Arc::new(BridgeCoordinator::new(
        dir.path().join("config.json"),
        notifier.clone(),
    ));
    coord
        .handle_feishu_text("ou_owner", "oc_owner", "你好", "m_bind")
        .await;

    *notifier.fail_cards.lock().unwrap() = true;

    let c1 = coord.clone();
    let h1 = tokio::spawn(async move {
        c1.handle_hook_event(json!({
            "hookEventName": "Stop",
            "conversationId": "conv_fallback",
            "workspacePaths": ["c:/work/rust_wvp"],
            "terminationReason": "NO_TOOL_CALL",
            "fullyIdle": true,
            "lastUserInput": "测试卡片降级"
        }))
        .await
    });

    for _ in 0..50 {
        if coord.snapshot().pending_list.len() == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        coord.snapshot().pending_list.len(),
        1,
        "Stop hook must stay pending via plain-text fallback when send_card fails"
    );

    coord
        .handle_feishu_text("ou_owner", "oc_owner", "收到降级通知，继续", "m_fb_reply")
        .await;
    let res = h1.await.unwrap();
    assert_eq!(res["decision"], "continue");
    assert!(res["reason"].as_str().unwrap().contains("收到降级通知，继续"));
}

#[tokio::test]
async fn running_query_and_remote_cancel_terminates_next_invocation_safely() {
    let dir = tempdir().unwrap();
    let notifier = Arc::new(MockNotifier::default());
    let launcher = Arc::new(MockLauncher::default());
    launcher.metas.lock().unwrap().insert(
        "conv_run_1".to_string(),
        ConversationMeta {
            project_id: Some("proj_1".to_string()),
            environment_id: None,
            parent_conversation_id: None,
            run_state: "RUN_STATE_RUNNING".to_string(),
            summary: "正在重构网关模块".to_string(),
            update_time: "2026-12-26T08:00:00Z".to_string(),
        },
    );

    let coord = Arc::new(BridgeCoordinator::with_launcher(
        dir.path().join("config.json"),
        notifier.clone(),
        launcher,
    ));
    coord
        .handle_feishu_text("ou_owner", "oc_owner", "你好", "m_bind")
        .await;
    coord.register_ls_context(
        LsEndpoint {
            address: "localhost:62387".to_string(),
            csrf_token: "tok_run".to_string(),
        },
        Some("proj_1".to_string()),
        Some("rust_wvp".to_string()),
        Some("c:/work/rust_wvp".to_string()),
        Some("conv_run_1".to_string()),
    );

    // 1. /running reports live state & summary
    coord
        .handle_feishu_text("ou_owner", "oc_owner", "/running", "m_running_cmd")
        .await;
    {
        let texts = notifier.texts.lock().unwrap();
        let last = &texts.last().unwrap().1;
        assert!(last.contains("rust_wvp"));
        assert!(last.contains("运行中"));
        assert!(last.contains("正在重构网关模块"));
    }

    // 2. /cancel rust_wvp terminates next PreInvocation of rust_wvp only
    coord
        .handle_feishu_text("ou_owner", "oc_owner", "/cancel rust_wvp", "m_cancel_cmd")
        .await;

    // Unrelated workspace must NOT be terminated
    let other_out = coord
        .handle_hook_event(json!({
            "hookEventName": "PreInvocation",
            "conversationId": "conv_other",
            "workspacePaths": ["c:/work/yz_easy_iot"]
        }))
        .await;
    assert_eq!(other_out, json!({}));

    // Target workspace PreInvocation MUST terminate once
    let cancel_out = coord
        .handle_hook_event(json!({
            "hookEventName": "PreInvocation",
            "conversationId": "conv_run_1",
            "workspacePaths": ["c:/work/rust_wvp"]
        }))
        .await;
    assert_eq!(cancel_out["terminationBehavior"], "terminate");
    assert!(cancel_out["injectSteps"][0]["errorMessage"]["userMessage"]
        .as_str()
        .unwrap()
        .contains("/cancel"));

    // Subsequent PreInvocation is clean (cancel flag consumed)
    let after_out = coord
        .handle_hook_event(json!({
            "hookEventName": "PreInvocation",
            "conversationId": "conv_run_1",
            "workspacePaths": ["c:/work/rust_wvp"]
        }))
        .await;
    assert_eq!(after_out, json!({}));
}

#[tokio::test]
async fn feishu_http_notifier_refreshes_expired_token_and_retries_once() {
    use axum::routing::post;
    use axum::{Json, Router};
    use feishu_sync_core::feishu_api::{FeishuCredentials, FeishuHttpNotifier};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::net::TcpListener;

    let token_calls = Arc::new(AtomicUsize::new(0));
    let send_calls = Arc::new(AtomicUsize::new(0));
    let tc = token_calls.clone();
    let sc = send_calls.clone();

    let mock_feishu = Router::new()
        .route(
            "/open-apis/auth/v3/tenant_access_token/internal",
            post(move || {
                let tc = tc.clone();
                async move {
                    let n = tc.fetch_add(1, Ordering::SeqCst) + 1;
                    Json(json!({
                        "code": 0,
                        "tenant_access_token": format!("t_tok_{}", n),
                        "expire": 7200
                    }))
                }
            }),
        )
        .route(
            "/open-apis/im/v1/messages",
            post(move || {
                let sc = sc.clone();
                async move {
                    let n = sc.fetch_add(1, Ordering::SeqCst) + 1;
                    if n == 1 {
                        Json(json!({
                            "code": 99991663,
                            "msg": "Invalid access token for authorization"
                        }))
                    } else {
                        Json(json!({
                            "code": 0,
                            "data": { "message_id": "om_retried_ok" }
                        }))
                    }
                }
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, mock_feishu).await;
    });

    let notifier = FeishuHttpNotifier::new(FeishuCredentials {
        app_id: "cli_mock".to_string(),
        app_secret: "sec_mock".to_string(),
        domain: format!("http://{}", addr),
    });

    let msg_id = notifier.send_text("oc_chat", "重试测试").await.unwrap();
    assert_eq!(msg_id, "om_retried_ok");
    assert_eq!(token_calls.load(Ordering::SeqCst), 2);
    assert_eq!(send_calls.load(Ordering::SeqCst), 2);
}

#[test]
fn dpapi_protects_app_secret_on_disk_and_loads_legacy_plaintext() {
    use feishu_sync_core::config::PersistedStore;

    let dir = tempdir().unwrap();
    let cfg_path = dir.path().join("config.json");

    let mut store = PersistedStore::default();
    store.config.feishu_app_id = "cli_prod_1".to_string();
    store.config.feishu_app_secret = "secret_super_sensitive_999".to_string();
    store.save(&cfg_path).unwrap();

    let raw_on_disk = fs::read_to_string(&cfg_path).unwrap();
    #[cfg(windows)]
    {
        assert!(
            !raw_on_disk.contains("secret_super_sensitive_999"),
            "app secret must NOT be stored as plaintext on Windows disk"
        );
        assert!(raw_on_disk.contains("dpapi:"));
    }

    let loaded = PersistedStore::load(&cfg_path);
    assert_eq!(loaded.config.feishu_app_secret, "secret_super_sensitive_999");

    // Legacy plaintext config still loads smoothly
    let legacy_path = dir.path().join("legacy_config.json");
    fs::write(
        &legacy_path,
        json!({
            "mode": "remote",
            "config": {
                "feishu_app_id": "cli_old",
                "feishu_app_secret": "legacy_plain_sec",
                "feishu_domain": "https://open.feishu.cn",
                "pairing_code": "",
                "wait_timeout_sec": 1800,
                "bridge_port": 18765,
                "prevent_sleep": true,
                "auto_start": false,
                "close_to_tray": true,
                "command_guard": false
            }
        })
        .to_string(),
    )
    .unwrap();
    let loaded_legacy = PersistedStore::load(&legacy_path);
    assert_eq!(loaded_legacy.config.feishu_app_secret, "legacy_plain_sec");
}

#[tokio::test]
async fn bridge_token_protects_local_http_endpoints_while_health_stays_readable() {
    use feishu_sync_core::hook_client::run_hook_over_tcp_with_token;
    use feishu_sync_core::http_server::spawn_local_http_server_with_token;

    let dir = tempdir().unwrap();
    let notifier = Arc::new(MockNotifier::default());
    let coord = Arc::new(BridgeCoordinator::new(
        dir.path().join("config.json"),
        notifier,
    ));

    let token = "tok_local_bridge_secret_12345".to_string();
    let (addr, shutdown_tx) = spawn_local_http_server_with_token(
        "127.0.0.1:0",
        coord,
        None,
        None,
        Some(token.clone()),
    )
    .await
    .unwrap();

    let client = reqwest::Client::new();

    // /health is readable without token and identifies our app
    let h: Value = client
        .get(format!("http://{}/health", addr))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(h["ok"], true);
    assert_eq!(h["app"], "feishu-sync-admin");

    // /api/dashboard and /api/control reject requests without X-Bridge-Token
    let unauth_dash = client
        .get(format!("http://{}/api/dashboard", addr))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth_dash.status().as_u16(), 401);

    let unauth_ctrl = client
        .post(format!("http://{}/api/control", addr))
        .json(&json!({"action": "clear_logs"}))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth_ctrl.status().as_u16(), 401);

    // Valid token succeeds
    let auth_dash = client
        .get(format!("http://{}/api/dashboard", addr))
        .header("X-Bridge-Token", &token)
        .send()
        .await
        .unwrap();
    assert_eq!(auth_dash.status().as_u16(), 200);

    // Hook TCP client passes X-Bridge-Token cleanly
    let hook_out = tokio::task::spawn_blocking(move || {
        run_hook_over_tcp_with_token(
            &format!("http://{}/api/hook", addr),
            "{\"hookEventName\":\"SessionStart\",\"workspacePaths\":[\"c:/work/demo\"]}",
            Duration::from_millis(500),
            Duration::from_secs(2),
            Some(&token),
        )
    })
    .await
    .unwrap();
    assert_eq!(hook_out.trim(), "{}");

    let _ = shutdown_tx.send(());
}

#[tokio::test]
async fn history_persists_file_logs_write_and_old_images_cleanup() {
    use feishu_sync_core::config::cleanup_old_files;

    let dir = tempdir().unwrap();
    let store_path = dir.path().join("config.json");

    {
        let notifier = Arc::new(MockNotifier::default());
        let coord1 = Arc::new(BridgeCoordinator::new(store_path.clone(), notifier));
        coord1
            .handle_feishu_text("ou_owner", "oc_owner", "你好", "m_bind")
            .await;
        coord1.set_mode(WorkMode::NotifyOnly);
        coord1
            .handle_hook_event(json!({
                "hookEventName": "Stop",
                "conversationId": "conv_hist",
                "workspacePaths": ["c:/work/demo_ws"],
                "terminationReason": "NO_TOOL_CALL",
                "fullyIdle": true,
                "lastUserInput": "测试历史持久化"
            }))
            .await;
    }

    // File log must be created on disk
    let log_file = dir.path().join("logs").join("app.log");
    assert!(log_file.is_file(), "app.log must be written to disk");
    let log_text = fs::read_to_string(&log_file).unwrap();
    assert!(log_text.contains("本地同步协调器已初始化"));

    // Restart coordinator and verify history persisted!
    let notifier2 = Arc::new(MockNotifier::default());
    let coord2 = Arc::new(BridgeCoordinator::new(store_path, notifier2));
    let dash2 = coord2.dashboard_state(true, "".into(), "".into());
    assert_eq!(dash2.history.len(), 1);
    assert_eq!(dash2.history[0].workspace, "demo_ws");

    // Cleanup helper removes files older than max_age (0s removes existing)
    let img_dir = dir.path().join("images");
    fs::create_dir_all(&img_dir).unwrap();
    fs::write(img_dir.join("old.png"), b"PNG").unwrap();
    let removed = cleanup_old_files(&img_dir, Duration::from_secs(0));
    assert_eq!(removed, 1);
    assert!(!img_dir.join("old.png").exists());
}

#[tokio::test]
async fn jygyt_web_updater_check_etag_304_resumable_range_sha256_and_zip_extract() {
    use axum::body::Body;
    use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
    use axum::response::Response;
    use axum::routing::get;
    use axum::Router;
    use feishu_sync_core::updater::{
        current_version_code, extract_zip_safely, parse_semver_version_code, validate_redirect_hop,
        UpdateClient, UpdateConfig,
    };
    use sha2::{Digest, Sha256};
    use std::io::Write;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use tokio::net::TcpListener;

    assert_eq!(parse_semver_version_code("1.0.0"), 10000);
    assert_eq!(parse_semver_version_code("v1.4.2"), 10402);
    assert_eq!(current_version_code(), 10000);

    // Redirect downgrade check: https -> http MUST be blocked!
    assert!(validate_redirect_hop("https://update.example.com/a", "http://cdn.example.com/a", false).is_err());
    assert!(validate_redirect_hop("https://update.example.com/a", "https://cdn.example.com/a", false).is_ok());

    // Build a real in-memory valid zip archive containing FeishuSyncAdmin.exe + agy-feishu-hook.exe
    let mut zip_bytes = Vec::new();
    {
        let cursor = std::io::Cursor::new(&mut zip_bytes);
        let mut zw = zip::ZipWriter::new(cursor);
        let opts = zip::write::SimpleFileOptions::default();
        zw.start_file("FeishuSyncAdmin.exe", opts).unwrap();
        zw.write_all(&vec![b'A'; 4096]).unwrap();
        zw.start_file("agy-feishu-hook.exe", opts).unwrap();
        zw.write_all(&vec![b'B'; 2048]).unwrap();
        zw.finish().unwrap();
    }
    let valid_sha256 = format!("{:x}", Sha256::digest(&zip_bytes));
    let zip_data = Arc::new(zip_bytes);
    let sha_clone = valid_sha256.clone();
    let check_hits = Arc::new(AtomicUsize::new(0));
    let range_hits = Arc::new(AtomicUsize::new(0));
    let ch = check_hits.clone();
    let rh = range_hits.clone();
    let zdata = zip_data.clone();

    let mock_jygyt = Router::new()
        .route(
            "/api/public/software/feishu-sync-admin/check-update",
            get(move |headers: HeaderMap| {
                let ch = ch.clone();
                let sha = sha_clone.clone();
                let total_len = zdata.len() as i64;
                async move {
                    ch.fetch_add(1, Ordering::SeqCst);
                    let etag = "W/\"test-etag-v10100\"";
                    if headers
                        .get(header::IF_NONE_MATCH)
                        .and_then(|v| v.to_str().ok())
                        == Some(etag)
                    {
                        return Response::builder()
                            .status(StatusCode::NOT_MODIFIED)
                            .header(header::ETAG, etag)
                            .body(Body::empty())
                            .unwrap();
                    }
                    let payload = json!({
                        "code": 0,
                        "message": "ok",
                        "data": {
                            "hasUpdate": true,
                            "forceUpdate": true,
                            "channel": "stable",
                            "latestVersion": "1.1.0",
                            "versionCode": 10100,
                            "minSupportedCode": 10050,
                            "platform": "windows",
                            "arch": "x64",
                            "releaseId": 77,
                            "fileName": "FeishuSyncAdmin-1.1.0-windows-x64.zip",
                            "fileSize": total_len,
                            "sha256": sha,
                            "changelog": "修复若干问题\n提升速度",
                            "downloadPath": "/api/public/downloads/77",
                            "publishedAt": "2026-12-26T08:00:00Z"
                        }
                    });
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "application/json")
                        .header(header::ETAG, etag)
                        .body(Body::from(payload.to_string()))
                        .unwrap()
                }
            }),
        )
        .route(
            "/api/public/downloads/77",
            get(move |headers: HeaderMap| {
                let rh = rh.clone();
                let z = zip_data.clone();
                async move {
                    let total = z.len();
                    if let Some(range_val) = headers.get(header::RANGE).and_then(|v| v.to_str().ok())
                    {
                        if let Some(start_str) =
                            range_val.strip_prefix("bytes=").and_then(|s| s.strip_suffix('-'))
                        {
                            if let Ok(start) = start_str.parse::<usize>() {
                                if start < total {
                                    rh.fetch_add(1, Ordering::SeqCst);
                                    let slice = z[start..].to_vec();
                                    let cr = format!("bytes {}-{}/{}", start, total - 1, total);
                                    return Response::builder()
                                        .status(StatusCode::PARTIAL_CONTENT)
                                        .header(header::CONTENT_RANGE, HeaderValue::from_str(&cr).unwrap())
                                        .header(header::CONTENT_LENGTH, slice.len().to_string())
                                        .body(Body::from(slice))
                                        .unwrap();
                                }
                            }
                        }
                    }
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_LENGTH, total.to_string())
                        .body(Body::from((*z).clone()))
                        .unwrap()
                }
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, mock_jygyt).await;
    });

    let dir = tempdir().unwrap();
    let client = UpdateClient::new(dir.path().to_path_buf());
    let cfg = UpdateConfig {
        base_url: format!("http://{}", addr),
        slug: "feishu-sync-admin".to_string(),
        channel: "stable".to_string(),
        allow_http: true,
    };

    // 1. First check returns 200 OK & persists ETag cache
    let info1 = client.check_update(&cfg, 10000, "x64").await.unwrap();
    assert!(info1.has_update);
    assert!(info1.force_update);
    assert_eq!(info1.latest_version.as_deref(), Some("1.1.0"));
    assert_eq!(info1.release_id, Some(77));

    // 2. Second check sends If-None-Match and reuses cache on 304
    let info2 = client.check_update(&cfg, 10000, "x64").await.unwrap();
    assert_eq!(info2.latest_version.as_deref(), Some("1.1.0"));
    assert_eq!(check_hits.load(Ordering::SeqCst), 2);

    // 3. Pre-seed partial .part file to verify Range 206 resumable download + SHA-256 verification
    let updates_dir = dir.path().join("updates");
    fs::create_dir_all(&updates_dir).unwrap();
    let part_path = updates_dir.join("77_FeishuSyncAdmin-1.1.0-windows-x64.zip.part");
    let raw_zip = {
        let mut buf = Vec::new();
        let cursor = std::io::Cursor::new(&mut buf);
        let mut zw = zip::ZipWriter::new(cursor);
        let opts = zip::write::SimpleFileOptions::default();
        zw.start_file("FeishuSyncAdmin.exe", opts).unwrap();
        zw.write_all(&vec![b'A'; 4096]).unwrap();
        zw.start_file("agy-feishu-hook.exe", opts).unwrap();
        zw.write_all(&vec![b'B'; 2048]).unwrap();
        zw.finish().unwrap();
        buf
    };
    fs::write(&part_path, &raw_zip[..128]).unwrap();

    let cancel = Arc::new(AtomicBool::new(false));
    let downloaded_path = client
        .download_and_verify(&cfg, &info1, cancel, |_, _| {})
        .await
        .unwrap();
    assert_eq!(range_hits.load(Ordering::SeqCst), 1, "must resume via HTTP Range 206");
    assert!(downloaded_path.is_file());
    assert!(!part_path.exists());

    // 4. Safe zip extraction succeeds and preserves both binaries
    let stage = dir.path().join("stage_ok");
    extract_zip_safely(&downloaded_path, &stage).unwrap();
    assert!(stage.join("FeishuSyncAdmin.exe").is_file());
    assert!(stage.join("agy-feishu-hook.exe").is_file());

    // 5. Tampered SHA-256 MUST fail and delete bad file
    let mut bad_info = info1.clone();
    bad_info.sha256 = Some("0".repeat(64));
    let cancel2 = Arc::new(AtomicBool::new(false));
    let err = client
        .download_and_verify(&cfg, &bad_info, cancel2, |_, _| {})
        .await;
    assert!(err.is_err());
}

#[tokio::test]
async fn feishu_http_notifier_retries_on_http_429_rate_limit() {
    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    use axum::routing::post;
    use axum::{Json, Router};
    use feishu_sync_core::feishu_api::{FeishuCredentials, FeishuHttpNotifier};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::net::TcpListener;

    let send_calls = Arc::new(AtomicUsize::new(0));
    let sc = send_calls.clone();

    let mock_feishu = Router::new()
        .route(
            "/open-apis/auth/v3/tenant_access_token/internal",
            post(|| async {
                Json(json!({
                    "code": 0,
                    "tenant_access_token": "t_tok_429",
                    "expire": 7200
                }))
            }),
        )
        .route(
            "/open-apis/im/v1/messages",
            post(move || {
                let sc = sc.clone();
                async move {
                    let n = sc.fetch_add(1, Ordering::SeqCst) + 1;
                    if n == 1 {
                        (
                            StatusCode::TOO_MANY_REQUESTS,
                            [("Retry-After", "0")],
                            Json(json!({"code": 99991400, "msg": "rate limit"})),
                        )
                            .into_response()
                    } else {
                        (
                            StatusCode::OK,
                            Json(json!({"code": 0, "data": {"message_id": "om_429_ok"}})),
                        )
                            .into_response()
                    }
                }
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, mock_feishu).await;
    });

    let notifier = FeishuHttpNotifier::new(FeishuCredentials {
        app_id: "cli_429".to_string(),
        app_secret: "sec_429".to_string(),
        domain: format!("http://{}", addr),
    });

    let msg_id = notifier.send_text("oc_chat", "限流重试").await.unwrap();
    assert_eq!(msg_id, "om_429_ok");
    assert_eq!(send_calls.load(Ordering::SeqCst), 2);
}

#[test]
fn ls_endpoint_persists_encrypted_across_restart() {
    let dir = tempdir().unwrap();
    let store_path = dir.path().join("config.json");
    {
        let notifier = Arc::new(MockNotifier::default());
        let coord1 = Arc::new(BridgeCoordinator::new(store_path.clone(), notifier));
        coord1.register_ls_context(
            LsEndpoint {
                address: "localhost:62387".to_string(),
                csrf_token: "csrf_persist_secret_abc".to_string(),
            },
            Some("proj_p1".to_string()),
            Some("phone_windows_sync".to_string()),
            None,
            None,
        );
    }

    let ls_file = dir.path().join("ls_state.json");
    assert!(ls_file.is_file(), "ls_state.json must be persisted");
    #[cfg(windows)]
    {
        let raw = fs::read_to_string(&ls_file).unwrap();
        assert!(!raw.contains("csrf_persist_secret_abc"), "csrf_token must be DPAPI encrypted on disk");
        assert!(raw.contains("dpapi:"));
    }

    let notifier2 = Arc::new(MockNotifier::default());
    let coord2 = Arc::new(BridgeCoordinator::new(store_path, notifier2));
    assert!(
        coord2.dashboard_state(true, "".into(), "".into()).ls_connected,
        "restarted coordinator must retain persisted ls_endpoint"
    );
}

#[tokio::test]
async fn sticky_at_workspace_routes_followup_screenshot_when_multiple_workspaces_pending() {
    let dir = tempdir().unwrap();
    let notifier = Arc::new(MockNotifier::default());
    let coord = Arc::new(BridgeCoordinator::new(
        dir.path().join("config.json"),
        notifier.clone(),
    ));
    coord
        .handle_feishu_text("ou_owner", "oc_owner", "你好", "m_bind")
        .await;

    let c1 = coord.clone();
    let h1 = tokio::spawn(async move {
        c1.handle_hook_event(json!({
            "hookEventName": "Stop",
            "conversationId": "conv_sticky_a",
            "workspacePaths": ["c:/work/rust_wvp"],
            "terminationReason": "NO_TOOL_CALL",
            "fullyIdle": true
        }))
        .await
    });
    let c2 = coord.clone();
    let h2 = tokio::spawn(async move {
        c2.handle_hook_event(json!({
            "hookEventName": "Stop",
            "conversationId": "conv_sticky_b",
            "workspacePaths": ["c:/work/yz_easy_iot"],
            "terminationReason": "NO_TOOL_CALL",
            "fullyIdle": true
        }))
        .await
    });
    for _ in 0..50 {
        if coord.snapshot().pending_list.len() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Send bare `@rust_wvp` to lock target for next screenshot
    coord
        .handle_feishu_text("ou_owner", "oc_owner", "@rust_wvp", "m_lock_ws")
        .await;
    assert_eq!(coord.snapshot().pending_list.len(), 2);

    // Next message is a bare screenshot -> routes cleanly to rust_wvp!
    coord
        .handle_feishu_image("ou_owner", "oc_owner", "om_sticky_img", "img_k1", None, None)
        .await;

    let res_a = tokio::time::timeout(Duration::from_secs(3), h1)
        .await
        .expect("rust_wvp hook must resolve immediately via sticky @workspace")
        .unwrap();
    assert_eq!(res_a["decision"], "continue");
    assert!(res_a["reason"].as_str().unwrap().contains("read_file"));
    assert_eq!(coord.snapshot().pending_list.len(), 1);
    assert_eq!(coord.snapshot().pending_list[0].workspace_name, "yz_easy_iot");

    coord.release_pending();
    let _ = h2.await;
}

#[test]
fn stop_card_separates_metadata_lines_with_double_newlines_for_android_feishu() {
    let card = build_stop_card(
        "req_fmt_1",
        "phone_windows_sync",
        "验证换行",
        "摘要正文",
        &["plan.md".to_string()],
        true,
    );
    let md = card["body"]["elements"][0]["content"].as_str().unwrap();
    assert!(
        md.contains("**工作区**：`phone_windows_sync`\n\n**当前任务**：验证换行"),
        "Feishu Card 2.0 markdown requires double newlines between metadata lines, got:\n{}",
        md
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
