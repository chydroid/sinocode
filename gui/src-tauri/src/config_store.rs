//! =============================================================================
//! 配置写入协调：跨进程「读-改-写」
//! =============================================================================
//!
//! 【问题】每个 GUI 窗口是一个独立进程，各持一份 `state.config` 内存副本。旧实现保存
//! 时把这份**快照**整份序列化写回 `~/.sinocode/config.toml`。多窗口并存时，后写者用
//! 自己启动时（或上次热重载时）的数据覆盖先写者刚写下的字段 —— 典型症状是「在 A 窗口
//! 改好的设置，切到 B 窗口选个模型就悄悄变回去了」。`AppState::config_save_mutex` 只能
//! 串行化**同一进程**内的保存，跨进程完全无效。
//!
//! 【修法】保存 = 「取最新基线 → 应用修改意图 → 三方合并落盘」：
//!
//! 1. 基线取自磁盘最新内容（与启动/热重载同一套合并规则：用户级 → 项目级 → 环境变量）；
//! 2. 修改意图作用在这份基线的副本上，得到目标配置；
//! 3. 提交时取跨进程排他锁（`~/.sinocode/config.lock`，OS 文件锁；进程崩溃由内核
//!    释放，不存在需要人工清理的陈旧锁文件），锁内**重读**一次磁盘，把「基线 → 目标」
//!    的**叶子级差异**叠到这份最新内容上，再整份原子写回。
//!
//! 于是：别人改的字段不在差异里 → 一定保得住；自己改的字段一定落地；两个窗口改不同
//! 字段时不再互相覆盖。窗口内存里的陈旧值也不再是威胁 —— 它不参与推导写盘内容。
//!
//! 【为什么锁内还要再重读一次】「取基线」到「提交」之间隔着业务逻辑（例如打开项目时
//! 重建插件运行时、重建沙箱守卫），可能几十到几百毫秒。期间别的窗口写下的字段必须
//! 在锁内被重新吸收，否则整份写回会把它抹掉。
//!
//! 【为什么差异与写盘要分开算】只把「自己改到的叶子」叠上去，是为了让并发写入按字段
//! 隔离；而落盘仍是完整配置 —— core 的 `load_from_file` 是严格解析（嵌套结构体没有
//! 逐字段 serde 默认值），写半份会让 `--config <该文件>` 直接报错。
//!
//! 【边界】锁只覆盖「重读 → 合并 → 写盘」这段毫秒级临界区，不覆盖业务逻辑与运行时
//! 状态同步，因此不会因为某个慢副作用把别的窗口卡住。写盘沿用 core 的「临时文件 +
//! fsync + rename」原子写入。

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use sinocode_core::config::SinoCodeConfig;
use toml::Value;

/// 跨进程锁文件名（与 config.toml 同目录）
const LOCK_FILE_NAME: &str = "config.lock";

/// 等锁上限。正常保存是毫秒级，3 秒足够把「另一窗口正在保存」这种情况完全吸收；
/// 超时说明有进程卡死，宁可报错让用户重试，也不无限期挂着 UI。
const LOCK_WAIT: Duration = Duration::from_secs(3);

/// 等锁重试间隔
const LOCK_RETRY: Duration = Duration::from_millis(15);

/// 一次保存的「改动集」：叶子路径 → 新值（`None` 表示删除该键）
type Delta = Vec<(Vec<String>, Option<Value>)>;

/// 跨进程排他锁
///
/// 用标准库 `File::try_lock`（Windows `LockFileEx` / Unix `flock`）：锁挂在文件句柄上，
/// 进程退出（含崩溃、被杀）时由内核释放，所以不需要 stale 检测，也不会有残留锁把
/// 后续保存永久卡死。
struct FileLock {
    /// 句柄存活即持锁；drop 关闭句柄即释放。字段本身不被读取，故带下划线。
    _file: fs::File,
}

impl FileLock {
    fn acquire(path: &Path) -> Result<Self, String> {
        let file = fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(path)
            .map_err(|e| format!("打开配置锁文件失败 ({}): {}", path.display(), e))?;

        let deadline = Instant::now() + LOCK_WAIT;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Self { _file: file }),
                Err(e) => {
                    let now = Instant::now();
                    if now >= deadline {
                        return Err(format!(
                            "等待配置写入锁超时（{} 秒）：可能有另一个窗口正在保存配置，请稍后重试（{}）",
                            LOCK_WAIT.as_secs(),
                            e
                        ));
                    }
                    std::thread::sleep(LOCK_RETRY.min(deadline - now));
                }
            }
        }
    }
}

/// 锁文件路径：与用户级配置文件同目录
fn lock_path_for(user_config_path: &Path) -> PathBuf {
    user_config_path
        .parent()
        .map(|d| d.join(LOCK_FILE_NAME))
        .unwrap_or_else(|| PathBuf::from(LOCK_FILE_NAME))
}

/// 取「磁盘最新」配置：用户级 → 项目级 → 环境变量覆盖，与启动/热重载同一套规则。
///
/// 没有任何配置文件时（首次启动、还没保存过）返回 `fallback` —— 此时磁盘上不存在
/// 「别人的改动」，内存快照就等于启动时的默认值 + 环境变量覆盖。
pub(crate) fn load_latest(fallback: &SinoCodeConfig) -> SinoCodeConfig {
    let paths = SinoCodeConfig::config_watch_paths();
    if paths.is_empty() {
        return fallback.clone();
    }
    match SinoCodeConfig::try_load_merged_from_paths(&paths) {
        Ok(config) => config,
        Err(e) => {
            tracing::warn!(
                "保存前重读配置失败（本次沿用内存快照，可能仍是旧值）: {}",
                e
            );
            fallback.clone()
        }
    }
}

/// 提交 `before → after` 的差异，返回**写盘后的完整配置**。
///
/// `before` 必须是「修改前取到的那份基线」。落盘走三方合并：差异取自 `before → after`
/// （本次意图），内容取自「锁内重读到的最新配置 + 差异」—— 别的窗口在此期间写下的
/// 字段既不会被回滚，也会被本进程吸收进内存。
pub(crate) fn commit_delta(
    before: &SinoCodeConfig,
    after: &SinoCodeConfig,
) -> Result<SinoCodeConfig, String> {
    let user_path = SinoCodeConfig::user_config_path_pub()
        .ok_or_else(|| "无法确定用户主目录，配置无法保存".to_string())?;
    // 写盘基线只读用户级文件自身（不经 try_load_merged_from_paths）：项目级与环境变量
    // 的覆盖值不得被固化进用户配置，退出项目/环境后读到的仍是用户自己的值。
    commit_delta_at(
        &user_path,
        || SinoCodeConfig::scope_file_value_for_write(&user_path),
        before,
        after,
    )?;
    // 读路径保持不变：内存交给 UI/运行时的仍是「用户级→项目级→环境变量」的合并视图，
    // 并回填凭据库中的敏感字段（磁盘上是空串）。
    let mut merged = load_latest(after);
    crate::secret_store::hydrate_secrets(&mut merged);
    Ok(merged)
}

/// 启动迁移用：把配置去明文后原子写回用户级配置文件（仅当发生明文迁移时调用）。
pub(crate) fn rewrite_stripped(config: &SinoCodeConfig) {
    let Some(path) = SinoCodeConfig::user_config_path_pub() else {
        return;
    };
    let mut value = match config_to_value(config) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!("迁移后重写配置失败（序列化）: {e}");
            return;
        }
    };
    crate::secret_store::strip_secrets_in_value(&mut value);
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    if let Err(e) = write_user_value(&path, &value) {
        tracing::warn!("迁移后重写配置失败: {e}");
    }
}

/// `commit_delta` 的可测试内核：目标文件路径与「锁内重读」策略由调用方给出。
fn commit_delta_at<L>(
    user_config_path: &Path,
    reload: L,
    before: &SinoCodeConfig,
    after: &SinoCodeConfig,
) -> Result<SinoCodeConfig, String>
where
    L: FnOnce() -> toml::Value,
{
    // 渠道敏感字段（飞书/钉钉/企微 AppSecret、ClawBot 凭据）转存系统凭据库，
    // 且绝不进差异 / 落盘：明文永不写进配置文件。
    crate::secret_store::capture_secrets(after);

    // 差异在锁外算：两边都是内存里的值，不需要挡住别的窗口
    let mut delta: Delta = Vec::new();
    collect_diff(
        &crate::secret_store::stripped_value(config_to_value(before)?),
        &crate::secret_store::stripped_value(config_to_value(after)?),
        &mut Vec::new(),
        &mut delta,
    );
    if delta.is_empty() {
        // 本次修改没有产生任何字段变化（例如重复写入同值）：不碰文件，
        // 免得无谓触发其他窗口的配置热重载。
        tracing::debug!("配置保存：本次修改无字段变化，跳过写盘");
        // 即便没有字段变化，after 也可能来自磁盘重读（密钥字段落盘时被剥离为空串）。
        // 直接返回会把内存里已 hydrate 的渠道密钥抹成空串：设置页密钥框变空、
        // 渠道桥拿空 secret 判定凭证未变而不重启桥。与普通路径一致，回填后再返回。
        let mut unchanged = after.clone();
        crate::secret_store::hydrate_secrets(&mut unchanged);
        return Ok(unchanged);
    }

    if let Some(dir) = user_config_path.parent() {
        fs::create_dir_all(dir)
            .map_err(|e| format!("创建配置目录失败 ({}): {}", dir.display(), e))?;
    }

    // ── 临界区开始：跨进程排他 ──
    let _lock = FileLock::acquire(&lock_path_for(user_config_path))?;

    // 锁内重读用户级文件自身 + 三方合并：别的窗口在「算差异」之后写下的内容在这里被吸收，
    // 我们只用自己的差异覆盖自己改到的叶子，其余原样保留。项目级与环境变量覆盖值不在此列。
    //
    // 2027-01-02 审计：重读必须拿**原始 TOML**（`scope_file_value_for_write`）而不是
    // 反序列化后的 `SinoCodeConfig`——后者含 core 的内存迁移（历史默认值归一、非法值修正、
    // 自动选择模型链规范化），core 注释明确写着「仅本次运行内存迁移，未改写配置文件」。
    // 旧实现把迁移值整份写回，用户显式写下的旧默认值（如 max_low_output_iterations = 64）
    // 会在保存任意其它设置时被静默改写并落盘。
    let mut merged_value = reload();
    apply_delta(&mut merged_value, &delta);
    let mut merged: SinoCodeConfig = match merged_value.clone().try_into() {
        Ok(config) => config,
        Err(e) => {
            // 差异值都来自 `after` 的类型化序列化，理论上不会反解失败；真失败就退回
            // 「基线 + 本次修改」——宁可少吸收一点别的窗口的更新，也不能丢用户这次操作。
            tracing::error!("三方合并结果无法反解（{}），退回本次修改结果", e);
            after.clone()
        }
    };

    // 整份写回：配置文件必须能独立反序列化 —— core 的 `load_from_file` 是严格解析
    // （嵌套结构体没有逐字段 serde 默认值），只写半份会让 `--config <该文件>` 直接报错。
    // 落盘前再剥离一次敏感字段（双保险），随后写盘；内存配置稍后从凭据库回填。
    crate::secret_store::strip_secrets_in_value(&mut merged_value);
    write_user_value(user_config_path, &merged_value)?;

    // 与旧的 `SinoCodeConfig::save_to_file` 对齐：配置变更会改写 system prompt 前缀，
    // 记一笔缓存失效，便于排查「明明改了设置，prompt cache 还命中旧前缀」。
    sinocode_core::prompt_cache::record_cache_invalidation(
        "config_save",
        &format!(
            "配置已保存到 {}（{} 处字段变更）",
            user_config_path.display(),
            delta.len()
        ),
    );

    tracing::info!(
        "配置已保存（跨进程读-改-写，{} 处字段变更）: {}",
        delta.len(),
        user_config_path.display()
    );
    // ── 临界区结束：drop(lock) ──
    // 回填敏感字段：磁盘上是空串，内存交还给上层的配置需带上凭据库里的真实值。
    crate::secret_store::hydrate_secrets(&mut merged);
    Ok(merged)
}

/// 配置 → TOML 值。经由字符串往返，确保与 `save_to_file` 落盘格式完全一致。
fn config_to_value(config: &SinoCodeConfig) -> Result<Value, String> {
    let text = toml::to_string_pretty(config).map_err(|e| format!("序列化配置失败: {}", e))?;
    toml::from_str::<Value>(&text).map_err(|e| format!("解析序列化结果失败: {}", e))
}

/// 原子写回用户级配置：写同目录临时文件 → fsync → rename。
///
/// 临时名带进程 id + 纳秒时间戳，与 core 的 `write_text_atomic` 同款：固定名会让两个
/// 进程的截断/写入交错，把混合内容 rename 成正式配置。
fn write_user_value(path: &Path, value: &Value) -> Result<(), String> {
    let text = toml::to_string_pretty(value).map_err(|e| format!("序列化配置失败: {}", e))?;

    let temp_path = path.with_extension(format!(
        "toml.tmp-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    {
        let mut file = fs::File::create(&temp_path)
            .map_err(|e| format!("创建配置临时文件失败 ({}): {}", temp_path.display(), e))?;
        file.write_all(text.as_bytes())
            .map_err(|e| format!("写入配置临时文件失败: {}", e))?;
        file.sync_all()
            .map_err(|e| format!("配置临时文件落盘失败: {}", e))?;
    }
    fs::rename(&temp_path, path).map_err(|e| {
        let _ = fs::remove_file(&temp_path);
        format!("重命名配置文件失败 ({}): {}", path.display(), e)
    })?;
    Ok(())
}

/// 递归求出 `base → new` 的叶子级改动集。
///
/// 表递归；标量与数组整体替换（数组表达的是完整意图，逐项比对会让「删掉某一项」
/// 无法表达）。一侧是表、另一侧不是时，整棵子树按「另一个值」处理。
fn collect_diff(base: &Value, new: &Value, path: &mut Vec<String>, out: &mut Delta) {
    match (base, new) {
        (Value::Table(base_table), Value::Table(new_table)) => {
            for (key, base_child) in base_table {
                path.push(key.clone());
                match new_table.get(key) {
                    Some(new_child) => collect_diff(base_child, new_child, path, out),
                    // 新配置里没了这个键 → 删除
                    None => out.push((path.clone(), None)),
                }
                path.pop();
            }
            for (key, new_child) in new_table {
                if !base_table.contains_key(key) {
                    path.push(key.clone());
                    out.push((path.clone(), Some(new_child.clone())));
                    path.pop();
                }
            }
        }
        _ => {
            if base != new {
                out.push((path.clone(), Some(new.clone())));
            }
        }
    }
}

/// 把改动集叠到 TOML 值上（递归建表 + 设值/删键）
fn apply_delta(root: &mut Value, delta: &[(Vec<String>, Option<Value>)]) {
    for (path, value) in delta {
        if path.is_empty() {
            if let Some(v) = value {
                *root = v.clone();
            }
            continue;
        }
        set_leaf(root, path, value);
    }
}

fn set_leaf(node: &mut Value, path: &[String], value: &Option<Value>) {
    if path.is_empty() {
        return;
    }
    // 中间节点必须是表；类型不对（例如文件里手写了 `general = 1`）就整段重建，
    // 与「设置这个字段」的意图相符
    let table = match node {
        Value::Table(table) => table,
        other => {
            *other = Value::Table(Default::default());
            match other {
                Value::Table(table) => table,
                _ => return,
            }
        }
    };
    let key = &path[0];
    if path.len() == 1 {
        match value {
            Some(v) => {
                table.insert(key.clone(), v.clone());
            }
            None => {
                table.remove(key);
            }
        }
    } else {
        let child = table
            .entry(key.clone())
            .or_insert_with(|| Value::Table(Default::default()));
        set_leaf(child, &path[1..], value);
    }
}

/// 测试辅助：模拟一次完整保存（取基线 → 应用闭包 → 提交差异），文件路径显式指定，
/// 不触碰真实的 `~/.sinocode/config.toml`。
#[cfg(test)]
pub(crate) fn commit_to_path<F, T>(
    user_config_path: &Path,
    mutate: F,
) -> Result<(T, SinoCodeConfig), String>
where
    F: FnOnce(&mut SinoCodeConfig) -> Result<T, String>,
{
    let before = SinoCodeConfig::load_scope_file(user_config_path);
    let mut after = before.clone();
    let out = mutate(&mut after)?;
    let merged = commit_delta_at(
        user_config_path,
        || SinoCodeConfig::scope_file_value_for_write(user_config_path),
        &before,
        &after,
    )?;
    Ok((out, merged))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 无字段变化的早退分支必须回填密钥。
    ///
    /// 无法端到端构造（依赖系统凭据库），走源码契约：确认 hydrate_secrets 位于
    /// delta.is_empty() 早退分支内。needle 拼接构造防自指（include_str! 含本测试）。
    #[test]
    fn noop_mutation_hydrates_secrets() {
        let src = include_str!("config_store.rs");
        let hydrate = concat!("crate::secret_store::", "hydrate_secrets(&mut unchanged)");
        let early = "if delta.is_empty() {";
        let early_pos = src.find(early).expect("早退分支存在");
        let hydrate_pos = src.find(hydrate).expect("早退分支内必须回填密钥");
        assert!(
            hydrate_pos > early_pos && hydrate_pos < early_pos + 700,
            "hydrate_secrets 必须位于 delta.is_empty() 早退分支内"
        );
    }

    /// 每个用例独立目录：并发的 `cargo test` 与残留不会互相干扰
    fn test_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "sinocode_config_store_{}_{}_{}",
            tag,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&dir).expect("创建测试目录");
        dir
    }

    fn config_path(dir: &Path) -> PathBuf {
        dir.join("config.toml")
    }

    fn diff_of(before: &SinoCodeConfig, after: &SinoCodeConfig) -> Delta {
        let mut out = Delta::new();
        collect_diff(
            &config_to_value(before).unwrap(),
            &config_to_value(after).unwrap(),
            &mut Vec::new(),
            &mut out,
        );
        out
    }

    #[test]
    fn diff_reports_only_changed_leaves() {
        let mut base = SinoCodeConfig::default();
        base.general.default_model = "a".to_string();
        let mut new = base.clone();
        new.general.default_model = "b".to_string();

        let delta = diff_of(&base, &new);
        assert_eq!(delta.len(), 1, "只应报告一个字段变更: {delta:?}");
        assert_eq!(
            delta[0].0,
            vec!["general".to_string(), "default_model".to_string()]
        );
        assert_eq!(delta[0].1, Some(Value::String("b".to_string())));
    }

    #[test]
    fn diff_handles_removed_keys() {
        let mut base = SinoCodeConfig::default();
        base.general.project_root = Some("D:/p".to_string());
        let mut new = base.clone();
        new.general.project_root = None; // 删键

        let delta = diff_of(&base, &new);
        assert_eq!(delta.len(), 1);
        assert_eq!(delta[0].1, None, "字段消失应表达为删键");
    }

    #[test]
    fn apply_delta_creates_missing_tables() {
        let mut root = Value::Table(Default::default());
        apply_delta(
            &mut root,
            &[(
                vec!["general".to_string(), "default_model".to_string()],
                Some(Value::String("x".to_string())),
            )],
        );
        assert_eq!(
            root.get("general")
                .and_then(|t| t.get("default_model"))
                .and_then(|v| v.as_str()),
            Some("x")
        );
    }

    #[test]
    fn apply_delta_removes_key() {
        let mut root: Value = toml::from_str("[general]\nproject_root = \"D:/p\"\n").unwrap();
        apply_delta(
            &mut root,
            &[(
                vec!["general".to_string(), "project_root".to_string()],
                None,
            )],
        );
        assert!(root
            .get("general")
            .and_then(|t| t.get("project_root"))
            .is_none());
    }

    /// 锁的排他性：持锁期间另一个句柄必须拿不到，释放后立即可得。
    ///
    /// 用两个独立句柄（而不是两个线程）验证，因为 OS 文件锁的持有主体是句柄：
    /// 同进程不同句柄在 Windows(`LockFileEx`) / Unix(`flock`) 上都是互斥的。
    #[test]
    fn file_lock_is_exclusive_per_handle() {
        let dir = test_dir("lock");
        let path = lock_path_for(&config_path(&dir));

        let held = FileLock::acquire(&path).expect("首次加锁");
        let other = fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&path)
            .expect("打开第二个句柄");
        assert!(other.try_lock().is_err(), "锁被持有时另一个句柄不应拿到锁");

        drop(held);
        assert!(
            other.try_lock().is_ok(),
            "释放后另一个句柄应能立即拿到锁（不存在残留锁）"
        );
        let _ = other.unlock();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn commit_persists_change_and_is_reloadable() {
        let dir = test_dir("commit");
        let path = config_path(&dir);

        let (_, committed) = commit_to_path(&path, |c| {
            c.general.default_model = "deepseek-v4-pro".to_string();
            Ok(())
        })
        .expect("保存成功");

        let reloaded = SinoCodeConfig::load_from_file(&path).expect("读回配置");
        assert_eq!(reloaded.general.default_model, "deepseek-v4-pro");
        assert_eq!(
            committed.general.default_model, "deepseek-v4-pro",
            "返回给内存的配置应包含本次修改"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// 核心回归：两个窗口各自保存不同字段，谁的修改都不许丢。
    ///
    /// 复现的正是历史隐患 —— B 窗口保存时，磁盘上已有 A 刚写的字段，而 B 的历史实现
    /// 会用自己的陈旧快照整份覆盖，A 的修改就此消失。
    #[test]
    fn concurrent_windows_do_not_clobber_each_other() {
        let dir = test_dir("clobber");
        let path = config_path(&dir);

        // A 窗口：改项目根
        commit_to_path(&path, |c| {
            c.general.project_root = Some("D:/proj-a".to_string());
            Ok(())
        })
        .expect("A 保存");

        // B 窗口的基线是「A 保存前」的配置 —— 模拟它启动时拿到的快照
        let stale_baseline = SinoCodeConfig::default();
        let mut b_target = stale_baseline.clone();
        b_target.agent.max_iterations = 77;

        // 提交时锁内重读磁盘，A 的字段不在 B 的差异里，必须原样保留
        commit_delta_at(
            &path,
            || SinoCodeConfig::scope_file_value_for_write(&path),
            &stale_baseline,
            &b_target,
        )
        .expect("B 保存");

        let reloaded = SinoCodeConfig::load_from_file(&path).expect("读回配置");
        assert_eq!(
            reloaded.general.project_root.as_deref(),
            Some("D:/proj-a"),
            "B 的保存覆盖掉了 A 刚写的项目根"
        );
        assert_eq!(reloaded.agent.max_iterations, 77, "B 自己的修改必须落地");
        let _ = fs::remove_dir_all(&dir);
    }

    /// 同一字段被两个窗口先后修改时，后写者胜出（last-write-wins 只应发生在
    /// 真正冲突的字段上，而不是整份文件）
    #[test]
    fn same_field_last_write_wins() {
        let dir = test_dir("same_field");
        let path = config_path(&dir);

        commit_to_path(&path, |c| {
            c.general.default_provider = "a".to_string();
            Ok(())
        })
        .expect("先写");
        commit_to_path(&path, |c| {
            c.general.default_provider = "b".to_string();
            Ok(())
        })
        .expect("后写");

        let reloaded = SinoCodeConfig::load_from_file(&path).expect("读回配置");
        assert_eq!(reloaded.general.default_provider, "b");
        let _ = fs::remove_dir_all(&dir);
    }

    /// 修改闭包报错时必须一个字都不写
    #[test]
    fn failing_mutation_writes_nothing() {
        let dir = test_dir("failing");
        let path = config_path(&dir);
        commit_to_path(&path, |c| {
            c.general.default_model = "kept".to_string();
            Ok(())
        })
        .expect("初始保存");
        let before = fs::read_to_string(&path).expect("读文件");

        let result = commit_to_path(&path, |c| {
            c.general.default_model = "should-not-land".to_string();
            Err::<(), String>("校验失败".to_string())
        });
        assert!(result.is_err());

        let after = fs::read_to_string(&path).expect("读文件");
        assert_eq!(before, after, "闭包失败不应改动文件");
        let _ = fs::remove_dir_all(&dir);
    }

    /// 无字段变化时不写文件（避免无谓触发其他窗口的配置热重载）
    #[test]
    fn noop_mutation_does_not_touch_file() {
        let dir = test_dir("noop");
        let path = config_path(&dir);
        commit_to_path(&path, |c| {
            c.general.default_model = "m".to_string();
            Ok(())
        })
        .expect("初始保存");
        let mtime_before = fs::metadata(&path)
            .and_then(|m| m.modified())
            .expect("mtime");

        std::thread::sleep(Duration::from_millis(20));
        commit_to_path(&path, |_c| Ok(())).expect("空保存");

        let mtime_after = fs::metadata(&path)
            .and_then(|m| m.modified())
            .expect("mtime");
        assert_eq!(mtime_before, mtime_after, "无变更时不应重写文件");
        let _ = fs::remove_dir_all(&dir);
    }

    /// 环境变量覆盖是进程级全局状态，相关用例串行执行，避免互相读到对方的覆盖值。
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// 测试结束时还原环境变量（panic 也还原）。
    struct EnvGuard {
        key: &'static str,
        prev: Option<String>,
    }

    impl EnvGuard {
        fn set(key: &'static str, value: &str) -> Self {
            let prev = std::env::var(key).ok();
            std::env::set_var(key, value);
            Self { key, prev }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            match self.prev.take() {
                Some(v) => std::env::set_var(self.key, v),
                None => std::env::remove_var(self.key),
            }
        }
    }

    /// #5 回归：写盘基线只读用户级文件自身，项目级与环境变量的覆盖值不得被固化。
    ///
    /// 场景：用户级文件不存在；项目级覆盖 `default_provider`、环境变量覆盖
    /// `SINOCODE_MODEL`。UI 拿到的是合并视图，只改一个无关字段后保存。若仍以合并
    /// 结果（`load_latest`）为写盘基线，两个覆盖值会写死进用户级配置，移出项目 /
    /// 清除环境变量后也还原不回来。
    #[test]
    fn commit_does_not_persist_project_or_env_overrides_into_user_file() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = test_dir("no_freeze");
        let user_path = config_path(&dir);
        let project_path = dir.join("project.toml");
        fs::write(
            &project_path,
            "[general]\ndefault_provider = \"project-provider\"\n",
        )
        .expect("写项目级配置");

        let _env = EnvGuard::set("SINOCODE_MODEL", "env-override-model");

        // 合并视图（用户级→项目级→环境变量）是 UI/运行时看到的 before / after 基线
        let before =
            SinoCodeConfig::try_load_merged_from_paths(&[user_path.clone(), project_path.clone()])
                .expect("合并加载");
        assert_eq!(before.general.default_model, "env-override-model");
        assert_eq!(before.general.default_provider, "project-provider");

        let mut after = before.clone();
        after.agent.max_iterations = 77;
        commit_delta_at(
            &user_path,
            || SinoCodeConfig::scope_file_value_for_write(&user_path),
            &before,
            &after,
        )
        .expect("保存");

        let raw = fs::read_to_string(&user_path).expect("用户级文件应已写出");
        assert!(
            !raw.contains("env-override-model"),
            "环境变量覆盖值被固化进用户级配置"
        );
        assert!(
            !raw.contains("project-provider"),
            "项目级覆盖值被固化进用户级配置"
        );

        // 用户级文件原本不存在 → 未改动的字段应保持默认值；本次 delta 必须落地
        let defaults = SinoCodeConfig::default();
        let user_only = SinoCodeConfig::load_scope_file_without_env(&user_path);
        assert_eq!(
            user_only.general.default_model, defaults.general.default_model,
            "未修改的字段应从用户默认值（而非 env 覆盖值）起步"
        );
        assert_eq!(
            user_only.general.default_provider, defaults.general.default_provider,
            "未修改的字段应从用户默认值（而非项目级覆盖值）起步"
        );
        assert_eq!(user_only.agent.max_iterations, 77, "本次修改必须落地");

        // 移出环境变量与项目级作用域后，读取值应还原
        drop(_env);
        let restored = SinoCodeConfig::try_load_merged_from_paths(std::slice::from_ref(&user_path))
            .expect("移出作用域后读取用户级");
        assert_eq!(
            restored.general.default_model,
            defaults.general.default_model
        );
        assert_eq!(
            restored.general.default_provider,
            defaults.general.default_provider
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// 2027-01-02 审计：写盘基线不得把 core 的「仅本次运行内存迁移」值固化进用户文件。
    ///
    /// 用户显式写下历史默认 `max_low_output_iterations = 64`，加载时 core 只在内存里
    /// 迁到当前默认 16 并明确日志「未改写配置文件」。旧实现以
    /// `load_scope_file_without_env`（含迁移）为锁内重读基线，保存任意其它字段时
    /// 会把 16 整份写回，静默覆盖用户磁盘上的 64。
    #[test]
    fn commit_does_not_persist_in_memory_migrations_into_user_file() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = test_dir("no_freeze_migration");
        let user_path = config_path(&dir);
        fs::write(&user_path, "[agent]\nmax_low_output_iterations = 64\n").expect("写用户级配置");

        // UI 持有的 before/after 是内存迁移后的值（64 → 16）
        let before = SinoCodeConfig::try_load_merged_from_paths(std::slice::from_ref(&user_path))
            .expect("加载会应用内存迁移");
        assert_eq!(before.agent.max_low_output_iterations, 16);
        let mut after = before.clone();
        after.agent.max_iterations = 77;

        commit_delta_at(
            &user_path,
            || SinoCodeConfig::scope_file_value_for_write(&user_path),
            &before,
            &after,
        )
        .expect("保存");

        let raw = fs::read_to_string(&user_path).expect("读回用户级文件");
        assert!(
            raw.contains("max_low_output_iterations = 64"),
            "内存迁移值被静默写盘，覆盖了用户显式配置：{raw}"
        );
        assert!(
            raw.contains("max_iterations = 77"),
            "本次修改必须落地：{raw}"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
