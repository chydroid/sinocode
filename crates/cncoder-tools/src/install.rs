//! CnCoder 安装与环境路径工具：
//!
//! - `environment_paths`：输出 CnCoder 全部权威运行时路径，供模型直接读取，
//!   避免它靠 web_fetch / run_command git clone / list_directory 去猜目录结构，
//!   从而陷入"幻觉路径反复失败"的空转（见 1.0.228 对简单任务烧 245 万 token 的分析）。
//! - `install_skill` / `install_plugin`：把 skill / plugin 从本地目录或 Git 仓库
//!   安装到正确的全局或项目级位置。
//! - `install_mcp`：把 MCP server 配置追加写入 GUI 读取的 `mcp_servers.json`。

use std::path::{Path, PathBuf};

use crate::mcp::McpServerConfig;

// ---------------------------------------------------------------------------
// 环境路径文档
// ---------------------------------------------------------------------------

/// 生成 CnCoder 环境路径文档文本。
pub fn environment_paths_text(working_dir: &str) -> String {
    let home = home_dir().unwrap_or_else(|| PathBuf::from("~"));
    let config_dir = config_dir().unwrap_or_else(|| home.join(".config"));
    let exe = std::env::current_exe()
        .ok()
        .map(display)
        .unwrap_or_else(|| "<无法获取>".to_string());

    let cn_dir = home.join(".cncoder");
    let project_cn = Path::new(working_dir).join(".cncoder");

    let os = std::env::consts::OS;
    let arch = std::env::consts::ARCH;

    let mut out = String::new();
    out.push_str("# CnCoder 环境路径（权威文档，可直接使用）\n\n");
    out.push_str(&format!("操作系统: {os} / {arch}\n"));
    out.push_str(&format!("工作目录: {working_dir}\n"));
    out.push_str(&format!("程序入口(可执行文件): {exe}\n\n"));

    out.push_str("## 数据与配置\n");
    out.push_str(&format!("全局数据目录: {}\n", display(cn_dir.clone())));
    out.push_str(&format!(
        "全局配置文件: {}\n",
        display(cn_dir.join("config.toml"))
    ));
    out.push_str(&format!(
        "项目配置文件: {}\n",
        display(project_cn.join("config.toml"))
    ));

    out.push_str("\n## Skill 目录（目录名=skill名，内含 SKILL.md）\n");
    out.push_str(&format!(
        "全局 skills（对所有项目生效）: {}\n",
        display(cn_dir.join("skills"))
    ));
    out.push_str(&format!(
        "兼容全局 skills: {}\n",
        display(home.join(".claude/skills"))
    ));
    out.push_str(&format!(
        "项目 skills（仅当前项目）: {}\n",
        display(project_cn.join("skills"))
    ));

    out.push_str("\n## Plugin 目录\n");
    out.push_str(&format!(
        "全局 plugins: {}\n",
        display(cn_dir.join("plugins"))
    ));
    out.push_str(&format!(
        "项目 plugins: {}\n",
        display(project_cn.join("plugins"))
    ));

    out.push_str("\n## Agent（Subagent）目录\n");
    out.push_str(&format!(
        "全局 agents: {}\n",
        display(cn_dir.join("agents"))
    ));

    out.push_str("\n## 会话与运行数据\n");
    out.push_str(&format!(
        "会话: {} | 日志: {} | 检查点: {}\n",
        display(cn_dir.join("sessions")),
        display(cn_dir.join("logs")),
        display(cn_dir.join("checkpoints"))
    ));

    out.push_str("\n## MCP\n");
    out.push_str(&format!(
        "MCP 配置文件: {}\n",
        display(config_dir.join("mcp_servers.json"))
    ));
    out.push_str("运行中 MCP 服务器与工具：用 `list_mcp_servers` 查看。\n");

    out.push_str(
        "\n## 提示\n安装 skill 用 `install_skill`（source=本地目录或Git仓库URL, scope=global|project）；\n安装 plugin 用 `install_plugin`；\n添加 MCP 服务器用 `install_mcp`。禁止臆造上面的路径，遇到不确定先调用 environment_paths。\n",
    );
    out
}

// ---------------------------------------------------------------------------
// 安装 skill / plugin
// ---------------------------------------------------------------------------

/// 安装结果
pub struct InstallOutcome {
    /// 安装到的绝对路径
    pub location: PathBuf,
    /// 名称（skill/plugin 名）
    pub name: String,
    /// 描述信息
    pub message: String,
}

/// 安装 skill：source 为本地目录或 Git 仓库 URL。
///
/// scope: "global"(默认，装到 ~/.cncoder/skills) | "project"(装到 {wd}/.cncoder/skills)
pub async fn install_skill(
    source: &str,
    scope: &str,
    working_dir: &str,
) -> Result<InstallOutcome, String> {
    install_from_source(source, scope, working_dir, "skills").await
}

/// 安装 plugin：source 为本地目录或 Git 仓库 URL。
///
/// scope: "global"(默认，装到 ~/.cncoder/plugins) | "project"(装到 {wd}/.cncoder/plugins)
pub async fn install_plugin(
    source: &str,
    scope: &str,
    working_dir: &str,
) -> Result<InstallOutcome, String> {
    install_from_source(source, scope, working_dir, "plugins").await
}

async fn install_from_source(
    source: &str,
    scope: &str,
    working_dir: &str,
    kind: &str, // "skills" | "plugins"
) -> Result<InstallOutcome, String> {
    let source = source.trim();
    if source.is_empty() {
        return Err("缺少必填参数 source（本地目录或 Git 仓库 URL）。".to_string());
    }
    let scope = if scope.trim().is_empty() {
        "global"
    } else {
        scope.trim()
    };

    // 定位源目录（若是 Git URL 先克隆到临时目录）
    let (src_dir, raw_dir) = if is_git_url(source) {
        let tmp = temp_dir_for_clone();
        git_clone(source, &tmp).await?;
        (tmp.clone(), Some(tmp))
    } else {
        (PathBuf::from(source), None)
    };
    if !src_dir.is_dir() {
        return Err(format!("source 不存在或不是目录: {}", display(src_dir)));
    }

    // 校验该目录确实是 skill/plugin
    validate_kind_dir(&src_dir, kind)?;

    // 确定名称与要复制的根（skill 允许嵌套在 skills/<name>/ 下；plugin 用目录名）
    let (name, copy_root) = if kind == "skills" {
        locate_skill_root(&src_dir)?
    } else {
        let name = dir_name(&src_dir)?;
        (name, src_dir.clone())
    };
    let name = sanitize_name(&name);

    // 计算目标目录
    let dest_dir = dest_dir(scope, kind, working_dir, &name);
    let parent = dest_dir.parent().ok_or("无法确定安装目录父路径。")?;

    // 已安装则直接返回
    if dest_dir.join("SKILL.md").exists()
        || (dest_dir.exists() && dest_has_components(&dest_dir, kind))
    {
        let scope_txt = if scope == "project" {
            "当前项目"
        } else {
            "全局"
        };
        let message = format!(
            "{} '{name}' 已安装于 {}（{scope_txt}，未重复安装）。",
            kind_display(kind),
            display(&dest_dir)
        );
        return Ok(InstallOutcome {
            location: dest_dir,
            name,
            message,
        });
    }

    // 复制
    create_dir_all(parent).map_err(|e| format!("创建目录 {} 失败: {e}", display(parent)))?;
    copy_dir_recursive(&copy_root, &dest_dir).map_err(|e| {
        format!(
            "复制 {} 到 {} 失败: {e}",
            display(&copy_root),
            display(&dest_dir)
        )
    })?;

    // 清理 git 临时目录
    if let Some(raw) = raw_dir {
        let _ = std::fs::remove_dir_all(&raw);
    }

    // 复核
    validate_kind_dir(&dest_dir, kind)?;

    let scope_txt = if scope == "project" {
        "当前项目"
    } else {
        "全局"
    };
    let message = format!(
        "已安装 {k} '{n}' 到 {p}（{st}）。确认文件：SKILL.md 在位。",
        k = kind_display(kind),
        n = &name,
        p = display(&dest_dir),
        st = scope_txt
    );
    Ok(InstallOutcome {
        location: dest_dir,
        name,
        message,
    })
}

/// 校验目录满足 skill / plugin 的最低结构要求。
fn validate_kind_dir(dir: &Path, kind: &str) -> Result<(), String> {
    if kind == "skills" {
        if locate_skill_root(dir).is_err() {
            return Err(format!(
                "目录 {} 不是有效的 skill：未在根目录或 skills/<name>/ 下找到 SKILL.md。",
                display(dir)
            ));
        }
        if !dir_is_readable(dir) {
            return Err(format!("目录 {} 不可读。", display(dir)));
        }
        return Ok(());
    }
    // plugin：只要包含 SKILL.md / README.md / rules 等任一组件即可
    let has_component = [
        "SKILL.md",
        "README.md",
        "rules",
        "hooks",
        "commands",
        "agents",
        "mcp",
    ]
    .iter()
    .any(|c| dir.join(c).exists());
    if !has_component {
        return Err(format!(
            "目录 {} 不是有效的 plugin：未找到 SKILL.md / README.md / rules / hooks / commands / agents / mcp 任一组件。",
            display(dir)
        ));
    }
    Ok(())
}

fn dir_is_readable(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok()
}

fn dest_has_components(dir: &Path, kind: &str) -> bool {
    if kind == "skills" {
        dir.join("SKILL.md").exists() || locate_skill_root(dir).is_ok()
    } else {
        [
            "SKILL.md",
            "README.md",
            "rules",
            "hooks",
            "commands",
            "agents",
            "mcp",
        ]
        .iter()
        .any(|c| dir.join(c).exists())
    }
}

// ---------------------------------------------------------------------------
// 安装 MCP
// ---------------------------------------------------------------------------

/// 安装 MCP server 配置：追加写入 `{config_dir}/mcp_servers.json`（与 GUI 一致）。
pub fn install_mcp(config: &McpServerConfig) -> Result<String, String> {
    let path = mcp_config_path()?;
    install_mcp_at(config, &path)
}

/// 把 MCP server 配置追加写入指定路径的 JSON 数组（已存在同名则不覆盖）。
///
/// 拆出便于单元测试注入临时路径，避免测试污染真实 `mcp_servers.json`。
pub fn install_mcp_at(config: &McpServerConfig, path: &Path) -> Result<String, String> {
    let mut configs = if path.exists() {
        let raw = std::fs::read_to_string(path)
            .map_err(|e| format!("读取 MCP 配置文件 {} 失败: {e}", display(path)))?;
        if raw.trim().is_empty() {
            Vec::new()
        } else {
            serde_json::from_str::<Vec<McpServerConfig>>(&raw).map_err(|e| {
                format!(
                    "解析 MCP 配置文件 {} 失败（可能需要 GUI 规范修正后手工处理）: {e}",
                    display(path)
                )
            })?
        }
    } else {
        Vec::new()
    };

    let already = configs.iter().any(|c| c.name == config.name);
    if !already {
        configs.push(config.clone());

        // 原子写回：写临时文件后 rename 覆盖
        let tmp = path.with_extension("json.tmp");
        let data = serde_json::to_string_pretty(&configs)
            .map_err(|e| format!("生成 MCP 配置 JSON 失败: {e}"))?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("创建目录 {} 失败: {e}", display(parent)))?;
        }
        std::fs::write(&tmp, data).map_err(|e| format!("写入 {} 失败: {e}", display(&tmp)))?;
        std::fs::rename(&tmp, path).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            format!("更新 {} 失败: {e}", display(path))
        })?;
    }

    if already {
        Ok(format!(
            "MCP server '{}' 已存在于 {}（未覆盖）。如需更新，请先手动移除或改后再运行。",
            config.name,
            display(path)
        ))
    } else {
        Ok(format!(
            "已添加 MCP server '{}'（命令: {}）到 {}，共 {} 个。重启 GUI 或重新连接后生效；运行中连接可用 `list_mcp_servers` 查看。",
            config.name,
            config.command,
            display(path),
            configs.len()
        ))
    }
}

/// MCP 配置文件路径（与 GUI `ln_config_path()` 一致）。
fn mcp_config_path() -> Result<PathBuf, String> {
    let cfg = config_dir().ok_or("无法确定系统配置目录（dirs::config_dir 为空）。")?;
    Ok(cfg.join("mcp_servers.json"))
}

// ---------------------------------------------------------------------------
// 辅助函数
// ---------------------------------------------------------------------------

fn home_dir() -> Option<PathBuf> {
    dirs::home_dir()
}

fn config_dir() -> Option<PathBuf> {
    dirs::config_dir()
}

/// 统一展示路径（正斜杠，便于跨平台阅读）。
fn display(p: impl AsRef<Path>) -> String {
    p.as_ref().to_string_lossy().replace('\\', "/")
}

fn is_git_url(s: &str) -> bool {
    s.starts_with("http://")
        || s.starts_with("https://")
        || s.starts_with("git@")
        || s.ends_with(".git")
}

/// 用系统 git 克隆仓库到 dest（`git clone --depth 1`）。
async fn git_clone(url: &str, dest: &Path) -> Result<(), String> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建临时目录失败: {e}"))?;
    }
    let mut cmd = std::process::Command::new("git");
    #[cfg(windows)]
    use std::os::windows::process::CommandExt;
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.args(["clone", "--depth", "1", url])
        .arg(dest)
        .stdin(std::process::Stdio::null());
    let out = cmd
        .output()
        .map_err(|e| format!("无法执行 git：{}（请确认已安装 git 并加入 PATH）。", e))?;
    if !out.status.success() {
        let msg = String::from_utf8_lossy(&out.stderr).to_string();
        return Err(format!("git clone {} 失败: {}", url, msg.trim()));
    }
    Ok(())
}

fn temp_dir_for_clone() -> PathBuf {
    let base = std::env::temp_dir().join("cncoder_install");
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    base.join(format!("src_{}_{ts}", std::process::id()))
}

/// 递归复制目录内容到目标（保留相对结构，跳过符号链接以规避循环）。
fn copy_dir_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
    if src.is_dir() {
        std::fs::create_dir_all(dst)?;
        for entry in std::fs::read_dir(src)? {
            let entry = entry?;
            let path = entry.path();
            if path.is_symlink() {
                continue;
            }
            let target = dst.join(entry.file_name());
            if path.is_dir() {
                copy_dir_recursive(&path, &target)?;
            } else {
                std::fs::copy(&path, &target)?;
            }
        }
        Ok(())
    } else {
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(src, dst).map(|_| ())
    }
}

/// 在源目录中定位 skill 根目录（含 SKILL.md 的目录）。
///
/// 优先级：根目录 ./SKILL.md → ./skills/*/SKILL.md（取第一个）。
fn locate_skill_root(src: &Path) -> Result<(String, PathBuf), String> {
    if src.join("SKILL.md").is_file() {
        let name =
            extract_skill_name(&src.join("SKILL.md")).unwrap_or_else(|| dir_name(src).unwrap());
        return Ok((name, src.to_path_buf()));
    }
    let skills_dir = src.join("skills");
    if skills_dir.is_dir() {
        if let Ok(entries) = std::fs::read_dir(&skills_dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    if p.join("SKILL.md").is_file() {
                        let name = extract_skill_name(&p.join("SKILL.md"))
                            .unwrap_or_else(|| dir_name(&p).unwrap());
                        return Ok((name, p.clone()));
                    }
                    // 更深一层嵌套兼容
                    if p.join("skills").is_dir() {
                        if let Some((n, r)) = find_skill_in(p.join("skills")) {
                            return Ok((n, r));
                        }
                    }
                }
            }
        }
    }
    Err("未找到 SKILL.md。".to_string())
}

fn find_skill_in(dir: PathBuf) -> Option<(String, PathBuf)> {
    let entries = std::fs::read_dir(&dir).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() && p.join("SKILL.md").is_file() {
            let name =
                extract_skill_name(&p.join("SKILL.md")).unwrap_or_else(|| dir_name(&p).unwrap());
            return Some((name, p));
        }
    }
    None
}

/// 从 SKILL.md frontmatter 提取 `name` 字段（若无 frontmatter 或取不到，返回 None）。
fn extract_skill_name(skill_md: &Path) -> Option<String> {
    let content = std::fs::read_to_string(skill_md).ok()?;
    let mut rest = content.as_str();
    if rest.trim_start().starts_with("---") {
        let after = rest.find("---").map(|i| i + 3)?;
        rest = &rest[after..];
        // 取第一段 `key: value` 行
        for line in rest.lines().take(40) {
            let line = line.trim();
            if line == "---" {
                break;
            }
            if let Some(v) = line.strip_prefix("name") {
                let v = v
                    .trim_start_matches(':')
                    .trim()
                    .trim_matches('"')
                    .trim_matches('\'')
                    .to_string();
                if !v.is_empty() {
                    return Some(v);
                }
            }
        }
    }
    None
}

fn dir_name(p: &Path) -> Result<String, String> {
    p.file_name()
        .map(|s| s.to_string_lossy().to_string())
        .ok_or_else(|| format!("无法从 {} 确定名称。", display(p)))
}

/// 把名称变成安全目录名（仅保留字母数字、`-`、`_`、`.`；剥离开头的分隔符与点号以防路径穿越）。
fn sanitize_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut started = false;
    for ch in name.chars() {
        if !started && (ch.is_whitespace() || ch == '/' || ch == '\\' || ch == '_' || ch == '.') {
            // 剥离开头分隔符/点号/空格/下划线，避免 "../evil" → "_evil" 这类路径穿越残留
            continue;
        }
        started = true;
        if ch.is_alphanumeric() || ch == '-' || ch == '_' || ch == '.' {
            out.push(ch);
        } else if ch.is_whitespace() || ch == '/' || ch == '\\' {
            out.push('_');
        }
        // 其它特殊字符跳过
    }
    let out = out.trim_end_matches('.').to_string();
    if out.is_empty() {
        "install".to_string()
    } else {
        out
    }
}

/// 计算目标目录：`scope/kind/<name>`。
fn dest_dir(scope: &str, kind: &str, working_dir: &str, name: &str) -> PathBuf {
    let base = if scope == "project" {
        Path::new(working_dir).join(".cncoder").join(kind)
    } else {
        home_dir()
            .map(|h| h.join(".cncoder").join(kind))
            .unwrap_or_else(|| PathBuf::from(format!(".cncoder/{kind}")))
    };
    base.join(name)
}

fn create_dir_all(p: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(p)
}

fn kind_display(kind: &str) -> &'static str {
    if kind == "skills" {
        "skill"
    } else {
        "plugin"
    }
}

// ===========================================================================
// 测试
// ===========================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::McpServerConfig;

    #[test]
    fn environment_paths_text_contains_keywords() {
        let text = environment_paths_text("E:\\proj\\demo");
        for kw in [
            "skills",
            "plugins",
            "config.toml",
            "mcp_servers.json",
            "sessions",
            "environment_paths",
            "install_skill",
            "install_mcp",
        ] {
            assert!(
                text.contains(kw),
                "environment_paths 输出应包含关键字 '{kw}'"
            );
        }
    }

    #[test]
    fn sanitize_name_removes_unsafe_chars() {
        assert_eq!(sanitize_name("My  Skill/New!"), "My__Skill_New");
        assert_eq!(sanitize_name("abc"), "abc");
        assert_eq!(sanitize_name("../evil"), "evil");
    }

    #[test]
    fn locate_skill_root_handles_nested() {
        let tmp = std::env::temp_dir().join(format!("cncoder_test_skill_{}", std::process::id()));
        let nested = tmp.join("skills").join("my-skill");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join("SKILL.md"), "---\nname: my-skill\n---\n# hi").unwrap();

        let (name, root) = locate_skill_root(&tmp).unwrap();
        assert_eq!(name, "my-skill");
        assert!(root.join("SKILL.md").exists());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn extract_skill_name_from_frontmatter() {
        let tmp = std::env::temp_dir().join(format!("cncoder_test_fm_{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let md = tmp.join("SKILL.md");
        std::fs::write(&md, "---\nname: my awesome skill\n---\nbody").unwrap();
        assert_eq!(extract_skill_name(&md).as_deref(), Some("my awesome skill"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn install_skill_copies_local_directory() {
        // 构造源 skill
        let src = std::env::temp_dir().join(format!("cncoder_test_src_{}", std::process::id()));
        std::fs::create_dir_all(src.join("scripts")).unwrap();
        std::fs::write(src.join("SKILL.md"), "---\nname: test-skill\n---\n# body").unwrap();
        std::fs::write(src.join("scripts/run.sh"), "echo hi").unwrap();

        // 目标：临时 project 下的 .cncoder/skills
        let wd = std::env::temp_dir().join(format!("cncoder_test_proj_{}", std::process::id()));
        let rt = tokio::runtime::Runtime::new().unwrap();
        let out = rt.block_on(install_skill(
            src.to_str().unwrap(),
            "project",
            wd.to_str().unwrap(),
        ));
        let out = out.unwrap();
        assert_eq!(out.name, "test-skill");
        let dest = wd.join(".cncoder/skills/test-skill");
        assert!(out.location == dest, "落点应为 {dest:?}");
        assert!(dest.join("SKILL.md").is_file());
        assert!(dest.join("scripts/run.sh").is_file());

        // 二次调用应提示"已安装"而不重复
        let rt = tokio::runtime::Runtime::new().unwrap();
        let dup = rt.block_on(install_skill(
            src.to_str().unwrap(),
            "project",
            wd.to_str().unwrap(),
        ));
        assert!(dup.unwrap().message.contains("已安装"));

        let _ = std::fs::remove_dir_all(&src);
        let _ = std::fs::remove_dir_all(&wd);
    }

    #[tokio::test]
    async fn install_mcp_at_appends_and_dedups_on_temp_path() {
        let tmp =
            std::env::temp_dir().join(format!("cncoder_test_mcp_{}.json", std::process::id()));

        let c1 = McpServerConfig {
            name: "demo".into(),
            command: "node".into(),
            args: vec!["server.js".into()],
            env: Default::default(),
            auto_connect: true,
        };
        // 首次添加
        let msg = install_mcp_at(&c1, &tmp).unwrap();
        assert!(msg.contains("demo"));
        // 从磁盘读回可解析，且只有一条
        let raw = std::fs::read_to_string(&tmp).unwrap();
        let parsed: Vec<McpServerConfig> = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].name, "demo");

        // 同名不覆盖（去重），文件仍只有一条
        let dup_msg = install_mcp_at(&c1, &tmp).unwrap();
        assert!(dup_msg.contains("已存在"));
        let raw = std::fs::read_to_string(&tmp).unwrap();
        let parsed: Vec<McpServerConfig> = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed.len(), 1);

        // 追加不同名 server
        let c2 = McpServerConfig {
            name: "second".into(),
            command: "python".into(),
            args: vec!["-m", "server"].into_iter().map(String::from).collect(),
            env: Default::default(),
            auto_connect: true,
        };
        install_mcp_at(&c2, &tmp).unwrap();
        let raw = std::fs::read_to_string(&tmp).unwrap();
        let parsed: Vec<McpServerConfig> = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed.len(), 2);

        let _ = std::fs::remove_file(&tmp);
    }
}
