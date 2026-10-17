// =============================================================================
// Tauri Commands - 终端 / Python 文件运行
// =============================================================================

use std::sync::Arc;

use crate::commands::util::{get_project_root, validate_path_within_root};
use crate::{decode_terminal_output, AppState};

/// 执行终端命令（简单模式，非 PTY）
///
/// 使用宿主机原生 Shell：
/// - Windows: 优先 PowerShell（pwsh > powershell），自动设置 UTF-8 编码
/// - Linux/Mac: 优先用户登录 Shell（$SHELL），回退 bash → sh
#[tauri::command]
pub(crate) async fn execute_terminal_command(
    state: tauri::State<'_, Arc<AppState>>,
    command: String,
    cwd: Option<String>,
) -> Result<String, String> {
    let project_root = get_project_root(&state).await;
    let work_dir = match cwd {
        Some(dir) => validate_path_within_root(&dir, &project_root, true).await?,
        None => std::path::PathBuf::from(&project_root),
    };
    let work_dir_str = work_dir.to_string_lossy().to_string();

    // 构造命令执行
    let output = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        build_terminal_command(&command, &work_dir_str),
    )
    .await
    .map_err(|_| "命令执行超时 (30秒)".to_string())?
    .map_err(|e| format!("执行命令失败: {}", e))?;

    // 解码输出：Windows cmd/PowerShell 可能使用非 UTF-8 编码
    // 优先尝试 UTF-8，失败则使用系统编码解码
    let stdout = decode_terminal_output(&output.stdout);
    let stderr = decode_terminal_output(&output.stderr);

    let mut result = String::new();
    if !stdout.is_empty() {
        result.push_str(&stdout);
    }
    if !stderr.is_empty() {
        if !result.is_empty() {
            result.push('\n');
        }
        result.push_str(&format!("[stderr] {}", stderr));
    }

    if result.is_empty() {
        result = format!("命令完成 (退出码: {})", output.status.code().unwrap_or(-1));
    }

    Ok(result)
}

/// 根据平台构建终端命令
///
/// Windows: 使用 PowerShell，设置 UTF-8 输出编码
/// Unix: 使用用户登录 Shell（$SHELL），回退 bash → sh
///
/// # Bug Critical 修复（命令注入防护）
///
/// 此前实现将用户命令通过 `format!` 直接拼接进 PowerShell `-Command` 参数，
/// PowerShell 会再次解析 `$`、`;`、`|`、`&` 等元字符，造成命令注入风险
/// 与编码错乱。改用 PowerShell 的 `-EncodedCommand` 参数：将完整脚本以
/// UTF-16LE 编码后 Base64 传递，PowerShell 不再对参数做 shell 解析，
/// 从根本上消除二次解析风险。
pub(crate) async fn build_terminal_command(
    command: &str,
    work_dir: &str,
) -> Result<std::process::Output, std::io::Error> {
    #[cfg(windows)]
    {
        // Windows: 优先 pwsh (PowerShell 7+)，其次 powershell (Windows PowerShell 5.x)
        // PowerShell 默认使用 UTF-16 输出，通过设置 OutputEncoding 为 UTF-8 解决乱码
        let shell = if which_command("pwsh.exe").is_some() {
            "pwsh.exe"
        } else {
            "powershell.exe"
        };

        // 包装命令：设置 UTF-8 编码后执行用户命令
        let wrapped = format!(
            "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; \
             $OutputEncoding = [System.Text.Encoding]::UTF8; \
             chcp 65001 > $null; {}",
            command
        );

        // 将脚本以 UTF-16LE 编码后 Base64，使用 -EncodedCommand 传递
        // PowerShell 不再对 -EncodedCommand 内容做元字符解析，避免注入
        let encoded = encode_powershell_command(&wrapped);

        let mut cmd = tokio::process::Command::new(shell);
        cmd.arg("-NoProfile")
            .arg("-NonInteractive")
            .arg("-EncodedCommand")
            .arg(&encoded)
            .current_dir(work_dir)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        #[cfg(windows)]
        {
            cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
        }
        // P7.3d: 设置 kill_on_drop，避免前端取消/超时时 shell 子进程泄漏
        cmd.kill_on_drop(true);
        cmd.output().await
    }

    #[cfg(not(windows))]
    {
        // Unix: 使用用户登录 Shell，回退 bash → sh
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "bash".to_string());
        let shell = if shell.is_empty() {
            "sh".to_string()
        } else {
            shell
        };

        let mut cmd = tokio::process::Command::new(&shell);
        cmd.arg("-c")
            .arg(command)
            .current_dir(work_dir)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        cmd.output().await
    }
}

/// 将 PowerShell 脚本编码为 `-EncodedCommand` 期望的 Base64 (UTF-16LE) 字符串。
///
/// PowerShell `-EncodedCommand` 接受 UTF-16LE 字节序列的 Base64 编码。
/// 此函数完全在内存中完成，无副作用。
pub(crate) fn encode_powershell_command(script: &str) -> String {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    // RFC 2781 UTF-16LE：每字符以小端两字节表示
    let utf16: Vec<u16> = script.encode_utf16().collect();
    let bytes: Vec<u8> = utf16.iter().flat_map(|w| w.to_le_bytes()).collect();
    STANDARD.encode(&bytes)
}

/// 查找系统命令是否可用（类似 which）
pub(crate) fn which_command(name: &str) -> Option<std::path::PathBuf> {
    std::env::var("PATH").ok().and_then(|paths| {
        for dir in std::env::split_paths(&paths) {
            let candidate = dir.join(name);
            // Windows 下还需检查 .exe 扩展
            if candidate.is_file() {
                return Some(candidate);
            }
            #[cfg(windows)]
            {
                let candidate_exe = dir.join(format!("{}.exe", name));
                if candidate_exe.is_file() {
                    return Some(candidate_exe);
                }
            }
        }
        None
    })
}

/// 查找可用的 Python 解释器命令名
///
/// Windows 优先使用 `py` 启动器，其次 `python` / `python3`；
/// Unix 优先 `python3`，其次 `python`。
pub(crate) fn find_python() -> String {
    #[cfg(windows)]
    {
        for name in ["py", "python", "python3"] {
            if which_command(name).is_some() {
                return name.to_string();
            }
        }
        "python".to_string()
    }
    #[cfg(not(windows))]
    {
        for name in ["python3", "python"] {
            if which_command(name).is_some() {
                return name.to_string();
            }
        }
        "python3".to_string()
    }
}

/// 运行 Python 文件并返回输出
///
/// 在项目根目录下以文件路径作为参数执行 Python 解释器，
/// 直接传递参数（不经过 shell 解析），避免路径含特殊字符时的注入/转义问题。
#[tauri::command]
pub(crate) async fn run_python_file(
    state: tauri::State<'_, Arc<AppState>>,
    path: String,
) -> Result<String, String> {
    let project_root = get_project_root(&state).await;
    let validated = validate_path_within_root(&path, &project_root, true).await?;

    let python = find_python();

    let mut cmd = tokio::process::Command::new(&python);
    cmd.arg(&validated)
        .current_dir(&project_root)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW，避免弹出控制台窗口
    }

    let output = tokio::time::timeout(std::time::Duration::from_secs(120), cmd.output())
        .await
        .map_err(|_| "Python 执行超时 (120秒)".to_string())?
        .map_err(|e| format!("执行 Python 失败: {}", e))?;

    let stdout = decode_terminal_output(&output.stdout);
    let stderr = decode_terminal_output(&output.stderr);
    let code = output.status.code().unwrap_or(-1);

    let mut result = String::new();
    if !stdout.is_empty() {
        result.push_str(&stdout);
    }
    if !stderr.is_empty() {
        if !result.is_empty() {
            result.push('\n');
        }
        result.push_str(&format!("[stderr] {}", stderr));
    }
    if result.is_empty() {
        result = format!("程序执行完成 (退出码: {})", code);
    }
    Ok(result)
}
