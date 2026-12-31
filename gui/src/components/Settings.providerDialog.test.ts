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

/**
 * save_provider invoke 必须有错误处理（v1.0.669）
 *
 * 旧实现 invoke 抛错时静默中止：用户看不到失败原因，对话框也不会关闭。
 * 供应商只能在测试通过后保存——保存失败（后端 IO/校验错误）时用户必须知道，
 * 且对话框保持打开以便重试。
 *
 * 同文件其它 invoke（set_provider_as_default 等）都有 toast 错误处理，
 * 此处对齐同口径。断言「save_provider 前面必须紧跟 try 包裹」，
 * 位置由 providerDialogJsx 截断点覆盖不到，用整段源码正则锚定。
 */
describe("save_provider invoke：必须有错误处理", () => {
  it("save_provider 调用被 try 包裹，失败时 toast + 保持对话框打开", () => {
    // invoke("save_provider" 之前必须存在 try {（同文件模式，试多种锚点）
    const invokeIdx = source.indexOf('invoke("save_provider"');
    expect(invokeIdx, "应能找到 save_provider invoke").toBeGreaterThan(-1);
    const prefix = source.slice(Math.max(0, invokeIdx - 200), invokeIdx);
    expect(prefix, "save_provider invoke 前 200 字符内必须有 try {").toMatch(/\btry \{/);

    // invoke("save_provider" 之后必须闭合 catch 分支并 toast 报错
    const suffix = source.slice(invokeIdx, invokeIdx + 1200);
    expect(
      suffix,
      "invoke 之后必须紧跟 catch + toast(\"error\" + 保存提供商失败)"
    ).toMatch(/catch \(err\)[^]{0,400}toast\("error", `保存提供商失败/);

    // catch 分支必须恢复 testing 态（对话框保持打开）
    expect(suffix).toMatch(/setProviderDialogTesting\(false\)/);
  });
});

/**
 * 异步结果的时序保护（F14 / F15）
 *
 * F14：关闭对话框或快速改环境变量名后，先前在途的 get_env_var 响应
 * 不能覆盖新状态；F15：卸载后 doDeleteApiKey 不得再 setConfig / toast / dispatchEvent。
 * 口径与同文件 saveConfig 一致（mountedRef + 请求序号）。
 */
function functionBody(name: string): string {
  const anchor = `const ${name} =`;
  const start = source.indexOf(anchor);
  expect(start, `应能找到 ${name} 定义`).toBeGreaterThan(-1);
  const braceStart = source.indexOf("{", start);
  expect(braceStart, `应能找到 ${name} 函数体`).toBeGreaterThan(start);
  let depth = 0;
  for (let i = braceStart; i < source.length; i++) {
    if (source[i] === "{") depth++;
    else if (source[i] === "}") {
      depth--;
      if (depth === 0) return source.slice(braceStart, i + 1);
    }
  }
  throw new Error(`未找到 ${name} 函数体结束`);
}

describe("异步操作时序保护", () => {
  it("F14: checkProviderDialogEnv 用请求序号 + mountedRef 拒绝过期响应", () => {
    const body = functionBody("checkProviderDialogEnv");
    expect(body).toMatch(/const seq = \+\+\w+\.current;/);
    expect(body).toMatch(/await invoke<string \| null>\("get_env_var"/);
    const guards = body.match(/!mountedRef\.current \|\| seq !== \w+\.current/g) || [];
    expect(guards.length, "成功与 catch 分支都需时序守卫").toBeGreaterThanOrEqual(2);
    // 关闭对话框 / 切出 env 模式时必须作废旧请求
    expect(functionBody("closeProviderDialog")).toMatch(/\w+\.current \+= 1;/);
    const effect = source.slice(
      source.indexOf("// 变量名或模式变化时自动检查"),
      source.indexOf("// 从提供商官网获取模型列表")
    );
    expect(effect).toMatch(/\w+\.current \+= 1;/);
  });

  it("F15: doDeleteApiKey 在 invoke 前后与 catch 分支均检查 mountedRef", () => {
    const body = functionBody("doDeleteApiKey");
    const guards = body.match(/if \(!mountedRef\.current\) return;/g) || [];
    expect(guards.length, "入口、await 后、catch 分支都需挂载守卫").toBeGreaterThanOrEqual(3);
    expect(body.indexOf("if (!mountedRef.current) return;")).toBeLessThan(
      body.indexOf('await invoke("set_config"')
    );
    expect(body.indexOf("setConfig(")).toBeGreaterThan(
      body.indexOf('await invoke("set_config"')
    );
  });
});
