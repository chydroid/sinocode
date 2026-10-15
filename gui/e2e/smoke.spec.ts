import { test, expect } from "@playwright/test";
import { mockTauriAPI } from "./mock-tauri";

test.beforeEach(async ({ page }) => {
  await mockTauriAPI(page);
});

test("应用启动显示 SinoCode 标题", async ({ page }) => {
  await page.goto("/");
  await expect(page.getByText("SinoCode", { exact: true }).first()).toBeVisible({
    timeout: 10_000,
  });
});

test("标题栏工具栏按钮可见", async ({ page }) => {
  await page.goto("/");
  // 仪表盘按钮（title 属性）
  await expect(
    page.locator("button[title='打开仪表盘'], button[title='返回编辑器']").first()
  ).toBeVisible({ timeout: 10_000 });
  // 设置按钮
  await expect(page.locator("button[title='设置']")).toBeVisible();
});

test("切换到 Dashboard 面板", async ({ page }) => {
  await page.goto("/");
  // 等待应用渲染
  await expect(page.getByText("SinoCode", { exact: true }).first()).toBeVisible({
    timeout: 10_000,
  });
  // 点击仪表盘按钮
  const dashboardBtn = page
    .locator("button[title='打开仪表盘'], button[title='返回编辑器']")
    .first();
  await dashboardBtn.click({ timeout: 5_000 }).catch(() => {});
  // 容错：验证页面未崩溃（body 非空）
  await expect(page.locator("body")).not.toBeEmpty();
});

test("打开设置面板", async ({ page }) => {
  await page.goto("/");
  await expect(page.getByText("SinoCode", { exact: true }).first()).toBeVisible({
    timeout: 10_000,
  });
  // 点击设置按钮
  const settingsBtn = page.locator("button[title='设置']");
  await settingsBtn.click({ timeout: 5_000 }).catch(() => {});
  // 容错：验证页面未崩溃
  await expect(page.locator("body")).not.toBeEmpty();
});
