import { useState, useEffect, useCallback, useRef } from "react";
import Editor, { OnMount, Monaco } from "@monaco-editor/react";
import { invoke } from "@tauri-apps/api/core";
import { FiX, FiCircle, FiCode } from "react-icons/fi";
import { useInlineCompletion } from "../hooks/useInlineCompletion";
import { useTheme } from "../hooks/useTheme";

// 打开的标签页
interface Tab {
  path: string;
  name: string;
  content: string;
  originalContent: string;
  language: string;
}

// 根据文件扩展名推断语言
function detectLanguage(filename: string): string {
  const ext = filename.split(".").pop()?.toLowerCase() || "";
  const langMap: Record<string, string> = {
    rs: "rust",
    ts: "typescript",
    tsx: "typescript",
    js: "javascript",
    jsx: "javascript",
    py: "python",
    go: "go",
    java: "java",
    json: "json",
    yaml: "yaml",
    yml: "yaml",
    toml: "ini",
    md: "markdown",
    html: "html",
    css: "css",
    scss: "scss",
    sql: "sql",
    sh: "shell",
    bash: "shell",
  };
  return langMap[ext] || "plaintext";
}

// 判断当前光标位置是否应该触发补全
function shouldTriggerCompletion(
  model: { getLineContent: (line: number) => string },
  lineNumber: number,
  column: number
): boolean {
  const lineContent = model.getLineContent(lineNumber);
  const textBeforeCursor = lineContent.substring(0, column - 1);
  const textAfterCursor = lineContent.substring(column - 1);

  // 空行不触发
  if (lineContent.trim().length === 0) return false;

  // 行末尾才触发（光标后只有空白）
  if (textAfterCursor.trim().length > 0) return false;

  // 注释行不触发
  const trimmed = lineContent.trimStart();
  if (trimmed.startsWith("//") || trimmed.startsWith("#") || trimmed.startsWith("/*")) return false;

  // 字符串内不触发（简单判断：引号数量为奇数）
  const singleQuotes = (textBeforeCursor.match(/'/g) || []).length;
  const doubleQuotes = (textBeforeCursor.match(/"/g) || []).length;
  if (singleQuotes % 2 !== 0 || doubleQuotes % 2 !== 0) return false;

  return true;
}

export default function EditorPanel() {
  const [tabs, setTabs] = useState<Tab[]>([]);
  const [activeTab, setActiveTab] = useState<string | null>(null);
  const editorRef = useRef<Parameters<OnMount>[0] | null>(null);
  const monacoRef = useRef<Monaco | null>(null);
  const providerRef = useRef<ReturnType<Monaco["languages"]["registerInlineCompletionsProvider"]> | null>(null);
  const { requestCompletion, dismissCompletion } =
    useInlineCompletion();
  const { isDark, isHighContrast } = useTheme();

  // 注册内联补全 Provider
  const registerInlineCompletionProvider = useCallback(
    (monacoInstance: Monaco, language: string) => {
      // 清除旧的 provider
      if (providerRef.current) {
        providerRef.current.dispose();
      }

      providerRef.current =
        monacoInstance.languages.registerInlineCompletionsProvider(language, {
          provideInlineCompletions: async (
            // eslint-disable-next-line @typescript-eslint/no-explicit-any
            model: any,
            position: { lineNumber: number; column: number },
            context: { triggerKind: number },
            token: { isCancellationRequested: boolean }
          ) => {
            // 仅在触发模式为自动时请求补全
            if (context.triggerKind !== 0 && context.triggerKind !== 2) {
              return { items: [] };
            }

            const lineNumber = position.lineNumber;
            const column = position.column;

            // 检查是否应该触发补全
            if (!shouldTriggerCompletion(model, lineNumber, column)) {
              return { items: [] };
            }

            // 获取当前活动标签页信息
            const currentTab = tabs.find((t) => t.path === activeTab);
            if (!currentTab) return { items: [] };

            // 请求补全
            await requestCompletion(
              currentTab.path,
              model.getValue(),
              lineNumber - 1, // Monaco 行号从 1 开始，转为 0 开始
              column - 1, // Monaco 列号从 1 开始，转为 0 开始
              currentTab.language
            );

            if (token.isCancellationRequested) {
              return { items: [] };
            }

            // requestCompletion 是防抖函数，不直接返回结果
            // 补全结果通过 lastCompletion 状态获取
            return { items: [] };
          },
          freeInlineCompletions: () => {},
        });
    },
    [tabs, activeTab, requestCompletion]
  );

  // 监听打开文件事件
  useEffect(() => {
    const handleOpenFile = async (e: Event) => {
      const path = (e as CustomEvent).detail as string;
      // 检查是否已打开
      const existing = tabs.find((t) => t.path === path);
      if (existing) {
        setActiveTab(path);
        return;
      }
      // 读取文件内容
      try {
        const content = await invoke<string>("read_file", { path });
        const name = path.split(/[\\/]/).pop() || path;
        const language = detectLanguage(name);
        const newTab: Tab = {
          path,
          name,
          content,
          originalContent: content,
          language,
        };
        setTabs((prev) => [...prev, newTab]);
        setActiveTab(path);
      } catch (err) {
        console.error("打开文件失败:", err);
      }
    };

    window.addEventListener("open-file", handleOpenFile);
    return () => window.removeEventListener("open-file", handleOpenFile);
  }, [tabs]);

  // 当活动标签页切换时，重新注册补全 Provider
  useEffect(() => {
    if (!monacoRef.current || !activeTab) return;
    const currentTab = tabs.find((t) => t.path === activeTab);
    if (currentTab) {
      registerInlineCompletionProvider(monacoRef.current, currentTab.language);
    }
    return () => {
      if (providerRef.current) {
        providerRef.current.dispose();
      }
    };
  }, [activeTab, tabs, registerInlineCompletionProvider]);

  // 关闭标签页
  const closeTab = useCallback(
    (path: string, e: React.MouseEvent) => {
      e.stopPropagation();
      const idx = tabs.findIndex((t) => t.path === path);
      const newTabs = tabs.filter((t) => t.path !== path);
      setTabs(newTabs);
      // 如果关闭的是当前活动标签页，切换到相邻标签
      if (activeTab === path && newTabs.length > 0) {
        const nextIdx = Math.min(idx, newTabs.length - 1);
        setActiveTab(newTabs[nextIdx].path);
      } else if (newTabs.length === 0) {
        setActiveTab(null);
      }
    },
    [tabs, activeTab]
  );

  // 编辑器内容变更
  const handleEditorChange = useCallback(
    (value: string | undefined) => {
      if (!activeTab || !value) return;
      setTabs((prev) =>
        prev.map((t) =>
          t.path === activeTab ? { ...t, content: value } : t
        )
      );
    },
    [activeTab]
  );

  // 保存文件
  const handleSave = useCallback(async () => {
    if (!activeTab) return;
    const currentTab = tabs.find((t) => t.path === activeTab);
    if (!currentTab) return;
    try {
      await invoke("write_file", { path: currentTab.path, content: currentTab.content });
      // 更新 originalContent 标记为已保存
      setTabs((prev) =>
        prev.map((t) =>
          t.path === activeTab ? { ...t, originalContent: t.content } : t
        )
      );
    } catch (err) {
      console.error("保存文件失败:", err);
    }
  }, [activeTab, tabs]);

  // Ctrl+S 保存快捷键
  useEffect(() => {
    const handleKeyDown = (e: KeyboardEvent) => {
      if ((e.ctrlKey || e.metaKey) && e.key === "s") {
        e.preventDefault();
        handleSave();
      }
    };
    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, [handleSave]);

  // 编辑器挂载
  const handleEditorMount: OnMount = useCallback(
    (editor, monacoInstance) => {
      editorRef.current = editor;
      monacoRef.current = monacoInstance;

      // Esc 拒绝补全
      editor.addCommand(
        monacoInstance.KeyCode.Escape,
        () => {
          dismissCompletion();
        },
        "!suggestWidgetVisible"
      );

      // 为当前语言注册补全 Provider
      const currentTab = tabs.find((t) => t.path === activeTab);
      if (currentTab) {
        registerInlineCompletionProvider(monacoInstance, currentTab.language);
      }
    },
    [tabs, activeTab, registerInlineCompletionProvider, dismissCompletion]
  );

  const currentTab = tabs.find((t) => t.path === activeTab);

  // Monaco 主题跟随应用主题
  const monacoTheme = isDark || isHighContrast ? "vs-dark" : "vs";

  return (
    <div className="flex flex-col h-full">
      {/* 标签栏 */}
      <div className="flex items-center bg-surface-secondary border-b border-border overflow-x-auto">
        {tabs.map((tab) => {
          const isActive = tab.path === activeTab;
          const isModified = tab.content !== tab.originalContent;
          return (
            <div
              key={tab.path}
              className={`flex items-center gap-1.5 px-3 py-1.5 text-sm cursor-pointer border-r border-border select-none whitespace-nowrap ${
                isActive
                  ? "bg-surface text-text border-t-2 border-t-accent"
                  : "bg-surface-secondary text-text-tertiary hover:bg-surface-hover"
              }`}
              onClick={() => setActiveTab(tab.path)}
            >
              <span className="truncate max-w-[120px]">{tab.name}</span>
              {isModified && (
                <FiCircle className="w-2.5 h-2.5 text-accent flex-shrink-0 fill-current" />
              )}
              <button
                className="p-0.5 hover:bg-surface-active rounded ml-1"
                onClick={(e) => closeTab(tab.path, e)}
              >
                <FiX className="w-3 h-3" />
              </button>
            </div>
          );
        })}
      </div>

      {/* 编辑器 */}
      <div className="flex-1">
        {currentTab ? (
          <Editor
            height="100%"
            language={currentTab.language}
            value={currentTab.content}
            onChange={handleEditorChange}
            onMount={handleEditorMount}
            theme={monacoTheme}
            options={{
              fontSize: 14,
              fontFamily: '"JetBrains Mono", "Fira Code", monospace',
              minimap: { enabled: true },
              scrollBeyondLastLine: false,
              wordWrap: "on",
              automaticLayout: true,
              padding: { top: 8 },
              lineNumbers: "on",
              renderLineHighlight: "line",
              bracketPairColorization: { enabled: true },
              // 内联补全建议设置
              suggest: {
                showInlineDetails: true,
              },
            }}
          />
        ) : (
          <div className="flex items-center justify-center h-full text-text-tertiary">
            <div className="text-center">
              <FiCode className="w-12 h-12 mx-auto mb-4 text-text-tertiary" />
              <p className="text-lg text-text">CnCoder</p>
              <p className="text-sm mt-2">打开文件或文件夹开始编码</p>
            </div>
          </div>
        )}
      </div>
    </div>
  );
}
