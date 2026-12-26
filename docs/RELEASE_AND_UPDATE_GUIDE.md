# Feishu Sync Admin 发版与在线自动更新手册

> 文档导航：[README](../README.md) · [部署文档](./DEPLOYMENT_GUIDE.md) · [系统说明文档](./SYSTEM_OVERVIEW.md) · [使用说明（含截图）](./USER_GUIDE.md) · **更新与发版手册**

本手册面向 **项目维护者（发版/灰度/回滚）** 与 **桌面端用户（在线升级/排障）**，完整记录如何基于 `jygyt_web` 通用更新平台完成 Windows 桌面端的打包、发布、灰度验证、正式晋升与客户端自动更新。

---

## 一、核心架构与版本规则

### 1.1 更新链路总览

```mermaid
flowchart LR
    A["本地 / CI 执行 build-windows.ps1"] -->|"tsc + vite + cargo test + release"| B["生成绿色 .zip / NSIS .exe\n计算 SHA-256"]
    B -->|"POST /api/publish/software/{slug}/releases\n(Bearer Publish Token)"| C["jygyt_web 更新平台\nbeta 通道"]
    C -->|"测试机切 Beta 通道实测升级重启"| D{"验证通过?"}
    D -->|"通过"| E["后台一键晋升 stable 正式通道\n/software/{slug} 对外开放"]
    D -->|"异常"| F["后台暂停推送或删除版本\n修复后递增版本号重发"]
    E -->|"客户端定时/手动 check-update\nETag 304 + Range 206 + SHA-256"| G["用户端自动校验并静默替换重启"]
```

### 1.2 版本号统一与 `versionCode` 编码规范

每次发版前，**必须同步修改以下 3 处版本号为完全一致的语义化版本（`major.minor.patch`）**：

| 文件 | 字段 | 示例 |
| --- | --- | --- |
| `src-tauri/Cargo.toml` | `[package] version` | `"1.1.0"` |
| `src-tauri/tauri.conf.json` | `"version"` | `"1.1.0"` |
| `package.json` | `"version"` | `"1.1.0"` |

> [!IMPORTANT]
> `build-windows.ps1` 与客户端 Rust 代码（`updater.rs`）会自动按 `major * 10000 + minor * 100 + patch` 计算整型 `versionCode`：
> - `1.0.0` → `10000`
> - `1.0.1` → `10001`
> - `1.1.0` → `10100`
> - `2.0.0` → `20000`
>
> `jygyt_web` 会拒绝同一 `(platform, arch, channel)` 槽位下重复的 `versionCode`，且次版本号与修订号每段不得超过 `99`。

---

## 二、首次接入 `jygyt_web` 平台配置（仅需一次）

### 2.1 在 `jygyt_web` 后台建档与签发令牌

1. 登录 `jygyt_web` 管理后台 `/admin/`。
2. 进入 **「软件发布管理」→「新建软件」**：
   - 软件标识 `slug`：`feishu-sync-admin`（与客户端默认 `slug` 保持一致，如自定义需同步修改 `.env.publish`）。
   - 开启 **「公开可见」**，填写软件简介、图标与仓库链接。
3. 进入 **「系统设置 → 安全与会话 → CI / 脚本发布令牌」**：
   - 新建令牌，作用域绑定为 **`feishu-sync-admin`**（最小权限原则），设置合理有效期（如 365 天）。
   - **立即复制明文令牌（`jyg_pub_...`）**，页面关闭后将不再展示明文。

### 2.2 配置本地发版文件 `.env.publish`

在仓库根目录复制模板：

```powershell
Copy-Item .env.publish.example .env.publish
```

编辑 `.env.publish` 填入真实服务地址与发布令牌：

```ini
FEISHU_SYNC_UPDATE_BASE_URL=https://your-jygyt-domain.example.com
FEISHU_SYNC_UPDATE_APP_SLUG=feishu-sync-admin
FEISHU_SYNC_PUBLISH_URL=
FEISHU_SYNC_PUBLISH_TOKEN=jyg_pub_xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx
```

> [!CAUTION]
> `.env.publish` 已在 `.gitignore` 中排除，**严禁提交到 Git 仓库或在群聊/工单中明文传播**。若令牌不慎泄露，请立即在 `jygyt_web` 后台吊销并重新签发。

---

## 三、维护者发版 SOP（标准发布流程）

### 3.1 修改版本号并准备更新日志

1. 同步更新 `src-tauri/Cargo.toml`、`src-tauri/tauri.conf.json`、`package.json` 的 `version`。
2. 准备清晰的中文更新日志（可直接通过 `-Changelog` 传参，或写入 `changelog.txt` 用 `-ChangelogFile` 传入）。

### 3.2 一键构建、测试与推送至 `beta` 通道

**场景 A：正式 HTTPS 更新平台（推荐生产配置）**

```powershell
# 1. 仅本地构建、跑全量测试并打包绿色 .zip（不上传）
.\build-windows.ps1 -PackageFormat zip

# 2. 构建并推送绿色 .zip 到 jygyt_web 的 beta 通道
.\build-windows.ps1 -PackageFormat zip -Publish -Channel beta -Changelog "新增 xxx 功能，修复 yyy 问题"

# 3. 使用文件传入多行更新日志
.\build-windows.ps1 -PackageFormat zip -Publish -Channel beta -ChangelogFile .\changelog.txt
```

**场景 B：内网/IP 纯 HTTP 测试或临时环境**

若 `jygyt_web` 暂未配置 HTTPS 证书（地址为 `http://...`），发布与编译时**必须**显式附带 `-AllowHttpUpdate`（脚本会将允许 HTTP 更新开关编译进客户端；一旦平台切换 HTTPS，务必去掉该开关重新编译发布）：

```powershell
.\build-windows.ps1 -PackageFormat zip -AllowHttpUpdate -Publish -Channel beta -Changelog "v1.1.0 迭代更新"
```

**场景 C：同时打出绿色 `.zip` + Windows NSIS 安装器（`.exe`）**

```powershell
.\build-windows.ps1 -PackageFormat both -Publish -Channel beta -Changelog "v1.1.0 正式版"
```

**场景 D：发布安全修复或强制升级版本**

```powershell
# 标记当前版本为强制更新，并要求低于 build 10100 的所有旧版本必须升级
.\build-windows.ps1 -PackageFormat zip -Publish -Channel beta -ForceUpdate -MinSupportedCode 10100 -Changelog "安全修复，需强制升级"
```

> [!TIP]
> `build-windows.ps1` 在执行 `-Publish` 时会自动执行以下校验：
> 1. 运行 `npx tsc --noEmit`、`npm run build`、`cargo test` 全量测试（可用 `-SkipTests` 跳过，正式发版不建议跳过）；
> 2. 将 `FEISHU_SYNC_UPDATE_BASE_URL` 与 `FEISHU_SYNC_UPDATE_APP_SLUG` 嵌入二进制作为默认更新地址；
> 3. 打包后计算本地 SHA-256，上传完毕后强比对服务端返回的 `data.sha256`，不一致直接报错中止。

### 3.3 Beta 真机灰度验收

在自己电脑的独立目录（如 `%LOCALAPPDATA%\FeishuSyncAdmin\`）打开旧版客户端：
1. 进入 **「系统与全局钩子」→「软件版本与在线自动更新」**；
2. 将更新通道切至 **`Beta（内测通道）`** 并保存；
3. 点击 **「检查更新」→「下载并校验更新包」→「立即安装并重启」**；
4. 确认重启后版本号变为新版本、飞书长连接自动上线、原有配置与 `App Secret` 完整保留、Antigravity 全局钩子同步更新至新版。

### 3.4 后台一键晋升 `stable` 正式版

确认 Beta 实机无误后，登录 `jygyt_web` 后台 `/admin/`：
1. 进入 **「软件发布管理」→「Feishu Sync Admin」→「安装包」**；
2. 找到刚验证通过的 `beta` 版本，点击 **「晋升正式版」**；
3. 晋升后该版本会原子移入 `stable` 通道并自动开启推送，公开下载页 `/software/feishu-sync-admin` 立即展示最新正式包，所有处于 `Stable` 通道的客户端会在下次自动检查（或手动检查）时收到更新。

### 3.5 线上问题紧急止损与回滚

- **立即止损**：在 `jygyt_web` 后台对该版本点击 **「暂停推送」**（将 `updateEnabled` 置为 `false`），客户端下一次 `check-update` 立即停止下发该问题版本。
- **修复覆盖**：不要直接用旧版本号覆盖，应修复问题后递增版本号（例如 `1.1.0 → 1.1.1`），重走 `beta` 验收再晋升 `stable`；若问题版本存在严重隐患，发布修复版时附带 `-ForceUpdate` 强制已升级用户立即迁出。

---

## 四、GitHub Actions 自动发版（可选 CI 流程）

仓库已内置 [.github/workflows/release.yml](../.github/workflows/release.yml)，支持在 GitHub `windows-latest` 托管 Runner 上自动完成构建、单测、双形态打包（`.zip` + NSIS `.exe`）、上传 `jygyt_web` 以及创建 GitHub Release。

1. 在 GitHub 仓库 **Settings → Secrets and variables → Actions** 配置以下 Secrets：
   - `FEISHU_SYNC_UPDATE_BASE_URL`：`jygyt_web` 正式 HTTPS 域名
   - `FEISHU_SYNC_UPDATE_APP_SLUG`：`feishu-sync-admin`（留空默认即此值）
   - `FEISHU_SYNC_PUBLISH_URL`：可选，与上面相同可留空
   - `FEISHU_SYNC_PUBLISH_TOKEN`：`jygyt_web` 专用发布令牌（`jyg_pub_...`）
2. 推送版本 Tag 即可自动触发发版：
   ```powershell
   git tag v1.1.0
   git push origin v1.1.0
   ```
   或在 GitHub Actions 页面通过 **Run workflow** 手动触发并选择目标通道。

---

## 五、最终用户升级指南

### 5.1 首次安装建议

- 从 `jygyt_web` 软件下载页 `/software/feishu-sync-admin` 下载最新 Windows 包：
  - **绿色 `.zip` 包**：解压到固定目录（推荐 `%LOCALAPPDATA%\FeishuSyncAdmin\`，切勿直接在临时解压目录里运行），双击 `FeishuSyncAdmin.exe` 即可启动；启动时会自动把同目录下的 `agy-feishu-hook.exe` 安装到 Antigravity 全局插件目录 `~/.gemini/config/plugins/feishu-remote-sync`。
  - **NSIS `.exe` 安装包**：双击按中文安装向导完成安装即可。
- 建议在软件 **「系统与全局钩子」** 页面打开 **「开机自动启动并静默缩入托盘」** 与 **「值守时防止 Windows 自动睡眠断网」**。

### 5.2 在线自动更新操作

- **自动检查**：客户端在启动 5 秒后以及每隔 6 小时会自动静默检查一次更新（使用 `ETag / 304` 极低流量）。发现新版本时，总览页顶部会出现更新提示横幅，侧边栏「系统与全局钩子」会出现提醒圆点。
- **手动检查**：
  - 点击左侧 **「系统与全局钩子」→「检查更新」**；
  - 或在任意页面按 `Ctrl + K` 唤出命令面板，输入 **「检查软件新版本」**。
- **安全下载与一键升级**：
  1. 查看目标版本号、更新日志与 SHA-256 摘要；
  2. 点击 **「下载并校验更新包」**（支持中途取消与 HTTP `Range` 断点续传，下载完毕后自动执行流式 SHA-256 校验，校验不通过会自动删除异常文件）；
  3. 校验通过后点击 **「立即安装并重启」**：
     - 若为 `.zip` 包：客户端退出后由后台替换脚本在 2~3 秒内自动替换主程序与钩子程序并重新启动；
     - 若为 `.exe` / `.msi` 安装包：自动拉起安装向导并退出旧进程。
- **数据保留说明**：用户的配置、DPAPI 加密存储的飞书密钥、手机绑定关系、历史记录与日志全部存放在独立的用户数据目录 `%USERPROFILE%\.gemini\feishu_remote_sync\` 下，**升级不会丢失任何配置或绑定状态**。

---

## 六、常见问题排查（FAQ）

| 现象 / 报错 | 原因 | 解决方法 |
| --- | --- | --- |
| 检查更新报错：`生产环境仅允许使用 https:// 更新服务地址` | 客户端未开启 HTTP 允许开关，但配置了 `http://` 地址 | 正式环境请为 `jygyt_web` 配置 HTTPS 证书；内网临时测试需用 `.\build-windows.ps1 -AllowHttpUpdate` 重新构建客户端 |
| 推送报错：同槽位 `versionCode` 已存在 | 未递增版本号重复推送了同一构建号 | 同步递增 `Cargo.toml`、`tauri.conf.json`、`package.json` 的版本号后再发布 |
| 下载中断或报 `SHA-256 完整性校验失败` | 网络波动或远端包被中途替换 | 客户端会自动删除损坏文件；直接重点击「下载并校验更新包」即可，必要时可清空 `%USERPROFILE%\.gemini\feishu_remote_sync\updates\` 目录 |
| 重定向下载被安全拦截 | 外链重定向尝试从 `https://` 降级到 `http://` | 这是主动防中间人降级保护；请在 `jygyt_web` 确认外部直链全程使用 `https://` |
| 首次双击 `.exe` 弹出 Windows SmartScreen 拦截 | 安装包暂未购买商业 Authenticode 代码签名 | 点击弹窗中的 **「更多信息」→「仍要运行」** 即可 |
| 双击启动弹出「端口被占用」错误窗口 | 本地 `127.0.0.1:18765` 被其他软件占用 | 关闭占用进程，或编辑 `%USERPROFILE%\.gemini\feishu_remote_sync\config.json` 修改 `bridge_port` 后重启 |
| 需要排查运行或更新异常日志 | 桌面端为无控制台 GUI 程序 | 查看按 2 MiB 自动轮转的持久化日志文件：`%USERPROFILE%\.gemini\feishu_remote_sync\logs\app.log`（及 `.log.1` / `.log.2`） |
| 升级后在手机「仅通知模式」下提示未同步本地会话接口 | 重启了 Antigravity 导致本地语言服务端口与令牌变化 | 在 Antigravity 对话中让 AI 执行一次 `agy-feishu-hook.exe --sync-ls`（或说「同步飞书状态」），连接信息会经 DPAPI 加密持久化保存 |
