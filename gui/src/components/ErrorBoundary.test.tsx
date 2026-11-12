import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { render, screen, cleanup } from "@testing-library/react";
import type { ReactNode } from "react";
import { ErrorBoundary } from "./ErrorBoundary";

// 只抛不返回的组件：推断出的 never 不被 JSX 接受，显式标注返回类型
function ThrowOnRender({ error }: { error: Error }): ReactNode {
  throw error;
}

function SafeChild({ text }: { text: string }) {
  return <div>{text}</div>;
}

describe("ErrorBoundary", () => {
  beforeEach(() => {
    vi.spyOn(console, "error").mockImplementation(() => {});
  });

  afterEach(() => {
    vi.restoreAllMocks();
    cleanup();
  });

  it("子组件正常时透传渲染", () => {
    render(
      <ErrorBoundary>
        <SafeChild text="正常内容" />
      </ErrorBoundary>
    );
    expect(screen.getByText("正常内容")).toBeInTheDocument();
  });

  it("子组件抛错时渲染 fallback UI 和错误信息", () => {
    render(
      <ErrorBoundary>
        <ThrowOnRender error={new Error("测试爆炸")} />
      </ErrorBoundary>
    );
    expect(screen.getByText("应用发生错误")).toBeInTheDocument();
    expect(screen.getByText("测试爆炸")).toBeInTheDocument();
  });

  it("fallback UI 包含重新加载按钮", () => {
    render(
      <ErrorBoundary>
        <ThrowOnRender error={new Error("崩溃了")} />
      </ErrorBoundary>
    );
    expect(screen.getByRole("button", { name: "重新加载" })).toBeInTheDocument();
  });
});
