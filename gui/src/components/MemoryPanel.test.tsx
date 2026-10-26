import { describe, it, expect, vi, beforeEach } from "vitest";
import { render, screen, fireEvent, waitFor } from "@testing-library/react";
import MemoryPanel from "./MemoryPanel";
import { mockInvoke } from "../test/setup";
import type { MemoryEntry } from "../types";

const baseEntries: MemoryEntry[] = [
  {
    id: "mem-project",
    category: "project",
    title: "项目架构约定",
    content: "所有后端命令统一返回 Result。",
    task_id: null,
    tags: ["架构", "规范"],
    created_at: "2026-10-01T10:00:00Z",
    updated_at: "2026-10-02T10:00:00Z",
    reference_count: 3,
  },
  {
    id: "mem-note",
    category: "note",
    title: "临时笔记",
    content: "记得验证 FTS5 中文检索。",
    task_id: null,
    tags: ["检索"],
    created_at: "2026-10-03T10:00:00Z",
    updated_at: "2026-10-03T10:00:00Z",
    reference_count: 0,
  },
];

describe("MemoryPanel", () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it("loads and renders memory entries", async () => {
    mockInvoke((cmd) =>
      cmd === "memory_list" ? Promise.resolve(baseEntries) : Promise.resolve(undefined)
    );
    render(<MemoryPanel onClose={vi.fn()} />);

    await waitFor(() => {
      expect(screen.getByText("项目架构约定")).toBeTruthy();
      expect(screen.getByText("临时笔记")).toBeTruthy();
    });
    expect(screen.getByText("(2/2)")).toBeTruthy();
    expect(screen.getByText("引用 3 次")).toBeTruthy();
  });

  it("filters entries by category without another backend call", async () => {
    const invokeMock = vi.fn((cmd: string) =>
      cmd === "memory_list" ? Promise.resolve(baseEntries) : Promise.resolve(undefined)
    );
    mockInvoke(invokeMock);
    render(<MemoryPanel onClose={vi.fn()} />);

    await waitFor(() => expect(screen.getByText("项目架构约定")).toBeTruthy());
    fireEvent.click(screen.getByRole("button", { name: "笔记" }));

    expect(screen.queryByText("项目架构约定")).toBeNull();
    expect(screen.getByText("临时笔记")).toBeTruthy();
    expect(invokeMock).not.toHaveBeenCalledWith("memory_search", expect.anything());
  });

  it("searches through the backend", async () => {
    const invokeMock = vi.fn((cmd: string) => {
      if (cmd === "memory_list") return Promise.resolve(baseEntries);
      if (cmd === "memory_search") return Promise.resolve([baseEntries[1]]);
      return Promise.resolve(undefined);
    });
    mockInvoke(invokeMock);
    render(<MemoryPanel onClose={vi.fn()} />);

    await waitFor(() => expect(screen.getByText("项目架构约定")).toBeTruthy());
    fireEvent.change(screen.getByPlaceholderText("搜索记忆..."), {
      target: { value: "FTS5" },
    });
    fireEvent.click(screen.getByRole("button", { name: "搜索" }));

    await waitFor(() => {
      expect(invokeMock).toHaveBeenCalledWith("memory_search", { query: "FTS5" });
      expect(screen.getByText("临时笔记")).toBeTruthy();
      expect(screen.queryByText("项目架构约定")).toBeNull();
    });
  });

  it("adds a memory with parsed tags", async () => {
    const invokeMock = vi.fn((cmd: string) => {
      if (cmd === "memory_list") return Promise.resolve(baseEntries);
      if (cmd === "memory_add") return Promise.resolve(baseEntries[1]);
      return Promise.resolve(undefined);
    });
    mockInvoke(invokeMock);
    render(<MemoryPanel onClose={vi.fn()} />);

    await waitFor(() => expect(screen.getByText("项目架构约定")).toBeTruthy());
    fireEvent.click(screen.getByLabelText("添加记忆"));
    fireEvent.change(screen.getByPlaceholderText("标题"), {
      target: { value: "新记忆" },
    });
    fireEvent.change(screen.getByPlaceholderText("内容..."), {
      target: { value: "新记忆正文" },
    });
    fireEvent.change(screen.getByPlaceholderText("标签(逗号分隔)"), {
      target: { value: "alpha，beta; alpha" },
    });
    fireEvent.click(screen.getByRole("button", { name: "添加" }));

    await waitFor(() => {
      expect(invokeMock).toHaveBeenCalledWith("memory_add", {
        category: "note",
        title: "新记忆",
        content: "新记忆正文",
        tags: ["alpha", "beta"],
      });
    });
  });

  it("edits an existing memory", async () => {
    const updated = {
      ...baseEntries[0],
      title: "项目架构约定（修订）",
      content: "更新后的正文",
      tags: ["架构"],
    };
    const invokeMock = vi.fn((cmd: string) => {
      if (cmd === "memory_list") return Promise.resolve(baseEntries);
      if (cmd === "memory_update") return Promise.resolve(updated);
      return Promise.resolve(undefined);
    });
    mockInvoke(invokeMock);
    render(<MemoryPanel onClose={vi.fn()} />);

    await waitFor(() => expect(screen.getByText("项目架构约定")).toBeTruthy());
    fireEvent.click(screen.getByLabelText("编辑记忆：项目架构约定"));

    fireEvent.change(screen.getByDisplayValue("项目架构约定"), {
      target: { value: "项目架构约定（修订）" },
    });
    fireEvent.change(screen.getByDisplayValue("所有后端命令统一返回 Result。"), {
      target: { value: "更新后的正文" },
    });
    fireEvent.change(screen.getByDisplayValue("架构, 规范"), {
      target: { value: "架构" },
    });
    fireEvent.click(screen.getByRole("button", { name: "保存" }));

    await waitFor(() => {
      expect(invokeMock).toHaveBeenCalledWith("memory_update", {
        id: "mem-project",
        title: "项目架构约定（修订）",
        content: "更新后的正文",
        tags: ["架构"],
      });
    });
  });

  it("deletes a memory after confirmation", async () => {
    const invokeMock = vi.fn((cmd: string) => {
      if (cmd === "memory_list") return Promise.resolve(baseEntries);
      if (cmd === "memory_delete") return Promise.resolve(true);
      return Promise.resolve(undefined);
    });
    mockInvoke(invokeMock);
    render(<MemoryPanel onClose={vi.fn()} />);

    await waitFor(() => expect(screen.getByText("临时笔记")).toBeTruthy());
    fireEvent.click(screen.getByLabelText("删除记忆：临时笔记"));
    expect(screen.getByText("确认删除记忆")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "删除" }));

    await waitFor(() => {
      expect(invokeMock).toHaveBeenCalledWith("memory_delete", { id: "mem-note" });
    });
  });

  it("syncs from Markdown and refreshes the list", async () => {
    const invokeMock = vi.fn((cmd: string) => {
      if (cmd === "memory_list") return Promise.resolve(baseEntries);
      if (cmd === "memory_sync_from_markdown") {
        return Promise.resolve({
          scannedFiles: 2,
          imported: 1,
          updated: 0,
          unchanged: 1,
          skipped: 0,
        });
      }
      return Promise.resolve(undefined);
    });
    mockInvoke(invokeMock);
    render(<MemoryPanel onClose={vi.fn()} />);

    await waitFor(() => expect(screen.getByText("项目架构约定")).toBeTruthy());
    const listCallsBefore = invokeMock.mock.calls.filter(
      ([cmd]) => cmd === "memory_list"
    ).length;
    fireEvent.click(screen.getByLabelText("从 Markdown 同步记忆"));

    await waitFor(() => {
      expect(invokeMock).toHaveBeenCalledWith("memory_sync_from_markdown");
      const listCallsAfter = invokeMock.mock.calls.filter(
        ([cmd]) => cmd === "memory_list"
      ).length;
      expect(listCallsAfter).toBeGreaterThan(listCallsBefore);
    });
  });

  it("shows an error state when loading fails", async () => {
    mockInvoke((cmd) => {
      if (cmd === "memory_list") return Promise.reject("数据库不可用");
      return Promise.resolve(undefined);
    });
    render(<MemoryPanel onClose={vi.fn()} />);

    await waitFor(() => {
      expect(screen.getByText("加载记忆失败：数据库不可用")).toBeTruthy();
    });
    expect(screen.getByText("暂无记忆条目")).toBeTruthy();
  });

  it("calls onClose from the close button", async () => {
    mockInvoke(() => Promise.resolve([]));
    const onClose = vi.fn();
    render(<MemoryPanel onClose={onClose} />);

    await waitFor(() => expect(screen.getByText("暂无记忆条目")).toBeTruthy());
    fireEvent.click(screen.getByLabelText("关闭记忆面板"));
    expect(onClose).toHaveBeenCalledTimes(1);
  });
});
