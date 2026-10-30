// =============================================================================
// SinoCode TUI - UI 组件抽象（借鉴 Pi `Component::render`）
// =============================================================================
// 渲染层此前是 8 个签名相近的自由函数，`ui()` 直接逐个调用。这里收成统一的
// [`Component`] trait：每个区域（标题栏/对话区/审批条/输入框/快捷栏/侧栏）都是
// 一个组件，`ui()` 只做**布局**（谁在哪、多高）再把矩形交给组件画。
//
// 价值不在这一批换掉绘制逻辑（渲染测试逐帧锁着输出，改绘制必炸），而在**结构**：
// - 统一接口：加一个新面板 = 实现一个 `Component`，不动 `ui()`；
// - 分层：`StatusBar`（标题+快捷）/ `EditorHost`（输入）/ `ChatView`（对话）
//   / 面板各司其职，与 Pi 的 Component/EditorHost/StatusBar 分层对齐；
// - 可测：组件可单独渲染到 TestBackend（`render_tests` 已覆盖组合路径）。
//
// 组件**只画不布局、不改状态**（沿用渲染层「读 App、不改它」的约定）。

use ratatui::{layout::Rect, Frame};

use super::App;

/// UI 组件：把自己画进给定矩形
pub(super) trait Component {
    /// 在 `area` 内绘制本组件
    fn render(&self, f: &mut Frame, area: Rect, app: &App);
}
