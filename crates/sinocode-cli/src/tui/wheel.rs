// =============================================================================
// SinoCode TUI - 滚轮速度加速（借鉴 Pi `packages/tui/src/wheel-scroll.ts`）
// =============================================================================
// Pi 的 `WheelScrollAccelerator` 判定原样移植：
// - macOS 本地终端的滚轮增量已被 OS 加速（逐行上报），不再二次加速；
//   其余平台（含 SSH）每「格」一个事件，`auto` 模式按事件间隔推算速度：
//   孤立一格滚 1 行，快速滚动每格最多 [`MAX_AUTO_LINES`] 行。
// - [`BURST_GAP_MS`] 内的连续事件属于同一物理格（高分辨率滚轮逐行上报），
//   每次只滚 1 行不加速；[`GESTURE_GAP_MS`] 的停顿结束一次滚动手势，
//   下一个事件重新从 1 行起。
// - 小数进位（`carry`）：平均值算出的非整行数留到下一格，长滚动总行数
//   不因取整漂移。

/// 同一物理格内的事件间隔上限（毫秒）
const BURST_GAP_MS: u64 = 5;
/// 超过这个停顿视为新手势
const GESTURE_GAP_MS: u64 = 200;
/// 「1 行/事件」的参考间隔：事件越密行数按比例放大
const REFERENCE_GAP_MS: f64 = 100.0;
/// 自动模式单事件行数上限
const MAX_AUTO_LINES: f64 = 6.0;

/// 滚轮事件 → 滚动行数
pub(super) struct WheelAccel {
    last_time_ms: Option<u64>,
    last_direction: i8,
    average_gap: Option<f64>,
    carry: f64,
    accelerate: bool,
}

impl Default for WheelAccel {
    fn default() -> Self {
        Self::new(terminal_accelerates_wheel())
    }
}

impl WheelAccel {
    /// `accelerate = false` 时每个事件固定 1 行（macOS 本地终端口径）
    pub fn new(accelerate: bool) -> Self {
        Self {
            last_time_ms: None,
            last_direction: 0,
            average_gap: None,
            carry: 0.0,
            accelerate,
        }
    }

    /// 方向 `dir`（-1 上滚 / 1 下滚）在时刻 `now_ms` 到达时应滚动的行数
    pub fn next(&mut self, dir: i8, now_ms: u64) -> usize {
        if !self.accelerate {
            return 1;
        }
        let gap = self
            .last_time_ms
            .map(|t| now_ms.saturating_sub(t))
            .unwrap_or(u64::MAX);
        let same_gesture = dir == self.last_direction && gap <= GESTURE_GAP_MS;
        self.last_time_ms = Some(now_ms);
        self.last_direction = dir;
        if !same_gesture {
            self.average_gap = None;
            self.carry = 0.0;
            return 1;
        }
        if gap < BURST_GAP_MS {
            return 1;
        }
        let gap = gap as f64;
        let average = match self.average_gap.take() {
            None => gap,
            Some(avg) => (avg + gap) / 2.0,
        };
        self.average_gap = Some(average);
        let lines = (REFERENCE_GAP_MS / average).clamp(1.0, MAX_AUTO_LINES) + self.carry;
        let whole = lines.floor();
        self.carry = lines - whole;
        whole as usize
    }
}

/// macOS 本地（非 SSH）终端滚轮已被 OS 加速
fn terminal_accelerates_wheel() -> bool {
    cfg!(target_os = "macos")
        && std::env::var_os("SSH_CONNECTION").is_none()
        && std::env::var_os("SSH_CLIENT").is_none()
        && std::env::var_os("SSH_TTY").is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isolated_notches_move_one_line() {
        let mut w = WheelAccel::new(true);
        assert_eq!(w.next(-1, 1_000), 1);
        assert_eq!(w.next(-1, 1_500), 1, "500ms 停顿后的孤立事件仍是 1 行");
    }

    #[test]
    fn fast_spin_accelerates_up_to_six_lines() {
        let mut w = WheelAccel::new(true);
        assert_eq!(w.next(1, 0), 1);
        // 20ms 间隔的连续事件：100/20 = 5 行/事件
        let mut lines = Vec::new();
        for i in 1..=4 {
            lines.push(w.next(1, i * 20));
        }
        assert!(
            lines.iter().all(|&l| (5..=6).contains(&l)),
            "快滚应加速到 5~6 行: {lines:?}"
        );
    }

    #[test]
    fn burst_events_within_one_notch_do_not_accelerate() {
        let mut w = WheelAccel::new(true);
        w.next(1, 0);
        assert_eq!(w.next(1, 3), 1, "3ms 内的事件属同一物理格，固定 1 行");
    }

    #[test]
    fn direction_change_or_long_pause_resets_the_gesture() {
        let mut w = WheelAccel::new(true);
        w.next(1, 0);
        w.next(1, 20);
        assert_eq!(w.next(-1, 40), 1, "反向 = 新手势");
        w.next(-1, 60);
        assert_eq!(w.next(-1, 500), 1, "停顿 440ms = 新手势");
    }

    #[test]
    fn non_accelerating_mode_is_always_one_line() {
        let mut w = WheelAccel::new(false);
        for i in 0..10 {
            assert_eq!(w.next(1, i * 10), 1);
        }
    }

    #[test]
    fn carry_keeps_long_scrolls_from_rounding_drift() {
        let mut w = WheelAccel::new(true);
        w.next(1, 0);
        let mut total = 1usize;
        for i in 1..=10 {
            total += w.next(1, i * 50);
        }
        // 50ms 间隔 → 2 行/事件；11 个事件 = 22 行（含首个 1 行 + 10×2 尾差≤1）
        assert!(
            (21..=22).contains(&total),
            "长滚动总行数不该被取整漂移: {total}"
        );
    }
}
