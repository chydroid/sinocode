import { describe, it, expect } from "vitest";
import { readFileSync } from "node:fs";
import { join } from "node:path";

/**
 * 压缩进度「正在压缩上下文...」动效规格（2026-12-20 用户要求）：
 * 文字向左滑 50px → 向右滑 100px → 回到原位，一个循环 5 秒；
 * 原来的金色扫光不够明显，已被这条滑动动效取代。
 *
 * 纯样式没有行为分支可断言，用静态源码契约守住关键数字（位移 / 时长 /
 * 阶段切分），避免后续调样式时无意改回扫光或改错位移与周期。
 */
const css = readFileSync(
  join(__dirname, "../../index.css"),
  "utf-8"
).replace(/\r\n/g, "\n");
const source = readFileSync(join(__dirname, "message-item.tsx"), "utf-8").replace(
  /\r\n/g,
  "\n"
);

describe("压缩进度文字滑动动效", () => {
  it("提示行改用 compaction-progress-slide，旧的扫光类已移除", () => {
    expect(source).toContain("compaction-progress-slide");
    expect(source).not.toContain("compaction-progress-shimmer");
    expect(css).not.toContain("compaction-gold-sweep");
  });

  it("一个循环 5 秒：0→-50px（25%）→+50px（75%）→回 0（100%）", () => {
    expect(css).toContain("@keyframes compaction-text-slide {");
    expect(css).toContain("animation: compaction-text-slide 5s");
    expect(css).toContain("0% { transform: translateX(0); }");
    expect(css).toContain("25% { transform: translateX(-50px); }");
    expect(css).toContain("75% { transform: translateX(50px); }");
    expect(css).toContain("100% { transform: translateX(0); }");
  });

  it("文字保持主题金色；减弱动效偏好下不做位移，改为透明度呼吸", () => {
    expect(css).toContain("color: var(--compaction-text-gold);");
    expect(css).toContain("@keyframes compaction-text-breathe {");
    expect(css).toContain(
      "animation: compaction-text-breathe 1.8s ease-in-out infinite;"
    );
    expect(css).toContain("color: var(--warning);");
    // 减少动效块里不得出现位移（位移会让晕动用户不适）；只保留透明度呼吸，
    // 否则整行完全静止，用户会以为压缩卡死（2026-12-27 反馈）。
    const reduce = css.slice(
      css.indexOf(
        "@media (prefers-reduced-motion: reduce) {\n  .compaction-progress-slide"
      )
    );
    expect(reduce).not.toBe("");
    const block = reduce.slice(0, reduce.indexOf("}\n}") + 3);
    expect(block).not.toContain("translateX");
    expect(block).toContain("compaction-text-breathe");
  });
});
