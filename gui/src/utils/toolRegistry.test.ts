import { describe, it, expect } from "vitest";
import {
  isFileEditingTool,
  showsDiffHint,
  toolRunningTimeoutMs,
  registerTool,
  FILE_EDITING_TOOL_NAMES,
  LONG_RUNNING_TOOL_MAX_AGE_MS,
  RUN_COMMAND_MAX_AGE_MS,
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

  it("run_command 统一使用 8 小时 + 余量的兜底阈值（不再按声明值缩短）", () => {
    // 声明 600s 只约束后端前台窗口；终态事件到达前，前端保持运行中的上限
    // 必须覆盖到 run_command 自身的 8 小时执行上限。
    expect(
      toolRunningTimeoutMs("run_command", { timeout_ms: 600_000 }, 150_000)
    ).toBe(RUN_COMMAND_MAX_AGE_MS);
    // 声明值小于 8h 时同样不能缩短前端兜底
    expect(toolRunningTimeoutMs("run_command", { timeout_ms: 1_000 }, 150_000)).toBe(
      RUN_COMMAND_MAX_AGE_MS
    );
    // 未声明 / 非法值 / 空参数 → 同样返回 8h 兜底
    expect(toolRunningTimeoutMs("run_command", {}, 150_000)).toBe(RUN_COMMAND_MAX_AGE_MS);
    expect(toolRunningTimeoutMs("run_command", { timeout_ms: "abc" }, 150_000)).toBe(
      RUN_COMMAND_MAX_AGE_MS
    );
    expect(toolRunningTimeoutMs("run_command", null, 150_000)).toBe(RUN_COMMAND_MAX_AGE_MS);
    // 阈值必须大于后端 28800s，避免临界点误判
    expect(RUN_COMMAND_MAX_AGE_MS).toBeGreaterThan(28_800_000);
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
