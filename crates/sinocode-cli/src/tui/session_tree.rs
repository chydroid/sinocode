// =============================================================================
// SinoCode TUI - 全屏会话树浏览器（对标 Pi `components/tree-selector.ts`）
// =============================================================================
// Pi 的会话树是全屏组件：type-to-search（过滤时保留光标所在节点）、分支
// 缩进/展开、fork at message。SinoCode 此前 `/tree` 往对话里塞一大段文本树，
// `/sessions` 是无搜索的列表——都达不到「浏览无限会话」的基本盘。
//
// 本模块只放**纯逻辑**：会话元数据 → 扁平化树行（深度/连接符/是否有子节点）、
// 过滤、光标保持、展开/折叠。App 持有状态，render.rs 只读绘制，IO 全在
// commands.rs 的 tokio::spawn 里（与其它会话命令同一纪律）。
//
// 与 `SessionPicker`（/resume 的居中列表）刻意分开：那个有数字跳选语义，
// 与 type-to-search 冲突；保留它不动，避免回归既有测试。

use std::collections::{HashMap, HashSet};

use sinocode_core::session_store::SessionMetadata;

/// 扁平化后的一个可见行（深度 = 缩进层级，connector 是树枝连接符）
#[derive(Debug, Clone)]
pub(super) struct TreeRow {
    pub meta: SessionMetadata,
    pub depth: usize,
    pub connector: &'static str,
    pub has_children: bool,
    /// 当前节点是否展开（只有 has_children 时有意义）
    pub expanded: bool,
    /// 该行是否仅因「消息正文命中」而进入当前过滤结果（元数据未命中）
    pub message_hit: bool,
}

/// 浏览器状态：all（未过滤全量）→ rows（当前可见扁平树）→ cursor
#[derive(Debug, Clone)]
pub(super) struct SessionTreeBrowser {
    pub all: Vec<SessionMetadata>,
    pub rows: Vec<TreeRow>,
    /// 当前光标（rows 下标）
    pub cursor: usize,
    /// type-to-search 查询串（大小写不敏感，匹配 title/id/model 与消息正文）
    pub query: String,
    /// 当前会话 id（画 ● 标记，展开其祖先链）
    pub current_id: Option<String>,
    /// 折叠的节点 id 集合；其余默认展开
    pub collapsed: HashSet<String>,
    /// 消息正文索引：session id → 小写化拼接的正文（空 = 尚未加载）
    ///
    /// 由 `/tree` 打开后异步加载并回填（见 `AppEvent::SessionTreeMessagesReady`），
    /// 缺省不阻塞树打开；未加载的会话仍可按元数据命中。
    pub message_index: HashMap<String, String>,
}

impl SessionTreeBrowser {
    /// 新建浏览器：按 `parent_session_id` 构树，展开当前会话的祖先链
    pub fn new(all: Vec<SessionMetadata>, current_id: Option<String>) -> Self {
        let mut b = Self {
            all,
            rows: Vec::new(),
            cursor: 0,
            query: String::new(),
            current_id,
            collapsed: HashSet::new(),
            message_index: HashMap::new(),
        };
        b.rebuild();
        // 光标默认落在当前会话所在行（若存在），否则第 0 行
        if let Some(cid) = &b.current_id {
            if let Some(idx) = b.rows.iter().position(|r| &r.meta.id == cid) {
                b.cursor = idx;
            }
        }
        b
    }

    /// 重建可见行：树形扁平化 + 过滤 + 光标保持
    ///
    /// Pi 的关键 UX：改查询词后，光标仍停在**同一个会话 id** 上（若被过滤掉
    /// 则落到最近的可见节点），绝不跳回列表头。
    pub fn rebuild(&mut self) {
        let selected_id = self.rows.get(self.cursor).map(|r| r.meta.id.clone());
        let q = self.query.trim().to_lowercase();
        let visible: Vec<SessionMetadata> = self
            .all
            .iter()
            .filter(|m| {
                q.is_empty()
                    || meta_matches(m, &q)
                    || message_text_matches(&self.message_index, &m.id, &q)
            })
            .cloned()
            .collect();
        self.rows = flatten_tree(&visible, &self.collapsed, self.current_id.as_deref());
        // 标注「仅消息正文命中」的行（元数据未命中、靠正文进来的），供渲染区分
        if !q.is_empty() {
            let index = &self.message_index;
            for row in &mut self.rows {
                row.message_hit =
                    !meta_matches(&row.meta, &q) && message_text_matches(index, &row.meta.id, &q);
            }
        }
        // 光标保持：优先找回原 id，其次夹回可见范围
        if let Some(id) = selected_id {
            if let Some(idx) = self.rows.iter().position(|r| r.meta.id == id) {
                self.cursor = idx;
            } else {
                self.cursor = self.cursor.min(self.rows.len().saturating_sub(1));
            }
        } else {
            self.cursor = self.cursor.min(self.rows.len().saturating_sub(1));
        }
    }

    /// 注入消息正文索引并重建可见行（异步加载完成后调用）
    pub fn set_message_index(&mut self, index: HashMap<String, String>) {
        self.message_index = index;
        self.rebuild();
    }

    /// 追加一个字符（type-to-search），重建并保持光标
    pub fn type_char(&mut self, c: char) {
        self.query.push(c);
        self.rebuild();
    }

    /// 退格，重建并保持光标
    pub fn backspace(&mut self) {
        self.query.pop();
        self.rebuild();
    }

    /// 上下移动光标（不循环，撞边停住）
    pub fn move_cursor(&mut self, delta: isize) {
        if self.rows.is_empty() {
            self.cursor = 0;
            return;
        }
        let next = (self.cursor as isize + delta).clamp(0, self.rows.len() as isize - 1);
        self.cursor = next as usize;
    }

    /// 切换当前行的展开/折叠（只对有子节点者生效）
    pub fn toggle_expand(&mut self) {
        let Some(row) = self.rows.get(self.cursor) else {
            return;
        };
        if !row.has_children {
            return;
        }
        let id = row.meta.id.clone();
        if !self.collapsed.remove(&id) {
            self.collapsed.insert(id);
        }
        self.rebuild();
    }

    /// 当前选中会话 id（Enter 时用）
    pub fn selected_id(&self) -> Option<&str> {
        self.rows.get(self.cursor).map(|r| r.meta.id.as_str())
    }
}

/// 元数据匹配：title / id / model（与 `SessionStore::search` 同口径，
/// 大小写不敏感；传入的查询词任意大小写）
pub(super) fn meta_matches(m: &SessionMetadata, query: &str) -> bool {
    let q_lower = query.to_lowercase();
    m.title
        .as_deref()
        .is_some_and(|t| t.to_lowercase().contains(&q_lower))
        || m.id.to_lowercase().contains(&q_lower)
        || m.model.to_lowercase().contains(&q_lower)
}

/// 消息正文命中：查询串按空白切成若干词，**全部**词都出现在该会话正文索引里
/// （索引由后台任务预先小写化拼接；未加载的会话返回 false）
pub(super) fn message_text_matches(
    index: &HashMap<String, String>,
    session_id: &str,
    query: &str,
) -> bool {
    let Some(text) = index.get(session_id) else {
        return false;
    };
    let tokens: Vec<&str> = query.split_whitespace().collect();
    if tokens.is_empty() {
        return false;
    }
    tokens.iter().all(|t| text.contains(&t.to_lowercase()))
}

/// 会话元数据 → 扁平化可见树行
///
/// 规则（与旧 `cmd_tree` 文本树一致）：
/// - `parent_session_id` 指向**不在列表里**的节点 → 当作根（悬空父节点）；
/// - `visited` 集合防环（坏数据自保）；
/// - 根按 `updated_at` 降序、子节点按 `updated_at` 降序；
/// - 折叠节点只画自己，不画后代；
/// - 连接符：末子 `└─`、其余 `├─`；缩进用 `│  ` / `   ` 由渲染层按
///   ancestors_last 计算（这里只给 `connector` 和 depth）。
pub(super) fn flatten_tree(
    visible: &[SessionMetadata],
    collapsed: &HashSet<String>,
    _current_id: Option<&str>,
) -> Vec<TreeRow> {
    // 只认列表内存在的父子关系，避免过滤后父节点消失时把整个分支吞掉：
    // 父不在 visible 里时该节点升级为根。
    let ids: HashSet<&str> = visible.iter().map(|m| m.id.as_str()).collect();
    let mut children: HashMap<&str, Vec<&SessionMetadata>> = HashMap::new();
    let mut roots: Vec<&SessionMetadata> = Vec::new();
    for m in visible {
        match &m.parent_session_id {
            Some(p) if ids.contains(p.as_str()) && p.as_str() != m.id.as_str() => {
                children.entry(p.as_str()).or_default().push(m);
            }
            _ => roots.push(m),
        }
    }
    roots.sort_by_key(|m| std::cmp::Reverse(m.updated_at));
    for v in children.values_mut() {
        v.sort_by_key(|m| std::cmp::Reverse(m.updated_at));
    }

    let mut out = Vec::new();
    let mut visited = HashSet::new();
    for (i, root) in roots.iter().enumerate() {
        let is_last = i + 1 == roots.len();
        walk(
            root,
            0,
            if is_last { "└─" } else { "├─" },
            &children,
            collapsed,
            &mut visited,
            &mut out,
        );
    }
    out
}

fn walk(
    m: &SessionMetadata,
    depth: usize,
    connector: &'static str,
    children: &HashMap<&str, Vec<&SessionMetadata>>,
    collapsed: &HashSet<String>,
    visited: &mut HashSet<String>,
    out: &mut Vec<TreeRow>,
) {
    if !visited.insert(m.id.clone()) {
        return; // 防环：坏数据里 A 的父是 B、B 的父是 A
    }
    let kids = children
        .get(m.id.as_str())
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let expanded = !collapsed.contains(&m.id);
    out.push(TreeRow {
        meta: m.clone(),
        depth,
        connector,
        has_children: !kids.is_empty(),
        expanded,
        message_hit: false,
    });
    if !expanded {
        return;
    }
    for (i, kid) in kids.iter().enumerate() {
        let is_last = i + 1 == kids.len();
        walk(
            kid,
            depth + 1,
            if is_last { "└─" } else { "├─" },
            children,
            collapsed,
            visited,
            out,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(id: &str, title: &str, parent: Option<&str>, ts: i64) -> SessionMetadata {
        use chrono::TimeZone;
        let dt = chrono::Utc.timestamp_opt(ts, 0).unwrap();
        SessionMetadata {
            id: id.to_string(),
            title: Some(title.to_string()),
            created_at: dt,
            updated_at: dt,
            status: sinocode_core::session::SessionStatus::Completed,
            message_count: 3,
            model: "gpt-x".to_string(),
            parent_session_id: parent.map(str::to_string),
            project_root: None,
        }
    }

    #[test]
    fn flatten_is_sorted_and_indented_by_parent() {
        let all = vec![
            meta("root2", "B", None, 20),
            meta("root1", "A", None, 30),
            meta("child1", "C1", Some("root1"), 10),
            meta("child2", "C2", Some("root1"), 11),
        ];
        let rows = flatten_tree(&all, &HashSet::new(), None);
        let ids: Vec<&str> = rows.iter().map(|r| r.meta.id.as_str()).collect();
        assert_eq!(ids, vec!["root1", "child2", "child1", "root2"]);
        assert_eq!(rows[0].depth, 0);
        assert_eq!(rows[1].depth, 1);
        assert!(!rows[1].has_children);
        assert!(rows[0].has_children);
        assert_eq!(rows[1].connector, "├─");
        assert_eq!(rows[2].connector, "└─");
        assert_eq!(rows[3].connector, "└─");
    }

    #[test]
    fn dangling_parent_becomes_root() {
        let all = vec![meta("orphan", "O", Some("gone"), 5)];
        let rows = flatten_tree(&all, &HashSet::new(), None);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].depth, 0);
    }

    #[test]
    fn cycle_is_broken_by_visited() {
        let all = vec![meta("a", "A", Some("b"), 1), meta("b", "B", Some("a"), 2)];
        // 两个节点的父都指向对方 → 没有根；追加一个宿主根确认不 panic
        let mut with_root = all.clone();
        with_root.push(meta("r", "R", None, 3));
        with_root[0].parent_session_id = Some("r".into());
        let rows = flatten_tree(&with_root, &HashSet::new(), None);
        let ids: HashSet<&str> = rows.iter().map(|r| r.meta.id.as_str()).collect();
        assert_eq!(ids.len(), 3, "每个 id 只出现一次: {ids:?}");
    }

    #[test]
    fn collapse_hides_descendants_only() {
        let mut b = SessionTreeBrowser::new(
            vec![
                meta("r", "R", None, 3),
                meta("c1", "C1", Some("r"), 2),
                meta("c2", "C2", Some("c1"), 1),
            ],
            None,
        );
        assert_eq!(b.rows.len(), 3);
        b.cursor = 0; // 根
        b.toggle_expand();
        assert_eq!(b.rows.len(), 1, "折叠根只画自己: {:?}", b.rows);
        b.toggle_expand();
        assert_eq!(b.rows.len(), 3, "再展开恢复全树");
    }

    #[test]
    fn type_to_search_keeps_cursor_on_same_session() {
        let mut b = SessionTreeBrowser::new(
            vec![
                meta("r1", "alpha one", None, 30),
                meta("r2", "beta two", None, 20),
                meta("r3", "alpha three", None, 10),
            ],
            None,
        );
        b.cursor = 1; // beta two
        for c in "alpha".chars() {
            b.type_char(c);
        }
        assert_eq!(b.rows.len(), 2, "过滤后剩 alpha 系");
        // 原选中项被过滤掉 → 光标夹到最近的可见项，不跳到列表头
        assert_eq!(b.cursor, 1, "夹到过滤后最后一项: cursor={}", b.cursor);
        assert_eq!(b.rows[b.cursor].meta.id, "r3");

        // 清词回到全量，光标保持在同一会话（重建按 id 找回）
        b.query.clear();
        b.rebuild();
        assert_eq!(b.rows[b.cursor].meta.id, "r3");
    }

    #[test]
    fn search_matches_title_id_and_model() {
        let m = meta("sess-abc", "聊聊 TUI", None, 1);
        assert!(meta_matches(&m, "tui"));
        assert!(meta_matches(&m, "ABC"));
        assert!(meta_matches(&m, "gpt"));
        assert!(!meta_matches(&m, "zzz"));
    }

    #[test]
    fn move_cursor_clamps_to_visible_rows() {
        let mut b = SessionTreeBrowser::new(
            (0..10)
                .map(|i| meta(&format!("s{i}"), "t", None, i))
                .collect(),
            None,
        );
        b.move_cursor(100);
        assert_eq!(b.cursor, 9, "越界上界夹住");
        b.move_cursor(-100);
        assert_eq!(b.cursor, 0, "越界下界夹住");
        b.move_cursor(3);
        assert_eq!(b.cursor, 3);
    }

    #[test]
    fn current_session_is_initial_cursor() {
        let b = SessionTreeBrowser::new(
            vec![meta("r1", "one", None, 30), meta("r2", "two", None, 20)],
            Some("r2".to_string()),
        );
        assert_eq!(b.selected_id(), Some("r2"));
    }
}
