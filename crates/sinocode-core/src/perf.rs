// =============================================================================
// SinoCode Core - 性能档位 (Performance Tier)
// =============================================================================
// 进程全局的性能档位：满档/降级/极限。消费方按档位收缩刷新率、子代理并行度、
// 日志量（`PerformanceTier` 的四个方法）。
//
// 历史与边界（§10.7 的收口决策）：
// - 本模块曾有「按本机负载自动降档」的采样链（sample_system →
//   PerfPolicy::update → update_profile），但 `update_profile`/`sample_system`
//   在真实进程里**零调用点**——没有任何定时器或入口驱动它，自动降档不可达；
//   `impl_execute.rs`「档位由定时器驱动变化」的注释与实现不符。
// - 2026-10 决策：删除采样链而不是补一个定时器。理由：SinoCode 的并发瓶颈
//   场景（批处理子代理）已有显式档位入口，自动降档会引入「用户/测试设置的
//   档位被进程悄悄改掉」的不可预期性；若将来需要，档位机制仍在，接一个
//   采样定时器即可，不必保留不可达的代码与误导注释。
// - 现在档位的写入方只有 `set_tier`（测试的 TierGuard 等）与未来的外部
//   显式入口；读取方每批次开始时刷新并发度（`subagent/impl_execute.rs`）。
// =============================================================================

use std::sync::{Mutex, OnceLock};

/// 性能档位
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PerformanceTier {
    /// 满档：系统空闲，全部功能开启
    #[default]
    Full,
    /// 降级档：系统繁忙，减少非必要消耗
    Reduced,
    /// 极限档：系统严重过载，仅保留核心功能
    Critical,
}

impl PerformanceTier {
    pub fn redraw_fps(&self) -> u32 {
        match self {
            Self::Full => 60,
            Self::Reduced => 30,
            Self::Critical => 15,
        }
    }

    /// 高负载时收缩子代理并行度（基准值的比例，至少 1）
    pub fn max_parallel_subagents(&self, base: usize) -> usize {
        match self {
            Self::Full => base,
            Self::Reduced => (base / 2).max(1),
            Self::Critical => 1,
        }
    }

    pub fn verbose_logging(&self) -> bool {
        matches!(self, Self::Full)
    }

    pub fn enable_background_tasks(&self) -> bool {
        !matches!(self, Self::Critical)
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Reduced => "reduced",
            Self::Critical => "critical",
        }
    }
}

// -------------------- 进程级全局档位 --------------------

static GLOBAL_TIER: OnceLock<Mutex<PerformanceTier>> = OnceLock::new();

fn global_tier() -> &'static Mutex<PerformanceTier> {
    GLOBAL_TIER.get_or_init(|| Mutex::new(PerformanceTier::default()))
}

/// 获取当前性能档位
pub fn current_tier() -> PerformanceTier {
    *global_tier().lock().unwrap_or_else(|e| e.into_inner())
}

/// 显式设置档位（用户覆盖 / 测试夹具）。
///
/// 注意这是进程全局：并行测试会互相影响，测试里用 TierGuard
/// （`subagent/tests/part2.rs`）在结束时恢复 Full。
pub fn set_tier(tier: PerformanceTier) {
    *global_tier().lock().unwrap_or_else(|e| e.into_inner()) = tier;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_performance_tier_redraw_fps() {
        assert_eq!(PerformanceTier::Full.redraw_fps(), 60);
        assert_eq!(PerformanceTier::Reduced.redraw_fps(), 30);
        assert_eq!(PerformanceTier::Critical.redraw_fps(), 15);
    }

    #[test]
    fn test_performance_tier_max_parallel_subagents() {
        assert_eq!(PerformanceTier::Full.max_parallel_subagents(10), 10);
        assert_eq!(PerformanceTier::Reduced.max_parallel_subagents(10), 5);
        assert_eq!(PerformanceTier::Critical.max_parallel_subagents(10), 1);
        assert_eq!(PerformanceTier::Reduced.max_parallel_subagents(1), 1);
    }

    #[test]
    fn test_performance_tier_flags() {
        assert!(PerformanceTier::Full.verbose_logging());
        assert!(!PerformanceTier::Reduced.verbose_logging());
        assert!(!PerformanceTier::Critical.verbose_logging());

        assert!(PerformanceTier::Full.enable_background_tasks());
        assert!(PerformanceTier::Reduced.enable_background_tasks());
        assert!(!PerformanceTier::Critical.enable_background_tasks());
    }

    #[test]
    fn test_performance_tier_as_str() {
        assert_eq!(PerformanceTier::Full.as_str(), "full");
        assert_eq!(PerformanceTier::Reduced.as_str(), "reduced");
        assert_eq!(PerformanceTier::Critical.as_str(), "critical");
    }

    #[test]
    fn test_current_tier_returns_default() {
        // 测试全局函数可用（可能被其他测试修改，只验证不 panic）
        let _tier = current_tier();
    }

    #[test]
    fn test_set_tier_round_trip() {
        set_tier(PerformanceTier::Critical);
        assert_eq!(current_tier(), PerformanceTier::Critical);
        // 恢复默认，避免污染同进程的兄弟测试（同 TierGuard 的约定）
        set_tier(PerformanceTier::Full);
    }
}
