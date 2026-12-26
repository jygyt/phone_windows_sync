use std::fs;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use feishu_sync_core::agy_api::{ConversationLauncher, ConversationMeta, LaunchConversationRequest, LsEndpoint};
use feishu_sync_core::cards::{build_ask_question_card, build_stop_card, build_welcome_card};
use feishu_sync_core::config::WorkMode;
use feishu_sync_core::coordinator::{BridgeCoordinator, CardActionEvent, Notifier};
use feishu_sync_core::feishu_proto::{
    build_event_ack_frame, build_ping_frame, clean_feishu_text_content, decode_frame, encode_frame,
    extract_feishu_message_text, Frame, FrameCombiner, Header, FRAME_METHOD_CONTROL,
    FRAME_METHOD_DATA,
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
    assert_eq!(
        hooks["feishu-remote-sync"]["SessionStart"][0]["command"],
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

    let res_a = h1.await.unwrap();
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

    // 3. If latest conversation is RUNNING -> queues instead of spawning duplicate conversation
    launcher.metas.lock().unwrap().insert(
        "conv_done".to_string(),
        ConversationMeta {
            project_id: Some("proj_rust_wvp".to_string()),
            environment_id: None,
            parent_conversation_id: None,
            run_state: "RUN_STATE_RUNNING".to_string(),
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
