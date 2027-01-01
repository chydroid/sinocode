// =============================================================================
// SinoCode Core - 用量核算 (Usage Accounting)
// =============================================================================

// - 权威数据源：按日追加的用量 JSONL 日志（~/.sinocode/usage/YYYY-MM-DD.jsonl）
// - 聚合投影：SQLite 数据库（rusqlite bundled）作为可丢弃的聚合投影，
//   查询时从权威 JSONL 重建，保证投影永远与 JSONL 一致，无双重计数
// - 跨进程互斥：复用 provider_activity 的 lock 文件 + stale 检测机制，
//   确保 CLI 与 GUI 并发追加时（load→append→write）不丢失记录
// - 多维度统计：按日 / 月 / 总计的 token（prompt/completion/cache）与成本
//
// 解决的问题：
//   sinocode 现有 `provider_activity` 只记录 USD 消费，无细粒度 token 用量，
//   且不支持按日回溯的权威事件序列。本模块提供可审计的每日用量账本，
//   既能回答"今天/本月/一共用了多少 token 与成本"，也可离线回放分析。
// =============================================================================

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Instant, SystemTime};
use tracing::warn;

// 用量核算自测的写入闸门（仅 core 自己的单测构建存在）。
//
// 只靠 `SINOCODE_HOME` 判空不够：另一个测试把环境变量指向自己的 tempdir 时，
// 并发的 AgentLoop 测试（mock usage）也会顺着这个路径写进去，污染「空账本」断言。
// 因此只有显式进入隔离测试的线程才允许落盘。
#[cfg(test)]
thread_local! {
    #[allow(clippy::missing_const_for_thread_local)]
    static USAGE_TEST_ISOLATED: std::cell::Cell<bool> = std::cell::Cell::new(false);
}

/// 用量模式版本号（schema 变更时递增）
pub const USAGE_SCHEMA_VERSION: i32 = 1;

/// 跨进程文件锁的有效期（秒），超过视为 stale（进程崩溃遗留）可强制覆盖
const LOCK_STALE_SECS: u64 = 30;

/// 合成/回放 provider 的哨兵模型名。这些用量并非真实网关调用，不得计入账本。
const SYNTHETIC_MODELS: &[&str] = &["scripted-model", "mock-model", "fake-model"];

/// 模型名是否为合成 provider 的哨兵值（纯函数，供记账入口与自测共用）。
pub fn is_synthetic_model(model: &str) -> bool {
    SYNTHETIC_MODELS.contains(&model)
}

// =============================================================================
// 数据模型
// =============================================================================

/// 单次模型推理的权威用量记录（JSONL 一行）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DailyUsageRecord {
    /// 观测时间戳（Unix 毫秒）
    pub ts: i64,
    /// 来源（通常为 session_id，如 "__cli__"/"__gui__"）
    pub source: String,
    /// 模型名（如 "deepseek-chat"）
    pub model: String,
    /// Provider 类型（如 "deepseek"）
    pub provider: String,
    /// 输入 token
    pub prompt: u32,
    /// 输出 token
    pub completion: u32,
    /// 缓存命中输入 token
    pub cache_hit: u32,
    /// 缓存未命中输入 token
    pub cache_miss: u32,
    /// 本次请求的 token 总量（口径：prompt+completion）
    #[serde(default)]
    pub total: u32,
    /// 本次记录覆盖的请求次数（通常为 1）
    #[serde(default)]
    pub requests: u32,
    /// 是否为一次 turn 的结束（1/0）
    #[serde(default)]
    pub turn: bool,
    /// 本次请求成本（USD）
    #[serde(default)]
    pub cost_usd: f64,
    /// provider 是否明确上报了缓存字段（`None` = 旧记录 / 未知）。
    ///
    /// `Some(false)` 的行不能算进"命中率 0%"：那是观测盲区（网关不返回缓存字段），
    /// 而不是缓存真的失效。聚合脚本必须据此过滤，否则会把盲区误判成缺陷。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_reported: Option<bool>,
}

impl DailyUsageRecord {
    /// 由调用方显式构造（HTTP 侧已计算 total）
    #[allow(clippy::too_many_arguments)] // 与结构体字段一一对应，拆结构体会让调用点更啰嗦
    pub fn new(
        source: &str,
        model: &str,
        provider: &str,
        prompt: u32,
        completion: u32,
        cache_hit: u32,
        cache_miss: u32,
        cost_usd: f64,
        cache_reported: bool,
    ) -> Self {
        // 记账归一：当 provider 未上报 cache_miss（恒为 0）但输入超过缓存命中时，
        // 派生 cache_miss = prompt - cache_hit，使 hit + miss == prompt 自洽（缓存读 +
        // 未命中输入 = 全部输入），避免仪表盘命中率分母失真。仅当调用方显式上报了
        // miss 时（>0）才信任上报值。
        let miss = if cache_miss > 0 {
            cache_miss
        } else {
            prompt.saturating_sub(cache_hit)
        };
        Self {
            ts: now_unix_ms(),
            source: source.to_string(),
            model: model.to_string(),
            provider: provider.to_string(),
            prompt,
            completion,
            cache_hit,
            cache_miss: miss,
            total: prompt.saturating_add(completion),
            requests: 1,
            turn: false,
            cost_usd,
            cache_reported: Some(cache_reported),
        }
    }
}

/// 追加回执：记录追加的位置与内容哈希，供投影去重与一致性校验
#[derive(Debug, Clone)]
pub struct AppendReceipt {
    pub path: PathBuf,
    pub day: String,
    pub offset: i64,
    pub length: usize,
    pub line_hash: String,
}

/// 按日聚合的用量（与 Reasonix `Rollup` 对应）
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Rollup {
    pub day: String,
    pub source: String,
    pub model: String,
    pub provider: String,
    pub prompt: u64,
    pub completion: u64,
    pub cache_hit: u64,
    pub cache_miss: u64,
    pub total: u64,
    pub requests: u64,
    pub turns: u64,
    pub cost_usd: f64,
}

/// 总计快照（今日 / 本月 / 全部）
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Totals {
    pub today_input: u64,
    pub today_output: u64,
    pub today_cost: f64,
    pub month_date: String,
    pub month_input: u64,
    pub month_output: u64,
    pub month_cost: f64,
    pub all_input: u64,
    pub all_output: u64,
    pub all_cost: f64,
}

// =============================================================================
// 路径与基础工具
// =============================================================================

/// 基础目录：SINOCODE_HOME 覆盖优先，否则 ~/.sinocode
fn base_dir() -> PathBuf {
    if let Ok(home) = std::env::var("SINOCODE_HOME") {
        if !home.is_empty() {
            return PathBuf::from(home);
        }
    }
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    home.join(".sinocode")
}

/// 权威用量 JSONL 目录：<base>/usage
fn usage_dir() -> PathBuf {
    base_dir().join("usage")
}

/// 聚合投影 SQLite 路径：<base>/usage-catalog/v1.sqlite
fn projection_path() -> PathBuf {
    base_dir().join("usage-catalog").join("v1.sqlite")
}

fn today_string() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

fn month_string() -> String {
    chrono::Local::now().format("%Y-%m").to_string()
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

// =============================================================================
// 跨进程文件锁（复用 provider_activity 的 lock + stale 检测模式）
// =============================================================================

struct FileLock {
    path: PathBuf,
    _file: std::fs::File,
    /// 本次持锁写入的归属标记；Drop 时只有锁文件内容仍等于它才删除。
    token: String,
}

impl FileLock {
    /// 新建锁文件并写入归属标记；已存在则返回 None。
    fn try_create(lock_path: PathBuf) -> Option<Self> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock_path)
            .ok()?;
        let token = format!("{}:{}", std::process::id(), now_unix_ms());
        if let Err(e) = file.write_all(token.as_bytes()) {
            warn!("UsageAccounting 写入锁文件 PID 失败（放弃本次持锁）: {}", e);
            let _ = std::fs::remove_file(&lock_path);
            return None;
        }
        Some(FileLock {
            path: lock_path,
            _file: file,
            token,
        })
    }

    /// 带等锁的重试版本：追加路径持锁时间很短（读长度+追加+upsert），
    /// 重建逐日重建时必须等它释放，否则会跳过该日导致投影缺数据。
    fn acquire_wait(lock_path: PathBuf, timeout: std::time::Duration) -> Option<Self> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(lock) = Self::acquire(lock_path.clone()) {
                return Some(lock);
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    fn acquire(lock_path: PathBuf) -> Option<Self> {
        if let Some(lock) = Self::try_create(lock_path.clone()) {
            return Some(lock);
        }
        if let Ok(metadata) = std::fs::metadata(&lock_path) {
            if let Ok(modified) = metadata.modified() {
                if let Ok(elapsed) = modified.elapsed() {
                    if elapsed.as_secs() > LOCK_STALE_SECS {
                        warn!(
                            "UsageAccounting 锁文件已 stale（>{}s），强制覆盖",
                            LOCK_STALE_SECS
                        );
                        if let Err(e) = std::fs::remove_file(&lock_path) {
                            warn!(
                                "UsageAccounting 删除 stale 锁文件失败 {:?}: {}",
                                lock_path, e
                            );
                            return None;
                        }
                        return Self::try_create(lock_path);
                    }
                }
            }
        }
        None
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        // 锁文件可能已被 stale 接管换成别人的锁：归属标记不符就不删。
        let ours = std::fs::read_to_string(&self.path).is_ok_and(|cur| cur == self.token);
        if ours {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

// =============================================================================
// 权威追加：写入每日 JSONL
// =============================================================================

// ── Rollup 内存缓存（TTL 30s） ──
static ROLLUP_CACHE: OnceLock<Mutex<(Vec<Rollup>, Instant)>> = OnceLock::new();
fn rollup_cache() -> &'static Mutex<(Vec<Rollup>, Instant)> {
    // 初始时间戳刻意落在「过去」使缓存首次即失效；Windows 上 Instant 自开机计时，
    // 开机不足 1 小时时直接减 3600s 会下溢 panic，用 checked_sub 兜底（此时 vec 为空，
    // query_all 本就会以 is_empty 判定为未命中，时间戳取 now 无副作用）。
    ROLLUP_CACHE.get_or_init(|| {
        Mutex::new((
            Vec::new(),
            Instant::now()
                .checked_sub(std::time::Duration::from_secs(3600))
                .unwrap_or_else(Instant::now),
        ))
    })
}
/// 写入新用量记录后失效查询缓存：投影 SELECT 本身很快（毫秒级），
/// 使仪表盘读取的统计始终最新，无需等待 TTL。
fn invalidate_rollup_cache() {
    if let Ok(mut g) = rollup_cache().lock() {
        g.0 = Vec::new();
        // 同理用 checked_sub，开机不足 60s 时避免下溢 panic（空 vec 已保证缓存不命中）
        g.1 = Instant::now()
            .checked_sub(std::time::Duration::from_secs(60))
            .unwrap_or_else(Instant::now);
    }
}
const ROLLUP_TTL_SECS: u64 = 30;

/// 追加一条权威用量记录（缓存字段上报状态未知，按「已上报」记账）。
///
/// 仅用于「本来就不涉及缓存字段」的调用方；真实推理路径必须用
/// [`record_usage_with_cache_report`] 传入 provider 的上报状态，否则命中率统计
/// 会把「网关不返回缓存字段」的请求算成「缓存全失效」。
/// 失败时返回 None（不阻塞调用方热循环）。
#[allow(clippy::too_many_arguments)] // 与 DailyUsageRecord 字段一一对应，拆结构体会让调用点更啰嗦
pub fn record_usage(
    source: &str,
    model: &str,
    provider: &str,
    prompt: u32,
    completion: u32,
    cache_hit: u32,
    cache_miss: u32,
    cost_usd: f64,
) -> Option<AppendReceipt> {
    record_usage_with_cache_report(
        source, model, provider, prompt, completion, cache_hit, cache_miss, cost_usd, true,
    )
}

/// 追加一条权威用量记录，并带上「provider 是否上报了缓存字段」。
///
/// 该标志写入 JSONL 的 `cache_reported`，供聚合脚本把「观测盲区」从命中率分母里
/// 剔除；退回 [`record_usage`] 会让所有请求都当成已上报。
#[allow(clippy::too_many_arguments)]
pub fn record_usage_with_cache_report(
    source: &str,
    model: &str,
    provider: &str,
    prompt: u32,
    completion: u32,
    cache_hit: u32,
    cache_miss: u32,
    cost_usd: f64,
    cache_reported: bool,
) -> Option<AppendReceipt> {
    let rec = DailyUsageRecord::new(
        source,
        model,
        provider,
        prompt,
        completion,
        cache_hit,
        cache_miss,
        cost_usd,
        cache_reported,
    );
    append_record(&rec)
}

/// 追加一条任意约束的用量记录（含 turn 标记），供路径复用
fn append_record(rec: &DailyUsageRecord) -> Option<AppendReceipt> {
    // v1.0.392：测试隔离。cargo test 下只有显式把 SINOCODE_HOME 指向 tempdir 的
    // 用量核算自测才允许落盘；其他 crate/模块里跑 agent 流程产生的 mock usage
    // （prompt=10/completion=20 等）此前会写进真实 ~/.sinocode/usage 账本，
    // 污染仪表盘的今日/本月统计（实测当日 40 条记录中 28 条是测试 mock）。
    // 生产构建不受 cfg(test) 影响。
    #[cfg(test)]
    if std::env::var("SINOCODE_HOME").is_err() {
        return None;
    }
    // 并发的其它 core 单测（尤其重放/AgentLoop）也会顺手 record_usage；
    // 它们没有进入本模块的隔离区，一律不落盘，避免写进别人的 tempdir。
    #[cfg(test)]
    if !USAGE_TEST_ISOLATED.with(|flag| flag.get()) {
        return None;
    }

    // v1.0.556：上面的 cfg(test) 只对 sinocode-core **自己的**单测为真。
    // sinocode-evals 的 ScriptedProvider、sinocode-cli 的脚本化 TUI provider 把
    // core 当依赖链接，cfg(test) 为假，于是照样直写真实 HOME（Windows 上临时
    // HOME 也重定向不掉）。这个开关在所有构建生效，harness 起手置位即可。
    if std::env::var("SINOCODE_USAGE_DISABLE").is_ok_and(|v| v != "0") {
        return None;
    }

    // 合成 provider 的用量没有真实成本，不该进账本：
    // 实测 2026-11-06 单日 1655 行里 795 行（48%）是 scripted-model。
    if is_synthetic_model(&rec.model) {
        return None;
    }

    let day = today_string();
    let dir = usage_dir();
    let path = dir.join(format!("{}.jsonl", day));

    if let Err(e) = std::fs::create_dir_all(&dir) {
        warn!("UsageAccounting 创建目录失败 {}: {}", dir.display(), e);
        return None;
    }

    // 跨进程互斥：持锁期间完成 读长度 → 追加 → 计算哈希
    let _lock = FileLock::acquire(path.with_extension("jsonl.lock"))?;

    let line = match serde_json::to_string(rec) {
        Ok(s) => s + "\n",
        Err(e) => {
            warn!("UsageAccounting 序列化失败: {}", e);
            return None;
        }
    };

    let offset = std::fs::metadata(&path)
        .map(|m| m.len() as i64)
        .unwrap_or(0);

    let mut file = match std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        Ok(f) => f,
        Err(e) => {
            warn!("UsageAccounting 打开日志失败 {}: {}", path.display(), e);
            return None;
        }
    };

    if let Err(e) = file.write_all(line.as_bytes()) {
        warn!("UsageAccounting 追加失败 {}: {}", path.display(), e);
        return None;
    }

    // 增量维护聚合投影：写入 JSONL 后即刻 upsert 到 SQLite，避免查询时全量重建
    // （全量重建 rebuild_from_jsonl 在历史上曾耗 12s+，导致仪表盘加载极慢）
    upsert_rollup(rec, &day);
    invalidate_rollup_cache();

    let mut hasher = Sha256::new();
    hasher.update(line.trim_end());
    let line_hash = hex::encode(hasher.finalize());

    Some(AppendReceipt {
        path: path.clone(),
        day,
        offset,
        length: line.len(),
        line_hash,
    })
}

// =============================================================================
// 聚合投影（SQLite）
// =============================================================================

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS usage_rollups(
    day TEXT NOT NULL,
    source TEXT NOT NULL,
    model TEXT NOT NULL,
    provider TEXT NOT NULL,
    prompt INTEGER NOT NULL,
    completion INTEGER NOT NULL,
    cache_hit INTEGER NOT NULL,
    cache_miss INTEGER NOT NULL,
    total INTEGER NOT NULL,
    requests INTEGER NOT NULL,
    turns INTEGER NOT NULL,
    cost_usd REAL NOT NULL,
    PRIMARY KEY(day, source, model)
);
CREATE TABLE IF NOT EXISTS usage_state(
    id INTEGER PRIMARY KEY CHECK(id=1),
    revision INTEGER NOT NULL DEFAULT 0,
    schema_version INTEGER NOT NULL DEFAULT 1
);
INSERT OR IGNORE INTO usage_state(id, revision, schema_version) VALUES(1, 0, 1);
"#;

/// 进程级投影连接（懒初始化）
static CATALOG: Mutex<Option<Connection>> = Mutex::new(None);

/// 增量 upsert 失败标记：置位后下一次查询强制全量重建，
/// 避免某次写入失败（如磁盘抖动 / SQLITE_BUSY）变成永久漏计。
static PROJECTION_DIRTY: AtomicBool = AtomicBool::new(false);

fn open_catalog() -> Option<Connection> {
    let path = projection_path();
    if let Some(parent) = path.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            warn!(
                "UsageAccounting 创建投影目录失败 {}: {}",
                parent.display(),
                e
            );
            return None;
        }
    }
    let conn = Connection::open(&path).ok()?;
    // CLI 与 GUI 是两个进程、两条连接写同一个投影库：没有 busy_timeout 时
    // 并发写会立即返回 SQLITE_BUSY（同 crate 其余 SQLite 使用者同口径）。
    // WAL 让读写互不阻塞，配合 busy_timeout 吸收短时写冲突。
    let _ = conn.busy_timeout(std::time::Duration::from_millis(5000));
    let _ = conn.pragma_update(None, "journal_mode", "WAL");
    conn.execute_batch(SCHEMA).ok()?;
    Some(conn)
}

fn with_catalog<T>(f: impl FnOnce(&mut Connection) -> T) -> Option<T> {
    let mut guard = CATALOG.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        *guard = open_catalog();
    }
    let conn = guard.as_mut()?;
    Some(f(conn))
}

/// 增量 upsert 单条用量记录到聚合投影（写入 JSONL 后调用）。
/// 使投影与 JSONL 保持同步，查询时无需全量重建（修复仪表盘加载 12s+ 极慢问题）。
fn upsert_rollup(rec: &DailyUsageRecord, day: &str) {
    let ok = with_catalog(|conn| {
        let res = conn.execute(
            r#"INSERT INTO usage_rollups(day,source,model,provider,prompt,completion,cache_hit,cache_miss,total,requests,turns,cost_usd)
               VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)
               ON CONFLICT(day,source,model) DO UPDATE SET
                 -- 聚合键不含 provider：同一 (day,source,model) 可能被多个 provider
                 -- 服务（路由/网关别名）。旧实现在每次 upsert 时把 provider 覆盖成
                 -- 「最后一条」，仪表盘显示的归属会随请求顺序翻转。保留首次记录值，
                 -- 结果确定且与全量重建（按 JSONL 顺序首见）一致。
                 prompt=prompt+excluded.prompt,
                 completion=completion+excluded.completion,
                 cache_hit=cache_hit+excluded.cache_hit,
                 cache_miss=cache_miss+excluded.cache_miss,
                 total=total+excluded.total,
                 requests=requests+excluded.requests,
                 turns=turns+excluded.turns,
                 cost_usd=cost_usd+excluded.cost_usd"#,
            rusqlite::params![
                day,
                &rec.source,
                &rec.model,
                &rec.provider,
                rec.prompt as i64,
                rec.completion as i64,
                rec.cache_hit as i64,
                rec.cache_miss as i64,
                rec.total as i64,
                rec.requests as i64,
                if rec.turn { 1 } else { 0 },
                rec.cost_usd
            ],
        );
        match res {
            Ok(_) => true,
            Err(e) => {
                warn!(
                    "UsageAccounting 投影 upsert 失败（下次查询将全量重建）: {}",
                    e
                );
                false
            }
        }
    });
    // 连接缺失或写入失败都视为投影不可信：置脏，由下一次查询重建对账。
    // 旧实现 `let _ =` 吞掉失败且投影非空即不再重建，丢一次就永久漏计。
    if ok != Some(true) {
        PROJECTION_DIRTY.store(true, Ordering::SeqCst);
    }
}

/// 从权威 JSONL 重建投影（先清空再全量聚合），保证与 JSONL 严格一致。
/// 仅在投影表为空（全新数据库 / 重建回填）时调用，正常运行时无需重建。
fn rebuild_from_jsonl() {
    // 重建中途任一 DELETE/INSERT 失败都置脏：投影可能只重建了一半，
    // 非空但漏计，下次查询会再重建自愈（旧实现 let _ = 吞错，永久漏计）。
    let failed = with_catalog(|conn| {
        let mut failed = false;
        let dir = usage_dir();
        let read_dir = match std::fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(_) => return true,
        };
        let mut files: Vec<(PathBuf, String)> = Vec::new();
        for entry in read_dir.flatten() {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                continue;
            }
            let Some(day) = p
                .file_stem()
                .and_then(|s| s.to_str())
                .map(|s| s.to_string())
            else {
                continue;
            };
            files.push((p, day));
        }
        files.sort();

        // 与追加路径（record_usage 持有该日的 `.jsonl.lock`）互斥：
        // 旧实现只拿 rollup_rebuild.lock、追加拿的是 .jsonl.lock，重建窗口内
        // 另一进程的追加（写 JSONL + upsert 投影）与本进程的 ingest 交错，
        // 同一条记录被累加两次。改为逐日拿同一把锁 + 按日 DELETE 后重建。
        let mut rebuilt_days: Vec<String> = Vec::new();
        for (p, day) in &files {
            let Some(_lock) = FileLock::acquire_wait(
                p.with_extension("jsonl.lock"),
                std::time::Duration::from_secs(2),
            ) else {
                warn!("UsageAccounting 重建跳过 {}：无法取得该日追加锁", day);
                failed = true;
                continue;
            };
            if let Err(e) = conn.execute("DELETE FROM usage_rollups WHERE day=?1", [day]) {
                warn!("UsageAccounting 重建清空 {} 失败: {}", day, e);
                failed = true;
                continue;
            }
            if !ingest_file(conn, p, day) {
                failed = true;
            }
            rebuilt_days.push(day.clone());
        }
        // 清理已无 JSONL 文件的历史投影行（等价于旧实现的全表 DELETE 语义）
        let mut stale: Vec<String> = Vec::new();
        if let Ok(mut stmt) = conn.prepare("SELECT DISTINCT day FROM usage_rollups") {
            if let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(0)) {
                for d in rows.flatten() {
                    if !rebuilt_days.contains(&d) {
                        stale.push(d);
                    }
                }
            }
        }
        for d in stale {
            if let Err(e) = conn.execute("DELETE FROM usage_rollups WHERE day=?1", [&d]) {
                warn!("UsageAccounting 清理陈旧投影行 {} 失败: {}", d, e);
                failed = true;
            }
        }
        failed
    });
    if failed != Some(false) {
        PROJECTION_DIRTY.store(true, Ordering::SeqCst);
    }
}

/// 从单日 JSONL 重建投影行；返回 false 表示有记录写入失败。
fn ingest_file(conn: &mut Connection, path: &Path, day: &str) -> bool {
    let mut ok = true;
    let content = match std::fs::read_to_string(path) {
        Ok(c) => c,
        Err(e) => {
            warn!("UsageAccounting 读取投影源失败 {}: {}", path.display(), e);
            return false;
        }
    };
    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let rec: DailyUsageRecord = match serde_json::from_str(line) {
            Ok(r) => r,
            Err(_) => continue, // 损坏行跳过，不影响其他记录
        };
        if let Err(e) = conn.execute(
            r#"INSERT INTO usage_rollups(day,source,model,provider,prompt,completion,cache_hit,cache_miss,total,requests,turns,cost_usd)
               VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)
               ON CONFLICT(day,source,model) DO UPDATE SET
                 -- 聚合键不含 provider：同一 (day,source,model) 可能被多个 provider
                 -- 服务（路由/网关别名）。旧实现在每次 upsert 时把 provider 覆盖成
                 -- 「最后一条」，仪表盘显示的归属会随请求顺序翻转。保留首次记录值，
                 -- 结果确定且与全量重建（按 JSONL 顺序首见）一致。
                 prompt=prompt+excluded.prompt,
                 completion=completion+excluded.completion,
                 cache_hit=cache_hit+excluded.cache_hit,
                 cache_miss=cache_miss+excluded.cache_miss,
                 total=total+excluded.total,
                 requests=requests+excluded.requests,
                 turns=turns+excluded.turns,
                 cost_usd=cost_usd+excluded.cost_usd"#,
            rusqlite::params![
                day,
                rec.source,
                rec.model,
                rec.provider,
                rec.prompt as i64,
                rec.completion as i64,
                rec.cache_hit as i64,
                rec.cache_miss as i64,
                rec.total as i64,
                rec.requests as i64,
                if rec.turn { 1 } else { 0 },
                rec.cost_usd
            ],
        ) {
            warn!("UsageAccounting 重建写入失败（{}）: {}", day, e);
            ok = false;
        }
    }
    ok
}

// =============================================================================
// 查询 API
// =============================================================================

/// 查询预处理：仅在投影表为空（全新数据库 / 重建回填）时全量重建，
/// 正常运行时投影由 write 路径增量 upsert 维护，无需重建。
fn ensure_projection_ready() {
    let dirty = PROJECTION_DIRTY.load(Ordering::SeqCst);
    let empty = with_catalog(|conn| {
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM usage_rollups", [], |r| r.get(0))
            .unwrap_or(-1);
        count <= 0
    })
    .unwrap_or(false);
    if !empty && !dirty {
        return;
    }
    // 并发重建互斥：新库首启时两个进程（GUI 与 CLI）可能同时判定投影表为空，
    // 各自 DELETE 再全量重建，与对方的增量 upsert 交错会把同一 JSONL 记录加两次
    // （今日/本月用量翻倍）。用文件锁串行化，拿到锁后再重查一次是否仍为空；
    // 拿不到锁说明另一进程正在重建（或刚重建完），本次直接跳过。
    let dir = usage_dir();
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let Some(_lock) = FileLock::acquire(dir.join("rollup_rebuild.lock")) else {
        return;
    };
    let still_empty = with_catalog(|conn| {
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM usage_rollups", [], |r| r.get(0))
            .unwrap_or(-1);
        count <= 0
    })
    .unwrap_or(false);
    // 拿到锁之后才消费脏标记：早于锁的 swap 会在「目录创建失败 / 拿不到锁」
    // 的早退分支上把 dirty 丢掉——本次没重建，下次也不再重建。
    let dirty = PROJECTION_DIRTY.swap(false, Ordering::SeqCst);
    if still_empty || dirty {
        rebuild_from_jsonl();
    }
}

/// 查询 [from_day, to_day] 区间内按 (日, 源, 模型) 聚合的用量
pub fn query_range(from_day: &str, to_day: &str, source: &str) -> Vec<Rollup> {
    ensure_projection_ready();
    let mut out = Vec::new();
    with_catalog(|conn| {
        let sql = if source.is_empty() || source == "__all__" {
            r#"SELECT day,source,model,provider,prompt,completion,cache_hit,cache_miss,total,requests,turns,cost_usd
               FROM usage_rollups WHERE day>=?1 AND day<=?2 ORDER BY day,source,model"#
        } else {
            r#"SELECT day,source,model,provider,prompt,completion,cache_hit,cache_miss,total,requests,turns,cost_usd
               FROM usage_rollups WHERE day>=?1 AND day<=?2 AND source=?3 ORDER BY day,source,model"#
        };
        let mut stmt = match conn.prepare(sql) {
            Ok(s) => s,
            Err(_) => return,
        };
        let rows = if source.is_empty() || source == "__all__" {
            stmt.query_map(rusqlite::params![from_day, to_day], row_to_rollup)
        } else {
            stmt.query_map(rusqlite::params![from_day, to_day, source], row_to_rollup)
        };
        if let Ok(rows) = rows {
            out = rows.flatten().collect();
        }
    });
    out
}

/// 查询全部日期的聚合（不传区间）
pub fn query_all() -> Vec<Rollup> {
    let now = Instant::now();
    if let Ok(g) = rollup_cache().lock() {
        if !g.0.is_empty() && now.duration_since(g.1).as_secs() < ROLLUP_TTL_SECS {
            return g.0.clone();
        }
    }
    let result = query_range("0001-01-01", "9999-12-31", "__all__");
    if let Ok(mut g) = rollup_cache().lock() {
        g.0 = result.clone();
        g.1 = Instant::now();
    }
    result
}

fn row_to_rollup(row: &rusqlite::Row) -> rusqlite::Result<Rollup> {
    Ok(Rollup {
        day: row.get(0)?,
        source: row.get(1)?,
        model: row.get(2)?,
        provider: row.get(3)?,
        prompt: row.get::<_, i64>(4)? as u64,
        completion: row.get::<_, i64>(5)? as u64,
        cache_hit: row.get::<_, i64>(6)? as u64,
        cache_miss: row.get::<_, i64>(7)? as u64,
        total: row.get::<_, i64>(8)? as u64,
        requests: row.get::<_, i64>(9)? as u64,
        turns: row.get::<_, i64>(10)? as u64,
        cost_usd: row.get(11)?,
    })
}

/// 今日 / 本月 / 总计 用量与成本
pub fn totals() -> Totals {
    let all = query_all();
    let today = today_string();
    let month = month_string();
    let mut out = Totals {
        month_date: month.clone(),
        ..Totals::default()
    };
    for r in &all {
        // FIX: provider prompt_tokens already includes cache_hit, no double-count
        // FIX: 真实输入=max(prompt, cache_hit+cache_miss)，兼容不同 provider 定义
        let true_input = r.prompt.max(r.cache_hit.saturating_add(r.cache_miss));
        let (input, output, cost) = (true_input, r.completion, r.cost_usd);
        if r.day == today {
            out.today_input += input;
            out.today_output += output;
            out.today_cost += cost;
        }
        if r.day.starts_with(&month) {
            out.month_input += input;
            out.month_output += output;
            out.month_cost += cost;
        }
        out.all_input += input;
        out.all_output += output;
        out.all_cost += cost;
    }
    out
}

/// 生成用量摘要文本（UI 展示用）
pub fn summary_text() -> String {
    let t = totals();
    if t.all_input == 0 && t.all_output == 0 && t.all_cost == 0.0 {
        return "暂无用量记录".to_string();
    }
    format!(
        "今日 {}k in / {}k out / ${:.4} | 本月 {}k in / {}k out / ${:.4} | 总计 {}k in / {}k out / ${:.4}",
        t.today_input / 1000,
        t.today_output / 1000,
        t.today_cost,
        t.month_input / 1000,
        t.month_output / 1000,
        t.month_cost,
        t.all_input / 1000,
        t.all_output / 1000,
        t.all_cost
    )
}

/// 强制重置进程级投影连接（测试用）
pub fn reset_catalog() {
    let mut guard = CATALOG.lock().unwrap_or_else(|e| e.into_inner());
    *guard = None;
    // 同步失效 ROLLUP_CACHE 内存缓存（30s TTL）：否则测试间切换 SINOCODE_HOME 时，
    // totals()/query 会读到上个用例缓存的用量，导致如 summary_text_empty 这类断言
    // 间歇性失败（预存在竞态，此处根治）。
    invalidate_rollup_cache();
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    // R2.4-FIX：与 trajectory / restart_snapshot 共享 crate 级全局锁，
    // 序列化所有依赖 SINOCODE_HOME 的测试（此前各模块独立的 static 锁
    // 互不互斥，跨模块并行时 SINOCODE_HOME 被互相覆盖导致偶发失败）
    fn setup_isolated_home() -> (std::sync::MutexGuard<'static, ()>, tempfile::TempDir) {
        let lock = crate::test_env_lock();
        let dir = tempfile::tempdir().expect("创建 tempdir 失败");
        std::env::set_var("SINOCODE_HOME", dir.path());
        // 只有本模块的用例允许写账本；其它并发测试的 mock usage 由 append_record 丢弃。
        USAGE_TEST_ISOLATED.with(|flag| flag.set(true));
        reset_catalog();
        (lock, dir)
    }

    fn teardown_isolated_home() {
        USAGE_TEST_ISOLATED.with(|flag| flag.set(false));
        reset_catalog();
        std::env::remove_var("SINOCODE_HOME");
    }

    /// v1.0.322 回归：ROLLUP_CACHE 首次初始化必须处于「已失效」状态，且初始化过程
    /// 绝不能 panic。
    ///
    /// 真实事故（v1.0.321，2026-09-17）：初始化表达式为
    /// `Instant::now() - Duration::from_secs(3600)`。Windows 上 Instant 自开机计时，
    /// 开机不足 1 小时（实测 24 分钟）时首次 record_usage → invalidate_rollup_cache
    /// → 触发 OnceLock 初始化，减法直接下溢 panic："overflow when subtracting
    /// duration from instant"，Agent 任务在第一次推理完成后崩溃。
    #[test]
    fn test_rollup_cache_init_is_stale_and_no_panic() {
        // 触发懒初始化（旧实现用裸减法，Windows 开机不足 1 小时时会在此 panic）
        let g = rollup_cache().lock().unwrap_or_else(|e| e.into_inner());
        // 契约：query_all 的命中条件是「非空 且 年龄 < TTL」。初始缓存无论时间戳取值如何
        // （短开机环境 checked_sub 回退为 now；正常环境为 now-3600s）都必须判为未命中。
        let age = Instant::now().saturating_duration_since(g.1);
        let cache_hit = !g.0.is_empty() && age.as_secs() < ROLLUP_TTL_SECS;
        assert!(!cache_hit, "初始缓存必须是未命中态（空 vec 或已过 TTL）");
        drop(g);

        // invalidate 同样不得 panic（旧实现内部为 now - 60s，开机 60s 内会崩）
        invalidate_rollup_cache();
        let g2 = rollup_cache().lock().unwrap_or_else(|e| e.into_inner());
        let age2 = Instant::now().saturating_duration_since(g2.1);
        let cache_hit2 = !g2.0.is_empty() && age2.as_secs() < ROLLUP_TTL_SECS;
        assert!(!cache_hit2);
    }

    #[test]
    fn test_record_usage_appends_jsonl() {
        let (_lock, _dir) = setup_isolated_home();
        let rec = record_usage("src", "deepseek-chat", "deepseek", 100, 50, 20, 80, 0.001);
        let rec = rec.expect("应能追加");
        assert!(rec.path.exists());
        // 应恰好一行且可解析
        let file = std::fs::read_to_string(&rec.path).unwrap();
        assert_eq!(file.lines().count(), 1);
        let parsed: DailyUsageRecord = serde_json::from_str(file.lines().next().unwrap()).unwrap();
        assert_eq!(parsed.prompt, 100);
        assert_eq!(parsed.completion, 50);
        assert_eq!(parsed.total, 150);
        teardown_isolated_home();
    }

    /// v1.0.556 回归：合成 provider 的哨兵模型不得进真实账本。
    ///
    /// 取证：2026-11-06 单日 1655 行里 795 行（48%）是 evals ScriptedProvider 的
    /// `scripted-model`。v1.0.392 那道 `#[cfg(test)]` 闸只对 sinocode-core 自己的
    /// 单测为真，把 core 当依赖链接的 harness 一律漏过。
    #[test]
    fn test_synthetic_model_not_recorded() {
        assert!(is_synthetic_model("scripted-model"));
        assert!(is_synthetic_model("mock-model"));
        assert!(is_synthetic_model("fake-model"));
        assert!(!is_synthetic_model("auto/hy4free"));
        assert!(!is_synthetic_model("deepseek-chat"));

        let (_lock, _dir) = setup_isolated_home();
        let r = record_usage(
            "__default__",
            "scripted-model",
            "openai",
            100,
            50,
            0,
            100,
            0.0,
        );
        assert!(r.is_none(), "哨兵模型必须被跳过");
        // 同一条路径上真实模型照常入账，证明闸门没有误伤
        let real = record_usage("src", "deepseek-chat", "deepseek", 100, 50, 20, 80, 0.001);
        assert!(real.is_some(), "真实模型名不应被哨兵规则拦掉");
        teardown_isolated_home();
    }

    /// v1.0.556：SINOCODE_USAGE_DISABLE 在**所有**构建生效，供 harness 起手置位；
    /// 显式 `=0` 视为未禁用。
    #[test]
    fn test_usage_disable_env_gate() {
        let (_lock, _dir) = setup_isolated_home();
        std::env::set_var("SINOCODE_USAGE_DISABLE", "1");
        let blocked = record_usage("src", "deepseek-chat", "deepseek", 100, 50, 20, 80, 0.001);
        assert!(blocked.is_none(), "置位后不得写账本");
        std::env::set_var("SINOCODE_USAGE_DISABLE", "0");
        let allowed = record_usage("src", "deepseek-chat", "deepseek", 100, 50, 20, 80, 0.001);
        assert!(allowed.is_some(), "=0 应视为未禁用");
        std::env::remove_var("SINOCODE_USAGE_DISABLE");
        teardown_isolated_home();
    }

    #[test]
    fn test_cache_miss_derived_when_provider_omits() {
        // provider 未上报 cache_miss（传 0）但命中 < 输入：派生 miss = prompt - cache_hit，
        // 使 hit + miss == prompt 自洽，命中率分母不虚增。
        let r = DailyUsageRecord::new(
            "s",
            "agnes-3.0-flash",
            "openai",
            47838,
            100,
            40960,
            0,
            0.0,
            true,
        );
        assert_eq!(r.cache_miss, 47838 - 40960);
        assert_eq!(r.cache_hit + r.cache_miss, r.prompt);
        // 头部无缓存命中（首请求）时 miss 回退为整段输入
        let r0 =
            DailyUsageRecord::new("s", "agnes-3.0-flash", "openai", 47098, 50, 0, 0, 0.0, true);
        assert_eq!(r0.cache_hit, 0);
        assert_eq!(r0.cache_miss, 47098);
        // provider 显式上报了 miss>0：信任上报值，不做覆盖
        let rx = DailyUsageRecord::new("s", "m", "openai", 1000, 10, 700, 250, 0.0, true);
        assert_eq!(rx.cache_miss, 250);
        assert_eq!(rx.cache_hit + rx.cache_miss, 950);
    }

    /// 账本必须能区分「网关没上报缓存字段」与「真的 0 命中」：
    /// `cache_reported=false` 的行不能计入命中率分母（v1.0.640）。
    #[test]
    fn test_usage_record_carries_cache_reported_flag() {
        let r = DailyUsageRecord::new("s", "m", "p", 100, 10, 50, 50, 0.0, false);
        let line = serde_json::to_string(&r).unwrap();
        assert!(
            line.contains("\"cache_reported\":false"),
            "应落盘上报状态: {line}"
        );

        // 旧记录没有该字段：读回为 None（未知），不得默认成「已上报」
        let old: DailyUsageRecord = serde_json::from_str(
            r#"{"ts":1,"source":"s","model":"m","provider":"p","prompt":10,"completion":1,"cache_hit":0,"cache_miss":10}"#,
        )
        .unwrap();
        assert_eq!(old.cache_reported, None);
    }

    #[test]
    fn test_append_multiple_dedup_projection() {
        let (_lock, _dir) = setup_isolated_home();
        for _ in 0..3 {
            record_usage("src", "deepseek-chat", "deepseek", 100, 50, 20, 80, 0.001);
        }
        // 投影聚合应合并为一条 rollup，total=150*3
        let all = query_all();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].prompt, 300);
        assert_eq!(all[0].total, 450);
        assert_eq!(all[0].requests, 3);
        teardown_isolated_home();
    }

    #[test]
    fn test_query_range_filters_source_and_day() {
        let (_lock, _dir) = setup_isolated_home();
        record_usage("cli", "model-a", "prov", 10, 5, 0, 10, 0.0001);
        record_usage("gui", "model-b", "prov", 20, 10, 0, 20, 0.0002);
        let ranged = query_range("2000-01-01", "2100-01-01", "cli");
        assert_eq!(ranged.len(), 1);
        assert!(ranged[0].source == "cli");
        let all = query_range("2000-01-01", "2100-01-01", "__all__");
        assert_eq!(all.len(), 2);
        teardown_isolated_home();
    }

    #[test]
    fn test_totals_all_zeros_when_empty() {
        let (_lock, _dir) = setup_isolated_home();
        let t = totals();
        assert_eq!(t.all_input, 0);
        assert!(t.all_cost == 0.0);
        teardown_isolated_home();
    }

    #[test]
    fn test_totals_accumulates() {
        let (_lock, _dir) = setup_isolated_home();
        record_usage(
            "src",
            "deepseek-chat",
            "deepseek",
            1000,
            2000,
            500,
            500,
            0.01,
        );
        let t = totals();
        // FIX: 真实输入=max(prompt=1000, cache_hit+cache_miss=1000)=1000
        // 旧值 1500 是 prompt + cache_hit 的重复计算（prompt 已包含 cache）
        assert_eq!(t.today_input, 1000);
        assert_eq!(t.today_output, 2000);
        assert!(t.today_cost > 0.0);
        assert_eq!(t.month_input, t.today_input);
        assert_eq!(t.all_cost, t.today_cost);
        teardown_isolated_home();
    }

    /// 回归：同一 (day, source, model) 被不同 provider 服务时，聚合行的
    /// provider 归属不得随写入顺序翻转（旧实现 DO UPDATE 每次都覆盖成
    /// 「最后一条」）。保留首次记录值，且与全量重建口径一致。
    #[test]
    fn test_rollup_provider_is_stable_across_upserts() {
        let (_lock, _dir) = setup_isolated_home();
        record_usage("src", "same-model", "provider-a", 100, 10, 0, 100, 0.001);
        record_usage("src", "same-model", "provider-b", 200, 20, 0, 200, 0.002);

        let all = query_all();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].provider, "provider-a", "provider 归属应保留首次值");
        assert_eq!(all[0].prompt, 300, "数值仍需累加");

        // 全量重建走同一条口径（JSONL 顺序首见 provider-a）
        reset_catalog();
        rebuild_from_jsonl();
        let rebuilt = query_all();
        assert_eq!(rebuilt.len(), 1);
        assert_eq!(rebuilt[0].provider, "provider-a");
        assert_eq!(rebuilt[0].prompt, 300);
        teardown_isolated_home();
    }

    #[test]
    fn test_summary_text_empty() {
        let (_lock, _dir) = setup_isolated_home();
        assert!(summary_text().contains("暂无"));
        teardown_isolated_home();
    }
}
