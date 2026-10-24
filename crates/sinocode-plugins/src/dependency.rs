// =============================================================================
// SinoCode Plugins - 插件包依赖解析与递归安装
// =============================================================================
// plugin.json 的 `dependencies`（名 → 版本约束）此前有字段、零消费：装一个
// 声明了依赖的插件包，依赖不会被装，第一次使用才在运行期以「找不到技能/命令」
// 暴露。这里补上 Pi/Claude Code 的「装主包时连带装依赖」语义：
//
// - 版本约束是一张小表（`*` / `^` / `~` / `>=` / 精确），不引第三方 semver crate；
// - 递归安装带循环检测（a→b→a 跳过并告警）；
// - 已安装且版本满足 → 跳过；不满足 → 告警但不自动升级（升级是 `plugin update`
//   的职责，静默改别人的版本比缺依赖更难排查）；
// - 依赖装不上（市场不提供 / 安装失败）→ 告警后继续，**不阻断主体安装**——
//   主体已落盘，缺依赖降级为主包自己报「找不到」，比整次安装失败更可诊断。

use crate::error::PluginResult;
use crate::install_record::InstallLock;
use crate::marketplace::{
    InstalledEntry, MarketplaceClient, MarketplaceManifest, MarketplaceSkillEntry,
    MarketplaceSource, PluginManifest,
};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use tracing::{info, warn};

/// 版本约束。刻意只支持生态里最常见的五种形态；预发布后缀（`1.2.3-beta`）
/// 按 npm 语义之外的简化规则忽略——市场清单条目的 version 本身就不保证规范，
/// 为它引入完整的 semver 优先级算法收益配不上复杂度。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VersionConstraint {
    /// `*` / 空串 / `latest`：任意版本
    Any,
    /// `^1.2.3`：同主版本且不低于基准（npm 的 `^0.x` 特例同随：0.x 时锁 minor）
    Caret { major: u64, minor: u64, patch: u64 },
    /// `~1.2.3` / `~1.2`：同 major.minor 且不低于基准
    Tilde { major: u64, minor: u64, patch: u64 },
    /// `>=1.2.3`：不低于基准
    Gte { major: u64, minor: u64, patch: u64 },
    /// `1.2.3` / `1.2`：三段全等（缺段按 0 补齐）
    Exact { major: u64, minor: u64, patch: u64 },
}

/// 把 `1.2.3` / `1.2` / `v1.2.3` 解析为三段数字；预发布后缀忽略。
fn parse_version(raw: &str) -> Option<(u64, u64, u64)> {
    let nums = raw.trim().trim_start_matches(['v', 'V']);
    let base = nums.split(['-', '+']).next().unwrap_or(nums);
    let mut parts = base.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().unwrap_or("0").parse().unwrap_or(0);
    let patch = parts.next().unwrap_or("0").parse().unwrap_or(0);
    if parts.next().is_some() {
        return None; // 四段以上不是数字语义的版本
    }
    Some((major, minor, patch))
}

/// 解析约束。返回 `(约束, 是否宽松回退)`：解析不了的写法（git ref、路径、
/// 拼写错误）回退为 `Any` 并由调用方告警——市场条目的 version 常不可靠，
/// 为它硬失败会把「装个插件」变成「先学会写 semver」。
pub fn parse_constraint(raw: &str) -> (VersionConstraint, bool) {
    let raw = raw.trim();
    if raw.is_empty() || raw == "*" || raw == "latest" || raw == "x" {
        return (VersionConstraint::Any, false);
    }
    if let Some(rest) = raw.strip_prefix('^') {
        if let Some((major, minor, patch)) = parse_version(rest) {
            return (
                VersionConstraint::Caret {
                    major,
                    minor,
                    patch,
                },
                false,
            );
        }
    }
    if let Some(rest) = raw.strip_prefix('~') {
        if let Some((major, minor, patch)) = parse_version(rest) {
            return (
                VersionConstraint::Tilde {
                    major,
                    minor,
                    patch,
                },
                false,
            );
        }
    }
    if let Some(rest) = raw.strip_prefix(">=") {
        if let Some((major, minor, patch)) = parse_version(rest) {
            return (
                VersionConstraint::Gte {
                    major,
                    minor,
                    patch,
                },
                false,
            );
        }
    }
    if let Some((major, minor, patch)) = parse_version(raw) {
        return (
            VersionConstraint::Exact {
                major,
                minor,
                patch,
            },
            false,
        );
    }
    (VersionConstraint::Any, true)
}

impl VersionConstraint {
    pub fn satisfied_by(&self, version: &str) -> bool {
        let Some((major, minor, patch)) = parse_version(version) else {
            // 已装记录的版本解析不了（本地源常是 `1.0.0` 之外的自由文本）：
            // 视为满足，避免无意义重装；真缺不缺由运行期暴露。
            return true;
        };
        match *self {
            VersionConstraint::Any => true,
            VersionConstraint::Caret {
                major: b_maj,
                minor: b_min,
                patch: b_pat,
            } => {
                (major, minor, patch) >= (b_maj, b_min, b_pat)
                    && same_caret_line((major, minor), (b_maj, b_min))
            }
            VersionConstraint::Tilde {
                major: b_maj,
                minor: b_min,
                patch: b_pat,
            } => (major, minor, patch) >= (b_maj, b_min, b_pat) && (major, minor) == (b_maj, b_min),
            VersionConstraint::Gte {
                major: b_maj,
                minor: b_min,
                patch: b_pat,
            } => (major, minor, patch) >= (b_maj, b_min, b_pat),
            VersionConstraint::Exact {
                major: b_maj,
                minor: b_min,
                patch: b_pat,
            } => (major, minor, patch) == (b_maj, b_min, b_pat),
        }
    }
}

/// npm 的 `^` 兼容线：0.x 锁 minor，其余锁 major
fn same_caret_line(v: (u64, u64), base: (u64, u64)) -> bool {
    if base.0 == 0 {
        v.0 == 0 && v.1 == base.1
    } else {
        v.0 == base.0
    }
}

/// 读安装目录里 plugin.json 声明的依赖；非插件包（无清单）返回空表
fn declared_dependencies(install_dir: &Path) -> HashMap<String, String> {
    match PluginManifest::load_from_dir(install_dir) {
        Ok(Some(manifest)) => manifest.dependencies,
        Ok(None) => HashMap::new(),
        Err(e) => {
            // 损坏的清单不该挡住已成功的安装，但必须留下线索
            warn!("读取依赖声明失败（忽略依赖安装）: {}", e);
            HashMap::new()
        }
    }
}

impl MarketplaceClient {
    /// 市场安装 + 依赖解析：先按原语义安装主条目，成功后按其 plugin.json 的
    /// `dependencies` 从**同一市场**递归补装缺失依赖。
    ///
    /// 只在市场安装路径上做（`install_from_git` 没有可查依赖的市场清单）。
    /// 依赖失败不回滚主体：主体落盘是用户点名的，缺依赖降级为主包自己报错。
    pub async fn install_skill_with_dependencies(
        &self,
        source: &MarketplaceSource,
        entry: &MarketplaceSkillEntry,
        scope: &str,
        project_root: Option<&Path>,
    ) -> PluginResult<InstalledEntry> {
        let installed = self
            .install_skill(source, entry, scope, project_root)
            .await?;

        let deps = declared_dependencies(&installed.path);
        if deps.is_empty() {
            return Ok(installed);
        }

        let manifest = match self.fetch_manifest(source).await {
            Ok(m) => m,
            Err(e) => {
                warn!(
                    "拉取市场清单失败，跳过 {} 的 {} 个依赖安装: {}",
                    installed.name,
                    deps.len(),
                    e
                );
                return Ok(installed);
            }
        };
        // visiting 是当前递归链（循环检测），done 是已处理完的（含跳过）
        let mut state = DependencyWalk {
            chain: HashSet::from([installed.name.clone()]),
            done: HashSet::new(),
        };
        state
            .install_missing(self, source, &manifest, &deps, scope, project_root)
            .await;
        Ok(installed)
    }
}

/// 一次依赖走查的进度状态
struct DependencyWalk {
    /// 当前递归链上的名字（进入 push、退出 pop）——a→b→a 在这里被截断
    chain: HashSet<String>,
    /// 已处理完成（装好或决定跳过）的名字，跨分支共享，避免重复处理
    done: HashSet<String>,
}

impl DependencyWalk {
    async fn install_missing(
        &mut self,
        client: &MarketplaceClient,
        source: &MarketplaceSource,
        manifest: &MarketplaceManifest,
        deps: &HashMap<String, String>,
        scope: &str,
        project_root: Option<&Path>,
    ) {
        // async fn 不能直接递归，标准做法是 body 挪进 boxed future
        Box::pin(Self::install_missing_inner(
            self,
            client,
            source,
            manifest,
            deps,
            scope,
            project_root,
        ))
        .await
    }

    async fn install_missing_inner(
        &mut self,
        client: &MarketplaceClient,
        source: &MarketplaceSource,
        manifest: &MarketplaceManifest,
        deps: &HashMap<String, String>,
        scope: &str,
        project_root: Option<&Path>,
    ) {
        for (name, raw_constraint) in deps {
            if self.chain.contains(name) {
                warn!("依赖环: {} ↔ {}，跳过重复安装", name, name);
                continue;
            }
            if !self.done.insert(name.clone()) {
                continue; // 另一个分支已经处理过
            }

            let (constraint, loose) = parse_constraint(raw_constraint);
            if loose {
                warn!(
                    "依赖 '{}' 的版本约束 {:?} 无法解析，按任意版本处理",
                    name, raw_constraint
                );
            }

            // 已安装：满足即跳过；不满足告警但不自动升级（update 的职责）
            let lock = match InstallLock::load(scope, project_root).await {
                Ok(lock) => lock,
                Err(e) => {
                    warn!("读取安装记录失败，按未安装处理 {}: {}", name, e);
                    InstallLock::default()
                }
            };
            if let Some(record) = lock.find_by_name(name) {
                match record.version.as_deref() {
                    Some(v) if !constraint.satisfied_by(v) => {
                        warn!(
                            "已安装的 {} v{} 不满足约束 {:?}，不自动升级（用 plugin update 手动处理）",
                            name, v, raw_constraint
                        );
                    }
                    _ => info!("依赖 {} 已安装且满足约束，跳过", name),
                }
                continue;
            }

            let Some(dep_entry) = manifest.skills.iter().find(|s| &s.name == name) else {
                warn!(
                    "市场 '{}' 不提供依赖 '{}'（plugin.json 声明了它），主包可能缺功能",
                    source.name, name
                );
                continue;
            };

            info!("安装依赖: {} v{}", dep_entry.name, dep_entry.version);
            match client
                .install_skill(source, dep_entry, scope, project_root)
                .await
            {
                Ok(dep_installed) => {
                    // 依赖自己的依赖也要走（DFS：链上进出，环被截断）
                    self.chain.insert(dep_installed.name.clone());
                    let sub_deps = declared_dependencies(&dep_installed.path);
                    if !sub_deps.is_empty() {
                        self.install_missing(
                            client,
                            source,
                            manifest,
                            &sub_deps,
                            scope,
                            project_root,
                        )
                        .await;
                    }
                    self.chain.remove(&dep_installed.name);
                }
                Err(e) => {
                    warn!("依赖 {} 安装失败（不阻断主体）: {}", name, e);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constraint_table() {
        let cases: &[(&str, &str, bool)] = &[
            // 任意
            ("*", "0.0.1", true),
            ("latest", "9.9.9", true),
            ("", "1.0.0", true),
            // caret：同 major 且不低于
            ("^1.2.3", "1.2.3", true),
            ("^1.2.3", "1.9.0", true),
            ("^1.2.3", "2.0.0", false),
            ("^1.2.3", "1.2.2", false),
            // npm 的 ^0.x 特例：锁 minor
            ("^0.2.3", "0.2.9", true),
            ("^0.2.3", "0.3.0", false),
            // tilde：同 minor
            ("~1.2.3", "1.2.4", true),
            ("~1.2.3", "1.3.0", false),
            ("~1.2", "1.2.9", true),
            // gte
            (">=1.0.0", "1.0.0", true),
            (">=1.0.0", "0.9.9", false),
            (">=1.0.0", "3.0.0", true),
            // 精确（缺段补 0；预发布后缀忽略）
            ("1.2.3", "1.2.3", true),
            ("1.2.3", "1.2.4", false),
            ("1.2", "1.2.0", true),
            ("v1.2.3", "1.2.3", true),
            ("1.2.3-beta.1", "1.2.3", true),
        ];
        for (raw, version, expect) in cases {
            let (c, loose) = parse_constraint(raw);
            assert!(!loose, "「{}」应被精确解析", raw);
            assert_eq!(
                c.satisfied_by(version),
                *expect,
                "「{}」对 {} 判定错误",
                raw,
                version
            );
        }
    }

    #[test]
    fn unparsable_constraint_falls_back_to_any() {
        let (c, loose) = parse_constraint("some-git-ref-abc123");
        assert!(loose, "非 semver 写法应标记宽松回退");
        assert_eq!(c, VersionConstraint::Any);
        assert!(c.satisfied_by("0.0.1"));

        // 记录里的自由文本版本也按「视为满足」处理，不触发重装
        let (c, _) = parse_constraint("^1.0.0");
        assert!(c.satisfied_by("自定义版本"), "解析不了的已装版本视为满足");
    }
}
