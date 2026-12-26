# Feishu Sync Admin — Antigravity 桌面联动客户端 (`v1.0.0`)

基于 **Tauri 2 (纯 Rust 原生后端) + React 18 + Tailwind CSS (`Shadcn Admin` 风格管理界面)** 构建的 Windows 桌面 ⇄ 手机飞书双向远程值守同步客户端。

当你在电脑上运行 **Google Antigravity** 执行耗时任务或制定计划、人离开座位时，客户端通过**飞书官方 WebSocket 二进制长连接协议**将 AI 的最新进展、计划文档（Artifacts）、多选提问或待审批命令实时推送至你的**安卓/iOS 手机飞书**：
- **纯原生独立 `.exe`**：无任何 Python / Node 运行时依赖，内存占用低，原生钩子冷启动 `< 3ms`。
- **免公网 IP / 免内网穿透 / 手机免挂代理**：电脑主动外连飞书官方长连接通道。
- **卡片 2.0 多行计划输入 + 任务结束后自动拉起新会话**：在手机卡片内直接填写下阶段执行计划并提交，原卡片原地刷新保留可折叠摘要；支持多工作区并发独立等待、手机发截图给 AI 看图、`/running` 查进度与 `/cancel` 远程安全刹停。
- **生产级安全与在线自动更新**：Windows DPAPI 加密存储凭证、本地 `X-Bridge-Token` 鉴权、2 MiB 轮转文件日志，完整接入 `jygyt_web` 自动更新平台（`ETag/304` + `Range` 断点续传 + `SHA-256` 强制校验 + `.zip` 静默替换 / NSIS 安装器）。

![Feishu Sync Admin 总览仪表盘](./docs/images/desktop-overview.png)

---

## 📚 系统完整文档导航

| 序号 | 文档名称 | 说明 | 链接 |
| --- | --- | --- | --- |
| 1 | **部署文档** | 环境要求、安装方式、5 分钟飞书机器人配置、目录与安全基线、部署自检清单 | [docs/DEPLOYMENT_GUIDE.md](./docs/DEPLOYMENT_GUIDE.md) |
| 2 | **系统说明文档** | 产品定位、整体架构图、源码模块清单、四类钩子机制、路由与并发设计、质量保障 | [docs/SYSTEM_OVERVIEW.md](./docs/SYSTEM_OVERVIEW.md) |
| 3 | **使用说明（含截图）** | 桌面端 4 大页面与 `Ctrl+K` / 托盘截图详解、安卓飞书卡片实机用法、发截图与全部口令速查 | [docs/USER_GUIDE.md](./docs/USER_GUIDE.md) |
| 4 | **更新与发版手册** | `jygyt_web` 自动更新平台接入、版本号与 `versionCode` 规范、`build-windows.ps1` 发版 SOP、GitHub Actions CI 与故障排查 | [docs/RELEASE_AND_UPDATE_GUIDE.md](./docs/RELEASE_AND_UPDATE_GUIDE.md) |

---

## 快速上手（3 步）

1. **运行客户端**：解压正式绿色包到固定目录（推荐 `%LOCALAPPDATA%\FeishuSyncAdmin\`）或直接运行 [`release/FeishuSyncAdmin.exe`](./release/FeishuSyncAdmin.exe)，启动时自动激活 Antigravity 全局钩子插件（`~/.gemini/config/plugins/feishu-remote-sync`）。
2. **配置飞书机器人**：在左侧「飞书机器人配置」填入企业自建应用 `App ID` / `App Secret` 并保存上线，在飞书后台开通 4 个权限（`im:message`、`im:message.p2p_msg:readonly`、`im:message:send_as_bot`、`im:resource`）并开启长连接事件 `im.message.receive_v1` 与卡片回调 `card.action.trigger`，发布应用版本。
3. **手机发消息绑定**：在手机飞书找到机器人发送一句 `你好`，收到控制面板卡片即完成双向绑定！

---

## 一键构建与发版速查

```powershell
# 本地全量构建、跑完 32 项自动化测试并打出绿色 .zip 包
.\build-windows.ps1 -PackageFormat zip

# 一键构建并推送至 jygyt_web 更新平台 beta 通道（需先配置 .env.publish）
.\build-windows.ps1 -PackageFormat zip -Publish -Channel beta -Changelog "版本更新说明"
```

更多发版参数（`-PackageFormat both`、`-ForceUpdate`、`-AllowHttpUpdate`、GitHub Actions CI）与详细操作，请直接查阅 [docs/RELEASE_AND_UPDATE_GUIDE.md](./docs/RELEASE_AND_UPDATE_GUIDE.md)。
