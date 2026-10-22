// =============================================================================
// 集成测试 - 配置加载/保存/验证
// =============================================================================
// 测试配置的完整生命周期：创建、加载、保存、验证、回退。
// 不依赖真实 API 调用，只测试本地配置逻辑。
// =============================================================================

use sinocode_core::config::{ApiKeyValues, ConfigError, SinoCodeConfig};
use std::path::Path;
use std::sync::Mutex;

/// 环境变量测试互斥锁：防止并行测试修改同一环境变量导致竞争
static ENV_TEST_MUTEX: Mutex<()> = Mutex::new(());

/// 测试配置文件创建和加载的完整流程
#[test]
fn test_config_save_and_load_roundtrip() {
    let tmp = tempfile::tempdir().unwrap();
    let config_path = tmp.path().join(".sinocode").join("config.toml");

    // 创建并保存自定义配置
    let mut config = SinoCodeConfig::default();
    config.general.default_provider = "anthropic".to_string();
    config.general.default_model = "claude-sonnet-4-20250514".to_string();
    config.api_keys.insert(
        "deepseek".to_string(),
        ApiKeyValues::Single("sk-ds-test".to_string()),
    );
    config.save_to_file(&config_path).unwrap();

    // 验证配置文件已创建
    assert!(config_path.exists());

    // 加载配置并验证字段
    let loaded = SinoCodeConfig::load_from_file(&config_path).unwrap();
    assert_eq!(loaded.general.default_provider, "anthropic");
    assert_eq!(loaded.general.default_model, "claude-sonnet-4-20250514");
    assert_eq!(
        loaded.api_keys.get("deepseek").unwrap().first(),
        Some("sk-ds-test")
    );
}

/// 测试加载无效 TOML 文件应返回解析错误
#[test]
fn test_config_invalid_toml_returns_error() {
    let tmp = tempfile::tempdir().unwrap();
    let config_path = tmp.path().join("config.toml");
    std::fs::write(&config_path, "invalid [[[toml").unwrap();

    // 加载无效 TOML 应返回 ParseError
    let result = SinoCodeConfig::load_from_file(&config_path);
    assert!(result.is_err());
    match result.unwrap_err() {
        ConfigError::ParseError(_) => {} // 符合预期
        other => panic!("期望 ParseError，但得到: {:?}", other),
    }
}

/// 测试从不存在的文件加载应返回 IO 错误
#[test]
fn test_config_load_nonexistent_file() {
    let result = SinoCodeConfig::load_from_file(Path::new("/nonexistent/config.toml"));
    assert!(result.is_err());
    match result.unwrap_err() {
        ConfigError::IoError(_) => {} // 符合预期
        other => panic!("期望 IoError，但得到: {:?}", other),
    }
}

/// 测试 API Key 获取优先级：环境变量应优先于配置文件
#[test]
fn test_config_api_key_env_priority() {
    let _guard = ENV_TEST_MUTEX.lock().unwrap();
    // 设置环境变量
    std::env::set_var("OPENAI_API_KEY", "test-key-from-env");

    let mut config = SinoCodeConfig::default();
    config.api_keys.insert(
        "openai".to_string(),
        ApiKeyValues::Single("key-from-config".to_string()),
    );

    // 环境变量应优先于配置文件
    let key = config.get_api_key("openai");
    assert_eq!(key, Some("test-key-from-env".to_string()));

    // 清理环境变量
    std::env::remove_var("OPENAI_API_KEY");
}

/// 测试 API Key 从配置文件获取（无环境变量时）
#[test]
fn test_config_api_key_from_config_fallback() {
    let _guard = ENV_TEST_MUTEX.lock().unwrap();
    // 确保环境变量不存在
    std::env::remove_var("OPENAI_API_KEY");

    let mut config = SinoCodeConfig::default();
    config.api_keys.insert(
        "openai".to_string(),
        ApiKeyValues::Single("sk-from-config".to_string()),
    );

    let key = config.get_api_key("openai");
    assert_eq!(key, Some("sk-from-config".to_string()));
}

/// 测试 API Key 未配置时返回 None
#[test]
fn test_config_api_key_not_found() {
    let _guard = ENV_TEST_MUTEX.lock().unwrap();
    std::env::remove_var("OPENAI_API_KEY");

    let config = SinoCodeConfig::default();
    let key = config.get_api_key("openai");
    assert_eq!(key, None);
}

/// 测试服务器配置默认值
#[test]
fn test_server_config_default() {
    let config = SinoCodeConfig::default();
    assert_eq!(config.server.host, "127.0.0.1");
    assert_eq!(config.server.port, 9876);
}

/// 测试默认配置的完整性
#[test]
fn test_default_config_values() {
    let config = SinoCodeConfig::default();

    // 通用配置
    // R2.3e: default_provider/default_model 返回空字符串，首次启动未配置时由 ModelRouter 返回配置引导错误
    assert_eq!(config.general.default_provider, "");
    assert_eq!(config.general.default_model, "");
    assert_eq!(config.general.context_window, 200_000);
    assert!(config.general.project_root.is_none());

    // Agent 配置
    assert_eq!(config.agent.max_iterations, 200);
    assert_eq!(config.agent.inference_timeout_secs, 120);
    assert_eq!(config.agent.compaction_threshold, 100_000);
    assert!(config.agent.auto_approve_low_risk);
    assert!(!config.agent.plan_mode);

    // 沙箱配置
    assert!(config.sandbox.network_enabled);
    assert!(!config.sandbox.strict_mode);

    // API Keys 默认为空
    assert!(config.api_keys.is_empty());
}

/// 测试配置目录自动创建
#[test]
fn test_config_auto_creates_directory() {
    let tmp = tempfile::tempdir().unwrap();
    // 嵌套不存在的目录
    let config_path = tmp.path().join("a").join("b").join("config.toml");

    let config = SinoCodeConfig::default();
    config.save_to_file(&config_path).unwrap();
    assert!(config_path.exists());
}

/// 测试部分 TOML 配置解析（缺失字段使用默认值）
#[test]
fn test_partial_toml_config() {
    let tmp = tempfile::tempdir().unwrap();
    let config_path = tmp.path().join("config.toml");
    std::fs::write(
        &config_path,
        r#"[general]
default_provider = "deepseek"
"#,
    )
    .unwrap();

    let config = SinoCodeConfig::load_from_file(&config_path).unwrap();
    // 指定的值
    assert_eq!(config.general.default_provider, "deepseek");
    // 未指定的值使用默认值（R2.3e: default_model 默认为空字符串）
    assert_eq!(config.general.default_model, "");
    assert_eq!(config.general.context_window, 200_000);
}

/// 测试配置序列化再反序列化的一致性
#[test]
fn test_config_serialize_deserialize_consistency() {
    let mut config = SinoCodeConfig::default();
    config.general.default_provider = "deepseek".to_string();
    config.general.default_model = "deepseek-v4-flash".to_string();
    config.api_keys.insert(
        "deepseek".to_string(),
        ApiKeyValues::Single("sk-ds-test".to_string()),
    );
    config.agent.max_iterations = 100;
    config.sandbox.strict_mode = true;

    // 序列化为 TOML
    let toml_str = toml::to_string_pretty(&config).unwrap();

    // 反序列化
    let deserialized: SinoCodeConfig = toml::from_str(&toml_str).unwrap();

    assert_eq!(deserialized.general.default_provider, "deepseek");
    assert_eq!(deserialized.general.default_model, "deepseek-v4-flash");
    assert_eq!(
        deserialized.api_keys.get("deepseek").unwrap().first(),
        Some("sk-ds-test")
    );
    assert_eq!(deserialized.agent.max_iterations, 100);
    assert!(deserialized.sandbox.strict_mode);
}
