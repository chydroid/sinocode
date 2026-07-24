// =============================================================================
// CnCoder Core - 配置重载监听器回调模式 (Config Reload Listeners)
// =============================================================================
// 借鉴 jcode `config.rs` 的 `on_config_reloaded` / `notify_config_reloaded`：
// - 发布-订阅模式，各子系统在初始化时注册配置重载回调
// - 配置变更时自动通知所有订阅者，触发缓存失效、状态重建等副作用
//
// 与现有 ConfigWatcher watch::channel 的关系：
//   - watch::channel：订阅者需主动 poll rx.changed()，容易遗漏
//   - 本模块回调模式：子系统 on_config_reloaded(|| { my_cache.clear(); }) 即可
//   - 两者互补：watch::channel 用于获取新配置值，回调用于触发副作用
// =============================================================================

use std::sync::{Mutex, OnceLock};
use tracing::debug;

/// 配置重载回调类型
///
/// 回调在配置重载后被调用，无参数（回调内部通过 watch::Receiver
/// 或全局配置获取新值）。
type ConfigReloadCallback = Box<dyn Fn() + Send + Sync>;

/// 进程级全局回调列表
static LISTENERS: OnceLock<Mutex<Vec<ConfigReloadCallback>>> = OnceLock::new();

/// 获取全局回调列表
fn listeners() -> &'static Mutex<Vec<ConfigReloadCallback>> {
    LISTENERS.get_or_init(|| Mutex::new(Vec::new()))
}

/// 注册配置重载监听器（借鉴 jcode `on_config_reloaded`）
///
/// 子系统在初始化时调用此函数注册回调。配置重载时，所有注册的回调
/// 会被依次调用，触发缓存失效、状态重建等副作用。
///
/// # 参数
/// - `callback`: 配置重载时调用的回调闭包
///
/// # 示例
/// ```ignore
/// use cncoder_core::config_reload_listeners::on_config_reloaded;
///
/// // 子系统初始化时注册
/// on_config_reloaded(|| {
///     tracing::info!("配置已重载，清除工具缓存");
///     // my_cache.clear();
/// });
/// ```
pub fn on_config_reloaded<F>(callback: F)
where
    F: Fn() + Send + Sync + 'static,
{
    let mut listeners = listeners().lock().expect("ConfigReloadListeners mutex poisoned");
    listeners.push(Box::new(callback));
    debug!("ConfigReloadListener 已注册（当前共 {} 个）", listeners.len());
}

/// 通知所有监听器配置已重载（借鉴 jcode `notify_config_reloaded`）
///
/// ConfigWatcher 在配置重载并广播新配置后调用此函数。
/// 所有注册的回调会被依次调用。
///
/// # 注意
/// 回调执行是同步的，不应在回调中执行耗时操作。
/// 如需异步处理，回调内部可 spawn 异步任务。
pub fn notify_config_reloaded() {
    let listeners = listeners().lock().expect("ConfigReloadListeners mutex poisoned");
    let count = listeners.len();
    debug!("ConfigReloadListener: 通知 {} 个监听器", count);

    for (idx, callback) in listeners.iter().enumerate() {
        // 单个回调失败不应影响其他回调
        // 使用 std::panic::catch_unwind 隔离 panic
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            callback();
        }));
        if result.is_err() {
            tracing::warn!(
                "ConfigReloadListener: 第 {} 个回调触发 panic，已隔离",
                idx
            );
        }
    }
}

/// 获取已注册的监听器数量（用于测试和诊断）
pub fn listener_count() -> usize {
    listeners()
        .lock()
        .expect("ConfigReloadListeners mutex poisoned")
        .len()
}

/// 清除所有监听器（仅用于测试）
#[cfg(test)]
pub fn clear_listeners() {
    listeners()
        .lock()
        .expect("ConfigReloadListeners mutex poisoned")
        .clear();
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    #[test]
    fn test_register_and_notify() {
        clear_listeners();

        let counter = Arc::new(AtomicUsize::new(0));
        let counter_clone = counter.clone();

        on_config_reloaded(move || {
            counter_clone.fetch_add(1, Ordering::SeqCst);
        });

        assert_eq!(listener_count(), 1);
        assert_eq!(counter.load(Ordering::SeqCst), 0);

        notify_config_reloaded();
        assert_eq!(counter.load(Ordering::SeqCst), 1);

        notify_config_reloaded();
        assert_eq!(counter.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn test_multiple_listeners() {
        clear_listeners();

        let counter1 = Arc::new(AtomicUsize::new(0));
        let counter2 = Arc::new(AtomicUsize::new(0));

        let c1 = counter1.clone();
        let c2 = counter2.clone();

        on_config_reloaded(move || {
            c1.fetch_add(1, Ordering::SeqCst);
        });
        on_config_reloaded(move || {
            c2.fetch_add(1, Ordering::SeqCst);
        });

        assert_eq!(listener_count(), 2);

        notify_config_reloaded();
        assert_eq!(counter1.load(Ordering::SeqCst), 1);
        assert_eq!(counter2.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn test_panic_isolation() {
        clear_listeners();

        let counter = Arc::new(AtomicUsize::new(0));
        let counter_clone = counter.clone();

        // 第一个回调 panic
        on_config_reloaded(|| {
            panic!("test panic");
        });

        // 第二个回调正常执行
        on_config_reloaded(move || {
            counter_clone.fetch_add(1, Ordering::SeqCst);
        });

        notify_config_reloaded();

        // 即使第一个回调 panic，第二个也应执行
        assert_eq!(counter.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn test_notify_no_listeners() {
        clear_listeners();
        assert_eq!(listener_count(), 0);

        // 无监听器时不应 panic
        notify_config_reloaded();
    }
}
