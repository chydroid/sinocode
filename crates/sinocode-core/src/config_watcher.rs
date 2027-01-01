// =============================================================================
// SinoCode Core - 配置文件热重载监听器（M14）
// =============================================================================
//
// 监听 config.toml 文件变更，自动重载配置并广播给订阅者。
//
// 设计要点：
// 1. 基于 notify::RecommendedWatcher 监听 config.toml 所在目录
//    （监听目录而非文件，避免 Windows 上编辑器原子替换文件时丢失事件）
// 2. 通过 tokio::sync::mpsc::unbounded_channel 将同步回调转发到异步任务
// 3. Debounce 500ms：合并短时间内的事件风暴（编辑器保存常触发多次事件）
// 4. 防循环：通过 TOML 序列化对比新旧配置，内容相同则不广播
//    （这同时解决了 update_config handler 写文件触发 watcher 的循环问题）
// 5. 通过 tokio::sync::watch::channel 广播新配置给多个订阅者
//    （watch 适合"最新值优先"的配置广播场景，订阅者只关心当前值）
//
// 生命周期：
// - ConfigWatcher::start() 创建 watcher + spawn reload 任务
// - ConfigWatcher 被 drop 时，watcher 停止 → event channel 关闭 → 任务退出
// - 任务退出时 drop watch::Sender → 所有 Receiver 收到 channel 关闭通知
// =============================================================================

use crate::config::SinoCodeConfig;
use notify::{Config as NotifyConfig, Event, RecommendedWatcher, RecursiveMode, Watcher};
use std::path::PathBuf;
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tracing::{debug, info, warn};

/// Debounce 等待时间：合并短时间内的多次文件事件
const DEBOUNCE_MS: u64 = 500;

/// 配置变更监听器
///
/// 监听 config.toml 文件变更，自动重载并广播新配置。
///
/// # 用法
///
/// ```ignore
/// use sinocode_core::config::SinoCodeConfig;
/// use sinocode_core::config_watcher::ConfigWatcher;
///
/// let config = SinoCodeConfig::load();
/// let config_path = SinoCodeConfig::find_config_file()
///     .unwrap_or_else(|| dirs::home_dir().unwrap().join(".sinocode/config.toml"));
///
/// let (_watcher, mut rx) = ConfigWatcher::start(config_path, config.clone());
///
/// // 在另一个任务中监听变更
/// tokio::spawn(async move {
///     while rx.changed().await.is_ok() {
///         let new_config = rx.borrow().clone();
///         println!("配置已更新: {:?}", new_config.general);
///     }
/// });
/// ```
///
/// # 生命周期
///
/// - 持有 `ConfigWatcher` 实例期间，监听持续生效
/// - drop `ConfigWatcher` 后，监听停止，所有 `Receiver` 收到关闭信号
pub struct ConfigWatcher {
    /// notify watchers（drop 即停止监听）
    /// 空表示监听启动失败（如目录不存在），但 watch channel 仍可用。
    /// 用户级与项目级配置可能位于不同目录，因此按目录各持一个 watcher。
    _watchers: Vec<RecommendedWatcher>,
    /// 无任何 watcher 时由本结构持有 watch Sender：否则 `start_paths` 返回时
    /// `tx` 立即 drop，`rx.changed()` 会立刻报 Closed，与文档的「channel 仍然有效」矛盾。
    /// 正常路径下 `tx` 移交给 reload 任务（watcher 被 drop → 任务退出 → tx drop）。
    _tx: Option<watch::Sender<SinoCodeConfig>>,
}

impl ConfigWatcher {
    /// 创建并启动配置监听器（单个文件）
    ///
    /// # 参数
    /// - `config_path`: 要监听的 config.toml 路径
    /// - `initial_config`: 初始配置（作为 watch channel 的初始值和对比基准）
    pub fn start(
        config_path: PathBuf,
        initial_config: SinoCodeConfig,
    ) -> (Self, watch::Receiver<SinoCodeConfig>) {
        Self::start_paths(vec![config_path], initial_config)
    }

    /// 创建并启动配置监听器（多个文件，按优先级从低到高深合并）
    ///
    /// 配置生效顺序与 `SinoCodeConfig::load()` 一致：靠后的文件覆盖靠前的文件。
    /// 任一文件所在目录监听失败只告警，不影响其余文件。
    ///
    /// # 注意
    ///
    /// 监听启动失败（目录不存在、权限不足）时记录警告并返回空 watchers 的
    /// 实例。watch channel 仍然有效，只是不会触发任何更新。
    pub fn start_paths(
        paths: Vec<PathBuf>,
        initial_config: SinoCodeConfig,
    ) -> (Self, watch::Receiver<SinoCodeConfig>) {
        let (tx, rx) = watch::channel(initial_config.clone());

        // 事件转发通道：notify 同步回调 → 异步任务
        // UnboundedSender::send() 可在同步上下文调用，不会阻塞
        let (event_tx, event_rx) = mpsc::unbounded_channel::<()>();

        let mut watchers = Vec::new();
        for config_path in &paths {
            // 监听 config.toml 所在目录（而非文件本身）
            // 原因：Windows 上编辑器常通过"写临时文件 + rename"保存，直接监听文件
            // 会在 rename 后丢失事件。监听目录则能捕获 rename 事件。
            let watch_dir: PathBuf = config_path
                .parent()
                .map(|p| p.to_path_buf())
                .unwrap_or_else(|| PathBuf::from("."));

            let config_file_name = config_path
                .file_name()
                .map(|n| n.to_os_string())
                .unwrap_or_default();

            let event_tx = event_tx.clone();
            let watcher_result = RecommendedWatcher::new(
                move |res: notify::Result<Event>| {
                    if let Ok(event) = res {
                        // 只关心涉及 config 文件的事件
                        let involves_config = event.paths.iter().any(|p| {
                            p.file_name()
                                .map(|n| n == config_file_name.as_os_str())
                                .unwrap_or(false)
                        });
                        if involves_config {
                            // R11-DEEP-005: 不再静默丢弃 send 错误。send 失败唯一原因是
                            // event_rx 已 drop（reload 任务退出，通常发生在 ConfigWatcher 被
                            // drop 时）。这种情况下记录 debug 日志便于排障，不报错。
                            if let Err(e) = event_tx.send(()) {
                                tracing::debug!(
                                    "配置监听事件转发失败（reload 任务已退出？）: {}",
                                    e
                                );
                            }
                        }
                    }
                },
                NotifyConfig::default(),
            );

            let mut watcher = match watcher_result {
                Ok(w) => w,
                Err(e) => {
                    warn!(
                        "创建配置文件监听器失败 ({:?}): {}, 该来源热重载未启用",
                        config_path, e
                    );
                    continue;
                }
            };

            if let Err(e) = watcher.watch(&watch_dir, RecursiveMode::NonRecursive) {
                warn!(
                    "启动配置文件监听失败 (dir={:?}): {}, 该来源热重载未启用",
                    watch_dir, e
                );
                continue;
            }

            info!(
                "配置热重载监听: {:?} (debounce={}ms)",
                config_path, DEBOUNCE_MS
            );
            watchers.push(watcher);
        }

        if watchers.is_empty() {
            debug!("未启用任何配置热重载监听（配置目录不存在或无权限）");
            return (
                Self {
                    _watchers: Vec::new(),
                    _tx: Some(tx),
                },
                rx,
            );
        }

        // 启动 debounce + reload 任务
        // 任务持有 tx，watchers 持有 event_tx（通过闭包）
        // 当 ConfigWatcher 被 drop 时：
        //   1. watchers 被 drop → 闭包被 drop → event_tx 被 drop
        //   2. event_rx.recv() 返回 None → 任务退出
        //   3. tx 被 drop → watch channel 关闭
        let reload_paths = paths;
        tokio::spawn(async move {
            let mut event_rx = event_rx;
            let mut last_config_toml = serialize_config(&initial_config);
            let debounce = Duration::from_millis(DEBOUNCE_MS);

            loop {
                // 等待第一个事件
                match event_rx.recv().await {
                    Some(()) => {}
                    None => {
                        debug!("配置监听事件通道已关闭，reload 任务退出");
                        break;
                    }
                }

                // Debounce：收集后续事件直到静默 DEBOUNCE_MS
                let mut deadline = tokio::time::Instant::now() + debounce;
                loop {
                    tokio::select! {
                        _ = tokio::time::sleep_until(deadline) => {
                            // 静默期结束，开始重载
                            break;
                        }
                        maybe_event = event_rx.recv() => {
                            match maybe_event {
                                Some(()) => {
                                    // 重置 deadline，继续等待静默期
                                    deadline = tokio::time::Instant::now() + debounce;
                                }
                                None => {
                                    // 通道关闭，立即处理已收到的事件后退出
                                    debug!("配置监听事件通道在 debounce 期间关闭");
                                    break;
                                }
                            }
                        }
                    }
                }

                // 重载配置：按启动时确定的来源列表深合并
                // （try_load_merged_from_paths 内部已应用环境变量覆盖与 api_keys
                //   规范化，与 SinoCodeConfig::load() 保持一致）
                debug!("检测到配置文件变更，重载中: {:?}", reload_paths);
                let new_config = match SinoCodeConfig::try_load_merged_from_paths(&reload_paths) {
                    Ok(config) => config,
                    Err(e) => {
                        // 例如编辑器写入过程中的瞬时半截文件：跳过本次重载，
                        // 不要用默认配置覆盖正在运行的配置
                        warn!("配置重载失败 {:?}: {}，跳过本次更新", reload_paths, e);
                        continue;
                    }
                };

                // 防循环：通过 TOML 序列化对比新旧配置
                let new_toml = serialize_config(&new_config);
                if new_toml == last_config_toml {
                    debug!("配置内容未变化，跳过广播");
                    continue;
                }

                last_config_toml = new_toml;
                info!("配置已热重载: {:?}", reload_paths);

                // 配置热重载后记录缓存失效
                // 热重载的配置变更（如 default_model、tools 列表）会改变 system prompt 前缀，
                // 使 provider 的 prompt cache 命中失效。记录此事件便于诊断 cache miss。
                crate::prompt_cache::record_cache_invalidation(
                    "config_reload",
                    &format!(
                        "配置热重载: {:?}（system prompt 前缀可能已变更）",
                        reload_paths
                    ),
                );

                // 广播新配置
                if tx.send(new_config).is_err() {
                    // 所有订阅者已关闭，退出
                    debug!("所有配置订阅者已关闭，reload 任务退出");
                    break;
                }

                // 通知所有注册的回调
                // 触发子系统缓存失效、状态重建等副作用
                // （与 watch::channel 互补：watch 用于获取新值，回调用于触发副作用）
                crate::config_reload_listeners::notify_config_reloaded();
            }
        });

        (
            Self {
                _watchers: watchers,
                _tx: None,
            },
            rx,
        )
    }
}

/// 序列化配置为 TOML 字符串用于对比
///
/// 使用 TOML 而非 JSON，因为配置本身就是 TOML 格式，序列化更稳定。
/// 失败时返回空字符串（视为"总是不同"，触发广播）。
///
/// R14-DEEP-013: 不再静默吞噬序列化错误。空字符串会让防循环判断认为
/// "配置已变化"从而触发广播，但底层序列化失败意味着后续每次序列化都会
/// 返回空字符串，导致 watch channel 持续广播但订阅者无法识别真实变化。
/// 记录错误日志便于排查根因（通常是配置结构未正确实现 Serialize）。
fn serialize_config(config: &SinoCodeConfig) -> String {
    toml::to_string(config).unwrap_or_else(|e| {
        tracing::error!("配置 TOML 序列化失败: {}，将返回空字符串触发广播", e);
        String::new()
    })
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::Write;

    /// L2: 全局环境变量串行化锁
    ///
    /// `test_config_watcher_preserves_env_overrides` 设置 `SINOCODE_MODEL` 环境变量，
    /// 在并行测试模式下会污染其他同时运行的测试（如 `test_config_watcher_detects_file_change`
    /// 依赖 default_model 默认值）。使用全局 Mutex 强制所有测试串行执行，避免环境变量竞争。
    /// 比 `serial_test` crate 更轻量，无需添加依赖。
    static TEST_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// 辅助：写入配置文件
    ///
    /// 使用 SinoCodeConfig::default() 序列化为完整 TOML，避免遗漏必需字段。
    fn write_config(path: &std::path::Path, default_model: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let mut config = SinoCodeConfig::default();
        config.general.default_model = default_model.to_string();
        let content = toml::to_string(&config).expect("序列化默认配置失败");
        fs::write(path, content).unwrap();
    }

    #[test]
    fn test_serialize_config_returns_toml_string() {
        let config = SinoCodeConfig::default();
        let toml_str = serialize_config(&config);
        assert!(!toml_str.is_empty(), "默认配置序列化不应为空");
        assert!(
            toml_str.contains("[general]") || toml_str.contains("[server]"),
            "TOML 应包含节标题，实际: {}",
            toml_str
        );
    }

    #[test]
    fn test_serialize_config_different_for_different_configs() {
        let mut c1 = SinoCodeConfig::default();
        c1.general.default_model = "model-a".to_string();

        let mut c2 = SinoCodeConfig::default();
        c2.general.default_model = "model-b".to_string();

        assert_ne!(
            serialize_config(&c1),
            serialize_config(&c2),
            "不同配置应序列化为不同字符串"
        );
    }

    #[test]
    fn test_serialize_config_same_for_equal_configs() {
        let c1 = SinoCodeConfig::default();
        let c2 = SinoCodeConfig::default();
        assert_eq!(
            serialize_config(&c1),
            serialize_config(&c2),
            "相同配置应序列化为相同字符串"
        );
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn test_config_watcher_returns_initial_config() {
        // L2: 防御性持锁，与同模块其他 #[tokio::test] 保持一致
        // （即使当前 start() 不读 env var，未来变更也不应引入 flaky）
        let _env_guard = TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

        // 即使监听启动失败，watch channel 也应返回初始配置
        let temp_dir = tempfile::tempdir().unwrap();
        let config_path = temp_dir.path().join("nonexistent_dir").join("config.toml");
        let initial = SinoCodeConfig::default();

        let (_watcher, rx) = ConfigWatcher::start(config_path, initial.clone());

        // rx 应立即能获取初始配置
        let current = rx.borrow().clone();
        assert_eq!(
            serialize_config(&current),
            serialize_config(&initial),
            "应能获取初始配置"
        );
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn test_config_watcher_detects_file_change() {
        // L2: 持有全局锁，防止 test_config_watcher_preserves_env_overrides
        // 设置的 SINOCODE_MODEL 环境变量污染本测试的 reload 流程
        // （watcher reload 时会 apply_env_overrides，若 env 被污染则 default_model
        // 会被覆盖为 env 值而非文件值，导致断言失败）
        let _env_guard = TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

        // 端到端测试：写入配置 → 启动 watcher → 修改配置 → 验证收到更新
        let temp_dir = tempfile::tempdir().unwrap();
        let config_path = temp_dir.path().join("config.toml");

        // 写入初始配置
        write_config(&config_path, "initial-model");

        let initial = SinoCodeConfig::load_from_file(&config_path).unwrap();
        assert_eq!(initial.general.default_model, "initial-model");

        let (_watcher, mut rx) = ConfigWatcher::start(config_path.clone(), initial);

        // 修改配置文件
        tokio::time::sleep(Duration::from_millis(200)).await;
        write_config(&config_path, "updated-model");

        // 等待 watcher 检测到变更（debounce 500ms + 一些余量）
        let timeout = Duration::from_secs(3);
        let result = tokio::time::timeout(timeout, async {
            loop {
                rx.changed().await.ok()?;
                let current = rx.borrow().clone();
                if current.general.default_model == "updated-model" {
                    return Some(());
                }
            }
        })
        .await;

        assert!(result.is_ok(), "应在 3 秒内检测到配置变更并广播新配置");
        let current = rx.borrow().clone();
        assert_eq!(
            current.general.default_model, "updated-model",
            "广播的配置应包含新 default_model"
        );
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn test_config_watcher_skips_unchanged_content() {
        // L2: 持有全局锁，防止环境变量污染
        let _env_guard = TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

        // 防循环测试：写入相同内容不应触发广播
        let temp_dir = tempfile::tempdir().unwrap();
        let config_path = temp_dir.path().join("config.toml");

        write_config(&config_path, "stable-model");
        let initial = SinoCodeConfig::load_from_file(&config_path).unwrap();

        let (_watcher, mut rx) = ConfigWatcher::start(config_path.clone(), initial);

        // 等待 watcher 就绪
        tokio::time::sleep(Duration::from_millis(200)).await;

        // 写入相同内容
        write_config(&config_path, "stable-model");

        // 等待 debounce + 余量
        tokio::time::sleep(Duration::from_millis(DEBOUNCE_MS + 500)).await;

        // 应该没有收到变更通知（changed() 会一直阻塞）
        // 用 timeout 验证 1 秒内没有收到变更
        let result = tokio::time::timeout(Duration::from_millis(800), rx.changed()).await;

        assert!(result.is_err(), "相同内容不应触发广播（changed() 应超时）");
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn test_config_watcher_drop_stops_monitoring() {
        // L2: 持有全局锁，防止环境变量污染
        let _env_guard = TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

        // drop watcher 后，文件变更不应再触发广播
        let temp_dir = tempfile::tempdir().unwrap();
        let config_path = temp_dir.path().join("config.toml");

        write_config(&config_path, "before-drop");
        let initial = SinoCodeConfig::load_from_file(&config_path).unwrap();

        let (watcher, mut rx) = ConfigWatcher::start(config_path.clone(), initial);

        // 等待 watcher 就绪
        tokio::time::sleep(Duration::from_millis(200)).await;

        // drop watcher
        drop(watcher);

        // 等待任务退出
        tokio::time::sleep(Duration::from_millis(200)).await;

        // 修改文件
        write_config(&config_path, "after-drop");

        // 等待足够长时间（应无事件）
        tokio::time::sleep(Duration::from_millis(DEBOUNCE_MS + 500)).await;

        // changed() 应返回 Err（channel 关闭）或超时
        let result = tokio::time::timeout(Duration::from_millis(500), rx.changed()).await;

        // 要么超时（无变更），要么 Err（channel 已关闭）
        // 两种情况都算通过：drop 后不再有有效广播
        match result {
            Err(_) => { /* 超时：drop 后无事件，符合预期 */ }
            Ok(Err(_)) => { /* channel 关闭：符合预期 */ }
            Ok(Ok(())) => panic!("drop watcher 后不应再触发配置变更广播"),
        }
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn test_config_watcher_handles_invalid_toml_gracefully() {
        // L2: 持有全局锁，防止环境变量污染
        let _env_guard = TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

        // 配置文件被写入无效 TOML 时，watcher 应跳过本次更新而非崩溃
        let temp_dir = tempfile::tempdir().unwrap();
        let config_path = temp_dir.path().join("config.toml");

        write_config(&config_path, "valid-model");
        let initial = SinoCodeConfig::load_from_file(&config_path).unwrap();

        let (_watcher, mut rx) = ConfigWatcher::start(config_path.clone(), initial);

        // 等待 watcher 就绪
        tokio::time::sleep(Duration::from_millis(200)).await;

        // 写入无效 TOML
        if let Some(parent) = config_path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let mut file = fs::File::create(&config_path).unwrap();
        file.write_all(b"this is not valid toml {{{{").unwrap();
        file.flush().unwrap();
        drop(file);

        // 等待 debounce + 余量
        tokio::time::sleep(Duration::from_millis(DEBOUNCE_MS + 500)).await;

        // 应该没有收到变更通知（解析失败被跳过）
        let result = tokio::time::timeout(Duration::from_millis(500), rx.changed()).await;

        assert!(
            result.is_err(),
            "无效 TOML 解析失败应跳过广播，不应触发变更通知"
        );

        // 恢复有效配置，应能正常检测
        write_config(&config_path, "recovered-model");
        let result = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                rx.changed().await.ok()?;
                let current = rx.borrow().clone();
                if current.general.default_model == "recovered-model" {
                    return Some(());
                }
            }
        })
        .await;
        assert!(result.is_ok(), "恢复有效配置后应能正常检测变更");
    }

    /// F5 加固回归测试：热重载时应保留环境变量覆盖
    ///
    /// 场景：设置 `SINOCODE_MODEL` 环境变量后启动 watcher，修改 config.toml
    /// 的 default_provider 字段（非 default_model，避免与 env 覆盖字段相同
    /// 导致防循环逻辑误判为"未变化"）。修复前：reload 后 default_model 被
    /// 文件值覆盖，env 覆盖丢失；修复后：reload 后仍应用 env 覆盖，
    /// default_model 保持 env 值，同时 default_provider 反映文件变更。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn test_config_watcher_preserves_env_overrides() {
        // L2: 持有全局锁，防止环境变量污染并行运行的其他测试
        let _env_guard = TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

        let temp_dir = tempfile::tempdir().unwrap();
        let config_path = temp_dir.path().join("config.toml");

        // 写入初始配置（default_model = "file-model"）
        write_config(&config_path, "file-model");
        let initial = SinoCodeConfig::load_from_file(&config_path).unwrap();
        // 模拟 env 覆盖（与 SinoCodeConfig::load() 行为一致）
        // 注意：这里使用局部 env var 设置，测试结束后自动恢复
        let env_key = "SINOCODE_MODEL";
        let old_value = std::env::var(env_key).ok();
        std::env::set_var(env_key, "env-overridden-model");

        // 应用 env 覆盖到 initial（模拟 SinoCodeConfig::load() 行为）
        let mut initial_with_env = initial.clone();
        initial_with_env.apply_env_overrides();
        assert_eq!(
            initial_with_env.general.default_model, "env-overridden-model",
            "前置条件：env 覆盖应已应用到 initial"
        );

        let (_watcher, mut rx) = ConfigWatcher::start(config_path.clone(), initial_with_env);

        // 等待 watcher 就绪
        tokio::time::sleep(Duration::from_millis(200)).await;

        // 修改配置文件的 default_provider 字段（非 default_model）
        // 这样 reload 后 default_model 仍被 env 覆盖为 "env-overridden-model"，
        // 而 default_provider 反映文件变更 "new-provider"
        {
            let mut config = SinoCodeConfig::default();
            config.general.default_model = "file-model".to_string();
            config.general.default_provider = "new-provider".to_string();
            let content = toml::to_string(&config).expect("序列化失败");
            fs::write(&config_path, content).unwrap();
        }

        // 等待 watcher 检测到变更
        let result = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                rx.changed().await.ok()?;
                let current = rx.borrow().clone();
                // F5 关键断言：
                // (1) default_model 应保持 env 值（而非被文件值 "file-model" 覆盖）
                // (2) default_provider 应反映文件变更 "new-provider"
                if current.general.default_model == "env-overridden-model"
                    && current.general.default_provider == "new-provider"
                {
                    return Some(());
                }
            }
        })
        .await;

        // 恢复 env var
        if let Some(v) = old_value {
            std::env::set_var(env_key, v);
        } else {
            std::env::remove_var(env_key);
        }

        assert!(
            result.is_ok(),
            "F5: 热重载后 env 覆盖应保留（default_model=env-overridden-model），\
             且文件变更应生效（default_provider=new-provider）"
        );
    }
}
