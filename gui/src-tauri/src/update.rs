// =============================================================================
// CnCoder 自动更新模块
// =============================================================================
// 单一状态源设计：
//   仅靠 update_pending.json 一个文件标记更新状态，避免锁文件/多种状态打架。
//
// 下载落盘完成态：
//   下载到 .part 临时文件，HTTP 200 + 文件大小校验通过后才 rename 为 .exe，
//   防止“文件尚未完整写入就触发安装”。
//
// 外部安装脚本：
//   所有复杂逻辑（自杀 → 静默卸载旧版 → 静默安装新版 → 自动重启）
//   由 PowerShell 脚本处理，Rust 端只负责：检查、下载、写标记、启动脚本后退出。
//
// 版本比较：
//   tag_name 形如 "v1.0.168" → 去掉 v 前缀后按 . 分割为 [major, minor, patch] 数字
// =============================================================================

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use tauri::Emitter;

/// Gitee 仓库（可硬编码，后续如需配置化再迁移）
const GITEE_OWNER: &str = "chydroid";
const GITEE_REPO: &str = "cncoder";

/// 临时子目录名
const UPDATE_DIR_NAME: &str = "cncoder_update";

/// pending 标记文件名（放安装目录旁边，重启后可读取）
const PENDING_MARKER: &str = "update_pending.json";

/// 当前产品名（用于生成安装文件名）
const PRODUCT_NAME: &str = "CnCoder";

// =============================================================================
// 数据结构
// =============================================================================

/// 版本比较结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateCheckResult {
    pub current_version: String,
    pub latest_version: String,
    pub update_available: bool,
    pub release_url: String,
    pub body: String,
    /// EXE 资产下载 URL（GUI 安装包）
    pub exe_url: String,
    /// CLI zip 资产下载 URL
    pub cli_zip_url: String,
    /// 资产大小（字节），0 表示未知
    pub exe_size: u64,
    pub cli_zip_size: u64,
}

/// 下载进度事件（通过 tauri emit 推送到前端）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadProgress {
    pub total_bytes: u64,
    pub downloaded_bytes: u64,
    pub percent: f64,
}

/// pending 标记内容
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdatePending {
    pub version: String,
    pub exe_path: String,
    pub exe_size: u64,
    /// 安装目录（用于静默安装）
    pub install_dir: String,
    /// 是否需要更新 GUI（安装包路径有效）
    pub need_gui: bool,
    pub need_cli: bool,
    pub cli_zip_path: String,
    pub cli_zip_size: u64,
    /// 创建时间戳（毫秒）
    pub created_at: u64,
}

// =============================================================================
// 版本解析与比较
// =============================================================================

fn parse_version(tag: &str) -> Option<Vec<u64>> {
    let t = tag.trim_start_matches('v');
    let parts: Vec<&str> = t.split('.').collect();
    if parts.len() < 2 {
        return None;
    }
    parts.iter().map(|p| p.parse::<u64>().ok()).collect()
}

/// `latest > current` → true
pub fn is_newer(current: &str, latest: &str) -> bool {
    let cur = match parse_version(current) {
        Some(v) => v,
        None => return false,
    };
    let lat = match parse_version(latest) {
        Some(v) => v,
        None => return false,
    };
    let n = cur.len().max(lat.len());
    for i in 0..n {
        let a = cur.get(i).copied().unwrap_or(0);
        let b = lat.get(i).copied().unwrap_or(0);
        if b > a {
            return true;
        }
        if b < a {
            return false;
        }
    }
    false
}

// =============================================================================
// 路径帮助
// =============================================================================

pub fn get_update_dir() -> PathBuf {
    let tmp = std::env::temp_dir();
    tmp.join(UPDATE_DIR_NAME)
}

/// pending 标记放安装目录旁边：
/// 安装目录可在 Windows 注册表 HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\{GUID}
/// 查到，但更简单的方式是：让前端在 install_update 时传入 install_dir。
pub fn get_pending_path(exe_dir: &Path) -> PathBuf {
    exe_dir.join(PENDING_MARKER)
}

// =============================================================================
// check_update：查 Gitee latest release
// =============================================================================

pub async fn check_update(current_version: &str) -> Result<UpdateCheckResult, String> {
    // access_token 从环境变量读取，未设置时省略（公开仓库可用，但有限速）
    let token = std::env::var("GITEE_TOKEN").unwrap_or_default();
    let url = if token.is_empty() {
        format!(
            "https://gitee.com/api/v5/repos/{}/{}/releases?per_page=5",
            GITEE_OWNER, GITEE_REPO
        )
    } else {
        format!(
            "https://gitee.com/api/v5/repos/{}/{}/releases?access_token={}&per_page=5",
            GITEE_OWNER, GITEE_REPO, token
        )
    };

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent("CnCoder-AutoUpdate/1.0")
        .build()
        .map_err(|e| format!("HTTP client init failed: {}", e))?;

    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("Gitee API request failed: {}", e))?;

    if !resp.status().is_success() {
        return Err(format!("Gitee API returned HTTP {}", resp.status()));
    }

    let releases: Vec<serde_json::Value> = resp
        .json()
        .await
        .map_err(|e| format!("Failed to parse releases JSON: {}", e))?;

    // 按 created_at 倒序，取第一个有效 release
    let latest = releases.first().ok_or_else(|| "No releases found".to_string())?;

    let tag = latest["tag_name"]
        .as_str()
        .ok_or_else(|| "Missing tag_name".to_string())?
        .to_string();

    let release_url = latest["html_url"]
        .as_str()
        .unwrap_or(&format!(
            "https://gitee.com/{}/{}/releases/tag/{}",
            GITEE_OWNER, GITEE_REPO, tag
        ))
        .to_string();

    let body = latest["body"].as_str().unwrap_or("").to_string();

    // 找 GUI EXE 资产 + CLI zip 资产
    let assets = latest["assets"].as_array().cloned().unwrap_or_default();
    let mut exe_url = String::new();
    let mut exe_size = 0u64;
    let mut cli_zip_url = String::new();
    let mut cli_zip_size = 0u64;

    for asset in &assets {
        let name = asset["name"].as_str().unwrap_or("");
        let dl = asset["browser_download_url"].as_str().unwrap_or("").to_string();
        let size = asset["size"].as_u64().unwrap_or(0);

        // GUI EXE: 匹配 CnCoder_*_x64-setup.exe（注意用连字号 -setup.exe，非下划线）
        // 历史命名如 CnCoder_1.0.201_x64-setup.exe，结尾为 -setup.exe。
        // 此前用 ends_with("_setup.exe") 永不匹配，导致 exe_url 恒为空、下载找不到安装包。
        if name.ends_with("setup.exe") && !name.contains("CLI")
            && exe_url.is_empty() {
                exe_url = dl.clone();
                exe_size = size;
            }
        // CLI zip: 匹配 CnCoder_CLI_*.zip
        if name.contains("CLI") && name.ends_with(".zip")
            && cli_zip_url.is_empty() {
                cli_zip_url = dl.clone();
                cli_zip_size = size;
            }
    }

    let update_available = is_newer(current_version, &tag);

    Ok(UpdateCheckResult {
        current_version: current_version.to_string(),
        latest_version: tag,
        update_available,
        release_url,
        body,
        exe_url,
        cli_zip_url,
        exe_size,
        cli_zip_size,
    })
}

// =============================================================================
// download_update：后台下载（带事件推送）
// =============================================================================

pub async fn download_to_file(
    url: &str,
    dest_dir: &Path,
    expected_size: u64,
    emit_fn: Option<impl Fn(DownloadProgress) + Send + Sync + 'static>,
) -> Result<PathBuf, String> {
    // 准备目录
    std::fs::create_dir_all(dest_dir)
        .map_err(|e| format!("Create update dir failed: {}", e))?;

    // 从 URL 推断文件名
    let filename = url
        .split('/')
        .next_back()
        .unwrap_or("update.bin")
        .split('?')
        .next()
        .unwrap_or("update.bin");

    let final_path = dest_dir.join(filename);
    let part_path = dest_dir.join(format!("{}.part", filename));

    // 如果目标文件已经存在且大小匹配，直接返回（断点续传简化版）
    if final_path.exists() && expected_size > 0 {
        if let Ok(meta) = std::fs::metadata(&final_path) {
            if meta.len() == expected_size {
                return Ok(final_path);
            }
        }
    }

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent("CnCoder-AutoUpdate/1.0")
        .build()
        .map_err(|e| format!("HTTP client init failed: {}", e))?;

    let mut resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("Download request failed: {}", e))?;

    if !resp.status().is_success() {
        return Err(format!("Download returned HTTP {}", resp.status()));
    }

    let content_len = resp.content_length().unwrap_or(0);
    let total = if expected_size > 0 {
        expected_size
    } else {
        content_len
    };

    // 创建 .part 文件
    let mut file = tokio::fs::File::create(&part_path)
        .await
        .map_err(|e| format!("Create part file failed: {}", e))?;

    use tokio::io::AsyncWriteExt;
    let mut downloaded: u64 = 0;
    let mut last_percent: i32 = -1;

    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("Download chunk failed: {}", e))?
    {
        file.write_all(&chunk)
            .await
            .map_err(|e| format!("Write chunk failed: {}", e))?;

        downloaded += chunk.len() as u64;

        // 每 2% 或前 10% 每 1% 推送一次进度
        if let Some(ref emit) = emit_fn {
            let percent = if total > 0 {
                ((downloaded as f64) / (total as f64) * 100.0).min(100.0)
            } else {
                0.0
            };
            let p_int = percent as i32;
            let should_emit = if total == 0 {
                downloaded.is_multiple_of(1024 * 512)
            } else if p_int < 10 {
                p_int != last_percent
            } else {
                p_int / 2 != last_percent / 2
            };
            if should_emit {
                last_percent = p_int;
                emit(DownloadProgress {
                    total_bytes: total,
                    downloaded_bytes: downloaded,
                    percent,
                });
            }
        }
    }

    file.flush().await.ok();
    drop(file);

    // 大小校验
    if total > 0 {
        let actual = std::fs::metadata(&part_path)
            .map_err(|e| format!("Read part file metadata failed: {}", e))?
            .len();
        if actual != total {
            return Err(format!(
                "Download size mismatch: expected {}, got {}",
                total, actual
            ));
        }
    }

    // 原子 rename
    std::fs::rename(&part_path, &final_path)
        .map_err(|e| format!("Rename .part to final failed: {}", e))?;

    // 100% 完成事件
    if let Some(ref emit) = emit_fn {
        emit(DownloadProgress {
            total_bytes: total,
            downloaded_bytes: if total > 0 { total } else { downloaded },
            percent: 100.0,
        });
    }

    Ok(final_path)
}

// =============================================================================
// 写 pending 标记
// =============================================================================

pub fn write_pending(pending: &UpdatePending) -> Result<PathBuf, String> {
    let dir = Path::new(&pending.install_dir);
    let marker = get_pending_path(dir);
    let json = serde_json::to_string_pretty(pending)
        .map_err(|e| format!("Serialize pending failed: {}", e))?;
    std::fs::write(&marker, json.as_bytes())
        .map_err(|e| format!("Write pending marker failed: {}", e))?;
    Ok(marker)
}

pub fn read_pending(exe_dir: &Path) -> Option<UpdatePending> {
    let marker = get_pending_path(exe_dir);
    if !marker.exists() {
        return None;
    }
    let json = std::fs::read_to_string(&marker).ok()?;
    serde_json::from_str(&json).ok()
}

pub fn clear_pending(exe_dir: &Path) -> Result<(), String> {
    let marker = get_pending_path(exe_dir);
    if marker.exists() {
        std::fs::remove_file(&marker)
            .map_err(|e| format!("Remove pending marker failed: {}", e))?;
    }
    Ok(())
}

// =============================================================================
// 生成安装 PowerShell 脚本
// =============================================================================

/// 生成一个自包含的 PowerShell 脚本，执行：
///   1. 杀掉当前进程
///   2. 静默卸载旧版
///   3. 静默安装新版
///   4. 重启 CnCoder
///
/// 脚本写入 update 目录，由主进程 spawn 执行后立即退出
pub fn generate_install_script(
    pending: &UpdatePending,
    script_path: &Path,
    current_pid: u32,
    exe_name: &str,
) -> Result<(), String> {
    // 找到卸载程序（NSIS 生成 unins000.exe）
    let unins000 = Path::new(&pending.install_dir).join("unins000.exe");
    let unins_str = if unins000.exists() {
        format!(
            "  $uninstaller = '{}'\n  if (Test-Path $uninstaller) {{ & $uninstaller /S 2>$null }}",
            unins000.to_string_lossy().replace('\'', "''")
        )
    } else {
        "".to_string()
    };

    let install_dir = &pending.install_dir;
    let exe_path = &pending.exe_path;

    let ps1 = format!(
        r#"# CnCoder Auto-Update Installer
# Auto-generated. DO NOT EDIT.
param()

$ErrorActionPreference = 'SilentlyContinue'
Start-Sleep -Milliseconds 1500   # 等主进程真正退出

# ── 1. 确保当前进程已退出 ──
try {{
  Stop-Process -Id {pid} -Force -ErrorAction SilentlyContinue
}} catch {{}}
Start-Sleep -Milliseconds 800

# ── 2. 静默卸载旧版（如果存在 unins000.exe）──
$installDir = '{install_dir}'
{unins_block}

# 卸载后如果旧目录还存在，强制清理（保留用户数据子目录）
$userData = Join-Path $installDir 'UserData'
$config   = Join-Path $installDir 'config'
$release  = Join-Path $installDir 'release'
$userDataBackup = Join-Path $env:TEMP 'cncoder_userdata_backup'

if (Test-Path $userData) {{ Copy-Item -Recurse -Force $userData $userDataBackup 2>$null }}
if (Test-Path $config)   {{ Copy-Item -Recurse -Force $config   $userDataBackup 2>$null }}
if (Test-Path $release)  {{ Copy-Item -Recurse -Force $release  $userDataBackup 2>$null }}

if (Test-Path $installDir) {{
  Remove-Item -Recurse -Force $installDir -ErrorAction SilentlyContinue
}}
Start-Sleep -Milliseconds 500

# ── 3. 静默安装新版 ──
$exe = '{exe_path}'
if (-not (Test-Path $exe)) {{
  Write-Host '[Update] Installer not found:' $exe
  exit 1
}}

# NSIS 静默安装 + 指定目录
& $exe /S /D=$installDir
Start-Sleep -Seconds 3

# 恢复用户数据
$newUserData = Join-Path $installDir 'UserData'
if ((Test-Path $userDataBackup) -and (Test-Path $newUserData)) {{
  # 合并：保留新安装的默认文件，但覆盖用户自己的文件
  Copy-Item -Recurse -Force "$userDataBackup\*" $newUserData -ErrorAction SilentlyContinue
}}
Remove-Item -Recurse -Force $userDataBackup -ErrorAction SilentlyContinue

# ── 4. 清理 pending 标记 ──
$marker = Join-Path $installDir 'update_pending.json'
if (Test-Path $marker) {{ Remove-Item $marker -Force }}

# ── 5. 重启 CnCoder ──
$newExe = Join-Path $installDir '{exe_name}'
if (Test-Path $newExe) {{
  Start-Process -FilePath $newExe
}} else {{
  Write-Host '[Update] New exe not found at:' $newExe
}}

Write-Host '[Update] Done'
"#,
        pid = current_pid,
        install_dir = install_dir.replace('\\', "/"),
        unins_block = unins_str.replace('\\', "/"),
        exe_path = exe_path.replace('\\', "/"),
        exe_name = exe_name,
    );

    std::fs::write(script_path, ps1.as_bytes())
        .map_err(|e| format!("Write install script failed: {}", e))?;

    // 执行策略绕过：生成 .cmd 包装器，这样即使 PowerShell 执行策略受限也能运行
    let cmd_path = script_path.with_extension("cmd");
    let cmd = format!(
        "@echo off\r\npwsh -NoProfile -ExecutionPolicy Bypass -File \"{}\"\r\n",
        script_path.to_string_lossy()
    );
    std::fs::write(&cmd_path, cmd.as_bytes())
        .map_err(|e| format!("Write wrapper cmd failed: {}", e))?;

    Ok(())
}

// =============================================================================
// 获取安装目录（通过进程路径推断）
// =============================================================================

pub fn get_current_install_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?.to_path_buf();
    Some(dir)
}

// =============================================================================
// Tauri Commands（前端可调用）
// =============================================================================

/// 检查 Gitee 上的最新 release 与当前版本是否一致
#[tauri::command]
pub async fn update_check(current_version: String) -> Result<UpdateCheckResult, String> {
    check_update(&current_version).await
}

/// 下载更新（带进度事件 `update://download-progress`）
///
/// 返回最终下载文件的绝对路径。同时后台会下载 CLI zip（如果有）。
#[tauri::command]
pub async fn update_download(
    app: tauri::AppHandle,
    url: String,
    expected_size: u64,
) -> Result<String, String> {
    let dest = get_update_dir();
    if !dest.exists() {
        std::fs::create_dir_all(&dest)
            .map_err(|e| format!("Create update dir failed: {}", e))?;
    }

    // 用 clone 让 emit_fn 和后续代码都能使用 AppHandle
    let app_clone = app.clone();
    let emit_fn = move |p: DownloadProgress| {
        let _ = app_clone.emit("update://download-progress", p);
    };

    let path = download_to_file(&url, &dest, expected_size, Some(emit_fn)).await?;

    // 下载成功事件
    let _ = app.emit(
        "update://download-complete",
        serde_json::json!({"file": path.to_string_lossy().to_string()}),
    );

    Ok(path.to_string_lossy().to_string())
}

/// 触发安装流程：写 pending 标记 → 生成 PowerShell 安装脚本 → spawn 执行 → 立即退出
///
/// 调用前前端应确保没有进行中的 agent 任务（主动 stop）。
#[tauri::command]
pub async fn update_install(
    app: tauri::AppHandle,
    version: String,
    exe_path: String,
    exe_size: u64,
) -> Result<(), String> {
    let install_dir = get_current_install_dir()
        .ok_or_else(|| "Cannot determine install directory".to_string())?;

    let pending = UpdatePending {
        version: version.clone(),
        exe_path: exe_path.clone(),
        exe_size,
        install_dir: install_dir.to_string_lossy().to_string(),
        need_gui: true,
        need_cli: false,
        cli_zip_path: String::new(),
        cli_zip_size: 0,
        created_at: chrono::Utc::now().timestamp_millis() as u64,
    };

    // 1) 写 pending 标记
    write_pending(&pending)?;

    // 2) 生成 PowerShell 安装脚本
    let update_dir = get_update_dir();
    let script_path = update_dir.join("install_update.ps1");
    let current_pid = std::process::id();
    generate_install_script(
        &pending,
        &script_path,
        current_pid,
        PRODUCT_NAME,
    )?;

    // 3) spawn 执行（.cmd 包装器，绕过执行策略）
    let cmd_path = script_path.with_extension("cmd");
    let cmd_str = cmd_path.to_string_lossy().to_string();

    #[cfg(windows)]
    {
        use std::process::Command;
        let child = Command::new("cmd")
            .args(["/c", &cmd_str])
            .creation_flags(0x00000008) // CREATE_NO_WINDOW
            .spawn()
            .map_err(|e| format!("Spawn install cmd failed: {}", e))?;
        // spawn 后 drop 即变为 orphan 进程（detached），主进程退出后它继续跑
        drop(child);
    }
    #[cfg(not(windows))]
    {
        // 非 Windows（Mac/Linux）暂不支持
        return Err("Auto-update install is only supported on Windows".to_string());
    }

    // 4) 发送事件通知前端即将退出
    let _ = app.emit(
        "update://about-to-exit",
        serde_json::json!({"version": version}),
    );

    // 5) 立即退出当前进程（让 PowerShell 脚本接管）
    //    Windows 上 exit 会关闭进程，此时 PowerShell 脚本已经 start 了，可以继续跑
    std::process::exit(0);
}

/// 读取 pending 标记（应用启动时调用，判断是否需要提示"更新成功"）
#[tauri::command]
pub fn update_pending_status() -> Result<Option<UpdatePending>, String> {
    let dir = get_current_install_dir()
        .ok_or_else(|| "Cannot determine install directory".to_string())?;
    Ok(read_pending(&dir))
}

/// 清除 pending 标记（更新成功提示后调用）
#[tauri::command]
pub fn update_clear_pending() -> Result<(), String> {
    let dir = get_current_install_dir()
        .ok_or_else(|| "Cannot determine install directory".to_string())?;
    clear_pending(&dir)
}

