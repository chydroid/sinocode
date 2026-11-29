// =============================================================================
// SinoCode GUI - 聊天内容区上边缘锚点
// =============================================================================
//
// 右上角任务进度（TODO）条的顶边必须**刚好**落在聊天内容显示区（消息列表）
// 的上边缘，不能压住上方的会话标签行 / 对话名行，也不能高于它留出空隙。
//
// 为什么不能写成固定像素：消息区上方的行高并不恒定——
//   - 回放进度条出现时多一行（约 40px）；
//   - 会话标签行、对话名行的高度随字号/语言/主题变化；
//   - 窗口 DPI 缩放（zoom）会整体改变布局比例。
// 旧实现用 `fixed top-12`（48px）叠卡片自身 `mt-12`（48px）= 固定 96px，
// 而实际消息区顶边是 122px（标题栏 44 + 标签行 34 + 对话名行 44），
// 于是卡片压住了对话名行 26px（用户反馈「位置又跑高了」）。
//
// 做法：ChatPanel 在布局变化时发布消息区顶边（视口坐标），Toast 订阅后
// 直接用它作为 `top`。这条链与 Toast 的任务进度 store 同构（模块级 store +
// useSyncExternalStore），避免把 Layout/ChatPanel 的尺寸层层透传给 App 层的
// ToastContainer（两者是兄弟节点）。

let chatAreaTop: number | null = null;
const listeners = new Set<() => void>();

/// 发布聊天内容区上边缘（视口像素坐标）。
///
/// `null` 表示「当前不可测量」（面板被 CSS 隐藏、组件卸载）。此时**保留**上一次
/// 的有效值：仪表盘/纯交互模式下 ChatPanel 用 `display:none` 隐藏，测量结果会
/// 退化成 0，若照单全收，卡片会跳到标题栏正下方压住工具/帮助菜单。保留旧值
/// 等价于「卡片停在聊天区原本所在的高度」，与仪表盘内容区的上边缘同高，
/// 不会与仪表盘右上角的刷新/关闭按钮重叠。
export function setChatAreaTop(top: number | null): void {
  const next = top !== null && Number.isFinite(top) && top > 0 ? Math.round(top) : null;
  if (next === null) return;
  if (chatAreaTop === next) return;
  chatAreaTop = next;
  listeners.forEach((listener) => listener());
}

/// 读取当前锚点（测试与 Toast 渲染共用）
export function getChatAreaTop(): number | null {
  return chatAreaTop;
}

/// 订阅锚点变化（供 useSyncExternalStore 使用）
export function subscribeChatAreaTop(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

/// 重置锚点（仅测试使用：避免用例之间互相污染模块级状态）
export function resetChatAreaTopForTest(): void {
  chatAreaTop = null;
  listeners.forEach((listener) => listener());
}
