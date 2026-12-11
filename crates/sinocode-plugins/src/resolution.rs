// =============================================================================
// SinoCode Plugins - 资源解析层（来源 / 优先级 / 冲突诊断）
// =============================================================================
//
// 【要解决的问题】同名 skill / command / hook / rule / subagent 从多个目录加载时，
// 谁生效完全取决于 `Vec` 的 push 顺序，而规则散在五处手写 retain 里：
// - skills/subagents/commands 各有一段「先加载者优先」；
// - hooks 只在「项目 vs 全局」这一步去重，插件包里的同名 hook 直接漏网；
// - rules **从来没去重**，同名规则文件会被重复注入上下文。
// 更糟的是这一切都是静默的：用户看到技能列表里两条同名项，或改了 `~/.sinocode`
// 里的配置却不生效，没有任何地方告诉他「被谁盖掉了」。
//
// 【本模块的形态】把「来源」变成显式的值，把「谁赢」变成一条可读的规则：
// `ResourceSource::classify()` 从加载目录判定来源 → 每条资源带着来源进入
// `resolve_sourced()` → 按 rank 稳定去重，被盖掉的项汇总成 `Conflict`，
// 供上层 `warn!` 与 `plugin list` 复用。
//
// 【rank 的取值刻意复刻现状】项目 `.sinocode` > 项目 `.claude` > 用户 `.sinocode`
// > 用户 `.claude` > 项目插件包 > 用户插件包。这不是「理想顺序」——插件包里的
// 资源排在散放的 skills 之后未必合理，但**先不改判定，只让它可见**：调整顺序
// 应当是一次有意的、单独说清楚的变更，而不是重构的副产品。
//
// 【未覆盖的来源】宿主扩展（`.sinocode/extensions`，走 `extensions.rs`）与
// settings.json 里的 hooks（走 `runtime.rs`）不经过 `ClaudeCodePlugin`，
// 仍然各自为政；接线它们需要先统一注册入口，属于下一步。
// =============================================================================

use std::collections::{hash_map::Entry, HashMap};
use std::path::{Component, Path};

/// 资源的点目录归属：SinoCode 自有目录与各生态兼容目录。
///
/// 技能（SKILL.md / 扁平 .md + name/description frontmatter）是 Claude Code /
/// Codex / DeepSeek Harness / Pi 的公共原语，因此把四生态的技能根目录都纳入
/// 发现范围；新增生态时加一个变体，`rank()` 与 `label()` 会强制你把它放进
/// 优先级与诊断里。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DotDir {
    Sinocode,
    Claude,
    /// OpenAI Codex：`~/.codex/skills`、`<repo>/.codex/skills`
    Codex,
    /// DeepSeek Harness：`.dsh/skills`（项目/用户）
    Dsh,
    /// 跨生态约定目录 `.agents/skills`（DSH 亦扫描）
    Agents,
    /// Pi（earendil-works/pi）：`.pi/skills/<name>.md` 扁平技能
    Pi,
}

impl DotDir {
    /// 全部生态目录，按「自有 → Claude → Codex → DSH → Agents → Pi」优先级排列。
    /// 发现/兜底扫描统一迭代它，避免各处硬编码目录列表漂移。
    pub const ALL: [DotDir; 6] = [
        DotDir::Sinocode,
        DotDir::Claude,
        DotDir::Codex,
        DotDir::Dsh,
        DotDir::Agents,
        DotDir::Pi,
    ];

    fn from_segment(s: &str) -> Option<Self> {
        match s {
            ".sinocode" => Some(Self::Sinocode),
            ".claude" => Some(Self::Claude),
            ".codex" => Some(Self::Codex),
            ".dsh" => Some(Self::Dsh),
            ".agents" => Some(Self::Agents),
            ".pi" => Some(Self::Pi),
            _ => None,
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Sinocode => ".sinocode",
            Self::Claude => ".claude",
            Self::Codex => ".codex",
            Self::Dsh => ".dsh",
            Self::Agents => ".agents",
            Self::Pi => ".pi",
        }
    }
}

/// 资源来源。`rank` 越小优先级越高。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub enum ResourceSource {
    /// `<project>/.sinocode`、`<project>/.claude`（不含 `plugins/` 下的独立包）
    Project(DotDir),
    /// `~/.sinocode`、`~/.claude` 下散放的资源
    User(DotDir),
    /// 项目级插件包 `<project>/.{sinocode,claude}/plugins/<package>/...`
    ProjectPackage { dot: DotDir, package: String },
    /// 用户级插件包 `~/.{sinocode,claude}/plugins/<package>/...`
    UserPackage { dot: DotDir, package: String },
    /// 来源未知：内存里构造的插件（测试与调用方自建），未盖戳
    #[default]
    Unknown,
}

/// 来源所属的作用域根（项目 / 用户），用于从相对路径归类
#[derive(Debug, Clone, Copy)]
enum Scope {
    Project,
    User,
}

impl ResourceSource {
    /// 优先级序号（越小越优先）。
    ///
    /// 刻意复刻 `load_all()` 原先「谁先 push 谁赢」的实际效果，见文件头说明。
    pub fn rank(&self) -> u8 {
        match self {
            Self::Project(DotDir::Sinocode) => 0,
            Self::Project(DotDir::Claude) => 1,
            Self::Project(DotDir::Codex) => 2,
            Self::Project(DotDir::Dsh) => 3,
            Self::Project(DotDir::Agents) => 4,
            Self::Project(DotDir::Pi) => 5,
            Self::User(DotDir::Sinocode) => 6,
            Self::User(DotDir::Claude) => 7,
            Self::User(DotDir::Codex) => 8,
            Self::User(DotDir::Dsh) => 9,
            Self::User(DotDir::Agents) => 10,
            Self::User(DotDir::Pi) => 11,
            Self::ProjectPackage { .. } => 12,
            Self::UserPackage { .. } => 13,
            // 与已盖戳的项比较时排最后；全为 Unknown（测试场景）时按加载顺序，
            // 与旧的「先加载者优先」一致。
            Self::Unknown => 14,
        }
    }

    /// 面向用户的来源标签（出现在冲突告警与 `plugin list` 里）
    pub fn label(&self) -> String {
        match self {
            Self::Project(dot) => format!("项目 {}", dot.as_str()),
            Self::User(dot) => format!("用户 {}", dot.as_str()),
            Self::ProjectPackage { dot, package } => {
                format!("项目插件包 {}（{}）", package, dot.as_str())
            }
            Self::UserPackage { dot, package } => {
                format!("用户插件包 {}（{}）", package, dot.as_str())
            }
            Self::Unknown => "未知来源".to_string(),
        }
    }

    /// 从加载路径判定来源。
    ///
    /// 只做**词法**比较（不碰文件系统）：本仓库里这些路径都由 `project_root` /
    /// `home_dir` join 出来，词法前缀即同源；一旦 canonicalize，符号链接与
    /// `\\?\` 前缀反而会把同源路径判成不同源。归不进任何一类时返回 `Unknown`，
    /// 调用方仍得到「按加载顺序」的旧行为。
    pub fn classify(path: &Path, project_root: &Path, home: Option<&Path>) -> Self {
        if let Some(rel) = strip_lexical(project_root, path) {
            return Self::from_relpath(Scope::Project, &rel);
        }
        if let Some(home) = home {
            if let Some(rel) = strip_lexical(home, path) {
                return Self::from_relpath(Scope::User, &rel);
            }
        }
        ResourceSource::Unknown
    }

    fn from_relpath(scope: Scope, rel: &[String]) -> ResourceSource {
        // rel 形如 [""]（就是根本身）/ [".sinocode"] / [".claude","skills","x"]
        //        / [".sinocode","plugins","pkg","skills"]
        let Some(dot) = rel.first().and_then(|s| DotDir::from_segment(s)) else {
            return ResourceSource::Unknown;
        };
        if rel.get(1).map(|s| s.as_str()) == Some("plugins") {
            let package = rel
                .get(2)
                .cloned()
                .unwrap_or_else(|| "(未命名包)".to_string());
            return match scope {
                Scope::Project => ResourceSource::ProjectPackage { dot, package },
                Scope::User => ResourceSource::UserPackage { dot, package },
            };
        }
        match scope {
            Scope::Project => ResourceSource::Project(dot),
            Scope::User => ResourceSource::User(dot),
        }
    }
}

/// 词法前缀剥离：忽略 `.`/`..` 之类非 Normal 段，Windows 上大小写不敏感。
///
/// `std::path::Path::strip_prefix` 在 Windows 上大小写敏感，而 `project_root`
/// 可能来自用户手输或 `dirs` 返回，与实际使用的大小写不同（`d:\` vs `D:\`）——
/// 那样会把同源路径误判成 `Unknown`，静默退回旧行为，比报错更难查。
/// 返回 `None` 表示 `child` 不在 `base` 之下；`Some(vec)` 为剩余段（小写化）。
fn strip_lexical(base: &Path, child: &Path) -> Option<Vec<String>> {
    // 保留 Prefix/RootDir：若只比较 Normal 段，Windows 的 `C:\proj` 与
    // `D:\proj`、Unix 的 `/a/proj` 与 `/b/proj` 会被误判为同源。
    // `.`/`..` 仍按词法忽略（调用方传入的路径来自扫描结果，不含这些段）。
    let norm = |c: Component<'_>| match c {
        Component::Prefix(p) => Some(format!(
            "prefix:{}",
            p.as_os_str().to_string_lossy().to_lowercase()
        )),
        Component::RootDir => Some("root".to_string()),
        Component::Normal(s) => s.to_str().map(|t| t.to_lowercase()),
        _ => None,
    };
    let base_segs: Vec<String> = base.components().filter_map(&norm).collect();
    let child_segs: Vec<String> = child.components().filter_map(&norm).collect();
    if child_segs.len() < base_segs.len() || child_segs[..base_segs.len()] != base_segs[..] {
        return None;
    }
    Some(child_segs[base_segs.len()..].to_vec())
}

/// 资源类型
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ResourceKind {
    Rule,
    Skill,
    Hook,
    Command,
    Subagent,
    Extension,
}

impl ResourceKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Rule => "规则",
            Self::Skill => "技能",
            Self::Hook => "Hook",
            Self::Command => "命令",
            Self::Subagent => "子代理",
            Self::Extension => "扩展",
        }
    }
}

/// 带来源的资源条目：解析层的唯一输入形态。
///
/// 为什么不用「名称 → 来源」的全局索引：同一个 key 可能由两个加载单元各自产出
/// （这正是冲突本体），按名字索引会把两份来源压成一个，诊断里就会出现
/// 「p1 盖过了 p1」。来源必须跟着**每一次出现**走。
#[derive(Debug, Clone)]
pub struct Sourced<T> {
    pub source: ResourceSource,
    pub item: T,
}

/// 一处同名冲突：谁赢了、谁被盖掉
#[derive(Debug, Clone)]
pub struct Conflict {
    pub kind: ResourceKind,
    pub name: String,
    pub winner: ResourceSource,
    pub losers: Vec<ResourceSource>,
}

impl Conflict {
    /// 一行诊断，供 `warn!` 与 `plugin list` 复用
    pub fn line(&self) -> String {
        let losers = self
            .losers
            .iter()
            .map(ResourceSource::label)
            .collect::<Vec<_>>()
            .join("、");
        format!(
            "{}「{}」由 {} 生效，{} 的同名项被忽略",
            self.kind.label(),
            self.name,
            self.winner.label(),
            losers
        )
    }
}

/// 整次加载的冲突汇总
#[derive(Debug, Clone, Default)]
pub struct ResolutionReport {
    pub conflicts: Vec<Conflict>,
}

impl ResolutionReport {
    pub fn is_empty(&self) -> bool {
        self.conflicts.is_empty()
    }

    pub fn len(&self) -> usize {
        self.conflicts.len()
    }

    pub fn extend(&mut self, more: impl IntoIterator<Item = Conflict>) {
        self.conflicts.extend(more);
    }

    /// 逐行诊断（最多 `max` 行，其余折叠成一条计数，避免刷屏）
    pub fn lines(&self, max: usize) -> Vec<String> {
        let mut out: Vec<String> = self
            .conflicts
            .iter()
            .take(max)
            .map(Conflict::line)
            .collect();
        if self.conflicts.len() > max {
            out.push(format!(
                "…另有 {} 处同名冲突未列出",
                self.conflicts.len() - max
            ));
        }
        out
    }
}

/// 按「rank 越小越优先，同 rank 保持加载顺序」去重，并报告被盖掉的项。
///
/// 输出顺序**始终是输入（加载）顺序**——列表展示不该因为来源不同而漂移；
/// 变的只有「谁被留下」。
pub fn resolve_sourced<T>(
    kind: ResourceKind,
    items: Vec<Sourced<T>>,
    key_of: impl Fn(&T) -> String,
) -> (Vec<T>, Vec<Conflict>) {
    // 排序只看 rank：stable sort 让同 rank 的项保持加载先后
    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by_key(|i| items[*i].source.rank());

    let mut winner: HashMap<String, usize> = HashMap::new();
    let mut losers: HashMap<String, Vec<ResourceSource>> = HashMap::new();
    let mut keep = vec![false; items.len()];
    for i in order {
        match winner.entry(key_of(&items[i].item)) {
            Entry::Vacant(slot) => {
                slot.insert(i);
                keep[i] = true;
            }
            Entry::Occupied(slot) => {
                losers
                    .entry(slot.key().clone())
                    .or_default()
                    .push(items[i].source.clone());
            }
        }
    }

    let mut conflicts: Vec<Conflict> = losers
        .into_iter()
        .map(|(name, loser_sources)| Conflict {
            kind,
            winner: items[*winner.get(&name).unwrap()].source.clone(),
            name,
            losers: loser_sources,
        })
        .collect();
    conflicts.sort_by(|a, b| (a.kind, &a.name).cmp(&(b.kind, &b.name)));

    let mut out = Vec::new();
    for (slot, s) in keep.into_iter().zip(items) {
        if slot {
            out.push(s.item);
        }
    }
    (out, conflicts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    fn item(source: ResourceSource, item: &'static str) -> Sourced<&'static str> {
        Sourced { source, item }
    }

    #[test]
    fn classify_project_user_and_package_sources() {
        let project = p("/work/proj");
        let home = p("/home/me");
        assert_eq!(
            ResourceSource::classify(
                &project.join(".sinocode").join("skills"),
                &project,
                Some(&home)
            ),
            ResourceSource::Project(DotDir::Sinocode)
        );
        assert_eq!(
            ResourceSource::classify(&project.join(".claude"), &project, Some(&home)),
            ResourceSource::Project(DotDir::Claude)
        );
        assert_eq!(
            ResourceSource::classify(
                &home.join(".sinocode").join("skills").join("x"),
                &project,
                Some(&home)
            ),
            ResourceSource::User(DotDir::Sinocode)
        );
        assert_eq!(
            ResourceSource::classify(
                &project
                    .join(".sinocode")
                    .join("plugins")
                    .join("pkg-a")
                    .join("skills"),
                &project,
                Some(&home)
            ),
            ResourceSource::ProjectPackage {
                dot: DotDir::Sinocode,
                package: "pkg-a".into()
            }
        );
        assert_eq!(
            ResourceSource::classify(
                &home.join(".claude").join("plugins").join("pkg-b"),
                &project,
                Some(&home)
            ),
            ResourceSource::UserPackage {
                dot: DotDir::Claude,
                package: "pkg-b".into()
            }
        );
        // 既不在项目也不在家目录 → Unknown（内存构造 / 第三方路径）；无 home 也不 panic
        assert_eq!(
            ResourceSource::classify(&p("/elsewhere/thing"), &project, Some(&home)),
            ResourceSource::Unknown
        );
        assert_eq!(
            ResourceSource::classify(&p("/elsewhere/thing"), &project, None),
            ResourceSource::Unknown
        );
        // project_root 与 home 同前缀时（home=/work，project=/work/proj），
        // 项目根必须先判，否则 /work/proj/.claude 会被误归成用户级
        assert_eq!(
            ResourceSource::classify(&project.join(".claude"), &project, Some(&p("/work"))),
            ResourceSource::Project(DotDir::Claude)
        );
    }

    #[test]
    fn lexical_strip_is_case_insensitive() {
        // Windows 真事：dirs 返回 D:\develop\proj，用户 --project 传 d:\develop\proj
        let project = p("D:/develop/proj");
        assert_eq!(
            ResourceSource::classify(
                p("d:/develop/proj/.sinocode/skills").as_path(),
                &project,
                None
            ),
            ResourceSource::Project(DotDir::Sinocode)
        );
    }

    #[test]
    fn rank_reproduces_previous_load_order_priority() {
        // 断言的是「刻意复刻现状」这条不变量：改这里的数值就是改生效顺序
        let order = [
            ResourceSource::Project(DotDir::Sinocode),
            ResourceSource::Project(DotDir::Claude),
            ResourceSource::User(DotDir::Sinocode),
            ResourceSource::User(DotDir::Claude),
            ResourceSource::ProjectPackage {
                dot: DotDir::Sinocode,
                package: "p".into(),
            },
            ResourceSource::UserPackage {
                dot: DotDir::Sinocode,
                package: "p".into(),
            },
        ];
        for w in order.windows(2) {
            assert!(
                w[0].rank() < w[1].rank(),
                "{} 应优先于 {}",
                w[0].label(),
                w[1].label()
            );
        }
        assert!(
            ResourceSource::UserPackage {
                dot: DotDir::Claude,
                package: "p".into()
            }
            .rank()
                < ResourceSource::Unknown.rank()
        );
    }

    #[test]
    fn rank_includes_new_ecosystems_in_order() {
        // 新生态插入后仍保持「项目 > 用户 > 插件包」与生态内相对顺序
        let order = [
            ResourceSource::Project(DotDir::Sinocode),
            ResourceSource::Project(DotDir::Claude),
            ResourceSource::Project(DotDir::Codex),
            ResourceSource::Project(DotDir::Dsh),
            ResourceSource::Project(DotDir::Agents),
            ResourceSource::Project(DotDir::Pi),
            ResourceSource::User(DotDir::Sinocode),
            ResourceSource::User(DotDir::Claude),
            ResourceSource::User(DotDir::Codex),
            ResourceSource::User(DotDir::Dsh),
            ResourceSource::User(DotDir::Agents),
            ResourceSource::User(DotDir::Pi),
            ResourceSource::ProjectPackage {
                dot: DotDir::Sinocode,
                package: "p".into(),
            },
            ResourceSource::UserPackage {
                dot: DotDir::Sinocode,
                package: "p".into(),
            },
            ResourceSource::Unknown,
        ];
        for w in order.windows(2) {
            assert!(
                w[0].rank() < w[1].rank(),
                "{} 应优先于 {}",
                w[0].label(),
                w[1].label()
            );
        }
    }

    #[test]
    fn higher_rank_wins_and_lower_one_is_reported() {
        let items = vec![
            item(ResourceSource::Unknown, "in-memory-first"),
            item(ResourceSource::Project(DotDir::Sinocode), "project-wins"),
        ];
        let (kept, conflicts) = resolve_sourced(ResourceKind::Skill, items, |_| "demo".into());
        assert_eq!(kept, vec!["project-wins"], "高 rank 的项必须胜出");
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].name, "demo");
        assert_eq!(conflicts[0].kind, ResourceKind::Skill);
        assert_eq!(
            conflicts[0].winner,
            ResourceSource::Project(DotDir::Sinocode)
        );
        assert_eq!(conflicts[0].losers, vec![ResourceSource::Unknown]);
        assert!(conflicts[0].line().contains("技能「demo」"));
    }

    #[test]
    fn same_rank_conflict_falls_back_to_first_loaded() {
        let items = vec![
            item(
                ResourceSource::ProjectPackage {
                    dot: DotDir::Sinocode,
                    package: "p1".into(),
                },
                "from-p1",
            ),
            item(
                ResourceSource::ProjectPackage {
                    dot: DotDir::Sinocode,
                    package: "p2".into(),
                },
                "from-p2",
            ),
        ];
        let (kept, conflicts) = resolve_sourced(ResourceKind::Command, items, |_| "a".into());
        assert_eq!(kept, vec!["from-p1"], "同 rank 时保持加载顺序（旧语义）");
        assert!(conflicts[0].winner.label().contains("p1"));
        assert_eq!(
            conflicts[0].losers,
            vec![ResourceSource::ProjectPackage {
                dot: DotDir::Sinocode,
                package: "p2".into(),
            }]
        );
    }

    #[test]
    fn distinct_keys_do_not_collide_and_order_is_stable() {
        // 三个互不相同的 key，即便 rank 交错，输出仍按加载顺序
        let items = vec![
            item(ResourceSource::User(DotDir::Claude), "c"),
            item(ResourceSource::Project(DotDir::Sinocode), "a"),
            item(ResourceSource::User(DotDir::Claude), "b"),
        ];
        let (kept, conflicts) =
            resolve_sourced(ResourceKind::Subagent, items, |s| (*s).to_string());
        assert_eq!(kept, vec!["c", "a", "b"], "输出去重后仍按加载顺序");
        assert!(conflicts.is_empty());
    }

    #[test]
    fn hook_key_can_separate_events() {
        // Hook 的身份必须含 event：同一脚本挂两个事件是合法配置，
        // 只按 name 去重会吃掉其中一个（旧的全局/项目去重正是如此）
        let items = vec![
            item(ResourceSource::User(DotDir::Claude), "lint|PostToolUse"),
            item(ResourceSource::User(DotDir::Claude), "lint|PreToolUse"),
            item(
                ResourceSource::Project(DotDir::Sinocode),
                "lint|PostToolUse",
            ),
        ];
        let (kept, conflicts) = resolve_sourced(ResourceKind::Hook, items, |s| (*s).to_string());
        assert_eq!(kept, vec!["lint|PreToolUse", "lint|PostToolUse"]);
        assert_eq!(conflicts.len(), 1);
        assert_eq!(
            conflicts[0].losers,
            vec![ResourceSource::User(DotDir::Claude)]
        );
    }

    #[test]
    fn report_lines_are_capped() {
        let mk = |n: &str| Conflict {
            kind: ResourceKind::Skill,
            name: n.to_string(),
            winner: ResourceSource::Project(DotDir::Sinocode),
            losers: vec![ResourceSource::User(DotDir::Claude)],
        };
        let mut r = ResolutionReport::default();
        r.extend([mk("z"), mk("a"), mk("m")]);
        assert_eq!(r.len(), 3);
        let lines = r.lines(2);
        assert_eq!(lines.len(), 3, "两行明细 + 一条折叠计数");
        assert!(lines[2].contains("另有 1 处"));
    }
}
