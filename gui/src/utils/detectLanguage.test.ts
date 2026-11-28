import { describe, it, expect } from "vitest";
import { detectLanguage } from "./detectLanguage";

describe("detectLanguage", () => {
  it.each([
    // 报告的问题：TSX / JSX 必须有可用的 JSX 分词器语言 ID
    ["App.tsx", "typescriptreact"],
    ["index.jsx", "javascriptreact"],
    ["types.d.ts", "typescript"],
    ["index.ts", "typescript"],
    ["index.js", "javascript"],
    ["main.mts", "typescript"],
    ["main.cts", "typescript"],
    ["a.mjs", "javascript"],
    ["a.cjs", "javascript"],
    // 常见点文件 / 组合扩展名
    ["a.gradle.kts", "kotlin"],
    ["build.gradle", "groovy"],
    ["view.blade.php", "php"],
    ["Dockerfile", "dockerfile"],
    ["Makefile", "makefile"],
    ["CMakeLists.txt", "cmake"],
    ["nginx.conf", "nginx"],
    [".gitignore", "ini"],
    [".env.local", "ini"],
    // 新增常用格式
    ["main.tf", "hcl"],
    ["vars.hcl", "hcl"],
    ["terraform.tfvars", "hcl"],
    ["Page.astro", "html"],
    ["a.pyw", "python"],
    ["a.gemspec", "ruby"],
    ["config.ru", "ruby"],
    ["a.xsl", "xml"],
    ["a.xsd", "xml"],
    ["a.sass", "scss"],
    ["doc.mkd", "markdown"],
    // 其它回归
    ["a.rs", "rust"],
    ["a.json", "json"],
    ["a.md", "markdown"],
    ["a.vue", "html"],
    ["a.unknown", "plaintext"],
  ])("%s → %s", (filename, expected) => {
    expect(detectLanguage(filename)).toBe(expected);
  });
});
