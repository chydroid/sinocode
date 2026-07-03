import { describe, it, expect } from "vitest";
import { parseOutputStyle } from "./settingsParsers";

describe("parseOutputStyle", () => {
  it("空字符串返回 Default + 空 customText", () => {
    expect(parseOutputStyle("")).toEqual({ dropdown: "Default", customText: "" });
  });

  it("以 'Default' 开头识别为 Default", () => {
    expect(parseOutputStyle("Default 简洁回复")).toEqual({
      dropdown: "Default",
      customText: "",
    });
  });

  it("以 'Explanatory' 开头识别为 Explanatory", () => {
    expect(parseOutputStyle("Explanatory 详细解释")).toEqual({
      dropdown: "Explanatory",
      customText: "",
    });
  });

  it("以 'Learning' 开头识别为 Learning", () => {
    expect(parseOutputStyle("Learning 教学模式")).toEqual({
      dropdown: "Learning",
      customText: "",
    });
  });

  it("Custom { instructions: \"...\" } 格式正确解析自定义指令", () => {
    const raw = 'Custom { instructions: "请用 Rust 风格回复" }';
    expect(parseOutputStyle(raw)).toEqual({
      dropdown: "Custom",
      customText: "请用 Rust 风格回复",
    });
  });

  it("Custom 格式支持多行 instructions（/s 标志）", () => {
    const raw = 'Custom {\n  instructions: "line1\\nline2"\n}';
    expect(parseOutputStyle(raw)).toEqual({
      dropdown: "Custom",
      customText: "line1\\nline2",
    });
  });

  it("无法识别的字符串回退为 Custom + 原文作 customText", () => {
    const raw = "some-unknown-format";
    expect(parseOutputStyle(raw)).toEqual({
      dropdown: "Custom",
      customText: "some-unknown-format",
    });
  });

  it("仅 'Custom' 关键字但无 instructions 字段时回退为 Custom + 原文", () => {
    const raw = "Custom without braces";
    expect(parseOutputStyle(raw)).toEqual({
      dropdown: "Custom",
      customText: "Custom without braces",
    });
  });
});
