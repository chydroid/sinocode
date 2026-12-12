import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  BUILTIN_THINKING_TIPS,
  DEFAULT_THINKING_TIPS_SETTINGS,
  MAX_CUSTOM_TIP_CHARS,
  THINKING_TIP_FONT_SIZE_MAX,
  THINKING_TIP_FONT_SIZE_MIN,
  THINKING_TIP_INTERVAL_MS,
  THINKING_TIPS_CHANGED_EVENT,
  THINKING_TIPS_STORAGE_KEY,
  __resetThinkingTipRotationForTest,
  applyThinkingTipsSettings,
  buildThinkingTipPool,
  createTipPicker,
  getThinkingTipSnapshot,
  loadThinkingTipsSettings,
  normalizeThinkingTipsSettings,
  parseCustomTips,
  saveThinkingTipsSettings,
  subscribeThinkingTipRotation,
  type ThinkingTipsSettings,
} from "./thinkingTips";

const settings = (overrides: Partial<ThinkingTipsSettings> = {}): ThinkingTipsSettings => ({
  ...DEFAULT_THINKING_TIPS_SETTINGS,
  ...overrides,
});

describe("内置提示词库", () => {
  it("约 100 条、互不重复，长度在 10–25 字之间", () => {
    expect(BUILTIN_THINKING_TIPS.length).toBe(100);
    expect(new Set(BUILTIN_THINKING_TIPS).size).toBe(BUILTIN_THINKING_TIPS.length);
    for (const tip of BUILTIN_THINKING_TIPS) {
      expect(tip.length).toBeGreaterThanOrEqual(10);
      expect(tip.length).toBeLessThanOrEqual(25);
    }
  });
});

describe("parseCustomTips", () => {
  it("去空白、去空行、保序去重", () => {
    expect(parseCustomTips("  abandon 放弃  \n\n perseverance 毅力 \nabandon 放弃")).toEqual([
      "abandon 放弃",
      "perseverance 毅力",
    ]);
  });

  it("超长单条截断到上限并加省略号", () => {
    const [tip] = parseCustomTips("字".repeat(MAX_CUSTOM_TIP_CHARS + 20));
    expect(tip.length).toBe(MAX_CUSTOM_TIP_CHARS + 1);
    expect(tip.endsWith("…")).toBe(true);
  });

  it("空输入返回空数组", () => {
    expect(parseCustomTips("")).toEqual([]);
    expect(parseCustomTips("  \n \n")).toEqual([]);
  });
});

describe("normalizeThinkingTipsSettings", () => {
  it("非法输入回落到默认值", () => {
    expect(normalizeThinkingTipsSettings(null)).toEqual(DEFAULT_THINKING_TIPS_SETTINGS);
    expect(normalizeThinkingTipsSettings({ enabled: "yes", mode: "xx", customText: 42, order: "rand" })).toEqual(
      DEFAULT_THINKING_TIPS_SETTINGS,
    );
  });

  it("颜色只接受 #rrggbb，非法值回落到主题默认", () => {
    expect(normalizeThinkingTipsSettings({ color: "#22D3EE" }).color).toBe("#22D3EE");
    expect(normalizeThinkingTipsSettings({ color: "red; background:url(x)" }).color).toBe("");
    expect(normalizeThinkingTipsSettings({ color: "#abc" }).color).toBe("");
  });

  it("字体样式仅接受 italic / normal，其余回落斜体", () => {
    expect(normalizeThinkingTipsSettings({ fontStyle: "normal" }).fontStyle).toBe("normal");
    expect(normalizeThinkingTipsSettings({ fontStyle: "bold" }).fontStyle).toBe("italic");
  });

  it("字号限制在 8–24px，非法值回落默认 14px", () => {
    expect(normalizeThinkingTipsSettings({ fontSize: 20 }).fontSize).toBe(20);
    expect(normalizeThinkingTipsSettings({ fontSize: 8 }).fontSize).toBe(THINKING_TIP_FONT_SIZE_MIN);
    expect(normalizeThinkingTipsSettings({ fontSize: 24 }).fontSize).toBe(THINKING_TIP_FONT_SIZE_MAX);
    expect(normalizeThinkingTipsSettings({ fontSize: 2 }).fontSize).toBe(THINKING_TIP_FONT_SIZE_MIN);
    expect(normalizeThinkingTipsSettings({ fontSize: 99 }).fontSize).toBe(THINKING_TIP_FONT_SIZE_MAX);
    expect(normalizeThinkingTipsSettings({ fontSize: 13.6 }).fontSize).toBe(14);
    expect(normalizeThinkingTipsSettings({ fontSize: "20" }).fontSize).toBe(14);
  });

  it("字体族去控制字符、限长，非字符串回落空", () => {
    expect(normalizeThinkingTipsSettings({ fontFamily: "  Georgia, serif  " }).fontFamily).toBe("Georgia, serif");
    expect(normalizeThinkingTipsSettings({ fontFamily: `A${String.fromCharCode(0)}B` }).fontFamily).toBe("AB");
    expect(normalizeThinkingTipsSettings({ fontFamily: 42 }).fontFamily).toBe("");
  });

  it("保留合法字段", () => {
    expect(
      normalizeThinkingTipsSettings({ enabled: false, mode: "mixed", customText: "a", order: "sequential" }),
    ).toEqual({
        enabled: false,
        mode: "mixed",
        customText: "a",
        order: "sequential",
        fontStyle: "italic",
        fontSize: 14,
        fontFamily: "",
        color: "",
      });
  });
});

describe("候选池", () => {
  it("内置模式只用内置条目", () => {
    expect(buildThinkingTipPool(settings({ mode: "builtin", customText: "我的词条" }))).toEqual([
      ...BUILTIN_THINKING_TIPS,
    ]);
  });

  it("仅自定义模式只用自定义条目", () => {
    expect(buildThinkingTipPool(settings({ mode: "custom", customText: "abandon\nperseverance" }))).toEqual([
      "abandon",
      "perseverance",
    ]);
  });

  it("自定义为空时回落到内置，避免一片空白", () => {
    expect(buildThinkingTipPool(settings({ mode: "custom", customText: "  " }))).toEqual([
      ...BUILTIN_THINKING_TIPS,
    ]);
  });

  it("混合模式把自定义追加在内置之后", () => {
    const pool = buildThinkingTipPool(settings({ mode: "mixed", customText: "我的词条" }));
    expect(pool.length).toBe(BUILTIN_THINKING_TIPS.length + 1);
    expect(pool[pool.length - 1]).toBe("我的词条");
  });
});

describe("createTipPicker", () => {
  it("洗牌模式一轮内覆盖全部条目不重复，跨轮不与上一条相同", () => {
    const pool = ["a", "b", "c", "d", "e"];
    const pick = createTipPicker(pool, Math.random, "shuffle");
    const firstRound = Array.from({ length: pool.length }, () => pick());
    expect(new Set(firstRound)).toEqual(new Set(pool));
    const next = pick();
    expect(next).not.toBe(firstRound[firstRound.length - 1]);
  });

  it("顺序模式按列表循环，不依赖随机数", () => {
    const pick = createTipPicker(["一", "二", "三"], () => 0.99, "sequential");
    expect([pick(), pick(), pick(), pick()]).toEqual(["一", "二", "三", "一"]);
  });

  it("空池返回 null", () => {
    expect(createTipPicker([])()).toBeNull();
  });
});

describe("设置持久化", () => {
  beforeEach(() => {
    localStorage.clear();
  });

  it("保存后可读回，并派发变更事件", () => {
    const listener = vi.fn();
    window.addEventListener(THINKING_TIPS_CHANGED_EVENT, listener);
    const next = saveThinkingTipsSettings(settings({ enabled: false, mode: "custom", customText: "考研词汇" }));
    expect(next).toEqual({
      enabled: false,
      mode: "custom",
      customText: "考研词汇",
      order: "shuffle",
      fontStyle: "italic",
      fontSize: 14,
      fontFamily: "",
      color: "",
    });
    expect(loadThinkingTipsSettings()).toEqual(next);
    expect(listener).toHaveBeenCalledTimes(1);
    window.removeEventListener(THINKING_TIPS_CHANGED_EVENT, listener);
  });

  it("损坏的存储内容按默认值降级", () => {
    localStorage.setItem(THINKING_TIPS_STORAGE_KEY, "{oops");
    expect(loadThinkingTipsSettings()).toEqual(DEFAULT_THINKING_TIPS_SETTINGS);
  });
});

describe("轮播状态 store", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    __resetThinkingTipRotationForTest();
  });

  afterEach(() => {
    __resetThinkingTipRotationForTest();
    vi.useRealTimers();
  });

  it("启用后立即产出第一条，每 4.5 秒轮换", () => {
    applyThinkingTipsSettings(settings({ mode: "custom", customText: "第一条\n第二条", order: "sequential" }));
    const seen: Array<string | null> = [];
    const unsubscribe = subscribeThinkingTipRotation(() => seen.push(getThinkingTipSnapshot()));
    expect(getThinkingTipSnapshot()).toBe("第一条");
    vi.advanceTimersByTime(THINKING_TIP_INTERVAL_MS);
    expect(seen).toContain("第二条");
    unsubscribe();
  });

  it("关闭后快照清空，订阅者收到通知", () => {
    applyThinkingTipsSettings(settings({ mode: "custom", customText: "唯一一条" }));
    const listener = vi.fn();
    const unsubscribe = subscribeThinkingTipRotation(listener);
    applyThinkingTipsSettings(settings({ enabled: false, mode: "custom", customText: "唯一一条" }));
    expect(getThinkingTipSnapshot()).toBeNull();
    expect(listener).toHaveBeenCalled();
    unsubscribe();
  });

  it("同一份设置重复应用不打断当前节奏", () => {
    const cfg = settings({ mode: "custom", customText: "甲\n乙", order: "sequential" });
    applyThinkingTipsSettings(cfg);
    const unsubscribe = subscribeThinkingTipRotation(() => {});
    vi.advanceTimersByTime(THINKING_TIP_INTERVAL_MS);
    expect(getThinkingTipSnapshot()).toBe("乙");
    applyThinkingTipsSettings(cfg);
    // 重复应用不应重置回第一条
    expect(getThinkingTipSnapshot()).toBe("乙");
    unsubscribe();
  });
});
