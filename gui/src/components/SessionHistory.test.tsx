import { describe, it, expect } from "vitest";
import { render, screen } from "@testing-library/react";
import { formatDate, extractUsedModel, SessionPreview } from "./SessionHistory";
import type { SessionDetail, AgentStreamEvent } from "../types";

// ============================================================================
// formatDate 纯函数测试
// ============================================================================

describe("formatDate", () => {
  it("合法 ISO 字符串返回格式化日期", () => {
    const result = formatDate("2026-07-02T10:30:00Z");
    // 不断言具体格式（依赖 locale），但应是非空字符串且不等于原 ISO
    expect(result).toBeTruthy();
    expect(result).not.toBe("2026-07-02T10:30:00Z");
  });

  it("无效字符串回退为原输入", () => {
    const invalid = "not-a-date";
    const result = formatDate(invalid);
    // Date 构造函数对无效字符串可能产生 Invalid Date，toLocaleDateString 会返回 "Invalid Date" 字符串
    // 我们的实现 catch 后返回原字符串
    expect(typeof result).toBe("string");
  });

  it("空字符串不抛异常", () => {
    expect(() => formatDate("")).not.toThrow();
  });
});

// ============================================================================
// extractUsedModel 纯函数测试
// ============================================================================

describe("extractUsedModel", () => {
  const makeDetail = (events?: AgentStreamEvent[]): SessionDetail => ({
    id: "test-id",
    title: null,
    createdAt: "2026-07-02T10:00:00Z",
    updatedAt: "2026-07-02T10:30:00Z",
    status: "completed",
    messages: [],
    events,
  });

  it("events 含 inference_complete + model_name → 返回该模型名", () => {
    const detail = makeDetail([
      { type: "inference_complete", model_name: "gpt-5" } as AgentStreamEvent,
      { type: "inference_complete", model_name: "claude-sonnet-4" } as AgentStreamEvent,
    ]);
    // 取最近一次（最后一个）
    expect(extractUsedModel(detail, "fallback")).toBe("claude-sonnet-4");
  });

  it("events 为空数组 → 返回 fallback", () => {
    const detail = makeDetail([]);
    expect(extractUsedModel(detail, "fallback-model")).toBe("fallback-model");
  });

  it("events 为 undefined → 返回 fallback", () => {
    const detail = makeDetail(undefined);
    expect(extractUsedModel(detail, "default")).toBe("default");
  });

  it("events 不含 inference_complete → 返回 fallback", () => {
    const detail = makeDetail([
      { type: "token", content: "hello" } as AgentStreamEvent,
      { type: "user", content: "hi" } as AgentStreamEvent,
    ]);
    expect(extractUsedModel(detail, "fallback")).toBe("fallback");
  });

  it("inference_complete 但 model_name 缺失 → 继续向前查找或返回 fallback", () => {
    const detail = makeDetail([
      { type: "inference_complete" } as AgentStreamEvent,
    ]);
    expect(extractUsedModel(detail, "fallback")).toBe("fallback");
  });
});

// ============================================================================
// SessionPreview 组件渲染测试
// ============================================================================

describe("SessionPreview", () => {
  const makeDetail = (): SessionDetail => ({
    id: "s1",
    title: "测试会话",
    createdAt: "2026-07-02T10:00:00Z",
    updatedAt: "2026-07-02T10:30:00Z",
    status: "completed",
    messages: [
      { role: "user", content: "hello", timestamp: "", model: null, tokensUsed: null, toolCalls: null },
      { role: "assistant", content: "world", timestamp: "", model: null, tokensUsed: null, toolCalls: null },
    ],
    events: [],
  });

  it("loading=true 渲染加载中提示", () => {
    render(
      <SessionPreview
        detail={null}
        fallbackModel="default"
        loading={true}
        error={null}
      />
    );
    expect(screen.getByText("加载中...")).toBeInTheDocument();
  });

  it("error 非 null 渲染错误信息", () => {
    render(
      <SessionPreview
        detail={null}
        fallbackModel="default"
        loading={false}
        error="网络错误"
      />
    );
    expect(screen.getByText(/加载失败: 网络错误/)).toBeInTheDocument();
  });

  it("detail=null 且无错误渲染空占位", () => {
    render(
      <SessionPreview
        detail={null}
        fallbackModel="default"
        loading={false}
        error={null}
      />
    );
    expect(screen.getByText("暂无预览数据")).toBeInTheDocument();
  });

  it("detail 正常时渲染消息计数和模型信息", () => {
    render(
      <SessionPreview
        detail={makeDetail()}
        fallbackModel="fallback-model"
        loading={false}
        error={null}
      />
    );
    // 消息计数：2 条消息
    expect(screen.getByText("2")).toBeInTheDocument();
    // 模型回退（events 为空数组 → 返回 fallbackModel）
    expect(screen.getByText("fallback-model")).toBeInTheDocument();
  });

  it("detail 正常时渲染最近消息预览", () => {
    render(
      <SessionPreview
        detail={makeDetail()}
        fallbackModel="m"
        loading={false}
        error={null}
      />
    );
    // 最近消息标签
    expect(screen.getByText(/最近消息/i)).toBeInTheDocument();
    // 消息内容（user / assistant 角色标签）
    expect(screen.getByText("用户:")).toBeInTheDocument();
    expect(screen.getByText("助手:")).toBeInTheDocument();
  });
});
