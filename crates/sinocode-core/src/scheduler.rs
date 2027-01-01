// =============================================================================
// SinoCode Core - 定时任务调度器
// =============================================================================
// 支持两种调度模式：
// 1. Cron 表达式定时执行任务（如工作日9点自动审查）
// 2. 固定间隔循环执行任务（如每5分钟循环审查）
//
// 本模块只做到期判定与状态推进（`TaskScheduler::tick` / `next_due_at`），执行由
// 宿主负责：REPL 空闲泵（`repl/pump.rs`）与 TUI/GUI 的常驻 watcher 把到点任务
// 载荷按命令或提示词投递到会话。任务持久化在用户级 `~/.sinocode/scheduled_tasks.json`
// （`TaskScheduler::load_user` 装配），REPL/TUI/GUI 与模型 `schedule_*` 工具共享
// 同一份任务表；重启后错过的周期只补射一次（`tick` 的既有重排语义），不打满欠账。
// =============================================================================

use chrono::{DateTime, Datelike, Timelike, Utc};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// 宿主与 AgentLoop 共享的调度器句柄。
///
/// REPL 的空闲泵负责到期执行，AgentLoop 的 `schedule_*` 工具负责登记/管理；
/// 两者必须指向**同一个** TaskScheduler，否则模型登记的任务永远不会触发。
pub type SharedTaskScheduler = Arc<std::sync::Mutex<TaskScheduler>>;

/// 用户级持久化存储路径：`~/.sinocode/scheduled_tasks.json`。
///
/// 所有宿主（REPL/TUI/GUI）与模型 `schedule_*` 工具共享这一份任务表，
/// 任务跨进程、跨重启存活；home 目录不可用时返回 None（宿主退回纯内存模式）。
pub fn user_storage_path() -> Option<PathBuf> {
    dirs::home_dir().map(|home| home.join(".sinocode").join("scheduled_tasks.json"))
}

/// 触发宿主锁文件路径：`~/.sinocode/scheduled_tasks.trigger`。
///
/// TUI / GUI 是**不同进程**，共享同一份用户级任务表。若每个进程都常驻
/// `tick`，同一到期任务会在每个宿主里各触发一次（模型跑两遍、成本翻倍）。
/// 因此只有一个「触发宿主」负责推进任务：本锁文件由触发宿主持有，
/// 其余宿主只做 `refresh_from_storage` 读刷新 + 周期性重新争抢。
pub fn trigger_host_lock_path() -> Option<PathBuf> {
    dirs::home_dir().map(|home| home.join(".sinocode").join("scheduled_tasks.trigger"))
}

/// 触发宿主锁文件的判 stale 阈值（秒）。
///
/// 触发宿主每次唤醒（动态循环最多 20s 一段）都会把 mtime 刷到当前，
/// 因此「mtime 落后超过 3 分钟」才判定持有者已死（崩溃/被杀/宿主切换）。
pub const TRIGGER_HOST_STALE_SECS: u64 = 180;

/// 非持有宿主重新争抢触发锁的间隔（秒）。
///
/// 持有者崩溃后 mtime 停滞，须满 [`TRIGGER_HOST_STALE_SECS`] 才判 stale；
/// 未持有宿主每分钟试一次即可（stale 后下一段内接管），不必每段都试。
pub const TRIGGER_HOST_RETRY_SECS: u64 = 60;

/// 跨进程「触发宿主」选举锁（对标 DSH「One Host timer drives active tasks」）。
///
/// GUI（Tauri 多进程）/ TUI / REPL 是不同进程却共享同一份用户级任务表；
/// 若每个宿主都常驻 `tick`，同一到期任务会在每个宿主里各触发一次。
/// 本锁保证同一时刻只有一个宿主负责 `tick`，其余宿主只做
/// `refresh_from_storage` 读刷新 + 周期性重抢。持有者崩溃后 mtime 停滞，
/// 超过 [`TRIGGER_HOST_STALE_SECS`] 由下一位接管。
///
/// 锁文件复用 `usage_accounting` 的 lock + stale 检测模式（`create_new` 独占
/// 创建；失败读 mtime 判 stale、删掉重建），Drop 时移除——内核在正常退出
/// 时自动释放句柄，stale 只兜「崩溃/被杀」残留这一种情形。
pub struct TriggerHost {
    path: PathBuf,
    /// 独占 File 句柄（stale 接管后重建）；None = 尚未持有
    _file: Option<std::fs::File>,
    /// 上次争抢时刻（宿主循环据此节流重抢）
    last_attempt: std::time::Instant,
}

impl TriggerHost {
    /// 尝试成为触发宿主；锁不存在即独占创建，锁已存在且 mtime 新鲜则让位
    /// （返回非持有者，由 [`Self::beat_or_retry`] 节流重抢），锁 stale 则接管。
    pub fn acquire() -> Option<Self> {
        let path = trigger_host_lock_path()?;
        let _ = std::fs::create_dir_all(path.parent()?);
        match Self::try_create(&path) {
            Some(file) => Some(Self {
                path,
                _file: Some(file),
                last_attempt: std::time::Instant::now(),
            }),
            None => {
                if Self::is_stale(&path) {
                    tracing::warn!(
                        "触发宿主锁 {} 已 stale（>{TRIGGER_HOST_STALE_SECS}s），接管",
                        path.display()
                    );
                    let _ = std::fs::remove_file(&path);
                    match Self::try_create(&path) {
                        Some(file) => Some(Self {
                            path,
                            _file: Some(file),
                            last_attempt: std::time::Instant::now(),
                        }),
                        // 别的宿主在 stale 判定后抢先重建 → 本轮让位，下段重抢
                        None => Some(Self {
                            path,
                            _file: None,
                            last_attempt: std::time::Instant::now(),
                        }),
                    }
                } else {
                    Some(Self {
                        path,
                        _file: None,
                        last_attempt: std::time::Instant::now(),
                    })
                }
            }
        }
    }

    /// 是否持有触发锁（宿主 = 负责 `tick` 的进程）。
    pub fn is_owner(&self) -> bool {
        self._file.is_some()
    }

    /// 持有者刷新 mtime 心跳；非持有者按 [`TRIGGER_HOST_RETRY_SECS`] 节流重抢。
    /// 宿主循环每段唤醒调一次，返回值即本轮是否应执行 `tick`。
    ///
    /// 持有者每次心跳回读锁文件里的 owner pid：读到**别的** pid（stale 接管
    /// 方已重建）则降级为非持有者，避免「两任都以为自己在跑 `tick`」导致同一
    /// 任务在两个宿主各触发一次；读不到 pid（transient 竞态 / 空文件）则视为
    /// 自己的锁，自修复重写 pid 行，不做无谓降级。
    pub fn beat_or_retry(&mut self) -> bool {
        if self.is_owner() {
            match read_lock_owner_pid(&self.path) {
                Some(pid) if pid == std::process::id() => {
                    // 仍是自己的锁：刷新 mtime 心跳
                    Self::heartbeat(&self.path);
                    return true;
                }
                Some(_) => {
                    // 别的 pid 持锁（stale 接管方已重建）→ 降级让位
                    tracing::warn!(
                        "触发宿主锁已被其他进程接管，本宿主降级为只读刷新（{}）",
                        self.path.display()
                    );
                    self._file = None;
                    self.last_attempt = std::time::Instant::now();
                    // 降级后按下方非持有者路径（已把 last_attempt 置 now → 本轮直接让位）
                }
                None => {
                    // 读不出 pid（文件空 / 竞态）：视为自己的锁，自修复重写 pid 行
                    Self::heartbeat(&self.path);
                    return true;
                }
            }
        }

        // 非持有者：按节流间隔重抢
        if self.last_attempt.elapsed() < std::time::Duration::from_secs(TRIGGER_HOST_RETRY_SECS) {
            return false;
        }
        self.last_attempt = std::time::Instant::now();
        if let Some(file) = Self::try_create(&self.path) {
            tracing::info!("接管为触发宿主（{}）", self.path.display());
            self._file = Some(file);
            return true;
        }
        if Self::is_stale(&self.path) {
            let _ = std::fs::remove_file(&self.path);
            if let Some(file) = Self::try_create(&self.path) {
                tracing::info!("接管 stale 触发宿主锁（{}）", self.path.display());
                self._file = Some(file);
                return true;
            }
        }
        false
    }

    /// 独占创建锁文件（`create_new` + 写 owner 信息）；已存在返回 None。
    fn try_create(path: &Path) -> Option<std::fs::File> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .ok()?;
        Self::write_owner_info(&mut file);
        Some(file)
    }

    /// 持有者心跳：重写 pid + mtime，让 stale 窗口从本次起算。
    ///
    /// 不 truncate：把 pid 行留在文件里，供下一段心跳回读校验归属；文件被
    /// stale 接管方删掉（不存在）时不重建——由 [`read_lock_owner_pid`] 的 pid
    /// 校验负责降级，避免重建抢占新持有者的锁造成双触发。
    fn heartbeat(path: &Path) {
        if let Ok(mut file) = std::fs::OpenOptions::new().write(true).open(path) {
            Self::write_owner_info(&mut file);
        }
    }

    /// 把 owner 信息（pid + 获取时刻）写入锁文件，刷新 mtime。
    /// 写失败不影响持有语义（独占由 `create_new` 保证）。
    fn write_owner_info(file: &mut std::fs::File) {
        use std::io::{Seek, SeekFrom, Write};
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let _ = file.seek(SeekFrom::Start(0));
        let _ = file.set_len(0);
        let _ =
            file.write_all(format!("pid={} acquired_ms={now_ms}\n", std::process::id()).as_bytes());
    }

    fn is_stale(path: &Path) -> bool {
        std::fs::metadata(path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|elapsed| elapsed.as_secs() > TRIGGER_HOST_STALE_SECS)
    }
}

/// 非破坏性地探测「本进程是否触发宿主」：只读锁文件里的 owner pid 与当前
/// 进程 pid 比对，**不**创建 / 刷新 / 接管锁文件（`acquire` / `beat_or_retry`
/// 才会动锁）。供只读状态查询（前端面板顶栏）使用，避免面板一打开就抢占
/// 触发权改变宿主归属。锁文件不存在或 pid 不是本进程 → false。
pub fn trigger_host_is_owner() -> bool {
    let Some(path) = trigger_host_lock_path() else {
        return false;
    };
    read_lock_owner_pid(path.as_path()).is_some_and(|pid| pid == std::process::id())
}

/// 读锁文件里的 owner pid（`pid=<n>` 行）；读不出返回 None。
fn read_lock_owner_pid(path: &Path) -> Option<u32> {
    let text = std::fs::read_to_string(path).ok()?;
    text.lines()
        .find_map(|line| line.strip_prefix("pid="))
        .and_then(|pid| pid.trim().parse::<u32>().ok())
}

impl Drop for TriggerHost {
    fn drop(&mut self) {
        // 只移除仍属于本进程的锁文件：`_file` 只证明「本宿主曾持有」，
        // stale 接管方可能已删除并重建同名锁（此时归属是别人）。
        // 与 `TaskTableLock` / `usage_accounting::FileLock` 同口径：核对归属后再删，
        // 否则降级/交接窗口里的 Drop 会删掉新持有者的锁，导致双宿主双触发。
        if self._file.is_some() && read_lock_owner_pid(&self.path) == Some(std::process::id()) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// 定时任务
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScheduledTask {
    /// 任务 ID
    pub id: String,
    /// 任务名称
    pub name: String,
    /// 调度模式
    pub schedule: ScheduleMode,
    /// 要执行的命令
    pub command: String,
    /// 命令参数
    pub args: Option<String>,
    /// 是否启用
    pub enabled: bool,
    /// 上次执行时间
    pub last_run: Option<String>,
    /// 下次执行时间
    pub next_run: Option<String>,
    /// 执行次数
    pub run_count: u32,
    /// 创建时间
    pub created_at: String,
    /// 到点后是否在**新会话**里执行载荷（而不是接着当前会话跑）。
    ///
    /// 旧任务表没有这个键：`#[serde(default)]` 保证 1.0.627 之前写入的
    /// `scheduled_tasks.json` 仍能加载，语义退化为 `false`（沿用旧行为，
    /// 即「在当前会话里执行」），不会因为加字段而丢任务。
    #[serde(default)]
    pub new_session: bool,
    /// 任务来源渠道（`None` = 交互端创建；`Some("feishu"/"dingtalk"/"wecom"/"qq"/"clawbot")`
    /// = 由该渠道的入站消息创建）。
    ///
    /// 到点后宿主据此把结果回发到原渠道；交互端创建的任务留在 GUI 面板。
    /// 与 `new_session` 一样带 `#[serde(default)]`，旧任务表按 `None` 加载。
    #[serde(default)]
    pub channel: Option<String>,
    /// 最近一次投递回执（`tick` 只产生候选事件，由真正投递的宿主回写）。
    ///
    /// 旧任务表没有该键，`#[serde(default)]` 按 `None` 加载；不写回执的宿主
    /// （如第三方脚本直接改任务表）不会因此丢任务。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_delivery: Option<DeliveryReceipt>,
    /// 投递历史（有界，最新在前，上限 [`MAX_DELIVERY_HISTORY`]）。
    ///
    /// 此前 `tick` 推进 `last_run`/`run_count` 时任务状态就已前移，投递失败/会话
    /// 忙碌被跳过在任务记录上完全不可见——用户只看到「跑过 N 次」，不知道哪次
    /// 根本没投出去。回执把这类失败显式留下来。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub delivery_history: Vec<DeliveryReceipt>,
}

/// 投递历史每个任务保留的条数上限（防止任务表无限膨胀）。
pub const MAX_DELIVERY_HISTORY: usize = 20;

/// 投递结果
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryOutcome {
    /// 载荷已实际交给会话执行（或已入队等待执行）。
    Delivered,
    /// 目标会话忙碌，本次跳过（下一周期照常到期）。
    Busy,
    /// 载荷被策略静默跳过（例如 `/exit`、需要控制台交互的命令）。
    Skipped,
    /// 执行失败。
    Failed,
}

impl DeliveryOutcome {
    /// 稳定的短标签（`/tasks` 展示与日志用，不改持久化取值）。
    pub fn label(&self) -> &'static str {
        match self {
            Self::Delivered => "delivered",
            Self::Busy => "busy",
            Self::Skipped => "skipped",
            Self::Failed => "failed",
        }
    }
}

/// 单次投递回执
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryReceipt {
    /// 回执时间（RFC3339）
    pub at: String,
    /// 投递结果
    pub outcome: DeliveryOutcome,
    /// 补充说明（失败原因 / 跳过原因等；固定短文本，不拼接大段输出）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// 调度模式
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ScheduleMode {
    /// Cron 表达式
    Cron {
        /// cron 表达式（简化版：分 时 日 月 周）
        expression: String,
    },
    /// 固定间隔
    Interval {
        /// 间隔秒数
        seconds: u64,
        /// 间隔描述（如 "5m", "1h"）
        description: String,
    },
    /// 一次性延迟
    Once {
        /// 延迟秒数
        delay_seconds: u64,
    },
}

/// 调度器事件
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum SchedulerEvent {
    /// 任务触发
    ///
    /// `new_session` 为真表示「到点后应在新会话里执行载荷」。它随任务表持久化，
    /// 由宿主（REPL 泵 / TUI watcher / GUI watcher）在投递时按自己的能力落地
    /// （见各宿主的投递实现）；宿主的会话能力不因该标志而扩大。
    TaskTriggered {
        task_id: String,
        command: String,
        #[serde(default)]
        new_session: bool,
        /// 任务来源渠道（见 `ScheduledTask::channel`）；`None` = 交互端创建。
        #[serde(default)]
        channel: Option<String>,
    },
    /// 任务完成
    TaskCompleted { task_id: String, success: bool },
    /// 任务错误
    TaskError { task_id: String, error: String },
}

// =============================================================================
// 简化版 Cron 解析器
// =============================================================================

/// 简化版 Cron 解析器
/// 支持格式：分 时 日 月 周
/// 例如："0 9 * * 1-5" = 工作日9点
///        "*/5 * * * *" = 每5分钟
///
/// 星期字段采用标准 cron 语义：0/7 = 周日，1 = 周一 … 6 = 周六；与
/// `skills/scheduled-tasks/SKILL.md` 的自然语言映射及 ZCode/croner 保持一致。
pub fn parse_cron(expression: &str) -> Result<CronSchedule, String> {
    let parts: Vec<&str> = expression.split_whitespace().collect();
    if parts.len() != 5 {
        return Err(format!("Cron 表达式需要5个字段，当前有{}个", parts.len()));
    }

    // 周日的标准别名 7 归一为 0；排序去重避免 "0,7" / "7,0" 产生重复值。
    let mut day_of_week = parse_cron_field(parts[4], 0, 7)?;
    day_of_week.values = day_of_week
        .values
        .into_iter()
        .map(|v| if v == 7 { 0 } else { v })
        .collect();
    day_of_week.values.sort_unstable();
    day_of_week.values.dedup();

    Ok(CronSchedule {
        minute: parse_cron_field(parts[0], 0, 59)?,
        hour: parse_cron_field(parts[1], 0, 23)?,
        day_of_month: parse_cron_field(parts[2], 1, 31)?,
        month: parse_cron_field(parts[3], 1, 12)?,
        day_of_week,
    })
}

/// Cron 调度表
#[derive(Debug, Clone)]
pub struct CronSchedule {
    minute: CronField,
    hour: CronField,
    day_of_month: CronField,
    month: CronField,
    day_of_week: CronField,
}

/// Cron 字段
#[derive(Debug, Clone)]
struct CronField {
    values: Vec<u32>,
    /// 是否为非通配符字段（`*` 为 false，`*/N` 为 true）。
    /// 标准 cron 中「日」与「星期」同时受限时取 OR，据此判定。
    restricted: bool,
}

/// 解析单个 Cron 字段
fn parse_cron_field(field: &str, min: u32, max: u32) -> Result<CronField, String> {
    let mut values = Vec::new();
    // 校验值是否落在 [min, max] 区间内
    let check_range = |v: u32| -> Result<(), String> {
        if v < min || v > max {
            return Err(format!("值 {} 超出范围 [{}, {}]", v, min, max));
        }
        Ok(())
    };

    if field == "*" {
        for v in min..=max {
            values.push(v);
        }
    } else if field.contains('/') {
        let parts: Vec<&str> = field.split('/').collect();
        if parts.len() != 2 {
            return Err("无效的步长表达式".to_string());
        }
        let step: u32 = parts[1].parse().map_err(|_| "无效的步长".to_string())?;
        if step == 0 {
            return Err("步长不能为 0".to_string());
        }
        let start = if parts[0] == "*" {
            min
        } else {
            let s: u32 = parts[0].parse().map_err(|_| "无效的起始值".to_string())?;
            check_range(s)?;
            s
        };
        let mut v = start;
        while v <= max {
            values.push(v);
            v = match v.checked_add(step) {
                Some(n) => n,
                None => break,
            };
        }
    } else if field.contains('-') {
        let parts: Vec<&str> = field.split('-').collect();
        if parts.len() != 2 {
            return Err("无效的范围表达式".to_string());
        }
        let start: u32 = parts[0].parse().map_err(|_| "无效的范围起始".to_string())?;
        let end: u32 = parts[1].parse().map_err(|_| "无效的范围结束".to_string())?;
        check_range(start)?;
        check_range(end)?;
        if start > end {
            return Err(format!("范围起始 {} 大于结束 {}", start, end));
        }
        for v in start..=end {
            values.push(v);
        }
    } else if field.contains(',') {
        for part in field.split(',') {
            let v: u32 = part.parse().map_err(|_| "无效的值".to_string())?;
            check_range(v)?;
            values.push(v);
        }
    } else {
        let v: u32 = field.parse().map_err(|_| "无效的值".to_string())?;
        check_range(v)?;
        values.push(v);
    }

    Ok(CronField {
        values,
        restricted: field != "*",
    })
}

impl CronSchedule {
    /// 检查给定时间是否匹配
    ///
    /// **BUG-040 修复**：原实现接受 `DateTime<Utc>` 但用户配置 cron 表达式时
    /// 语义上期望本地时间（如 `"0 9 * * 1-5"` 表示工作日 9 点，指本地 9 点）。
    /// 使用 UTC 会导致东八区用户在 UTC 9 点（本地 17 点）触发。
    /// 现改为接受 `DateTime<Local>`，调用方需传入本地时间。
    ///
    /// **星期语义修复**：字段值按标准 cron 解释（0/7=周日，1=周一…6=周六），
    /// 原先误用 `num_days_from_monday()`（0=周一），导致 Skill 教模型生成的
    /// `30 9 * * 1`（「每周一」）在周二触发。日与星期同时受限时按标准 cron 取 OR。
    pub fn matches(&self, time: &DateTime<chrono::Local>) -> bool {
        let minute_ok = self.minute.values.contains(&time.minute());
        let hour_ok = self.hour.values.contains(&time.hour());
        let month_ok = self.month.values.contains(&time.month());
        let dom_ok = self.day_of_month.values.contains(&time.day());
        let dow_ok = self
            .day_of_week
            .values
            .contains(&time.weekday().num_days_from_sunday());
        let day_ok = if self.day_of_month.restricted && self.day_of_week.restricted {
            dom_ok || dow_ok
        } else {
            // 只有一边受限时另一边是 `*`（值域全覆盖），AND 与标准 cron 等价。
            dom_ok && dow_ok
        };
        minute_ok && hour_ok && month_ok && day_ok
    }

    /// 计算下次执行时间（简化实现）
    ///
    /// **BUG-040 修复**：返回 `Option`，无匹配时返回 None（原实现返回 from+7天，
    /// 调用方无法区分"7天后执行"和"7天内无匹配"）。
    pub fn next_run_after(
        &self,
        from: &DateTime<chrono::Local>,
    ) -> Option<DateTime<chrono::Local>> {
        let mut check = *from;
        // 逐分钟检查。原实现固定只搜索 7 天，这会导致低频 cron 任务（如
        // "0 0 1 * *" 每月的 1 号、"0 30 15 * *" 某一天）在本次触发后若下次
        // 触发时间落在 7 天之外，next_run 返回 None，`check_due_tasks` 因而
        // 不再判定任务到期，任务从此永久失效（状态泄漏，永不触发）。
        // R13-SCHED-1 修复：把搜索窗口扩到跨一整年（366 天），覆盖任意
        // "某月某日"类低频调度，保证低频 cron 任务仍能周期触发。
        // 扩到 4 年以覆盖 2 月 29 日这类闰日调度，避免合法表达式被误判为不可达。
        const MAX_SEARCH_MINS: u32 = 4 * 366 * 24 * 60;
        for _ in 0..MAX_SEARCH_MINS {
            check += chrono::Duration::minutes(1);
            if self.matches(&check) {
                return Some(check);
            }
        }
        None
    }

    /// 兼容旧 API：接受 UTC 时间并在内部转换为本地时间。
    /// **已废弃**：新代码应直接使用 `matches` / `next_run_after` 的本地时间版本。
    #[deprecated(note = "使用接受 DateTime<Local> 的 matches 代替")]
    pub fn matches_utc(&self, time: &DateTime<Utc>) -> bool {
        self.matches(&time.with_timezone(&chrono::Local))
    }
}

// =============================================================================
// 时间间隔解析
// =============================================================================

/// 解析时间间隔字符串
/// 支持：5s, 5m, 1h, 1d
///
/// 1~4 秒的间隔仅供测试使用：GUI/TUI/REPL 共享用户级任务表，极短 interval 一旦
/// 被误存到 `~/.sinocode/scheduled_tasks.json`，每次启动都会持续向模型发送任务
/// 载荷，用户无法在界面里及时停止。最小生产间隔设为 5 秒。
pub const MIN_INTERVAL_SECS: u64 = 5;

pub fn parse_interval(s: &str) -> Result<Duration, String> {
    let s = s.trim();
    if s.is_empty() {
        return Err("间隔不能为空".to_string());
    }

    let (num_part, unit) = if let Some(s) = s.strip_suffix('s') {
        (s, "s")
    } else if let Some(s) = s.strip_suffix('m') {
        (s, "m")
    } else if let Some(s) = s.strip_suffix('h') {
        (s, "h")
    } else if let Some(s) = s.strip_suffix('d') {
        (s, "d")
    } else {
        return Err("间隔单位必须是 s/m/h/d".to_string());
    };

    let num: u64 = num_part.parse().map_err(|_| "无效的数字".to_string())?;

    // 使用 checked_mul 防止大数乘法溢出（release 构建下回绕会导致调度时间错误）
    let secs = match unit {
        "s" => num,
        "m" => num
            .checked_mul(60)
            .ok_or_else(|| "间隔过大（溢出）".to_string())?,
        "h" => num
            .checked_mul(3600)
            .ok_or_else(|| "间隔过大（溢出）".to_string())?,
        "d" => num
            .checked_mul(86400)
            .ok_or_else(|| "间隔过大（溢出）".to_string())?,
        // P7.3f: unreachable! 改为返回错误，避免未来扩展 unit 时 panic
        _ => return Err(format!("未知的间隔单位: {}（仅支持 s/m/h/d）", unit)),
    };
    // 0 秒间隔在宿主里是永不满足的到期条件（next_run 恒等于触发时刻），
    // REPL 泵按「最早到期」武装定时器时会把空闲唤醒变成紧循环。
    // 1~4 秒虽然理论上可调度，但在 GUI 里会持续排队/执行，用户根本来不及停，
    // 因此统一拒绝并作为启动 quarantine 的下限。
    if secs < MIN_INTERVAL_SECS {
        return Err(format!("间隔至少 {MIN_INTERVAL_SECS} 秒"));
    }
    Ok(Duration::from_secs(secs))
}

/// 把从磁盘读回的任务表规范化：禁用启用中的极短 interval 任务。
///
/// 旧版本允许 `1s` 任务落盘，用户手工编辑或测试残留也可能绕过新注册校验。
/// 在 `from_path` / `refresh_from_storage` 两个入口统一 quarantine，保证
/// 已存在的坏任务在任意宿主启动时都不会再触发；持久化文件不会被此函数改写。
fn quarantine_hyperseconds(tasks: &mut [ScheduledTask]) {
    for task in tasks.iter_mut() {
        if let ScheduleMode::Interval { seconds, .. } = &task.schedule {
            if task.enabled && *seconds < MIN_INTERVAL_SECS {
                tracing::warn!(
                    task_id = %task.id,
                    seconds = *seconds,
                    "定时任务已禁用：间隔小于 {MIN_INTERVAL_SECS}s，避免启动时持续刷屏；请改为更长间隔或删除该任务"
                );
                task.enabled = false;
            }
        }
    }
}

// =============================================================================
// 用户任务表写锁（跨进程 read-modify-write 互斥）
// =============================================================================

/// 写锁 stale 判定（秒）：持锁进程崩溃后留下的锁文件超过该时长才强制接管。
const TABLE_LOCK_STALE_SECS: u64 = 30;
/// 争抢间隔与最大重试次数：最多等待约 3 秒，避免永久卡住用户命令。
const TABLE_LOCK_RETRY_MS: u64 = 50;
const TABLE_LOCK_RETRIES: u32 = 60;

/// 任务表写锁。`TriggerHost` 只串行化「谁来 tick」，并不保护 CLI/GUI/TUI/REPL
/// 对共享任务表的登记写入；没有这把锁，两个进程同时 `add` 会各自基于旧表整表
/// 覆盖，静默丢任务（或把别的宿主刚推进的 `run_count` 写回旧值）。
struct TaskTableLock {
    path: std::path::PathBuf,
    _file: Option<std::fs::File>,
    /// 本次持锁写入的随机归属标记；Drop 时只有锁文件内容仍等于它才删除。
    token: Option<String>,
}

impl TaskTableLock {
    fn acquire(storage_path: &Path) -> Option<Self> {
        let path = storage_path.with_extension("json.lock");
        let _ = std::fs::create_dir_all(path.parent()?);
        for _ in 0..TABLE_LOCK_RETRIES {
            if let Some(lock) = Self::try_create(&path) {
                return Some(lock);
            }
            // 持锁者崩溃/被杀：mtime 停滞超过阈值才删掉重建，避免误抢活跃写者。
            let stale = std::fs::metadata(&path)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|m| m.elapsed().ok())
                .is_some_and(|e| e.as_secs() > TABLE_LOCK_STALE_SECS);
            if stale {
                let _ = std::fs::remove_file(&path);
                if let Some(lock) = Self::try_create(&path) {
                    return Some(lock);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(TABLE_LOCK_RETRY_MS));
        }
        None
    }

    fn try_create(path: &Path) -> Option<Self> {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .ok()?;
        let token = uuid::Uuid::new_v4().to_string();
        if let Err(e) = file.write_all(token.as_bytes()) {
            tracing::warn!("任务表锁写入归属标记失败: {}，放弃本次持锁", e);
            let _ = std::fs::remove_file(path);
            return None;
        }
        Some(Self {
            path: path.to_path_buf(),
            _file: Some(file),
            token: Some(token),
        })
    }
}

impl Drop for TaskTableLock {
    fn drop(&mut self) {
        // 只删自己持有的锁；没拿到锁（_file=None）时不动别人的锁文件。
        // 锁文件可能已被 stale 接管换成别人的锁：归属标记不符就不删。
        let (Some(_), Some(token)) = (&self._file, &self.token) else {
            return;
        };
        let ours = std::fs::read_to_string(&self.path).is_ok_and(|cur| cur == *token);
        if ours {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

// =============================================================================
// 任务调度器
// =============================================================================

/// 任务调度器
///
/// 管理定时任务的注册、删除、启用/禁用等操作。
/// 到期推进由宿主调用 `tick`，本模块自己不含运行循环。
pub struct TaskScheduler {
    /// 已注册的任务
    tasks: Vec<ScheduledTask>,
    /// 自增计数器，用于生成唯一任务 ID（不随删除回退）
    next_task_seq: u64,
    /// 用户级持久化路径（`TaskScheduler::new` 为纯内存模式；
    /// `load_user` / `from_path` 装配后，变更与 `tick` 推进自动落盘）
    storage_path: Option<PathBuf>,
}

impl TaskScheduler {
    /// 创建新的任务调度器
    pub fn new() -> Self {
        Self {
            tasks: Vec::new(),
            next_task_seq: 0,
            storage_path: None,
        }
    }

    /// 用户级装配：从 `~/.sinocode/scheduled_tasks.json` 加载既有任务表。
    ///
    /// REPL/TUI/GUI 与模型 `schedule_*` 工具共享这一份任务：任一宿主登记的任务，
    /// 其它宿主启动时同样可见（对标 DSH 的 Host-owned tasks）。home 目录不可用
    /// 或文件损坏时退回纯内存空表（不 fail 启动），后续变更不再落盘。
    pub fn load_user() -> Self {
        let Some(path) = user_storage_path() else {
            tracing::warn!("调度器：home 目录不可用，任务表退回纯内存模式（不落盘）");
            return Self::new();
        };
        Self::from_path(&path)
    }

    /// 从指定路径装配（测试与未来多 profile 用；路径不存在 = 空表）。
    pub fn from_path(path: &Path) -> Self {
        #[derive(Deserialize)]
        struct Envelope {
            #[serde(default)]
            tasks: Vec<ScheduledTask>,
            #[serde(default)]
            next_task_seq: u64,
        }

        let (mut tasks, next_task_seq) = match std::fs::read_to_string(path) {
            Ok(text) => match serde_json::from_str::<Envelope>(&text) {
                Ok(env) => (env.tasks, env.next_task_seq),
                Err(e) => {
                    tracing::warn!("调度器：任务表 {path:?} 解析失败（{e}），退回空表并备份坏文件");
                    if let Err(be) = std::fs::rename(
                        path,
                        path.with_file_name(format!(
                            "scheduled_tasks.json.corrupt-{}",
                            chrono::Utc::now().format("%Y%m%d%H%M%S")
                        )),
                    ) {
                        tracing::warn!("调度器：坏文件备份失败: {be}");
                    }
                    (Vec::new(), 0)
                }
            },
            Err(_) => (Vec::new(), 0),
        };

        // id 形如 `cron_3` / `interval_5` / `once_9`：加载侧兜底把 seq 抬到
        // 既有任务最大序号，防止与已存在 id 冲突（文件被手工编辑过时也不撞）。
        let max_id_seq = tasks
            .iter()
            .filter_map(|t| {
                let name = t.id.rsplit('_').next().unwrap_or("");
                name.parse::<u64>().ok()
            })
            .max()
            .unwrap_or(0);
        quarantine_hyperseconds(&mut tasks);
        Self {
            tasks,
            next_task_seq: next_task_seq.max(max_id_seq),
            storage_path: Some(path.to_path_buf()),
        }
    }

    /// 当前任务表是否已装配持久化（`/scheduled` 帮助文案与诊断用）。
    pub fn has_storage(&self) -> bool {
        self.storage_path.is_some()
    }

    /// 持久化路径的字符串形式（前端状态视图展示用；纯内存模式返回 None）。
    pub fn storage_path_display(&self) -> Option<String> {
        self.storage_path.as_ref().map(|p| p.display().to_string())
    }

    /// 获取跨进程任务表写锁。纯内存模式（`new()` 装配、无持久化路径）没有
    /// 跨进程共享表，直接返回 None —— 调用方按「无锁」处理，**不能**当冲突。
    fn table_lock(&self) -> Option<TaskTableLock> {
        self.storage_path
            .as_ref()
            .and_then(|p| TaskTableLock::acquire(p))
    }

    /// 在任务表写锁内执行 read-modify-write：锁内先重读磁盘再改，保证不会
    /// 基于本进程的旧内存快照覆盖别的宿主刚登记的任务。纯内存模式（无锁可抢）
    /// 直接执行；锁被其它进程持有则返回 `on_contention`，绝不静默写半个表。
    fn with_table_lock<T>(&mut self, on_contention: T, op: impl FnOnce(&mut Self) -> T) -> T {
        let guard = self.table_lock();
        if guard.is_none() && self.storage_path.is_some() {
            tracing::warn!("任务表正被其它进程占用，本次变更未写入");
            return on_contention;
        }
        let _guard = guard;
        if self.storage_path.is_some() {
            self.refresh_from_storage();
        }
        op(self)
    }

    /// 只加写锁、不重读磁盘：宿主循环每段开头已 `refresh_from_storage()`，
    /// 且 `list_tasks_mut()` 允许会话内直接改内存字段（测试/宿主注入），
    /// 在 tick 内重读会覆盖这些尚未落盘的改动。跨进程互斥仍由锁保证；
    /// 纯内存模式按「无锁」直接执行，锁冲突则跳过本次 tick。
    fn with_table_lock_keep_state<T>(
        &mut self,
        on_contention: T,
        op: impl FnOnce(&mut Self) -> T,
    ) -> T {
        let guard = self.table_lock();
        if guard.is_none() && self.storage_path.is_some() {
            tracing::warn!("任务表正被其它进程占用，本次 tick 跳过");
            return on_contention;
        }
        let _guard = guard;
        op(self)
    }

    /// 从持久化路径重读任务表灌回内存（非触发宿主的只读刷新用）。
    ///
    /// 触发宿主独占负责 `tick`，但「看到」任务表这件事每个宿主都要做（前端
    /// 面板、`/schedule` 列表、模型 `list_scheduled_tasks` 工具都读内存表）。其它宿主
    /// 不调 `persist`（避免并发全表原子写互相覆盖），只在每段唤醒重读本文件把
    /// 别的宿主登记 / 推进的任务同步进来。文件损坏时与 `from_path` 同口径
    /// （备份坏文件 + 退回空表），不因一条脏数据卡死刷新。
    pub fn refresh_from_storage(&mut self) {
        let Some(path) = &self.storage_path else {
            return;
        };
        // 复用 `from_path` 的解析逻辑：读入新表 + seq 兜底，替换当前 tasks；
        // 保留本实例的 storage_path 不变（from_path 会重置它，这里手动回填）。
        let reloaded = Self::from_path(path);
        // from_path 的 seq 兜底只会抬到文件内既有最大序号，可能与本进程内存里
        // 已分配但尚未落盘的 seq 冲突；取两者较大值，防止新登记 id 撞旧 id。
        self.next_task_seq = self.next_task_seq.max(reloaded.next_task_seq);
        self.tasks = reloaded.tasks;
    }

    /// 把当前任务表原子写回持久化路径（变更方法与 `tick` 推进后自动调用，
    /// 宿主通常不需要手动调）。纯内存模式（无路径）直接跳过。
    pub fn persist(&self) {
        let Some(path) = &self.storage_path else {
            return;
        };
        #[derive(Serialize)]
        struct Envelope<'a> {
            version: u32,
            tasks: &'a [ScheduledTask],
            next_task_seq: u64,
        }
        let text = match serde_json::to_string_pretty(&Envelope {
            version: 1,
            tasks: &self.tasks,
            next_task_seq: self.next_task_seq,
        }) {
            Ok(text) => text,
            Err(e) => {
                tracing::warn!("调度器：任务表序列化失败（跳过本次落盘）: {e}");
                return;
            }
        };
        // 先写同目录临时文件再 rename：崩溃只会留下临时文件，不会写半个任务表
        // （rename 在 NTFS/APFS 上对同卷文件是原子操作）。
        let Some(parent) = path.parent() else {
            return;
        };
        let _ = std::fs::create_dir_all(parent);
        let mut tmp = path.clone();
        tmp.set_file_name(format!("scheduled_tasks.json.tmp-{}", std::process::id()));
        if let Err(e) = std::fs::write(&tmp, text) {
            tracing::warn!("调度器：任务表写盘失败: {e}");
            return;
        }
        if let Err(e) = std::fs::rename(&tmp, path) {
            tracing::warn!("调度器：任务表原子替换失败: {e}");
        }
    }

    /// 添加 cron 任务
    ///
    /// 旧签名保持 `new_session = false`（沿用「在当前会话执行」的历史语义），
    /// 需要到点另起会话的调用方走 [`Self::add_cron_task_ex`]。
    pub fn add_cron_task(
        &mut self,
        name: String,
        expression: &str,
        command: String,
        args: Option<String>,
    ) -> Result<String, String> {
        self.add_cron_task_ex(name, expression, command, args, false)
    }

    /// 添加 cron 任务（可指定到点是否新建会话）
    pub fn add_cron_task_ex(
        &mut self,
        name: String,
        expression: &str,
        command: String,
        args: Option<String>,
        new_session: bool,
    ) -> Result<String, String> {
        let schedule = parse_cron(expression)?;
        let now = chrono::Local::now();
        // BUG-040 修复：使用本地时间匹配 cron 表达式。无可达下次触发时刻的
        // 表达式（如 2 月 30 日）直接拒绝，避免挂一个永不触发的任务。
        let next_run = schedule
            .next_run_after(&now)
            .ok_or_else(|| format!("cron 表达式 '{expression}' 在可预见的未来没有匹配的时刻"))?;

        self.with_table_lock(
            Err("任务表正被其它进程占用，请稍后重试".to_string()),
            |s| {
                s.next_task_seq += 1;
                let id = format!("cron_{}", s.next_task_seq);
                s.tasks.push(ScheduledTask {
                    id: id.clone(),
                    name,
                    schedule: ScheduleMode::Cron {
                        expression: expression.to_string(),
                    },
                    command,
                    args,
                    enabled: true,
                    last_run: None,
                    next_run: Some(next_run.to_rfc3339()),
                    run_count: 0,
                    created_at: now.to_rfc3339(),
                    new_session,
                    channel: None,
                    last_delivery: None,
                    delivery_history: Vec::new(),
                });
                s.persist();
                Ok(id)
            },
        )
    }

    /// 添加间隔任务
    ///
    /// 旧签名保持 `new_session = false`；需要到点另起会话的调用方走
    /// [`Self::add_interval_task_ex`]。
    pub fn add_interval_task(
        &mut self,
        name: String,
        interval: &str,
        command: String,
        args: Option<String>,
    ) -> Result<String, String> {
        self.add_interval_task_ex(name, interval, command, args, false)
    }

    /// 添加间隔任务（可指定到点是否新建会话）
    pub fn add_interval_task_ex(
        &mut self,
        name: String,
        interval: &str,
        command: String,
        args: Option<String>,
        new_session: bool,
    ) -> Result<String, String> {
        let duration = parse_interval(interval)?;
        let now = Utc::now();
        let next_run =
            now + chrono::Duration::from_std(duration).unwrap_or(chrono::Duration::seconds(300));

        self.with_table_lock(
            Err("任务表正被其它进程占用，请稍后重试".to_string()),
            |s| {
                s.next_task_seq += 1;
                let id = format!("interval_{}", s.next_task_seq);
                s.tasks.push(ScheduledTask {
                    id: id.clone(),
                    name,
                    schedule: ScheduleMode::Interval {
                        seconds: duration.as_secs(),
                        description: interval.to_string(),
                    },
                    command,
                    args,
                    enabled: true,
                    last_run: None,
                    next_run: Some(next_run.to_rfc3339()),
                    run_count: 0,
                    created_at: now.to_rfc3339(),
                    new_session,
                    channel: None,
                    last_delivery: None,
                    delivery_history: Vec::new(),
                });
                s.persist();
                Ok(id)
            },
        )
    }

    /// 添加一次性延迟任务（对标 DSH `schedule_create` 的 delay 形态）。
    ///
    /// 旧签名保持 `new_session = false`；需要到点另起会话的调用方走
    /// [`Self::add_once_task_ex`]。
    pub fn add_once_task(
        &mut self,
        name: String,
        delay_seconds: u64,
        command: String,
        args: Option<String>,
    ) -> Result<String, String> {
        self.add_once_task_ex(name, delay_seconds, command, args, false)
    }

    /// 添加一次性延迟任务（可指定到点是否新建会话）
    pub fn add_once_task_ex(
        &mut self,
        name: String,
        delay_seconds: u64,
        command: String,
        args: Option<String>,
        new_session: bool,
    ) -> Result<String, String> {
        if delay_seconds == 0 {
            return Err("delay_seconds 必须大于 0".to_string());
        }
        // u64 → i64 超界时 as 会回绕成负数，令 next_run 落回过去并立即触发。
        let delay =
            i64::try_from(delay_seconds).map_err(|_| "delay_seconds 超出可表示范围".to_string())?;
        let now = Utc::now();
        let next_run = now + chrono::Duration::seconds(delay);

        self.with_table_lock(
            Err("任务表正被其它进程占用，请稍后重试".to_string()),
            |s| {
                s.next_task_seq += 1;
                let id = format!("once_{}", s.next_task_seq);
                s.tasks.push(ScheduledTask {
                    id: id.clone(),
                    name,
                    schedule: ScheduleMode::Once { delay_seconds },
                    command,
                    args,
                    enabled: true,
                    last_run: None,
                    next_run: Some(next_run.to_rfc3339()),
                    run_count: 0,
                    created_at: now.to_rfc3339(),
                    new_session,
                    channel: None,
                    last_delivery: None,
                    delivery_history: Vec::new(),
                });
                s.persist();
                Ok(id)
            },
        )
    }

    /// 列出所有任务
    pub fn list_tasks(&self) -> &[ScheduledTask] {
        &self.tasks
    }

    /// 标记任务的来源渠道（创建后调用；`None` 表示交互端创建）。
    ///
    /// 不并进 `add_*` 签名：三个创建方法已有 5 个调用面（CLI 子命令 / REPL / TUI /
    /// GUI 面板 / 模型工具），逐个加参数会放大改动面且容易漏改；来源标记只在
    /// 渠道回合创建任务时需要，用独立 setter 更稳。
    pub fn set_task_channel(&mut self, id: &str, channel: Option<String>) -> bool {
        self.with_table_lock(false, |s| {
            let Some(task) = s.tasks.iter_mut().find(|t| t.id == id) else {
                return false;
            };
            task.channel = channel;
            s.persist();
            true
        })
    }

    /// 回写一次投递回执（由真正投递载荷的宿主调用）。
    ///
    /// `tick` 只产生候选事件并推进 `last_run`/`run_count`/`next_run`，投递结果
    /// 由宿主在**真正投递之后**回写：成功、忙碌跳过、策略跳过、执行失败都留痕，
    /// 否则用户在任务表上只看到「跑过 N 次」，无法分辨哪次根本没投出去。
    ///
    /// 锁内先重读磁盘再改（`with_table_lock`），避免把别的宿主刚推进的
    /// `run_count` 用本进程旧快照覆盖；历史按 [`MAX_DELIVERY_HISTORY`] 截断，
    /// 最新的排在最前。
    pub fn record_delivery(
        &mut self,
        task_id: &str,
        outcome: DeliveryOutcome,
        detail: Option<String>,
    ) -> bool {
        self.with_table_lock(false, |s| {
            let Some(task) = s.tasks.iter_mut().find(|t| t.id == task_id) else {
                return false;
            };
            let receipt = DeliveryReceipt {
                at: Utc::now().to_rfc3339(),
                outcome,
                detail: detail.filter(|d| !d.trim().is_empty()),
            };
            task.last_delivery = Some(receipt.clone());
            task.delivery_history.insert(0, receipt);
            task.delivery_history.truncate(MAX_DELIVERY_HISTORY);
            s.persist();
            true
        })
    }

    /// 读取某任务的投递历史（最新在前）；任务不存在返回 `None`。
    pub fn delivery_history(&self, task_id: &str) -> Option<&[DeliveryReceipt]> {
        self.tasks
            .iter()
            .find(|t| t.id == task_id)
            .map(|t| t.delivery_history.as_slice())
    }

    /// 就地更新任务的可改字段；返回是否命中。
    ///
    /// 只开放 `name` / `command` / `enabled`：调度表达式一旦创建就不可变，
    /// 改表达式等价于"取消旧任务 + 新建"，避免出现同一个 id 语义漂移。
    pub fn update_task(
        &mut self,
        id: &str,
        name: Option<String>,
        command: Option<String>,
        enabled: Option<bool>,
    ) -> bool {
        self.with_table_lock(false, |s| {
            let Some(task) = s.tasks.iter_mut().find(|t| t.id == id) else {
                return false;
            };
            if let Some(name) = name {
                task.name = name;
            }
            if let Some(command) = command {
                task.command = command;
            }
            if let Some(enabled) = enabled {
                task.enabled = enabled;
            }
            s.persist();
            true
        })
    }

    /// 删除任务
    pub fn remove_task(&mut self, task_id: &str) -> bool {
        self.with_table_lock(false, |s| {
            let len_before = s.tasks.len();
            s.tasks.retain(|t| t.id != task_id);
            if s.tasks.len() != len_before {
                s.persist();
            }
            s.tasks.len() != len_before
        })
    }

    /// 启用/禁用任务
    pub fn toggle_task(&mut self, task_id: &str) -> bool {
        self.with_table_lock(false, |s| {
            let result = s.tasks.iter_mut().find(|t| t.id == task_id).map(|task| {
                task.enabled = !task.enabled;
                task.enabled
            });
            if result.is_some() {
                s.persist();
            }
            result.unwrap_or(false)
        })
    }

    /// 推进所有到期任务并返回触发事件。
    ///
    /// 这是唯一的到期判定：REPL 的空闲泵和 `SchedulerRunner` 后台循环都走这里。
    /// 两处各写一份的话，任一侧改了重排策略，另一侧就会静默漂移（补射/漏射不一致）。
    ///
    /// 触发的同时把 `next_run` 推到下一个周期，因此进程空闲很久后只会补射一次，
    /// 不会把欠下的 N 个周期一次性打满。
    pub fn tick(&mut self, now: DateTime<Utc>) -> Vec<SchedulerEvent> {
        // 加写锁推进但不重读：宿主循环每段开头已 `refresh_from_storage()`，把
        // CLI/面板刚登记的任务同步进来；tick 内再读会覆盖 `list_tasks_mut()`
        // 的会话内改动。锁只负责跨进程互斥，杜绝两个宿主同时 tick 落盘互相覆盖。
        self.with_table_lock_keep_state(Vec::new(), |s| {
            let mut events = Vec::new();
            for task in s.tasks.iter_mut() {
                if !task.enabled || !is_due(task.next_run.as_ref(), &now) {
                    continue;
                }
                events.push(SchedulerEvent::TaskTriggered {
                    task_id: task.id.clone(),
                    command: task.command.clone(),
                    new_session: task.new_session,
                    channel: task.channel.clone(),
                });
                task.last_run = Some(now.to_rfc3339());
                task.run_count += 1;
                task.next_run = Self::compute_next_run(&task.schedule, &now);
            }
            if !events.is_empty() {
                // 推进后落盘：重启后按「补射一次」语义继续（错过的周期不会打满）
                s.persist();
            }
            events
        })
    }

    /// 最早的下一个到期时刻（只看到启用的任务）。
    ///
    /// 调用方据此武装单个定时器，而不是按固定间隔空转轮询。
    pub fn next_due_at(&self) -> Option<DateTime<Utc>> {
        self.tasks
            .iter()
            .filter(|task| task.enabled)
            .filter_map(|task| parse_rfc3339(task.next_run.as_ref()))
            .min()
    }

    /// 根据调度模式计算下次执行时间
    fn compute_next_run(schedule: &ScheduleMode, now: &DateTime<Utc>) -> Option<String> {
        match schedule {
            ScheduleMode::Cron { expression } => {
                // BUG-040 修复：cron 表达式语义为本地时间，需转换
                let local_now = now.with_timezone(&chrono::Local);
                parse_cron(expression)
                    .ok()
                    .and_then(|s| s.next_run_after(&local_now).map(|t| t.to_rfc3339()))
            }
            ScheduleMode::Interval { seconds, .. } => {
                let next = *now
                    + chrono::Duration::from_std(std::time::Duration::from_secs(*seconds))
                        .unwrap_or(chrono::Duration::seconds(300));
                Some(next.to_rfc3339())
            }
            ScheduleMode::Once { .. } => {
                // 一次性任务不设置下次执行时间
                None
            }
        }
    }
}

/// 解析 `next_run` 的 RFC3339 时间戳；格式错误时按「未到期」处理。
fn parse_rfc3339(value: Option<&String>) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value?)
        .ok()
        .map(|t| t.with_timezone(&Utc))
}

fn is_due(next_run: Option<&String>, now: &DateTime<Utc>) -> bool {
    parse_rfc3339(next_run).is_some_and(|t| t <= *now)
}

impl Default for TaskScheduler {
    fn default() -> Self {
        Self::new()
    }
}

// =============================================================================
// 调度器后台运行器
// =============================================================================

/// 调度器后台运行器
///
/// 包装 `TaskScheduler` 在独立的后台 tokio 任务中运行，使其不依赖 CLI 会话
/// 保持运行。
///
/// REPL 不用它：任务载荷是一条斜杠命令，必须与会话的其它轮次串行执行，不能从
/// 后台回调里插队，所以 REPL 走 `next_due_at` + 提示符排程（见 `repl/pump.rs`）。
/// 有事件循环、且命令执行能回到同一个任务里排队宿主（TUI/GUI）才适合用它。
///
/// 独立后台任务调度器：
///   - 后台 task 使用 `tokio::time::interval` 定时 tick
///   - 每次 tick 检查到期任务并触发回调
///   - 通过 `stop()` 优雅关闭
///
/// # 用法
/// ```ignore
/// let scheduler = Arc::new(Mutex::new(TaskScheduler::new()));
/// let runner = SchedulerRunner::new(scheduler.clone());
/// let handle = runner.start(move |event| {
///     println!("调度事件: {:?}", event);
/// }).await;
/// // ... 后台运行中 ...
/// handle.stop().await; // 优雅停止
/// ```
pub struct SchedulerRunner {
    scheduler: Arc<std::sync::Mutex<TaskScheduler>>,
}

/// 调度器后台运行句柄
///
/// 通过 `stop()` 方法优雅停止后台调度循环。
pub struct SchedulerHandle {
    stop_tx: tokio::sync::oneshot::Sender<()>,
    join_handle: Option<tokio::task::JoinHandle<()>>,
}

impl SchedulerHandle {
    /// 停止后台调度循环并等待后台任务退出
    pub async fn stop(mut self) {
        // Bug L3 修复：stop 信号丢失会导致后台调度循环无法退出
        // oneshot::Sender::send 是同步方法（非 async），不需要 await
        if self.stop_tx.send(()).is_err() {
            tracing::warn!("发送 stop 信号失败（scheduler 可能已退出）");
        }
        if let Some(handle) = self.join_handle.take() {
            if let Err(e) = handle.await {
                tracing::warn!("等待 scheduler 后台任务退出失败: {}", e);
            }
        }
    }
}

/// 默认 tick 间隔（秒）
const DEFAULT_TICK_INTERVAL_SECS: u64 = 30;

/// 动态唤醒的单段最长睡眠（秒）：与 REPL 空闲泵同口径。
///
/// 单调钟在机器休眠期间不推进；若按「距到期还有多久」一次性睡过去，唤醒点
/// 会整体延后一个休眠时长。每段最多睡 20s 即重查 `next_due_at`，换来 cron 的
/// 墙钟语义（代价只是无任务时每分钟 3 次的空转检查）。
///
/// 从 60s 缩短到 20s：CLI 新建的 30s/60s 一次性任务此前若碰上宿主刚进入 60s
/// 分段睡眠，最坏要迟约 60s 才触发；20s 与 ZCode 调度器轮询周期对齐，最坏
/// 延迟降到约 20s，空转成本仍可忽略。
const DYNAMIC_WAKE_SEGMENT_SECS: u64 = 20;

impl SchedulerRunner {
    /// 创建调度器后台运行器
    pub fn new(scheduler: Arc<std::sync::Mutex<TaskScheduler>>) -> Self {
        Self { scheduler }
    }

    /// 启动后台调度循环
    ///
    /// # 参数
    /// - `callback`: 任务触发时的回调函数，接收 `SchedulerEvent`
    ///
    /// # 返回
    /// `SchedulerHandle`，可通过 `stop()` 停止
    pub async fn start<F>(&self, callback: F) -> SchedulerHandle
    where
        F: Fn(SchedulerEvent) + Send + Sync + 'static,
    {
        self.start_with_interval(callback, DEFAULT_TICK_INTERVAL_SECS)
            .await
    }

    /// 启动后台调度循环（自定义 tick 间隔）
    ///
    /// # 参数
    /// - `callback`: 任务触发时的回调函数
    /// - `tick_interval_secs`: tick 间隔（秒），最小 1 秒
    pub async fn start_with_interval<F>(
        &self,
        callback: F,
        tick_interval_secs: u64,
    ) -> SchedulerHandle
    where
        F: Fn(SchedulerEvent) + Send + Sync + 'static,
    {
        let tick_secs = tick_interval_secs.max(1);
        let scheduler = self.scheduler.clone();
        let callback = Arc::new(callback);
        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();

        let join_handle = tokio::spawn(async move {
            let mut interval = tokio::time::interval(tokio::time::Duration::from_secs(tick_secs));
            // 第一个 tick 立即触发，跳过（避免启动时立即检查）
            interval.tick().await;

            // pin stop_rx 使其可在 select! 循环中多次轮询
            tokio::pin!(stop_rx);

            loop {
                // 等待下一个 tick 或停止信号
                tokio::select! {
                    _ = interval.tick() => {}
                    _ = &mut stop_rx => {
                        tracing::info!("调度器后台循环已停止");
                        return;
                    }
                }

                // 检查到期任务
                let events = Self::check_due_tasks(&scheduler);
                for event in events {
                    callback(event);
                }
            }
        });

        SchedulerHandle {
            stop_tx,
            join_handle: Some(join_handle),
        }
    }

    /// 检查到期任务并更新状态（到期判定见 [`TaskScheduler::tick`]）
    fn check_due_tasks(scheduler: &Arc<std::sync::Mutex<TaskScheduler>>) -> Vec<SchedulerEvent> {
        let mut scheduler = scheduler.lock().unwrap_or_else(|e| e.into_inner());
        scheduler.tick(Utc::now())
    }

    /// 动态唤醒后台调度循环（TUI/GUI 常驻 watcher 用）。
    ///
    /// 与 [`Self::start`]（固定间隔轮询）不同：本循环按「最早任务到期时刻」武装
    /// 单个 `sleep`，每次醒来先重查 `next_due_at` 再决定下一次睡多久（最多
    /// [`DYNAMIC_WAKE_SEGMENT_SECS`] 一段），因此：
    /// - 无任务时只按 20s 分段空转重查（新增任务无需等满一个 tick 才被发现）；
    /// - 远期任务不会按 30s 固定轮询白跑，机器休眠后唤醒点也不会整体延后
    ///   （每段醒来都按墙钟重排，见 `wake_instant` 同语义的 `segment_wake`）；
    /// - 到点任务照常走 [`TaskScheduler::tick`]（触发即重排，错过的周期只补射一次）。
    ///
    /// 回调 `callback` 同步接收每个触发事件；宿主侧据此把载荷投递到会话
    /// （忙时排队 / 闲时执行由各宿主自己决定，本循环只负责「到点了」这件事）。
    /// 返回 [`SchedulerHandle`]，`stop()` 优雅停止。
    pub async fn start_dynamic<F>(&self, callback: F) -> SchedulerHandle
    where
        F: Fn(SchedulerEvent) + Send + Sync + 'static,
    {
        let scheduler = self.scheduler.clone();
        let callback = Arc::new(callback);
        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();

        let join_handle = tokio::spawn(async move {
            tokio::pin!(stop_rx);
            loop {
                // 计算本次应睡多久：到最近任务的到期时刻，但最多睡一个分段
                let due = scheduler
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .next_due_at();
                let wake_secs = Self::next_wake_secs(due);
                tokio::select! {
                    () = tokio::time::sleep(std::time::Duration::from_secs(wake_secs)) => {}
                    _ = &mut stop_rx => {
                        tracing::info!("调度器动态后台循环已停止");
                        return;
                    }
                }
                // 醒来后按墙钟重查到期任务（分段重查保 cron 墙钟语义）
                for event in Self::check_due_tasks(&scheduler) {
                    callback(event);
                }
            }
        });

        SchedulerHandle {
            stop_tx,
            join_handle: Some(join_handle),
        }
    }

    /// 动态唤醒后台调度循环 + 跨进程「触发宿主」选举（GUI/TUI 常驻 watcher 用）。
    ///
    /// 与 [`Self::start_dynamic`] 的差别：本循环把「谁来 `tick`（触发）」这件事
    /// 交给 [`TriggerHost`] 独占——同一时刻只有一个宿主进程负责触发到点任务，
    /// 其余宿主只做 [`TaskScheduler::refresh_from_storage`] 只读刷新（把别的宿主
    /// 登记 / 推进的任务同步进内存表，供模型 `list_scheduled_tasks` 与前端面板读），
    /// 并周期性重抢触发锁。这样 GUI（Tauri 多进程）与 TUI / REPL 共享同一份
    /// `~/.sinocode/scheduled_tasks.json` 时，同一到期任务不会被多个宿主各触发一次。
    ///
    /// 每段（≤ [`DYNAMIC_WAKE_SEGMENT_SECS`]）：
    /// 1. `host.beat_or_retry()` 判定 / 争取触发权（持有者刷 mtime 心跳、非持有者节流重抢）；
    /// 2. `refresh_from_storage()` 把文件里的最新任务表灌回内存（两个角色都做，
    ///    让 owner 也能看到别的宿主刚登记的任务，非 owner 保持内存表最新）；
    /// 3. 仅触发宿主 `tick` 并回调（非触发宿主不 `tick`，杜绝双触发）；
    /// 4. 按 `next_due_at` 计算下一段睡眠（与 `start_dynamic` 同一套 [`Self::next_wake_secs`]）。
    ///
    /// 触发宿主锁不可用（home 目录缺失 / 锁文件被外部删成不存在）时退化为「本进程
    /// 即唯一宿主」直接触发，不因选举失败而让整个调度停摆。
    pub async fn start_dynamic_hosted<F>(&self, callback: F) -> SchedulerHandle
    where
        F: Fn(SchedulerEvent) + Send + Sync + 'static,
    {
        let scheduler = self.scheduler.clone();
        let callback = Arc::new(callback);
        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();

        let join_handle = tokio::spawn(async move {
            tokio::pin!(stop_rx);
            // 触发宿主锁不可用（home 目录缺失）时退化为「自认为唯一宿主」直接触发，
            // 不因选举失败而让整个调度停摆。`host` 为 None 时下面恒按 owner 处理。
            let mut host = TriggerHost::acquire();
            if host.is_none() {
                tracing::warn!(
                    "触发宿主锁不可用，本进程退化为唯一触发宿主（多宿主时可能重复触发）"
                );
            }
            loop {
                // 1) 判定 / 争取触发权；owner 刷 mtime 心跳，非 owner 节流重抢。
                //    锁不可用（host 为 None）时本进程恒为触发宿主。
                let is_trigger_host = match host.as_mut() {
                    Some(h) => h.beat_or_retry(),
                    None => true,
                };

                // 2) 两个角色都刷新内存表（owner 也刷新，以便看到别的宿主刚登记的任务）
                // 3) 仅触发宿主 tick 并回调
                let events = {
                    let mut guard = scheduler.lock().unwrap_or_else(|e| e.into_inner());
                    guard.refresh_from_storage();
                    if is_trigger_host {
                        guard.tick(Utc::now())
                    } else {
                        Vec::new()
                    }
                };
                for event in events {
                    callback(event.clone());
                }

                // 4) 按最早到期计算下一段睡眠
                let due = scheduler
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .next_due_at();
                let wake_secs = Self::next_wake_secs(due);
                tokio::select! {
                    () = tokio::time::sleep(std::time::Duration::from_secs(wake_secs)) => {}
                    _ = &mut stop_rx => {
                        tracing::info!("调度器宿主感知后台循环已停止");
                        return;
                    }
                }
            }
        });

        SchedulerHandle {
            stop_tx,
            join_handle: Some(join_handle),
        }
    }

    /// 由「最早到期墙钟时刻」算出本段应睡多久（秒）：已到期 → 0（立即醒）；
    /// 远期 → 夹到 [`DYNAMIC_WAKE_SEGMENT_SECS`]（机器休眠后按墙钟重排，不整体后移）。
    /// `start_dynamic` 与 `start_dynamic_hosted` 共用，避免两处各写一份漂移。
    fn next_wake_secs(due: Option<DateTime<Utc>>) -> u64 {
        match due {
            Some(at) => {
                let now = Utc::now();
                let lead = at.signed_duration_since(now).num_seconds().max(0) as u64;
                lead.min(DYNAMIC_WAKE_SEGMENT_SECS)
            }
            None => DYNAMIC_WAKE_SEGMENT_SECS,
        }
    }
}

impl TaskScheduler {
    /// 获取所有任务的可变引用（宿主侧需要直接改写字段时用；常规推进走 `tick`）
    pub fn list_tasks_mut(&mut self) -> &mut Vec<ScheduledTask> {
        &mut self.tasks
    }
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn test_parse_cron_every_minute() {
        let schedule = parse_cron("* * * * *").unwrap();
        let now = chrono::Local::now();
        assert!(schedule.matches(&now));
    }

    #[test]
    fn test_parse_cron_specific_time() {
        let schedule = parse_cron("0 9 * * 1-5").unwrap();
        // 验证解析成功
        assert!(schedule.hour.values.contains(&9));
        // "1-5" 表示周一到周五，值为 [1, 2, 3, 4, 5]
        assert!(schedule.day_of_week.values.contains(&1));
        assert!(schedule.day_of_week.values.contains(&5));
    }

    #[test]
    fn test_cron_weekday_uses_standard_sunday_zero_semantics() {
        // 2026-12-14 是周一，12-15 周二，12-12 周六，12-13 周日。
        let monday = chrono::Local
            .with_ymd_and_hms(2026, 12, 14, 9, 30, 0)
            .unwrap();
        let tuesday = chrono::Local
            .with_ymd_and_hms(2026, 12, 15, 9, 30, 0)
            .unwrap();
        let saturday = chrono::Local
            .with_ymd_and_hms(2026, 12, 12, 9, 0, 0)
            .unwrap();
        let sunday = chrono::Local
            .with_ymd_and_hms(2026, 12, 13, 9, 0, 0)
            .unwrap();

        // Skill 把「每周一」映射为 `1`：必须命中周一而不是周二。
        let mon = parse_cron("30 9 * * 1").unwrap();
        assert!(mon.matches(&monday));
        assert!(
            !mon.matches(&tuesday),
            "1 必须是周一（标准 cron），不是周二"
        );

        // 周日可用 0 或标准别名 7；旧实现把 0 当周一、7 直接拒绝。
        let sun0 = parse_cron("0 9 * * 0").unwrap();
        let sun7 = parse_cron("0 9 * * 7").unwrap();
        assert!(sun0.matches(&sunday));
        assert!(sun7.matches(&sunday));

        // 「工作日 1-5」不能命中周六（注意 `0 9` 是 09:00，得用 09:00 的时刻）。
        let weekdays = parse_cron("0 9 * * 1-5").unwrap();
        let monday_noon = chrono::Local
            .with_ymd_and_hms(2026, 12, 14, 9, 0, 0)
            .unwrap();
        assert!(weekdays.matches(&monday_noon));
        assert!(!weekdays.matches(&saturday), "1-5 应覆盖周一至周五");

        // 从周四出发，`30 9 * * 1` 的下次触发应是下周一而非下周二。
        let thursday = chrono::Local
            .with_ymd_and_hms(2026, 12, 10, 18, 0, 0)
            .unwrap();
        let next = mon.next_run_after(&thursday).unwrap();
        assert_eq!(
            next.date_naive(),
            chrono::NaiveDate::from_ymd_opt(2026, 12, 14).unwrap()
        );
    }

    #[test]
    fn test_cron_dom_and_dow_both_restricted_use_or() {
        // 标准 cron：日和星期同时受限时任一满足即触发（旧实现是 AND，永不触发）。
        let schedule = parse_cron("0 9 1 * 1").unwrap();
        let monday_14th = chrono::Local
            .with_ymd_and_hms(2026, 12, 14, 9, 0, 0)
            .unwrap(); // 周一但非 1 号
        let tuesday_1st = chrono::Local
            .with_ymd_and_hms(2026, 12, 1, 9, 0, 0)
            .unwrap(); // 1 号但非周一
        assert!(schedule.matches(&monday_14th));
        assert!(schedule.matches(&tuesday_1st));
    }

    #[test]
    fn test_add_cron_rejects_unreachable_expression() {
        let mut scheduler = TaskScheduler::new();
        // 2 月 30 日不存在：不能挂一个永不触发、用户却以为已安排的任务。
        assert!(scheduler
            .add_cron_task("bad".to_string(), "0 0 30 2 *", "x".to_string(), None)
            .is_err());
    }

    #[test]
    fn test_parse_cron_invalid() {
        assert!(parse_cron("invalid").is_err());
        assert!(parse_cron("1 2 3").is_err());
    }

    #[test]
    fn test_parse_interval() {
        assert_eq!(parse_interval("5s").unwrap(), Duration::from_secs(5));
        assert_eq!(parse_interval("5m").unwrap(), Duration::from_secs(300));
        assert_eq!(parse_interval("1h").unwrap(), Duration::from_secs(3600));
        assert_eq!(parse_interval("1d").unwrap(), Duration::from_secs(86400));
    }

    #[test]
    fn test_parse_interval_invalid() {
        assert!(parse_interval("").is_err());
        assert!(parse_interval("5x").is_err());
        // 0 秒会让宿主永远处于「已到期」，空闲唤醒变成紧循环
        assert!(parse_interval("0s").is_err());
        assert!(parse_interval("0m").is_err());
        // 1~4 秒会在 GUI 启动时持续排队发送消息，用户根本来不及停止
        assert!(parse_interval("1s").is_err());
        assert!(parse_interval("4s").is_err());
        assert!(parse_interval("5s").is_ok());
    }

    #[test]
    fn test_from_path_quarantines_hyperseconds_interval_tasks() {
        let dir = std::env::temp_dir().join(format!(
            "sinocode-scheduler-quarantine-{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("scheduled_tasks.json");
        let now = chrono::Utc::now().to_rfc3339();
        let json = format!(
            r#"{{
              "version": 1,
              "tasks": [{{
                "id": "interval_1",
                "name": "测试残留",
                "schedule": {{ "type": "interval", "seconds": 1, "description": "1s" }},
                "command": "/plan",
                "args": null,
                "enabled": true,
                "last_run": null,
                "next_run": "{now}",
                "run_count": 0,
                "created_at": "{now}"
              }}],
              "next_task_seq": 1
            }}"#
        );
        std::fs::write(&path, json).expect("write scheduler file");

        let scheduler = TaskScheduler::from_path(&path);
        assert!(!scheduler.list_tasks()[0].enabled);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_scheduler_add_cron_task() {
        let mut scheduler = TaskScheduler::new();
        let id = scheduler.add_cron_task(
            "每日审查".to_string(),
            "0 9 * * *",
            "/review".to_string(),
            None,
        );
        assert!(id.is_ok());
        assert_eq!(scheduler.list_tasks().len(), 1);
    }

    #[test]
    fn test_scheduler_add_interval_task() {
        let mut scheduler = TaskScheduler::new();
        let id =
            scheduler.add_interval_task("循环审查".to_string(), "5m", "/review".to_string(), None);
        assert!(id.is_ok());
        assert_eq!(scheduler.list_tasks().len(), 1);
    }

    #[test]
    fn test_scheduler_remove_task() {
        let mut scheduler = TaskScheduler::new();
        let id = scheduler
            .add_interval_task("测试".to_string(), "1m", "/review".to_string(), None)
            .unwrap();
        assert!(scheduler.remove_task(&id));
        assert_eq!(scheduler.list_tasks().len(), 0);
    }

    #[test]
    fn test_scheduler_toggle_task() {
        let mut scheduler = TaskScheduler::new();
        let id = scheduler
            .add_interval_task("测试".to_string(), "1m", "/review".to_string(), None)
            .unwrap();
        // 初始 enabled=true，toggle 后变为 false
        assert!(!scheduler.toggle_task(&id));
    }

    #[test]
    fn test_cron_next_run() {
        let schedule = parse_cron("0 9 * * *").unwrap();
        let now = chrono::Local::now();
        let next = schedule
            .next_run_after(&now)
            .expect("应在 7 天内找到下次执行时间");
        assert!(next > now);
        assert_eq!(next.hour(), 9);
        assert_eq!(next.minute(), 0);
    }

    // ── SchedulerRunner 测试 ──

    #[test]
    fn test_check_due_tasks_finds_overdue_task() {
        let mut scheduler = TaskScheduler::new();
        scheduler
            .add_interval_task("测试".to_string(), "5m", "/review".to_string(), None)
            .unwrap();

        // 手动将 next_run 设为过去时间，使其立即到期
        {
            let tasks = scheduler.list_tasks_mut();
            let past = (Utc::now() - chrono::Duration::minutes(10)).to_rfc3339();
            tasks[0].next_run = Some(past);
        }

        let scheduler_arc = std::sync::Arc::new(std::sync::Mutex::new(scheduler));
        let events = SchedulerRunner::check_due_tasks(&scheduler_arc);

        assert_eq!(events.len(), 1);
        match &events[0] {
            SchedulerEvent::TaskTriggered {
                task_id, command, ..
            } => {
                assert!(task_id.starts_with("interval_"));
                assert_eq!(command, "/review");
            }
            _ => panic!("期望 TaskTriggered 事件"),
        }

        // 验证任务状态已更新
        let scheduler = scheduler_arc.lock().unwrap_or_else(|e| e.into_inner());
        let task = &scheduler.list_tasks()[0];
        assert_eq!(task.run_count, 1);
        assert!(task.last_run.is_some());
        // next_run 应已更新为未来时间
        let next_run = task.next_run.as_ref().unwrap();
        let next = DateTime::parse_from_rfc3339(next_run)
            .unwrap()
            .with_timezone(&Utc);
        assert!(next > Utc::now());
    }

    #[test]
    fn test_check_due_tasks_skips_disabled() {
        let mut scheduler = TaskScheduler::new();
        let id = scheduler
            .add_interval_task("测试".to_string(), "5m", "/review".to_string(), None)
            .unwrap();
        scheduler.toggle_task(&id); // 禁用

        // 设为过去时间
        {
            let tasks = scheduler.list_tasks_mut();
            let past = (Utc::now() - chrono::Duration::minutes(10)).to_rfc3339();
            tasks[0].next_run = Some(past);
        }

        let scheduler_arc = std::sync::Arc::new(std::sync::Mutex::new(scheduler));
        let events = SchedulerRunner::check_due_tasks(&scheduler_arc);
        assert!(events.is_empty());
    }

    #[test]
    fn test_check_due_tasks_skips_future_tasks() {
        let mut scheduler = TaskScheduler::new();
        scheduler
            .add_interval_task("未来任务".to_string(), "5m", "/review".to_string(), None)
            .unwrap();
        // next_run 默认是未来时间，不会触发

        let scheduler_arc = std::sync::Arc::new(std::sync::Mutex::new(scheduler));
        let events = SchedulerRunner::check_due_tasks(&scheduler_arc);
        assert!(events.is_empty());
    }

    // ── TaskScheduler::tick / next_due_at（REPL 空闲泵的驱动入口）──

    #[test]
    fn test_tick_fires_once_and_reschedules() {
        let mut scheduler = TaskScheduler::new();
        scheduler
            .add_interval_task("测试".to_string(), "5m", "/review".to_string(), None)
            .unwrap();
        scheduler.list_tasks_mut()[0].next_run =
            Some((Utc::now() - chrono::Duration::minutes(1)).to_rfc3339());

        let events = scheduler.tick(Utc::now());
        assert_eq!(events.len(), 1, "到期任务应触发一次");
        // 同一时刻再 tick 一次：next_run 已被推走，不得补射第二枪
        assert!(
            scheduler.tick(Utc::now()).is_empty(),
            "重复 tick 不应再次触发"
        );
        assert_eq!(scheduler.list_tasks()[0].run_count, 1);
    }

    #[test]
    fn test_tick_after_long_idle_does_not_catch_up_every_missed_period() {
        // 进程挂了三小时再回到提示符：只补一次，不是把欠下的 180 个周期一次性打满。
        let mut scheduler = TaskScheduler::new();
        scheduler
            .add_interval_task("循环".to_string(), "1m", "/status".to_string(), None)
            .unwrap();
        scheduler.list_tasks_mut()[0].next_run =
            Some((Utc::now() - chrono::Duration::hours(3)).to_rfc3339());

        assert_eq!(scheduler.tick(Utc::now()).len(), 1, "长空闲只补射一次");
        let next = scheduler.list_tasks()[0]
            .next_run
            .as_ref()
            .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
            .map(|t| t.with_timezone(&Utc))
            .expect("间隔任务应已排下一次");
        assert!(next > Utc::now(), "下一次应落在未来: {next}");
    }

    #[test]
    fn test_next_due_at_skips_disabled_and_unparsable() {
        let mut scheduler = TaskScheduler::new();
        let disabled = scheduler
            .add_interval_task("禁用".to_string(), "1m", "/a".to_string(), None)
            .unwrap();
        scheduler.toggle_task(&disabled);
        scheduler
            .add_interval_task("坏时间戳".to_string(), "1m", "/b".to_string(), None)
            .unwrap();
        scheduler.list_tasks_mut()[1].next_run = Some("不是 RFC3339".to_string());
        assert_eq!(
            scheduler.next_due_at(),
            None,
            "禁用与不可解析都不该参与排程"
        );

        scheduler
            .add_interval_task("正常".to_string(), "1h", "/c".to_string(), None)
            .unwrap();
        let due = scheduler.next_due_at().expect("应排到正常任务");
        let expected = DateTime::parse_from_rfc3339(
            scheduler
                .list_tasks()
                .iter()
                .find(|t| t.command == "/c")
                .and_then(|t| t.next_run.as_ref())
                .expect("正常任务应已排程"),
        )
        .unwrap()
        .with_timezone(&Utc);
        assert_eq!(due, expected, "应取启用任务里最早的到期时刻");
    }

    #[test]
    fn test_compute_next_run_cron() {
        // BUG-040 修复后 cron 表达式语义为本地时间（如 "0 9 * * *" = 本地 9 点）。
        // 测试需用本地时区验证，而非 UTC。
        let schedule = ScheduleMode::Cron {
            expression: "0 9 * * *".to_string(),
        };
        let now = Utc::now();
        let next = TaskScheduler::compute_next_run(&schedule, &now);
        assert!(next.is_some());
        let next_time = DateTime::parse_from_rfc3339(&next.unwrap())
            .unwrap()
            .with_timezone(&chrono::Local);
        assert_eq!(next_time.hour(), 9, "cron 0 9 * * * 应在本地 9 点触发");
        assert_eq!(next_time.minute(), 0);
        // 比较 local 时间确保 next 在未来
        let now_local = now.with_timezone(&chrono::Local);
        assert!(next_time > now_local);
    }

    #[test]
    fn test_compute_next_run_interval() {
        let schedule = ScheduleMode::Interval {
            seconds: 300,
            description: "5m".to_string(),
        };
        let now = Utc::now();
        let next = TaskScheduler::compute_next_run(&schedule, &now);
        assert!(next.is_some());
        let next_time = DateTime::parse_from_rfc3339(&next.unwrap())
            .unwrap()
            .with_timezone(&Utc);
        // 5 分钟后
        let diff = next_time - now;
        assert!(diff.num_seconds() >= 299 && diff.num_seconds() <= 301);
    }

    #[test]
    fn test_compute_next_run_once() {
        let schedule = ScheduleMode::Once { delay_seconds: 60 };
        let now = Utc::now();
        let next = TaskScheduler::compute_next_run(&schedule, &now);
        assert!(next.is_none()); // 一次性任务无下次执行
    }

    #[tokio::test]
    async fn test_scheduler_runner_start_and_stop() {
        let mut scheduler = TaskScheduler::new();
        scheduler
            .add_interval_task("测试".to_string(), "1m", "/test".to_string(), None)
            .unwrap();
        let scheduler_arc = std::sync::Arc::new(std::sync::Mutex::new(scheduler));

        let runner = SchedulerRunner::new(scheduler_arc.clone());
        let counter = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let counter_clone = counter.clone();

        // 启动后台循环（1 秒 tick）
        let handle = runner
            .start_with_interval(
                move |_event| {
                    counter_clone.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                },
                1,
            )
            .await;

        // 等待 2.5 秒，应该至少触发 2 次 tick（但任务未到期，所以 counter 仍为 0）
        tokio::time::sleep(tokio::time::Duration::from_millis(2500)).await;
        assert_eq!(
            counter.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "任务未到期，不应触发回调"
        );

        // 停止后台循环
        handle.stop().await;
    }

    #[tokio::test]
    async fn test_scheduler_runner_triggers_due_task() {
        let mut scheduler = TaskScheduler::new();
        scheduler
            .add_interval_task("到期任务".to_string(), "1m", "/due".to_string(), None)
            .unwrap();

        // 设为过去时间使其立即到期
        {
            let tasks = scheduler.list_tasks_mut();
            let past = (Utc::now() - chrono::Duration::minutes(10)).to_rfc3339();
            tasks[0].next_run = Some(past);
        }

        let scheduler_arc = std::sync::Arc::new(std::sync::Mutex::new(scheduler));
        let runner = SchedulerRunner::new(scheduler_arc.clone());

        let triggered = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let triggered_clone = triggered.clone();

        let handle = runner
            .start_with_interval(
                move |event| {
                    if let SchedulerEvent::TaskTriggered { command, .. } = event {
                        triggered_clone
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push(command);
                    }
                },
                1,
            )
            .await;

        // 等待足够时间让 tick 触发（1 秒 tick + 处理时间）
        tokio::time::sleep(tokio::time::Duration::from_millis(1800)).await;

        handle.stop().await;

        let triggered = triggered.lock().unwrap_or_else(|e| e.into_inner());
        assert!(!triggered.is_empty(), "应至少触发一次到期任务");
        assert_eq!(triggered[0], "/due");
    }

    // ── 用户级持久化（对标 DSH Host-owned tasks：任务跨进程、跨重启存活）──

    /// 纯内存模式（`TaskScheduler::new`）不装配持久化路径。
    #[test]
    fn test_pure_memory_scheduler_has_no_storage() {
        let mut scheduler = TaskScheduler::new();
        assert!(!scheduler.has_storage());
        let _ = scheduler.add_interval_task("内存".to_string(), "1m", "/a".to_string(), None);
        // 纯内存模式的 persist() 是 no-op（无路径），不 panic
        scheduler.persist();
    }

    /// 变更方法自动落盘、from_path 回读（round-trip：任务表 + id 序号不回归）。
    #[test]
    fn test_persist_round_trip_tasks_and_seq() {
        let dir = std::env::temp_dir().join(format!("sinocode-sched-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("scheduled_tasks.json");

        let mut scheduler = TaskScheduler::from_path(&path);
        assert!(scheduler.has_storage(), "from_path 应装配持久化路径");
        assert!(scheduler.list_tasks().is_empty());

        let id1 = scheduler
            .add_cron_task(
                "每日审查".to_string(),
                "0 9 * * *",
                "/review".to_string(),
                None,
            )
            .unwrap();
        let id2 = scheduler
            .add_interval_task("循环".to_string(), "5m", "/status".to_string(), None)
            .unwrap();

        // 重新从盘上加载：两个任务与 id 序号都应保留
        let mut reloaded = TaskScheduler::from_path(&path);
        let reloaded_ids: Vec<&str> = reloaded
            .list_tasks()
            .iter()
            .map(|t| t.id.as_str())
            .collect();
        assert!(reloaded_ids.contains(&id1.as_str()));
        assert!(reloaded_ids.contains(&id2.as_str()));

        // 序号不回归：新任务 id 不会与已落盘的撞
        let id3 = reloaded
            .add_once_task("一次性".to_string(), 60, "/once".to_string(), None)
            .unwrap();
        assert_ne!(id3, id1);
        assert_ne!(id3, id2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 坏文件：解析失败时备份坏文件并退回空表，不 fail 启动。
    #[test]
    fn test_from_path_corrupt_file_falls_back_to_empty() {
        let dir =
            std::env::temp_dir().join(format!("sinocode-sched-corrupt-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("scheduled_tasks.json");
        std::fs::write(&path, "{ 不是合法 json ").unwrap();

        let scheduler = TaskScheduler::from_path(&path);
        assert!(scheduler.has_storage());
        assert!(scheduler.list_tasks().is_empty(), "坏文件应退回空表");
        // 坏文件被备份成 .corrupt-<ts>
        let backed_up = std::fs::read_dir(&dir).unwrap().any(|e| {
            e.as_ref()
                .ok()
                .is_some_and(|e| e.file_name().to_string_lossy().contains("corrupt"))
        });
        assert!(backed_up, "坏文件应被备份而非直接删");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 不存在的文件 = 空表（首次启动），persist 才真正创建文件。
    #[test]
    fn test_from_path_missing_file_starts_empty_then_persists() {
        let dir =
            std::env::temp_dir().join(format!("sinocode-sched-missing-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("scheduled_tasks.json");
        assert!(!path.exists());

        let mut scheduler = TaskScheduler::from_path(&path);
        assert!(scheduler.list_tasks().is_empty());
        let _ = scheduler
            .add_interval_task("首任务".to_string(), "1m", "/x".to_string(), None)
            .expect("add 应成功");
        assert!(path.exists(), "首次变更应创建持久化文件");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// start_dynamic：到点任务被动态循环触发（1s 段睡眠 + 墙钟重查）。
    #[tokio::test]
    async fn test_start_dynamic_triggers_due_task() {
        let mut scheduler = TaskScheduler::new();
        scheduler
            .add_interval_task("动态到期".to_string(), "1m", "/dyn".to_string(), None)
            .unwrap();
        {
            let tasks = scheduler.list_tasks_mut();
            tasks[0].next_run = Some((Utc::now() - chrono::Duration::seconds(5)).to_rfc3339());
        }
        let scheduler_arc = std::sync::Arc::new(std::sync::Mutex::new(scheduler));
        let runner = SchedulerRunner::new(scheduler_arc.clone());

        let triggered = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let triggered_clone = triggered.clone();
        let handle = runner
            .start_dynamic(move |event| {
                if let SchedulerEvent::TaskTriggered { command, .. } = event {
                    triggered_clone
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(command);
                }
            })
            .await;
        // 已到期 → 第一个分段（最多 60s）醒来即触发，测试只需等一个短周期
        tokio::time::sleep(tokio::time::Duration::from_millis(700)).await;
        handle.stop().await;

        let triggered = triggered.lock().unwrap_or_else(|e| e.into_inner());
        assert!(
            triggered.iter().any(|c| c == "/dyn"),
            "动态循环应触发已到期任务: {triggered:?}"
        );
    }

    /// 新字段 `new_session` / `channel` 必须活过「落盘 → 重读 → 触发事件」全链路。
    ///
    /// 这是第 4 项修复的地基：宿主只认 `TaskTriggered` 里的这两个值，任何一环
    /// （序列化丢键、tick 不拷贝、refresh 丢状态）断掉，到点新建会话/回渠道都会
    /// 静默退化成旧行为，而任务表看起来「一切正常」。
    #[test]
    fn test_task_flags_survive_persist_and_tick() {
        let dir = std::env::temp_dir().join(format!(
            "sinocode-sched-flags-{}-{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("scheduled_tasks.json");

        {
            let mut scheduler = TaskScheduler::from_path(&path);
            let id = scheduler
                .add_once_task_ex(
                    "新建会话任务".to_string(),
                    1,
                    "开发网页模板".to_string(),
                    None,
                    true,
                )
                .unwrap();
            assert!(scheduler.set_task_channel(&id, Some("feishu".to_string())));

            let mut scheduler = TaskScheduler::from_path(&path);
            let past = (Utc::now() - chrono::Duration::seconds(30)).to_rfc3339();
            scheduler.list_tasks_mut()[0].next_run = Some(past);
            let events = scheduler.tick(Utc::now());
            match events.first() {
                Some(SchedulerEvent::TaskTriggered {
                    new_session,
                    channel,
                    ..
                }) => {
                    assert!(*new_session, "new_session 必须随触发事件传出");
                    assert_eq!(
                        channel.as_deref(),
                        Some("feishu"),
                        "channel 必须随触发事件传出"
                    );
                }
                other => panic!("期望 TaskTriggered，实际: {other:?}"),
            }
        }

        // 旧任务表（无这两个键）仍须能加载，语义退化为历史默认值。
        std::fs::write(
            &path,
            r#"{"version":1,"tasks":[{"id":"cron_1","name":"旧任务","schedule":{"type":"cron","expression":"0 9 * * *"},"command":"/review","args":null,"enabled":true,"last_run":null,"next_run":null,"run_count":0,"created_at":"2026-01-01T00:00:00+00:00"}],"next_task_seq":1}"#,
        )
        .unwrap();
        let legacy = TaskScheduler::from_path(&path);
        assert_eq!(legacy.list_tasks().len(), 1, "旧任务不得因加字段被丢弃");
        assert!(!legacy.list_tasks()[0].new_session);
        assert!(legacy.list_tasks()[0].channel.is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 两个进程（线程模拟）基于同一份任务表登记：写锁 + 锁内重读必须保住两条任务。
    #[test]
    fn test_concurrent_adds_do_not_lose_tasks() {
        let dir = std::env::temp_dir().join(format!("sinocode-sched-lock-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("scheduled_tasks.json");
        let _ = std::fs::remove_file(&path);

        let mut a = TaskScheduler::from_path(&path);
        let mut b = TaskScheduler::from_path(&path);
        let t1 = std::thread::spawn(move || {
            a.add_interval_task("A".to_string(), "5m", "a".to_string(), None)
        });
        let t2 = std::thread::spawn(move || {
            b.add_interval_task("B".to_string(), "5m", "b".to_string(), None)
        });
        let id1 = t1.join().unwrap().unwrap();
        let id2 = t2.join().unwrap().unwrap();
        assert_ne!(id1, id2, "锁内重读应抬 seq，不能生成重复 id");

        let reloaded = TaskScheduler::from_path(&path);
        let names: Vec<&str> = reloaded
            .list_tasks()
            .iter()
            .map(|t| t.name.as_str())
            .collect();
        assert!(names.contains(&"A") && names.contains(&"B"), "{names:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_next_wake_secs_caps_at_dynamic_segment() {
        let far = Utc::now() + chrono::Duration::seconds(3600);
        assert_eq!(
            SchedulerRunner::next_wake_secs(Some(far)),
            DYNAMIC_WAKE_SEGMENT_SECS
        );
        assert_eq!(
            SchedulerRunner::next_wake_secs(None),
            DYNAMIC_WAKE_SEGMENT_SECS
        );
    }

    /// 投递回执必须落盘且跨实例可见：宿主在投递后回写，`/tasks`、`schedule list`
    /// 由任意进程读取同一份任务表都能看到「上次到底投没投出去」。
    #[test]
    fn test_record_delivery_persists_and_is_bounded() {
        let dir =
            std::env::temp_dir().join(format!("sinocode-sched-delivery-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("scheduled_tasks.json");
        let _ = std::fs::remove_file(&path);

        let mut sched = TaskScheduler::from_path(&path);
        let id = sched
            .add_interval_task("回执".to_string(), "5m", "/status".to_string(), None)
            .unwrap();
        assert!(sched.record_delivery(&id, DeliveryOutcome::Delivered, None));

        // 另一个实例（模拟别的宿主/进程）能读到同一条回执
        let reloaded = TaskScheduler::from_path(&path);
        let history = reloaded.delivery_history(&id).expect("任务应存在");
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].outcome, DeliveryOutcome::Delivered);
        assert!(history[0].detail.is_none(), "空白 detail 应被过滤成 None");

        // 超过上限后只保留最新 MAX_DELIVERY_HISTORY 条，且最新在前
        for i in 0..(MAX_DELIVERY_HISTORY + 5) {
            assert!(sched.record_delivery(&id, DeliveryOutcome::Busy, Some(format!("第 {i} 次")),));
        }
        let task = sched.list_tasks().iter().find(|t| t.id == id).unwrap();
        assert_eq!(task.delivery_history.len(), MAX_DELIVERY_HISTORY);
        assert_eq!(
            task.last_delivery.as_ref().unwrap().detail.as_deref(),
            Some(format!("第 {} 次", MAX_DELIVERY_HISTORY + 4).as_str())
        );

        // 未命中任务 id 不 panic、不写盘
        assert!(!sched.record_delivery("missing", DeliveryOutcome::Failed, None));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 旧任务表（没有 `last_delivery` / `delivery_history` 键）必须能原样加载，
    /// 反向也不能因为新字段让旧版本宿主读不动完整表（未知键被忽略）。
    #[test]
    fn test_legacy_task_table_without_delivery_fields_loads() {
        let dir =
            std::env::temp_dir().join(format!("sinocode-sched-legacy-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("scheduled_tasks.json");
        let legacy = serde_json::json!({
            "next_task_seq": 1,
            "tasks": [{
                "id": "once_1",
                "name": "旧任务",
                "schedule": { "type": "once", "delay_seconds": 60 },
                "command": "/status",
                "args": null,
                "enabled": true,
                "last_run": null,
                "next_run": null,
                "run_count": 0,
                "created_at": "2026-01-01T00:00:00+00:00",
                "new_session": false,
                "channel": null
            }]
        });
        std::fs::write(&path, legacy.to_string()).unwrap();

        let sched = TaskScheduler::from_path(&path);
        let task = sched.list_tasks().first().expect("旧任务应被加载");
        assert!(task.last_delivery.is_none());
        assert!(task.delivery_history.is_empty());
        assert_eq!(task.command, "/status");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 无回执时不写出新键：旧版本宿主读到的是原有字节形状（前向兼容）。
    #[test]
    fn test_task_without_receipt_serializes_without_new_keys() {
        let dir = std::env::temp_dir().join(format!(
            "sinocode-sched-delivery-json-{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("scheduled_tasks.json");
        let _ = std::fs::remove_file(&path);

        let mut sched = TaskScheduler::from_path(&path);
        sched
            .add_interval_task("无回执".to_string(), "5m", "/status".to_string(), None)
            .unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(
            !raw.contains("last_delivery") && !raw.contains("delivery_history"),
            "未触发过的任务不应写出回执字段: {raw}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
