# Feishu Sync Admin 系统说明文档

> 文档导航：[README](../README.md) · [部署文档](./DEPLOYMENT_GUIDE.md) · **系统说明文档** · [使用说明（含截图）](./USER_GUIDE.md) · [更新与发版手册](./RELEASE_AND_UPDATE_GUIDE.md)

---

## 一、产品定位与核心价值

**Feishu Sync Admin** 是一套专为 **Google Antigravity** 打造的 Windows 桌面端 ⇄ 手机飞书双向远程值守同步系统。

当开发者在电脑上运行 Antigravity 执行长耗时编码、重构、测试或制定实施计划，人临时离开工位时：
- **实时掌握进展**：AI 每完成阶段性任务、遇到多选提问（`ask_question`）或待审批终端命令（`run_command`）时，自动通过飞书官方 WebSocket 长连接将结构化卡片推送至手机；
- **手机端闭环决策**：直接在飞书卡片多行输入框中填写下阶段执行计划、点击快捷按钮批准、引用回复指定工作区，甚至**直接发手机截图给电脑端 AI 看图修 Bug**；
- **任务彻底结束也能续接**：不仅支持在 `Stop` 钩子挂起窗口期内继续原会话，即便回合已彻底结束（仅通知模式、超时释放、点过本轮结束），也可自动调用 Antigravity `ConversationService` 携带上下文拉起新会话执行下阶段计划；
- **多工作区并发互不干扰**：支持多个代码仓库同时运行、独立挂起、按工作区隔离排队，并自动跳过子 Agent 的 `Stop` 钩子防止阻塞父任务。

---

## 二、系统整体架构

```mermaid
flowchart TB
    subgraph PC["Windows 桌面端"]
        AGY["Google Antigravity\n(多工作区 / 会话执行引擎)"]
        HOOK["agy-feishu-hook.exe\n(原生 Rust 钩子, <3ms 冷启动)\nSessionStart / PreInvocation / Stop / PreToolUse"]
        APP["FeishuSyncAdmin.exe\n(Tauri 2 + Rust 后端 + React Shadcn Admin)"]
        STORE["用户数据目录\n~/.gemini/feishu_remote_sync/\nconfig.json(DPAPI) / ls_state.json(DPAPI)\nsessions.json / history.json / app.log / images/"]
        AGY -->|"stdin JSON / stdout 决策"| HOOK
        HOOK <-->|"HTTP 127.0.0.1:18765\nX-Bridge-Token"| APP
        APP -->|"Connect HTTP+JSON\nGetConversation / CreateConversation"| AGY
        APP <--> STORE
    end

    subgraph CLOUD["外部云端服务"]
        FS["飞书开放平台\nWebSocket 二进制长连接 (Protobuf)\n+ IM REST API / 资源下载"]
        UPD["jygyt_web 更新平台\ncheck-update (ETag 304)\ndownloads (Range 206 + SHA-256)"]
    end

    PHONE["安卓 / iOS 飞书客户端\n卡片 2.0 表单输入 / 原地折叠回写\n打字 / 引用回复 / 发截图 / 快捷口令"]

    APP <-->|"WSS 主动外连 (免公网 IP)"| FS
    FS <-->|"卡片推送 / 回调 / 消息 / 图片"| PHONE
    APP <-->|"在线检查 / 断点续传 / 校验"| UPD
```

---

## 三、核心技术栈与模块说明

### 3.1 技术选型

| 层级 | 技术方案 | 设计理由 |
| --- | --- | --- |
| **桌面壳与后端** | Rust + Tauri 2 + Tokio + Axum 0.7 | 单一独立 `.exe`，无 Python/Node 运行时依赖，常驻内存低，原生调用 Windows DPAPI / 防休眠 / 托盘 API |
| **原生钩子** | 独立 Rust 二进制 `agy-feishu-hook.exe` | 纯标准库 TCP HTTP 客户端，冷启动 `< 3ms`，客户端未运行时 `250ms` 内无感放行 `{}`，绝不阻塞本地开发 |
| **飞书协议** | 自研 Protobuf 二进制帧（`prost`）+ `tokio-tungstenite` | 原生支持飞书官方长连接、分片重组（`FrameCombiner`）、心跳超时自愈与指数退避重连，3 秒内 `< 1ms` 同步应答卡片回调 |
| **前端控制台** | React 18 + TypeScript + Tailwind CSS（Shadcn Admin 风格） | 响应式暗黑/浅色主题、`Ctrl+K` 全局命令面板、多工作区并发任务操作、日志检索与在线更新可视化 |
| **自动更新** | 对接 `jygyt_web` 标准协议 + `sha2` + `zip` | 零信任下载校验（防协议降级 + 强制 SHA-256 + Zip-Slip 防护），支持绿色 `.zip` 静默替换与 `.exe`/`.msi` 安装器 |

### 3.2 源码目录结构

```text
phone_windows_sync/
├── src/                              # React 桌面控制台前端
│   ├── App.tsx                       # 4 大页面（总览/日志/飞书配置/系统与更新）
│   ├── components/                   # Shadcn UI 原语与 Ctrl+K 命令面板
│   └── lib/                          # Tauri IPC / HTTP 桥接封装与类型定义
├── src-tauri/                        # Rust 后端与原生钩子
│   ├── src/
│   │   ├── main.rs                   # Tauri 入口、系统托盘、IPC 命令与定时查更新
│   │   ├── coordinator.rs            # 核心协调器：多任务挂起、路由、排队、刹停、持久化
│   │   ├── cards.rs                  # 飞书卡片 JSON 2.0 模板（表单/折叠面板/下拉框）
│   │   ├── feishu_ws.rs              # 飞书 WebSocket 长连接、事件/回调解析与心跳自愈
│   │   ├── feishu_proto.rs           # 飞书 Protobuf 帧编解码、富文本与图片键解析
│   │   ├── feishu_api.rs             # 飞书 REST 发消息/下图片、Token 刷新与 429 重试
│   │   ├── agy_api.rs                # Antigravity ConversationService 客户端
│   │   ├── http_server.rs            # 本地 127.0.0.1 安全桥接服务（Token + CORS）
│   │   ├── hook_client.rs            # 轻量纯标准库 TCP 钩子客户端与端口探活
│   │   ├── transcript.rs             # 会话日志与 Artifact 元数据懒加载提取
│   │   ├── updater.rs                # jygyt_web 检查更新、Range 续传、SHA-256 与自替换
│   │   ├── config.rs                 # 配置持久化、bridge.token、轮转日志与过期清理
│   │   ├── win_sys.rs                # Windows DPAPI、防休眠、自启、弹窗与插件热替换
│   │   └── bin/agy_hook.rs           # 原生钩子可执行入口（含 --sync-ls 同步模式）
│   └── tests/core_tests.rs           # 32 项端到端与单元自动化测试
├── docs/                             # 系统完整文档与实机截图
├── build-windows.ps1                 # 一键构建、测试、打包与推送 jygyt_web 脚本
├── .env.publish.example              # 本地发版配置模板
└── .github/workflows/release.yml     # GitHub Actions 自动发版工作流
```

---

## 四、关键交互与运行机制设计

### 4.1 四类 Antigravity 生命周期钩子协同

| 钩子事件 | 触发时机 | 本系统职责 | 阻塞特性 |
| --- | --- | --- | --- |
| `SessionStart` | 新建对话时 | 记录工作区路径、模型与会话元数据 | 立即返回 `{}`（<3ms） |
| `PreInvocation` | 每次模型调用前 | 检查是否收到手机 `/cancel` 远程刹停指令；命中时注入 `errorMessage` + `terminationBehavior: "terminate"` 安全中止 | 正常立即放行（<3ms） |
| `PreToolUse` | 调用 `ask_question` / `run_command` 前 | 远程值守模式下推送选择卡或命令审批卡等待手机响应；同时响应 `/cancel` 拦截 | 仅在拦截提问/审批时等待 |
| `Stop` | 本轮执行结束时 | 自动跳过子 Agent；若存在对应工作区排队指令则直接续接；否则推送带表单的完成卡片（远程模式挂起等待，仅通知模式立即放行） | 远程模式等待（默认 30 分钟超时自动释放） |

### 4.2 手机端消息与表单路由优先级

1. **卡片表单提交 / 按钮回调**：先按 `header.event_id` 做幂等去重；再按 `submit_plan_<request_id>` 或 `open_message_id` 精确匹配对应挂起槽位，匹配成功则直接续接原会话并**原地刷新卡片**（保留可折叠原 AI 摘要与「查看全文」按钮）；若原回合已结束，则根据持久化 `sessions.json` 自动定位原工作区与 `projectId` 拉起新会话。
2. **聊天框文本 / 富文本 / 截图消息**：
   - 先识别内置口令（`/status`、`/running`、`/cancel`、`/list`、`/queue`、`/plan`、`/full`、`/remote`、`/notify`、`/pc`、`/version` 等）及单发 `@工作区名` 目标锁定（5 分钟内自动路由下一条文字或截图）；
   - 引用回复历史卡片（`parent_id`）或带 `@工作区名 指令` 前缀时精确命中对应工作区；
   - 多个不同工作区同时挂起且消息无明确指向时触发**防误发消歧提示**；
   - 当前无挂起任务时，调用 `GetConversation` 判断实时 `runState`：`RUN_STATE_RUNNING` 自动按工作区排队，`RUN_STATE_IDLE` 自动拉起新会话（且立即将新会话 ID 写回队头防止连续补发造成竞态重复建会话）。

### 4.3 三种工作模式对比

| 模式 | 适用场景 | 推送完成卡片 | 阻塞等待手机回复 | 手机输入下阶段计划如何生效 |
| --- | --- | --- | --- | --- |
| **📱 远程值守 (`remote`)** | 离开电脑、外出/通勤远程推进 | 是（含表单与快捷按钮） | 是（超时自动释放） | 挂起中直接续接原会话；超时/结束后自动拉起新会话 |
| **🔔 仅通知 (`notify_only`)** | 边忙别的事边看进展，不想打断电脑 | 是（含表单） | 否 | 提交表单或发消息时自动拉起新会话执行下阶段计划 |
| **💻 电脑前模式 (`paused`)** | 本人在电脑前专注操作 | 否 | 否（切换瞬间释放全部挂起） | 暂停联动，需要时手机发 `/remote` 秒切回 |

---

## 五、质量与安全保障体系

- **自动化测试覆盖**：[core_tests.rs](file:///c:/Users/yunzai/gitSpace/phone_windows_sync/src-tauri/tests/core_tests.rs) 包含 **32 项自动化测试**，覆盖 DPAPI 加密与明文迁移、本地 Token 鉴权、CORS 白名单、回调幂等、多工作区并发与消歧、子 Agent 跳过、新会话防竞态、截图下载、卡片降级、`/running` 与 `/cancel`、飞书 Token 失效 & `429` 重试、`jygyt_web` ETag 304 / Range 206 / SHA-256 / 防降级重定向 / Zip-Slip 解压等全部关键路径。
- **零信任凭据管理**：飞书 `App Secret` 与 Antigravity `CSRF Token` 在磁盘均经 Windows DPAPI 加密，接口返回全程脱敏，本地服务强制 `X-Bridge-Token` 校验。
