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
