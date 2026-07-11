---
name: webapp-testing
description: Use this skill when you need to test a local web application using Playwright, including verifying frontend behavior, debugging UI, and capturing screenshots.
version: 1.0.0
tags:
  - testing
  - playwright
  - frontend
  - e2e
author: CnCoder
triggers:
  - 测试 web 应用
  - playwright 测试
  - UI 测试
  - 截图
  - e2e 测试
---

# webapp-testing

使用 Playwright 测试本地 Web 应用。支持验证前端功能、调试 UI 行为、截取浏览器截图、查看浏览器日志。包含服务器生命周期管理。

## 前置条件

- Node.js 已安装
- Playwright 已安装（`npm install -D @playwright/test`）
- 首次使用需安装浏览器：`npx playwright install`

## 工作流

### 1. 识别应用类型和启动方式

先了解项目的启动方式：

- `read_file`：查看 `package.json` 的 scripts 段
- `search_files`：查找现有的测试配置（`playwright.config.ts`、`vitest.config.ts`）
- `list_directory`：确认项目结构

常见启动命令：
- Vite: `npm run dev`（默认 http://localhost:5173）
- Next.js: `npm run dev`（默认 http://localhost:3000）
- 自定义: 查看 package.json 的 start/dev 脚本

### 2. 管理服务器生命周期

启动开发服务器（后台运行）：

```
run_command:
  command: npm run dev
  blocking: false
  command_type: web_server
```

等待服务器就绪后再执行测试：
```bash
# 轮询检查端口是否可用
run_command: curl -s http://localhost:5173 > /dev/null && echo "ready" || echo "not ready"
```

测试完成后停止服务器（用 StopCommand 或 Ctrl+C）。

> 注意：如果项目有 playwright.config.ts 配置了 `webServer`，Playwright 会自动管理服务器生命周期。

### 3. 编写测试

创建或编辑测试文件（通常放在 `e2e/` 或 `tests/` 目录）：

```typescript
import { test, expect } from '@playwright/test';

test('首页正确渲染', async ({ page }) => {
  await page.goto('http://localhost:5173');
  await expect(page).toHaveTitle(/CnCoder/);
  await expect(page.locator('[data-testid="chat-input"]')).toBeVisible();
});

test('提交消息后显示在对话中', async ({ page }) => {
  await page.goto('http://localhost:5173');
  await page.fill('[data-testid="chat-input"]', '你好');
  await page.click('[data-testid="send-button"]');
  await expect(page.locator('text=你好')).toBeVisible();
});
```

测试编写要点：
- 优先用 `data-testid` 定位元素，避免依赖样式或文本
- 每个测试独立，不依赖其他测试的执行顺序
- 用 `await page.waitForSelector()` 处理异步加载

### 4. 执行测试

```bash
# 运行所有测试
run_command: npx playwright test

# 运行指定文件
run_command: npx playwright test e2e/chat.spec.ts

# 带 UI 模式（交互式调试）
run_command: npx playwright test --ui

# 调试模式（步进执行）
run_command: npx playwright test --debug

# 指定浏览器
run_command: npx playwright test --project=chromium
```

### 5. 截图与调试

#### 截图
```typescript
// 测试中截图
await page.screenshot({ path: 'screenshots/home.png', fullPage: true });

// 失败时自动截图（playwright.config.ts 配置）
use: {
  screenshot: 'only-on-failure',
}
```

#### 查看浏览器日志
```typescript
// 监听控制台日志
page.on('console', msg => console.log(`[browser] ${msg.type()}: ${msg.text()}`));
page.on('pageerror', err => console.log(`[page error] ${err.message}`));
```

#### 录制测试
```bash
# 用代码生成器录制操作
run_command: npx playwright codegen http://localhost:5173
```

### 6. 分析失败

测试失败时查看：
- `test-results/` 目录下的截图和视频
- `playwright-report/` 目录下的 HTML 报告
- 终端输出的错误堆栈

```bash
# 查看报告
run_command: npx playwright show-report
```

## 工具使用要点

| 场景 | 工具 |
|------|------|
| 启动开发服务器 | `run_command`（blocking: false） |
| 检查服务器就绪 | `run_command`（curl 检测端口） |
| 停止服务器 | `StopCommand` |
| 编写测试文件 | `write_file` / `edit_file` |
| 运行测试 | `run_command`（`npx playwright test`） |
| 查看测试配置 | `read_file` |
| 清理截图/报告 | `delete_file` |

## 最佳实践

- **服务器隔离**：每个测试套件用独立端口，避免冲突。
- **数据清理**：测试间清理产生的数据，保持幂等。
- **等待而非 sleep**：用 `waitForSelector` / `waitForResponse` 替代固定延时。
- **截图留证**：关键步骤截图，方便失败时定位。
- **配置 webServer**：在 `playwright.config.ts` 配置 `webServer`，让 Playwright 自动管理服务器。

## 常见陷阱

- 服务器未完全启动就跑测试，导致连接失败
- 测试依赖特定执行顺序，并行运行时崩溃
- 用 CSS class 定位元素，样式调整后测试失效
- 忘记关闭后台服务器，端口被占用
- 截图路径使用相对路径，在不同工作目录下找不到
