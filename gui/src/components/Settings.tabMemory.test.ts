import { describe, it, expect } from "vitest";
import { readFileSync } from "node:fs";
import { join } from "node:path";

/**
 * 设置页标签记忆的接线断言（回归：切到文件预览后再回到设置页，曾总是跳回
 * 「模型设置」——设置页是编辑器工具标签，切换标签会卸载重挂，组件内 useState
 * 初值归零）。
 *
 * Settings.tsx 有 4500+ 行，渲染它需要 mock 大量 Tauri invoke 与配置状态，
 * 成本高且脆弱；恢复/写回逻辑本身已由 settingsTabState.test.ts 做行为测试，
 * 这里只静态断言生产代码真的接上了这两个调用点，防止后续重构静默删掉。
 */
const source = readFileSync(join(__dirname, "Settings.tsx"), "utf-8");

describe("设置页标签记忆接线", () => {
  it("挂载时从持久化恢复主标签与模型子标签", () => {
    // 用正则容忍换行折叠，但要求 key 紧跟调用括号，import 语句不会误命中
    expect(source).toMatch(/loadStoredTab\(\s*SETTINGS_LAST_TAB_STORAGE_KEY/);
    expect(source).toMatch(/loadStoredTab\(\s*SETTINGS_LAST_MODEL_SUBTAB_STORAGE_KEY/);
  });

  it("标签变化时写回持久化", () => {
    expect(source).toMatch(/storeTab\(\s*SETTINGS_LAST_TAB_STORAGE_KEY,\s*activeTab/);
    expect(source).toMatch(/storeTab\(\s*SETTINGS_LAST_MODEL_SUBTAB_STORAGE_KEY,\s*modelSubTab/);
  });
});
