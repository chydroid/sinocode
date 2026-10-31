// 流式输出期间「自动跟随最新 / 暂停跟随」的判定。
//
// 为什么不能只看 Virtuoso 的 atBottomStateChange：
// 流式追加会让它内部的 atBottom 早在用户上翻之前就变成 false（高度增长导致），
// 用户随后上翻不再产生「状态变化」回调，暂停标记永远立不起来；等手势停止、
// 惯性结束后，定时钉底与 followOutput 又把视口拽回底部——表现就是「刚往上
// 翻看历史，来一条新输出就跳回最新」。
//
// 因此改用每次 scroll 都能拿到的真实信号：
//   用户手势有效期内 + scrollTop 确实变小 + 离底距离超过阈值 → 暂停跟随；
//   回到离底阈值内 → 恢复跟随。
// 程序化贴底（followOutput / 定时钉底）产生的 scroll 事件在免疫窗口内忽略。

/** 离底超过该距离、且上移来自真实手势 → 暂停跟随 */
export const AWAY_FROM_BOTTOM_PX = 100;
/** 回到离底该距离内 → 恢复自动跟随（与上面拉开滞回，避免临界处反复切换） */
export const REATTACH_BOTTOM_PX = 24;

export type FollowDecision = "pause" | "resume" | null;

export interface ScrollFollowInput {
  /** 本次 scroll 事件后的 scrollTop */
  scrollTop: number;
  /** 上一次记录的 scrollTop */
  previousScrollTop: number;
  scrollHeight: number;
  clientHeight: number;
  /** 本次滚动处于程序化贴底的免疫窗口内 */
  programmatic: boolean;
  /** 滚动条拖拽中，或用户滚动手势仍在有效期内 */
  gestureActive: boolean;
  /** 当前是否已经处于暂停跟随状态 */
  paused: boolean;
}

/** 返回需要执行的状态切换；null 表示维持现状 */
export function decideFollowOnScroll(input: ScrollFollowInput): FollowDecision {
  const { scrollTop, previousScrollTop, scrollHeight, clientHeight } = input;
  const gap = scrollHeight - scrollTop - clientHeight;
  const movedUp = scrollTop < previousScrollTop;
  if (movedUp && !input.programmatic && input.gestureActive && gap > AWAY_FROM_BOTTOM_PX) {
    return input.paused ? null : "pause";
  }
  if (gap <= REATTACH_BOTTOM_PX) {
    return input.paused ? "resume" : null;
  }
  return null;
}
