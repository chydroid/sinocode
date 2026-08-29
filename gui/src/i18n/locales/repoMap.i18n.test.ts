import { describe, expect, it } from "vitest";
import zh from "./zh-CN";
import en from "./en";

// #10 repo_map 索引失效相关文案：两种语言都必须包含，避免翻译回退
const REPO_MAP_KEYS = [
  "repoMap.stale",
  "repoMap.refresh",
  "repoMap.refreshFailed",
  "repoMap.refreshed",
  "repoMap.alreadyRunning",
];

describe("i18n repoMap keys", () => {
  it("zh-CN 与 en 都完整包含 repoMap 文案键", () => {
    for (const key of REPO_MAP_KEYS) {
      expect(
        zh[key as keyof typeof zh],
        `zh-CN 缺少 ${key}`,
      ).toBeDefined();
      expect(
        en[key as keyof typeof en],
        `en 缺少 ${key}`,
      ).toBeDefined();
    }
  });

  it("占位符与值均非空", () => {
    for (const key of REPO_MAP_KEYS) {
      const z = zh[key as keyof typeof zh] as string;
      const e = en[key as keyof typeof en] as string;
      expect(z.trim().length).toBeGreaterThan(0);
      expect(e.trim().length).toBeGreaterThan(0);
    }
  });
});