// =============================================================================
// SinoCode Plugins - 安装记录（可复现安装的取证面）
// =============================================================================
//
// 【要解决的问题】装完之后，系统里没有任何地方记录「这个目录是从哪个仓库、哪个
// 分支、哪个提交来的」。`InstalledEntry` 只有 name/kind/path，市场清单里的
// version 是「条目声明值」而不是实际内容版本。于是：
// - 插件出问题，无法回答「装的到底是哪一版」；
// - `plugin update` 只能「卸载 + 重装」，中间有一个目录不存在的窗口，装坏了
//   也退不回去；
// - 换机器 / 重装时无法复现出同一份内容。
//
// 【本模块的形态】每个作用域（user / project）一个 `<scope base>/plugins.lock.json`，
// 记录 `{name, kind, path, origin, version, commit, previous_commit, installed_at}`。
// 写入走 `sinocode_tools::atomic_write_file`，读入对坏文件宽容（warn + 空表），
// 因为**记录缺失只该让诊断变弱，不该让安装/列出直接失败**。
//
// 【为什么 previous_commit 只留一层】回滚的实现方式是「按记录的 commit 重新抓取」，
// 不是在本地留副本——留副本要么占双份磁盘，要么得引入版本目录与 GC。留一层
// 足以覆盖真实事故形态：「刚更新完坏了，退回上一版」。更早的历史属于 git 本身。
//
// 【与 compat.rs 加载链的关系】加载（`load_installed_plugins`）不看这个文件，
// 磁盘上有什么就加载什么；记录只服务诊断、更新与回滚。这样即使锁文件损坏，
// 已安装的插件依然可用。
// =============================================================================

use crate::error::{PluginError, PluginResult};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tracing::warn;

/// 锁文件名（放在作用域根目录，与 `skills/`、`plugins/` 平级）
pub const LOCK_FILE_NAME: &str = "plugins.lock.json";

/// 记录的资源类型
///
/// 独立定义而不是复用 `marketplace::InstalledKind`：那个类型是安装 API 的返回值，
/// 没有 serde 实现，也不该为了落盘格式被序列化端绑住。二者用 [`From`] 转换。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordKind {
    Plugin,
    Skill,
}

impl RecordKind {
    /// 面向用户的标签
    pub fn label(self) -> &'static str {
        match self {
            Self::Plugin => "插件包",
            Self::Skill => "技能",
        }
    }
}

/// 来源。落盘用带 `type` 标签的 JSON，便于人工阅读与后续加变体。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum InstallOrigin {
    /// `plugin install --git <url>`：仓库 + 克隆时的分支 + 仓库内子路径
    ///
    /// `entry_path` 对三种来源都存在，因为「装的是仓库里的哪个目录」是复现安装的
    /// 必要条件——集合仓库根目录与 `skills/foo/` 装出来的东西完全不同。
    Git {
        url: String,
        #[serde(default)]
        branch: Option<String>,
        #[serde(default)]
        entry_path: String,
    },
    /// 市场条目安装：额外记住市场名与清单里的 `entry.path`
    Marketplace {
        source: String,
        url: String,
        #[serde(default)]
        branch: Option<String>,
        #[serde(default)]
        entry_path: String,
    },
    /// 本地目录安装（`--path` 与 local 市场源）。
    ///
    /// 没有可抓取的 URL（`url()` 返回 None）：update 是「从 path 再复制一次」，
    /// rollback 明确拒绝。
    Local {
        path: PathBuf,
        #[serde(default)]
        marketplace: Option<String>,
        #[serde(default)]
        entry_path: String,
    },
}

impl InstallOrigin {
    /// 可用于重新抓取的仓库地址；本地源返回 None
    pub fn url(&self) -> Option<&str> {
        match self {
            Self::Git { url, .. } | Self::Marketplace { url, .. } => Some(url),
            Self::Local { .. } => None,
        }
    }

    /// 克隆时使用的分支（未指定则为远端默认分支，记录为 None）
    pub fn branch(&self) -> Option<&str> {
        match self {
            Self::Git { branch, .. } | Self::Marketplace { branch, .. } => branch.as_deref(),
            Self::Local { .. } => None,
        }
    }

    /// 仓库内子路径（相对克隆根目录）；本地源是绝对安装来源路径之外的相对段
    pub fn entry_path(&self) -> &str {
        match self {
            Self::Git { entry_path, .. }
            | Self::Marketplace { entry_path, .. }
            | Self::Local { entry_path, .. } => entry_path,
        }
    }

    /// 本地源路径；非本地源返回 None
    pub fn local_path(&self) -> Option<&Path> {
        match self {
            Self::Local { path, .. } => Some(path),
            _ => None,
        }
    }

    /// 一行来源描述，供 `plugin list` 与诊断使用
    pub fn label(&self) -> String {
        match self {
            Self::Git {
                url,
                branch,
                entry_path,
            } => {
                let mut s = match branch {
                    Some(b) => format!("git {} ({})", url, b),
                    None => format!("git {}", url),
                };
                push_entry_path(&mut s, entry_path);
                s
            }
            Self::Marketplace {
                source,
                url,
                branch,
                entry_path,
            } => {
                let mut s = format!("市场 {} @ {}", source, url);
                if let Some(b) = branch {
                    s.push_str(&format!(" ({})", b));
                }
                push_entry_path(&mut s, entry_path);
                s
            }
            Self::Local {
                path,
                marketplace,
                entry_path,
            } => {
                let mut s = match marketplace {
                    Some(m) => format!("本地市场 {} @ {}", m, path.display()),
                    None => format!("本地 {}", path.display()),
                };
                push_entry_path(&mut s, entry_path);
                s
            }
        }
    }
}

fn push_entry_path(s: &mut String, entry_path: &str) {
    if !entry_path.is_empty() {
        s.push_str(&format!(" :{}", entry_path));
    }
}

/// 一条安装记录
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InstallRecord {
    /// 安装名（插件包取 plugin.json 的 name，技能取目录名）
    pub name: String,
    pub kind: RecordKind,
    /// 落盘目录（绝对路径）
    pub path: PathBuf,
    pub origin: InstallOrigin,
    /// plugin.json / 市场清单里声明的版本
    #[serde(default)]
    pub version: Option<String>,
    /// 实际内容的提交号（`git rev-parse HEAD`）；本地源与抓取失败时为 None
    #[serde(default)]
    pub commit: Option<String>,
    /// 上一次安装所用的提交号，`plugin rollback` 的目标
    #[serde(default)]
    pub previous_commit: Option<String>,
    /// 本次安装写入时间（RFC3339，UTC）
    pub installed_at: String,
}

impl InstallRecord {
    fn key(&self) -> (RecordKind, &str) {
        (self.kind, self.name.as_str())
    }

    /// 提交号的短形式（`plugin list` 用），无提交号时给出原因占位
    pub fn short_commit(&self) -> String {
        match &self.commit {
            Some(c) => short_sha(c),
            None => "-".to_string(),
        }
    }

    /// 一行人类可读的安装来源说明
    pub fn describe(&self) -> String {
        let mut s = format!(
            "{} v{} @ {}",
            self.origin.label(),
            self.version.as_deref().unwrap_or("?"),
            self.short_commit()
        );
        if let Some(prev) = &self.previous_commit {
            s.push_str(&format!("（上一版 {}）", short_sha(prev)));
        }
        s
    }
}

/// git 风格的短提交号；按字符截取，避免非 ASCII 输入在字节边界 panic
fn short_sha(sha: &str) -> String {
    sha.chars().take(7).collect()
}

/// 一个作用域的锁文件内容
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct InstallLock {
    #[serde(default)]
    pub records: Vec<InstallRecord>,
}

impl InstallLock {
    /// 锁文件路径：`~/.sinocode/plugins.lock.json` 或 `<project>/.sinocode/plugins.lock.json`
    pub fn path_for(scope: &str, project_root: Option<&Path>) -> PluginResult<PathBuf> {
        Ok(scope_base(scope, project_root)?.join(LOCK_FILE_NAME))
    }

    /// 读取锁文件。
    ///
    /// 文件不存在 → 空表；解析失败 → warn + 空表。调用方（安装/列出/更新）
    /// 都不该因为取证数据读不出来而停摆。
    pub async fn load(scope: &str, project_root: Option<&Path>) -> PluginResult<Self> {
        let path = Self::path_for(scope, project_root)?;
        let content = match tokio::fs::read_to_string(&path).await {
            Ok(c) => c,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => {
                warn!("读取安装记录失败 {:?}: {}", path, e);
                return Ok(Self::default());
            }
        };
        match serde_json::from_str(&content) {
            Ok(lock) => Ok(lock),
            Err(e) => {
                warn!("安装记录格式非法 {:?}: {}（按空记录处理）", path, e);
                Ok(Self::default())
            }
        }
    }

    /// 原子写回
    pub async fn save(&self, scope: &str, project_root: Option<&Path>) -> PluginResult<()> {
        let path = Self::path_for(scope, project_root)?;
        let content = serde_json::to_string_pretty(self)
            .map_err(|e| PluginError::Other(format!("序列化安装记录失败: {}", e)))?;
        sinocode_tools::atomic_write_file(&path, content.as_bytes())
            .await
            .map_err(|e| PluginError::Other(format!("写入安装记录失败 {:?}: {}", path, e)))
    }

    pub fn find(&self, kind: RecordKind, name: &str) -> Option<&InstallRecord> {
        self.records.iter().find(|r| r.key() == (kind, name))
    }

    /// 按名字查找，忽略类型。
    ///
    /// 卸载/更新/回滚的调用方只有名字；同名跨 plugins/ 与 skills/ 两种记录时
    /// 优先返回插件包（与 `handle_plugin_uninstall` 的既有优先级一致）。
    pub fn find_by_name(&self, name: &str) -> Option<&InstallRecord> {
        self.find(RecordKind::Plugin, name)
            .or_else(|| self.find(RecordKind::Skill, name))
    }

    /// 同 (kind, name) 覆盖，否则追加
    pub fn upsert(&mut self, record: InstallRecord) {
        let key = record.key();
        if let Some(slot) = self.records.iter_mut().position(|r| r.key() == key) {
            self.records[slot] = record;
        } else {
            self.records.push(record);
        }
    }

    /// 删除某个安装名下**所有类型**的记录，返回删除条数。
    ///
    /// 卸载时调用方只知道名字，不知道该名字落在 plugins/ 还是 skills/，
    /// 因此这里不按 kind 过滤——残留记录会让 `plugin list` 指向已删除的目录。
    pub fn remove_by_name(&mut self, name: &str) -> usize {
        let before = self.records.len();
        self.records.retain(|r| r.name != name);
        before - self.records.len()
    }

    /// 只删除该安装名下落盘目录已不存在的记录，返回删除条数。
    ///
    /// GUI 卸载还会搜 `.claude/`、`commands/` 等历史目录，删掉的未必是锁文件
    /// 记录的那一份；用「路径还在就保留」判定，避免误删另一目录树里仍有效的记录。
    pub fn remove_dangling(&mut self, name: &str) -> usize {
        let before = self.records.len();
        self.records
            .retain(|r| !(r.name == name && !r.path.exists()));
        before - self.records.len()
    }

    /// 记录一次安装，并把被覆盖记录的 `commit` 结转成 `previous_commit`
    pub fn record_install(&mut self, mut record: InstallRecord) {
        if record.previous_commit.is_none() {
            record.previous_commit = self
                .find(record.kind, &record.name)
                .and_then(|old| old.commit.clone());
        }
        self.upsert(record);
    }
}

/// 作用域根目录：`~/.sinocode` 或 `<project>/.sinocode`
///
/// 与 `marketplace::get_install_dir` / `get_plugin_install_dir` 同源，
/// 三者必须对同一个 scope 给出同一个 base，否则锁文件与内容会分家。
pub fn scope_base(scope: &str, project_root: Option<&Path>) -> PluginResult<PathBuf> {
    match scope {
        "user" => {
            let home = dirs::home_dir()
                .ok_or_else(|| PluginError::Other("无法获取用户主目录".to_string()))?;
            Ok(home.join(".sinocode"))
        }
        "project" => {
            let root =
                project_root.ok_or_else(|| PluginError::Other("项目根目录未指定".to_string()))?;
            Ok(root.join(".sinocode"))
        }
        other => Err(PluginError::Other(format!(
            "无效的作用域: {}（支持 user / project）",
            other
        ))),
    }
}

/// 当前 UTC 时间（RFC3339），与 `MarketplaceConfig` 的时间戳格式一致
pub fn now_iso8601() -> String {
    Utc::now().to_rfc3339()
}

// =============================================================================
// 单元测试
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn record(name: &str, kind: RecordKind, commit: Option<&str>) -> InstallRecord {
        InstallRecord {
            name: name.to_string(),
            kind,
            path: PathBuf::from("/tmp/x").join(name),
            origin: InstallOrigin::Git {
                url: "https://example.com/a/b.git".to_string(),
                branch: Some("main".to_string()),
                entry_path: String::new(),
            },
            version: Some("1.2.3".to_string()),
            commit: commit.map(|c| c.to_string()),
            previous_commit: None,
            installed_at: now_iso8601(),
        }
    }

    #[test]
    fn scope_base_and_lock_path() {
        let project = PathBuf::from("/work/proj");
        assert_eq!(
            InstallLock::path_for("project", Some(&project)).unwrap(),
            project.join(".sinocode").join(LOCK_FILE_NAME)
        );
        assert_eq!(
            scope_base("project", Some(&project)).unwrap(),
            project.join(".sinocode")
        );
        // 无效作用域必须报错，而不是悄悄写到某个地方
        assert!(InstallLock::path_for("global", Some(&project)).is_err());
        assert!(InstallLock::path_for("project", None).is_err());
    }

    #[test]
    fn upsert_replaces_same_kind_and_name_only() {
        let mut lock = InstallLock::default();
        lock.upsert(record("dup", RecordKind::Skill, Some("aaa")));
        lock.upsert(record("dup", RecordKind::Plugin, Some("bbb")));
        lock.upsert(record("dup", RecordKind::Skill, Some("ccc")));
        assert_eq!(lock.records.len(), 2, "同名不同类型的两条记录都要留下");
        assert_eq!(
            lock.find(RecordKind::Skill, "dup")
                .unwrap()
                .commit
                .as_deref(),
            Some("ccc")
        );
        assert_eq!(
            lock.find(RecordKind::Plugin, "dup")
                .unwrap()
                .commit
                .as_deref(),
            Some("bbb")
        );
    }

    /// 更新安装必须把旧提交结转成回滚目标，否则 `rollback` 无处可退
    #[test]
    fn record_install_carries_forward_previous_commit() {
        let mut lock = InstallLock::default();
        lock.record_install(record("tdd", RecordKind::Skill, Some("old-commit")));
        lock.record_install(record("tdd", RecordKind::Skill, Some("new-commit")));
        let r = lock.find(RecordKind::Skill, "tdd").unwrap();
        assert_eq!(r.commit.as_deref(), Some("new-commit"));
        assert_eq!(r.previous_commit.as_deref(), Some("old-commit"));
        assert!(r.describe().contains("上一版 old-com"));

        // 显式带上 previous（回滚安装本身）时不被覆盖
        let mut rollback = record("tdd", RecordKind::Skill, Some("old-commit"));
        rollback.previous_commit = Some("new-commit".to_string());
        lock.record_install(rollback);
        let r = lock.find(RecordKind::Skill, "tdd").unwrap();
        assert_eq!(r.previous_commit.as_deref(), Some("new-commit"));
    }

    #[test]
    fn remove_by_name_clears_both_kinds() {
        let mut lock = InstallLock::default();
        lock.upsert(record("x", RecordKind::Skill, None));
        lock.upsert(record("x", RecordKind::Plugin, None));
        lock.upsert(record("y", RecordKind::Skill, None));
        assert_eq!(lock.remove_by_name("x"), 2);
        assert_eq!(lock.records.len(), 1);
        assert_eq!(lock.remove_by_name("not-there"), 0);
    }

    /// 卸载只删了自己搜到的那一份目录；磁盘上仍在的同名记录必须保留
    #[test]
    fn remove_dangling_keeps_records_whose_dir_survives() {
        let dir = tempfile::tempdir().unwrap();
        let mut lock = InstallLock::default();
        let mut alive = record("x", RecordKind::Skill, None);
        alive.path = dir.path().to_path_buf();
        lock.upsert(alive);
        lock.upsert(record("x", RecordKind::Plugin, None));
        lock.upsert(record("y", RecordKind::Skill, None));
        assert_eq!(lock.remove_dangling("x"), 1);
        assert_eq!(lock.records.len(), 2);
        assert_eq!(lock.find_by_name("x").unwrap().kind, RecordKind::Skill);
    }

    #[tokio::test]
    async fn load_missing_file_is_empty_not_error() {
        let dir = tempfile::tempdir().unwrap();
        let lock = InstallLock::load("project", Some(dir.path()))
            .await
            .unwrap();
        assert!(lock.records.is_empty());
    }

    /// 坏记录只该让诊断变弱：warn + 空表，安装与列出照常进行
    #[tokio::test]
    async fn load_corrupt_file_degrades_to_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = InstallLock::path_for("project", Some(dir.path())).unwrap();
        tokio::fs::create_dir_all(path.parent().unwrap())
            .await
            .unwrap();
        tokio::fs::write(&path, b"{ not json").await.unwrap();
        let lock = InstallLock::load("project", Some(dir.path()))
            .await
            .unwrap();
        assert!(lock.records.is_empty());
    }

    #[tokio::test]
    async fn save_then_load_round_trips_all_origins() {
        let dir = tempfile::tempdir().unwrap();
        let mut lock = InstallLock::default();
        lock.upsert(record("a", RecordKind::Plugin, Some("deadbeef")));
        lock.upsert(InstallRecord {
            origin: InstallOrigin::Marketplace {
                source: "official".to_string(),
                url: "https://example.com/coll.git".to_string(),
                branch: Some("main".to_string()),
                entry_path: "skills/tdd".to_string(),
            },
            ..record("b", RecordKind::Skill, None)
        });
        lock.upsert(InstallRecord {
            origin: InstallOrigin::Local {
                path: PathBuf::from("/home/me/src/demo"),
                marketplace: None,
                entry_path: String::new(),
            },
            ..record("c", RecordKind::Skill, None)
        });
        lock.save("project", Some(dir.path())).await.unwrap();

        let loaded = InstallLock::load("project", Some(dir.path()))
            .await
            .unwrap();
        assert_eq!(loaded, lock, "落盘后应逐字段还原");
        assert_eq!(
            loaded.find(RecordKind::Skill, "b").unwrap().origin.url(),
            Some("https://example.com/coll.git")
        );
        assert!(loaded
            .find(RecordKind::Skill, "c")
            .unwrap()
            .origin
            .label()
            .contains("本地"));
        // 锁文件写在作用域根，不与 skills/ plugins/ 目录混在一起
        assert!(path_of(dir.path()).exists());
    }

    fn path_of(root: &Path) -> PathBuf {
        root.join(".sinocode").join(LOCK_FILE_NAME)
    }

    /// 回滚需要「仓库 + 仓库内子路径 + 提交号」三者齐备，缺子路径就会装错目录
    #[test]
    fn origin_accessors_expose_refetch_inputs() {
        let sub = InstallRecord {
            origin: InstallOrigin::Git {
                url: "https://example.com/coll.git".to_string(),
                branch: None,
                entry_path: "skills/tdd".to_string(),
            },
            ..record("tdd", RecordKind::Skill, Some("abcdef1234567"))
        };
        assert_eq!(sub.origin.url(), Some("https://example.com/coll.git"));
        assert_eq!(sub.origin.branch(), None);
        assert_eq!(sub.origin.entry_path(), "skills/tdd");
        assert_eq!(sub.origin.local_path(), None);
        assert!(sub.origin.label().contains(":skills/tdd"));

        let local = InstallRecord {
            origin: InstallOrigin::Local {
                path: PathBuf::from("/home/me/src/demo"),
                marketplace: None,
                entry_path: String::new(),
            },
            ..record("demo", RecordKind::Skill, None)
        };
        assert!(local.origin.url().is_none(), "本地源不可重新抓取");
        assert_eq!(
            local.origin.local_path(),
            Some(Path::new("/home/me/src/demo"))
        );
    }

    #[test]
    fn find_by_name_prefers_plugin_record() {
        let mut lock = InstallLock::default();
        lock.upsert(record("dup", RecordKind::Skill, Some("skill-commit")));
        lock.upsert(record("dup", RecordKind::Plugin, Some("plugin-commit")));
        assert_eq!(
            lock.find_by_name("dup").unwrap().commit.as_deref(),
            Some("plugin-commit")
        );
        assert_eq!(lock.find_by_name("missing").map(|r| r.name.as_str()), None);
    }

    #[test]
    fn short_commit_handles_missing_and_short_values() {
        assert_eq!(
            record("a", RecordKind::Skill, Some("0123456789")).short_commit(),
            "0123456"
        );
        assert_eq!(
            record("a", RecordKind::Skill, Some("abc")).short_commit(),
            "abc"
        );
        assert_eq!(record("a", RecordKind::Skill, None).short_commit(), "-");
    }
}
