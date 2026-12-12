import { describe, it, expect } from "vitest";
import { readFileSync } from "node:fs";
import { join } from "node:path";

/**
 * 设置项开关固定在右侧（参照「更新 → 允许自动更新」的布局）。
 *
 * 回归背景（2026-12-12 用户反馈）：安全与沙箱的「网络访问」「沙箱严格模式」、
 * 外观的「折叠完成任务过程」「思考等待提示」，开关原先堆在说明文字下方左侧；
 * 用户要求统一成卡片行——标题+描述在左、开关靠右。
 *
 * Settings.tsx 已 5000+ 行，渲染需要 mock 大量 Tauri invoke 与配置状态
 * （同 Settings.providerUnified.test.ts 的理由），这里用静态源码断言守住
 * 接线：四个设置项必须走 `card` + `trailing` 形态，且卡片行样式真实存在。
 */
const source = readFileSync(join(__dirname, "Settings.tsx"), "utf-8").replace(
  /\r\n/g,
  "\n"
);

/** 取从某个设置项标签开始的一段源码（窗口足够覆盖一个 SettingField 的 props） */
const fieldOf = (label: string): string => {
  const at = source.indexOf(label);
  if (at < 0) throw new Error(`未找到设置项：${label}`);
  return source.slice(at, at + 460);
};

const CARD_ITEMS = [
  'label="网络访问"',
  'label="沙箱严格模式"',
  'label={t("settings.appearance.collapse_completed_process")}',
  'label={t("settings.appearance.thinking_tips")}',
];

describe("设置项开关固定在右侧（卡片行形态）", () => {
  it("SettingField 的 card 形态：标题/描述在左、控件在右", () => {
    expect(source).toMatch(/if \(card\) \{/);
    expect(source).toMatch(
      /if \(card\) \{[\s\S]{0,700}?justify-between[\s\S]{0,200}?bg-surface-hover/
    );
    // 右侧控件列不可被长描述挤压
    expect(source).toMatch(/trailing && <div className="shrink-0/);
  });

  for (const label of CARD_ITEMS) {
    it(`${label} 使用 card + trailing 开关`, () => {
      const field = fieldOf(label);
      expect(field).toMatch(/\n\s+card\n/);
      expect(field).toMatch(/trailing=\{\s*<ToggleSwitch/);
    });
  }

  it("思考等待提示的开关只出现在右侧 trailing，正文不再重复一个", () => {
    const field = fieldOf('label={t("settings.appearance.thinking_tips")}');
    const hits = field.match(/thinkingTips\.enabled/g) ?? [];
    expect(hits).toHaveLength(1);
  });
});
