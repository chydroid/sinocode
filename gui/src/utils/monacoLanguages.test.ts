import { describe, it, expect, vi } from "vitest";
import { compile } from "monaco-editor/esm/vs/editor/standalone/common/monarch/monarchCompile.js";
import type { Monaco } from "@monaco-editor/react";
import type { languages } from "monaco-editor";
import { detectLanguage } from "./detectLanguage";
import {
  CUSTOM_LANGUAGE_IDS,
  createJsxTokenizer,
  registerCustomLanguages,
} from "./monacoLanguages";

/**
 * monaco-editor@0.55 内置（basic-languages + TS/JS 语言服务）注册的 ID。
 * detectLanguage 允许返回的 ID 必须落在这个集合或 CUSTOM_LANGUAGE_IDS 里，
 * 否则编辑器会回落 plaintext（.tsx/.jsx 曾经的无高亮 bug 正是这么来的）。
 */
const BUILTIN_MONACO_LANGUAGE_IDS = new Set([
  "plaintext", "rust", "go", "java", "kotlin", "python", "typescript", "javascript",
  "cpp", "csharp", "ruby", "php", "swift", "scala", "dart", "elixir", "clojure",
  "fsharp", "pascal", "vb", "lua", "perl", "r", "objective-c", "cypher", "sol",
  "shell", "powershell", "bat", "json", "yaml", "markdown", "mdx", "html", "razor",
  "css", "scss", "less", "graphql", "proto", "dockerfile", "systemverilog", "verilog", "xml",
  "ini", "handlebars", "pug", "twig", "liquid", "sql", "restructuredtext", "hcl",
]);

function createFakeMonaco() {
  const registered = new Map<string, { id: string; extensions?: string[] }>();
  return {
    registered,
    languages: {
      register: (def: { id: string; extensions?: string[] }) => {
        registered.set(def.id, def);
      },
      setMonarchTokensProvider: vi.fn(),
      setLanguageConfiguration: vi.fn(),
    },
  };
}

// 所有 detectLanguage 可能返回的语言 ID 都必须真实注册（内置或自定义）。
const SAMPLE_FILENAMES = [
  "App.tsx", "main.jsx", "index.ts", "index.js", "types.d.ts",
  "main.rs", "main.go", "Main.java", "Main.kt", "app.py", "script.pyw",
  "a.c", "a.hpp", "App.cs", "lib.rb", "Gemfile", "foo.gemspec", "config.ru",
  "index.php", "App.swift", "Main.scala", "main.dart", "a.ex", "a.clj",
  "a.fs", "a.pas", "a.vb", "a.lua", "a.pl", "a.r", "a.m", "a.cypher", "a.sol",
  "build.sh", "run.bash", "a.zsh", "a.ksh", "a.ps1", "a.bat", "a.cmd",
  "data.json", "cfg.yaml", "doc.md", "doc.mkd", "page.mdx", "index.html",
  "s.xsl", "s.xsd", "view.cshtml", "a.css", "a.scss", "a.sass", "a.less",
  "a.graphql", "a.proto", "Dockerfile", "a.sv", "a.v", "a.ini", "a.toml",
  "a.hbs", "a.pug", "a.twig", "a.liquid", "a.sql", "a.rst",
  "a.gradle", "a.gradle.kts", "a.groovy", "Makefile", "CMakeLists.txt",
  "a.zig", "nginx.conf", "main.tf", "vars.hcl", "vars.tfvars", "a.astro",
  "a.vue", "a.svelte", "a.cu", "a.unknown", ".gitignore", ".env.local",
];

describe("detectLanguage 与 Monaco 语言注册契约", () => {
  it("所有映射目标都是 Monaco 真实注册的语言 ID（含 TSX/JSX）", () => {
    const fake = createFakeMonaco();
    registerCustomLanguages(fake as unknown as Monaco);

    const registered = new Set([
      ...BUILTIN_MONACO_LANGUAGE_IDS,
      ...fake.registered.keys(),
    ]);
    for (const filename of SAMPLE_FILENAMES) {
      const id = detectLanguage(filename);
      expect(registered.has(id), `${filename} → ${id} 未在 Monaco 注册`).toBe(true);
    }
  });

  it("TSX / JSX 映射到已注册的 JSX 语言 ID", () => {
    expect(detectLanguage("App.tsx")).toBe("typescriptreact");
    expect(detectLanguage("index.jsx")).toBe("javascriptreact");
  });

  it("自定义语言 ID 列表真实注册到 Monaco（含 .tsx/.jsx 扩展名）", () => {
    const fake = createFakeMonaco();
    registerCustomLanguages(fake as unknown as Monaco);

    for (const id of CUSTOM_LANGUAGE_IDS) {
      expect(fake.registered.has(id), `自定义语言 ${id} 未注册`).toBe(true);
    }
    expect(fake.registered.get("typescriptreact")?.extensions).toContain(".tsx");
    expect(fake.registered.get("javascriptreact")?.extensions).toContain(".jsx");
  });

  it("JSX 语言用字符串 glob 注册 filenamePatterns（RegExp 会抛 TypeError）", () => {
    const fake = createFakeMonaco();
    registerCustomLanguages(fake as unknown as Monaco);
    // registerCustomLanguages 内部对 RegExp 会抛错并被 try/catch 吞掉；
    // 这里通过 mock 断言调用参数，确保传的是字符串数组而非 RegExp。
    const registerSpy = vi.spyOn(fake.languages, "register");
    registerCustomLanguages(fake as unknown as Monaco);
    for (const call of registerSpy.mock.calls) {
      const patterns = (call[0] as { filenamePatterns?: unknown }).filenamePatterns as unknown[] | undefined;
      if (patterns) {
        expect(Array.isArray(patterns)).toBe(true);
        expect(patterns.every((p: unknown) => typeof p === "string")).toBe(true);
      }
    }
    registerSpy.mockRestore();
  });
});

describe("createJsxTokenizer", () => {
  it("返回独立的 TSX / JSX 分词器实例", () => {
    const tsx = createJsxTokenizer(".tsx");
    const jsx = createJsxTokenizer(".jsx");
    expect(tsx).not.toBe(jsx);
    expect(tsx.tokenPostfix).toBe(".tsx");
    expect(jsx.tokenPostfix).toBe(".jsx");
  });

  it("叠加 JSX 标签状态且在 root 首位匹配标签", () => {
    const result: languages.IMonarchLanguage = createJsxTokenizer();
    expect(result.tokenizer.jsxTag).toBeDefined();
    expect(result.tokenizer.jsxExpr).toBeDefined();
    expect(result.tokenizer.jsxBlockComment).toBeDefined();
    expect(result.keywords).toContain("const");
    expect(result.typeKeywords).toContain("string");
    // root 第一条必须是 <Tag 规则，否则 Monaco 会先用 / 运算符规则拆开 <div
    const firstRule = result.tokenizer.root[0] as unknown as string[];
    expect(String(firstRule[0])).toContain("<\\/?");
  });

  it("JSX 状态包含标签、属性、字符串与表达式闭合规则", () => {
    const result: languages.IMonarchLanguage = createJsxTokenizer();
    const tagRules = result.tokenizer.jsxTag.map((rule) => String(rule));
    expect(tagRules.some((r) => r.includes(">"))).toBe(true);
    expect(tagRules.some((r) => r.includes("attribute.name"))).toBe(true);
    expect(tagRules.some((r) => r.includes("attribute.value"))).toBe(true);
    const exprRules = result.tokenizer.jsxExpr.map((rule) => String(rule));
    expect(exprRules.some((r) => r.includes("@pop"))).toBe(true);
  });

  it("能被 Monaco 的真实 Monarch 编译器编译（状态/正则/动作合法）", () => {
    expect(() => compile("typescriptreact", createJsxTokenizer(".tsx"))).not.toThrow();
    expect(() => compile("javascriptreact", createJsxTokenizer(".jsx"))).not.toThrow();
  });
});

describe("registerCustomLanguages 容错", () => {
  it("单个语言注册失败时仍继续注册其它语言", () => {
    const calls: string[] = [];
    const fake = {
      languages: {
        register: (def: { id: string }) => {
          calls.push(def.id);
          if (def.id === "typescriptreact") throw new Error("boom");
        },
        setMonarchTokensProvider: vi.fn(),
        setLanguageConfiguration: vi.fn(),
      },
    };
    const spy = vi.spyOn(console, "error").mockImplementation(() => {});
    try {
      registerCustomLanguages(fake as unknown as Monaco);
      expect(calls).toContain("typescriptreact");
      expect(calls).toContain("javascriptreact");
      expect(calls).toContain("groovy");
      expect(spy).toHaveBeenCalled();
    } finally {
      spy.mockRestore();
    }
  });
});
