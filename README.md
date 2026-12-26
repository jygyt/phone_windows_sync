# Feishu Sync Admin — Antigravity 桌面客户端 (`Rust + React Shadcn Admin`)

基于 **Tauri 2 (纯 Rust 原生后端) + React 18 + Tailwind CSS (`Shadcn Admin` 风格管理界面)** 构建的 Windows 桌面联动客户端。

当你在电脑上运行 **Google Antigravity** 执行耗时任务或制定计划、人离开座位时，客户端通过**飞书官方 WebSocket 二进制长连接协议**将 AI 的最新进展、计划文档（Artifacts）或提问实时推送至你的**安卓手机飞书**：
- **纯原生独立 `.exe`**：无任何 Python / Node 运行时依赖，内存占用低，钩子冷启动 `< 3ms`。
- **免公网 IP / 免内网穿透 / 手机免挂代理**：电脑主动外连飞书官方长连接通道。
- **Shadcn Admin 控制台 + Windows 右下角系统托盘**：支持可视化保存凭证热重连、`Ctrl+K` 全局命令面板、暗黑/浅色主题切换、防系统休眠保活、开机自启与托盘右键一键切模式。

---

## 一、直接运行客户端

编译好的独立可执行文件位于 [`release/`](./release) 目录：
- 双击运行 **`release\FeishuSyncAdmin.exe`** 打开桌面客户端（启动时会自动将同目录的原生钩子 `agy-feishu-hook.exe` 安装到 Antigravity 全局插件目录 `~/.gemini/config/plugins/feishu-remote-sync`）。
- 关闭窗口默认自动缩入 **Windows 右下角系统托盘**后台常驻；双击托盘图标可重新唤出界面，右键托盘图标可快速切换「远程值守 / 仅通知 / 电脑前模式」或退出。

---

## 二、5 分钟飞书机器人配置步骤

1. **创建应用并获取凭证**
   - 打开 https://open.feishu.cn/app 创建 **企业自建应用**。
   - 在 **添加应用能力** 中添加 **「机器人」**。
   - 在 **权限管理** 搜索并开通以下 4 个应用权限（客户端「飞书机器人配置」页支持点击一键复制）：
     - `im:message`
     - `im:message.p2p_msg:readonly`
     - `im:message:send_as_bot`
     - `im:resource`（用于接收手机发送的截图图片）
2. **先在桌面客户端填入凭证并点击「保存并连接飞书长连接」**
   - 打开 `FeishuSyncAdmin.exe` → 左侧点击 **「飞书机器人配置」** → 粘贴 `App ID` 与 `App Secret` → 点击 **保存并连接**，看到左下角状态变为 **「长连接在线」**。
3. **在飞书后台开启长连接订阅并发布版本**
   - **事件与回调 → 事件配置**：选择 **「使用长连接接收事件」**，添加 `im.message.receive_v1`。
   - **事件与回调 → 回调配置**：选择 **「使用长连接接收回调」**，添加 `card.action.trigger`。
   - **版本管理与发布**：创建版本（如 `1.0.0`）并确认发布。
4. **安卓飞书发消息完成自动绑定**
   - 在安卓飞书搜索你的机器人名称，发送任意文字（如 `你好`），收到控制台卡片即完成双向绑定！
   - 建议在安卓系统设置中允许飞书锁屏/横幅通知并将省电策略设为无限制；电脑端客户端默认已开启「值守时防止 Windows 自动睡眠」（可正常 `Win+L` 锁屏息屏）。

---

## 三、安卓飞书端操作与口令速查

- **卡片内直接输入下阶段计划**：任务完成卡片（无论远程值守还是仅通知模式）均内置多行输入框与「🚀 按以上计划继续执行」提交按钮：
  - 若该任务仍在挂起等待中：立即将你填写的下阶段计划传回原会话继续执行（支持多个工作区并发独立等待，互不顶掉）；
  - 若原回合已结束（如仅通知模式、点过本轮结束或已超时）：自动调用 Antigravity 本地会话接口拉起新会话继续执行下阶段计划！
- **快捷按钮**：`✅ 直接批准并继续下一步` / `📄 发送完整回复与计划全文` / `⏸️ 本轮到此结束` / `💻 释放并切回电脑前模式`
- **聊天框打字 / 发截图 / 引用卡片回复**（兼容普通文本、多行富文本与图片截图）：
  - 直接发送手机截图（或图文混排）：客户端自动下载截图到本地，并附上路径提示电脑端 AI 用 `read_file` 看图定位问题；
  - 长按引用某张卡片回复，或发送 `@工作区名 下阶段计划`：精准路由至对应工作区；多工作区同时等待时自动防误发提示；
  - 若电脑正在等待确认：直接作为下一步指令回传继续执行，卡片原地更新为「已处理」状态并保留可折叠的原 AI 汇报摘要与「查看全文」按钮；
  - 若电脑已空闲结束：自动按配置的默认模型（可在桌面端配置 `Pro / Flash / 跟随原会话`）拉起新会话执行下阶段计划；若仍在运行途中则按工作区隔离存入**下一步指令队列**（支持 `/queue 工作区 指令`，发 `/clear` 可取消）。
- **常用口令**：`/status`（控制面板，含目标工作区下拉框）、`/running`（查询实时运行进度）、`/cancel [工作区]`（远程安全刹停）、`/list`（全部挂起/排队/最近工作区）、`/plan`（查看计划文档全文）、`/full`（查看回复全文）、`/remote`（远程值守）、`/notify`（仅通知）、`/pc`（切回电脑前）、`/guard on` 或 `/guard off`（开关终端命令手机审批）。

---

## 四、正式发版与接入 `jygyt_web` 自动更新平台

> 📖 **完整发版、灰度晋升、CI 配置、用户升级与故障排查手册**请查阅：[`docs/RELEASE_AND_UPDATE_GUIDE.md`](./docs/RELEASE_AND_UPDATE_GUIDE.md)

本客户端已完整接入 `jygyt_web` 通用 App 自动更新协议（支持 `ETag`/`304` 省流、`Range` 断点续传、防 `https → http` 降级重定向、强制 `SHA-256` 校验，以及 `.zip` 便携静默替换与 `.exe`/`.msi` 安装器双形态升级）：

1. **在 `jygyt_web` 后台创建软件**：
   - 登录 `jygyt_web` 管理后台 →「软件发布管理」→ 新建软件，设置 `slug` 为 `feishu-sync-admin`（可自定义）。
   - 前往「系统设置 → 安全与会话 → 发布令牌」，创建绑定该软件的发布令牌（`jyg_pub_...`）。
2. **配置本地发版文件 `.env.publish`**（已加入 `.gitignore`，切勿提交）：
   ```powershell
   Copy-Item .env.publish.example .env.publish
   # 填入 FEISHU_SYNC_UPDATE_BASE_URL / FEISHU_SYNC_UPDATE_APP_SLUG / FEISHU_SYNC_PUBLISH_TOKEN
   ```
3. **一键构建、打包与发布**：
   ```powershell
   # 仅构建并打出绿色 .zip 包（含 FeishuSyncAdmin.exe + agy-feishu-hook.exe）
   .\build-windows.ps1 -PackageFormat zip

   # 构建并推送到 jygyt_web beta 通道（验证无误后在后台一键晋升 stable）
   .\build-windows.ps1 -PackageFormat zip -Publish -Channel beta -Changelog "v1.0.0 正式版发布"

   # 同时构建绿色 .zip 与 Tauri NSIS Windows 安装器（.exe）
   .\build-windows.ps1 -PackageFormat both -Publish -Channel beta
   ```
4. **客户端内自动更新**：
   - 启动 5 秒后及每 6 小时自动静默检查更新，也可在左侧 **「系统与全局钩子」→「软件版本与在线自动更新」** 或按 `Ctrl+K` 搜索「检查软件新版本」手动检查、切换 `stable`/`beta` 通道、查看更新日志并一键校验安装重启。
   - **安全基线**：`App Secret` 在 Windows 磁盘上自动经 **Windows DPAPI** 加密存储；本地 `127.0.0.1:18765` 接口启用 `X-Bridge-Token` 鉴权（令牌存于 `~/.gemini/feishu_remote_sync/bridge.token`）与严格本地 CORS；运行日志自动轮转保存至 `~/.gemini/feishu_remote_sync/logs/app.log`，旧手机截图 14 天自动清理。

## 五、本地二次开发与手动编译

> 若本机全局默认 Node 为旧版（如 v14），构建前端时局部指定 `nvm` 中的 Node 22 即可，无需改动全局默认版本：

```powershell
$env:PATH = "C:\Program1\nvm\v22.19.0;$env:PATH"
npm run build
cd src-tauri
cargo test
cargo build --release --bins
```
