/**
 * Monaco 自定义语言注册。
 *
 * 背景：monaco-editor@0.55 的 basic-languages 自带 `typescript` / `javascript`，
 * 但**没有**注册 VS Code 使用的 `typescriptreact` / `javascriptreact` 语言 ID
 * （在 monaco-editor 包内搜不到任何注册）。Editor.tsx 的 detectLanguage 把
 * `.tsx` / `.jsx` 映射到这两个 ID，导致打开这类文件时 Monaco 找不到分词器，
 * 回落到 plaintext —— 完全没有语法高亮。
 *
 * 这里注册 `typescriptreact` / `javascriptreact` 并自带 JSX 分词规则，
 * 让 TSX/JSX 获得完整的 TS/JS + JSX 语法高亮（同时保留原有的
 * groovy/makefile/cmake/zig/nginx）。
 */
import type { languages } from "monaco-editor";
import type { Monaco } from "@monaco-editor/react";

/** 本模块注册的语言 ID（不含 Monaco 自带语言），供测试与契约断言使用。 */
export const CUSTOM_LANGUAGE_IDS = [
  "typescriptreact",
  "javascriptreact",
  "groovy",
  "makefile",
  "cmake",
  "zig",
  "nginx",
] as const;

interface CustomLanguage {
  id: string;
  aliases?: string[];
  extensions?: string[];
  filenamePatterns?: string[];
  tokenizer: languages.IMonarchLanguage;
  config: languages.LanguageConfiguration;
}

const commonBrackets: [string, string][] = [
  ["{", "}"],
  ["[", "]"],
  ["(", ")"],
];
const commonAutoClose = [
  { open: "{", close: "}" },
  { open: "[", close: "]" },
  { open: "(", close: ")" },
  { open: "'", close: "'" },
  { open: '"', close: '"' },
];

const JS_KEYWORDS = [
  "as", "async", "await", "break", "case", "catch", "class", "const", "continue",
  "debugger", "declare", "default", "delete", "do", "else", "enum", "export",
  "extends", "false", "finally", "for", "from", "function", "get", "if", "implements",
  "import", "in", "infer", "instanceof", "interface", "is", "keyof", "let", "namespace",
  "new", "null", "of", "private", "protected", "public", "readonly", "return", "satisfies",
  "set", "static", "super", "switch", "this", "throw", "true", "try", "type", "typeof",
  "var", "void", "while", "with", "yield", "constructor",
];
const TS_TYPE_KEYWORDS = [
  "any", "boolean", "bigint", "number", "object", "string", "symbol",
  "undefined", "unknown", "never",
];

/** 标识符 / 关键字通用规则（root 与 JSX 表达式内复用）。 */
function identifierRule(): [RegExp, languages.IMonarchLanguageAction] {
  return [
    /[a-zA-Z_$][\w$]*/,
    {
      cases: {
        "@keywords": "keyword",
        "@typeKeywords": "type.identifier",
        "@default": "identifier",
      },
    },
  ];
}

/** JSX 标签内部状态：属性名、字符串字面量、`{...}` 表达式、闭合标签。 */
const JSX_TAG_STATE: languages.IMonarchLanguageRule[] = [
  [/\/>/, "tag", "@pop"],
  [/>/, "tag", "@pop"],
  [/\s+/, "white"],
  [/[A-Za-z_$][\w$:.-]*(?=\s*=)/, "attribute.name"],
  [/[A-Za-z_$][\w$:.-]*/, "attribute.name"],
  [/=/, "operator"],
  [/"([^"\\]|\\.)*"/, "attribute.value"],
  [/'([^'\\]|\\.)*'/, "attribute.value"],
  [/\{/, "delimiter.bracket", "@jsxExpr"],
];

/** JSX 的 `{...}` 表达式状态：与 TS/JS 共用词法，遇到 `}` 回到标签状态。 */
const JSX_EXPR_STATE: languages.IMonarchLanguageRule[] = [
  [/\}/, "delimiter.bracket", "@pop"],
  identifierRule(),
  [/\/\/.*$/, "comment"],
  [/\/\*/, "comment", "@jsxBlockComment"],
  [/"([^"\\]|\\.)*"/, "string"],
  [/'([^'\\]|\\.)*'/, "string"],
  [/`([^`\\]|\\.)*`/, "string"],
  [/\b\d+(\.\d+)?([eE][+-]?\d+)?\b/, "number"],
  [/[{}()\[\]]/, "delimiter.bracket"],
  [/[;,.]/, "delimiter"],
  [/[=><!~?:&|+\-*\/\^%]+/, "operator"],
  [/\s+/, "white"],
];

/**
 * TSX / JSX 的 Monarch 分词器。
 *
 * 自带完整 TS/JS 词法并在 root 首位追加 `<Tag` 规则（必须先于 `/` 运算符规则，
 * 否则 `<div` 会被拆成两个 token）。返回新对象，便于测试且不共享可变状态。
 *
 * 已知取舍：Monarch 无上下文无法 100% 区分 JSX 标签与泛型参数，
 * `useState<Foo>()` 中的 `<Foo>` 可能被当作标签着色；不影响可编辑性，
 * 且 TSX/JSX 整体高亮收益远大于该边角误判。
 */
export function createJsxTokenizer(tokenPostfix: ".tsx" | ".jsx" = ".tsx"): languages.IMonarchLanguage {
  return {
    defaultToken: "",
    ignoreCase: false,
    tokenPostfix,
    keywords: JS_KEYWORDS,
    typeKeywords: TS_TYPE_KEYWORDS,
    symbols: /[=><!~?:&|+\-*\/\^%]+/,
    escapes: /\\(?:[abfnrtv\\"']|x[0-9A-Fa-f]{1,4}|u[0-9A-Fa-f]{4}|U[0-9A-Fa-f]{8})/,
    tokenizer: {
      root: [
        [/<\/?[A-Za-z][\w.:-]*/, "tag", "@jsxTag"],
        identifierRule(),
        [/\/\/.*$/, "comment"],
        [/\/\*/, "comment", "@comment"],
        [/"([^"\\]|\\.)*"/, "string"],
        [/'([^'\\]|\\.)*'/, "string"],
        [/`([^`\\]|\\.)*`/, "string"],
        [/\b\d+(\.\d+)?([eE][+-]?\d+)?\b/, "number"],
        [/[{}()\[\]]/, "@brackets"],
        [/[;,.]/, "delimiter"],
        [/[=><!~?:&|+\-*\/\^%]+/, "operator"],
        [/\s+/, "white"],
      ],
      jsxTag: JSX_TAG_STATE,
      jsxExpr: JSX_EXPR_STATE,
      jsxBlockComment: [
        [/[^/*]+/, "comment"],
        [/\*\//, "comment", "@pop"],
        [/[/*]/, "comment"],
      ],
      comment: [
        [/[^/*]+/, "comment"],
        [/\*\//, "comment", "@pop"],
        [/[/*]/, "comment"],
      ],
    },
  };
}

/** TSX / JSX 共用的语言配置（注释、括号、自动闭合）。 */
const jsxConfig: languages.LanguageConfiguration = {
  comments: { lineComment: "//", blockComment: ["/*", "*/"] },
  brackets: commonBrackets,
  autoClosingPairs: commonAutoClose,
  surroundingPairs: commonAutoClose,
};

function register(monaco: Monaco, def: CustomLanguage): void {
  // filenamePatterns 必须是字符串 glob，不能是 RegExp 对象——
  // Monaco 在 register 时会调用 filepattern.toLowerCase()，RegExp 无此方法会抛 TypeError。
  monaco.languages.register({
    id: def.id,
    aliases: def.aliases,
    extensions: def.extensions,
    filenamePatterns: def.filenamePatterns,
  });
  monaco.languages.setMonarchTokensProvider(def.id, def.tokenizer);
  monaco.languages.setLanguageConfiguration(def.id, def.config);
}

/** 注册 Monaco basic-languages 未覆盖的常用语言。 */
export function registerCustomLanguages(monaco: Monaco): void {
  // 逐语言 try/catch：任何一次注册抛错都不阻塞其它语言与黑屏兜底。
  const safeRegister = (def: CustomLanguage) => {
    try {
      register(monaco, def);
    } catch (err) {
      console.error(`[sinocode] 自定义语言 ${def.id} 注册失败（不影响启动）:`, err);
    }
  };

  // ── TSX / JSX：自带 JSX 标签分词规则 ──
  safeRegister({
    id: "typescriptreact",
    aliases: ["TypeScript JSX", "tsx"],
    extensions: [".tsx"],
    filenamePatterns: ["**/*.tsx"],
    tokenizer: createJsxTokenizer(".tsx"),
    config: jsxConfig,
  });
  safeRegister({
    id: "javascriptreact",
    aliases: ["JavaScript JSX", "jsx"],
    extensions: [".jsx"],
    filenamePatterns: ["**/*.jsx"],
    tokenizer: createJsxTokenizer(".jsx"),
    config: jsxConfig,
  });

  // ── Groovy（同时覆盖 .gradle DSL）──
  safeRegister({
    id: "groovy",
    aliases: ["groovy", "gradle", "Groovy", "Gradle"],
    extensions: [".groovy", ".gvy", ".gradle"],
    filenamePatterns: ["**/build.gradle", "**/*.gradle", "**/*.groovy", "**/*.gvy"],
    tokenizer: {
      defaultToken: "source",
      ignoreCase: false,
      tokenizer: {
        root: [
          [/@\w*/, "tag"],
          [/\/\/.*$/, "comment"],
          [/\/\*/, "comment", "@comment"],
          [/\b(class|def|public|private|protected|static|final|void|return|if|else|for|while|do|break|continue|switch|case|new|import|package|try|catch|finally|throw|throws|default|this|super|as|in|instanceof|true|false|null)\b/, "keyword"],
          [/\b(task|apply|plugin|dependencies|repositories|android|compile|implementation|api|project|files|fileTree|buildscript|configurations|sourceSets|testOptions|androidTest|debug|release|minSdkVersion|targetSdkVersion|compileSdkVersion|versionCode|versionName|proguardFiles|signingConfig|buildTypes|compileOptions|dataBinding|viewBinding|kotlinOptions)\b/, "keyword"],
          [/"([^"\\]|\\.)*"/, "string"],
          [/'([^'\\]|\\.)*'/, "string"],
          [/'''([^'\\]|\\.|')*'''/, "string"],
          [/\b\d+(\.\d+)?[lLgGeEfI]?\b/, "number"],
          [/[{}()\[\]\.,;\?:]/, "delimiter"],
          [/[+=\-*/%=<>!&|^~]/, "operator"],
        ],
        comment: [[/.*?\*\//, "comment", "@pop"], [/.*$/, "comment"]],
      },
    },
    config: {
      comments: { lineComment: "//", blockComment: ["/*", "*/"] },
      brackets: commonBrackets,
      autoClosingPairs: commonAutoClose,
    },
  });

  // ── Makefile ──
  safeRegister({
    id: "makefile",
    aliases: ["makefile", "Makefile", "make"],
    extensions: [".mk"],
    filenamePatterns: ["**/Makefile", "**/makefile", "**/GNUmakefile", "**/makefile.am"],
    tokenizer: {
      defaultToken: "source",
      ignoreCase: false,
      tokenizer: {
        root: [
          [/#.*$/, "comment"],
          [/^\s*[A-Za-z0-9_.-]+\s*:/, "type"],
          [/\b(ifeq|ifneq|ifdef|ifndef|else|endif|include|define|endef|all|clean|export|unexport)\b/, "keyword"],
          [/\$\([^)]*\)/, "variable"],
          [/\$\{[^}]*\}/, "variable"],
          [/\$[A-Z]/, "variable"],
          [/"([^"\\]|\\.)*"/, "string"],
          [/'([^'\\]|\\.)*'/, "string"],
          [/^\s*\t/, "delimiter"],
        ],
      },
    },
    config: { comments: { lineComment: "#" } },
  });

  // ── CMake ──
  safeRegister({
    id: "cmake",
    aliases: ["cmake", "CMake"],
    extensions: [".cmake", ".cmm"],
    filenamePatterns: ["**/CMakeLists.txt"],
    tokenizer: {
      defaultToken: "source",
      ignoreCase: true,
      tokenizer: {
        root: [
          [/#.*$/, "comment"],
          [/[A-Za-z0-9_]+(?=\s*\()/, "keyword"],
          [/"([^"\\]|\\.)*"/, "string"],
          [/'([^'\\]|\\.)*'/, "string"],
          [/\b\d+\b/, "number"],
          [/[{}()\[\],;]/, "delimiter"],
          [/[+=\-*/%=<>!&|^~]/, "operator"],
        ],
      },
    },
    config: {
      comments: { lineComment: "#" },
      brackets: [["{", "}"], ["(", ")"]],
      autoClosingPairs: commonAutoClose,
    },
  });

  // ── Zig ──
  safeRegister({
    id: "zig",
    aliases: ["zig", "Zig"],
    extensions: [".zig"],
    filenamePatterns: ["**/*.zig"],
    tokenizer: {
      defaultToken: "source",
      ignoreCase: false,
      tokenizer: {
        root: [
          [/\/\/.*$/, "comment"],
          [/\b(pub|fn|const|var|mut|import|export|struct|enum|union|error|return|if|else|for|while|break|continue|defer|suspend|resume|try|catch|usingnamespace|test|comptime|extern|packed|align|threadlocal|anytype|anyerror|undefined|null|true|false)\b/, "keyword"],
          [/"([^"\\]|\\.)*"/, "string"],
          [/\b\d+(\.\d+)?[a-zA-Z]*\b/, "number"],
          [/[{}()\[\]\.,;:\?]/, "delimiter"],
          [/[+=\-*/%=<>!&|^~]/, "operator"],
        ],
      },
    },
    config: {
      comments: { lineComment: "//", blockComment: ["/*", "*/"] },
      brackets: commonBrackets,
      autoClosingPairs: commonAutoClose,
    },
  });

  // ── Nginx ──
  safeRegister({
    id: "nginx",
    aliases: ["nginx", "Nginx"],
    extensions: [],
    filenamePatterns: ["**/nginx.conf", "**/*.nginx.conf"],
    tokenizer: {
      defaultToken: "source",
      ignoreCase: false,
      tokenizer: {
        root: [
          [/#.*$/, "comment"],
          [/\b(server|http|events|location|upstream|if|return|rewrite|try_files|include|listen|server_name|root|index|location_set|proxy_pass|fastcgi_pass|ssl_certificate|ssl_certificate_key|error_log|access_log|client_max_body_size|sendfile|keepalive_timeout|charset|gzip|add_header|proxy_set_header|autoindex)\b/, "keyword"],
          [/\$[A-Za-z_][A-Za-z0-9_]*/, "variable"],
          [/"([^"\\]|\\.)*"/, "string"],
          [/'([^'\\]|\\.)*'/, "string"],
          [/[{};]/, "delimiter"],
        ],
      },
    },
    config: {
      comments: { lineComment: "#" },
      brackets: [["{", "}"]],
      autoClosingPairs: [{ open: "{", close: "}" }],
    },
  });
}
