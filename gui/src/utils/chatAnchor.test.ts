import { describe, it, expect, beforeEach } from "vitest";
import {
  getChatAreaTop,
  resetChatAreaTopForTest,
  setChatAreaTop,
  subscribeChatAreaTop,
} from "./chatAnchor";

describe("聊天内容区上边缘锚点：TODO 条只能贴齐，不能高于它", () => {
  beforeEach(() => {
    resetChatAreaTopForTest();
  });

  it("发布后能读回，并通知订阅者", () => {
    let notified = 0;
    const unsubscribe = subscribeChatAreaTop(() => {
      notified += 1;
    });

    setChatAreaTop(122);
    expect(getChatAreaTop()).toBe(122);
    expect(notified).toBe(1);

    unsubscribe();
    // 取消订阅后不再收到通知
    setChatAreaTop(130);
    expect(notified).toBe(1);
  });

  it("同值重复发布不触发通知（避免每帧抖动）", () => {
    let notified = 0;
    subscribeChatAreaTop(() => {
      notified += 1;
    });

    setChatAreaTop(122);
    setChatAreaTop(122);
    setChatAreaTop(122.4); // 取整后仍是 122
    expect(notified).toBe(1);
  });

  it("面板被隐藏（测出 0/负值/NaN）时保留上一次有效值", () => {
    setChatAreaTop(122);
    // 仪表盘/纯交互模式下 ChatPanel 用 display:none，rect 全 0
    setChatAreaTop(0);
    setChatAreaTop(null);
    setChatAreaTop(Number.NaN);
    expect(getChatAreaTop()).toBe(122);
  });
});
