use serde_json::{json, Value};

use crate::config::WorkMode;

fn truncate_chars(text: &str, max_chars: usize) -> (String, bool) {
    let trimmed = text.trim();
    let count = trimmed.chars().count();
    if count <= max_chars {
        return (trimmed.to_string(), false);
    }
    let head: String = trimmed.chars().take(max_chars).collect();
    (format!("{}\n\n...(内容较长已折叠)...", head.trim_end()), true)
}

fn callback_button(label: &str, value: Value, btn_type: &str) -> Value {
    json!({
        "tag": "button",
        "text": { "tag": "plain_text", "content": label },
        "type": btn_type,
        "behaviors": [
            {
                "type": "callback",
                "value": value
            }
        ]
    })
}

pub fn build_welcome_card(
    mode: WorkMode,
    command_guard: bool,
    pending_desc: &str,
    queued_instruction: Option<&str>,
) -> Value {
    let guard_text = if command_guard {
        "开启（终端命令需手机审批）"
    } else {
        "关闭（仅完成与提问时互动）"
    };
    let queue_text = queued_instruction
        .map(|q| format!("「{}」", q))
        .unwrap_or_else(|| "无".to_string());

    let md = format!(
        "**当前模式**：{}\n**命令审批**：{}\n**当前挂起任务**：{}\n**排队下一步指令**：{}\n\n**常用文字指令**：\n- 直接打字发送：作为下一步指令回传电脑（或加入排队）\n- `/plan` 查看最新计划文档全文 | `/full` 查看最新回复全文\n- `/remote` 远程值守 | `/notify` 仅通知 | `/pc` 切回电脑前\n- `/guard on` 或 `/guard off` 开关终端命令手机审批",
        mode.label(),
        guard_text,
        pending_desc,
        queue_text
    );

    json!({
        "schema": "2.0",
        "header": {
            "title": { "tag": "plain_text", "content": "🤖 Antigravity 电脑 ⇄ 安卓飞书控制台" },
            "template": "indigo"
        },
        "body": {
            "elements": [
                { "tag": "markdown", "content": md },
                { "tag": "hr" },
                callback_button("📱 开启远程值守模式", json!({"action": "set_mode", "mode": "remote"}), "primary"),
                callback_button("🔔 切换为仅通知模式", json!({"action": "set_mode", "mode": "notify_only"}), "default"),
                callback_button("💻 切回电脑前模式（暂停）", json!({"action": "set_mode", "mode": "paused"}), "default")
            ]
        }
    })
}

pub fn build_stop_card(
    request_id: &str,
    workspace_name: &str,
    user_request: &str,
    ai_response: &str,
    artifact_names: &[String],
    waiting_for_reply: bool,
) -> Value {
    let ws = if workspace_name.is_empty() {
        "默认工作区"
    } else {
        workspace_name
    };
    let (req_preview, _) = truncate_chars(user_request, 220);
    let resp_source = if ai_response.trim().is_empty() {
        "（本轮已完成工具操作，无额外文本摘要）"
    } else {
        ai_response
    };
    let (resp_preview, truncated) = truncate_chars(resp_source, 1500);

    let mut sections = vec![format!("**工作区**：`{}`", ws)];
    if !req_preview.is_empty() {
        sections.push(format!("**当前任务**：{}", req_preview));
    }
    if !artifact_names.is_empty() {
        let joined = artifact_names
            .iter()
            .take(5)
            .map(|n| format!("`{}`", n))
            .collect::<Vec<_>>()
            .join("、");
        sections.push(format!("**相关文档/计划**：{}", joined));
    }
    sections.push(format!("---\n**AI 最新进展 / 计划输出**：\n{}", resp_preview));

    let mut elements = vec![
        json!({ "tag": "markdown", "content": sections.join("\n") }),
        json!({ "tag": "hr" }),
    ];

    let (title, template) = if waiting_for_reply {
        elements.push(json!({
            "tag": "markdown",
            "content": "💡 **可直接在本聊天框打字回复具体修改意见**，或点击下方快捷按钮："
        }));
        elements.push(callback_button(
            "✅ 批准并继续执行下一步",
            json!({"action": "continue", "request_id": request_id}),
            "primary",
        ));
        if truncated || !artifact_names.is_empty() {
            elements.push(callback_button(
                "📄 发送完整回复与计划全文",
                json!({"action": "send_full", "request_id": request_id}),
                "default",
            ));
        }
        elements.push(callback_button(
            "⏸️ 本轮到此结束（不继续）",
            json!({"action": "stop_turn", "request_id": request_id}),
            "default",
        ));
        elements.push(callback_button(
            "💻 释放并切回电脑前模式",
            json!({"action": "switch_pc", "request_id": request_id}),
            "default",
        ));
        ("⏳ AI 已完成当前步，等待你的下一步指令", "blue")
    } else {
        if truncated || !artifact_names.is_empty() {
            elements.push(callback_button(
                "📄 发送完整回复与计划全文",
                json!({"action": "send_full", "request_id": request_id}),
                "default",
            ));
        }
        elements.push(callback_button(
            "📱 切换为远程值守模式",
            json!({"action": "set_mode", "mode": "remote"}),
            "primary",
        ));
        ("✅ AI 已完成当前回合（仅通知模式）", "turquoise")
    };

    json!({
        "schema": "2.0",
        "header": {
            "title": { "tag": "plain_text", "content": title },
            "template": template
        },
        "body": { "elements": elements }
    })
}

pub fn build_ask_question_card(
    request_id: &str,
    workspace_name: &str,
    questions: &[Value],
) -> Value {
    let ws = if workspace_name.is_empty() {
        "默认工作区"
    } else {
        workspace_name
    };
    let mut lines = vec![format!("**工作区**：`{}`\n", ws)];
    let mut buttons = Vec::new();

    for (q_idx, q_item) in questions.iter().enumerate() {
        let q_text = q_item
            .get("question")
            .and_then(|v| v.as_str())
            .unwrap_or("请选择：");
        lines.push(format!("**问题 {}**：{}", q_idx + 1, q_text));

        if let Some(opts) = q_item.get("options").and_then(|v| v.as_array()) {
            for (o_idx, opt_val) in opts.iter().enumerate() {
                let opt = opt_val.as_str().unwrap_or_default();
                lines.push(format!("{}. {}", o_idx + 1, opt));
                if questions.len() == 1 && buttons.len() < 6 {
                    let (short_lbl, _) = truncate_chars(opt, 24);
                    buttons.push(callback_button(
                        &format!("选择 {}：{}", o_idx + 1, short_lbl.replace('\n', " ")),
                        json!({
                            "action": "answer_option",
                            "request_id": request_id,
                            "answer": opt
                        }),
                        if o_idx == 0 { "primary" } else { "default" },
                    ));
                }
            }
        }
        lines.push(String::new());
    }
    lines.push("💡 点击下方选项按钮，或直接在聊天框打字输入自定义回答：".to_string());

    let mut elements = vec![
        json!({ "tag": "markdown", "content": lines.join("\n") }),
        json!({ "tag": "hr" }),
    ];
    elements.extend(buttons);
    elements.push(callback_button(
        "💻 释放回电脑端回答",
        json!({"action": "switch_pc", "request_id": request_id}),
        "default",
    ));

    json!({
        "schema": "2.0",
        "header": {
            "title": { "tag": "plain_text", "content": "❓ AI 需要你做出选择" },
            "template": "orange"
        },
        "body": { "elements": elements }
    })
}

pub fn build_command_guard_card(
    request_id: &str,
    workspace_name: &str,
    command_line: &str,
    tool_summary: &str,
) -> Value {
    let (cmd_preview, _) = truncate_chars(command_line, 700);
    let md = format!(
        "**工作区**：`{}`\n**用途说明**：{}\n**待执行命令**：\n```\n{}\n```",
        if workspace_name.is_empty() { "默认工作区" } else { workspace_name },
        if tool_summary.is_empty() { "执行终端命令" } else { tool_summary },
        cmd_preview
    );
    json!({
        "schema": "2.0",
        "header": {
            "title": { "tag": "plain_text", "content": "🛡️ 终端命令等待手机审批" },
            "template": "wathet"
        },
        "body": {
            "elements": [
                { "tag": "markdown", "content": md },
                { "tag": "hr" },
                callback_button("✅ 允许执行", json!({"action": "approve_cmd", "request_id": request_id}), "primary"),
                callback_button("❌ 拒绝执行", json!({"action": "deny_cmd", "request_id": request_id}), "danger")
            ]
        }
    })
}

pub fn build_alert_card(title: &str, workspace_name: &str, message: &str) -> Value {
    json!({
        "schema": "2.0",
        "header": {
            "title": { "tag": "plain_text", "content": title },
            "template": "red"
        },
        "body": {
            "elements": [
                {
                    "tag": "markdown",
                    "content": format!("**工作区**：`{}`\n\n{}", if workspace_name.is_empty() { "默认工作区" } else { workspace_name }, message)
                }
            ]
        }
    })
}
