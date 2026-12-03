import { describe, expect, it } from "vitest";
import { disambiguateTabTitles, normalizeTabPath, tabTitleFor } from "./editorTabTitles";

interface TestTab {
  path: string;
  name: string;
  tabType?: "file" | "tool" | "image";
}

function titles(tabs: TestTab[]): string[] {
  const disambiguated = disambiguateTabTitles(tabs);
  return tabs.map((tab) => tabTitleFor(tab, disambiguated));
}

describe("editorTabTitles", () => {
  it("规范化 Windows 与 POSIX 路径分隔符", () => {
    expect(normalizeTabPath("C:\\work\\src\\lib.rs")).toEqual(["C:", "work", "src", "lib.rs"]);
    expect(normalizeTabPath("/work/src/lib.rs")).toEqual(["work", "src", "lib.rs"]);
  });

  it("唯一文件名保持原样", () => {
    const tabs = [
      { path: "/p/src/main.rs", name: "main.rs" },
      { path: "/p/README.md", name: "README.md" },
    ];
    expect(titles(tabs)).toEqual(["main.rs", "README.md"]);
  });

  it("同名文件追加最近的唯一父目录", () => {
    const tabs = [
      { path: "C:/p/crates/ide-lsp/src/lib.rs", name: "lib.rs" },
      { path: "C:/p/crates/ide-vcs/src/lib.rs", name: "lib.rs" },
    ];
    expect(titles(tabs)).toEqual(["lib.rs — ide-lsp", "lib.rs — ide-vcs"]);
  });

  it("父目录也重复时按唯一后缀区分，最后回退完整父路径", () => {
    const tabs = [
      { path: "/p/a/b/lib.rs", name: "lib.rs" },
      { path: "/p/b/a/lib.rs", name: "lib.rs" },
    ];
    expect(titles(tabs)).toEqual(["lib.rs — a/b", "lib.rs — b/a"]);
  });

  it("同名同目录时回退到最后一段父目录", () => {
    const tabs = [
      { path: "/p/same/foo.rs", name: "foo.rs" },
      { path: "/p/same/foo.rs", name: "foo.rs" },
    ];
    expect(titles(tabs)).toEqual(["foo.rs — p/same", "foo.rs — p/same"]);
  });

  it("工具 Tab 不参与消歧且保持显示名", () => {
    const tabs: TestTab[] = [
      { path: "/p/src/index.ts", name: "index.ts" },
      { path: "/p/test/index.ts", name: "index.ts" },
      { path: "__tool__pluginManager", name: "插件管理", tabType: "tool" },
    ];
    expect(titles(tabs)).toEqual([
      "index.ts — src",
      "index.ts — test",
      "插件管理",
    ]);
  });

  it("图片 Tab 与文件 Tab 同名时同样消歧", () => {
    const tabs: TestTab[] = [
      { path: "/p/assets/logo.svg", name: "logo.svg", tabType: "image" },
      { path: "/p/docs/logo.svg", name: "logo.svg" },
    ];
    expect(titles(tabs)).toEqual(["logo.svg — assets", "logo.svg — docs"]);
  });
});
