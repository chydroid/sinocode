import type { Page } from "@playwright/test";

/**
 * 在浏览器上下文里注入 Tauri v2 的最小运行时替身。
 *
 * 为什么需要 `metadata` / `transformCallback`：
 * Tauri v2 的 `getCurrentWindow()` 会读
 * `window.__TAURI_INTERNALS__.metadata.currentWindow.label`（见
 * `@tauri-apps/api/window.js`），`listen()` 会经 `transformCallback` 注册回调。
 * 早期版本只 mock 了 `invoke`，`WindowControls` 在渲染期调用
 * `getCurrentWindow()` 直接抛
 * `Cannot read properties of undefined (reading 'currentWindow')`，
 * 整个应用落到错误边界，4 个 e2e 用例全部超时失败。
 * 下面的字段形状对齐官方 `@tauri-apps/api/mocks` 的 `mockIPC` + `mockWindows`。
 */
export async function mockTauriAPI(
  page: Page,
  extraMocks: Record<string, unknown> = {}
) {
  await page.addInitScript((extras: Record<string, unknown>) => {
    const mocks: Record<string, unknown> = {
      list_sessions: [],
      get_dashboard_stats: {
        // 形状对齐 gui/src/types/index.ts::TokenUsageStats。
        // Dashboard.tsx 直接 Object.entries(today_models/week_models/month_models)，
        // 少一个字段就是 `Cannot convert undefined or null to object` 整页崩溃。
        token_usage: {
          today: 1500,
          week: 10500,
          month: 45000,
          today_input: 1000,
          today_output: 500,
          today_cache_read: 200,
          week_input: 7000,
          week_output: 3500,
          week_cache_read: 1000,
          month_input: 30000,
          month_output: 15000,
          month_cache_read: 6000,
          today_models: { "deepseek-chat": 1500 },
          week_models: { "deepseek-chat": 7000 },
          month_models: { "deepseek-chat": 30000 },
        },
        tasks: [],
        cost: {
          today: 0,
          week: 0,
          month: 0,
          budget: null,
          currency: "CNY",
        },
        recent_activities: [],
      },
      get_dashboard_usage: {
        today_input: 1500,
        today_output: 0,
        today_cost: 0.01,
        month_date: "2026-09",
        month_input: 45000,
        month_output: 0,
        month_cost: 0.1,
        all_input: 45000,
        all_output: 1000,
        all_cost: 0.11,
        cache_hit: 500,
        cache_miss: 45000,
        by_model: [],
      },
      get_config: {
        default_provider: "mock",
        default_model: "mock-model",
        project_root: "/tmp",
        plan_mode: false,
        auto_switch_model: true,
      },
      // 项目提示词编辑器（项目设置页）：返回真实形状，避免 null.content 崩溃
      project_prompt_load: {
        fileName: "SINOCODE.local.md",
        path: "/tmp/SINOCODE.local.md",
        content: "",
        exists: false,
      },
      project_prompt_save: {
        fileName: "SINOCODE.local.md",
        path: "/tmp/SINOCODE.local.md",
        content: "",
        exists: true,
      },
      // 形状对齐 gui/src-tauri/src/commands/chat.rs:2707 HealthCheckResult，
      // Layout.tsx 读 result.connected / result.error，返回 true 会读到 undefined。
      health_check: {
        connected: true,
        error: null,
        provider: "mock",
        model: "mock-model",
      },
      list_plugins: [],
      list_installed_packages: [],
      list_skills: [],
      // Diff 查看器 / 会话历史面板的启动期命令：返回 null 会让组件对 null 取 .map
      list_checkpoints: [],
      list_all_sessions: [],
      search_sessions: [],
      git_diff_files: [],
      "plugin:window|is_maximized": false,
      // 启动期同步调用的命令：返回 null 会让前端直接对 null 取 .length / .map
      // 而落到错误边界（实测 FileTree.tsx 的 files.length）。逐项给真实形状。
      list_files: [],
      list_available_models: [],
      list_configured_providers: [],
      get_pending_messages: [],
      get_effort_level: "medium",
      // v1.0.647：思考强度五档；v1.0.650 增 xhigh（ChatPanel 模型弹出窗固定行）挂载期回显 + 点击写入
      get_thinking_strength: "auto",
      set_thinking_strength: "auto",
      // 定时任务面板（SchedulePanel）挂载期 invoke：给真实形状，避免 null.length 崩到错误边界
      list_scheduled_tasks: [],
      get_scheduler_status: {
        isTriggerHost: false,
        hasStorage: false,
        storagePath: null,
      },
      create_cron_task: "cron_1",
      create_interval_task: "interval_1",
      create_once_task: "once_1",
      update_scheduled_task: true,
      toggle_scheduled_task: true,
      remove_scheduled_task: true,
      // 媒体模型连通性探测：返回真实形状，避免前端对 null 访问 success 时崩溃
      test_media_model: {
        success: false,
        message: "e2e mock: 未启用真实生成端点",
        latency_ms: 0,
        sample_path: null,
      },
      get_version: "1.0.573-e2e",
      // 跨窗口打开项目（历史项目下拉 / 打开项目文件夹共用）：字符串枚举
      launch_new_window: "LAUNCHED",
      // 形状对齐 gui/src-tauri/src/commands/plugins.rs get_workspace_trust：
      // 返回信任状态字符串枚举 "trusted" | "untrusted" | "unconfirmed"，
      // WorkspaceTrustGate.tsx 按 "unconfirmed" 判断是否弹信任确认。
      get_workspace_trust: "trusted",
      mode_get: "normal",
      "plugin:notification|is_permission_granted": false,
      "plugin:notification|request_permission": "denied",
      stop_preview_server: {},
      // 形状对齐 gui/src-tauri/src/update.rs:60 UpdateCheckResult（字段全必填）
      update_check: {
        current_version: "1.0.573-e2e",
        latest_version: "1.0.573-e2e",
        update_available: false,
        release_url: "",
        body: "",
        exe_url: "",
        cli_zip_url: "",
        exe_size: 0,
        cli_zip_size: 0,
      },
      update_pending_status: null,
      update_success_status: null,
      update_failed_status: null,
    };
    // 用例可覆盖/追加命令的返回值（如 read_file），避免每个用例重写整套替身。
    Object.assign(mocks, extras);

    const callbacks = new Map<number, (data: unknown) => void>();
    let nextCallbackId = 1;

    const internals = {
      metadata: {
        currentWindow: { label: "main" },
        currentWebview: { windowLabel: "main", label: "main" },
      },
      convertFileSrc: (path: string) => path,
      transformCallback: (callback?: (data: unknown) => void) => {
        const id = nextCallbackId++;
        callbacks.set(id, (data) => callback?.(data));
        return id;
      },
      unregisterCallback: (id: number) => callbacks.delete(id),
      runCallback: (id: number, data: unknown) => callbacks.get(id)?.(data),
      callbacks,
      invoke: (cmd: string) => {
        if (cmd === "plugin:event|listen" || cmd === "plugin:event|once") {
          return Promise.resolve(nextCallbackId++);
        }
        if (!(cmd in mocks)) {
          // 不静默吞掉：前端新增命令时 e2e 控制台会留下线索，
          // 「页面无运行时错误」用例也会把由此引发的崩溃拦下。
          console.warn(`[e2e] 未 mock 的 Tauri 命令: ${cmd}`);
        }
        return Promise.resolve(mocks[cmd] ?? null);
      },
    };

    Object.assign(window, {
      __TAURI_INTERNALS__: internals,
      // `event.js::_unlisten` 直接调这里的 unregisterListener；
      // 缺了它，每个 useEffect 清理都会抛 TypeError（官方 mocks.js 同名设置）。
      __TAURI_EVENT_PLUGIN_INTERNALS__: {
        unregisterListener: () => {},
      },
    });
  }, extraMocks);
}
