//! =============================================================================
//! CLI provider 配置命令（v1.0.442 新增）
//! =============================================================================
//!
//! # 为什么要这个模块
//!
//! 此前 CLI 只能读配置和切默认模型，**没有任何创建 provider 条目的路径**。
//! 结果是：只安装 CLI 的用户根本配不出可用的 provider —— `sinocode config set
//! general.default_provider X` 能改默认值，但 `X` 这个条目不存在，
//! 配置形同虚设。用户诉求是 CLI 必须能独立完成大模型配置，不能依赖 GUI。
//!
//! # 与 GUI 的关系
//!
//! 编排逻辑全部委托给 `sinocode_core::provider_config` 的纯函数 ——
//! 与 `gui/src-tauri` 共用同一份实现，避免两边行为漂移
//! （GUI 那边编码了 6 处历史修复：模型列表清洗、api_keys 小写化、
//! 重命名迁移 key 等，维护两份必然走偏）。
//!
//! # api_key 的安全处理
//!
//! **刻意不提供 `--api-key <明文>` 参数**。命令行参数会进 shell history
//! （`~/.bash_history` / `ConsoleHost_history.txt`）且在 `ps` / 任务管理器里
//! 可见。三条安全路径：
//! 1. `--api-key-env VAR`（默认，推荐）：只记环境变量名，明文永不进配置
//! 2. `--key-source prompt`：TTY 隐藏输入，不回显、不进 history
//! 3. `--key-source plaintext --api-key-stdin`：明文走 stdin 管道（CI 场景），
//!    绕过 argv；落盘前必须显式 `--yes` 确认
//!
//! 所有回显一律经 `mask_secret` 脱敏。

use anyhow::{bail, Context, Result};
use clap::{Args, Subcommand, ValueEnum};
use sinocode_core::config::{ProviderEntry, SinoCodeConfig};
use sinocode_core::provider_config::{
    lookup_api_keys, remove_provider, reorder_providers, upsert_provider, ProviderUpsertRequest,
};

/// provider 子命令
#[derive(Subcommand, Debug)]
pub enum ProviderAction {
    /// 列出全部已配置的 provider
    List,

    /// 查看单个 provider 的详情（API Key 只显示来源，不显示值）
    Show { name: String },

    /// 添加或更新 provider（名字已存在则更新）
    ///
    /// 注意：变体名 `Add` 经 clap 派生后命令名就是 `add`，
    /// 不能再加 `visible_alias = "add"`（clap debug_assert 会报
    /// "command `add` alias `add` is duplicated" 并 panic）。
    Add(Box<ProviderAddArgs>),

    /// 删除 provider
    #[command(visible_alias = "rm")]
    Remove {
        name: String,
        /// 跳过确认（供非交互 / CI 使用）
        #[arg(long)]
        yes: bool,
    },

    /// 切换默认 provider（并落盘）
    Use {
        name: String,
        /// 同时把默认模型设为该 provider 下的指定模型
        #[arg(long)]
        model: Option<String>,
    },

    /// 重新排序 provider（第一个成为默认，并派生 fallback_models）
    Reorder {
        /// 完整的新顺序（必须包含全部 provider）
        #[arg(required = true)]
        names: Vec<String>,
    },

    /// 测试 provider 连通性（真实发一次最小请求）
    ///
    /// 变体名 `Test` 的命令名就是 `test`，无需重复别名（同上）。
    Test {
        /// provider 名称；省略则测试全部
        name: Option<String>,
    },

    /// 显示当前实际生效的配置文件路径
    Path,

    /// Magpie 本地网关（探测 / 接入 / 断开 / 刷新模型）
    Magpie {
        #[command(subcommand)]
        action: MagpieAction,
    },
}

/// Magpie 子命令
#[derive(Subcommand, Debug)]
pub enum MagpieAction {
    /// 显示探测结果与接入状态
    Status,
    /// 检测并接入 Magpie（自动拉取模型目录，设为默认）
    On,
    /// 断开 Magpie 并恢复接入前的默认 provider / 模型
    Off,
    /// 刷新 Magpie 模型目录（保留当前选中模型）
    Models,
}

/// API Key 的来源方式
#[derive(ValueEnum, Clone, Debug, PartialEq, Eq)]
pub enum KeySource {
    /// 只记录环境变量名，明文不进配置文件（默认，推荐）
    Env,
    /// 从终端隐藏输入（不回显、不进 shell history）
    Prompt,
    /// 明文写入配置文件（会告警并要求确认）
    Plaintext,
}

/// 配置写入的作用域
#[derive(ValueEnum, Clone, Debug, PartialEq, Eq)]
pub enum ScopeArg {
    /// 用户级 `~/.sinocode/config.toml`（默认）
    User,
    /// 项目级 `./.sinocode/config.toml`
    Project,
    /// 当前实际生效的那份（项目级优先，没有则用户级）
    Active,
}

/// `provider add` 的参数
#[derive(Args, Debug)]
pub struct ProviderAddArgs {
    /// provider 名称（唯一标识，不能含 / \ ..）
    #[arg(long)]
    pub name: String,

    /// provider 类型：openai / anthropic / deepseek / qwen / zhipu / ollama / custom
    #[arg(long, default_value = "openai")]
    pub provider_type: String,

    /// API 基础 URL（如 https://openrouter.ai/api/v1）
    #[arg(long)]
    pub base_url: Option<String>,

    /// 默认模型（省略则取可用列表第一个）
    #[arg(long)]
    pub model: Option<String>,

    /// 可用模型（可重复传入）
    #[arg(long = "available-model")]
    pub available_models: Vec<String>,

    /// API Key 所在的环境变量名（推荐方式，明文不落盘）
    #[arg(long)]
    pub api_key_env: Option<String>,

    /// 追加的 API Key 环境变量名（可重复，也可逗号分隔）
    ///
    /// 与 `--api-key-env` 一起构成这个提供商的 key 池：`--api-key-env` 永远是第一把，
    /// 追加的按给出顺序排在后面。第一把返回 429/配额错误时运行期自动切到下一把。
    #[arg(long = "api-key-envs", value_delimiter = ',')]
    pub api_key_envs: Vec<String>,

    /// API Key 的来源方式
    #[arg(long, value_enum, default_value = "env")]
    pub key_source: KeySource,

    /// 明文 key 从 stdin 读（避免进 shell history；仅配合 --key-source plaintext）
    #[arg(long)]
    pub api_key_stdin: bool,

    /// 是否把该 provider 设为默认
    #[arg(long)]
    pub set_default: bool,

    /// 写入作用域
    #[arg(long, value_enum, default_value = "user")]
    pub scope: ScopeArg,

    /// 明文落盘等破坏性操作的确认标志
    #[arg(long)]
    pub yes: bool,
}

/// 掩码敏感值（前 4 后 4）
fn mask_secret(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= 8 {
        "*".repeat(chars.len())
    } else {
        let prefix: String = chars[..4].iter().collect();
        let suffix: String = chars[chars.len() - 4..].iter().collect();
        format!("{}****{}", prefix, suffix)
    }
}

/// 加载配置并按 scope 决定保存目标
///
/// # 作用域问题（既存 bug 的修复）
///
/// `SinoCodeConfig::save()` 恒定写 `~/.sinocode/config.toml`，而
/// `find_config_file()` 是**项目级优先**。于是本仓库（含 `.sinocode/` 目录）
/// 里跑 `sinocode config set` 会静默写到用户目录，但下次启动读到的是项目目录 ——
/// 表现为「配置改了却不生效」。这里显式按 scope 选路径，并把实际写入的路径
/// 打印出来，让用户看得见。
///
/// # 写盘基线（P1 泄漏修复）
///
/// 基线是**目标作用域文件自己的内容**（[`SinoCodeConfig::load_scope_file`]），
/// 不再是 [`SinoCodeConfig::load()`] 的深合并结果——合并结果会把另一作用域的
/// 明文 API Key、feishu secret 等敏感字段整体物化进目标文件（项目级 config.toml
/// 可能随 git 泄漏），未信任工作区时还会把项目自身配置覆盖丢失。
/// 需要**合并视图做校验**的命令（provider use 的存在性检查等）另行调
/// [`SinoCodeConfig::load()`]，两者职责分离。
pub(crate) fn load_and_target(scope: &ScopeArg) -> Result<(SinoCodeConfig, std::path::PathBuf)> {
    let user_path = SinoCodeConfig::user_config_path_pub()
        .context("无法定位用户级配置目录（HOME/USERPROFILE 未设置？）")?;
    let path = match scope {
        ScopeArg::User => user_path,
        ScopeArg::Project => {
            let cwd = std::env::current_dir().context("获取当前目录失败")?;
            cwd.join(".sinocode").join("config.toml")
        }
        ScopeArg::Active => SinoCodeConfig::find_config_file().unwrap_or(user_path),
    };
    let config = SinoCodeConfig::load_scope_file(&path);
    Ok((config, path))
}

/// 保存到指定路径（复用 core 的原子写）
pub(crate) fn save_to(config: &SinoCodeConfig, path: &std::path::Path) -> Result<()> {
    config
        .save_to_file(path)
        .with_context(|| format!("保存配置到 {} 失败", path.display()))
}

/// 收集明文 API Key 池（按 key_source 决定来源）
///
/// 返回空 Vec 表示不需要写入明文 key。
///
/// stdin 模式支持一次给多把：**每行一把**（或空白分隔），便于 CI 里
/// `printf '%s\n' $K1 $K2 | sinocode provider add --key-source plaintext --api-key-stdin`。
fn collect_plaintext_key(args: &ProviderAddArgs) -> Result<Vec<String>> {
    let keys = match args.key_source {
        KeySource::Env => Vec::new(),
        KeySource::Plaintext => {
            if !args.api_key_stdin {
                bail!(
                    "为避免 API Key 进入 shell history 与进程列表，明文模式必须配 --api-key-stdin。\n\
                     例：echo \"$MY_KEY\" | sinocode provider add --name x --key-source plaintext --api-key-stdin ...\n\
                     多把 key：每行一把。\n\
                     更推荐：--api-key-env MY_KEY_VAR（只记变量名，明文不落盘）"
                );
            }
            use std::io::Read;
            let mut buf = String::new();
            std::io::stdin().read_to_string(&mut buf)?;
            // 按行/空白切分：一行一把 key，顺序即优先级
            let mut out: Vec<String> = Vec::new();
            for raw in buf.split_whitespace() {
                if !out.iter().any(|k| k == raw) {
                    out.push(raw.to_string());
                }
            }
            if out.is_empty() {
                bail!("从 stdin 读到的 API Key 为空");
            }
            out
        }
        KeySource::Prompt => {
            // 隐藏输入：优先 rpassword（不回显），不可用时退回读取但不打印
            match rpassword::prompt_password("请输入 API Key（输入不回显）: ") {
                Ok(k) if !k.trim().is_empty() => vec![k.trim().to_string()],
                Ok(_) => bail!("API Key 为空"),
                Err(e) => bail!("读取 API Key 失败: {}", e),
            }
        }
    };
    Ok(keys)
}

/// 明文落盘前的风险确认
///
/// 明文 key 写入 `config.toml` 后，同机其他用户可能读到，且不会自动清理。
/// 交互式要求显式确认；非交互式必须给 `--yes`，否则拒绝执行 ——
/// 不给「默认同意」这种选项，因为默认值必须是安全的。
fn confirm_plaintext(args: &ProviderAddArgs, path: &std::path::Path) -> Result<()> {
    if args.yes {
        return Ok(());
    }
    println!("⚠️  警告：即将把 API Key **明文**写入 {}", path.display());
    println!("   该文件可被同机其他用户读取，且不会自动清理。");
    println!(
        "   推荐改用 --api-key-env {}（仅记录环境变量名，明文永不落盘）",
        args.api_key_env.as_deref().unwrap_or("YOUR_KEY_VAR")
    );
    if !crate::tty_enabled() {
        bail!("非交互式终端无法确认明文落盘。确认无误后请加 --yes 显式授权。");
    }
    use std::io::Write;
    print!("确认继续？输入 y 继续: ");
    let _ = std::io::stdout().flush();
    let mut answer = String::new();
    // 必须用 read_line：read_to_string 会一直阻塞到 EOF（Ctrl+Z/Ctrl+D），
    // 交互式确认表现为命令卡死。
    std::io::stdin().read_line(&mut answer)?;
    let answer = answer.trim().to_lowercase();
    if answer != "y" && answer != "yes" {
        bail!("已取消");
    }
    Ok(())
}

/// provider 子命令入口
///
/// **必须是 async**：子命令分发点在 tokio runtime 内（`#[tokio::main]`）。
/// 此前这里用 `block_on` 自建 runtime，实测直接 panic：
/// `Cannot start a runtime from within a runtime` —— 嵌套 runtime 是明确禁止的。
pub async fn handle_provider(action: ProviderAction) -> Result<()> {
    match action {
        ProviderAction::List => handle_list(),
        ProviderAction::Show { name } => handle_show(&name),
        ProviderAction::Add(args) => handle_add(*args),
        ProviderAction::Remove { name, yes } => handle_remove(&name, yes),
        ProviderAction::Use { name, model } => handle_use(&name, model.as_deref()),
        ProviderAction::Reorder { names } => handle_reorder(&names),
        ProviderAction::Test { name } => handle_test(name.as_deref()).await,
        ProviderAction::Path => handle_path(),
        ProviderAction::Magpie { action } => handle_magpie(action).await,
    }
}

fn handle_list() -> Result<()> {
    let config = SinoCodeConfig::load();
    if config.general.providers.is_empty() {
        println!("📋 未配置任何 provider。");
        println!();
        println!("   添加一个（推荐用环境变量存 key，明文不落盘）：");
        println!("     sinocode provider add --name my-llm \\");
        println!("       --provider-type openai \\");
        println!("       --base-url https://api.example.com/v1 \\");
        println!("       --model gpt-4o \\");
        println!("       --available-model gpt-4o \\");
        println!("       --api-key-env MY_LLM_API_KEY --set-default");
        println!();
        println!(
            "   配置文件位置：{}",
            SinoCodeConfig::find_config_file()
                .or_else(SinoCodeConfig::user_config_path_pub)
                .unwrap_or_default()
                .display()
        );
        return Ok(());
    }

    println!(
        "📋 已配置的 provider（{} 个）:",
        config.general.providers.len()
    );
    println!();
    for (i, p) in config.general.providers.iter().enumerate() {
        let is_default = p.name == config.general.default_provider;
        let marker = if is_default { "★" } else { " " };
        println!("{} {}. {}", marker, i + 1, p.name);
        println!("      类型: {}", p.provider_type);
        println!("      模型: {}", p.model);
        if !p.available_models.is_empty() {
            println!("      可用: {}", p.available_models.join(", "));
        }
        if let Some(b) = p.base_url.as_deref() {
            println!("      地址: {}", b);
        }
        match describe_key_source(&config, p) {
            Some(s) => println!("      密钥: {}", s),
            None => println!("      密钥: ⚠️  未配置（该 provider 将无法调用）"),
        }
    }
    println!();
    println!("★ = 当前默认 provider");
    if !config.general.fallback_models.is_empty() {
        println!("降级链: {}", config.general.fallback_models.join(" → "));
    }
    Ok(())
}

/// 描述密钥来源（**绝不输出明文**）
///
/// 多把 key 时只报把数与变量名/掩码，值一律不外泄 —— 用户需要知道「池里有几把、
/// 哪一路没就位」，但不需要（也不能）在终端里看到 key 本身。
fn describe_key_source(config: &SinoCodeConfig, entry: &ProviderEntry) -> Option<String> {
    let names = entry.env_var_names();
    if !names.is_empty() {
        // 只说「环境变量已配置/未配置」，不读值 —— 少一处泄露面
        let missing = names
            .iter()
            .filter(|var| {
                SinoCodeConfig::env_var_current(var)
                    .unwrap_or_default()
                    .is_empty()
            })
            .count();
        let pool = if names.len() > 1 {
            format!("，共 {} 把可轮换", names.len())
        } else {
            String::new()
        };
        let mark = if missing == 0 {
            "✓".to_string()
        } else if missing == names.len() {
            "⚠️ 变量未设置".to_string()
        } else {
            format!("✓（另有 {} 个变量未设置）", missing)
        };
        return Some(format!("环境变量 {} {}{}", names.join(", "), mark, pool));
    }
    let keys = lookup_api_keys(&config.api_keys, &entry.name);
    if keys.is_empty() {
        return None;
    }
    let masked = keys
        .iter()
        .map(|k| mask_secret(k))
        .collect::<Vec<_>>()
        .join(", ");
    let pool = if keys.len() > 1 {
        format!("，共 {} 把可轮换", keys.len())
    } else {
        String::new()
    };
    Some(format!("明文 {}（已存于配置文件{}）", masked, pool))
}

fn handle_show(name: &str) -> Result<()> {
    let config = SinoCodeConfig::load();
    let Some(p) = config.general.providers.iter().find(|p| p.name == name) else {
        bail!(
            "provider '{}' 不存在。已配置: {}",
            name,
            if config.general.providers.is_empty() {
                "（无）".to_string()
            } else {
                config
                    .general
                    .providers
                    .iter()
                    .map(|p| p.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        );
    };
    println!("📋 provider: {}", p.name);
    println!("   类型: {}", p.provider_type);
    println!("   默认模型: {}", p.model);
    println!("   可用模型: {}", p.available_models.join(", "));
    println!("   地址: {}", p.base_url.as_deref().unwrap_or("（默认）"));
    match describe_key_source(&config, p) {
        Some(s) => println!("   密钥来源: {}", s),
        None => println!("   密钥来源: ⚠️  未配置"),
    }
    println!(
        "   当前默认: {}",
        if p.name == config.general.default_provider {
            "是"
        } else {
            "否"
        }
    );
    Ok(())
}

fn handle_add(args: ProviderAddArgs) -> Result<()> {
    let (mut config, path) = load_and_target(&args.scope)?;

    let plaintext = collect_plaintext_key(&args)?;
    if !plaintext.is_empty() {
        confirm_plaintext(&args, &path)?;
    }

    // 环境变量名合法性预检：运行期 `env_var_current` 只认 `[A-Za-z0-9_]`，
    // 名字里带 `-` 或非 ASCII 时永远解析不到，用户对着已 export 的变量排查
    // 半天也找不到原因——在入口就 fail-fast 并说清楚
    let valid_env_name = |name: &str| {
        !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    };
    for name in args
        .api_key_env
        .iter()
        .chain(args.api_key_envs.iter())
        .map(String::as_str)
        .filter(|n| !n.trim().is_empty())
    {
        if !valid_env_name(name.trim()) {
            bail!(
                "环境变量名 '{name}' 不合法：只能包含字母、数字和下划线（不能有 '-'、空格或非 ASCII 字符）"
            );
        }
    }

    // 可用模型：显式传入优先；只给了 --model 时自动补进列表
    let mut available_models = args.available_models.clone();
    if available_models.is_empty() {
        if let Some(m) = args.model.as_deref() {
            if !m.trim().is_empty() {
                available_models.push(m.to_string());
            }
        }
    }

    // key-source=env 且给了 --api-key-env / --api-key-envs：视为「显式设置环境变量名」
    // key-source=prompt/plaintext：不动 env 字段（None = 保持原值），避免与明文 key 打架
    let (api_key_env, api_key_envs) = match args.key_source {
        KeySource::Env => (args.api_key_env.clone(), Some(args.api_key_envs.clone())),
        _ => (None, None),
    };
    if args.key_source == KeySource::Env
        && api_key_env.is_none()
        && api_key_envs.as_deref().is_none_or(|v| v.is_empty())
        && !plaintext.is_empty()
    {
        bail!("内部不一致：env 模式不应带明文 key");
    }

    let existed = config.general.providers.iter().any(|p| p.name == args.name);

    // 先绑局部 &mut：Rust 无法拆分 `&mut config.general.x` 与 `&mut config.api_keys`
    // 这类跨嵌套路径的借用（会报 E0499）。
    let providers = &mut config.general.providers;
    let api_keys = &mut config.api_keys;
    let default_provider = &mut config.general.default_provider;
    let default_model = &mut config.general.default_model;

    let outcome = upsert_provider(
        providers,
        api_keys,
        default_provider,
        default_model,
        ProviderUpsertRequest {
            name: args.name.clone(),
            original_name: None,
            provider_type: args.provider_type.clone(),
            model: args.model.clone().unwrap_or_default(),
            available_models,
            base_url: args.base_url.clone().unwrap_or_default(),
            api_key_env,
            api_key_envs,
            api_key: None,
            api_keys: (!plaintext.is_empty()).then_some(plaintext),
            set_as_default: args.set_default,
        },
    )
    .map_err(|e| anyhow::anyhow!(e))?;

    save_to(&config, &path)?;

    if outcome.created {
        println!("✅ 已添加 provider: {}", outcome.name);
    } else {
        println!("✅ 已更新 provider: {}", outcome.name);
    }
    if outcome.plaintext_key_cleared {
        println!("   （已清除同名明文 key，改用环境变量）");
    }
    println!("   配置文件: {}", path.display());

    // 明确提示下一步 —— 密钥没就位是最常见的「配了却用不了」
    let saved_entry = config
        .general
        .providers
        .iter()
        .find(|p| p.name == outcome.name);
    let key_source = saved_entry.and_then(|e| describe_key_source(&config, e));
    match key_source {
        Some(s) if !s.contains("未设置") => println!("   密钥: {}", s),
        _ => {
            println!("   ⚠️  密钥尚未就位，调用会失败。接下来：");
            let var = args.api_key_env.clone().unwrap_or_else(|| {
                format!("{}_API_KEY", outcome.name.to_uppercase().replace('-', "_"))
            });
            println!(
                "       setx {}  \"你的密钥\"    （Windows，注意要重开终端）",
                var
            );
            println!(
                "       sinocode provider set-key-env {} {}",
                outcome.name, var
            );
        }
    }
    if !existed {
        println!("   （首次添加该 provider）");
    }
    Ok(())
}

fn handle_remove(name: &str, yes: bool) -> Result<()> {
    // 定位提供商真正所在的配置文件（项目级优先）；它定义在另一作用域时
    // 透明地在那个文件里删除并明确打印路径，而不是在错误的作用域里报「不存在」
    let user_path = SinoCodeConfig::user_config_path_pub()
        .context("无法定位用户级配置目录（HOME/USERPROFILE 未设置？）")?;
    let project_path = std::env::current_dir()
        .ok()
        .map(|cwd| cwd.join(".sinocode").join("config.toml"));
    let mut owning: Option<(SinoCodeConfig, std::path::PathBuf)> = None;
    for path in [project_path.as_deref(), Some(user_path.as_path())]
        .into_iter()
        .flatten()
    {
        let cfg = SinoCodeConfig::load_scope_file(path);
        if cfg.general.providers.iter().any(|p| p.name == name) {
            owning = Some((cfg, path.to_path_buf()));
            break;
        }
    }
    let Some((mut config, path)) = owning else {
        bail!("provider '{}' 不存在（已检查项目级与用户级配置）", name);
    };
    if !yes {
        if !crate::tty_enabled() {
            bail!("删除 provider 是破坏性操作，非交互式环境请显式加 --yes");
        }
        use std::io::Write;
        print!(
            "确认删除 provider '{}'（含其明文密钥记录）？输入 y 继续: ",
            name
        );
        let _ = std::io::stdout().flush();
        let mut answer = String::new();
        // 只读一行（read_to_string 会等 EOF，交互式确认会卡住）
        std::io::stdin().read_line(&mut answer)?;
        if !matches!(answer.trim().to_lowercase().as_str(), "y" | "yes") {
            println!("已取消");
            return Ok(());
        }
    }
    let dropped = remove_provider(&mut config.general, &mut config.api_keys, name)
        .map_err(|e| anyhow::anyhow!(e))?;
    save_to(&config, &path)?;
    println!("✅ 已删除 provider: {}", name);
    println!("   配置文件: {}", path.display());
    if !dropped.is_empty() {
        // 降级链里被删提供商独供的模型已一并清除，明示给用户（可自行加回）
        println!(
            "   已从降级链清除 {} 个悬空模型: {}",
            dropped.len(),
            dropped.join(", ")
        );
    }
    Ok(())
}

fn handle_use(name: &str, model: Option<&str>) -> Result<()> {
    // 校验用合并视图（provider 可能定义在另一作用域）；写入用目标作用域
    // 自己的文件——default_provider/default_model 是可覆盖键，写到当前
    // 作用域即生效，无需把提供商条目物化过去
    let merged = SinoCodeConfig::load();
    let Some(p) = merged
        .general
        .providers
        .iter()
        .find(|p| p.name == name)
        .cloned()
    else {
        bail!(
            "provider '{}' 不存在。已配置: {}",
            name,
            merged
                .general
                .providers
                .iter()
                .map(|p| p.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
    };

    // 指定模型时校验它确实属于该 provider —— 否则会存下一个用不了的默认值
    let target_model = match model {
        Some(m) => {
            if !p.available_models.is_empty() && !p.available_models.iter().any(|x| x == m) {
                bail!(
                    "模型 '{}' 不在 provider '{}' 的可用列表中。可用: {}",
                    m,
                    name,
                    p.available_models.join(", ")
                );
            }
            m.to_string()
        }
        None => p.model.clone(),
    };

    let (mut config, path) = load_and_target(&ScopeArg::Active)?;
    config.general.default_provider = name.to_string();
    config.general.default_model = target_model.clone();
    save_to(&config, &path)?;
    println!("✅ 默认 provider: {}", name);
    println!("   默认模型: {}", target_model);
    println!("   配置文件: {}", path.display());
    Ok(())
}

fn handle_reorder(names: &[String]) -> Result<()> {
    let (mut config, path) = load_and_target(&ScopeArg::Active)?;
    if config.general.providers.is_empty() {
        // 写盘基线是目标作用域自己的文件：提供商都定义在另一作用域时，
        // 在这里重排等于排一个空列表——给出明确指引而不是报「不存在」
        let merged = SinoCodeConfig::load();
        if !merged.general.providers.is_empty() {
            bail!(
                "当前作用域配置文件（{}）没有提供商列表——提供商定义在另一作用域，\
                 请切到该作用域目录运行，或用 provider add --scope 先在当前作用域补齐",
                path.display()
            );
        }
    }
    let providers = &mut config.general.providers;
    let default_provider = &mut config.general.default_provider;
    let fallback_models = &mut config.general.fallback_models;
    reorder_providers(providers, default_provider, fallback_models, names)
        .map_err(|e| anyhow::anyhow!(e))?;
    save_to(&config, &path)?;
    println!("✅ 排序已更新:");
    for (i, p) in config.general.providers.iter().enumerate() {
        println!("   {}. {}", i + 1, p.name);
    }
    println!("   默认 provider: {}", config.general.default_provider);
    println!(
        "   降级链: {}",
        if config.general.fallback_models.is_empty() {
            "（空）".to_string()
        } else {
            config.general.fallback_models.join(" → ")
        }
    );
    println!("   配置文件: {}", path.display());
    Ok(())
}

/// 连通性测试：真实发一次最小请求
///
/// 这是 CLI 独立可用性的关键一环 —— 配完 provider 后必须能自测，
/// 否则用户只能靠「跑一次对话看报什么错」来验证，效率极低。
///
/// 复用 core 的 `create_provider_from_entry` + models 的 `ProviderDoctor`，
/// 与 GUI 的 `test_connection` 同一套逻辑，避免两边判定不一致。
async fn handle_test(name: Option<&str>) -> Result<()> {
    use sinocode_core::config::create_provider_from_entry;
    use sinocode_models::provider_doctor::ProviderDoctor;

    let config = SinoCodeConfig::load();
    if config.general.providers.is_empty() {
        bail!("未配置任何 provider。先用 sinocode provider add 添加");
    }

    let targets: Vec<_> = match name {
        Some(n) => {
            let found = config.general.providers.iter().find(|p| p.name == n);
            match found {
                Some(p) => vec![p],
                None => bail!(
                    "provider '{}' 不存在。已配置: {}",
                    n,
                    config
                        .general
                        .providers
                        .iter()
                        .map(|p| p.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            }
        }
        None => config.general.providers.iter().collect(),
    };

    println!("🔌 正在测试 {} 个 provider 的连通性…\n", targets.len());
    let total = targets.len();
    let mut ok_count = 0usize;
    let doctor = ProviderDoctor::new();

    for entry in &targets {
        print!("  {} ... ", entry.name);
        // 先看密钥是否就位 —— 缺密钥是最常见的问题，先说清楚比直接报 401 好
        let key_state = describe_key_source(&config, entry);
        let provider = match create_provider_from_entry(&config, entry) {
            Ok(p) => p,
            Err(e) => {
                println!("❌ 构造失败");
                println!("     {}", e);
                if key_state.is_none() {
                    println!(
                        "     提示：该 provider 未配置密钥，先跑 sinocode provider show {} 查看",
                        entry.name
                    );
                }
                println!();
                continue;
            }
        };
        let result = doctor
            .test_connection(provider.as_ref(), &entry.name, &entry.model)
            .await;
        if result.success {
            ok_count += 1;
            println!(
                "✅ 可用（{} ms）{}",
                result.latency_ms,
                result
                    .response_preview
                    .as_deref()
                    .map(|p| format!("  响应: {}", p))
                    .unwrap_or_default()
            );
        } else {
            println!("❌ 失败（{} ms）", result.latency_ms);
            println!("     {}", result.error.as_deref().unwrap_or("未知错误"));
            // 把最常见的几类原因翻译成可执行的建议
            let err = result.error.unwrap_or_default().to_lowercase();
            if err.contains("401") || err.contains("unauthorized") || err.contains("api key") {
                println!(
                    "     → 密钥无效或已过期。用 sinocode provider show {} 确认密钥来源",
                    entry.name
                );
            } else if err.contains("404") || err.contains("not found") {
                println!("     → 地址或模型名不对。检查 --base-url 与 --model");
            } else if err.contains("timeout") || err.contains("timed out") {
                println!("     → 网络不通或被墙。检查 --base-url 与代理设置");
            }
            if key_state
                .as_deref()
                .map(|s| s.contains("未设置"))
                .unwrap_or(false)
            {
                println!(
                    "     → 环境变量未设置。Windows 需 setx 后**重开终端**（或用 sinocode doctor 复查）"
                );
            }
        }
        println!();
    }

    if ok_count == 0 {
        bail!("全部 {} 个 provider 均不可用", total);
    }
    println!("{} / {} 个 provider 可用", ok_count, total);
    Ok(())
}

/// 会话内 `/provider` 命令
///
/// 与子命令共用 `handle_provider`，故行为完全一致 —— 只是触发方式不同。
/// `args` 是 slash 命令的参数字符串（可能为空）。
pub async fn handle_slash(args: &str) -> Result<()> {
    // 复用 slash 的分词习惯：空白分隔
    let parts: Vec<&str> = args.split_whitespace().collect();
    let action = match parts.first().copied() {
        None | Some("") | Some("list") | Some("ls") => ProviderAction::List,
        Some("show") => match parts.get(1) {
            Some(n) => ProviderAction::Show {
                name: (*n).to_string(),
            },
            None => {
                println!("用法: /provider show <名称>");
                return Ok(());
            }
        },
        Some("use") => match parts.get(1) {
            Some(n) => ProviderAction::Use {
                name: (*n).to_string(),
                model: parts.get(2).map(|m| (*m).to_string()),
            },
            None => {
                println!("用法: /provider use <名称> [模型]");
                println!();
                let config = SinoCodeConfig::load();
                for p in &config.general.providers {
                    println!("   {}", p.name);
                }
                return Ok(());
            }
        },
        Some("test") => ProviderAction::Test {
            name: parts.get(1).map(|n| (*n).to_string()),
        },
        Some("path") => ProviderAction::Path,
        Some("magpie") => ProviderAction::Magpie {
            action: match parts.get(1).copied() {
                Some("on") => MagpieAction::On,
                Some("off") => MagpieAction::Off,
                Some("models") | Some("refresh") => MagpieAction::Models,
                _ => MagpieAction::Status,
            },
        },
        Some("help") | Some("-h") | Some("--help") => {
            print_provider_slash_help();
            return Ok(());
        }
        Some(other) => {
            println!("未知的 /provider 子命令: {}", other);
            println!();
            print_provider_slash_help();
            return Ok(());
        }
    };
    // handle_provider 现在是 async（子命令分发点在 tokio runtime 内，
    // 不能用 block_on 自建嵌套 runtime —— 实测会 panic）
    handle_provider(action).await
}

/// `/provider` 的用法提示
pub fn print_provider_slash_help() {
    println!("/provider 用法:");
    println!("   /provider                      - 列出全部 provider");
    println!("   /provider show <名称>          - 查看某个 provider 详情");
    println!("   /provider use <名称> [模型]    - 切换默认 provider（并落盘）");
    println!("   /provider test [名称]          - 测试连通性（省略名称则测全部）");
    println!("   /provider path                 - 显示生效的配置文件路径");
    println!("   /provider magpie [status|on|off|models] - Magpie 本地网关");
    println!();
    println!("新增 / 删除 provider 请用子命令（破坏性操作需要确认，不适合放在会话里）:");
    println!("   sinocode provider add --name <名> --base-url <地址> --model <模型> \\");
    println!("                      --api-key-env <环境变量名> --set-default");
    println!("   sinocode provider remove <名>");
}

/// Magpie 本地网关命令
///
/// 逻辑全部委托 `sinocode_core::magpie`（与 GUI 是同一份实现）。
/// 只读写 SinoCode 自己的配置；Magpie 的 settings.json 仅只读探测端口。
/// Magpie 写操作的目标文件：当前作用域文件里已接入就用它；否则顺着
/// 项目级 → 用户级找接入定义所在的文件（magpie 子命令没有 --scope，透明处理）
fn magpie_write_target(
    active: &(SinoCodeConfig, std::path::PathBuf),
) -> (SinoCodeConfig, std::path::PathBuf) {
    use sinocode_core::magpie;
    if magpie::entry(&active.0).is_some() {
        return active.clone();
    }
    if let Some(user) = SinoCodeConfig::user_config_path_pub() {
        let mut candidates = Vec::new();
        if let Ok(cwd) = std::env::current_dir() {
            candidates.push(cwd.join(".sinocode").join("config.toml"));
        }
        candidates.push(user);
        for p in candidates {
            if p == active.1 {
                continue;
            }
            let cfg = SinoCodeConfig::load_scope_file(&p);
            if magpie::entry(&cfg).is_some() {
                return (cfg, p);
            }
        }
    }
    active.clone()
}

async fn handle_magpie(action: MagpieAction) -> Result<()> {
    use sinocode_core::magpie;

    let (mut config, path) = load_and_target(&ScopeArg::Active)?;

    match action {
        MagpieAction::Status => {
            // 状态展示用合并视图：接入配置定义在另一作用域时也能看到
            let merged = SinoCodeConfig::load();
            let status = magpie::status(&merged).await;
            println!("🔌 Magpie 本地网关");
            println!(
                "   运行: {}",
                if status.detected {
                    format!(
                        "已检测到{}（端口 {}）",
                        status
                            .version
                            .as_deref()
                            .map(|v| format!(" v{}", v))
                            .unwrap_or_default(),
                        status.port
                    )
                } else {
                    format!(
                        "未检测到（端口 {}）{}",
                        status.port,
                        status
                            .error
                            .as_deref()
                            .map(|e| format!("：{}", e))
                            .unwrap_or_default()
                    )
                }
            );
            println!(
                "   接入: {}",
                if status.configured {
                    format!("已接入 {}", status.base_url)
                } else {
                    "未接入（运行 sinocode provider magpie on 接入）".to_string()
                }
            );
            if status.configured {
                println!("   默认: {}", if status.is_default { "是" } else { "否" });
                println!("   模型: {} 个", status.models.len());
                println!("   当前: {}", status.default_model);
            }
            if let Some(p) = magpie::settings_path() {
                println!("   端口来源: {}（只读）", p.display());
            }
            println!("   配置文件: {}", path.display());
            Ok(())
        }
        MagpieAction::On => {
            let detection = magpie::detect().await;
            if !detection.detected {
                bail!(
                    "{}",
                    detection.error.unwrap_or_else(|| {
                        "未检测到 Magpie。请先启动 Magpie（桌面端或 magpie serve）".to_string()
                    })
                );
            }
            let models = magpie::fetch_models(&detection.base_url)
                .await
                .map_err(|e| anyhow::anyhow!(e))?;
            let count = models.len();
            magpie::configure(&mut config, &detection.base_url, models)
                .map_err(|e| anyhow::anyhow!(e))?;
            save_to(&config, &path)?;
            println!("✅ 已接入 Magpie: {}", detection.base_url);
            println!("   模型: {} 个", count);
            println!("   默认 provider: {}", config.general.default_provider);
            println!("   默认模型: {}", config.general.default_model);
            println!("   配置文件: {}", path.display());
            Ok(())
        }
        MagpieAction::Off => {
            // 接入配置定义在另一作用域时，到那份文件里断开并明确打印路径
            let (mut config, path) = magpie_write_target(&(config, path));
            let changed = magpie::disconnect(&mut config).map_err(|e| anyhow::anyhow!(e))?;
            if !changed {
                println!("当前未接入 Magpie，无需断开");
                return Ok(());
            }
            save_to(&config, &path)?;
            println!("✅ 已断开 Magpie");
            println!(
                "   恢复默认 provider: {}",
                if config.general.default_provider.is_empty() {
                    "（无）"
                } else {
                    config.general.default_provider.as_str()
                }
            );
            println!("   默认模型: {}", config.general.default_model);
            println!("   配置文件: {}", path.display());
            Ok(())
        }
        MagpieAction::Models => {
            let (mut config, path) = magpie_write_target(&(config, path));
            if !magpie::is_configured(&config) {
                bail!("尚未接入 Magpie，先运行 sinocode provider magpie on");
            }
            let detection = magpie::detect().await;
            let base_url = if detection.detected {
                detection.base_url
            } else {
                magpie::entry(&config)
                    .and_then(|e| e.base_url.clone())
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "{}",
                            detection
                                .error
                                .clone()
                                .unwrap_or_else(|| "未检测到 Magpie".to_string())
                        )
                    })?
            };
            let models = magpie::fetch_models(&base_url)
                .await
                .map_err(|e| anyhow::anyhow!(e))?;
            let applied =
                magpie::apply_models(&mut config, models).map_err(|e| anyhow::anyhow!(e))?;
            save_to(&config, &path)?;
            println!("✅ 已刷新 Magpie 模型目录（{} 个）", applied.len());
            for m in &applied {
                println!("   {}", m);
            }
            println!("   当前默认模型: {}", config.general.default_model);
            println!("   配置文件: {}", path.display());
            Ok(())
        }
    }
}

fn handle_path() -> Result<()> {
    let active = SinoCodeConfig::find_config_file();
    let user = SinoCodeConfig::user_config_path_pub().unwrap_or_default();
    println!("用户级配置: {}", user.display());
    println!(
        "项目级配置: {}",
        std::env::current_dir()
            .map(|d| d.join(".sinocode").join("config.toml"))
            .unwrap_or_else(|_| std::path::PathBuf::from("(无法获取)"))
            .display()
    );
    match active {
        Some(p) => println!("当前生效:   {}  ← 项目级优先", p.display()),
        None => println!(
            "当前生效:   {}  （未找到项目级配置，回退用户级）",
            user.display()
        ),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sinocode_core::config::ApiKeyValues;

    #[test]
    fn mask_hides_middle_but_keeps_edges() {
        assert_eq!(mask_secret("sk-abcdefghijkl"), "sk-a****ijkl");
        // 短值整体打码，避免泄露长度过短的密钥
        assert_eq!(mask_secret("short"), "*****");
        assert_eq!(mask_secret(""), "");
    }

    fn entry(name: &str, api_key_env: Option<&str>) -> ProviderEntry {
        ProviderEntry {
            name: name.to_string(),
            provider_type: "openai".to_string(),
            api: None,
            model: "m".to_string(),
            available_models: vec!["m".to_string()],
            api_key_env: api_key_env.map(|s| s.to_string()),
            api_key_envs: Vec::new(),
            base_url: None,
            secret_key_env: None,
            send_stream_options: false,
            cache_ttl: None,
            cache_routing_key: None,
            extra_body: None,
            adapter_profile: None,
            compat: Default::default(),
        }
    }

    #[test]
    fn describe_key_source_never_exposes_plaintext() {
        let mut config = SinoCodeConfig::default();
        config.api_keys.insert(
            "myprov".to_string(),
            ApiKeyValues::Many(vec![
                "sk-supersecret".to_string(),
                "sk-alsosupersecret".to_string(),
            ]),
        );
        let s = describe_key_source(&config, &entry("myprov", None)).expect("应有密钥来源");
        assert!(
            !s.contains("supersecret"),
            "回显绝不能包含明文密钥，实际: {}",
            s
        );
        assert!(s.contains("****"));
        assert!(s.contains("2 把可轮换"), "多把 key 要报出把数，实际: {}", s);
    }

    #[test]
    fn describe_key_source_reports_env_without_reading_value() {
        let config = SinoCodeConfig::default();
        // 环境变量不存在时应明确提示，而不是静默通过
        let s = describe_key_source(
            &config,
            &entry("x", Some("SINOCODE_DEFINITELY_UNSET_VAR_XYZ")),
        )
        .expect("应返回来源描述");
        assert!(s.contains("未设置"), "应提示变量未设置，实际: {}", s);
    }

    #[test]
    fn missing_provider_lists_available_ones() {
        // 错误信息要能帮用户纠错 —— 列出实际可用的名字
        let err = handle_show("ghost").unwrap_err().to_string();
        assert!(err.contains("ghost"));
    }
}
