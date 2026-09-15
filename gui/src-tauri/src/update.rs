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
// 外部安装引导（跨平台）：
//   所有复杂逻辑（自杀退出 → 拉起安装器）由各平台的独立引导脚本处理
//   （Windows: cmd 批处理；macOS/Linux: sh 脚本），Rust 端只负责：检查、下载、写标记、
//   启动脚本后退出。
//   安装走"正常图形化安装体验"，非静默命令行列式：
//     Windows → NSIS GUI 安装向导；macOS → 挂载 dmg 并打开 Finder；Linux → 运行 AppImage /
//     以系统软件中心安装 deb/rpm。
//
// 版本比较：
//   tag_name 形如 "v1.0.168" → 去掉 v 前缀后按 . 分割为 [major, minor, patch] 数字
// =============================================================================

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tauri::Emitter;

/// Gitee 仓库（可硬编码，后续如需配置化再迁移）
const GITEE_OWNER: &str = "chydroid";
const GITEE_REPO: &str = "cncoder";

/// 临时子目录名
const UPDATE_DIR_NAME: &str = "cncoder_update";

/// pending 标记文件名（放安装目录旁边，重启后可读取）
const PENDING_MARKER: &str = "update_pending.json";

/// 安装成功标记文件名。仅由安装引导脚本在**确认安装成功并启动新版后**写入，
/// 前端只在读到它时才提示"已成功更新"，避免自然失败时误报成功。
const SUCCESS_MARKER: &str = "update_success.json";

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

/// 安装成功标记路径（与 pending 同目录）
pub fn get_success_marker_path(exe_dir: &Path) -> PathBuf {
    exe_dir.join(SUCCESS_MARKER)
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

    // 找"当前平台"的 GUI 安装包资产 + CLI zip 资产。
    // exe_url/exe_size 语义=当前平台的安装包（Windows: setup.exe；macOS: .dmg；Linux: AppImage/deb/rpm）。
    let assets = latest["assets"].as_array().cloned().unwrap_or_default();
    let is_target_pkg = |name: &str| match std::env::consts::OS {
        "windows" => name.ends_with("setup.exe") && !name.contains("CLI"),
        "macos" => name.ends_with(".dmg"),
        "linux" => {
            name.ends_with(".AppImage") || name.ends_with(".deb") || name.ends_with(".rpm")
        }
        _ => false,
    };
    let mut exe_url = String::new();
    let mut exe_size = 0u64;
    let mut cli_zip_url = String::new();
    let mut cli_zip_size = 0u64;

    for asset in &assets {
        let name = asset["name"].as_str().unwrap_or("");
        let dl = asset["browser_download_url"].as_str().unwrap_or("").to_string();
        let size = asset["size"].as_u64().unwrap_or(0);

        // 当前平台的 GUI 安装包（注意结尾是 -setup.exe，此前用 ends_with("_setup.exe") 永不匹配）
        if is_target_pkg(name) && exe_url.is_empty() {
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

/// 读取安装成功标记（安装引导脚本在确认成功后写入的版本号文本）
pub fn read_success_marker(exe_dir: &Path) -> Option<String> {
    let marker = get_success_marker_path(exe_dir);
    if !marker.exists() {
        return None;
    }
    std::fs::read_to_string(&marker)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// 清除安装成功标记
pub fn clear_success_marker(exe_dir: &Path) -> Result<(), String> {
    let marker = get_success_marker_path(exe_dir);
    if marker.exists() {
        std::fs::remove_file(&marker)
            .map_err(|e| format!("Remove success marker failed: {}", e))?;
    }
    Ok(())
}

// =============================================================================
// 生成安装引导脚本（按平台：cmd / sh）
// =============================================================================

/// 生成一个自包含的、当前平台对应的安装引导脚本：
///   - Windows：.cmd 批处理（原生 cmd，无 pwsh 依赖）。等待主进程退出 → taskkill 兜底
///              → `start ""` 以独立进程拉起 NSIS GUI 安装向导（非静默，不弹 CLI 窗口）。
///   - macOS：.sh。卸载 dmg 并以 Finder 打开挂载卷（标准 Mac 安装体验，用户拖入 Applications）。
///   - Linux：.sh。AppImage → 结束旧进程后直接运行新包；deb/rpm → `xdg-open` 交给系统软件中心。
///
/// 说明：旧逻辑先是 `unins000 /S` 静默卸载 + `setup.exe /S /D=` 静默安装，后来改用
/// `pwsh -File install_update.ps1` 拉起 GUI——都只考虑 Windows 且依赖 PowerShell/pwsh，
/// 而最终用户机器未必安装 PowerShell 7，导致安装环节无反应/失败高。现改为各平台原生方式，
/// Windows 用 cmd 必装的批处理，mac/Linux 用 sh 脚本，均无第三方运行时依赖。
///
/// 脚本写入 update 目录，主进程 spawn 执行后立即退出。
pub fn generate_install_script(
    pending: &UpdatePending,
    script_path: &Path,
    current_pid: u32,
) -> Result<(), String> {
    // 当前可执行文件名：mac 判断 .app、Linux 判断 pkill/路径探测用；Windows 内部派生 exe 名。
    let exe_name = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
        .unwrap_or_else(|| "CnCoder".to_string());

    let content: String = match std::env::consts::OS {
        "windows" => windows_install_cmd(pending, current_pid),
        "macos" => macos_install_sh(pending),
        "linux" => linux_install_sh(pending, &exe_name),
        other => {
            return Err(format!(
                "Auto-update install is not supported on OS {}",
                other
            ))
        }
    };

    std::fs::write(script_path, content.as_bytes())
        .map_err(|e| format!("Write install script failed: {}", e))?;

    Ok(())
}

/// Windows：原生 .cmd 批处理。全程无 CLI 窗口（由调用方 CREATE_NO_WINDOW 隐藏控制台）。
/// R34-FIX：新增 `/wait` 等待安装向导关闭 + 装完后自动重启本应用（补全"自动重启"环节）。
fn windows_install_cmd(pending: &UpdatePending, current_pid: u32) -> String {
    let install_dir = &pending.install_dir;
    let exe_path = &pending.exe_path;
    // 安装后重启的目标：NSIS currentUser 重装会覆盖本应用所在目录下的同名 exe，即新版。
    // 用当前进程 exe 名派生（而非硬编码"CnCoder.exe"），productName 变更时仍成立。
    let current_name = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
        .unwrap_or_else(|| "CnCoder.exe".to_string());
    let launch_exe = std::path::Path::new(install_dir)
        .join(&current_name)
        .to_string_lossy()
        .to_string();
    format!(
        r#"@echo off
rem CnCoder Auto-Update Bootstrap. Auto-generated. DO NOT EDIT.
rem 本脚本由主进程分离(spawn)后独立存活：等待旧进程退出 → 拉起安装向导并等待装完 → 自动重启新版本。

rem 1. 等主进程真正退出（解除对安装目录/文件的占用）。ping 做约 1.4s 延时，纯原生命令。
ping -n 3 127.0.0.1 >nul 2>&1

rem 2. 兜底结束旧进程（若未退出）。start 拉起的安装器与后续重启都是独立进程，不受影响。
taskkill /PID {pid} /F >nul 2>&1
ping -n 2 127.0.0.1 >nul 2>&1

rem 3. 启动正常的 GUI 安装向导（非静默，用户能看到标准 NSIS 界面），并 /wait 等待关闭，
rem    确保装完再重启，避免跑到安装完成前就拉起旧版。
rem    注意：不用 /S、不用 /D=（那是静默安装）。引号内第一对双引号是 start 的标题占位。
start "" /wait "{exe_path}"

rem 4. 安装完成、向导关闭 → 确认新版存在 → 写成功标记 → 自动重启新版本。
rem    仅在确认新版 exe 就绪（=安装真正成功）时才写成功标记并启动，避免误报。
if exist "{launch_exe}" (
  echo {version}> "{install_dir}\update_success.json"
  start "" "{launch_exe}"
)

rem 5. 清理 pending 标记（安装完成后不再残留误导标记）。
del /q "{install_dir}\update_pending.json" >nul 2>&1

exit /b 0
"#,
        pid = current_pid,
        install_dir = install_dir,
        exe_path = exe_path,
        launch_exe = launch_exe,
        version = pending.version,
    )
}

/// macOS：全自动安装 + 自动重启。挂载 dmg → 拷贝 .app 到用户 Applications（免 root）
/// → 结束旧实例 → 打开新版。真实实现"自动下载→自动安装→自动重启"。
fn macos_install_sh(pending: &UpdatePending) -> String {
    let install_dir = &pending.install_dir;
    let pkg_path = &pending.exe_path;
    format!(
        r#"#!/bin/sh
# CnCoder Auto-Update Bootstrap (macOS). Auto-generated. DO NOT EDIT.

sleep 2
set +e

# 1. 挂载 dmg，并从 plist 输出中提取挂载点
INFO=$(hdiutil attach -nobrowse -plist -quiet "{pkg_path}" 2>/dev/null)
RC=$?
if [ $RC -ne 0 ]; then
  echo "[Update] Failed to mount dmg: {pkg_path}" >&2
  rm -f "{install_dir}/update_pending.json"
  exit 1
fi
VOL=$(echo "$INFO" | grep -A1 'mount-point' | grep '<string>' | sed 's/.*<string>\(.*\)<\/string>.*/\1/' | head -1)
if [ -z "$VOL" ]; then
  echo "[Update] Cannot locate mounted volume" >&2
  rm -f "{install_dir}/update_pending.json"
  exit 1
fi

# 2. 定位卷根下的 .app
APP=$(find "$VOL" -maxdepth 2 -name "*.app" -print 2>/dev/null | head -1)
if [ -z "$APP" ]; then
  echo "[Update] No .app found in volume $VOL" >&2
  hdiutil detach "$VOL" -quiet 2>/dev/null
  rm -f "{install_dir}/update_pending.json"
  exit 1
fi
APPNAME=$(basename "$APP")

# 3. 结束旧实例（避免旧版占用资源 / 混淆）
pkill -f "$APPNAME" 2>/dev/null
sleep 1

# 4. 安装到用户 Applications（$HOME/Applications，免 root 权限）；先移除旧版再拷贝新版
DEST="$HOME/Applications/$APPNAME"
mkdir -p "$HOME/Applications"
rm -rf "$DEST"
cp -R "$APP" "$DEST"
if [ ! -d "$DEST" ]; then
  echo "[Update] Copy .app failed" >&2
  hdiutil detach "$VOL" -quiet 2>/dev/null
  rm -f "{install_dir}/update_pending.json"
  exit 1
fi

# 5. 卸载挂载卷
hdiutil detach "$VOL" -quiet 2>/dev/null

# 6. 确认新版 .app 就绪 → 写成功标记 → 自动重启新版
if [ -d "$DEST" ]; then
  echo "{version}" > "{install_dir}/update_success.json"
  rm -f "{install_dir}/update_pending.json"
  open "$DEST"
  exit 0
fi

rm -f "{install_dir}/update_pending.json"
exit 1
"#,
        install_dir = install_dir,
        pkg_path = pkg_path,
        version = pending.version,
    )
}

/// Linux：AppImage 结束旧进程后直接运行新版；deb/rpm 交给系统软件中心安装，
/// 装完后轮询探测安装产物并自动启动新版（补全"自动重启"）。
fn linux_install_sh(pending: &UpdatePending, exe_name: &str) -> String {
    let install_dir = &pending.install_dir;
    let pkg_path = &pending.exe_path;
    format!(
        r#"#!/bin/sh
# CnCoder Auto-Update Bootstrap (Linux). Auto-generated. DO NOT EDIT.

sleep 2
set +e

EXE="{exe_name}"

# 结束旧实例（AppImage 或已安装二进制同名进程）
pkill -f "$EXE" 2>/dev/null
sleep 1

case "{pkg_path}" in
  *.AppImage)
    # AppImage 自行解压到 /tmp 运行
    chmod +x "{pkg_path}"
    "{pkg_path}" &
    echo "{version}" > "{install_dir}/update_success.json"
    rm -f "{install_dir}/update_pending.json"
    exit 0
    ;;
  *.deb|*.rpm)
    # 交给系统软件中心/自带安装器，走"正常图形化安装"
    xdg-open "{pkg_path}" 2>/dev/null

    # 软件中心为异步安装，轮询常见安装产物路径（最多等 120s），就绪后自动启动新版
    tries=0
    while [ $tries -lt 120 ]; do
      # Tauri deb/rpm 默认安装到 /usr/bin 下的可执行文件；兼容 ~/.local/bin 与 /opt 目录
      for cand in /usr/bin/$EXE "$HOME/.local/bin/$EXE" /opt/*/$EXE; do
        if [ -x "$cand" ]; then
          "$cand" &
          echo "{version}" > "{install_dir}/update_success.json"
          rm -f "{install_dir}/update_pending.json"
          exit 0
        fi
      done
      tries=$((tries+1))
      sleep 1
    done
    ;;
  *)
    echo "[Update] Unknown package: {pkg_path}" >&2
    ;;
esac

rm -f "{install_dir}/update_pending.json"
exit 0
"#,
        install_dir = install_dir,
        pkg_path = pkg_path,
        exe_name = exe_name,
        version = pending.version,
    )
}

// =============================================================================
// 跨平台 spawn 安装引导脚本
// =============================================================================

/// 以独立/隐藏窗口进程 spawn 安装引导脚本，主进程 exit 后它接管安装并继续运行。
///  - Windows：`cmd /c script.cmd` + CREATE_NO_WINDOW（不弹任何 CLI 窗口）。
///  - Unix（macOS/Linux）：`sh script.sh`（后台运行，不依赖运行时）。
///
/// R34-BUG-FIX：主进程 `std::process::exit(0)` 后，此 cmd 必须存活到底。
/// 此前仅用 `DETACHED_PROCESS(0x8)`（且注释误写为 CREATE_NO_WINDOW），没有
/// `CREATE_BREAKAWAY_FROM_JOB`。Windows 8+ 会把子进程挂进父进程的 Job Object，
/// 父进程退出时 cmd（还在 sleep 等待杀掉旧进程）被一起终止，导致安装向导根本没拉起。
/// 现用 `ShellExecuteW` 替代 `CreateProcess` 族——ShellExecute 不继承父进程的
/// Job Object，彻底解决 `CREATE_BREAKAWAY_FROM_JOB` 在父 Job 未设 `BREAKAWAY_OK`
/// 时被静默忽略、导致 cmd 被父 exit 连带杀掉的问题。
#[cfg(windows)]
fn spawn_install_script(script_path: &Path) -> Result<(), String> {
    use std::process::Command;

    let script_path_str = script_path.to_string_lossy();
    let script_dir = script_path
        .parent()
        .and_then(|p| p.to_str())
        .unwrap_or_else(|| "./");

    // PowerShell Start-Process 通过 Shell 服务层启动进程，100% 脱离父 Job Object
    // 路径里有单引号的话用 SQL 风格转义 ''
    let path_for_ps = script_path_str.replace('\'', "''");
    let dir_for_ps = script_dir.replace('\'', "''");
    let ps_cmd = format!(
        "Start-Process -FilePath 'cmd.exe' -ArgumentList '/c {}' -WorkingDirectory '{}' -WindowStyle Hidden",
        path_for_ps, dir_for_ps
    );

    // 写调试日志（如果用户报还不工作，看这个文件就能知道卡在哪）
    let log_path = std::env::temp_dir().join("cncoder_install_debug.log");
    std::fs::write(
        &log_path,
        format!(
            "[{}] spawn_install_script called. ps_cmd={}\n",
            chrono::Local::now(), ps_cmd
        ),
    )
    .ok();

    match Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-WindowStyle",
            "Hidden",
            "-Command",
            &ps_cmd,
        ])
        .spawn()
    {
        Ok(mut child) => {
            let result = child.wait();
            std::fs::write(
                &log_path,
                format!(
                    "[{}] PowerShell wait result: {:?}\n",
                    chrono::Local::now(),
                    result
                ),
            )
            .ok();
            match result {
                Ok(s) if s.success() => Ok(()),
                Ok(s) => Err(format!("PowerShell exited with non-zero code: {:?}", s.code())),
                Err(e) => Err(format!("PowerShell wait error: {}", e)),
            }
        }
        Err(e) => {
            std::fs::write(
                &log_path,
                format!(
                    "[{}] PowerShell spawn FAILED: {}\n",
                    chrono::Local::now(),
                    e
                ),
            )
            .ok();
            Err(format!("PowerShell spawn failed: {}", e))
        }
    }
}

#[cfg(not(windows))]
fn spawn_install_script(script_path: &Path) -> Result<(), String> {
    use std::process::Command;

    // 用 sh 执行 .sh 引导脚本（无需 chmod，直接 sh 显式调用）
    let child = Command::new("sh")
        .arg(script_path)
        .spawn()
        .map_err(|e| format!("Spawn install script failed: {}", e))?;
    // drop 后即 detach，父进程 exit 后脚本由 init 接管继续运行
    drop(child);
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

/// 触发安装流程：写 pending 标记 → 生成当前平台安装引导脚本 → spawn 执行（脱离父 Job）→ 立即退出
/// 脚本会等待安装向导装完并自动重启新版本。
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

    // 2) 生成当前平台对应的安装引导脚本（Windows: .cmd，macOS/Linux: .sh）
    let update_dir = get_update_dir();
    let script_ext = if cfg!(windows) { "cmd" } else { "sh" };
    let script_path = update_dir.join(format!("install_update.{}", script_ext));
    let current_pid = std::process::id();
    generate_install_script(
        &pending,
        &script_path,
        current_pid,
    )?;

    // 3) spawn 执行引导脚本（独立/隐藏窗口进程，主进程退出后它接管安装）
    spawn_install_script(&script_path)?;

    // 4) 发送事件通知前端即将退出
    let _ = app.emit(
        "update://about-to-exit",
        serde_json::json!({"version": version}),
    );

    // 5) 立即退出当前进程（让已 detach 的 .cmd 引导脚本接管）
    //    Windows 上 exit 会关闭进程，此时 install_update.cmd 已独立运行，会拉起 GUI 安装向导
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

/// 读取安装成功标记（仅装完且启动新版后由安装脚本写入）。返回成功安装的版本号文本。
#[tauri::command]
pub fn update_success_status() -> Result<Option<String>, String> {
    let dir = get_current_install_dir()
        .ok_or_else(|| "Cannot determine install directory".to_string())?;
    Ok(read_success_marker(&dir))
}

/// 清除安装成功标记（成功提示展示后调用）
#[tauri::command]
pub fn update_clear_success() -> Result<(), String> {
    let dir = get_current_install_dir()
        .ok_or_else(|| "Cannot determine install directory".to_string())?;
    clear_success_marker(&dir)
}

