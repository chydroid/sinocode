/**
 * 根据文件名推断 Monaco 语言 ID。
 *
 * 从 Editor.tsx 抽出为纯函数，便于表驱动单测与契约断言：
 * 这里返回的 ID 必须在 Monaco 中真实注册（内置 basic-languages 或
 * monacoLanguages.ts 的自定义注册），否则编辑器会回落 plaintext、完全没有高亮。
 *
 * 历史坑：曾把 .tsx/.jsx 映射到 VS Code 的 `typescriptreact`/`javascriptreact`，
 * 但 monaco-editor 从不注册这两个 ID，导致 TSX/JSX 文件无高亮。
 * 现由 monacoLanguages.ts 注册这两个语言（带 JSX 分词规则）。
 */
export function detectLanguage(filename: string): string {
  const lower = filename.toLowerCase();
  const lastDot = filename.lastIndexOf(".");
  const ext = lastDot >= 0 ? filename.slice(lastDot + 1).toLowerCase() : "";

  // ── 组合扩展名 / 固定文件名特判（优先级最高）──
  // Kotlin DSL 的 Gradle（.gradle.kts）用 Kotlin 高亮；Groovy DSL 的 .gradle 用自定义 groovy tokenizer
  if (lower.endsWith(".gradle.kts")) return "kotlin";
  if (lower.endsWith(".gradle")) return "groovy";
  if (lower.endsWith(".kts")) return "kotlin";
  if (lower.endsWith(".blade.php")) return "php";
  if (lower.endsWith(".d.ts")) return "typescript";

  // 无扩展名 / 固定文件名
  if (lower === "dockerfile") return "dockerfile";
  if (lower === "makefile" || lower === "gnumakefile" || lower === "gmakefile") return "makefile";
  if (lower === "cmakelists.txt") return "cmake";
  if (lower === "gemfile" || lower === "rakefile" || lower === "podfile") return "ruby";
  if (lower === "pubspec.yaml" || lower === "pubspec.yml" || lower === "pubspec.lock") return "yaml";
  if (lower === "nginx.conf" || lower.endsWith(".nginx.conf")) return "nginx";

  // 常见点文件：Monaco 原生 ini 可识别 # 和 // 注释，用作各类配置文件近似高亮
  const dotfileLangMap: Record<string, string> = {
    ".gitignore": "ini",
    ".gitattributes": "ini",
    ".dockerignore": "ini",
    ".npmignore": "ini",
    ".eslintignore": "ini",
    ".prettierignore": "ini",
    ".editorconfig": "ini",
    ".gitmodules": "ini",
    ".env": "ini",
    ".env.local": "ini",
    ".env.example": "ini",
    ".env.development": "ini",
    ".env.production": "ini",
    ".properties": "ini",
  };
  if (dotfileLangMap[lower]) return dotfileLangMap[lower];

  // ── 扩展名 → Monaco 语言 ID 映射表 ──
  // 三类来源：(A) Monaco basic-languages 原生；(B) main.tsx 用 Monarch 自定义注册；(C) 近似回退
  const langMap: Record<string, string> = {
    // ── 核心编程语言（A）──
    rs: "rust",
    go: "go",
    java: "java",
    kt: "kotlin",
    py: "python", pyw: "python",
    // TSX/JSX 走 monacoLanguages.ts 注册的 JSX 分词器（非 VS Code 内置 ID）
    ts: "typescript", tsx: "typescriptreact", mts: "typescript", cts: "typescript",
    js: "javascript", jsx: "javascriptreact", mjs: "javascript", cjs: "javascript",
    c: "cpp", h: "cpp", cpp: "cpp", cxx: "cpp", cc: "cpp", hpp: "cpp", hh: "cpp", hxx: "cpp",
    cs: "csharp", csx: "csharp",
    rb: "ruby", gemspec: "ruby", ru: "ruby",
    php: "php", php4: "php", php5: "php", phtml: "php",
    swift: "swift",
    scala: "scala", sc: "scala",
    dart: "dart",
    elixir: "elixir", ex: "elixir", exs: "elixir",
    clj: "clojure", cljs: "clojure", cljc: "clojure",
    fsharp: "fsharp", fs: "fsharp", fsx: "fsharp", fsi: "fsharp",
    pascal: "pascal", pas: "pascal", p: "pascal", pp: "pascal",
    vb: "vb",
    lua: "lua",
    perl: "perl", pl: "perl", pm: "perl",
    r: "r",
    m: "objective-c", mm: "objective-c",
    cypher: "cypher",
    sol: "sol",

    // ── 脚本（A）──
    sh: "shell", bash: "shell", zsh: "shell", ksh: "shell",
    ps1: "powershell", psm1: "powershell", psd1: "powershell",
    bat: "bat", cmd: "bat",

    // ── 标记 / 样式 / 配置（A）──
    json: "json",
    yaml: "yaml", yml: "yaml",
    md: "markdown", markdown: "markdown", mdx: "mdx", mkd: "markdown",
    html: "html", htm: "html", mdoc: "html",
    xml: "xml", xsl: "xml", xsd: "xml",
    cshtml: "razor",
    css: "css", scss: "scss", sass: "scss", less: "less",
    graphql: "graphql", gql: "graphql",
    proto: "proto",
    dockerfile: "dockerfile",
    systemverilog: "systemverilog", sv: "systemverilog",
    verilog: "verilog", v: "verilog",

    // ── 基础 ini 配置（A）──
    ini: "ini", properties: "ini", cfg: "ini", conf: "ini",
    toml: "ini", gitconfig: "ini", gitattributes: "ini", editorconfig: "ini",

    // ── 模板语言（A）──
    handlebars: "handlebars", hbs: "handlebars",
    pug: "pug", jade: "pug",
    twig: "twig",
    liquid: "liquid",

    // ── 数据库（A）──
    sql: "sql", pgsql: "sql", mysql: "sql",

    // ── 文档（A）──
    rst: "restructuredtext",

    // ── B：Monaco 不原生支持，但 main.tsx 注册了 Monarch tokenizer ──
    // Groovy / Gradle DSL（Groovy tokenizer 同时覆盖 .gradle 文件）
    groovy: "groovy", gvy: "groovy",
    // 构建系统
    makefile: "makefile", mk: "makefile",
    cmake: "cmake", cmm: "cmake",
    // Zig 系统语言
    zig: "zig",
    // Nginx 配置
    nginx: "nginx",

    // ── 基础设施即代码（A：Monaco 自带 hcl）──
    hcl: "hcl", tf: "hcl", tfvars: "hcl",

    // ── C：近似回退 ──
    cu: "cpp", cuh: "cpp",          // CUDA 以 C++ 高亮
    vue: "html", svelte: "html",   // 单文件组件以 HTML 近似
    astro: "html",                 // Astro 以 HTML 近似
  };

  if (ext && langMap[ext]) return langMap[ext];

  // 末位回退（组合扩展名已在上层处理）
  if (ext === "kts") return "kotlin";
  if (ext === "gradle") return "groovy";

  return "plaintext";
}
