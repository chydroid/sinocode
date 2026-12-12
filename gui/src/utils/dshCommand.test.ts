import { describe, it, expect } from "vitest";
import { isDshCommand, isLocalCommand } from "./dshCommand";

describe("isDshCommand：DSH 插件命令识别（与后端 parse_dsh_command 认领口径一致）", () => {
  it("识别裸 dsh plugin 命令（含 --profile 与 add）", () => {
    expect(
      isDshCommand("dsh plugin --profile web add github:alchaincyf/huashu-design")
    ).toBe(true);
    expect(isDshCommand("dsh plugin add ds-harness-remote")).toBe(true);
  });

  it("识别带前导 / 的写法与大小写混写", () => {
    expect(isDshCommand("/dsh plugin add x")).toBe(true);
    expect(isDshCommand("/DSH Plugin --profile=web ADD github:a/b")).toBe(true);
    expect(isDshCommand("DSH PLUGIN")).toBe(true);
  });

  it("容忍首尾空白与 / 后空白", () => {
    expect(isDshCommand("  dsh plugin add x  ")).toBe(true);
    expect(isDshCommand("/ dsh plugin add x")).toBe(true);
  });

  it("只有 dsh plugin 两个词也认领（后端回用法提示）", () => {
    expect(isDshCommand("dsh plugin")).toBe(true);
    expect(isDshCommand("dsh plugin add")).toBe(true);
  });

  it("普通聊天与句中提及 dsh 的文本不认领", () => {
    expect(isDshCommand("你好，帮我修个 bug")).toBe(false);
    expect(isDshCommand("请帮我运行 dsh plugin add x")).toBe(false);
    expect(isDshCommand("dsh 是什么工具？")).toBe(false);
    expect(isDshCommand("dsh something else")).toBe(false);
    expect(isDshCommand("plugin dsh add x")).toBe(false);
    expect(isDshCommand("dsh")).toBe(false);
    expect(isDshCommand("")).toBe(false);
    expect(isDshCommand("   ")).toBe(false);
  });
});

describe("isLocalCommand：斜杠命令与 dsh 命令统一视为端上命令", () => {
  it("斜杠命令照旧认领", () => {
    expect(isLocalCommand("/cost")).toBe(true);
    expect(isLocalCommand("  /plugin list")).toBe(true);
  });

  it("dsh 命令与斜杠命令同权：不能插话给模型", () => {
    expect(isLocalCommand("dsh plugin add ds-harness-remote")).toBe(true);
    expect(isLocalCommand("/dsh plugin add x")).toBe(true);
  });

  it("普通聊天不认领", () => {
    expect(isLocalCommand("继续修 bug")).toBe(false);
    expect(isLocalCommand("请帮我运行 dsh plugin add x")).toBe(false);
    expect(isLocalCommand("")).toBe(false);
  });
});