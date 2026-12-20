// =============================================================================
// SinoCode TUI - 键位表（§9.2 #4：键位配置化）
// =============================================================================
// 此前 TUI 键位全部硬编码在 `match key.code` 里（提示条也写死），改键位
// 只能改代码。本模块把「键 → 动作」的判定收成**声明式键位表**：
// 默认表（代码内，与既有硬编码一一对应）+ JSON 覆盖（用户级
// `~/.sinocode/keybindings.json` + 项目级 `.sinocode/keybindings.json`，
// 项目覆盖用户，**Action 粒度整表替换**该动作的全部键）+ 冲突检测
// （同模式下同一绑定出现在两个动作 → 后者移除并告警）。
//
// **刻意不纳入配置的动作**（登记 §9.17 边界）：
// - 审批条 `y/a/s/p/n`：语义键与界面文案互锁（「[y] 本次允许」按什么
//   键写什么字），改键必须连同文案与执行器门控一起改，单改键位表会
//   造出「按了不生效」的假承诺；
// - `Esc`：退出/取回/取消聚焦的**语义锚**（§9.5 的三段语义设计），
//   可配置的收益撑不起语义漂移的风险；
// - 字符输入 / Backspace / 基础光标移动：编辑器的物理层，不是命令。
//
// 匹配语义：`Char` 大小写敏感（`o` 与 `O` 是不同绑定，与既有行为一致）；
// `ctrl`/`alt`/`shift` 修饰精确匹配。SHIFT 维度只对**非字符键**生效
// （Enter/方向键等）——字符键的 SHIFT 是打字的物理副产品（`N` 就是
// Shift+n 投出来的），若精确匹配会让全部大写别名失灵。开启 kitty
// keyboard protocol（`TerminalGuard`，仅 DISAMBIGUATE 一个 flag）后，
// 支持的终端（Windows Terminal ≥1.22 / WezTerm / Alacritty / kitty /
// ghostty）能把 Shift+Enter 与 Enter 区分开，`InsertNewline` 的默认
// `shift+enter` 绑定随之生效；不支持的终端仍投递裸 Enter → Send，
// 行为不变（Alt+Enter / Ctrl+J 是全平台换行键）。
// 例外：`BackTab`（Shift+Tab）的 SHIFT 已编码进键码本身——crossterm 在
// Unix（`ESC [ Z`，标准 xterm 序列，不依赖 kitty 协议）与 Windows
// （VK_TAB + SHIFT）都投递成独立键码且必带 SHIFT，故匹配时不再按 shift
// 字段二次校验；`shift+tab` 与 `backtab` 两种写法归一到同一绑定。

use std::collections::HashMap;
use std::path::Path;

use crossterm::event::{KeyCode, KeyModifiers};

/// 可配置的 TUI 动作
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum TuiAction {
    // ── 两模式共有 ──
    PageUp,
    PageDown,
    CyclePanel,
    TogglePlan,
    /// 循环切换权限模式（strict → recommended → relaxed → full）
    CyclePermission,
    /// 折叠/展开思考块（Ctrl+T，两模式通用）
    ToggleThinking,
    ClearScreen,
    // ── Normal ──
    /// 切换 Diff 面板「全量/截断」视图（长 diff 被折叠时看全部）
    ToggleDiffFull,
    ScrollUp,
    ScrollDown,
    HalfPageUp,
    HalfPageDown,
    ScrollToTop,
    ScrollToBottom,
    JumpPrevPrompt,
    JumpNextPrompt,
    SearchNext,
    SearchPrev,
    Quit,
    EnterEdit,
    FocusNextCard,
    FocusPrevCard,
    ToggleCardExpand,
    // ── Editing ──
    Send,
    /// 插话（Ctrl+Enter）：生成中立即注入运行中任务，空闲时等价发送
    Interject,
    InsertNewline,
    /// 光标到当前逻辑行行首（Home）
    LineStart,
    /// 光标到当前逻辑行行尾（End）
    LineEnd,
    MoveLineUp,
    MoveLineDown,
    QuitEditing,
    WordLeft,
    WordRight,
    DeleteWord,
    /// 删除光标后一个词（Alt+D / Alt+Delete）
    DeleteWordForward,
    /// 删除光标后一个字符（Delete / Shift+Delete / 编辑态 Ctrl+D）
    DeleteForward,
    KillToEnd,
    KillToStart,
    Yank,
    /// 轮换粘贴更早的剪切内容（Alt+Y，Emacs yank-pop）
    YankPop,
    /// 反向搜索输入历史（Ctrl+R）：内联浮层，Enter 填入输入框
    HistorySearch,
    Undo,
    ExternalEditor,
}

impl TuiAction {
    /// 动作的配置名（JSON 键，snake_case）
    pub fn config_name(&self) -> &'static str {
        use TuiAction::*;
        match self {
            ToggleDiffFull => "toggle_diff_full",
            ScrollUp => "scroll_up",
            ScrollDown => "scroll_down",
            HalfPageUp => "half_page_up",
            HalfPageDown => "half_page_down",
            ScrollToTop => "scroll_top",
            ScrollToBottom => "scroll_bottom",
            JumpPrevPrompt => "jump_prev_prompt",
            JumpNextPrompt => "jump_next_prompt",
            SearchNext => "search_next",
            SearchPrev => "search_prev",
            PageUp => "page_up",
            PageDown => "page_down",
            CyclePanel => "cycle_panel",
            TogglePlan => "toggle_plan",
            CyclePermission => "cycle_permission",
            ToggleThinking => "toggle_thinking",
            ClearScreen => "clear_screen",
            Quit => "quit",
            EnterEdit => "enter_edit",
            FocusNextCard => "focus_next_card",
            FocusPrevCard => "focus_prev_card",
            ToggleCardExpand => "toggle_card_expand",
            Send => "send",
            Interject => "interject",
            InsertNewline => "insert_newline",
            LineStart => "line_start",
            LineEnd => "line_end",
            MoveLineUp => "move_line_up",
            MoveLineDown => "move_line_down",
            QuitEditing => "quit_editing",
            WordLeft => "word_left",
            WordRight => "word_right",
            DeleteWord => "delete_word",
            DeleteWordForward => "delete_word_forward",
            DeleteForward => "delete_forward",
            KillToEnd => "kill_to_end",
            KillToStart => "kill_to_start",
            Yank => "yank",
            YankPop => "yank_pop",
            HistorySearch => "history_search",
            Undo => "undo",
            ExternalEditor => "external_editor",
        }
    }

    /// 动作生效的模式（冲突检测按「模式 × 绑定」查重——两模式各有滚动键
    /// 不是冲突，模式本身隔离）
    pub fn modes(&self) -> ModeSet {
        use TuiAction::*;
        match self {
            // Ctrl+Home / Ctrl+End 在普通态与编辑态都要能回到对话首尾
            PageUp | PageDown | CyclePanel | TogglePlan | CyclePermission | ToggleThinking
            | ClearScreen | ScrollToTop | ScrollToBottom => ModeSet::Both,
            // ↑↓ 在编辑态归移行（`MoveLineUp/Down`），滚动只属于普通态；
            // 移行到首/末行时的滚动回退是那两个动作自身的行为，不是
            // `scroll_up` 的绑定，故不把 ↑↓ 记在两模式共有上。
            ScrollUp | ScrollDown | HalfPageUp | HalfPageDown | JumpPrevPrompt | JumpNextPrompt
            | SearchNext | SearchPrev | Quit | EnterEdit | FocusNextCard | FocusPrevCard
            | ToggleCardExpand | ToggleDiffFull => ModeSet::Normal,
            Send | Interject | InsertNewline | LineStart | LineEnd | MoveLineUp | MoveLineDown
            | QuitEditing | WordLeft | WordRight | DeleteWord | DeleteWordForward
            | DeleteForward | KillToEnd | KillToStart | Yank | YankPop | HistorySearch | Undo
            | ExternalEditor => ModeSet::Editing,
        }
    }

    /// 全部动作（配置解析用）
    pub fn all() -> &'static [TuiAction] {
        use TuiAction::*;
        &[
            PageUp,
            PageDown,
            CyclePanel,
            TogglePlan,
            CyclePermission,
            ToggleThinking,
            ClearScreen,
            ToggleDiffFull,
            ScrollUp,
            ScrollDown,
            HalfPageUp,
            HalfPageDown,
            ScrollToTop,
            ScrollToBottom,
            JumpPrevPrompt,
            JumpNextPrompt,
            SearchNext,
            SearchPrev,
            Quit,
            EnterEdit,
            FocusNextCard,
            FocusPrevCard,
            ToggleCardExpand,
            Send,
            Interject,
            InsertNewline,
            LineStart,
            LineEnd,
            MoveLineUp,
            MoveLineDown,
            QuitEditing,
            WordLeft,
            WordRight,
            DeleteWord,
            DeleteWordForward,
            DeleteForward,
            KillToEnd,
            KillToStart,
            Yank,
            YankPop,
            HistorySearch,
            Undo,
            ExternalEditor,
        ]
    }

    /// 人类可读说明（hotkeys 展示用）
    pub fn description(&self) -> &'static str {
        use TuiAction::*;
        match self {
            ScrollUp => "上滚一行",
            ScrollDown => "下滚一行",
            HalfPageUp => "上滚半页",
            HalfPageDown => "下滚半页",
            ScrollToTop => "滚到对话开头",
            ScrollToBottom => "滚到最新输出",
            JumpPrevPrompt => "跳到上一条用户消息",
            JumpNextPrompt => "跳到下一条用户消息",
            SearchNext => "跳到下一处搜索命中",
            SearchPrev => "跳到上一处搜索命中",
            PageUp => "上翻一页",
            PageDown => "下翻一页",
            CyclePanel => "切换右侧面板",
            TogglePlan => "切换 Plan 模式",
            CyclePermission => "循环切换权限模式（本会话生效，落盘用 /permissions mode）",
            ToggleThinking => "折叠/展开思考块",
            ClearScreen => "清屏",
            Quit => "退出",
            EnterEdit => "进入编辑模式",
            FocusNextCard => "聚焦下一张工具卡片",
            FocusPrevCard => "聚焦上一张工具卡片",
            ToggleCardExpand => "展开/收起聚焦的卡片",
            Send => "发送消息（生成中排队）",
            Interject => {
                "插话（Ctrl+Enter：生成中注入运行中任务；空输入时注入排队最早一条，空闲时发送）"
            }
            InsertNewline => "插入换行（多行输入）",
            LineStart => "光标到行首",
            LineEnd => "光标到行尾",
            MoveLineUp => "光标上移一行（首行 ↑ 翻历史，无历史时滚动对话）",
            MoveLineDown => "光标下移一行（末行 ↓ 翻历史，未浏览时滚动对话）",
            QuitEditing => "退出 TUI（编辑模式）",
            WordLeft => "光标左移一个词",
            WordRight => "光标右移一个词",
            DeleteWord => "删除一个词",
            DeleteWordForward => "删除光标后一个词",
            DeleteForward => "删除光标后一个字符",
            KillToEnd => "剪切至行尾",
            KillToStart => "剪切至行首",
            Yank => "粘贴最近剪切",
            YankPop => "轮换粘贴更早的剪切内容",
            HistorySearch => "反向搜索输入历史（Ctrl+R）",
            Undo => "撤销",
            ExternalEditor => "用外部编辑器编辑输入",
            ToggleDiffFull => "切换 Diff 面板全量/截断视图",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum ModeSet {
    Normal,
    Editing,
    Both,
}

impl ModeSet {
    /// 展示名（hotkeys 分组用）
    pub fn label(&self) -> &'static str {
        match self {
            ModeSet::Normal => "普通",
            ModeSet::Editing => "编辑",
            ModeSet::Both => "通用",
        }
    }
}

/// 冲突分组：模式 × 焦点态。Focus 组（聚焦态专属动作）与 Plain 组
/// （未聚焦动作）共享键合法（状态相关）；Both 与任何组都可能撞。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum ConflictGroup {
    Both,
    NormalPlain,
    NormalFocused,
    Editing,
}

impl TuiAction {
    fn conflict_group(&self) -> ConflictGroup {
        use TuiAction::*;
        match self.modes() {
            ModeSet::Both => ConflictGroup::Both,
            ModeSet::Editing => ConflictGroup::Editing,
            ModeSet::Normal => {
                if matches!(self, ToggleCardExpand) {
                    ConflictGroup::NormalFocused
                } else {
                    ConflictGroup::NormalPlain
                }
            }
        }
    }
}

/// 键位表的可配置键集
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum BindingCode {
    Char(char),
    Up,
    Down,
    Left,
    Right,
    PageUp,
    PageDown,
    Home,
    End,
    Enter,
    Tab,
    /// Shift+Tab：crossterm 在 Unix（`ESC [ Z` / kitty 协议）与 Windows
    /// （VK_TAB + SHIFT）都投递成独立的 `KeyCode::BackTab`，裸 Tab 绑定
    /// 匹配不到它，故单列一个键码而不是给 Tab 加 shift 修饰。
    BackTab,
    Space,
    Backspace,
    Delete,
}

impl BindingCode {
    /// 绑定名（hotkeys 展示 / JSON 解析共用同一套名字）
    pub fn label(&self) -> String {
        match self {
            BindingCode::Char(c) => c.to_string(),
            BindingCode::Up => "up".into(),
            BindingCode::Down => "down".into(),
            BindingCode::Left => "left".into(),
            BindingCode::Right => "right".into(),
            BindingCode::PageUp => "pageup".into(),
            BindingCode::PageDown => "pagedown".into(),
            BindingCode::Home => "home".into(),
            BindingCode::End => "end".into(),
            BindingCode::Enter => "enter".into(),
            BindingCode::Tab => "tab".into(),
            BindingCode::BackTab => "shift+tab".into(),
            BindingCode::Space => "space".into(),
            BindingCode::Backspace => "backspace".into(),
            BindingCode::Delete => "delete".into(),
        }
    }
}

/// 一个键绑定（物理键 + ctrl/alt/shift 修饰）
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct KeyBinding {
    pub code: BindingCode,
    pub ctrl: bool,
    pub alt: bool,
    /// SHIFT 修饰（仅非字符键参与精确匹配，见模块头「匹配语义」）
    pub shift: bool,
}

impl KeyBinding {
    /// `ctrl+o` / `alt+left` / `shift+enter` / `O` 形式的展示名
    pub fn label(&self) -> String {
        let mut s = String::new();
        if self.ctrl {
            s.push_str("ctrl+");
        }
        if self.alt {
            s.push_str("alt+");
        }
        if self.shift {
            s.push_str("shift+");
        }
        s.push_str(&self.code.label());
        s
    }

    /// 事件是否命中本绑定（Char 大小写敏感；ctrl/alt 精确匹配；shift 对
    /// 字符键不参与匹配——大写字母本身就是 Shift 打出来的）
    pub fn matches(&self, key: &crossterm::event::KeyEvent) -> bool {
        let code_ok = match (&self.code, key.code) {
            (BindingCode::Char(c), KeyCode::Char(k)) => *c == k,
            (BindingCode::Up, KeyCode::Up) => true,
            (BindingCode::Down, KeyCode::Down) => true,
            (BindingCode::Left, KeyCode::Left) => true,
            (BindingCode::Right, KeyCode::Right) => true,
            (BindingCode::PageUp, KeyCode::PageUp) => true,
            (BindingCode::PageDown, KeyCode::PageDown) => true,
            (BindingCode::Home, KeyCode::Home) => true,
            (BindingCode::End, KeyCode::End) => true,
            (BindingCode::Enter, KeyCode::Enter) => true,
            (BindingCode::Tab, KeyCode::Tab) => true,
            (BindingCode::BackTab, KeyCode::BackTab) => true,
            (BindingCode::Space, KeyCode::Char(' ')) => true,
            (BindingCode::Backspace, KeyCode::Backspace) => true,
            (BindingCode::Delete, KeyCode::Delete) => true,
            _ => false,
        };
        // 字符键：SHIFT 是大小写的物理副产品，不参与匹配；非字符键：精确匹配
        let shift_ok = match (&self.code, key.code) {
            (BindingCode::Char(_), KeyCode::Char(_)) => true,
            // BackTab 的 SHIFT 已编码进键码本身（投递时必带 SHIFT），
            // 再按 shift 字段校验一次会把同一物理事实数两遍
            (BindingCode::BackTab, KeyCode::BackTab) => true,
            _ => self.shift == key.modifiers.contains(KeyModifiers::SHIFT),
        };
        code_ok
            && self.ctrl == key.modifiers.contains(KeyModifiers::CONTROL)
            && self.alt == key.modifiers.contains(KeyModifiers::ALT)
            && shift_ok
    }

    /// 解析 `"[ctrl+][alt+][shift+]name"` 形式的绑定名
    pub fn parse(spec: &str) -> Option<Self> {
        let mut ctrl = false;
        let mut alt = false;
        let mut shift = false;
        let mut rest = spec.trim();
        loop {
            if let Some(r) = rest.strip_prefix("ctrl+") {
                ctrl = true;
                rest = r;
            } else if let Some(r) = rest.strip_prefix("alt+") {
                alt = true;
                rest = r;
            } else if let Some(r) = rest.strip_prefix("shift+") {
                shift = true;
                rest = r;
            } else {
                break;
            }
        }
        let code = match rest {
            "up" => BindingCode::Up,
            "down" => BindingCode::Down,
            "left" => BindingCode::Left,
            "right" => BindingCode::Right,
            "pageup" => BindingCode::PageUp,
            "pagedown" => BindingCode::PageDown,
            "home" => BindingCode::Home,
            "end" => BindingCode::End,
            "backspace" => BindingCode::Backspace,
            "delete" => BindingCode::Delete,
            "enter" => BindingCode::Enter,
            "tab" if shift => BindingCode::BackTab,
            "tab" => BindingCode::Tab,
            "backtab" => BindingCode::BackTab,
            "space" => BindingCode::Space,
            single if single.chars().count() == 1 => BindingCode::Char(single.chars().next()?),
            _ => return None,
        };
        // `shift+tab` 与 `backtab` 归一到同一绑定：SHIFT 已在键码里
        let shift = shift && code != BindingCode::BackTab;
        Some(Self {
            code,
            ctrl,
            alt,
            shift,
        })
    }
}

/// 键位表：动作 → 绑定列表（默认表 + JSON 覆盖合并后的生效表）
#[derive(Debug, Clone, Default)]
pub(crate) struct Keymap {
    bindings: HashMap<TuiAction, Vec<KeyBinding>>,
    /// 被 JSON 覆盖过的动作：冲突检测时**优先登记**（用户显式意图 >
    /// 默认表——否则覆盖结果会随枚举顺序被默认绑定挤掉，行为不可预期）
    overridden: std::collections::HashSet<TuiAction>,
    /// 加载期诊断（坏名/未知动作/冲突）——启动时逐条 warn，hotkeys 可再看
    pub diagnostics: Vec<String>,
}

impl Keymap {
    /// 默认键位表（与既有硬编码一一对应——改造后既有键位测试零改动
    /// 通过即是「默认零行为变化」的证明）
    pub fn default_map() -> Self {
        use BindingCode::{
            Char as C, Down, End, Enter, Home, PageDown as PgDn, PageUp as PgUp, Tab, Up,
        };
        let mut bindings = HashMap::new();
        let plain = |c: char| KeyBinding {
            code: C(c),
            ctrl: false,
            alt: false,
            shift: false,
        };
        let ctrl = |c: char| KeyBinding {
            code: C(c),
            ctrl: true,
            alt: false,
            shift: false,
        };
        let solo = |code: BindingCode| KeyBinding {
            code,
            ctrl: false,
            alt: false,
            shift: false,
        };
        let ctrl_code = |code: BindingCode| KeyBinding {
            code,
            ctrl: true,
            alt: false,
            shift: false,
        };
        let shift_code = |code: BindingCode| KeyBinding {
            code,
            ctrl: false,
            alt: false,
            shift: true,
        };

        let mut set = |action: TuiAction, keys: Vec<KeyBinding>| {
            bindings.insert(action, keys);
        };

        set(TuiAction::Quit, vec![plain('q')]);
        set(TuiAction::EnterEdit, vec![plain('i'), solo(Enter)]);
        set(TuiAction::ScrollUp, vec![solo(Up)]);
        set(TuiAction::ScrollDown, vec![solo(Down)]);
        set(TuiAction::HalfPageUp, vec![ctrl('u')]);
        set(TuiAction::HalfPageDown, vec![ctrl('d')]);
        // 对话视口首尾：Ctrl+Home / Ctrl+End（Home/End 归输入框行首/行尾）
        set(TuiAction::ScrollToTop, vec![ctrl_code(Home)]);
        set(TuiAction::ScrollToBottom, vec![ctrl_code(End)]);
        set(TuiAction::LineStart, vec![solo(Home)]);
        set(TuiAction::LineEnd, vec![solo(End)]);
        set(
            TuiAction::JumpPrevPrompt,
            vec![KeyBinding {
                code: Up,
                ctrl: false,
                alt: true,
                shift: false,
            }],
        );
        set(
            TuiAction::JumpNextPrompt,
            vec![KeyBinding {
                code: Down,
                ctrl: false,
                alt: true,
                shift: false,
            }],
        );
        set(TuiAction::SearchNext, vec![plain('n')]);
        set(TuiAction::SearchPrev, vec![plain('N')]);
        set(TuiAction::PageUp, vec![solo(PgUp)]);
        set(TuiAction::PageDown, vec![solo(PgDn)]);
        set(TuiAction::CyclePanel, vec![solo(Tab)]);
        set(TuiAction::TogglePlan, vec![ctrl('p')]);
        set(TuiAction::CyclePermission, vec![solo(BindingCode::BackTab)]);
        set(TuiAction::ToggleThinking, vec![ctrl('t')]);
        set(TuiAction::ClearScreen, vec![ctrl('l')]);
        set(TuiAction::FocusNextCard, vec![plain('o')]);
        set(TuiAction::FocusPrevCard, vec![plain('O')]);
        set(
            TuiAction::ToggleCardExpand,
            vec![solo(Enter), solo(BindingCode::Space)],
        );
        set(TuiAction::Send, vec![solo(Enter), ctrl('s')]);
        // 插话主键（对齐 Claude Code）：Ctrl+Enter 单键直发——生成中立即
        // 注入运行中任务，空闲时与普通发送等价。Ctrl+X → Ctrl+S 和弦保留
        // 为备选（有选区时 Ctrl+X 仍是剪切，见 handle_editing_mode）。
        set(TuiAction::Interject, vec![ctrl_code(Enter)]);
        // 换行：Alt+Enter / Ctrl+J 全平台可用；Shift+Enter 在开启 kitty
        // keyboard protocol 的终端（Windows Terminal ≥1.22 / WezTerm /
        // Alacritty / kitty / ghostty）也可区分——不支持的终端投递裸
        // Enter（→ Send），故该绑定天然无副作用。
        set(
            TuiAction::InsertNewline,
            vec![
                KeyBinding {
                    code: BindingCode::Enter,
                    ctrl: false,
                    alt: true,
                    shift: false,
                },
                ctrl('j'),
                shift_code(Enter),
            ],
        );
        set(TuiAction::QuitEditing, vec![ctrl('c')]);
        set(TuiAction::ExternalEditor, vec![ctrl('g')]);
        // Diff 面板全量/截断切换：Windows 用 Ctrl+O，其它 OS 叠加等效别名
        // （macOS 的 Cmd 在 crossterm 里也映射为 CONTROL，Ctrl+O 双平台通吃；
        // 这里显式声明平台别名是为了语义清晰、便于用户自定义替换）。
        set(TuiAction::ToggleDiffFull, Self::diff_full_keys());
        // 编辑态 ↑↓ 优先移行（§9.18 边界①）：与普通态的 scroll_up/down 共用
        // 物理键不是冲突——冲突检测按模式分组，两边各自生效。
        set(TuiAction::MoveLineUp, vec![solo(Up)]);
        set(TuiAction::MoveLineDown, vec![solo(Down)]);
        let word = |code: BindingCode, use_ctrl: bool| KeyBinding {
            code,
            ctrl: use_ctrl,
            alt: !use_ctrl,
            shift: false,
        };
        set(
            TuiAction::WordLeft,
            vec![
                word(BindingCode::Left, true),
                word(BindingCode::Left, false),
            ],
        );
        set(
            TuiAction::WordRight,
            vec![
                word(BindingCode::Right, true),
                word(BindingCode::Right, false),
            ],
        );
        set(
            TuiAction::DeleteWord,
            vec![
                ctrl('w'),
                KeyBinding {
                    code: BindingCode::Backspace,
                    ctrl: false,
                    alt: true,
                    shift: false,
                },
            ],
        );
        set(
            TuiAction::DeleteWordForward,
            vec![
                KeyBinding {
                    code: C('d'),
                    ctrl: false,
                    alt: true,
                    shift: false,
                },
                KeyBinding {
                    code: BindingCode::Delete,
                    ctrl: false,
                    alt: true,
                    shift: false,
                },
            ],
        );
        // 编辑态 Delete 前向删除：Pi 绑定 delete / shift+delete / ctrl+d。
        // 普通态 ctrl+d 是 HalfPageDown，两者分属不同 ConflictGroup，不冲突。
        set(
            TuiAction::DeleteForward,
            vec![
                solo(BindingCode::Delete),
                shift_code(BindingCode::Delete),
                ctrl('d'),
            ],
        );
        set(TuiAction::KillToEnd, vec![ctrl('k')]);
        set(TuiAction::KillToStart, vec![ctrl('u')]);
        set(TuiAction::Yank, vec![ctrl('y')]);
        set(
            TuiAction::YankPop,
            vec![KeyBinding {
                code: C('y'),
                ctrl: false,
                alt: true,
                shift: false,
            }],
        );
        set(TuiAction::HistorySearch, vec![ctrl('r')]);
        set(TuiAction::Undo, vec![ctrl('z')]);

        // 平台别名：只补充等效键，不替换默认键
        for (action, extra) in Self::platform_extras() {
            bindings.entry(action).or_default().extend(extra);
        }

        Self {
            bindings,
            overridden: std::collections::HashSet::new(),
            diagnostics: Vec::new(),
        }
    }

    /// Diff 面板「全量/截断」切换的默认键
    ///
    /// 各平台统一绑 `Ctrl+O`，并同时注册大小写两个别名：crossterm 对
    /// Ctrl+字母投递的 `KeyCode::Char` 大小写不统一（部分终端投递小写
    /// `'o'`、部分投递大写 `'O'`），而 `KeyBinding::matches` 是大小写精确
    /// 匹配，只绑一个会在某些平台按不响。macOS 的 Cmd 在 crossterm 里同样
    /// 映射为 CONTROL，故无需按 OS 分叉。
    pub fn diff_full_keys() -> Vec<KeyBinding> {
        vec![
            KeyBinding {
                code: BindingCode::Char('o'),
                ctrl: true,
                alt: false,
                shift: false,
            },
            KeyBinding {
                code: BindingCode::Char('O'),
                ctrl: true,
                alt: false,
                shift: false,
            },
        ]
    }

    /// 平台特定的默认绑定**补充**（Pi `platform override`）
    ///
    /// 不同终端对修饰键的投递不一致（Windows Terminal 的删词习惯发
    /// `Ctrl+Backspace`，Unix 是 `Ctrl+W`）。这里按 `cfg(target_os)` 补**别名**，
    /// 让两种投递都能命中同一动作。更多平台差异需真机投递矩阵验证后补（P5），
    /// 不凭空造绑定。
    pub fn platform_extras() -> Vec<(TuiAction, Vec<KeyBinding>)> {
        #[cfg(windows)]
        {
            vec![(
                TuiAction::DeleteWord,
                vec![KeyBinding {
                    code: BindingCode::Backspace,
                    ctrl: true,
                    alt: false,
                    shift: false,
                }],
            )]
        }
        #[cfg(not(windows))]
        {
            Vec::new()
        }
    }

    /// 键事件在该动作的绑定集中吗（查询点：`if keymap.is(key, Action::X)`）
    pub fn is(&self, key: &crossterm::event::KeyEvent, action: TuiAction) -> bool {
        self.bindings
            .get(&action)
            .is_some_and(|keys| keys.iter().any(|b| b.matches(key)))
    }

    /// 某动作的生效绑定（hotkeys 展示）
    pub fn bindings_of(&self, action: TuiAction) -> &[KeyBinding] {
        self.bindings
            .get(&action)
            .map(|v| v.as_slice())
            .unwrap_or(&[])
    }

    /// 给定动作里是否有任一动作的生效绑定与默认表不同
    ///
    /// 提示条联动用。JSON 覆盖与冲突摘除**都算**——冲突裁决会从
    /// 非覆盖动作上摘绑定（quit 重绑到 o 时 focus_next_card 失去 o），
    /// 只看 `overridden` 集合会漏掉这种情况。
    pub fn any_binding_differs(&self, actions: &[TuiAction]) -> bool {
        let default = Self::default_map();
        actions
            .iter()
            .any(|a| self.bindings_of(*a) != default.bindings_of(*a))
    }

    /// 生效键位表的分组文本（模式 × 动作 × 绑定 + 说明）
    ///
    /// TUI `/hotkeys` 与 CLI `sinocode hotkeys` 共用同一口径，避免两处漂移。
    pub fn summary_text(&self) -> String {
        let mut out = String::new();
        for mode in [ModeSet::Both, ModeSet::Normal, ModeSet::Editing] {
            out.push_str(&format!("[{}]\n", mode.label()));
            for action in TuiAction::all() {
                if action.modes() != mode {
                    continue;
                }
                let keys = self.bindings_of(*action);
                let binding = if keys.is_empty() {
                    "(未绑定)".to_string()
                } else {
                    keys.iter()
                        .map(|k| k.label())
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                out.push_str(&format!(
                    "  {:<18} {:<24} {}\n",
                    action.config_name(),
                    binding,
                    action.description()
                ));
            }
        }
        // Esc 是刻意不进键位表的语义锚（见模块头），但底栏不再常驻提示它，
        // 键位表就必须如实列出全部分支，否则「怎么退出/怎么停止」无处可查。
        out.push_str("[语义锚（不可改键）]\n");
        out.push_str(
            "  普通态 Esc：有选区清选区 → 生成中停止本轮 → 空闲退出 TUI；聚焦卡片时取消聚焦\n",
        );
        out.push_str("  编辑态 Esc：有输入选区清选区 → 空输入取回排队消息 → 回普通态\n");
        out.push_str("  审批条 Esc：拒绝本次调用（等同 n）；会话/模型选择器 Esc：取消\n");
        // 插话主键 Ctrl+Enter 已在键位表（Interject）；和弦备选也须可查——
        // 否则用户只知道 Ctrl+S 会发送，不知道还能立即注入。
        out.push_str(
            "  编辑态 Ctrl+Enter：插话（任务执行中立即注入，不打断正在跑的工具；空闲时发送）；\n",
        );
        out.push_str("    输入框为空时把排队中最早一条升级为插话；备选 Ctrl+X → Ctrl+S 同效\n");
        out.push_str("    有输入选区时 Ctrl+X 仍是剪切\n");
        out
    }

    /// 应用 JSON 覆盖（Action 粒度整表替换；调用方先用户级后项目级）
    ///
    /// JSON 形态：`{"scroll_up": ["up", "k"], "focus_next_card": ["o", "ctrl+n"]}`。
    /// 未知动作名 / 坏绑定名 → 该条跳过并记诊断（不阻断其余覆盖）。
    pub fn apply_overrides(&mut self, json: &str, source: &str) {
        let parsed: HashMap<String, Vec<String>> = match serde_json::from_str(json) {
            Ok(p) => p,
            Err(e) => {
                self.diagnostics
                    .push(format!("[{source}] 键位覆盖文件不是合法 JSON: {e}"));
                return;
            }
        };
        for (action_name, specs) in parsed {
            let Some(action) = TuiAction::all()
                .iter()
                .copied()
                .find(|a| a.config_name() == action_name)
            else {
                self.diagnostics
                    .push(format!("[{source}] 未知动作 {action_name:?}，已跳过"));
                continue;
            };
            let mut keys = Vec::new();
            for spec in &specs {
                match KeyBinding::parse(spec) {
                    Some(k) => keys.push(k),
                    None => self.diagnostics.push(format!(
                        "[{source}] 动作 {action_name:?} 的绑定 {spec:?} 无法解析，已跳过"
                    )),
                }
            }
            if keys.is_empty() {
                self.diagnostics.push(format!(
                    "[{source}] 动作 {action_name:?} 的绑定列表为空（或全部无法解析），保留原键位"
                ));
                continue;
            }
            self.bindings.insert(action, keys);
            self.overridden.insert(action);
        }
    }

    /// 冲突检测：同模式下同一绑定出现在两个动作 → 后者移除并记诊断
    ///
    /// 「同模式」按 [`TuiAction::modes`] 判定——Normal 的 enter_edit 与
    /// Editing 的 send 共用 enter 不是冲突；`Both` 的动作与任一模式的
    /// 具体动作撞键才算。在全部覆盖应用完之后调用一次。
    pub fn detect_conflicts(&mut self) {
        // 分组查重：模式 × 焦点态（见 ConflictGroup）。**覆盖过的动作优先**：
        // 先登记被 JSON 覆盖的动作（用户显式意图 > 默认表），后登记默认
        // 动作——后到者的该绑定被移除。语义：用户把 quit 重绑到 o 时，
        // quit 拿走 o，FocusNextCard 的默认 o 被移除并告警。
        // ConflictGroup 把「聚焦态专属」与「未聚焦」分开，因此默认表里
        // EnterEdit（NormalPlain）与 ToggleCardExpand（NormalFocused）
        // 共用 Enter 不会误报冲突。顺序遍历保证结果确定。
        let mut owner: HashMap<(ConflictGroup, KeyBinding), TuiAction> = HashMap::new();
        let mut conflicts: Vec<(TuiAction, KeyBinding, TuiAction)> = Vec::new();
        let mut ordered: Vec<TuiAction> = TuiAction::all()
            .iter()
            .copied()
            .filter(|a| self.overridden.contains(a))
            .collect();
        ordered.extend(
            TuiAction::all()
                .iter()
                .copied()
                .filter(|a| !self.overridden.contains(a)),
        );
        for action in ordered {
            let Some(keys) = self.bindings.get(&action) else {
                continue;
            };
            for key in keys.iter() {
                let group = action.conflict_group();
                match owner.entry((group, key.clone())) {
                    std::collections::hash_map::Entry::Vacant(e) => {
                        e.insert(action);
                    }
                    std::collections::hash_map::Entry::Occupied(_) => {
                        conflicts.push((owner[&(group, key.clone())], key.clone(), action));
                    }
                }
            }
        }
        for (first, key, dup) in conflicts {
            self.diagnostics.push(format!(
                "键位冲突：{} 与 {} 都绑定了 {}（保留 {}，移除 {} 的该绑定）",
                first.config_name(),
                dup.config_name(),
                key.label(),
                first.config_name(),
                dup.config_name(),
            ));
            if let Some(keys) = self.bindings.get_mut(&dup) {
                keys.retain(|k| *k != key);
            }
        }
    }

    /// 从用户级 + 项目级路径加载（项目覆盖用户），缺文件/坏文件宽容降级
    ///
    /// `home` 是用户主目录（`dirs::home_dir()`），用户级文件实际路径是
    /// `~/.sinocode/keybindings.json`；`project_root` 下的路径是
    /// `.sinocode/keybindings.json`。
    pub fn load(home: Option<&Path>, project_root: &Path) -> Self {
        let mut map = Self::default_map();
        let apply_file = |map: &mut Self, path: &Path, source: &str| {
            if !path.exists() {
                return;
            }
            match std::fs::read_to_string(path) {
                Ok(content) => map.apply_overrides(&content, source),
                Err(e) => {
                    map.diagnostics
                        .push(format!("[{source}] 读取 {} 失败: {}", path.display(), e))
                }
            }
        };
        if let Some(home) = home {
            apply_file(
                &mut map,
                &home.join(".sinocode").join("keybindings.json"),
                "用户级",
            );
        }
        apply_file(
            &mut map,
            &project_root.join(".sinocode").join("keybindings.json"),
            "项目级",
        );
        map.detect_conflicts();
        map
    }

    /// 用户级 `keybindings.json` 的规范路径（hotkeys 展示用）
    pub fn user_file(home: Option<&Path>) -> Option<std::path::PathBuf> {
        home.map(|h| h.join(".sinocode").join("keybindings.json"))
    }

    /// 项目级 `keybindings.json` 的规范路径（hotkeys 展示用）
    pub fn project_file(project_root: &Path) -> std::path::PathBuf {
        project_root.join(".sinocode").join("keybindings.json")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode, ctrl: bool, alt: bool) -> crossterm::event::KeyEvent {
        let mut modifiers = KeyModifiers::empty();
        if ctrl {
            modifiers |= KeyModifiers::CONTROL;
        }
        if alt {
            modifiers |= KeyModifiers::ALT;
        }
        crossterm::event::KeyEvent::new(code, modifiers)
    }

    #[test]
    fn default_map_matches_existing_hardcoded_keys() {
        let map = Keymap::default_map();
        // Normal 键位抽查（覆盖既有行为的关键路径）
        assert!(map.is(&key(KeyCode::Char('q'), false, false), TuiAction::Quit));
        assert!(map.is(&key(KeyCode::Char('i'), false, false), TuiAction::EnterEdit));
        assert!(map.is(&key(KeyCode::Enter, false, false), TuiAction::EnterEdit));
        assert!(map.is(
            &key(KeyCode::Char('o'), false, false),
            TuiAction::FocusNextCard
        ));
        assert!(map.is(
            &key(KeyCode::Char('O'), false, false),
            TuiAction::FocusPrevCard
        ));
        assert!(map.is(&key(KeyCode::Char('p'), true, false), TuiAction::TogglePlan));
        // 大小写敏感：小写 o 不命中 FocusPrevCard
        assert!(!map.is(
            &key(KeyCode::Char('o'), false, false),
            TuiAction::FocusPrevCard
        ));
        // Editing 键位抽查
        assert!(map.is(&key(KeyCode::Enter, false, false), TuiAction::Send));
        assert!(map.is(&key(KeyCode::Enter, true, false), TuiAction::Interject));
        assert!(map.is(&key(KeyCode::Char('s'), true, false), TuiAction::Send));
        assert!(map.is(&key(KeyCode::Char('w'), true, false), TuiAction::DeleteWord));
        // 词移动的 ctrl/alt 双形态
        assert!(map.is(&key(KeyCode::Left, true, false), TuiAction::WordLeft));
        assert!(map.is(&key(KeyCode::Left, false, true), TuiAction::WordLeft));
        assert!(!map.is(&key(KeyCode::Left, false, false), TuiAction::WordLeft));
        // 编辑态 ↑↓ = 移行（§9.22）
        assert!(map.is(&key(KeyCode::Up, false, false), TuiAction::MoveLineUp));
        assert!(map.is(&key(KeyCode::Down, false, false), TuiAction::MoveLineDown));
        // 修饰精确：ctrl+o 不命中 FocusNextCard
        assert!(!map.is(
            &key(KeyCode::Char('o'), true, false),
            TuiAction::FocusNextCard
        ));
        // Ctrl+O 切换 Diff 全量视图：大小写两种投递都要命中（曾只绑大写，
        // Windows 上 crossterm 投递小写 'o' 时按不响）。
        for c in ['o', 'O'] {
            assert!(map.is(
                &key(KeyCode::Char(c), true, false),
                TuiAction::ToggleDiffFull
            ));
        }
    }

    #[test]
    fn parse_roundtrips_labels() {
        for spec in [
            "ctrl+o",
            "alt+left",
            "pageup",
            "O",
            "ctrl+alt+enter",
            "home",
            "end",
            "shift+tab",
        ] {
            let b = KeyBinding::parse(spec).unwrap_or_else(|| panic!("{spec} 应可解析"));
            assert_eq!(b.label(), spec);
        }
        assert!(KeyBinding::parse("not a key").is_none());
        assert!(KeyBinding::parse("").is_none());
        assert!(KeyBinding::parse("ctrl+").is_none());
    }

    #[test]
    fn backtab_is_shift_tab_and_does_not_collide_with_tab() {
        let map = Keymap::default_map();
        // crossterm 的真实投递：Unix `ESC [ Z` 与 Windows VK_TAB+SHIFT 都带 SHIFT
        let backtab = crossterm::event::KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT);
        assert!(map.is(&backtab, TuiAction::CyclePermission));
        // 裸 Tab 仍归面板切换，不被 Shift+Tab 抢走
        assert!(map.is(&key(KeyCode::Tab, false, false), TuiAction::CyclePanel));
        assert!(!map.is(&key(KeyCode::Tab, false, false), TuiAction::CyclePermission));
        assert!(!map.is(&backtab, TuiAction::CyclePanel));
        // 两模式共有：普通态与编辑态都能切权限
        assert_eq!(TuiAction::CyclePermission.modes(), ModeSet::Both);
        // `backtab` 与 `shift+tab` 归一到同一绑定，默认表不因写法不同而漂移
        assert_eq!(KeyBinding::parse("backtab"), KeyBinding::parse("shift+tab"));
        assert_eq!(
            map.bindings_of(TuiAction::CyclePermission),
            &[KeyBinding::parse("shift+tab").unwrap()]
        );
        // 默认表自身无冲突：BackTab 与 Tab 是不同键码
        let mut clean = Keymap::default_map();
        clean.detect_conflicts();
        assert!(clean.diagnostics.is_empty(), "{:?}", clean.diagnostics);
        assert!(clean.is(&backtab, TuiAction::CyclePermission));
    }

    #[test]
    fn viewport_scroll_defaults_do_not_steal_editing_keys() {
        let map = Keymap::default_map();
        // 普通态：Ctrl+Home/End 到头/到底，Ctrl+U/Ctrl+D 半页
        assert!(map.is(&key(KeyCode::Home, true, false), TuiAction::ScrollToTop));
        assert!(map.is(&key(KeyCode::End, true, false), TuiAction::ScrollToBottom));
        // 未加修饰的 Home/End 归输入框行首/行尾
        assert!(map.is(&key(KeyCode::Home, false, false), TuiAction::LineStart));
        assert!(map.is(&key(KeyCode::End, false, false), TuiAction::LineEnd));
        assert!(map.is(&key(KeyCode::Char('u'), true, false), TuiAction::HalfPageUp));
        assert!(map.is(
            &key(KeyCode::Char('d'), true, false),
            TuiAction::HalfPageDown
        ));
        // 编辑态 Ctrl+U 仍是剪切至行首（模式隔离，不是冲突）
        assert!(map.is(
            &key(KeyCode::Char('u'), true, false),
            TuiAction::KillToStart
        ));
    }

    #[test]
    fn platform_extras_add_aliases_without_replacing_defaults() {
        let map = Keymap::default_map();
        // 默认 Ctrl+W 删词恒在
        assert!(map.is(&key(KeyCode::Char('w'), true, false), TuiAction::DeleteWord));
        // 平台别名只增不减
        for (_action, extra) in Keymap::platform_extras() {
            assert!(!extra.is_empty(), "平台别名不该是空绑定");
        }
        #[cfg(windows)]
        {
            // Windows：Ctrl+Backspace 也删词
            assert!(map.is(&key(KeyCode::Backspace, true, false), TuiAction::DeleteWord));
        }
    }

    #[test]
    fn overrides_replace_action_keys_granularly() {
        let mut map = Keymap::default_map();
        map.apply_overrides(r#"{"scroll_up": ["up", "k"], "quit": ["ctrl+q"]}"#, "测试");
        assert!(map.is(&key(KeyCode::Up, false, false), TuiAction::ScrollUp));
        assert!(map.is(&key(KeyCode::Char('k'), false, false), TuiAction::ScrollUp));
        // quit 整表替换：q 不再退出，ctrl+q 才退
        assert!(!map.is(&key(KeyCode::Char('q'), false, false), TuiAction::Quit));
        assert!(map.is(&key(KeyCode::Char('q'), true, false), TuiAction::Quit));
        // 未覆盖的动作保持默认
        assert!(map.is(
            &key(KeyCode::Char('o'), false, false),
            TuiAction::FocusNextCard
        ));
    }

    #[test]
    fn bad_overrides_degrade_gracefully() {
        let mut map = Keymap::default_map();
        map.apply_overrides("{ 坏 json", "测试");
        assert!(!map.diagnostics.is_empty());
        let before = map.bindings_of(TuiAction::Quit).to_vec();
        map.apply_overrides(r#"{"quit": []}"#, "测试");
        // 空绑定列表：保留原键位
        assert_eq!(map.bindings_of(TuiAction::Quit), before.as_slice());
        map.apply_overrides(
            r#"{"no_such_action": ["x"], "quit": ["not a key"]}"#,
            "测试",
        );
        assert_eq!(map.bindings_of(TuiAction::Quit), before.as_slice());
        assert!(map.diagnostics.iter().any(|d| d.contains("未知动作")));
    }

    #[test]
    fn conflicts_are_detected_and_resolved() {
        let mut map = Keymap::default_map();
        // 把 quit 重绑到 o——与 FocusNextCard（同 Normal 未聚焦组）冲突
        map.apply_overrides(r#"{"quit": ["o"]}"#, "测试");
        map.detect_conflicts();
        // 覆盖过的动作优先（用户显式意图 > 默认表）：quit 拿 o，
        // FocusNextCard 的默认 o 被移除并告警
        assert!(map.is(&key(KeyCode::Char('o'), false, false), TuiAction::Quit));
        assert!(!map.is(
            &key(KeyCode::Char('o'), false, false),
            TuiAction::FocusNextCard
        ));
        assert!(map.diagnostics.iter().any(|d| d.contains("冲突")));
    }

    #[test]
    fn mode_isolation_means_no_false_conflict() {
        // Normal 的 enter_edit 与 Editing 的 send 都用 enter——模式隔离，不是冲突
        // ↑↓ 同理：普通态归 scroll_up/down、编辑态归 move_line_up/down
        let mut map = Keymap::default_map();
        map.detect_conflicts();
        assert!(map.is(&key(KeyCode::Up, false, false), TuiAction::ScrollUp));
        assert!(map.is(&key(KeyCode::Up, false, false), TuiAction::MoveLineUp));
        assert!(
            !map.diagnostics.iter().any(|d| d.contains("冲突")),
            "默认表不应有冲突: {:?}",
            map.diagnostics
        );
    }

    #[test]
    fn editing_quit_is_separate_from_normal_quit() {
        // Normal 的 q 与 Editing 的 Ctrl+C 是两个动作：共用一个 Quit 会让
        // 编辑态敲 q 直接退出（Quit 的绑定是普通字符 q）
        let map = Keymap::default_map();
        assert!(map.is(&key(KeyCode::Char('q'), false, false), TuiAction::Quit));
        assert!(!map.is(
            &key(KeyCode::Char('q'), false, false),
            TuiAction::QuitEditing
        ));
        assert!(map.is(
            &key(KeyCode::Char('c'), true, false),
            TuiAction::QuitEditing
        ));
        assert!(!map.is(
            &key(KeyCode::Char('c'), false, false),
            TuiAction::QuitEditing
        ));
    }

    #[test]
    fn load_reads_user_then_project_files() {
        // 只碰临时目录，绝不写真实 ~/.sinocode
        let base = std::env::temp_dir().join(format!(
            "sinocode-keymap-load-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let home = base.join("home");
        let project = base.join("project");
        std::fs::create_dir_all(home.join(".sinocode")).unwrap();
        std::fs::create_dir_all(project.join(".sinocode")).unwrap();
        // 用户级把 quit 改成 ctrl+q；项目级再改成 ctrl+x（项目覆盖用户）
        std::fs::write(
            home.join(".sinocode").join("keybindings.json"),
            r#"{"quit": ["ctrl+q"]}"#,
        )
        .unwrap();
        std::fs::write(
            project.join(".sinocode").join("keybindings.json"),
            r#"{"quit": ["ctrl+x"]}"#,
        )
        .unwrap();

        let map = Keymap::load(Some(&home), &project);
        assert!(map.is(&key(KeyCode::Char('x'), true, false), TuiAction::Quit));
        assert!(!map.is(&key(KeyCode::Char('q'), true, false), TuiAction::Quit));
        assert!(!map.is(&key(KeyCode::Char('q'), false, false), TuiAction::Quit));
        assert_eq!(
            Keymap::user_file(Some(&home)).unwrap(),
            home.join(".sinocode").join("keybindings.json")
        );
        assert_eq!(
            Keymap::project_file(&project),
            project.join(".sinocode").join("keybindings.json")
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    /// 带 SHIFT 修饰的键事件（kitty protocol 开启后支持的终端才投递得出）
    fn key_shift(code: KeyCode, ctrl: bool, alt: bool) -> crossterm::event::KeyEvent {
        let mut modifiers = KeyModifiers::empty();
        if ctrl {
            modifiers |= KeyModifiers::CONTROL;
        }
        if alt {
            modifiers |= KeyModifiers::ALT;
        }
        modifiers |= KeyModifiers::SHIFT;
        crossterm::event::KeyEvent::new(code, modifiers)
    }

    #[rustfmt::skip]
    #[test]
    fn shift_enter_is_newline_and_plain_enter_still_sends() {
        let map = Keymap::default_map();
        // Shift+Enter（kitty 协议终端投递）→ InsertNewline，不再误触 Send
        assert!(map.is(&key_shift(KeyCode::Enter, false, false), TuiAction::InsertNewline));
        assert!(!map.is(&key_shift(KeyCode::Enter, false, false), TuiAction::Send));
        // 裸 Enter（不支持 kitty 的终端投递）→ 原有语义不变
        assert!(map.is(&key(KeyCode::Enter, false, false), TuiAction::Send));
        assert!(!map.is(&key(KeyCode::Enter, false, false), TuiAction::InsertNewline));
        // Ctrl+Enter 归插话（不再发送）；Ctrl+J 仍换行
        assert!(map.is(&key(KeyCode::Enter, true, false), TuiAction::Interject));
        assert!(map.is(&key(KeyCode::Char('j'), true, false), TuiAction::InsertNewline));
    }

    #[test]
    fn ctrl_enter_is_interject_not_send() {
        let map = Keymap::default_map();
        let ctrl_enter = key(KeyCode::Enter, true, false);
        assert!(map.is(&ctrl_enter, TuiAction::Interject));
        assert!(
            !map.is(&ctrl_enter, TuiAction::Send),
            "Ctrl+Enter 不能让给发送，否则生成中永远排队"
        );
        // 裸 Enter / Ctrl+S 仍是发送
        assert!(map.is(&key(KeyCode::Enter, false, false), TuiAction::Send));
        assert!(map.is(&key(KeyCode::Char('s'), true, false), TuiAction::Send));
        // 默认表自身无冲突（Interject 与 Send 同模式，撞键会被冲突检测摘掉）
        let mut clean = Keymap::default_map();
        clean.detect_conflicts();
        assert!(clean.diagnostics.is_empty(), "{:?}", clean.diagnostics);
    }

    #[rustfmt::skip]
    #[test]
    fn shift_is_ignored_for_char_keys_and_exact_for_special_keys() {
        let map = Keymap::default_map();
        // 大写 N/O 就是 Shift 打出来的：SHIFT 修饰不挡 Char 绑定
        assert!(map.is(&key_shift(KeyCode::Char('N'), false, false), TuiAction::SearchPrev));
        assert!(map.is(&key_shift(KeyCode::Char('O'), false, false), TuiAction::FocusPrevCard));
        assert!(map.is(&key(KeyCode::Char('N'), false, false), TuiAction::SearchPrev));
        // 非字符键：SHIFT 精确匹配——Shift+Up 不再命中普通态 Up（在支持
        // kitty 的终端里行为收紧；不支持 shift 的终端仍投递裸 Up）
        assert!(!map.is(&key_shift(KeyCode::Up, false, false), TuiAction::ScrollUp));
        assert!(map.is(&key(KeyCode::Up, false, false), TuiAction::ScrollUp));
    }

    #[rustfmt::skip]
    #[test]
    fn shift_enter_parses_from_json_and_labels() {
        let b = KeyBinding::parse("shift+enter").expect("shift+enter 应可解析");
        assert!(b.shift && !b.ctrl && !b.alt);
        assert_eq!(b.label(), "shift+enter");
        assert!(b.matches(&key_shift(KeyCode::Enter, false, false)));
        assert!(!b.matches(&key(KeyCode::Enter, false, false)));
        // 组合顺序无关
        assert_eq!(KeyBinding::parse("ctrl+shift+enter"), KeyBinding::parse("shift+ctrl+enter"));
        // 默认表里 InsertNewline 含 shift+enter 且 label 可读
        let map = Keymap::default_map();
        let labels: Vec<String> = map.bindings_of(TuiAction::InsertNewline).iter().map(|k| k.label()).collect();
        assert!(labels.contains(&"shift+enter".to_string()), "{labels:?}");
    }
}
