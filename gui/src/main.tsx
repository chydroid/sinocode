import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import "./index.css";
import { ThemeProvider } from "./contexts/ThemeContext";
import { I18nProvider } from "./i18n";
import { loader } from "@monaco-editor/react";
import * as monaco from "monaco-editor";

loader.config({ monaco });

// ── 注册 Monaco basic-languages 未覆盖的常用语言 ──
// 仅注册 Monaco 不存在的语言，避免与内置 shell 冲突
(function registerCustomLanguages() {
  const register = (id: string, aliases: string[], extensions: string[], filenamePatterns: any, tokenizer: any, config: any) => {
    monaco.languages.register({ id, aliases, extensions, filenamePatterns });
    monaco.languages.setMonarchTokensProvider(id, tokenizer);
    monaco.languages.setLanguageConfiguration(id, config);
  };

  const commonBrackets = [["{","}"],["[","]"],["(",")"]];
  const commonAutoClose = [
    { open:"{", close:"}" }, { open:"[", close:"]" }, { open:"(", close:")" },
    { open:"'", close:"'" }, { open:'"', close:'"' },
  ];

  // 注册过程包裹 try/catch：任何一次注册抛错都不应阻塞应用启动（黑屏兜底）。
  try {
  // ── Groovy（同时覆盖 .gradle DSL）──
  register("groovy",
    ["groovy", "gradle", "Groovy", "Gradle"],
    [".groovy", ".gvy", ".gradle"],
    // ⚠️ filenamePatterns 必须是字符串 glob，不能是 RegExp 对象——
    // Monaco 在 register 时会调用 filepattern.toLowerCase()，RegExp 无此方法会抛 TypeError
    ["**/build.gradle", "**/*.gradle", "**/*.groovy", "**/*.gvy"],
    {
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
    { comments: { lineComment: "//", blockComment: ["/*","*/"] }, brackets: commonBrackets, autoClosingPairs: commonAutoClose }
  );

  // ── Makefile ──
  register("makefile",
    ["makefile", "Makefile", "make"],
    [".mk"],
    ["**/Makefile", "**/makefile", "**/GNUmakefile", "**/makefile.am"],
    {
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
    { comments: { lineComment: "#" } }
  );

  // ── CMake ──
  register("cmake",
    ["cmake", "CMake"],
    [".cmake", ".cmm"],
    ["**/CMakeLists.txt"],
    {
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
    { comments: { lineComment: "#" }, brackets: [["{","}"],["(",")"]], autoClosingPairs: commonAutoClose }
  );

  // ── Zig ──
  register("zig",
    ["zig", "Zig"],
    [".zig"],
    ["**/*.zig"],
    {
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
    { comments: { lineComment: "//", blockComment: ["/*","*/"] }, brackets: commonBrackets, autoClosingPairs: commonAutoClose }
  );

  // ── Nginx ──
  register("nginx",
    ["nginx", "Nginx"],
    [],
    ["**/nginx.conf", "**/*.nginx.conf"],
    {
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
    { comments: { lineComment: "#" }, brackets: [["{","}"]], autoClosingPairs: [{ open:"{", close:"}" }] }
  );
  } catch (err) {
    // 注册失败只打印日志，绝不让应用黑屏
    console.error("[sinocode] 自定义语言注册失败（不影响启动）:", err);
  }
})();


monaco.editor.defineTheme("vs-dark-black", {
  base: "vs-dark",
  inherit: true,
  rules: [],
  colors: {
    "editor.background": "#1a1a1a",
    "editorGutter.background": "#141414",
    "editor.lineHighlightBackground": "#262626",
    "editor.lineHighlightBorder": "#1a1a1a",
  },
});

ReactDOM.createRoot(document.getElementById("root")!).render(
  <React.StrictMode>
    <ThemeProvider>
      <I18nProvider>
        <App />
      </I18nProvider>
    </ThemeProvider>
  </React.StrictMode>
);
