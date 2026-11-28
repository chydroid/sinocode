import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import "./index.css";
import { ThemeProvider } from "./contexts/ThemeContext";
import { I18nProvider } from "./i18n";
import { loader } from "@monaco-editor/react";
import * as monaco from "monaco-editor";
import { registerCustomLanguages } from "./utils/monacoLanguages";
import { registerEditorThemes } from "./utils/editorThemes";

loader.config({ monaco });

// 注册 Monaco basic-languages 未覆盖的常用语言（含 TSX/JSX 的 JSX 高亮）。
// 注册过程逐语言 try/catch，任何一次失败都不阻塞应用启动（黑屏兜底）。
registerCustomLanguages(monaco);

// 注册编辑器独立主题（One Dark / Solarized Light）。
// 必须在 Editor 首次 setTheme 前完成，否则主题名未注册会回退。
registerEditorThemes(monaco);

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
