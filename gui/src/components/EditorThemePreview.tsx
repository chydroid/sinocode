/**
 * 自定义编辑器主题的实时预览。
 *
 * 设置页是工具 Tab：打开时主编辑器（Editor.tsx 里的 Monaco）会被替换卸载，
 * 用户改完取色器后看不到任何代码着色变化，很容易误以为「没有保存/应用」。
 * 这里内嵌一个只读 Mini Monaco，复用同一份 `registerCustomTheme` 与
 * `sinocode-custom` 主题名，颜色改动即时可见；持久化仍由 useEditorTheme 自动完成。
 */
import { useEffect, useRef } from "react";
import Editor, { type Monaco } from "@monaco-editor/react";
import {
  CUSTOM_THEME_MONACO_NAME,
  registerCustomTheme,
  type CustomThemeConfig,
} from "../utils/editorThemes";

/**
 * 覆盖关键字/字符串/数字/类型/注释/属性等常见 token 的示例代码。
 *
 * 刻意用 Rust 而非 TypeScript：Rust 走 Monaco 的 Monarch 主线程分词，
 * 不需要 ts.worker；设置页只为预览配色，不应额外拉起语言服务 worker。
 */
const SAMPLE = `// 实时预览：注释、关键字、字符串与类型高亮
#[derive(Debug)]
struct ThemeSample {
    base: String,
    overrides: usize,
}

fn describe_theme(sample: &ThemeSample) -> String {
    format!("{} · {} overrides", sample.base, sample.overrides)
}

fn main() {
    let sample = ThemeSample { base: "github-dark".into(), overrides: 0 };
    println!("{}", describe_theme(&sample));
    let _ = (42, true, std::option::Option::<u8>::None);
}`;

export function EditorThemePreview({ config }: { config: CustomThemeConfig }) {
  const monacoRef = useRef<Monaco | null>(null);

  useEffect(() => {
    const monaco = monacoRef.current;
    if (!monaco) return;
    // 颜色项变更时重定义主题。当前主题名未变时 Monaco 会原地刷新，
    // 不需要重建编辑器（重建会丢失滚动位置并造成闪烁）。
    registerCustomTheme(monaco, config);
    monaco.editor.setTheme(CUSTOM_THEME_MONACO_NAME);
  }, [config]);

  return (
    <div className="h-52 overflow-hidden rounded-md border border-border">
      <Editor
        height="100%"
        defaultLanguage="rust"
        defaultValue={SAMPLE}
        theme={CUSTOM_THEME_MONACO_NAME}
        // beforeMount 早于 create() 后的首次 setTheme，确保预览不会回退成浅色 vs。
        beforeMount={(monaco) => registerCustomTheme(monaco, config)}
        onMount={(_editor, monaco) => {
          monacoRef.current = monaco;
        }}
        options={{
          readOnly: true,
          minimap: { enabled: false },
          fontSize: 12,
          lineNumbersMinChars: 3,
          glyphMargin: false,
          folding: false,
          scrollBeyondLastLine: false,
          renderLineHighlight: "all",
          automaticLayout: true,
          wordWrap: "off",
          contextmenu: false,
        }}
      />
    </div>
  );
}
