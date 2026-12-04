import { describe, expect, it } from "vitest";
import {
  SETTINGS_LAST_MODEL_SUBTAB_STORAGE_KEY,
  SETTINGS_LAST_TAB_STORAGE_KEY,
  loadStoredTab,
  storeTab,
  type StringStorage,
} from "./settingsTabState";

const TABS = ["model", "appearance", "mcp"] as const;
const SUB_TABS = ["text", "image", "video"] as const;

function fakeStorage(initial: Record<string, string> = {}): StringStorage & {
  data: Record<string, string>;
} {
  const data = { ...initial };
  return {
    data,
    getItem: (key) => (key in data ? data[key] : null),
    setItem: (key, value) => {
      data[key] = value;
    },
  };
}

describe("设置页标签记忆", () => {
  it("恢复上次停留的合法主标签", () => {
    const storage = fakeStorage({ [SETTINGS_LAST_TAB_STORAGE_KEY]: "appearance" });
    expect(loadStoredTab(SETTINGS_LAST_TAB_STORAGE_KEY, TABS, "model", storage)).toBe("appearance");
  });

  it("恢复上次停留的合法模型子标签", () => {
    const storage = fakeStorage({ [SETTINGS_LAST_MODEL_SUBTAB_STORAGE_KEY]: "video" });
    expect(
      loadStoredTab(SETTINGS_LAST_MODEL_SUBTAB_STORAGE_KEY, SUB_TABS, "text", storage)
    ).toBe("video");
  });

  it("没有记忆时回退默认标签", () => {
    expect(loadStoredTab(SETTINGS_LAST_TAB_STORAGE_KEY, TABS, "model", fakeStorage())).toBe("model");
  });

  it("脏值 / 旧版本已删除的标签回退默认标签，不切到不存在的标签", () => {
    const storage = fakeStorage({ [SETTINGS_LAST_TAB_STORAGE_KEY]: "image_model" });
    expect(loadStoredTab(SETTINGS_LAST_TAB_STORAGE_KEY, TABS, "model", storage)).toBe("model");
    const junk = fakeStorage({ [SETTINGS_LAST_TAB_STORAGE_KEY]: "not_a_tab" });
    expect(loadStoredTab(SETTINGS_LAST_TAB_STORAGE_KEY, TABS, "model", junk)).toBe("model");
  });

  it("记住标签后再读取能拿到同一个值（往返）", () => {
    const storage = fakeStorage();
    storeTab(SETTINGS_LAST_TAB_STORAGE_KEY, "appearance", storage);
    expect(storage.data[SETTINGS_LAST_TAB_STORAGE_KEY]).toBe("appearance");
    expect(loadStoredTab(SETTINGS_LAST_TAB_STORAGE_KEY, TABS, "model", storage)).toBe("appearance");
    storeTab(SETTINGS_LAST_TAB_STORAGE_KEY, "mcp", storage);
    expect(loadStoredTab(SETTINGS_LAST_TAB_STORAGE_KEY, TABS, "model", storage)).toBe("mcp");
  });

  it("存储抛异常时静默降级：读取回退默认值，写入不抛出", () => {
    const broken: StringStorage = {
      getItem: () => {
        throw new Error("storage unavailable");
      },
      setItem: () => {
        throw new Error("quota exceeded");
      },
    };
    expect(loadStoredTab(SETTINGS_LAST_TAB_STORAGE_KEY, TABS, "model", broken)).toBe("model");
    expect(() => storeTab(SETTINGS_LAST_TAB_STORAGE_KEY, "appearance", broken)).not.toThrow();
  });

  it("存储不可用（null）时同样静默降级", () => {
    expect(loadStoredTab(SETTINGS_LAST_TAB_STORAGE_KEY, TABS, "model", null)).toBe("model");
    expect(() => storeTab(SETTINGS_LAST_TAB_STORAGE_KEY, "appearance", null)).not.toThrow();
  });
});
