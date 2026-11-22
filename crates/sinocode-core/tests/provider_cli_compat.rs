//! =============================================================================
//! CLI provider 配置的端到端验收测试（v1.0.442）
//! =============================================================================
//!
//! # ⚠️ 本文件曾造成真实事故，隔离方式经过重写
//!
//! **事故记录**：初版用 `tempfile` + 覆盖 `USERPROFILE`/`HOME` 环境变量来隔离，
//! 实际无效 —— `dirs::home_dir()` 在 Windows 上**不走这两个环境变量**，而是走
//! Win32 API（`SHGetKnownFolderPath`）。于是所有用例直接写进了用户真实的
//! `C:\Users\CHY\.sinocode\config.toml`，把 4 个 provider 和 4 条 API Key
//! 覆盖成了测试数据。
//!
//! **现在的隔离方式**：**完全不使用 `SinoCodeConfig::load()` / `save()` /
//! `user_config_path()`**，只走 `save_to_file(显式路径)` 与 `load_from_file(显式路径)`。
//! 这些接口不解析家目录，因此不可能碰到用户的真实配置。
//!
//! **硬性约束**（改本文件前务必确认仍成立）：
//! 1. 禁止出现 `SinoCodeConfig::load()`（无参）—— 它会读用户配置
//! 2. 禁止出现 `SinoCodeConfig::save()`（无参）—— 它会写用户配置
//! 3. 禁止出现 `user_config_path()` / `find_config_file()` —— 它们解析家目录
//! 4. 禁止 `std::env::set_var("USERPROFILE"|"HOME", ..)` —— 在 Windows 上无效，
//!    且会误导后来者以为隔离生效了
//!
//! 若将来确实需要测试「家目录解析」这条路径，用
//! `crates/sinocode-core/src/config.rs` 里的单元测试（它有 `test_config_paths`
//! 之类的纯函数用例），**不要**在集成测试里碰真实环境。

use sinocode_core::config::{ApiKeyValues, ProviderEntry, SinoCodeConfig};
use sinocode_core::provider_config::{
    lookup_api_key, remove_provider, reorder_providers, sanitize_model_list, upsert_provider,
    validate_provider_name, ProviderUpsertRequest,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// 在临时目录里造一份空配置，返回其路径与 TempDir（保持 TempDir 存活）
fn scratch(dir: &tempfile::TempDir) -> PathBuf {
    let path = dir.path().join("config.toml");
    SinoCodeConfig::default()
        .save_to_file(&path)
        .expect("应能在临时目录写配置");
    path
}

fn entry(name: &str, model: &str) -> ProviderEntry {
    ProviderEntry {
        name: name.to_string(),
        provider_type: "openai".to_string(),
        api: None,
        model: model.to_string(),
        available_models: vec![model.to_string()],
        api_key_env: None,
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

// =============================================================================
// 用户核心场景：只装 CLI，从零配置出一个可用的 provider（密钥走环境变量）
// =============================================================================

#[test]
fn user_can_configure_provider_from_scratch_without_gui() {
    let dir = tempfile::tempdir().unwrap();
    let path = scratch(&dir);

    // 起点：零 provider
    let mut cfg = SinoCodeConfig::load_from_file(&path).unwrap();
    assert!(cfg.general.providers.is_empty(), "起点应是零 provider");

    let providers = &mut cfg.general.providers;
    let api_keys = &mut cfg.api_keys;
    let default_provider = &mut cfg.general.default_provider;
    let default_model = &mut cfg.general.default_model;
    let outcome = upsert_provider(
        providers,
        api_keys,
        default_provider,
        default_model,
        ProviderUpsertRequest {
            name: "my-proxy".into(),
            provider_type: "openai".into(),
            base_url: "https://api.example.com/v1".into(),
            model: "gpt-4o".into(),
            available_models: vec!["gpt-4o".into(), "gpt-4o-mini".into()],
            // 推荐路径：只记环境变量名，明文不落盘
            api_key_env: Some("MY_PROXY_KEY".into()),
            api_key: None,
            api_key_envs: None,
            api_keys: None,
            set_as_default: true,
            original_name: None,
        },
    )
    .unwrap();
    assert!(outcome.created);
    cfg.save_to_file(&path).unwrap();

    // 关键验收：重新从磁盘读回，配置仍在，且无任何明文密钥
    let reloaded = SinoCodeConfig::load_from_file(&path).unwrap();
    assert_eq!(reloaded.general.providers.len(), 1, "配置必须真正落盘");
    let p = &reloaded.general.providers[0];
    assert_eq!(p.name, "my-proxy");
    assert_eq!(p.base_url.as_deref(), Some("https://api.example.com/v1"));
    assert_eq!(p.api_key_env.as_deref(), Some("MY_PROXY_KEY"));
    assert_eq!(
        p.available_models,
        vec!["gpt-4o".to_string(), "gpt-4o-mini".to_string()],
        "多个可用模型必须都被保存"
    );
    assert_eq!(reloaded.general.default_provider, "my-proxy");
    assert_eq!(reloaded.general.default_model, "gpt-4o");
    assert!(
        reloaded.api_keys.is_empty(),
        "用 api_key_env 时不应写入任何明文密钥，实有: {:?}",
        reloaded.api_keys
    );
}

/// 四个 provider 混存时各自独立、互不干扰（贴近用户真实配置形态）
#[test]
fn multiple_providers_coexist_independently() {
    let dir = tempfile::tempdir().unwrap();
    let path = scratch(&dir);
    let mut cfg = SinoCodeConfig::load_from_file(&path).unwrap();

    for (name, env, model) in [
        ("AGNES", "AGNES_APKKEY", "agnes-3.0-flash"),
        ("AMD-free", "AMD_APIKEY", "minimax-m2.5"),
        ("OpenRouter", "OPENROUTER_APIKEY", "glm-5.3-flash"),
        ("小红书dots", "DOTS_APIKEY", "glm-5.3-flash"),
    ] {
        let providers = &mut cfg.general.providers;
        let api_keys = &mut cfg.api_keys;
        let dp = &mut cfg.general.default_provider;
        let dm = &mut cfg.general.default_model;
        upsert_provider(
            providers,
            api_keys,
            dp,
            dm,
            ProviderUpsertRequest {
                name: name.into(),
                provider_type: "openai".into(),
                base_url: format!("https://{}.example/v1", name),
                model: model.into(),
                available_models: vec![model.into()],
                api_key_env: Some(env.into()),
                api_key: None,
                api_key_envs: None,
                api_keys: None,
                set_as_default: false,
                original_name: None,
            },
        )
        .unwrap();
    }
    cfg.save_to_file(&path).unwrap();

    let reloaded = SinoCodeConfig::load_from_file(&path).unwrap();
    assert_eq!(reloaded.general.providers.len(), 4);
    // 含中文名与连字符名都要能正确存取（用户实测配置里就有）
    let names: Vec<&str> = reloaded
        .general
        .providers
        .iter()
        .map(|p| p.name.as_str())
        .collect();
    assert!(names.contains(&"小红书dots"));
    assert!(names.contains(&"AMD-free"));
    for p in &reloaded.general.providers {
        assert!(p.api_key_env.is_some(), "{} 应配环境变量", p.name);
        assert!(
            !reloaded.api_keys.contains_key(&p.name.to_lowercase()),
            "{} 不应有明文密钥",
            p.name
        );
    }
}

/// 非 ASCII provider 名在 api_keys 键查找时大小写不敏感
#[test]
fn lookup_api_key_handles_chinese_provider_name() {
    let mut keys = HashMap::new();
    keys.insert(
        "小红书dots".to_string(),
        ApiKeyValues::Single("secret".into()),
    );
    assert_eq!(lookup_api_key(&keys, "小红书dots"), Some("secret"));
}

// =============================================================================
// CLI 与 GUI 读写同一份文件
// =============================================================================

#[test]
fn write_then_read_round_trip_is_lossless() {
    let dir = tempfile::tempdir().unwrap();
    let path = scratch(&dir);

    // 「CLI 侧写入」（provider add 的落盘效果）
    let mut cfg = SinoCodeConfig::load_from_file(&path).unwrap();
    cfg.general.providers.push(entry("shared", "m1"));
    cfg.general.default_provider = "shared".into();
    cfg.general.default_model = "m1".into();
    cfg.general.context_window = 500_000;
    cfg.save_to_file(&path).unwrap();

    // 「GUI 侧读取」—— GUI 走同一套结构体与 load，等价验证
    let as_gui_reads = SinoCodeConfig::load_from_file(&path).unwrap();
    assert_eq!(as_gui_reads.general.providers[0].name, "shared");
    assert_eq!(as_gui_reads.general.default_provider, "shared");
    assert_eq!(as_gui_reads.general.context_window, 500_000);

    // 反向：GUI 改名后 CLI 同样读到
    let mut cfg2 = as_gui_reads;
    cfg2.general.providers[0].name = "renamed".into();
    cfg2.save_to_file(&path).unwrap();
    assert_eq!(
        SinoCodeConfig::load_from_file(&path)
            .unwrap()
            .general
            .providers[0]
            .name,
        "renamed"
    );
}

// =============================================================================
// 安全：明文密钥
// =============================================================================

#[test]
fn plaintext_key_only_persists_when_explicitly_given() {
    let dir = tempfile::tempdir().unwrap();
    let path = scratch(&dir);
    let mut cfg = SinoCodeConfig::load_from_file(&path).unwrap();

    let providers = &mut cfg.general.providers;
    let api_keys = &mut cfg.api_keys;
    let dp = &mut cfg.general.default_provider;
    let dm = &mut cfg.general.default_model;
    upsert_provider(
        providers,
        api_keys,
        dp,
        dm,
        ProviderUpsertRequest {
            name: "explicit".into(),
            provider_type: "openai".into(),
            model: "m".into(),
            available_models: vec!["m".into()],
            api_key: Some("sk-plain".into()),
            set_as_default: false,
            ..Default::default()
        },
    )
    .unwrap();
    cfg.save_to_file(&path).unwrap();

    assert_eq!(
        SinoCodeConfig::load_from_file(&path)
            .unwrap()
            .api_keys
            .get("explicit")
            .and_then(|v| v.first()),
        Some("sk-plain"),
        "用户显式要求明文时应保存"
    );
}

#[test]
fn switching_to_env_clears_stale_plaintext() {
    let dir = tempfile::tempdir().unwrap();
    let path = scratch(&dir);
    let mut cfg = SinoCodeConfig::load_from_file(&path).unwrap();

    // 先存明文
    let providers = &mut cfg.general.providers;
    let api_keys = &mut cfg.api_keys;
    let dp = &mut cfg.general.default_provider;
    let dm = &mut cfg.general.default_model;
    upsert_provider(
        providers,
        api_keys,
        dp,
        dm,
        ProviderUpsertRequest {
            name: "p".into(),
            provider_type: "openai".into(),
            model: "m".into(),
            available_models: vec!["m".into()],
            api_key: Some("sk-old".into()),
            set_as_default: false,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(cfg.api_keys.contains_key("p"));

    // 再切环境变量 —— 明文必须被清掉，避免两份 key 不一致
    let providers = &mut cfg.general.providers;
    let api_keys = &mut cfg.api_keys;
    let dp = &mut cfg.general.default_provider;
    let dm = &mut cfg.general.default_model;
    let outcome = upsert_provider(
        providers,
        api_keys,
        dp,
        dm,
        ProviderUpsertRequest {
            name: "p".into(),
            provider_type: "openai".into(),
            model: "m".into(),
            available_models: vec!["m".into()],
            api_key_env: Some("P_KEY".into()),
            set_as_default: false,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(outcome.plaintext_key_cleared, "应报告已清除明文");
    assert!(
        !cfg.api_keys.contains_key("p"),
        "改用环境变量后必须删除明文，否则两份 key 可能不一致"
    );
}

// =============================================================================
// 删除 / 重排
// =============================================================================

#[test]
fn removing_default_provider_resets_to_first_remaining() {
    let dir = tempfile::tempdir().unwrap();
    let path = scratch(&dir);
    let mut cfg = SinoCodeConfig::load_from_file(&path).unwrap();

    for (n, m) in [("a", "a-model"), ("b", "b-model")] {
        cfg.general.providers.push(entry(n, m));
    }
    cfg.general.default_provider = "a".into();
    // 键必须放在 cfg.api_keys 里 —— 下面传给 remove_provider 的就是它
    cfg.api_keys
        .insert("a".to_string(), ApiKeyValues::Single("sk-a".to_string()));

    remove_provider(&mut cfg.general, &mut cfg.api_keys, "a").unwrap();

    assert_eq!(cfg.general.default_provider, "b", "应回退到剩下的第一个");
    assert!(
        cfg.api_keys.is_empty(),
        "删除 provider 后不得残留其明文密钥（否则等于删了配置却把密钥留在磁盘上），实有: {:?}",
        cfg.api_keys.keys().collect::<Vec<_>>()
    );
}

#[test]
fn removing_last_provider_clears_default() {
    let dir = tempfile::tempdir().unwrap();
    let path = scratch(&dir);
    let mut cfg = SinoCodeConfig::load_from_file(&path).unwrap();
    cfg.general.providers.push(entry("only", "m"));
    cfg.general.default_provider = "only".into();

    remove_provider(&mut cfg.general, &mut cfg.api_keys, "only").unwrap();

    assert!(
        cfg.general.default_provider.is_empty(),
        "删光后不能留下悬空的默认 provider 名，否则启动时找不到条目"
    );
}

#[test]
fn reorder_derives_fallback_chain() {
    let dir = tempfile::tempdir().unwrap();
    let path = scratch(&dir);
    let mut cfg = SinoCodeConfig::load_from_file(&path).unwrap();
    for (n, m) in [
        ("primary", "primary-model"),
        ("backup1", "backup1-model"),
        ("backup2", "backup2-model"),
    ] {
        cfg.general.providers.push(entry(n, m));
    }
    cfg.save_to_file(&path).unwrap();

    let reloaded = SinoCodeConfig::load_from_file(&path).unwrap();
    let mut providers = reloaded.general.providers.clone();
    let mut dp = reloaded.general.default_provider.clone();
    let mut fb = reloaded.general.fallback_models.clone();
    reorder_providers(
        &mut providers,
        &mut dp,
        &mut fb,
        &[
            "backup2".to_string(),
            "primary".to_string(),
            "backup1".to_string(),
        ],
    )
    .unwrap();

    assert_eq!(dp, "backup2", "排序后首个成为默认");
    assert_eq!(
        fb,
        vec!["primary-model".to_string(), "backup1-model".to_string()],
        "fallback 应按新顺序派生，构成故障转移链"
    );
}

// =============================================================================
// 环境变量解析：两条路径必须一致
// =============================================================================

#[test]
fn provider_from_env_var_and_api_key_lookup_agree() {
    let dir = tempfile::tempdir().unwrap();
    let path = scratch(&dir);

    // 进程级环境变量是全局的，故用独立变量名并确保清理
    let var = "SINOCODE_TEST_AGREE_KEY";
    std::env::set_var(var, "sk-from-env");
    let cfg = SinoCodeConfig::load_from_file(&path).unwrap();

    let e = entry("envprov", "gpt-4o");
    let mut e = e;
    e.api_key_env = Some(var.to_string());
    e.base_url = Some("https://api.example.com/v1".into());

    // v1.0.442 修复：create_provider_from_entry 原用 std::env::var，
    // 而 get_api_key 用 env_var_current（带 Windows 注册表兜底）——
    // 不一致会导致「GUI 说有密钥、CLI 说没有」。现在必须一致。
    assert!(
        sinocode_core::config::create_provider_from_entry(&cfg, &e).is_ok(),
        "凭环境变量应能构造出 provider"
    );
    assert_eq!(
        SinoCodeConfig::env_var_current(var).as_deref(),
        Some("sk-from-env")
    );
    std::env::remove_var(var);
}

// =============================================================================
// 校验与清洗（CLI 与 GUI 共用的同一套逻辑）
// =============================================================================

#[test]
fn provider_name_validation_rejects_path_traversal() {
    assert!(validate_provider_name("ok-name").is_ok());
    assert!(validate_provider_name("小红书dots").is_ok(), "中文名应合法");
    assert!(validate_provider_name("").is_err());
    assert!(validate_provider_name("a/b").is_err());
    assert!(validate_provider_name("a\\b").is_err());
    assert!(validate_provider_name("../x").is_err());
}

#[test]
fn model_list_sanitizes_blanks_markers_and_dupes() {
    let got = sanitize_model_list(&[
        "gpt-4".to_string(),
        "  ".to_string(),
        "__sinocode_auto__".to_string(),
        "gpt-4".to_string(),
        " claude ".to_string(),
    ]);
    assert_eq!(got, vec!["gpt-4".to_string(), "claude".to_string()]);
}

/// 损坏的配置会被自动备份而非静默丢弃（用户密钥不会因解析失败而消失）
#[test]
fn corrupt_config_is_backed_up_not_silently_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let path = scratch(&dir);
    std::fs::write(&path, b"this is not valid toml [[[").unwrap();

    let result = SinoCodeConfig::load_from_file(&path);
    assert!(result.is_err(), "损坏配置应报错而非静默返回默认值");

    // 备份文件应已生成
    let parent: &Path = path.parent().unwrap();
    let backups: Vec<_> = std::fs::read_dir(parent)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().contains("corrupt"))
        .collect();
    assert!(
        !backups.is_empty(),
        "解析失败应先备份原文件，避免用户密钥随损坏丢失"
    );
}

// =============================================================================
// 作用域写盘基线（P1 跨作用域泄漏修复）
// =============================================================================

#[test]
fn scope_file_write_does_not_materialize_other_scope_secrets() {
    let dir = tempfile::tempdir().unwrap();
    let user_path = dir.path().join("user.toml");
    let project_path = dir.path().join("project").join("config.toml");

    // 用户级：定义提供商 + 明文 key
    let mut user = SinoCodeConfig::default();
    user.general.providers.push(entry("secret-provider", "m"));
    user.general.default_provider = "secret-provider".into();
    user.api_keys.insert(
        "secret-provider".to_string(),
        ApiKeyValues::Single("sk-USER-PLAINTEXT".to_string()),
    );
    user.save_to_file(&user_path).unwrap();

    // 写盘基线 = 项目作用域文件自己的内容（尚不存在 → 默认配置）
    assert!(
        !SinoCodeConfig::load_scope_file(&project_path)
            .api_keys
            .contains_key("secret-provider"),
        "单作用域基线不得包含用户级密钥"
    );
    let mut project = SinoCodeConfig::load_scope_file(&project_path);
    project.general.default_provider = "secret-provider".into();
    project.save_to_file(&project_path).unwrap();

    // 落盘的项目文件里不得出现用户级明文 key 与提供商条目
    let written = std::fs::read_to_string(&project_path).unwrap();
    assert!(
        !written.contains("sk-USER-PLAINTEXT"),
        "项目级配置不得物化用户级明文 API Key，实有:\n{}",
        written
    );
    assert!(
        !written.contains("[[general.providers]]"),
        "项目级配置不得物化用户级提供商条目，实有:\n{}",
        written
    );
    assert!(
        written.contains("default_provider = \"secret-provider\""),
        "覆盖键本身应写入"
    );
}
