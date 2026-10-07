import { describe, it, expect } from "vitest";
import { readFileSync } from "node:fs";
import { join } from "node:path";

/**
 * provider 编辑对话框的关闭方式约束（v1.0.442）
 *
 * # 为什么用静态源码断言而不是渲染测试
 *
 * Settings.tsx 有 4500+ 行，渲染它需要 mock 大量 Tauri invoke 与配置状态，
 * 成本高且脆弱。本约束的本质是「JSX 上不得出现某个 prop」，
 * 静态断言精准且不会因无关重构而失效。
 *
 * # 背景：这是数据丢失级缺陷
 *
 * 遮罩 div 曾绑 `onClick={closeProviderDialog}`，用户点对话框外的遮罩，
 * 整个弹窗消失 —— 编辑到一半的地址、密钥、模型列表全部丢失且无确认。
 * 用户明确要求：**唯一关闭方式是右上角关闭按钮**。
 */
const SETTINGS_PATH = join(__dirname, "Settings.tsx");
const source = readFileSync(SETTINGS_PATH, "utf-8");

/**
 * 取出 provider 对话框那段 JSX。
 *
 * 锚点必须用 `{/* 提供商管理对话框` 这个 JSX 注释起始 —— 文件里第 411 行还有一处
 * `// 提供商管理对话框状态` 的普通注释，用「提供商管理对话框」会先命中它，
 * 导致取到完全无关的片段（实测 occurrences=0，四个用例全假失败）。
 */
function providerDialogJsx(): string {
  const anchor = "{/* 提供商管理对话框";
  const start = source.indexOf(anchor);
  expect(start, "应能找到 provider 对话框的 JSX 注释锚点").toBeGreaterThan(-1);
  // 弹窗体量约 250 行，取足量以覆盖关闭按钮与所有操作按钮
  return source.slice(start, start + 12000);
}

describe("provider 编辑对话框：只能通过关闭按钮关闭", () => {
  it("遮罩层不得绑定 onClick", () => {
    const jsx = providerDialogJsx();
    // 定位遮罩 div：它带 fixed inset-0 bg-black/50
    const overlayMatch = jsx.match(/<div[^>]*fixed inset-0[^>]*>/);
    expect(overlayMatch, "应能找到遮罩层 div").not.toBeNull();

    const overlayTag = overlayMatch![0];
    expect(
      overlayTag,
      `遮罩层不得有 onClick（会被误当作关闭热区），实际: ${overlayTag}`
    ).not.toMatch(/onClick/);
  });

  it("内容区不得再有 stopPropagation（父层无点击处理时已无意义）", () => {
    const jsx = providerDialogJsx();
    // 只检查紧跟遮罩之后的第一个内容容器
    const contentIdx = jsx.indexOf("<div className=\"bg-surface");
    expect(contentIdx, "应能找到对话框内容容器").toBeGreaterThan(-1);
    const contentTag = jsx.slice(contentIdx, jsx.indexOf(">", contentIdx) + 1);
    expect(
      contentTag,
      `内容区不应再有 stopPropagation，实际: ${contentTag}`
    ).not.toMatch(/stopPropagation/);
  });

  it("右上角关闭按钮仍然存在且绑定关闭逻辑", () => {
    const jsx = providerDialogJsx();
    // 关闭按钮：FiX 图标 + onClick={closeProviderDialog}
    expect(jsx, "关闭按钮应使用 FiX 图标").toMatch(/<FiX/);
    expect(
      jsx,
      "必须保留唯一合法关闭入口：右上角按钮绑 closeProviderDialog"
    ).toMatch(/onClick=\{closeProviderDialog\}/);
  });

  it("弹窗内不得存在其它关闭入口（取消按钮等）", () => {
    const jsx = providerDialogJsx();
    // 只统计真正绑定在 JSX 属性上的关闭调用：`onClick={closeProviderDialog`。
    // 不能直接数 `closeProviderDialog` 的字面出现次数 —— 本文件顶部那段说明
    // 注释里就引用了它（"此前遮罩 div 直接绑了 `onClick={closeProviderDialog}`"），
    // 数字面量会把注释算进去，得到假阳性。
    const bindings = jsx.match(/onClick=\{closeProviderDialog\}/g) || [];
    expect(
      bindings.length,
      `弹窗内只能有 1 个关闭绑定（右上角按钮），实际 ${bindings.length} 个：` +
        JSON.stringify(bindings)
    ).toBe(1);
  });
});
