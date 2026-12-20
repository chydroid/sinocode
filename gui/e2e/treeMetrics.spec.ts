import { expect, test } from "@playwright/test";
import { mockTauriAPI } from "./mock-tauri";

/**
 * 文件树图标/行距回归（2026-12-20 用户反馈）。
 *
 * 规格：列表行图标 16px → 12px（-25%），描边 2 → 1.35（约 -1/3），
 * 行高 25.5px → 23px（约 -10%：py 3→2px + leading 19px）。
 * 全部是显式 CSS 值，getBoundingClientRect 返回 CSS px，与 DPR 无关；
 * leading/py 均写死，跨平台稳定，可直接断言。
 */
test("文件树图标与行距保持紧凑规格", async ({ page }) => {
  await mockTauriAPI(page, {
    list_files: [
      { name: "src", path: "/tmp/src", is_dir: true },
      { name: "main.ts", path: "/tmp/main.ts", is_dir: false },
    ],
  });
  await page.goto("/");
  await page.getByText("main.ts", { exact: true }).first().waitFor({ timeout: 20_000 });

  const metrics = await page.evaluate(() => {
    const row = [...document.querySelectorAll('[role="button"]')].find(
      (el) => el.textContent?.trim() === "main.ts"
    ) as HTMLElement | undefined;
    if (!row) throw new Error("未找到 main.ts 行");
    const svg = row.querySelector("svg");
    if (!svg) throw new Error("未找到文件图标");
    const rowRect = row.getBoundingClientRect();
    const iconRect = svg.getBoundingClientRect();
    return {
      rowHeight: rowRect.height,
      iconWidth: iconRect.width,
      iconHeight: iconRect.height,
      strokeWidth: getComputedStyle(svg).strokeWidth,
    };
  });

  expect(metrics.rowHeight).toBe(23);
  expect(metrics.iconWidth).toBe(12);
  expect(metrics.iconHeight).toBe(12);
  expect(metrics.strokeWidth).toBe("1.35px");
});
