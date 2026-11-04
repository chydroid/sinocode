import { describe, it, expect } from "vitest";
import {
  isFileEditingTool,
  showsDiffHint,
  toolRunningTimeoutMs,
  registerTool,
  FILE_EDITING_TOOL_NAMES,
  LONG_RUNNING_TOOL_MAX_AGE_MS,
  RUN_COMMAND_TIMEOUT_MARGIN_MS,
} from "./toolRegistry";

describe("toolRegistry：工具展示能力注册表", () => {
  it("文件编辑类工具集合与注册表一致", () => {
    for (const name of FILE_EDITING_TOOL_NAMES) {
      expect(isFileEditingTool(name)).toBe(true);
    }
    expect(isFileEditingTool("read_file")).toBe(false);
    expect(isFileEditingTool("run_command")).toBe(false);
    expect(isFileEditingTool("multi_file_edit")).toBe(true);
  });

  it("Diff 提示默认跟随 fileEditing，delete_file 单独关闭", () => {
    expect(showsDiffHint("write_file")).toBe(true);
    expect(showsDiffHint("edit_file")).toBe(true);
    expect(showsDiffHint("delete_file")).toBe(false);
    // 非编辑工具不显示 Diff 提示
    expect(showsDiffHint("read_file")).toBe(false);
    expect(showsDiffHint("__未注册工具__")).toBe(false);
  });

  it("子代理工具使用长耗时阈值，不受默认值影响", () => {
    expect(toolRunningTimeoutMs("run_subagents_parallel", null, 150_000)).toBe(
      LONG_RUNNING_TOOL_MAX_AGE_MS
    );
    expect(toolRunningTimeoutMs("task", null, 150_000)).toBe(LONG_RUNNING_TOOL_MAX_AGE_MS);
  });

  it("run_command 按声明的 timeout_ms 放宽，未声明时沿用默认值", () => {
    expect(
      toolRunningTimeoutMs("run_command", { timeout_ms: 600_000 }, 150_000)
    ).toBe(600_000 + RUN_COMMAND_TIMEOUT_MARGIN_MS);
    // 声明值小于默认值时仍取默认值，不缩短既有兜底
    expect(toolRunningTimeoutMs("run_command", { timeout_ms: 1_000 }, 150_000)).toBe(150_000);
    // 未声明 / 非法值 → 交给调用方默认值
    expect(toolRunningTimeoutMs("run_command", {}, 150_000)).toBeUndefined();
    expect(toolRunningTimeoutMs("run_command", { timeout_ms: "abc" }, 150_000)).toBeUndefined();
    expect(toolRunningTimeoutMs("run_command", null, 150_000)).toBeUndefined();
  });

  it("普通工具不声明超时差异", () => {
    expect(toolRunningTimeoutMs("read_file", null, 150_000)).toBeUndefined();
    expect(toolRunningTimeoutMs("__未注册工具__", null, 150_000)).toBeUndefined();
  });

  it("新增工具只需注册一次即可获得对应能力", () => {
    registerTool("__test_new_edit_tool__", { fileEditing: true });
    expect(isFileEditingTool("__test_new_edit_tool__")).toBe(true);
    expect(showsDiffHint("__test_new_edit_tool__")).toBe(true);

    // 增量注册可覆盖单项能力（如关闭 Diff 提示），不丢失已有字段
    registerTool("__test_new_edit_tool__", { diffHint: false });
    expect(isFileEditingTool("__test_new_edit_tool__")).toBe(true);
    expect(showsDiffHint("__test_new_edit_tool__")).toBe(false);
  });
});
