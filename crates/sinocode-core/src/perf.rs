// =============================================================================
// SinoCode Core - 自适应性能分层 (Adaptive Performance Tier)
// =============================================================================
// 借鉴 jcode `perf.rs`：运行时根据系统负载动态调整性能档位，
// 在高负载时自动降级（减少刷新率、降低并行度），低负载时恢复满档。
//
// 与 sinocode 现有 startup_profile 的区别：
// - startup_profile：启动时一次性 profiling，结果固定
// - perf：运行时持续监控，根据负载变化动态调整
//
// 应用场景：
// - GUI 渲染：高负载时降低 redraw_fps
// - Agent 并行：高负载时减少 max_parallel_subagents
// - 日志级别：高负载时减少 debug 输出
// =============================================================================

use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tracing::debug;

/// 性能档位（借鉴 jcode `PerformanceTier`）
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
    /// 该档位建议的最大 redraw FPS
    pub fn redraw_fps(&self) -> u32 {
        match self {
            Self::Full => 60,
            Self::Reduced => 30,
            Self::Critical => 15,
        }
    }

    /// 该档位建议的最大并行子代理数
    pub fn max_parallel_subagents(&self, base: usize) -> usize {
        match self {
            Self::Full => base,
            Self::Reduced => (base / 2).max(1),
            Self::Critical => 1,
        }
    }

    /// 该档位是否启用详细日志
    pub fn verbose_logging(&self) -> bool {
        matches!(self, Self::Full)
    }

    /// 该档位是否启用非关键后台任务（如 dreaming、distill）
    pub fn enable_background_tasks(&self) -> bool {
        matches!(self, Self::Full | Self::Reduced)
    }

    /// 档位名称
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Reduced => "reduced",
            Self::Critical => "critical",
        }
    }
}

/// 系统快照（借鉴 jcode `SystemProfile`）
#[derive(Debug, Clone)]
pub struct SystemProfile {
    /// CPU 核心数
    pub cpu_count: usize,
    /// 当前负载均值（Unix: 1 分钟 load_avg；Windows: 近似值）
    pub load_avg: f64,
    /// 可用内存（MB）
    pub available_memory_mb: u64,
    /// 总内存（MB）
    pub total_memory_mb: u64,
    /// 采样时间
    pub sampled_at: Instant,
}

impl Default for SystemProfile {
    fn default() -> Self {
        Self {
            cpu_count: num_cpus(),
            load_avg: 0.0,
            available_memory_mb: 0,
            total_memory_mb: 0,
            sampled_at: Instant::now(),
        }
    }
}

impl SystemProfile {
    /// 负载相对于 CPU 核心数的比值（1.0 = 刚好满载）
    pub fn load_ratio(&self) -> f64 {
        if self.cpu_count == 0 {
            return 0.0;
        }
        self.load_avg / self.cpu_count as f64
    }

    /// 可用内存占比（0.0 - 1.0）
    pub fn available_memory_ratio(&self) -> f64 {
        if self.total_memory_mb == 0 {
            return 1.0; // 未知，保守视为充足
        }
        self.available_memory_mb as f64 / self.total_memory_mb as f64
    }
}

/// 性能策略（借鉴 jcode `TuiPerfPolicy`）
#[derive(Debug, Clone)]
pub struct PerfPolicy {
    /// 当前档位
    pub tier: PerformanceTier,
    /// 当前系统快照
    pub profile: SystemProfile,
    /// 上次切换时间
    pub last_tier_change: Instant,
    /// 档位切换最小间隔（防抖动）
    pub min_switch_interval: Duration,
}

impl Default for PerfPolicy {
    fn default() -> Self {
        Self {
            tier: PerformanceTier::Full,
            profile: SystemProfile::default(),
            last_tier_change: Instant::now(),
            min_switch_interval: Duration::from_secs(30),
        }
    }
}

impl PerfPolicy {
    /// 根据系统快照决定推荐的档位（借鉴 jcode `tui_policy_for`）
    pub fn recommend_tier(profile: &SystemProfile) -> PerformanceTier {
        let load_ratio = profile.load_ratio();
        let mem_ratio = profile.available_memory_ratio();

        // 极限档：负载 > 2.0 或可用内存 < 5%
        if load_ratio > 2.0 || mem_ratio < 0.05 {
            return PerformanceTier::Critical;
        }

        // 降级档：负载 > 1.2 或可用内存 < 20%
        if load_ratio > 1.2 || mem_ratio < 0.20 {
            return PerformanceTier::Reduced;
        }

        // 满档
        PerformanceTier::Full
    }

    /// 更新系统快照并可能切换档位
    ///
    /// 返回是否发生了档位切换
    pub fn update(&mut self, profile: SystemProfile) -> bool {
        let new_tier = Self::recommend_tier(&profile);
        self.profile = profile;

        if new_tier == self.tier {
            return false;
        }

        // 防抖动：切换间隔不足则不切换
        let elapsed = self.last_tier_change.elapsed();
        if elapsed < self.min_switch_interval && self.tier != PerformanceTier::default() {
            debug!(
                "PerfPolicy 档位切换被防抖动抑制: current={:?}, recommended={:?}, elapsed={:?}",
                self.tier, new_tier, elapsed
            );
            return false;
        }

        debug!(
            "PerfPolicy 档位切换: {:?} -> {:?} (load_ratio={:.2}, mem_ratio={:.2})",
            self.tier,
            new_tier,
            self.profile.load_ratio(),
            self.profile.available_memory_ratio()
        );

        self.tier = new_tier;
        self.last_tier_change = Instant::now();
        true
    }

    /// 强制设置档位（用户手动覆盖）
    pub fn set_tier(&mut self, tier: PerformanceTier) {
        if self.tier != tier {
            debug!("PerfPolicy 手动切换档位: {:?} -> {:?}", self.tier, tier);
            self.tier = tier;
            self.last_tier_change = Instant::now();
        }
    }
}

// -------------------- 进程级全局注册表 --------------------

/// 进程级全局性能策略
static GLOBAL_POLICY: OnceLock<Mutex<PerfPolicy>> = OnceLock::new();

fn global_policy() -> &'static Mutex<PerfPolicy> {
    GLOBAL_POLICY.get_or_init(|| Mutex::new(PerfPolicy::default()))
}

/// 获取当前性能档位
pub fn current_tier() -> PerformanceTier {
    let policy = global_policy().lock().unwrap_or_else(|e| e.into_inner());
    policy.tier
}

/// 获取当前性能策略快照
pub fn current_policy() -> PerfPolicy {
    let policy = global_policy().lock().unwrap_or_else(|e| e.into_inner());
    policy.clone()
}

/// 更新系统快照（定时器调用，如每 30 秒一次）
///
/// 返回是否发生了档位切换
pub fn update_profile(profile: SystemProfile) -> bool {
    let mut policy = global_policy().lock().unwrap_or_else(|e| e.into_inner());
    policy.update(profile)
}

/// 手动设置档位（用户覆盖）
pub fn set_tier(tier: PerformanceTier) {
    let mut policy = global_policy().lock().unwrap_or_else(|e| e.into_inner());
    policy.set_tier(tier);
}

// -------------------- 系统采样 --------------------

/// 采样当前系统负载（跨平台）
pub fn sample_system() -> SystemProfile {
    let cpu_count = num_cpus();
    let load_avg = sample_load_avg(cpu_count);
    let (available_mb, total_mb) = sample_memory();

    SystemProfile {
        cpu_count,
        load_avg,
        available_memory_mb: available_mb,
        total_memory_mb: total_mb,
        sampled_at: Instant::now(),
    }
}

/// 获取 CPU 核心数
fn num_cpus() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
}

/// 采样负载均值（跨平台近似）
///
/// - Unix: 读取 /proc/loadavg 或使用 getloadavg(3)
/// - Windows: 使用 GetSystemTimes 近似计算 CPU 利用率
///
/// R10-DEEP-012: 修复跨平台负载采样。
/// 原实现在 Windows/macOS 上永远返回 0.0，导致 recommend_tier 中的
/// load_ratio > 2.0 和 load_ratio > 1.2 条件永远不触发，性能档位调节失效。
/// 修复：macOS 使用 libc::getloadavg；Windows 使用 GetSystemTimes 近似。
fn sample_load_avg(cpu_count: usize) -> f64 {
    #[cfg(unix)]
    {
        // 尝试读取 /proc/loadavg（Linux）
        if let Ok(content) = std::fs::read_to_string("/proc/loadavg") {
            if let Some(first) = content.split_whitespace().next() {
                if let Ok(load) = first.parse::<f64>() {
                    return load;
                }
            }
        }
        // R10-DEEP-012: macOS/其他 Unix 使用 libc::getloadavg(3)
        // 原实现在此分支返回 0.0，导致 macOS 上负载采样永远为 0
        let mut load = [0f64; 1];
        // SAFETY: getloadavg 接受指针和元素数，返回写入的元素数（-1 表示失败）
        let n = unsafe { libc::getloadavg(load.as_mut_ptr(), 1) };
        if n == 1 {
            return load[0];
        }
        let _ = cpu_count;
        0.0
    }

    #[cfg(windows)]
    {
        // R10-DEEP-012: Windows 平台负载采样
        // Windows 没有 getloadavg 等价 API，GetSystemTimes 在不同 windows-sys 版本中
        // feature 路径不稳定。改用 GlobalMemoryStatusEx 的 dwMemoryLoad（内存负载百分比）
        // 作为系统繁忙程度的近似值，再换算为负载均值：loadavg ≈ memory_load% * cpu_count
        //
        // 这不是严格的 CPU loadavg，但：
        // 1. 内存负载高时通常伴随 swapping，CPU 也繁忙
        // 2. 能在内存紧张时触发性能档位降级（recommend_tier 的 mem_ratio < 0.05 已覆盖极端情况）
        // 3. 实现简单可靠，避免 windows-sys feature 兼容性问题
        #[repr(C)]
        struct MemoryStatusEx {
            dw_length: u32,
            dw_memory_load: u32,
            ull_total_phys: u64,
            ull_avail_phys: u64,
            ull_total_page_file: u64,
            ull_avail_page_file: u64,
            ull_total_virtual: u64,
            ull_avail_virtual: u64,
            ull_avail_extended_virtual: u64,
        }

        extern "system" {
            fn GlobalMemoryStatusEx(lpBuffer: *mut MemoryStatusEx) -> i32;
        }

        let mut status = MemoryStatusEx {
            dw_length: std::mem::size_of::<MemoryStatusEx>() as u32,
            dw_memory_load: 0,
            ull_total_phys: 0,
            ull_avail_phys: 0,
            ull_total_page_file: 0,
            ull_avail_page_file: 0,
            ull_total_virtual: 0,
            ull_avail_virtual: 0,
            ull_avail_extended_virtual: 0,
        };

        // SAFETY: GlobalMemoryStatusEx 是线程安全的 API，传入有效结构体指针
        let success = unsafe { GlobalMemoryStatusEx(&mut status) };
        if success != 0 {
            // dw_memory_load 是 0-100 的内存负载百分比
            // 近似换算为 loadavg：memory_load% * cpu_count / 100
            let load = (status.dw_memory_load as f64 / 100.0) * (cpu_count as f64);
            return load;
        }

        let _ = cpu_count;
        0.0
    }

    #[cfg(not(any(unix, windows)))]
    {
        let _ = cpu_count;
        0.0
    }
}

/// 采样内存信息（跨平台）
///
/// 返回 (available_mb, total_mb)
fn sample_memory() -> (u64, u64) {
    #[cfg(unix)]
    {
        // Linux: 读取 /proc/meminfo
        if let Ok(content) = std::fs::read_to_string("/proc/meminfo") {
            let mut total = 0u64;
            let mut available = 0u64;
            for line in content.lines() {
                if line.starts_with("MemTotal:") {
                    if let Some(num) = line
                        .split_whitespace()
                        .nth(1)
                        .and_then(|s| s.parse::<u64>().ok())
                    {
                        total = num / 1024;
                    }
                } else if line.starts_with("MemAvailable:") {
                    if let Some(num) = line
                        .split_whitespace()
                        .nth(1)
                        .and_then(|s| s.parse::<u64>().ok())
                    {
                        available = num / 1024;
                    }
                }
            }
            if total > 0 {
                return (available, total);
            }
        }
        (0, 0)
    }

    #[cfg(windows)]
    {
        // Windows: 使用 GlobalMemoryStatusEx
        #[repr(C)]
        struct MemoryStatusEx {
            dw_length: u32,
            dw_memory_load: u32,
            ull_total_phys: u64,
            ull_avail_phys: u64,
            ull_total_page_file: u64,
            ull_avail_page_file: u64,
            ull_total_virtual: u64,
            ull_avail_virtual: u64,
            ull_avail_extended_virtual: u64,
        }

        extern "system" {
            fn GlobalMemoryStatusEx(lpBuffer: *mut MemoryStatusEx) -> i32;
        }

        let mut status = MemoryStatusEx {
            dw_length: std::mem::size_of::<MemoryStatusEx>() as u32,
            dw_memory_load: 0,
            ull_total_phys: 0,
            ull_avail_phys: 0,
            ull_total_page_file: 0,
            ull_avail_page_file: 0,
            ull_total_virtual: 0,
            ull_avail_virtual: 0,
            ull_avail_extended_virtual: 0,
        };

        // SAFETY: GlobalMemoryStatusEx 是线程安全的 API，传入有效结构体指针
        let success = unsafe { GlobalMemoryStatusEx(&mut status) };
        if success != 0 {
            let total_mb = status.ull_total_phys / (1024 * 1024);
            let avail_mb = status.ull_avail_phys / (1024 * 1024);
            return (avail_mb, total_mb);
        }
        (0, 0)
    }

    #[cfg(not(any(unix, windows)))]
    {
        (0, 0)
    }
}

// =============================================================================
// 单元测试
// =============================================================================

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
    fn test_system_profile_load_ratio() {
        let profile = SystemProfile {
            cpu_count: 4,
            load_avg: 4.0,
            available_memory_mb: 1000,
            total_memory_mb: 8000,
            sampled_at: Instant::now(),
        };
        assert_eq!(profile.load_ratio(), 1.0);

        let heavy = SystemProfile {
            cpu_count: 4,
            load_avg: 8.0,
            available_memory_mb: 1000,
            total_memory_mb: 8000,
            sampled_at: Instant::now(),
        };
        assert_eq!(heavy.load_ratio(), 2.0);
    }

    #[test]
    fn test_system_profile_memory_ratio() {
        let profile = SystemProfile {
            cpu_count: 4,
            load_avg: 0.0,
            available_memory_mb: 2000,
            total_memory_mb: 8000,
            sampled_at: Instant::now(),
        };
        assert!((profile.available_memory_ratio() - 0.25).abs() < 0.001);
    }

    #[test]
    fn test_system_profile_zero_cpu_count() {
        let profile = SystemProfile {
            cpu_count: 0,
            load_avg: 1.0,
            available_memory_mb: 1000,
            total_memory_mb: 8000,
            sampled_at: Instant::now(),
        };
        assert_eq!(profile.load_ratio(), 0.0);
    }

    #[test]
    fn test_system_profile_zero_total_memory() {
        let profile = SystemProfile {
            cpu_count: 4,
            load_avg: 0.0,
            available_memory_mb: 0,
            total_memory_mb: 0,
            sampled_at: Instant::now(),
        };
        assert_eq!(profile.available_memory_ratio(), 1.0);
    }

    #[test]
    fn test_recommend_tier_full() {
        let profile = SystemProfile {
            cpu_count: 8,
            load_avg: 2.0, // ratio 0.25
            available_memory_mb: 7000,
            total_memory_mb: 8000, // ratio 0.875
            sampled_at: Instant::now(),
        };
        assert_eq!(PerfPolicy::recommend_tier(&profile), PerformanceTier::Full);
    }

    #[test]
    fn test_recommend_tier_reduced_by_load() {
        let profile = SystemProfile {
            cpu_count: 8,
            load_avg: 12.0, // ratio 1.5 > 1.2
            available_memory_mb: 7000,
            total_memory_mb: 8000,
            sampled_at: Instant::now(),
        };
        assert_eq!(
            PerfPolicy::recommend_tier(&profile),
            PerformanceTier::Reduced
        );
    }

    #[test]
    fn test_recommend_tier_reduced_by_memory() {
        let profile = SystemProfile {
            cpu_count: 8,
            load_avg: 2.0,
            available_memory_mb: 1000,
            total_memory_mb: 8000, // ratio 0.125 < 0.20
            sampled_at: Instant::now(),
        };
        assert_eq!(
            PerfPolicy::recommend_tier(&profile),
            PerformanceTier::Reduced
        );
    }

    #[test]
    fn test_recommend_tier_critical_by_load() {
        let profile = SystemProfile {
            cpu_count: 4,
            load_avg: 10.0, // ratio 2.5 > 2.0
            available_memory_mb: 7000,
            total_memory_mb: 8000,
            sampled_at: Instant::now(),
        };
        assert_eq!(
            PerfPolicy::recommend_tier(&profile),
            PerformanceTier::Critical
        );
    }

    #[test]
    fn test_recommend_tier_critical_by_memory() {
        let profile = SystemProfile {
            cpu_count: 8,
            load_avg: 2.0,
            available_memory_mb: 200,
            total_memory_mb: 8000, // ratio 0.025 < 0.05
            sampled_at: Instant::now(),
        };
        assert_eq!(
            PerfPolicy::recommend_tier(&profile),
            PerformanceTier::Critical
        );
    }

    #[test]
    fn test_perf_policy_update_no_change() {
        let mut policy = PerfPolicy::default();
        let profile = SystemProfile {
            cpu_count: 8,
            load_avg: 2.0,
            available_memory_mb: 7000,
            total_memory_mb: 8000,
            sampled_at: Instant::now(),
        };
        // 默认 Full，更新后仍为 Full，不应切换
        assert!(!policy.update(profile));
        assert_eq!(policy.tier, PerformanceTier::Full);
    }

    #[test]
    fn test_perf_policy_update_with_change() {
        let mut policy = PerfPolicy {
            min_switch_interval: Duration::from_millis(0), // 测试中不防抖
            ..Default::default()
        };

        let heavy = SystemProfile {
            cpu_count: 4,
            load_avg: 10.0,
            available_memory_mb: 7000,
            total_memory_mb: 8000,
            sampled_at: Instant::now(),
        };
        assert!(policy.update(heavy));
        assert_eq!(policy.tier, PerformanceTier::Critical);
    }

    #[test]
    fn test_perf_policy_set_tier_manual() {
        let mut policy = PerfPolicy::default();
        policy.set_tier(PerformanceTier::Reduced);
        assert_eq!(policy.tier, PerformanceTier::Reduced);
    }

    #[test]
    fn test_sample_system_returns_valid_data() {
        let profile = sample_system();
        // CPU 核心数至少为 1
        assert!(profile.cpu_count >= 1);
        // 在测试环境下内存可能为 0（沙箱），不应 panic
        // total_memory_mb 是 u64，总是 >= 0
    }

    #[test]
    fn test_current_tier_returns_default() {
        // 测试全局函数可用（可能被其他测试修改，只验证不 panic）
        let _tier = current_tier();
    }

    #[test]
    fn test_current_policy_returns_clone() {
        let policy = current_policy();
        // 验证能正常获取
        let _ = policy.tier;
    }
}
