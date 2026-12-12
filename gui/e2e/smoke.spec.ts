import { test, expect, type Page } from "@playwright/test";
import { mockTauriAPI } from "./mock-tauri";

/** 收集运行时异常：mock 落后于 Tauri 内部契约时，这一条会先于其它用例失败。 */
function collectRuntimeErrors(page: Page): string[] {
  const errors: string[] = [];
  page.on("pageerror", (e) => errors.push(e.stack ?? e.message));
  return errors;
}

test.beforeEach(async ({ page }) => {
  await mockTauriAPI(page);
});

test("应用启动显示 SinoCode 标题", async ({ page }) => {
  const errors = collectRuntimeErrors(page);
  await page.goto("/");
  await expect(page.getByText("SinoCode", { exact: true }).first()).toBeVisible({
    timeout: 10_000,
  });
  expect(errors).toEqual([]);
});

test("标题栏高频开关可见", async ({ page }) => {
  await page.goto("/");
  // v1.0.5xx 起工具栏改用 aria-label，仪表盘入口收进「工具」菜单；
  // 旧的 button[title='打开仪表盘'] 断言早已失效。
  await expect(page.locator('button[aria-label="设置"]')).toBeVisible();
  await expect(page.locator('button[aria-label="工具菜单"]')).toBeVisible();
  await expect(
    page.locator('button[aria-label="显示文件树"], button[aria-label="隐藏文件树"]').first()
  ).toBeVisible();
});

test("启动时页面无运行时错误", async ({ page }) => {
  const errors = collectRuntimeErrors(page);
  await page.goto("/");
  await expect(page.getByText("SinoCode", { exact: true }).first()).toBeVisible({
    timeout: 10_000,
  });
  // 给 useEffect / 事件监听清理留一个 tick，抓启动期异步异常
  await page.waitForTimeout(1000);
  expect(errors, `页面运行时错误:\n${errors.join("\n")}`).toEqual([]);
});

test("工具菜单切换到 Dashboard 面板", async ({ page }) => {
  const errors = collectRuntimeErrors(page);
  await page.goto("/");
  await expect(page.getByText("SinoCode", { exact: true }).first()).toBeVisible({
    timeout: 10_000,
  });
  await page.locator('button[aria-label="工具菜单"]').click();
  await page.getByRole("menu", { name: "工具" }).getByText("仪表盘", { exact: true }).click();
  await page.waitForTimeout(1200);
  expect(errors, `仪表盘打开后页面运行时错误:\n${errors.join("\n")}`).toEqual([]);
  // Dashboard 渲染后的关闭按钮（Dashboard.tsx）；不做 catch 容错，失败即真实回归
  await expect(page.locator('button[title="关闭仪表盘"]')).toBeVisible({ timeout: 10_000 });
});

test("点击设置按钮打开设置面板", async ({ page }) => {
  await page.goto("/");
  await expect(page.getByText("SinoCode", { exact: true }).first()).toBeVisible({
    timeout: 10_000,
  });
  await page.locator('button[aria-label="设置"]').click();
  await expect(page.getByText("Agent 运行设置", { exact: true })).toBeVisible({
    timeout: 10_000,
  });
});

test("项目设置页加载项目提示词", async ({ page }) => {
  const errors = collectRuntimeErrors(page);
  await page.goto("/");
  await expect(page.getByText("SinoCode", { exact: true }).first()).toBeVisible({
    timeout: 10_000,
  });
  await page.locator('button[aria-label="设置"]').click();
  await page.getByRole("button", { name: "项目", exact: true }).click();

  const textarea = page.getByLabel("项目提示词");
  await expect(textarea).toBeVisible({ timeout: 10_000 });
  await expect(textarea).toHaveValue("");
  await expect(page.getByText("SINOCODE.local.md")).toBeVisible();
  expect(errors).toEqual([]);
});

// 回归：设置页是编辑器工具标签，切到文件预览等其它标签会卸载重挂。曾因 activeTab
// 初值硬编码为 "model"，每次回到设置页都跳回「模型设置」，用户停在「外观」的位置丢失。
test("外观设置可调整思考提示字号与字体", async ({ page }) => {
  await page.goto("/");
  await expect(page.getByText("SinoCode", { exact: true }).first()).toBeVisible({
    timeout: 10_000,
  });
  await page.locator('button[aria-label="设置"]').click();
  await page.getByText("外观", { exact: true }).click();

  const size = page.getByLabel("字号（px）");
  await expect(size).toBeVisible({ timeout: 10_000 });
  await expect(size).toHaveAttribute("min", "8");
  await expect(size).toHaveAttribute("max", "24");
  await expect(page.getByLabel("字体", { exact: true })).toBeVisible();
});

test("设置页重新打开后记住上次停留的标签", async ({ page }) => {
  await page.goto("/");
  await expect(page.getByText("SinoCode", { exact: true }).first()).toBeVisible({
    timeout: 10_000,
  });
  await page.locator('button[aria-label="设置"]').click();
  await page.getByText("外观", { exact: true }).click();
  await expect(page.locator('select[aria-label="编辑器主题"]')).toBeVisible({
    timeout: 10_000,
  });

  // 关闭设置页再重新打开：应恢复「外观」标签，而不是回到「模型设置」
  await page.keyboard.press("Escape");
  await expect(page.locator('select[aria-label="编辑器主题"]')).toHaveCount(0);
  await page.locator('button[aria-label="设置"]').click();
  await expect(page.locator('select[aria-label="编辑器主题"]')).toBeVisible({
    timeout: 10_000,
  });
  // 模型设置专属内容不应再出现
  await expect(page.getByText("已配置提供商", { exact: true })).toHaveCount(0);
});

test("切换编辑器独立主题不产生运行时错误", async ({ page }) => {
  const errors = collectRuntimeErrors(page);
  await page.goto("/");
  await expect(page.getByText("SinoCode", { exact: true }).first()).toBeVisible({
    timeout: 10_000,
  });
  await page.locator('button[aria-label="设置"]').click();
  await page.getByText("外观", { exact: true }).click();

  const select = page.locator('select[aria-label="编辑器主题"]');
  await expect(select).toBeVisible({ timeout: 10_000 });
  await select.selectOption("one-dark");
  await expect(select).toHaveValue("one-dark");
  expect(await page.evaluate(() => localStorage.getItem("sinocode-editor-theme"))).toBe(
    "one-dark"
  );

  // 依次切换六款固定主题，验证都能被 Monaco 注册与 setTheme
  for (const id of ["github-dark", "dracula", "monokai", "solarized-light", "github-light"]) {
    await select.selectOption(id);
    await expect(select).toHaveValue(id);
    expect(await page.evaluate(() => localStorage.getItem("sinocode-editor-theme"))).toBe(id);
  }
  await page.waitForTimeout(300);
  expect(errors, `切换编辑器主题后页面运行时错误:\n${errors.join("\n")}`).toEqual([]);
});

test("底部栏 Agent 模式芯片点击后展开下拉", async ({ page }) => {
  await page.goto("/");
  await expect(page.getByText("SinoCode", { exact: true }).first()).toBeVisible({
    timeout: 10_000,
  });
  await page.getByRole("button", { name: "构建", exact: true }).click();
  await expect(page.getByText("审查", { exact: true })).toBeVisible({ timeout: 5_000 });
  await expect(page.getByText(/只做代码审查不改代码/)).toBeVisible();
  await expect(page.getByText("编排", { exact: true })).toHaveCount(0);
  await page.getByText("审查", { exact: true }).click();
  await expect(page.getByRole("button", { name: "审查", exact: true })).toBeVisible();
});

// 回归：Editor 曾被条件渲染（Diff 查看器/仪表盘打开时卸载），open-tool-tab 事件
// 在卸载窗口期派发会静默丢失——「打开 Diff 查看器后再点会话历史」只关掉 Diff、
// 目标面板没打开。修复后 Editor 常驻挂载，仅 CSS 切换显隐。
test("Diff 查看器打开后点会话历史：Diff 关闭且会话历史 Tab 打开", async ({ page }) => {
  const errors = collectRuntimeErrors(page);
  await page.goto("/");
  await expect(page.getByText("SinoCode", { exact: true }).first()).toBeVisible({
    timeout: 10_000,
  });

  // 1. 工具菜单 → 检查点 & Diff 查看器
  await page.locator('button[aria-label="工具菜单"]').click();
  await page
    .getByRole("menu", { name: "工具" })
    .getByText("检查点 & Diff 查看器", { exact: true })
    .click();
  // DiffViewer 检查点模式挂载后加载列表（mock 返回 []）→ 空态文案
  //（空态标题与说明文字在同一个容器里，不能用 exact 整串匹配）
  await expect(page.getByText("暂无检查点")).toBeVisible({
    timeout: 10_000,
  });

  // 2. 再点「会话历史」——事故场景：此前这里只关掉 Diff，Tab 不出现
  await page.locator('button[aria-label="工具菜单"]').click();
  await page
    .getByRole("menu", { name: "工具" })
    .getByText("会话历史", { exact: true })
    .click();

  // Diff 视图关闭
  await expect(page.getByText("暂无检查点")).toHaveCount(0);
  // 会话历史工具 Tab 真正创建并激活（Editor 的 tablist 中）
  const tablist = page.getByRole("tablist", { name: "打开的文件标签页" });
  const toolTab = tablist.locator('[aria-selected="true"]', { hasText: "会话历史" });
  await expect(toolTab).toBeVisible({ timeout: 10_000 });
  expect(errors, `视图切换后页面运行时错误:\n${errors.join("\n")}`).toEqual([]);
});

// 回归：选择「自定义」主题后，取色器曾对未覆盖项硬回退 #000000，导致全部元素显示黑色。
// 现在未覆盖项应初始化为基底主题（默认 One Dark）的真实颜色。
test("自定义编辑器主题的取色器继承基底主题颜色", async ({ page }) => {
  const errors = collectRuntimeErrors(page);
  await page.goto("/");
  await expect(page.getByText("SinoCode", { exact: true }).first()).toBeVisible({
    timeout: 10_000,
  });
  await page.locator('button[aria-label="设置"]').click();
  await page.getByText("外观", { exact: true }).click();

  // 先切到 One Dark 再切自定义：基底应自动沿用 One Dark（而不是停在 localStorage 里的旧基底）
  await page.locator('select[aria-label="编辑器主题"]').selectOption("one-dark");
  await page.locator('select[aria-label="编辑器主题"]').selectOption("custom");
  const baseSelect = page.locator('select[aria-label="自定义主题基底"]');
  await expect(baseSelect).toHaveValue("one-dark", { timeout: 10_000 });

  const background = page.locator('input[aria-label="编辑器背景 (editor.background)"]');
  await expect(background).toHaveValue("#282c34", { timeout: 10_000 });
  const foreground = page.locator('input[aria-label="编辑器文字 (editor.foreground)"]');
  await expect(foreground).toHaveValue("#abb2bf");
  const cursor = page.locator('input[aria-label="光标 (editorCursor.foreground)"]');
  await expect(cursor).toHaveValue("#528bff");

  // 换成浅色基底后，未覆盖项跟着基底变化
  await baseSelect.selectOption("github-light");
  await expect(background).toHaveValue("#ffffff");
  await expect(foreground).toHaveValue("#24292f");

  expect(errors, `自定义主题取色后页面运行时错误:\n${errors.join("\n")}`).toEqual([]);
});

// 回归：切回内置主题再切回自定义时，不能覆盖用户已经调好的配色。
test("已有自定义配色时不因切换主题被重置", async ({ page }) => {
  await page.goto("/");
  await expect(page.getByText("SinoCode", { exact: true }).first()).toBeVisible({
    timeout: 10_000,
  });
  await page.locator('button[aria-label="设置"]').click();
  await page.getByText("外观", { exact: true }).click();

  const themeSelect = page.locator('select[aria-label="编辑器主题"]');
  const baseSelect = page.locator('select[aria-label="自定义主题基底"]');
  const background = page.locator('input[aria-label="编辑器背景 (editor.background)"]');

  await themeSelect.selectOption("custom");
  await baseSelect.selectOption("monokai");
  // 用户挑了一个配色
  await background.evaluate((el: HTMLInputElement) => {
    // React 的 value tracker 会吞掉直接赋值，必须走原型上的原生 setter
    const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
    setter.call(el, "#112233");
    el.dispatchEvent(new Event("input", { bubbles: true }));
    el.dispatchEvent(new Event("change", { bubbles: true }));
  });
  await expect(background).toHaveValue("#112233");

  // 出去逛一圈再回到自定义：基底与覆盖项都必须原样保留
  await themeSelect.selectOption("dracula");
  await themeSelect.selectOption("custom");
  await expect(baseSelect).toHaveValue("monokai");
  await expect(background).toHaveValue("#112233");

  // 带透明度的项（滚动条 = alpha 0x80）只改颜色时不能丢掉 alpha
  const scrollbar = page.locator('input[aria-label="滚动条 (scrollbarSlider.background)"]');
  await scrollbar.evaluate((el: HTMLInputElement) => {
    const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
    setter.call(el, "#abcdef");
    el.dispatchEvent(new Event("input", { bubbles: true }));
    el.dispatchEvent(new Event("change", { bubbles: true }));
  });
  const stored = await page.evaluate(() =>
    JSON.parse(localStorage.getItem("sinocode-editor-custom-theme") ?? "{}")
  );
  expect(stored.overrides["scrollbarSlider.background"]).toBe("#abcdef80");

  // 清除覆盖后，未覆盖项依然按 monokai 基底显示
  await page.getByRole("button", { name: "清除全部覆盖" }).click();
  await expect(background).toHaveValue("#272822");
});

// 回归：自定义主题必须在首个 Monaco 实例创建前注册。
// 若只在 Editor onMount 里 defineTheme，@monaco-editor/react 在 create() 后、
// onMount 前的首次 setTheme("sinocode-custom") 会回退到内置浅色 vs；
// 之后补注册不会重绘（当前实际主题名已变成 vs），表现为启动首帧编辑器是浅色。
test("启动即用自定义主题打开文件不会回退为浅色", async ({ page }) => {
  // 覆盖 read_file，让「打开文件」能进入 Monaco 编辑器路径。
  // 用 .rs（Monarch 主线程分词）而非 .ts：后者会拉起 ts.worker，
  // 与本回归（首帧主题回退）无关，且 e2e 未配置 worker 会引入噪声。
  await mockTauriAPI(page, { read_file: "fn main() { let answer: u32 = 42; }\n" });
  await page.addInitScript(() => {
    localStorage.setItem("sinocode-editor-theme", "custom");
    localStorage.setItem(
      "sinocode-editor-custom-theme",
      JSON.stringify({ base: "github-dark", overrides: {} })
    );
  });

  const errors = collectRuntimeErrors(page);
  await page.goto("/");
  await expect(page.getByText("SinoCode", { exact: true }).first()).toBeVisible({
    timeout: 10_000,
  });

  await page.evaluate(() => {
    window.dispatchEvent(new CustomEvent("open-file", { detail: "/tmp/theme-sample.rs" }));
  });

  const background = page.locator(".monaco-editor .monaco-editor-background").first();
  await expect(background).toBeVisible({ timeout: 15_000 });
  const color = await background.evaluate((el) => getComputedStyle(el).backgroundColor);
  // GitHub Dark 的 editor.background = #0d1117；回退浅色 vs 时是 #ffffff。
  expect(color).toBe("rgb(13, 17, 23)");
  expect(errors, `自定义主题启动渲染错误:\n${errors.join("\n")}`).toEqual([]);
});
