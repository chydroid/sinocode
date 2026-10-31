import { describe, expect, it } from "vitest";
import { decideFollowOnScroll, type ScrollFollowInput } from "./chatScrollFollow";

/** 视口 500px、内容 2000px 的列表（最大 scrollTop = 1500） */
function input(overrides: Partial<ScrollFollowInput> = {}): ScrollFollowInput {
  return {
    scrollTop: 1500,
    previousScrollTop: 1500,
    scrollHeight: 2000,
    clientHeight: 500,
    programmatic: false,
    gestureActive: false,
    paused: false,
    ...overrides,
  };
}

describe("decideFollowOnScroll", () => {
  it("用户上翻离开底部 → 暂停跟随", () => {
    expect(
      decideFollowOnScroll(input({ scrollTop: 1000, previousScrollTop: 1200, gestureActive: true }))
    ).toBe("pause");
  });

  it("上翻但仍贴近底部（<100px）→ 继续跟随", () => {
    expect(
      decideFollowOnScroll(input({ scrollTop: 1480, previousScrollTop: 1500, gestureActive: true }))
    ).toBe(null);
  });

  it("没有用户手势的上移（布局重排/滚动锚定）→ 不暂停", () => {
    expect(
      decideFollowOnScroll(input({ scrollTop: 1000, previousScrollTop: 1200, gestureActive: false }))
    ).toBe(null);
  });

  it("程序化贴底产生的 scroll 事件 → 不暂停", () => {
    expect(
      decideFollowOnScroll(
        input({ scrollTop: 1000, previousScrollTop: 1200, gestureActive: true, programmatic: true })
      )
    ).toBe(null);
  });

  it("已在暂停状态再次上翻 → 保持暂停（不重复切换）", () => {
    expect(
      decideFollowOnScroll(
        input({ scrollTop: 800, previousScrollTop: 1000, gestureActive: true, paused: true })
      )
    ).toBe(null);
  });

  it("用户滚回底部（gap<=24）→ 恢复跟随", () => {
    expect(
      decideFollowOnScroll(input({ scrollTop: 1500, previousScrollTop: 1200, paused: true }))
    ).toBe("resume");
  });

  it("远离底部时向下滚动（还没回到底部）→ 维持暂停", () => {
    expect(
      decideFollowOnScroll(
        input({ scrollTop: 1200, previousScrollTop: 1000, gestureActive: true, paused: true })
      )
    ).toBe(null);
  });

  it("未暂停且本就在底部 → 无动作", () => {
    expect(decideFollowOnScroll(input())).toBe(null);
  });
});
