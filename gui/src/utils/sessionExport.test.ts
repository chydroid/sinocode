import { describe, it, expect } from "vitest";
import {
  sessionToMarkdown,
  sessionToHtml,
  escapeHtml,
} from "./sessionExport";
import type { ChatDisplayItem } from "./chatTransformers";

const sample: ChatDisplayItem[] = [
  { type: "user", content: "你好" },
  {
    type: "assistant",
    content: "我是助手",
    reasoning: "思考一下",
  },
  {
    type: "tool_call",
    call_id: "c1",
    tool_name: "read_file",
    tool_args: { path: "src/a.ts" },
    status: "success",
  },
  { type: "system", content: "系统消息" },
  { type: "error", content: "出错" },
];

describe("escapeHtml", () => {
  it("转义危险字符", () => {
    expect(escapeHtml("<a href=\"x\">&'\"</a>")).toBe(
      "&lt;a href=&quot;x&quot;&gt;&amp;&#39;&quot;&lt;/a&gt;"
    );
  });
});

describe("sessionToMarkdown", () => {
  it("包含用户与助手消息", () => {
    const md = sessionToMarkdown("t", sample);
    expect(md).toContain("# t");
    expect(md).toContain("🧑 用户");
    expect(md).toContain("你好");
    expect(md).toContain("🤖 助手");
    expect(md).toContain("我是助手");
  });

  it("助手思考过程放在 details 中", () => {
    const md = sessionToMarkdown("t", sample);
    expect(md).toContain("<summary>💭 思考过程</summary>");
    expect(md).toContain("思考一下");
  });

  it("工具调用包含工具名与参数", () => {
    const md = sessionToMarkdown("t", sample);
    expect(md).toContain("read_file");
    expect(md).toContain("src/a.ts");
  });
});

describe("sessionToHtml", () => {
  it("生成自包含页面并转义危险内容", () => {
    const dangerous: ChatDisplayItem[] = [
      { type: "user", content: "<script>alert(1)</script> & \"" },
    ];
    const html = sessionToHtml("t<", dangerous);
    expect(html).toContain("<!DOCTYPE html>");
    expect(html).toContain("<title>t&lt;</title>");
    // 危险内容被转义，不能直接出现 </script>
    expect(html).not.toContain("</script>");
    expect(html).toContain("&lt;script&gt;alert(1)&lt;/script&gt;");
  });

  it("包含工具调用、系统与错误分区", () => {
    const html = sessionToHtml("t", sample);
    expect(html).toContain("class=\"msg user\"");
    expect(html).toContain("class=\"msg assistant\"");
    expect(html).toContain("class=\"msg tool\"");
    expect(html).toContain("read_file");
    expect(html).toContain("class=\"msg system\"");
    expect(html).toContain("class=\"msg error\"");
    expect(html).toContain("思考一下");
  });
});