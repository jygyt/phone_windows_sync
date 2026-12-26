use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use reqwest::header::{ETAG, IF_NONE_MATCH, LOCATION, RANGE};
use reqwest::{redirect, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use url::Url;

const MAX_REDIRECT_HOPS: usize = 5;
const MAX_DOWNLOAD_BYTES: u64 = 550 * 1024 * 1024; // 550 MiB safety ceiling (jygyt_web cap is 512 MiB)
const MAX_ZIP_ENTRIES: usize = 250;
const MAX_ZIP_UNCOMPRESSED_BYTES: u64 = 600 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateConfig {
    pub base_url: String,
    pub slug: String,
    pub channel: String,
    pub allow_http: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckUpdateData {
    #[serde(default)]
    pub has_update: bool,
    #[serde(default)]
    pub force_update: bool,
    #[serde(default)]
    pub channel: String,
    #[serde(default)]
    pub latest_version: Option<String>,
    #[serde(default)]
    pub version_code: Option<i32>,
    #[serde(default)]
    pub min_supported_code: Option<i32>,
    #[serde(default)]
    pub platform: Option<String>,
    #[serde(default)]
    pub arch: Option<String>,
    #[serde(default)]
    pub release_id: Option<i64>,
    #[serde(default)]
    pub file_name: Option<String>,
    #[serde(default)]
    pub file_size: Option<i64>,
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub changelog: Option<String>,
    #[serde(default)]
    pub download_path: Option<String>,
    #[serde(default)]
    pub published_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateStateSnapshot {
    pub status: String, // idle | checking | up_to_date | available | downloading | verifying | ready | installing | error
    pub current_version: String,
    pub current_version_code: i32,
    pub current_arch: String,
    pub message: String,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub percent: f64,
    pub downloaded_path: Option<String>,
    pub release: Option<CheckUpdateData>,
}

impl Default for UpdateStateSnapshot {
    fn default() -> Self {
        Self {
            status: "idle".to_string(),
            current_version: current_app_version().to_string(),
            current_version_code: current_version_code(),
            current_arch: current_arch().to_string(),
            message: String::new(),
            downloaded_bytes: 0,
            total_bytes: 0,
            percent: 0.0,
            downloaded_path: None,
            release: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedCheckEntry {
    cache_key: String,
    etag: String,
    data: CheckUpdateData,
}

pub fn current_app_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Encodes semantic version `major.minor.patch` as `major * 10000 + minor * 100 + patch`,
/// matching jygyt_web's recommended monotonically increasing integer `versionCode` convention.
pub fn parse_semver_version_code(ver: &str) -> i32 {
    let trimmed = ver
        .trim()
        .trim_start_matches('v')
        .trim_start_matches('V');
    let core = trimmed
        .split(['-', '+'])
        .next()
        .unwrap_or(trimmed);
    let mut parts = core.split('.');
    let major = parts
        .next()
        .and_then(|p| p.parse::<i32>().ok())
        .unwrap_or(0)
        .max(0);
    let minor = parts
        .next()
        .and_then(|p| p.parse::<i32>().ok())
        .unwrap_or(0)
        .clamp(0, 99);
    let patch = parts
        .next()
        .and_then(|p| p.parse::<i32>().ok())
        .unwrap_or(0)
        .clamp(0, 99);
    let code = major * 10000 + minor * 100 + patch;
    code.max(1)
}

pub fn current_version_code() -> i32 {
    parse_semver_version_code(current_app_version())
}

pub fn current_arch() -> &'static str {
    match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86" => "x86",
        _ => "x64",
    }
}

pub fn compile_allow_http_update() -> bool {
    option_env!("FEISHU_SYNC_ALLOW_HTTP_UPDATE")
        .or(option_env!("ALLOW_HTTP_UPDATE"))
        .map(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes"
            )
        })
        .unwrap_or(cfg!(debug_assertions))
}

fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn sanitize_file_name(name: &str, release_id: i64) -> String {
    let base = Path::new(name)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .trim();
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        format!("update_{}.zip", release_id)
    } else {
        cleaned
    }
}

/// Validates a redirect hop per jygyt_web §3.3 security policy:
/// strictly forbids `https://` -> `http://` protocol downgrade and blocks non-HTTP(S) schemes.
pub fn validate_redirect_hop(
    current_url: &str,
    location: &str,
    allow_http: bool,
) -> Result<Url, String> {
    let current = Url::parse(current_url)
        .map_err(|e| format!("当前下载 URL 非法: {}", e))?;
    let next = current
        .join(location.trim())
        .map_err(|e| format!("重定向 Location 非法: {}", e))?;

    match next.scheme() {
        "https" => Ok(next),
        "http" => {
            if current.scheme().eq_ignore_ascii_case("https") {
                return Err(format!(
                    "安全拦截：禁止从 HTTPS 降级重定向至明文 HTTP ({})",
                    next
                ));
            }
            if !allow_http {
                return Err(format!(
                    "安全拦截：生产环境禁止访问非 HTTPS 下载地址 ({})",
                    next
                ));
            }
            Ok(next)
        }
        other => Err(format!("安全拦截：不支持的重定向协议 '{}'", other)),
    }
}

fn validate_base_url(base_url: &str, allow_http: bool) -> Result<Url, String> {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err("尚未配置 jygyt_web 更新服务地址".to_string());
    }
    let parsed = Url::parse(trimmed).map_err(|e| format!("更新服务地址格式无效: {}", e))?;
    if parsed.host_str().unwrap_or("").is_empty() {
        return Err("更新服务地址缺少有效主机名".to_string());
    }
    match parsed.scheme() {
        "https" => Ok(parsed),
        "http" if allow_http => Ok(parsed),
        "http" => Err("生产环境仅允许使用 https:// 更新服务地址".to_string()),
        s => Err(format!("不支持的更新服务协议: {}", s)),
    }
}

pub fn compute_file_sha256(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|e| format!("无法读取待校验文件: {}", e))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("读取待校验文件失败: {}", e))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{:02x}", b);
    }
    Ok(hex)
}

/// Extracts a verified portable `.zip` update archive with strict Zip-Slip traversal protection
/// and decompression bomb limits.
pub fn extract_zip_safely(zip_path: &Path, dest_dir: &Path) -> Result<(), String> {
    if dest_dir.exists() {
        let _ = fs::remove_dir_all(dest_dir);
    }
    fs::create_dir_all(dest_dir).map_err(|e| format!("创建解压目录失败: {}", e))?;

    let file = File::open(zip_path).map_err(|e| format!("打开更新压缩包失败: {}", e))?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|e| format!("无效的 ZIP 压缩包: {}", e))?;

    if archive.len() > MAX_ZIP_ENTRIES {
        return Err(format!("压缩包条目数过多（>{}），已中止解压", MAX_ZIP_ENTRIES));
    }

    let mut total_uncompressed: u64 = 0;
    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| format!("读取压缩包条目失败: {}", e))?;
        let Some(safe_rel) = entry.enclosed_name() else {
            return Err(format!(
                "安全拦截：压缩包包含非法路径穿越条目 '{}'",
                entry.name()
            ));
        };
        let out_path = dest_dir.join(safe_rel);
        if entry.is_dir() {
            fs::create_dir_all(&out_path).map_err(|e| format!("创建目录失败: {}", e))?;
            continue;
        }
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("创建父目录失败: {}", e))?;
        }
        let mut out_file = File::create(&out_path).map_err(|e| format!("创建文件失败: {}", e))?;
        let mut buf = [0u8; 32 * 1024];
        loop {
            let n = entry
                .read(&mut buf)
                .map_err(|e| format!("解压读取失败: {}", e))?;
            if n == 0 {
                break;
            }
            total_uncompressed = total_uncompressed.saturating_add(n as u64);
            if total_uncompressed > MAX_ZIP_UNCOMPRESSED_BYTES {
                return Err("压缩包解压体积超过安全上限，已中止".to_string());
            }
            out_file
                .write_all(&buf[..n])
                .map_err(|e| format!("写入解压文件失败: {}", e))?;
        }
    }
    Ok(())
}

fn find_file_recursive(root: &Path, target_lower: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(root).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            if let Some(found) = find_file_recursive(&p, target_lower) {
                return Some(found);
            }
        } else if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
            if name.eq_ignore_ascii_case(target_lower) {
                return Some(p);
            }
        }
    }
    None
}

/// Launches the verified update artifact (supports both `.exe`/`.msi` installers AND portable `.zip`
/// silent in-place self-replacement). Caller should exit the desktop app cleanly upon `Ok`.
pub fn launch_verified_update(
    artifact_path: &Path,
    current_exe: &Path,
    data_dir: &Path,
    release_id: i64,
) -> Result<String, String> {
    if !artifact_path.is_file() {
        return Err("未找到已校验的安装包文件".to_string());
    }
    let ext = artifact_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    match ext.as_str() {
        "exe" => {
            std::process::Command::new(artifact_path)
                .spawn()
                .map_err(|e| format!("启动 Windows 安装程序失败: {}", e))?;
            Ok("已启动新版安装向导，当前程序即将自动退出完成升级".to_string())
        }
        "msi" => {
            std::process::Command::new("msiexec.exe")
                .arg("/i")
                .arg(artifact_path)
                .spawn()
                .map_err(|e| format!("启动 MSI 安装程序失败: {}", e))?;
            Ok("已启动 MSI 安装程序，当前程序即将自动退出完成升级".to_string())
        }
        "zip" => {
            let updates_dir = data_dir.join("updates");
            let staging_dir = updates_dir.join(format!("staging_{}", release_id));
            extract_zip_safely(artifact_path, &staging_dir)?;

            let new_main = find_file_recursive(&staging_dir, "FeishuSyncAdmin.exe")
                .or_else(|| find_file_recursive(&staging_dir, "feishu-sync-client.exe"))
                .ok_or_else(|| {
                    "更新压缩包中未找到 FeishuSyncAdmin.exe 主程序，已取消替换".to_string()
                })?;
            let new_hook = find_file_recursive(&staging_dir, "agy-feishu-hook.exe");

            let install_dir = current_exe
                .parent()
                .ok_or_else(|| "无法解析当前程序安装目录".to_string())?;
            let target_main = current_exe.to_path_buf();
            let target_hook = install_dir.join("agy-feishu-hook.exe");
            let pid = std::process::id();

            let escape_ps = |p: &Path| -> String { p.to_string_lossy().replace('\'', "''") };
            let hook_block = if let Some(nh) = new_hook {
                format!(
                    r#"
$newHook = '{}'
$dstHook = '{}'
if (Test-Path -LiteralPath $newHook) {{
  try {{
    Copy-Item -LiteralPath $newHook -Destination $dstHook -Force
  }} catch {{
    $oldHook = "$dstHook.old"
    if (Test-Path -LiteralPath $oldHook) {{ Remove-Item -LiteralPath $oldHook -Force -ErrorAction SilentlyContinue }}
    if (Test-Path -LiteralPath $dstHook) {{ Rename-Item -LiteralPath $dstHook -NewName (Split-Path -Leaf $oldHook) -Force -ErrorAction SilentlyContinue }}
    Copy-Item -LiteralPath $newHook -Destination $dstHook -Force -ErrorAction SilentlyContinue
  }}
}}
"#,
                    escape_ps(&nh),
                    escape_ps(&target_hook)
                )
            } else {
                String::new()
            };

            let script = format!(
                r#"$ErrorActionPreference = 'SilentlyContinue'
$pidToWait = {pid}
for ($i = 0; $i -lt 60; $i++) {{
  if (-not (Get-Process -Id $pidToWait -ErrorAction SilentlyContinue)) {{ break }}
  Start-Sleep -Milliseconds 300
}}
Start-Sleep -Milliseconds 400
$srcMain = '{src_main}'
$dstMain = '{dst_main}'
$copied = $false
for ($try = 0; $try -lt 10; $try++) {{
  try {{
    Copy-Item -LiteralPath $srcMain -Destination $dstMain -Force -ErrorAction Stop
    $copied = $true
    break
  }} catch {{
    Start-Sleep -Milliseconds 400
  }}
}}
{hook_block}
if ($copied) {{
  Start-Process -FilePath $dstMain
}}
Remove-Item -LiteralPath '{staging}' -Recurse -Force -ErrorAction SilentlyContinue
"#,
                pid = pid,
                src_main = escape_ps(&new_main),
                dst_main = escape_ps(&target_main),
                hook_block = hook_block,
                staging = escape_ps(&staging_dir),
            );

            let script_path = updates_dir.join(format!("apply_update_{}.ps1", release_id));
            fs::write(&script_path, script)
                .map_err(|e| format!("写入自动更新脚本失败: {}", e))?;

            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                std::process::Command::new("powershell.exe")
                    .args([
                        "-NoProfile",
                        "-WindowStyle",
                        "Hidden",
                        "-ExecutionPolicy",
                        "Bypass",
                        "-File",
                    ])
                    .arg(&script_path)
                    .creation_flags(CREATE_NO_WINDOW)
                    .spawn()
                    .map_err(|e| format!("拉起自更新替换进程失败: {}", e))?;
            }
            #[cfg(not(windows))]
            {
                let _ = script_path;
            }
            Ok("已启动自动替换脚本，软件即将重启至最新版本".to_string())
        }
        other => Err(format!("暂不支持自动安装的包格式: .{}", other)),
    }
}

pub struct UpdateClient {
    data_dir: PathBuf,
    http_meta: reqwest::Client,
    http_download: reqwest::Client,
}

impl UpdateClient {
    pub fn new(data_dir: PathBuf) -> Self {
        let http_meta = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .unwrap_or_default();
        let http_download = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .redirect(redirect::Policy::none())
            .build()
            .unwrap_or_default();
        Self {
            data_dir,
            http_meta,
            http_download,
        }
    }

    fn cache_path(&self) -> PathBuf {
        self.data_dir.join("update_cache.json")
    }

    fn load_cache(&self) -> Option<CachedCheckEntry> {
        let raw = fs::read_to_string(self.cache_path()).ok()?;
        serde_json::from_str::<CachedCheckEntry>(&raw).ok()
    }

    fn save_cache(&self, entry: &CachedCheckEntry) {
        let _ = fs::create_dir_all(&self.data_dir);
        if let Ok(text) = serde_json::to_string_pretty(entry) {
            let tmp = self.cache_path().with_extension("json.tmp");
            if fs::write(&tmp, text).is_ok() {
                let _ = fs::rename(&tmp, self.cache_path());
            }
        }
    }

    pub async fn check_update(
        &self,
        cfg: &UpdateConfig,
        current_code: i32,
        arch: &str,
    ) -> Result<CheckUpdateData, String> {
        let base = validate_base_url(&cfg.base_url, cfg.allow_http)?;
        let slug = cfg.slug.trim();
        if slug.is_empty() {
            return Err("更新应用标识（slug）不能为空".to_string());
        }
        let channel = match cfg.channel.trim().to_ascii_lowercase().as_str() {
            "beta" => "beta",
            _ => "stable",
        };
        if current_code <= 0 {
            return Err("当前 versionCode 必须为正整数".to_string());
        }

        let mut url = base;
        {
            let mut segs = url
                .path_segments_mut()
                .map_err(|_| "更新服务地址无法拼接路径".to_string())?;
            segs.pop_if_empty();
            segs.extend(["api", "public", "software", slug, "check-update"]);
        }
        url.query_pairs_mut()
            .append_pair("platform", "windows")
            .append_pair("versionCode", &current_code.to_string())
            .append_pair("arch", arch)
            .append_pair("channel", channel);

        let cache_key = url.to_string();
        let cached = self.load_cache().filter(|c| c.cache_key == cache_key);

        let mut req = self.http_meta.get(url.as_str());
        if let Some(ref c) = cached {
            if !c.etag.trim().is_empty() {
                req = req.header(IF_NONE_MATCH, c.etag.trim());
            }
        }

        let resp = req
            .send()
            .await
            .map_err(|e| format!("连接更新服务器失败: {}", e))?;

        if resp.status() == StatusCode::NOT_MODIFIED {
            if let Some(c) = cached {
                return Ok(c.data);
            }
            return Err("更新服务器返回 304 但本地无缓存，请重试".to_string());
        }

        let status = resp.status();
        let etag = resp
            .headers()
            .get(ETAG)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let body_text = resp
            .text()
            .await
            .map_err(|e| format!("读取更新响应失败: {}", e))?;

        if !status.is_success() {
            if let Ok(v) = serde_json::from_str::<Value>(&body_text) {
                if let Some(msg) = v.get("message").and_then(|m| m.as_str()) {
                    return Err(format!("检查更新失败 (HTTP {}): {}", status.as_u16(), msg));
                }
            }
            return Err(format!("检查更新失败 (HTTP {}): {}", status.as_u16(), body_text));
        }

        let envelope: Value = serde_json::from_str(&body_text)
            .map_err(|e| format!("解析更新响应 JSON 失败: {}", e))?;
        let code = envelope.get("code").and_then(|c| c.as_i64()).unwrap_or(-1);
        if code != 0 {
            let msg = envelope
                .get("message")
                .and_then(|m| m.as_str())
                .unwrap_or("未知错误");
            return Err(format!("更新接口返回错误 (code={}): {}", code, msg));
        }

        let data_val = envelope
            .get("data")
            .cloned()
            .ok_or_else(|| "更新响应缺少 data 字段".to_string())?;
        let data: CheckUpdateData = serde_json::from_value(data_val)
            .map_err(|e| format!("解析更新元数据失败: {}", e))?;

        if !etag.is_empty() {
            self.save_cache(&CachedCheckEntry {
                cache_key,
                etag,
                data: data.clone(),
            });
        }
        Ok(data)
    }

    pub async fn download_and_verify<F>(
        &self,
        cfg: &UpdateConfig,
        release: &CheckUpdateData,
        cancel: Arc<AtomicBool>,
        mut on_progress: F,
    ) -> Result<PathBuf, String>
    where
        F: FnMut(u64, u64),
    {
        let base = validate_base_url(&cfg.base_url, cfg.allow_http)?;
        let release_id = release
            .release_id
            .ok_or_else(|| "更新元数据缺少 releaseId".to_string())?;
        let download_path = release
            .download_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "更新元数据缺少 downloadPath".to_string())?;
        let expected_sha = release
            .sha256
            .as_deref()
            .map(str::trim)
            .filter(|s| is_valid_sha256_hex(s))
            .ok_or_else(|| "安全拦截：更新元数据缺少合法 64 位 SHA-256 校验值".to_string())?
            .to_ascii_lowercase();

        let file_name = sanitize_file_name(
            release.file_name.as_deref().unwrap_or("update.zip"),
            release_id,
        );
        let updates_dir = self.data_dir.join("updates");
        fs::create_dir_all(&updates_dir).map_err(|e| format!("创建更新目录失败: {}", e))?;

        let final_path = updates_dir.join(format!("{}_{}", release_id, file_name));
        let part_path = updates_dir.join(format!("{}_{}.part", release_id, file_name));

        // Reuse already downloaded & verified artifact if present
        if final_path.is_file() {
            if let Ok(existing_hash) = compute_file_sha256(&final_path) {
                if existing_hash == expected_sha {
                    let size = fs::metadata(&final_path).map(|m| m.len()).unwrap_or(0);
                    on_progress(size, size);
                    return Ok(final_path);
                }
            }
            let _ = fs::remove_file(&final_path);
        }

        let initial_url = base
            .join(download_path)
            .map_err(|e| format!("拼接下载地址失败: {}", e))?;

        let expected_total_hint = release.file_size.unwrap_or(0).max(0) as u64;

        'download_attempt: for attempt in 0..2 {
            let existing_len = fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0);
            let mut current_url = initial_url.clone();
            let mut final_resp = None;

            for _hop in 0..=MAX_REDIRECT_HOPS {
                if cancel.load(Ordering::Relaxed) {
                    return Err("已取消下载".to_string());
                }
                let mut req = self.http_download.get(current_url.as_str());
                if existing_len > 0 {
                    req = req.header(RANGE, format!("bytes={}-", existing_len));
                }
                let resp = req
                    .send()
                    .await
                    .map_err(|e| format!("下载更新包网络错误: {}", e))?;
                let status = resp.status();
                if matches!(
                    status,
                    StatusCode::MOVED_PERMANENTLY
                        | StatusCode::FOUND
                        | StatusCode::SEE_OTHER
                        | StatusCode::TEMPORARY_REDIRECT
                        | StatusCode::PERMANENT_REDIRECT
                ) {
                    let loc = resp
                        .headers()
                        .get(LOCATION)
                        .and_then(|v| v.to_str().ok())
                        .ok_or_else(|| "重定向响应缺少 Location 头".to_string())?;
                    current_url = validate_redirect_hop(current_url.as_str(), loc, cfg.allow_http)?;
                    continue;
                }
                final_resp = Some(resp);
                break;
            }

            let resp = final_resp
                .ok_or_else(|| format!("下载重定向次数超过上限 ({})", MAX_REDIRECT_HOPS))?;
            let status = resp.status();

            if status == StatusCode::RANGE_NOT_SATISFIABLE && attempt == 0 {
                let _ = fs::remove_file(&part_path);
                continue 'download_attempt;
            }

            if status != StatusCode::OK && status != StatusCode::PARTIAL_CONTENT {
                return Err(format!("下载安装包失败 (HTTP {})", status.as_u16()));
            }

            let (mut file, mut downloaded, total_bytes) = if status == StatusCode::PARTIAL_CONTENT
                && existing_len > 0
            {
                let f = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&part_path)
                    .map_err(|e| format!("打开断点续传文件失败: {}", e))?;
                let total = resp
                    .content_length()
                    .map(|rem| existing_len.saturating_add(rem))
                    .unwrap_or(expected_total_hint);
                (f, existing_len, total)
            } else {
                // Server returned 200 OK -> MUST truncate any stale .part file to prevent corruption!
                let f = File::create(&part_path)
                    .map_err(|e| format!("创建临时下载文件失败: {}", e))?;
                let total = resp.content_length().unwrap_or(expected_total_hint);
                (f, 0u64, total)
            };

            on_progress(downloaded, total_bytes);
            let mut stream = resp.bytes_stream();
            while let Some(chunk_res) = stream.next().await {
                if cancel.load(Ordering::Relaxed) {
                    return Err("已取消下载（断点已保留，可继续续传）".to_string());
                }
                let chunk = chunk_res.map_err(|e| format!("下载数据流中断: {}", e))?;
                downloaded = downloaded.saturating_add(chunk.len() as u64);
                if downloaded > MAX_DOWNLOAD_BYTES {
                    drop(file);
                    let _ = fs::remove_file(&part_path);
                    return Err("下载文件超过最大安全体积限制，已中止".to_string());
                }
                file.write_all(&chunk)
                    .map_err(|e| format!("写入更新包失败: {}", e))?;
                on_progress(downloaded, total_bytes.max(downloaded));
            }
            file.flush()
                .map_err(|e| format!("刷新更新包到磁盘失败: {}", e))?;
            break;
        }

        let actual_sha = compute_file_sha256(&part_path)?;
        if actual_sha != expected_sha {
            let _ = fs::remove_file(&part_path);
            return Err(format!(
                "安装包 SHA-256 完整性校验失败（已删除异常文件）\n期望：{}\n实际：{}",
                expected_sha, actual_sha
            ));
        }

        fs::rename(&part_path, &final_path)
            .map_err(|e| format!("完成安装包落盘重命名失败: {}", e))?;
        Ok(final_path)
    }
}
