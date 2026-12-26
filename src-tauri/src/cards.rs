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

/// Feishu Card JSON 2.0 top-level form container with multiline input + submit button.
/// Note: Submit button inside `form` uses `form_action_type: "submit"` and globally unique `name`
/// (without conflicting `behaviors`), strictly per Feishu Card JSON 2.0 specification.
fn multiline_input_form(
    form_name: &str,
    input_name: &str,
    submit_btn_name: &str,
    label: &str,
    placeholder: &str,
    button_text: &str,
    workspace_options: Option<&[String]>,
) -> Value {
    let mut elements = Vec::new();
    if let Some(workspaces) = workspace_options {
        if !workspaces.is_empty() {
            let opts: Vec<Value> = workspaces
                .iter()
                .take(15)
                .map(|ws| {
                    json!({
                        "text": { "tag": "plain_text", "content": ws },
                        "value": ws
                    })
                })
                .collect();
            elements.push(json!({
                "tag": "select_static",
                "name": "target_workspace",
                "width": "fill",
                "placeholder": { "tag": "plain_text", "content": "选择目标工作区（默认最近活跃）" },
                "initial_option": workspaces[0],
                "options": opts
            }));
        }
    }

    elements.push(json!({
        "tag": "input",
        "name": input_name,
        "required": true,
        "input_type": "multiline_text",
        "width": "fill",
        "rows": 3,
        "auto_resize": true,
        "max_rows": 6,
        "max_length": 1000,
        "label": { "tag": "plain_text", "content": label },
        "placeholder": { "tag": "plain_text", "content": placeholder }
    }));
    elements.push(json!({
        "tag": "button",
        "name": submit_btn_name,
        "form_action_type": "submit",
        "type": "primary",
        "text": { "tag": "plain_text", "content": button_text }
    }));

    json!({
        "tag": "form",
        "name": form_name,
        "direction": "vertical",
        "elements": elements
    })
}

pub fn build_welcome_card(
    mode: WorkMode,
    command_guard: bool,
    pending_desc: &str,
    queued_items: &[String],
    known_workspaces: &[String],
) -> Value {
    let guard_text = if command_guard {
        "开启（终端命令需手机审批）"
    } else {
        "关闭（仅完成与提问时互动）"
    };
    let queue_text = if queued_items.is_empty() {
        "无".to_string()
    } else {
        queued_items.join("；")
    };

    let md = format!(
        "**当前模式**：{}\n\n**命令审批**：{}\n\n**当前挂起任务**：{}\n\n**排队下一步指令**：{}\n\n**手机交互方式**：\n- 在任务卡片输入框填写下阶段计划并点提交（支持多工作区互不干扰）\n- 在聊天框直接打字、**发截图给 AI 看图**、长按引用卡片回复，或发 `@工作区名 指令`（也可先单发 `@工作区名` 锁定下一张截图目标）\n- 常用口令：`/status` 状态 | `/running` 实时进度 | `/cancel [工作区]` 远程刹停 | `/list` 工作区列表 | `/plan` 计划全文 | `/remote` 远程值守 | `/notify` 仅通知 | `/pc` 电脑前",
        mode.label(),
        guard_text,
        pending_desc,
        queue_text
    );

    json!({
        "schema": "2.0",
        "config": { "update_multi": true },
        "header": {
            "title": { "tag": "plain_text", "content": "🤖 Antigravity 电脑 ⇄ 安卓飞书控制台" },
            "template": "indigo"
        },
        "body": {
            "elements": [
                { "tag": "markdown", "content": md },
                { "tag": "hr" },
                multiline_input_form(
                    "quick_plan_form",
                    "next_plan",
                    "submit_new_task",
                    "快捷下发指令 / 下阶段计划",
                    "输入要让电脑执行的下一步计划或新任务...",
                    "🚀 发送计划并执行",
                    Some(known_workspaces),
                ),
                { "tag": "hr" },
                callback_button("📱 开启远程值守模式", json!({"action": "set_mode", "mode": "remote"}), "default"),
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
    sections.push(format!("---\n\n**AI 最新进展 / 计划输出**：\n\n{}", resp_preview));

    let mut elements = vec![
        json!({ "tag": "markdown", "content": sections.join("\n\n") }),
        json!({ "tag": "hr" }),
    ];

    let submit_btn_name = format!("submit_plan_{}", request_id);

    let (title, template) = if waiting_for_reply {
        elements.push(multiline_input_form(
            "next_plan_form",
            "next_plan",
            &submit_btn_name,
            "输入下阶段要执行的计划 / 修改意见",
            "例如：按方案 B 继续实现，并补齐单元测试与接口文档...",
            "🚀 按以上计划继续执行",
            None,
        ));
        elements.push(json!({ "tag": "hr" }));
        elements.push(json!({
            "tag": "markdown",
            "content": "💡 也可直接点下方快捷按钮，或在聊天框**引用回复本卡片**发送指令："
        }));
        elements.push(callback_button(
            "✅ 直接批准并继续下一步",
            json!({"action": "continue", "request_id": request_id}),
            "default",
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
        elements.push(multiline_input_form(
            "next_plan_form",
            "next_plan",
            &submit_btn_name,
            "输入下阶段要执行的计划（将自动拉起新会话继续）",
            "本轮已完成，直接输入下一阶段要执行的任务或指令...",
            "🚀 按以上计划继续执行",
            None,
        ));
        elements.push(json!({
            "tag": "markdown",
            "content": "💡 仅通知模式拉起新会话需已同步本地会话接口；切换为「远程值守模式」可直接挂起无缝续接。"
        }));
        elements.push(json!({ "tag": "hr" }));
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
            "default",
        ));
        ("✅ AI 已完成当前回合（可输入下阶段计划继续）", "turquoise")
    };

    json!({
        "schema": "2.0",
        "config": { "update_multi": true },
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
    lines.push("💡 点击下方选项按钮，或在卡片输入框填写自定义回答：".to_string());

    let mut elements = vec![
        json!({ "tag": "markdown", "content": lines.join("\n") }),
        json!({ "tag": "hr" }),
    ];
    elements.extend(buttons);
    elements.push(json!({ "tag": "hr" }));
    elements.push(multiline_input_form(
        "custom_answer_form",
        "custom_answer",
        &format!("submit_answer_{}", request_id),
        "自定义回答",
        "输入你的具体选择或补充说明...",
        "✉️ 提交自定义回答",
        None,
    ));
    elements.push(callback_button(
        "💻 释放回电脑端回答",
        json!({"action": "switch_pc", "request_id": request_id}),
        "default",
    ));

    json!({
        "schema": "2.0",
        "config": { "update_multi": true },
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
        "**工作区**：`{}`\n\n**用途说明**：{}\n\n**待执行命令**：\n```\n{}\n```",
        if workspace_name.is_empty() {
            "默认工作区"
        } else {
            workspace_name
        },
        if tool_summary.is_empty() {
            "执行终端命令"
        } else {
            tool_summary
        },
        cmd_preview
    );
    json!({
        "schema": "2.0",
        "config": { "update_multi": true },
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

/// Compact Card JSON 2.0 returned inside `card.action.trigger` callback responses to update
/// the card in-place so users immediately see handled state, cannot double-submit, AND can
/// still expand the original AI summary or fetch the full response/plan later.
pub fn build_resolved_card(
    title: &str,
    template: &str,
    workspace_name: &str,
    status_line: &str,
    detail: &str,
    extra_hint: Option<&str>,
    original_summary: Option<&str>,
    request_id: Option<&str>,
) -> Value {
    let ws = if workspace_name.is_empty() {
        "默认工作区"
    } else {
        workspace_name
    };
    let (detail_preview, _) = truncate_chars(detail, 500);
    let mut lines = vec![
        format!("**工作区**：`{}`", ws),
        format!("**处理状态**：{}", status_line),
    ];
    if !detail_preview.is_empty() {
        lines.push(format!("**下发内容**：\n\n{}", detail_preview));
    }
    if let Some(hint) = extra_hint {
        if !hint.trim().is_empty() {
            lines.push(format!("---\n\n💡 {}", hint.trim()));
        }
    }

    let mut elements = vec![json!({ "tag": "markdown", "content": lines.join("\n\n") })];

    if let Some(orig) = original_summary.map(str::trim).filter(|s| !s.is_empty()) {
        let (orig_preview, _) = truncate_chars(orig, 1200);
        elements.push(json!({
            "tag": "collapsible_panel",
            "expanded": false,
            "background_color": "grey",
            "header": {
                "title": { "tag": "markdown", "content": "**📋 展开查看原 AI 汇报摘要**" }
            },
            "elements": [
                { "tag": "markdown", "content": orig_preview }
            ]
        }));
    }

    if let Some(req_id) = request_id.map(str::trim).filter(|s| !s.is_empty()) {
        elements.push(callback_button(
            "📄 发送完整回复与计划全文",
            json!({"action": "send_full", "request_id": req_id}),
            "default",
        ));
    }

    json!({
        "schema": "2.0",
        "config": { "update_multi": true },
        "header": {
            "title": { "tag": "plain_text", "content": title },
            "template": template
        },
        "body": {
            "elements": elements
        }
    })
}

pub fn build_alert_card(title: &str, workspace_name: &str, message: &str) -> Value {
    json!({
        "schema": "2.0",
        "config": { "update_multi": true },
        "header": {
            "title": { "tag": "plain_text", "content": title },
            "template": "red"
        },
        "body": {
            "elements": [
                {
                    "tag": "markdown",
                    "content": format!(
                        "**工作区**：`{}`\n\n{}",
                        if workspace_name.is_empty() { "默认工作区" } else { workspace_name },
                        message
                    )
                }
            ]
        }
    })
}
