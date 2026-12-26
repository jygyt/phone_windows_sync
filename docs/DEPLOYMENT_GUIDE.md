# Feishu Sync Admin 部署文档

> 文档导航：[README](../README.md) · **部署文档** · [系统说明文档](./SYSTEM_OVERVIEW.md) · [使用说明（含截图）](./USER_GUIDE.md) · [更新与发版手册](./RELEASE_AND_UPDATE_GUIDE.md)

本文档说明如何在 Windows 桌面环境完成 **Feishu Sync Admin** 的安装部署、飞书开放平台机器人配置、Antigravity 全局钩子激活、安全加固核验以及 `jygyt_web` 更新平台对接。

---

## 一、环境与前置要求

| 项目 | 要求 | 说明 |
| --- | --- | --- |
| **操作系统** | Windows 10 / Windows 11（64 位 x64） | 内置 WebView2 运行时（Win11 自带，旧版 Win10 若缺失会自动引导安装） |
| **宿主工具** | Google Antigravity（支持插件与生命周期钩子） | 全局插件自动安装至 `%USERPROFILE%\.gemini\config\plugins\feishu-remote-sync` |
| **移动端** | 安卓 / iOS 飞书客户端 **v7.20 及以上** | 需支持飞书卡片 JSON 2.0 表单输入框（`form` / `multiline_text`）与折叠面板 |
| **网络要求** | 电脑可访问外网 `open.feishu.cn`（HTTPS / WSS） | **无需公网 IP、无需内网穿透、手机无需代理**，电脑主动建立长连接 |
| **运行时依赖** | **无**（纯 Rust 原生编译） | 无需安装 Python、Node.js 或 .NET 额外环境 |

---

## 二、桌面客户端安装部署

支持两种正式分发形态，均包含主程序 `FeishuSyncAdmin.exe` 与原生钩子 `agy-feishu-hook.exe`：

### 方式 A：绿色便携版（`.zip`，推荐快速部署）

1. 从 `jygyt_web` 下载页面（`/software/feishu-sync-admin`）或 GitHub Releases 下载 `FeishuSyncAdmin-<version>-windows-x64.zip`。
2. **解压到固定目录**（推荐 `%LOCALAPPDATA%\FeishuSyncAdmin\`，切勿直接在压缩包预览目录或临时目录运行）：
   ```text
   C:\Users\<你的用户名>\AppData\Local\FeishuSyncAdmin\
   ├── FeishuSyncAdmin.exe     # 桌面主控制台与飞书长连接守护程序
   ├── agy-feishu-hook.exe     # Antigravity 原生生命周期钩子（<3ms 冷启动）
   └── README.md
   ```
3. 双击运行 `FeishuSyncAdmin.exe`。若首次运行弹出 Windows SmartScreen 提示，点击 **「更多信息」→「仍要运行」**。

### 方式 B：Windows NSIS 安装包（`-setup.exe`）

1. 下载 `FeishuSyncAdmin-<version>-windows-x64-setup.exe`。
2. 双击按中文向导完成当前用户安装（无需管理员权限），自动创建开始菜单快捷方式并内置同目录 `agy-feishu-hook.exe`。

### 首次启动自动完成的初始化动作

启动 `FeishuSyncAdmin.exe` 时，客户端会在毫秒级自动完成以下部署步骤：
1. 在 `127.0.0.1:18765` 启动本地安全桥接服务（支持在 `config.json` 中自定义 `bridge_port`）；
2. 自动生成仅当前用户可读写目录内的本地鉴权令牌 `%USERPROFILE%\.gemini\feishu_remote_sync\bridge.token`；
3. 自动将同目录的 `agy-feishu-hook.exe`（若旧进程正在占用会自动重命名热替换）、`plugin.json`、`hooks.json` 与 `skills/feishu-sync/SKILL.md` 安装至 Antigravity 全局插件目录 `%USERPROFILE%\.gemini\config\plugins\feishu-remote-sync\`；
4. 开启「防 Windows 自动睡眠」（默认启用，支持正常 `Win+L` 锁屏息屏，避免休眠断网）。

---

## 三、飞书开放平台机器人配置（5 分钟）

> [!IMPORTANT]
> **顺序很关键**：第 2 步必须先在桌面客户端填凭证并点「保存并连接」使长连接在线，第 3 步飞书后台校验长连接时才能保存成功。

### 步骤 1：创建企业自建应用并开通 4 个权限

1. 登录飞书开放平台 [https://open.feishu.cn/app](https://open.feishu.cn/app)，点击 **「创建企业自建应用」**（如命名：`Antigravity 远程协作`）。
2. 在左侧 **「添加应用能力」** 中添加 **「机器人」**。
3. 在左侧 **「权限管理」** 中搜索并开通以下 **4 个应用身份权限**（桌面客户端「飞书机器人配置」页支持点击一键复制）：
   - `im:message`（获取与发送单聊、群组消息）
   - `im:message.p2p_msg:readonly`（读取用户发给机器人的单聊消息）
   - `im:message:send_as_bot`（以应用身份发消息与卡片）
   - `im:resource`（获取用户发送的图片资源，用于手机发截图给 AI 看图）
4. 在 **「凭证与基础信息」** 中复制 `App ID`（`cli_...`）与 `App Secret`。

### 步骤 2：在桌面客户端填入凭证并建立长连接

1. 打开 `FeishuSyncAdmin.exe` → 左侧进入 **「飞书机器人配置」**；
2. 粘贴 `App ID` 与 `App Secret`（可选填写首次绑定配对码与手机续接默认模型，推荐 `Pro`）；
3. 点击 **「保存并连接飞书长连接」**，确认左下角状态变为绿色 **「长连接在线」**。

### 步骤 3：配置长连接事件订阅与卡片回调并发布版本

回到飞书开放平台后台：
1. **事件与回调 → 事件配置**：
   - 订阅方式选择 **「使用长连接接收事件」** 并保存；
   - 点击 **「添加事件」**，订阅 **`im.message.receive_v1`**（接收消息）。
2. **事件与回调 → 回调配置**：
   - 订阅方式选择 **「使用长连接接收回调」** 并保存；
   - 点击 **「添加回调」**，订阅 **`card.action.trigger`**（卡片回传交互）。
3. **版本管理与发布**：
   - 点击 **「创建版本」**（如 `1.0.0`），填写更新说明并提交发布（个人/团队自建应用一般免审即时生效）。

### 步骤 4：手机飞书绑定与系统保活建议

1. 在安卓/iOS 飞书搜索你的机器人名称，发送一句任意文字（如 `你好`；若桌面端设置了配对码则发送 `/bind 你的配对码`）；
2. 收到 **「🤖 Antigravity 电脑 ⇄ 安卓飞书控制台」** 卡片即完成双向绑定；
3. **安卓手机建议**：在系统设置中为飞书开启「锁屏通知」「横幅通知」并将电池/省电策略设为「无限制」，确保息屏时能秒收推送。

---

## 四、目录结构、端口与安全基线

### 4.1 本地数据与日志目录

所有用户数据集中存放在独立目录 `%USERPROFILE%\.gemini\feishu_remote_sync\`（程序升级或重装时完全保留）：

| 文件 / 目录 | 用途 | 安全策略 |
| --- | --- | --- |
| `config.json` | 工作模式、绑定 ID、飞书凭证与更新配置 | `feishu_app_secret` 经 **Windows DPAPI** 当前用户加密存储（`dpapi:...`） |
| `ls_state.json` | Antigravity 本地会话接口连接信息 | `csrf_token` 经 **Windows DPAPI** 加密持久化，客户端重启自动保留 |
| `bridge.token` | 本地 HTTP 接口随机鉴权令牌 | 所有 `/api/*` 请求必须携带 `X-Bridge-Token` 请求头，未授权返回 `401` |
| `sessions.json` | 最近 36 条会话与卡片映射元数据 | 支撑重启后历史卡片续接与查看全文，不含敏感凭证 |
| `history.json` | 最近 80 条远程联动记录 | 桌面端总览页历史表格持久化数据源 |
| `logs/app.log` | 持久化运行与排障日志 | 单文件超 `2 MiB` 自动轮转（`.log.1` / `.log.2`，最多保留 3 份） |
| `images/` | 手机飞书发来的截图本地缓存 | 客户端启动时自动清理超过 **14 天** 的历史截图 |
| `updates/` | 在线自动更新断点下载与校验目录 | 完成 SHA-256 校验后原子落盘与解压安装 |

### 4.2 网络与安全隔离机制

- **本地仅监听环回网卡**：HTTP 服务绑定 `127.0.0.1:18765`，不暴露局域网与公网；
- **严格 CORS 与 CSP**：仅放行 Tauri/本地回环来源，拒绝外部网页跨域读取；Tauri WebView 启用严格内容安全策略（CSP）；
- **端口冲突检测**：`GET /health` 标识本应用身份，重复双击自动唤起已有窗口；若 `18765` 被第三方软件占用，直接弹出 Windows 错误提示窗引导修改 `bridge_port`。

---

## 五、二次开发构建与更新平台对接

如需自行从源码编译或接入自己的 `jygyt_web` 自动更新平台：

1. **开发工具链**：Node.js `22+`、Rust `stable`（MSVC 工具链）；
2. **接入 `jygyt_web`**：在根目录复制 `.env.publish.example` 为 `.env.publish` 填入服务地址与发布令牌，运行 `.\build-windows.ps1 -PackageFormat zip -Publish -Channel beta` 即可自动完成前端构建、32 项测试、Release 编译、打包与发布。

详细发版、灰度晋升与 CI/CD 流程请参阅：[更新与发版手册](./RELEASE_AND_UPDATE_GUIDE.md)。

---

## 六、部署自检清单

- [ ] 桌面端左下角显示 **「长连接在线」**，总览页显示 **「已绑定手机会话」** 与 **「全局钩子已就绪」**；
- [ ] 在总览页点击 **「发送手机测试卡片」**，手机飞书秒收控制面板卡片；
- [ ] 在 Antigravity 中对 AI 说「同步飞书状态」（或执行 `agy-feishu-hook.exe --sync-ls`），总览页「新会话续接」显示 **「已就绪」**；
- [ ] 在「系统与全局钩子」页已按需开启 **「防止自动睡眠」**、**「关闭窗口最小化到托盘」** 与 **「开机自动启动」**；
- [ ] 在「软件版本与在线自动更新」页点击 **「检查更新」** 能正常连通更新平台并返回当前版本状态。
