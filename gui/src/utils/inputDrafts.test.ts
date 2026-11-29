import { describe, it, expect, beforeEach, vi } from "vitest";
import {
  INPUT_DRAFTS_KEY,
  flushInputDrafts,
  readInputDrafts,
  resetInputDraftsForTest,
  saveInputDraft,
  writeInputDrafts,
} from "./inputDrafts";

describe("输入草稿持久化：未发送的输入必须扛得住关闭/重启", () => {
  beforeEach(() => {
    localStorage.clear();
    resetInputDraftsForTest();
    vi.useRealTimers();
  });

  it("记录后立即 flush，就能读回（覆盖「关闭再打开」）", () => {
    const drafts = new Map<string, string>();
    saveInputDraft(drafts, "sess-1", "还没发出去的半句话");
    flushInputDrafts();

    // 模拟进程重启：只剩 localStorage
    expect(localStorage.getItem(INPUT_DRAFTS_KEY)).toContain("还没发出去的半句话");
    const restored = readInputDrafts();
    expect(restored.get("sess-1")).toBe("还没发出去的半句话");
  });

  it("防抖期间触发 pagehide 也强制落盘（窗口关闭前的最后一道保险）", () => {
    const drafts = new Map<string, string>();
    saveInputDraft(drafts, "sess-1", "刚敲完就关了窗口");

    // 不等待防抖，直接模拟窗口关闭
    window.dispatchEvent(new Event("pagehide"));

    expect(readInputDrafts().get("sess-1")).toBe("刚敲完就关了窗口");
  });

  it("切到后台（visibilitychange=hidden）同样强制落盘", () => {
    const drafts = new Map<string, string>();
    saveInputDraft(drafts, "sess-1", "切到后台前的内容");

    Object.defineProperty(document, "visibilityState", {
      configurable: true,
      get: () => "hidden",
    });
    document.dispatchEvent(new Event("visibilitychange"));

    expect(readInputDrafts().get("sess-1")).toBe("切到后台前的内容");
  });

  it("发送后清空该会话草稿，重启不再「恢复」一条已发出去的指令", () => {
    const drafts = new Map<string, string>();
    saveInputDraft(drafts, "sess-1", "这条已发送");
    flushInputDrafts();
    expect(readInputDrafts().has("sess-1")).toBe(true);

    saveInputDraft(drafts, "sess-1", "");
    flushInputDrafts();

    expect(readInputDrafts().has("sess-1")).toBe(false);
    expect(JSON.parse(localStorage.getItem(INPUT_DRAFTS_KEY) ?? "{}")).toEqual({});
  });

  it("多会话各自的草稿互不覆盖", () => {
    const drafts = new Map<string, string>();
    saveInputDraft(drafts, "sess-A", "A 的草稿");
    saveInputDraft(drafts, "sess-B", "B 的草稿");
    flushInputDrafts();

    const restored = readInputDrafts();
    expect(restored.get("sess-A")).toBe("A 的草稿");
    expect(restored.get("sess-B")).toBe("B 的草稿");
  });

  it("存储损坏时退化为空表而不是抛错（草稿坏了不能影响输入）", () => {
    localStorage.setItem(INPUT_DRAFTS_KEY, "{not json");
    expect(readInputDrafts().size).toBe(0);
  });

  it("忽略非字符串值与空串（脏数据不应恢复出乱码输入框）", () => {
    localStorage.setItem(
      INPUT_DRAFTS_KEY,
      JSON.stringify({ ok: "正常", empty: "", bad: 42 }),
    );
    const restored = readInputDrafts();
    expect(restored.get("ok")).toBe("正常");
    expect(restored.has("empty")).toBe(false);
    expect(restored.has("bad")).toBe(false);
  });

  it("整表写回只保留非空草稿", () => {
    const drafts = new Map<string, string>([
      ["a", "有内容"],
      ["b", ""],
    ]);
    writeInputDrafts(drafts);
    expect(JSON.parse(localStorage.getItem(INPUT_DRAFTS_KEY) ?? "{}")).toEqual({
      a: "有内容",
    });
  });
});
