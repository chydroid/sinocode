//! #10 项目文件变更通知（事件名沿用历史 `repo_map_invalidated`）
//!
//! 订阅项目根目录的文件系统变更，供前端刷新文件树 / 按需符号搜索结果。
//! 事件名是 v1.0.172 时代「repo map 索引失效」留下的 wire 契约，前端已有
//! 监听，故不重命名；但**当前并不存在 repo map / codegraph 符号索引**：
//! CodeGraph 于 v1.0.384 移除，静态 repo_map 注入于 v1.0.455 撤回。现在
//! 它是纯粹的「项目文件变了」通知，不再对应任何需要失效的索引。
//!
//! 实现要点：
//! - 由监督任务每 2s 轮询 `AppState.project_root`，根目录切换时重新挂载监听
//!  - （与配置热重载类似，避免场景切换后仍监听旧目录）
//! - 使用 notify::RecommendedWatcher（递归）监听根目录
//! - 排除 `target` / `node_modules` / `.git` / `.sinocode` / 构建目录等噪音
//! - 变化事件经 `DEBOUNCE` 静默期合并后一次性 emit `repo_map_invalidated`，
//!   载荷包含变更的相对路径、时间戳与项目根，避免变更风暴触发大量事件

use notify::{Config as NotifyConfig, Event, RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::Emitter;

use crate::AppState;

/// 变更事件合并的静默窗口：窗口期内不重复 emit，窗口结束后统一广播
const DEBOUNCE: Duration = Duration::from_millis(900);
/// 监督任务轮询 project_root 的间隔（感知项目切换）
const ROOT_POLL_INTERVAL: Duration = Duration::from_secs(2);

/// 需要排除的目录/路径片段（build 产物、依赖、版本控制、内部状态目录）
fn is_excluded(rel: &str) -> bool {
    const EXCLUDED: &[&str] = &[
        "target",
        "node_modules",
        ".git",
        ".svn",
        ".hg",
        ".sinocode",
        ".idea",
        "dist",
        "build",
        "out",
        ".cache",
        ".next",
        ".venv",
        "venv",
        "__pycache__",
    ];
    rel.split(['/', '\\']).any(|seg| EXCLUDED.contains(&seg))
}

/// 将绝对路径转换为相对于项目根的路段；越界/相对化失败时返回 None
fn to_relative(root: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(root).ok()?;
    let s = rel.to_string_lossy().replace('\\', "/");
    if s.is_empty() {
        return None;
    }
    Some(s)
}

async fn read_root(state: &Arc<AppState>) -> Option<PathBuf> {
    let g = state.project_root.read().await;
    let s = g.trim();
    if s.is_empty() || s == "." {
        None
    } else {
        Some(PathBuf::from(s.to_string()))
    }
}

/// 从事件载荷中收集相关的相对路径；事件不含相关内容则返回 None
fn collect_paths(root: &Path, ev: &Event) -> Option<Vec<String>> {
    let mut out = HashSet::new();
    for p in &ev.paths {
        let Some(rel) = to_relative(root, p) else {
            continue;
        };
        if is_excluded(&rel) {
            continue;
        }
        out.insert(rel);
    }
    if out.is_empty() {
        None
    } else {
        let mut v: Vec<String> = out.into_iter().collect();
        v.sort();
        Some(v)
    }
}

/// 对单个根目录的监听循环：递归监听 + 去抖合并 + emit 事件
async fn watch_root_task(root: PathBuf, app: tauri::AppHandle) {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<notify::Result<Event>>();
    let sender = tx;
    let mut watcher = match RecommendedWatcher::new(
        move |res: notify::Result<Event>| {
            let _ = sender.send(res);
        },
        NotifyConfig::default(),
    ) {
        Ok(w) => w,
        Err(e) => {
            tracing::warn!("repo_map 监听器创建失败: {}", e);
            return;
        }
    };
    if let Err(e) = watcher.watch(&root, RecursiveMode::Recursive) {
        tracing::warn!("repo_map 监听挂载失败（{}）: {}", root.display(), e);
        return;
    }
    tracing::info!("repo_map 索引失效监听已挂载: {}", root.display());

    let mut pending: Vec<String> = Vec::new();
    loop {
        // 阻塞等待下一条事件；期间到达的事件进入 channel 队列
        let Some(res) = rx.recv().await else {
            tracing::debug!("repo_map 监听通道关闭，退出监听任务");
            return;
        };
        let ev = match res {
            Ok(ev) => ev,
            Err(e) => {
                tracing::debug!("repo_map 忽略无关事件: {}", e);
                continue;
            }
        };
        if let Some(paths) = collect_paths(&root, &ev) {
            for p in paths {
                if !pending.contains(&p) {
                    pending.push(p);
                }
            }
        }
        // 先行消化通道内已排队的事件，合并为一批
        while let Ok(queued) = rx.try_recv() {
            if let Ok(ev) = queued {
                if let Some(paths) = collect_paths(&root, &ev) {
                    for p in paths {
                        if !pending.contains(&p) {
                            pending.push(p);
                        }
                    }
                }
            }
        }
        let started = Instant::now();
        while started.elapsed() < DEBOUNCE {
            if let Ok(Ok(ev)) = rx.try_recv() {
                if let Some(paths) = collect_paths(&root, &ev) {
                    for p in paths {
                        if !pending.contains(&p) {
                            pending.push(p);
                        }
                    }
                }
            }
            tokio::time::sleep(std::cmp::min(
                DEBOUNCE.saturating_sub(started.elapsed()),
                Duration::from_millis(50),
            ))
            .await;
        }
        if pending.is_empty() {
            continue;
        }
        let payload = serde_json::json!({
            "project_root": root.to_string_lossy().replace('\\', "/"),
            "paths": pending,
            "timestamp": chrono::Utc::now().to_rfc3339(),
        });
        let _ = app.emit("repo_map_invalidated", payload);
        tracing::debug!("repo_map_invalidated: {} 个路径", pending.len());
        pending.clear();
    }
}

/// 启动 repo_map 索引失效监督任务。
///
/// 监督任务负责感知项目根切换：根目录变化时中止旧监听子任务并挂载新监听。
/// 注意：本函数在 Tauri `.setup` 同步钩子中调用，不在 Tokio runtime guard 上下文，
/// 因此外层必须用 `tauri::async_runtime::spawn`（直接 `tokio::spawn` 会 panic）。
pub fn spawn_repo_map_watcher(app: tauri::AppHandle, state: Arc<AppState>) {
    tauri::async_runtime::spawn(async move {
        let mut current_root: Option<PathBuf> = None;
        let mut child: Option<tokio::task::JoinHandle<()>> = None;
        let mut ticker = tokio::time::interval(ROOT_POLL_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            let root = read_root(&state).await;
            if root != current_root {
                current_root = root.clone();
                if let Some(h) = child.take() {
                    h.abort();
                }
                if let Some(r) = root {
                    let app2 = app.clone();
                    child = Some(tokio::spawn(watch_root_task(r, app2)));
                }
            }
        }
    });
}
