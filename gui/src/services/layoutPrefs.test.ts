import { describe, it, expect, beforeEach, vi, afterEach } from "vitest";
import {
  LAYOUT_STORAGE_KEY,
  clampPref,
  loadLayoutPrefs,
  loadStartupLayoutPrefs,
  saveLayoutPrefs,
} from "./layoutPrefs";

beforeEach(() => {
  localStorage.clear();
});

afterEach(() => {
  vi.restoreAllMocks();
});

describe("layoutPrefs 布局偏好持久化", () => {
  it("从未保存过时返回空片段（由调用方套缺省值）", () => {
    expect(loadLayoutPrefs()).toEqual({});
    expect(loadStartupLayoutPrefs()).toEqual({});
  });

  it("保存后可完整读回", () => {
    saveLayoutPrefs({
      fileTreeCollapsed: true,
      fileTreeWidth: 300,
      chatPanelWidth: 600,
      rightPanelCollapsed: true,
      terminalHeight: 260,
    });
    expect(loadLayoutPrefs()).toEqual({
      fileTreeCollapsed: true,
      fileTreeWidth: 300,
      chatPanelWidth: 600,
      rightPanelCollapsed: true,
      terminalHeight: 260,
    });
  });

  it("合并写入：只覆盖传入字段，保留既有字段", () => {
    saveLayoutPrefs({ fileTreeWidth: 300, fileTreeCollapsed: true });
    saveLayoutPrefs({ rightPanelCollapsed: true });
    expect(loadLayoutPrefs()).toEqual({
      fileTreeWidth: 300,
      fileTreeCollapsed: true,
      rightPanelCollapsed: true,
    });
  });

  it("启动恢复丢弃 AI 面板折叠状态（每次打开都展开），其它布局照常恢复", () => {
    saveLayoutPrefs({
      fileTreeCollapsed: true,
      fileTreeWidth: 300,
      chatPanelWidth: 600,
      rightPanelCollapsed: true,
      terminalHeight: 260,
    });
    // 持久化内容里确实有隐藏状态
    expect(loadLayoutPrefs().rightPanelCollapsed).toBe(true);
    // 启动恢复时被丢弃：AI 面板必须展开
    const startup = loadStartupLayoutPrefs();
    expect(startup.rightPanelCollapsed).toBeUndefined();
    expect(startup.fileTreeCollapsed).toBe(true);
    expect(startup.fileTreeWidth).toBe(300);
    expect(startup.chatPanelWidth).toBe(600);
    expect(startup.terminalHeight).toBe(260);
  });

  it("坏 JSON / 非对象 / 坏字段宽容降级，不抛异常", () => {
    localStorage.setItem(LAYOUT_STORAGE_KEY, "{oops");
    expect(loadLayoutPrefs()).toEqual({});

    localStorage.setItem(LAYOUT_STORAGE_KEY, JSON.stringify(["x"]));
    expect(loadLayoutPrefs()).toEqual({});

    localStorage.setItem(LAYOUT_STORAGE_KEY, JSON.stringify({ fileTreeCollapsed: "yes" }));
    expect(loadLayoutPrefs()).toEqual({});

    localStorage.setItem(
      LAYOUT_STORAGE_KEY,
      JSON.stringify({ fileTreeWidth: "300", chatPanelWidth: null, terminalHeight: -5 })
    );
    expect(loadLayoutPrefs()).toEqual({ terminalHeight: -5 });
  });

  it("localStorage 写入失败时静默忽略", () => {
    vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new Error("quota exceeded");
    });
    expect(() => saveLayoutPrefs({ fileTreeCollapsed: true })).not.toThrow();
  });

  it("clampPref 夹取越界/非法数值", () => {
    expect(clampPref(undefined, 200, 760, 520)).toBe(520);
    expect(clampPref(Number.NaN, 200, 760, 520)).toBe(520);
    expect(clampPref(Number.POSITIVE_INFINITY, 200, 760, 520)).toBe(520);
    expect(clampPref(100, 200, 760, 520)).toBe(200);
    expect(clampPref(999, 200, 760, 520)).toBe(760);
    expect(clampPref(300, 200, 760, 520)).toBe(300);
  });
});
