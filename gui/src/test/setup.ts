import "@testing-library/jest-dom/vitest";
import { vi } from "vitest";
import { render } from "@testing-library/react";
import { invoke as tauriInvoke } from "@tauri-apps/api/core";

// Mock @tauri-apps/api/core 的 invoke，默认返回 undefined
vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn().mockResolvedValue(undefined),
}));

// Mock @tauri-apps/api/event 的 listen，返回 unlisten 函数
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn().mockResolvedValue(() => Promise.resolve()),
  emit: vi.fn().mockResolvedValue(undefined),
}));

const mockedInvoke = tauriInvoke as unknown as ReturnType<typeof vi.fn>;

/// 在测试中重置 invoke mock 并指定实现。
/// handler 接收 (cmd, args?) 返回任意值。
export const mockInvoke = (
  handler: (cmd: string, args?: unknown) => unknown
): void => {
  mockedInvoke.mockImplementation(handler as unknown as (...args: unknown[]) => unknown);
};

/// 渲染包装器：注入最小 Provider 值（若被测组件依赖 Context，可在此扩展）
export const renderWithProviders = (ui: React.ReactElement) => {
  return render(ui);
};
