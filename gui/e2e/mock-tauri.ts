import type { Page } from "@playwright/test";

export async function mockTauriAPI(page: Page) {
  await page.addInitScript(() => {
    const mocks: Record<string, unknown> = {
      list_sessions: [],
      get_dashboard_stats: {
        token_usage: {
          today: 1500,
          week: 10500,
          month: 45000,
          by_model: {},
          input_tokens: 0,
          output_tokens: 0,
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
      get_config: {
        default_provider: "mock",
        default_model: "mock-model",
        project_root: "/tmp",
        plan_mode: false,
      },
      health_check: true,
      list_plugins: [],
      list_skills: [],
    };
    // @ts-ignore — Tauri v2 通过 __TAURI_INTERNALS__.invoke 调用后端
    window.__TAURI_INTERNALS__ = {
      invoke: (cmd: string) => Promise.resolve(mocks[cmd] ?? null),
      // @ts-ignore — event.listen mock
      listeners: {},
      convertFileSrc: (path: string) => path,
    };
  });
}
