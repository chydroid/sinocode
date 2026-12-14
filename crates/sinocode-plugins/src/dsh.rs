//! DSH（DeepSeek Harness）插件命令兼容层。
//!
//! 让用户在 SinoCode 的终端（TUI/REPL）或聊天输入框里直接用 DSH 的原生命令
//! 格式安装插件/技能：
//!
//! ```text
//! dsh plugin --profile web add github:alchaincyf/huashu-design
//! dsh plugin --profile web add ds-harness-remote
//! ```
//!
//! 边界（诚实兼容，不做幽灵安装）：
//! - `--profile` 是 DSH 的 profile 概念，SinoCode 无对应实体：接受但忽略，
//!   安装到 user 作用域（调用方负责向用户说明）；
//! - `github:owner/repo` 等 git 简写归一化为 HTTPS URL，走既有 `install_from_git`；
//! - 裸 npm 包名经 npm registry 的 `repository` 字段定位源码仓库，再走同一安装路径；
//! - DSH cordis 运行时插件（TS bundle）SinoCode 无法执行：若仓库内没有可安装的
//!   SKILL.md/插件包内容，明确报错拒绝安装，绝不假成功。

use crate::marketplace::{InstalledEntry, MarketplaceClient};
use crate::{PluginError, PluginResult};
use std::path::Path;
use std::time::Duration;

/// 解析后的 `dsh plugin` 命令。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DshCommand {
    /// `dsh plugin [--profile <name>] add <source>`
    Add {
        profile: Option<String>,
        source: String,
    },
    /// `add` 缺少 source 参数
    MissingSource,
    /// add 之外的子命令（remove/update/list 等）暂不支持
    Unsupported(String),
    /// 只有 `dsh plugin`，没有子命令
    Usage,
}

/// 判断输入是否为 `dsh plugin ...` 命令（也接受 `/dsh plugin ...` 写法）。
///
/// 非 dsh 输入返回 `None`，调用方应继续走普通聊天/推理流程。
/// 识别条件严格限定为前两个词 `dsh plugin`（大小写不敏感），避免误吞
/// 普通聊天文本。
pub fn parse_dsh_command(input: &str) -> Option<DshCommand> {
    let trimmed = input.trim();
    let trimmed = trimmed.strip_prefix('/').unwrap_or(trimmed).trim_start();
    let mut tokens = trimmed.split_whitespace();
    if !tokens.next()?.eq_ignore_ascii_case("dsh") {
        return None;
    }
    if !tokens.next()?.eq_ignore_ascii_case("plugin") {
        return None;
    }
    let rest: Vec<&str> = tokens.collect();
    let mut profile: Option<String> = None;
    let mut sub: Option<&str> = None;
    let mut args: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < rest.len() {
        let t = rest[i];
        if t == "--profile" {
            // 仅当下一个 token 是「纯值」时才消费：缺值、或下一个 token 是子命令
            // （add）/另一个选项时，视为 --profile 缺值，不吞掉后续 token。否则
            // `--profile add <src>` 会把 add 当 profile 名，丢失安装意图（cli-D）。
            match rest.get(i + 1) {
                Some(v) if !v.starts_with('-') && !v.eq_ignore_ascii_case("add") => {
                    profile = Some((*v).to_string());
                    i += 2;
                }
                _ => {
                    i += 1;
                }
            }
            continue;
        }
        if let Some(v) = t.strip_prefix("--profile=") {
            if !v.is_empty() {
                profile = Some(v.to_string());
            }
            i += 1;
            continue;
        }
        if sub.is_none() {
            sub = Some(t);
        } else {
            args.push(t);
        }
        i += 1;
    }
    match sub {
        None => Some(DshCommand::Usage),
        Some(s) if s.eq_ignore_ascii_case("add") => {
            let source = args.join(" ");
            if source.trim().is_empty() {
                Some(DshCommand::MissingSource)
            } else {
                Some(DshCommand::Add { profile, source })
            }
        }
        Some(other) => Some(DshCommand::Unsupported(other.to_string())),
    }
}

/// 归一化后的安装源。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DshSource {
    /// 可直接 clone 的 git URL
    Git(String),
    /// npm 包名（可带版本），需经 registry 定位源码仓库
    Npm {
        name: String,
        version: Option<String>,
    },
    /// 本地目录
    Local(String),
    /// 暂不支持的源，附原因
    Unsupported(String),
}

/// 把 DSH 的安装源写法归一化：git 简写 / git URL / npm 包名 / 本地路径。
pub fn normalize_dsh_source(source: &str) -> DshSource {
    let s = source.trim();
    if s.is_empty() {
        return DshSource::Unsupported("安装源为空".to_string());
    }
    let lower = s.to_ascii_lowercase();
    for (prefix, host) in [
        ("github:", "https://github.com/"),
        ("gitlab:", "https://gitlab.com/"),
        ("bitbucket:", "https://bitbucket.org/"),
        ("gist:", "https://gist.github.com/"),
    ] {
        if lower.starts_with(prefix) {
            let rest = &s[prefix.len()..];
            if rest.is_empty() {
                return DshSource::Unsupported(format!("{} 缺少 owner/repo", prefix));
            }
            return DshSource::Git(format!("{}{}", host, rest));
        }
    }
    // tarball 优先于 git URL 判定：https://…/p.tgz 是 tarball 不是仓库
    if lower.ends_with(".tgz") || lower.ends_with(".tar.gz") {
        return DshSource::Unsupported(
            "暂不支持 tarball（.tgz/.tar.gz）安装源，请用 git 仓库或 npm 包名".to_string(),
        );
    }
    // npm repository 常见前缀 git+https:// / git+ssh:// 等
    let stripped = s.strip_prefix("git+").unwrap_or(s);
    let lower2 = stripped.to_ascii_lowercase();
    if lower2.starts_with("https://") || lower2.starts_with("http://") || lower2.starts_with("git@")
    {
        return DshSource::Git(stripped.to_string());
    }
    if let Some(rest) = stripped.strip_prefix("git://") {
        return DshSource::Git(format!("https://{}", rest));
    }
    if let Some(rest) = stripped.strip_prefix("ssh://git@") {
        return DshSource::Git(format!("https://{}", rest));
    }
    if lower2.starts_with("file:") {
        let path = s
            .strip_prefix("file://")
            .or_else(|| s.strip_prefix("file:"))
            .unwrap_or(s);
        return DshSource::Local(path.to_string());
    }
    // 本地路径必须显式：./ ../ / \ 或 Windows 盘符。
    // 不用 Path::exists() 判定——裸 npm 包名碰巧与当前目录下某目录同名时
    // 会被误吞为本地安装（DSH/npm 语义：裸名一律是 npm spec）。
    if s.starts_with("./")
        || s.starts_with("../")
        || s.starts_with('/')
        || s.starts_with('\\')
        || (s.len() >= 3
            && s.as_bytes()[1] == b':'
            && (s.as_bytes()[2] == b'\\' || s.as_bytes()[2] == b'/'))
    {
        return DshSource::Local(s.to_string());
    }
    // npm 语义：无 scope 的 owner/repo 简写 = GitHub 仓库
    if !s.starts_with('@') && !s.contains('@') && s.split('/').count() == 2 {
        let mut parts = s.splitn(2, '/');
        let owner = parts.next().unwrap_or("");
        let repo = parts.next().unwrap_or("");
        let seg_ok = |x: &str| {
            !x.is_empty()
                && x.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-._".contains(c))
        };
        if seg_ok(owner) && seg_ok(repo) {
            return DshSource::Git(format!("https://github.com/{}/{}", owner, repo));
        }
    }
    if let Some((name, version)) = split_npm_spec(s) {
        return DshSource::Npm { name, version };
    }
    DshSource::Unsupported(format!(
        "无法识别的安装源: {}（支持 github:owner/repo、git URL、npm 包名、本地路径）",
        s
    ))
}

/// 拆分 npm 包 spec：`name[@version]` 或 `@scope/name[@version]`。
/// 不像合法 npm 包名时返回 `None`。
fn split_npm_spec(s: &str) -> Option<(String, Option<String>)> {
    if s.contains("://") || s.contains(char::is_whitespace) {
        return None;
    }
    let (name, version) = if let Some(stripped) = s.strip_prefix('@') {
        // scoped 包：第二个 @ 才是版本分隔符
        match stripped.find('@') {
            Some(idx) => (&s[..idx + 1], Some(s[idx + 2..].to_string())),
            None => (s, None),
        }
    } else {
        match s.find('@') {
            Some(idx) => (&s[..idx], Some(s[idx + 1..].to_string())),
            None => (s, None),
        }
    };
    if name.is_empty() || name.len() > 214 {
        return None;
    }
    let valid_chars = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || "-._~".contains(c);
    if let Some(rest) = name.strip_prefix('@') {
        let (scope, pkg) = rest.split_once('/')?;
        if scope.is_empty()
            || pkg.is_empty()
            || !scope.chars().all(valid_chars)
            || !pkg.chars().all(valid_chars)
        {
            return None;
        }
    } else if !name.chars().all(valid_chars) {
        return None;
    }
    if let Some(v) = &version {
        if v.is_empty() {
            return None;
        }
    }
    Some((name.to_string(), version))
}

/// 把 npm registry 的 `repository.url` 归一化为可 clone 的 HTTPS URL。
fn normalize_repo_url(url: &str) -> String {
    let mut u = url.trim().to_string();
    if let Some(rest) = u.strip_prefix("git+") {
        u = rest.to_string();
    }
    if let Some(rest) = u.strip_prefix("git://") {
        u = format!("https://{}", rest);
    }
    if let Some(rest) = u.strip_prefix("ssh://git@") {
        u = format!("https://{}", rest);
    }
    if let Some(rest) = u.strip_prefix("git@github.com:") {
        u = format!("https://github.com/{}", rest);
    }
    if !u.contains("://") {
        if let Some(rest) = u.strip_prefix("github:") {
            u = format!("https://github.com/{}", rest);
        } else if let Some(rest) = u.strip_prefix("gitlab:") {
            u = format!("https://gitlab.com/{}", rest);
        } else if let Some(rest) = u.strip_prefix("bitbucket:") {
            u = format!("https://bitbucket.org/{}", rest);
        } else if u.split('/').count() == 2 && !u.contains(char::is_whitespace) {
            // npm 允许的 "owner/repo" 简写，默认 GitHub
            u = format!("https://github.com/{}", u);
        }
    }
    u
}

/// npm registry 元数据中定位源码仓库所需的信息。
#[derive(Debug, Clone)]
pub struct NpmPackageInfo {
    pub name: String,
    pub version: String,
    pub repo_url: Option<String>,
    pub repo_directory: Option<String>,
    /// 是否 DSH cordis 运行时插件（TS bundle）：无可安装内容时给出诚实解释
    pub is_dsh_bundle: bool,
}

/// 查询 npm registry，取指定版本（缺省 latest）的 repository 信息。
/// 主源 registry.npmjs.org，网络失败时回退 npmmirror（与 DSH 行为一致）。
pub async fn resolve_npm_package(
    name: &str,
    version: Option<&str>,
) -> PluginResult<NpmPackageInfo> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| PluginError::Other(format!("创建 HTTP 客户端失败: {}", e)))?;
    let registries = [
        format!("https://registry.npmjs.org/{}", name),
        format!("https://registry.npmmirror.com/{}", name),
    ];
    let mut last_err = String::new();
    for url in registries {
        let resp = match client
            .get(&url)
            .header("Accept", "application/json")
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                last_err = format!("{}: {}", url, e);
                continue;
            }
        };
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Err(PluginError::Other(format!("npm 包不存在: {}", name)));
        }
        if !resp.status().is_success() {
            last_err = format!("{}: HTTP {}", url, resp.status());
            continue;
        }
        let json: serde_json::Value = match resp.json().await {
            Ok(v) => v,
            Err(e) => {
                last_err = format!("{}: {}", url, e);
                continue;
            }
        };
        return parse_npm_metadata(name, version, &json);
    }
    Err(PluginError::Other(format!(
        "查询 npm registry 失败（{}）: {}",
        name, last_err
    )))
}

fn parse_npm_metadata(
    name: &str,
    version: Option<&str>,
    json: &serde_json::Value,
) -> PluginResult<NpmPackageInfo> {
    let v = match version {
        Some(v) => {
            // dist-tag 别名（如 pkg@latest / pkg@next）解析为实际版本号
            if let Some(tagged) = json["dist-tags"][v].as_str() {
                tagged.to_string()
            } else {
                v.to_string()
            }
        }
        None => json["dist-tags"]["latest"]
            .as_str()
            .ok_or_else(|| PluginError::Other(format!("npm 包 {} 无 latest 版本标签", name)))?
            .to_string(),
    };
    let ver = json["versions"]
        .get(&v)
        .ok_or_else(|| PluginError::Other(format!("npm 包 {} 无版本 {}", name, v)))?;
    let repo = &ver["repository"];
    let repo_url_raw = repo.as_str().or_else(|| repo["url"].as_str());
    let repo_url = repo_url_raw.map(normalize_repo_url);
    let repo_directory = repo["directory"].as_str().map(|s| s.to_string());
    let is_dsh_bundle = ver["keywords"]
        .as_array()
        .map(|a| a.iter().any(|k| k.as_str() == Some("dsh-plugin")))
        .unwrap_or(false)
        || ver["dsh"]["bundle"].is_object();
    Ok(NpmPackageInfo {
        name: name.to_string(),
        version: v,
        repo_url,
        repo_directory,
        is_dsh_bundle,
    })
}

/// 执行 `dsh plugin add <source>` 的安装（CLI/TUI/REPL/GUI 共用）。
///
/// 只负责安装落盘；运行时热加载由调用方完成（CLI `reload_plugin_runtime`、
/// GUI 同名函数 + refresh-plugins），保证装完即可用。
pub async fn install_dsh_source(
    source: &str,
    scope: &str,
    project_root: Option<&Path>,
) -> PluginResult<InstalledEntry> {
    let client = MarketplaceClient::new();
    match normalize_dsh_source(source) {
        DshSource::Git(url) => client.install_from_git(&url, scope, project_root).await,
        DshSource::Local(path) => {
            client
                .install_from_path(Path::new(&path), scope, project_root)
                .await
        }
        DshSource::Npm { name, version } => {
            let info = resolve_npm_package(&name, version.as_deref()).await?;
            let Some(repo_url) = info.repo_url else {
                return Err(PluginError::Other(format!(
                    "npm 包 {} 未声明 repository，无法定位源码仓库安装",
                    name
                )));
            };
            // monorepo 子目录：GitHub URL 用 /tree/<branch>/<path> 指定子路径。
            // clone 阶段忽略 branch 占位符、用仓库默认分支，故 HEAD 占位即可。
            let target = match info.repo_directory.as_deref() {
                Some(dir) if !dir.is_empty() && dir != "." && repo_url.contains("github.com") => {
                    format!(
                        "{}/tree/HEAD/{}",
                        repo_url.trim_end_matches('/'),
                        dir.trim_matches('/')
                    )
                }
                _ => repo_url,
            };
            match client.install_from_git(&target, scope, project_root).await {
                Ok(entry) => Ok(entry),
                Err(e) => {
                    if info.is_dsh_bundle && e.to_string().contains("未找到可安装内容") {
                        Err(PluginError::Other(format!(
                            "「{}」是 DSH cordis 运行时插件（TS bundle），SinoCode 不运行 DSH TS 本体，\
                             其仓库也没有可安装的 SKILL.md/插件包内容，无法安装为可用插件。\
                             此类插件通常属 LLM 适配器、Web UI 面板、远程控制或工具流水线型，\
                             深度绑定 DSH 的 cordis 宿主服务（如 llm/webServer/session），\
                             SinoCode 的 Rust agent 与 Tauri GUI 架构无法承载。\
                             请在 DSH 本体中使用原命令安装，或改装含 SKILL.md 的技能仓库。",
                            name
                        )))
                    } else {
                        Err(e)
                    }
                }
            }
        }
        DshSource::Unsupported(reason) => Err(PluginError::Other(reason)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_full_command_with_profile() {
        let cmd = parse_dsh_command("dsh plugin --profile web add github:alchaincyf/huashu-design")
            .expect("应识别为 dsh 命令");
        assert_eq!(
            cmd,
            DshCommand::Add {
                profile: Some("web".to_string()),
                source: "github:alchaincyf/huashu-design".to_string(),
            }
        );
    }

    #[test]
    fn parse_without_profile_and_npm_name() {
        let cmd = parse_dsh_command("dsh plugin add ds-harness-remote").expect("应识别");
        assert_eq!(
            cmd,
            DshCommand::Add {
                profile: None,
                source: "ds-harness-remote".to_string(),
            }
        );
    }

    #[test]
    fn parse_slash_prefix_case_insensitive_and_equals_profile() {
        let cmd = parse_dsh_command("/DSH Plugin --profile=web ADD github:a/b").expect("应识别");
        assert_eq!(
            cmd,
            DshCommand::Add {
                profile: Some("web".to_string()),
                source: "github:a/b".to_string(),
            }
        );
    }

    #[test]
    fn parse_unsupported_subcommand_and_usage() {
        assert_eq!(
            parse_dsh_command("dsh plugin remove x"),
            Some(DshCommand::Unsupported("remove".to_string()))
        );
        assert_eq!(parse_dsh_command("dsh plugin"), Some(DshCommand::Usage));
        assert_eq!(
            parse_dsh_command("dsh plugin add"),
            Some(DshCommand::MissingSource)
        );
    }

    /// cli-D：`--profile` 不得把子命令/选项吞成自己的值。
    #[test]
    fn profile_does_not_swallow_subcommand_or_option() {
        // --profile 后紧跟 add：add 是子命令而非 profile 值，应正常解析为 add。
        assert_eq!(
            parse_dsh_command("dsh plugin --profile add github:a/b"),
            Some(DshCommand::Add {
                profile: None,
                source: "github:a/b".to_string(),
            })
        );
        // --profile 后紧跟另一个选项：不吞掉该选项。
        assert_eq!(
            parse_dsh_command("dsh plugin --profile --profile=web add github:a/b"),
            Some(DshCommand::Add {
                profile: Some("web".to_string()),
                source: "github:a/b".to_string(),
            })
        );
        // --profile 结尾缺值：不越界，返回 Usage。
        assert_eq!(
            parse_dsh_command("dsh plugin --profile"),
            Some(DshCommand::Usage)
        );
    }

    #[test]
    fn parse_non_dsh_returns_none() {
        for input in [
            "hello world",
            "dsh something else",
            "请帮我运行 dsh plugin add x",
            "plugin dsh add x",
            "",
        ] {
            assert!(parse_dsh_command(input).is_none(), "{input:?} 不应识别");
        }
    }

    #[test]
    fn normalize_git_shorthands() {
        assert_eq!(
            normalize_dsh_source("github:alchaincyf/huashu-design"),
            DshSource::Git("https://github.com/alchaincyf/huashu-design".to_string())
        );
        assert_eq!(
            normalize_dsh_source("gitlab:owner/repo"),
            DshSource::Git("https://gitlab.com/owner/repo".to_string())
        );
        assert_eq!(
            normalize_dsh_source("GitHub:Owner/Repo"),
            DshSource::Git("https://github.com/Owner/Repo".to_string())
        );
    }

    #[test]
    fn normalize_git_urls() {
        assert_eq!(
            normalize_dsh_source("git+https://github.com/a/b.git"),
            DshSource::Git("https://github.com/a/b.git".to_string())
        );
        assert_eq!(
            normalize_dsh_source("git://github.com/a/b.git"),
            DshSource::Git("https://github.com/a/b.git".to_string())
        );
        assert_eq!(
            normalize_dsh_source("ssh://git@github.com/a/b.git"),
            DshSource::Git("https://github.com/a/b.git".to_string())
        );
        assert_eq!(
            normalize_dsh_source("git@github.com:a/b.git"),
            DshSource::Git("git@github.com:a/b.git".to_string())
        );
    }

    #[test]
    fn normalize_npm_names() {
        assert_eq!(
            normalize_dsh_source("ds-harness-remote"),
            DshSource::Npm {
                name: "ds-harness-remote".to_string(),
                version: None
            }
        );
        assert_eq!(
            normalize_dsh_source("@scope/pkg@1.2.3"),
            DshSource::Npm {
                name: "@scope/pkg".to_string(),
                version: Some("1.2.3".to_string())
            }
        );
        assert_eq!(
            normalize_dsh_source("pkg@0.6.10"),
            DshSource::Npm {
                name: "pkg".to_string(),
                version: Some("0.6.10".to_string())
            }
        );
    }

    #[test]
    fn normalize_local_and_unsupported() {
        assert_eq!(
            normalize_dsh_source("./my-skill"),
            DshSource::Local("./my-skill".to_string())
        );
        assert_eq!(
            normalize_dsh_source("file:///tmp/skill"),
            DshSource::Local("/tmp/skill".to_string())
        );
        assert!(matches!(
            normalize_dsh_source("https://x.com/p.tgz"),
            DshSource::Unsupported(_)
        ));
        assert!(matches!(
            normalize_dsh_source("UPPER CASE NAME"),
            DshSource::Unsupported(_)
        ));
    }

    #[test]
    fn normalize_owner_repo_shorthand_and_no_exists_hijack() {
        // npm 语义：owner/repo 简写 = GitHub
        assert_eq!(
            normalize_dsh_source("alchaincyf/huashu-design"),
            DshSource::Git("https://github.com/alchaincyf/huashu-design".to_string())
        );
        // 裸名即使与当前目录下已有目录同名，也不得被误吞为本地安装
        assert_eq!(
            normalize_dsh_source("docs"),
            DshSource::Npm {
                name: "docs".to_string(),
                version: None
            }
        );
    }

    #[test]
    fn npm_metadata_dist_tag_alias() {
        let json = serde_json::json!({
            "dist-tags": { "latest": "1.0.0", "next": "2.0.0-beta.1" },
            "versions": {
                "1.0.0": { "repository": "github:o/r" },
                "2.0.0-beta.1": { "repository": "github:o/r" }
            }
        });
        let info = parse_npm_metadata("pkg", Some("next"), &json).expect("dist-tag 应解析");
        assert_eq!(info.version, "2.0.0-beta.1");
        let info = parse_npm_metadata("pkg", Some("latest"), &json).expect("dist-tag 应解析");
        assert_eq!(info.version, "1.0.0");
    }

    #[test]
    fn repo_url_normalization() {
        assert_eq!(
            normalize_repo_url("git+https://github.com/liguobao/ds-harness-remote.git"),
            "https://github.com/liguobao/ds-harness-remote.git"
        );
        assert_eq!(
            normalize_repo_url("git+ssh://git@github.com/a/b.git"),
            "https://github.com/a/b.git"
        );
        assert_eq!(
            normalize_repo_url("git@github.com:a/b.git"),
            "https://github.com/a/b.git"
        );
        assert_eq!(
            normalize_repo_url("owner/repo"),
            "https://github.com/owner/repo"
        );
        assert_eq!(
            normalize_repo_url("github:owner/repo"),
            "https://github.com/owner/repo"
        );
    }

    #[test]
    fn npm_metadata_dsh_bundle_detection() {
        let json = serde_json::json!({
            "dist-tags": { "latest": "0.6.10" },
            "versions": {
                "0.6.10": {
                    "repository": {
                        "type": "git",
                        "url": "git+https://github.com/liguobao/ds-harness-remote.git",
                        "directory": "packages/plugin"
                    },
                    "keywords": ["dsh", "dsh-plugin"],
                    "dsh": { "bundle": { "patch": "./cordis.patch.yml" } }
                }
            }
        });
        let info = parse_npm_metadata("ds-harness-remote", None, &json).expect("应解析成功");
        assert_eq!(info.version, "0.6.10");
        assert_eq!(
            info.repo_url.as_deref(),
            Some("https://github.com/liguobao/ds-harness-remote.git")
        );
        assert_eq!(info.repo_directory.as_deref(), Some("packages/plugin"));
        assert!(info.is_dsh_bundle);
    }

    #[test]
    fn npm_metadata_string_repository_and_missing_version() {
        let json = serde_json::json!({
            "dist-tags": { "latest": "1.0.0" },
            "versions": { "1.0.0": { "repository": "github:owner/repo" } }
        });
        let info = parse_npm_metadata("pkg", None, &json).expect("应解析成功");
        assert_eq!(
            info.repo_url.as_deref(),
            Some("https://github.com/owner/repo")
        );
        assert!(!info.is_dsh_bundle);
        assert!(parse_npm_metadata("pkg", Some("9.9.9"), &json).is_err());
    }
}
