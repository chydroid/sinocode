# Round 11 剩余工作：前端接线 + 版本升级 + 验证

## 当前状态

### 已完成（前一轮实现，已验证）
- **后端 Tauri 命令**（7 个，全部在 `gui/src-tauri/src/lib.rs` 中实现并注册）：
  - `inline_edit` (L1468) — 接收 `request: InlineEditRequest { file_path, selected_text, instruction, language }` (snake_case)
  - `lint_file` (L1516) — 接收 `path: String`，返回 `Vec<DiagnosticInfo>` (camelCase: severity, message, line, column, endLine, endColumn, code)
  - `codegraph_find_definition` (L1710) — 接收 `symbol: String, working_dir: Option<String>`，返回 `Option<SymbolLocation>` (camelCase: name, filePath, line, column, kind)
  - `codegraph_find_references` (L1783) — 接收 `symbol: String, working_dir: Option<String>`，返回 `Vec<SymbolLocation>`
  - `replace_in_files` (L1836) — 接收 `path, pattern, replacement, use_regex, file_pattern: Option<String>`，返回 `Vec<ReplacePreview>` (camelCase: filePath, line, oldText, newText)
  - `apply_replacements` (L1895) — 接收 `replacements: Vec<ReplacePreview>`
  - `format_file` (L1923) — 接收 `path: String`，返回 `Option<String>`
- **4 个新前端组件**（已创建）：
  - `gui/src/components/InlineEditInput.tsx` — 导出 `InlineEditInput` 和 `InlineEditDiff`
  - `gui/src/components/ProblemsPanel.tsx` — 导出默认 `ProblemsPanel` + `DiagnosticItem` 接口
  - `gui/src/components/ReferencesWidget.tsx` — 导出默认 `ReferencesWidget` + `ReferenceItem` 接口
  - `gui/src/components/SymbolSearch.tsx` — 导出默认 `SymbolSearch`
- **依赖**：`regex` 和 `glob` 已添加到 `gui/src-tauri/Cargo.toml`
- **cargo check --package cncoder-gui** 通过

### 待完成
1. Editor.tsx — 接线 5 个功能（Ctrl+K / F12 / Shift+F12 / 诊断 / 自动格式化）
2. SearchPanel.tsx — 添加替换模式
3. Layout.tsx — 添加问题面板 + 符号搜索 + Ctrl+T/Ctrl+H 快捷键
4. Settings.tsx — 添加 autoFormat 开关
5. 版本号 0.1.25 → 0.1.26（12 个文件）
6. 质量验证 + Git 提交

---

## 变更 1：Editor.tsx 接线（最复杂）

**文件**: `gui/src/components/Editor.tsx`

### 1.1 新增 imports
```typescript
import { InlineEditInput, InlineEditDiff } from "./InlineEditInput";
import ReferencesWidget, { type ReferenceItem } from "./ReferencesWidget";
import type { DiagnosticItem } from "./ProblemsPanel";
```

### 1.2 新增状态
```typescript
// Ctrl+K 内联编辑状态
const [inlineEdit, setInlineEdit] = useState<{
  mode: "idle" | "input" | "diff";
  position: { top: number; left: number };
  loading: boolean;
  originalText: string;
  modifiedText: string;
  range: editor.ICursorStateComputerCfg | null;  // 选区范围
}>({ mode: "idle", position: { top: 0, left: 0 }, loading: false, originalText: "", modifiedText: "", range: null });

// Shift+F12 引用列表状态
const [refsWidget, setRefsWidget] = useState<{
  open: boolean;
  position: { top: number; left: number };
  references: ReferenceItem[];
}>({ open: false, position: { top: 0, left: 0 }, references: [] });

// 诊断列表（保存后更新，同时通过事件发送给 Layout 的 ProblemsPanel）
const [diagnostics, setDiagnostics] = useState<DiagnosticItem[]>([]);
```

### 1.3 在 handleEditorMount 中注册快捷键

**Ctrl+K**:
```typescript
editor.addCommand(monacoInstance.KeyMod.CtrlCmd | monacoInstance.KeyCode.KeyK, () => {
  const selection = editor.getSelection();
  if (!selection || selection.isEmpty()) {
    toast("warning", "请先选中要编辑的代码");
    return;
  }
  const model = editor.getModel();
  if (!model) return;
  const selectedText = model.getValueInRange(selection);
  // 计算浮动框位置：选区起始行下方
  const top = editor.getTopForLineNumber(selection.startLineNumber) + editor.getLayoutInfo().height * 0.3;
  const left = editor.getLayoutInfo().left + 20;
  setInlineEdit({ mode: "input", position: { top, left }, loading: false, originalText: selectedText, modifiedText: "", range: selection });
});
```

**F12 (跳转定义)**:
```typescript
editor.addCommand(monacoInstance.KeyCode.F12, async () => {
  const position = editor.getPosition();
  const model = editor.getModel();
  if (!position || !model) return;
  const word = model.getWordAtPosition(position);
  if (!word?.word) { toast("warning", "未找到符号"); return; }
  try {
    const result = await invoke<{ name: string; filePath: string; line: number; column: number; kind: string } | null>(
      "codegraph_find_definition", { symbol: word.word }
    );
    if (result) {
      window.dispatchEvent(new CustomEvent("open-file", { detail: result.filePath }));
      // 延迟跳转行号（等文件加载后）
      setTimeout(() => {
        const ed = editorRef.current;
        if (ed) ed.revealLineInCenter(result.line);
      }, 200);
    } else {
      toast("info", "未找到定义");
    }
  } catch (e) {
    toast("error", String(e));
  }
});
```

**Shift+F12 (查找引用)**:
```typescript
editor.addCommand(monacoInstance.KeyMod.Shift | monacoInstance.KeyCode.F12, async () => {
  const position = editor.getPosition();
  const model = editor.getModel();
  if (!position || !model) return;
  const word = model.getWordAtPosition(position);
  if (!word?.word) { toast("warning", "未找到符号"); return; }
  try {
    const refs = await invoke<ReferenceItem[]>("codegraph_find_references", { symbol: word.word });
    const top = editor.getTopForLineNumber(position.lineNumber) + 40;
    const left = editor.getLayoutInfo().left + 40;
    setRefsWidget({ open: true, position: { top, left }, references: refs });
  } catch (e) {
    toast("error", String(e));
  }
});
```

### 1.4 Ctrl+K 提交处理
```typescript
const handleInlineEditSubmit = async (instruction: string) => {
  const currentTab = tabsRef.current.find((t) => t.path === activeTabRef.current);
  if (!currentTab || !inlineEdit.range) return;
  setInlineEdit(prev => ({ ...prev, loading: true }));
  try {
    const result = await invoke<string>("inline_edit", {
      request: {
        file_path: currentTab.path,
        selected_text: inlineEdit.originalText,
        instruction,
        language: currentTab.language,
      }
    });
    setInlineEdit(prev => ({ ...prev, mode: "diff", loading: false, modifiedText: result }));
  } catch (e) {
    toast("error", `内联编辑失败: ${e}`);
    setInlineEdit(prev => ({ ...prev, loading: false }));
  }
};

const handleInlineEditAccept = () => {
  const ed = editorRef.current;
  if (ed && inlineEdit.range) {
    ed.executeEdits("inline-edit", [{
      range: inlineEdit.range,
      text: inlineEdit.modifiedText,
      forceMoveMarkers: true,
    }]);
  }
  setInlineEdit({ mode: "idle", position: { top: 0, left: 0 }, loading: false, originalText: "", modifiedText: "", range: null });
};

const handleInlineEditReject = () => {
  setInlineEdit({ mode: "idle", position: { top: 0, left: 0 }, loading: false, originalText: "", modifiedText: "", range: null });
};
```

### 1.5 handleSave 增强（诊断 + 自动格式化）
```typescript
const handleSave = useCallback(async () => {
  if (!activeTabRef.current) return;
  const currentTab = tabsRef.current.find((t) => t.path === activeTabRef.current);
  if (!currentTab) return;
  try {
    // 1. 保存到磁盘
    await invoke("write_file", { path: currentTab.path, content: currentTab.content });

    // 2. 自动格式化（如果启用）
    const autoFormat = localStorage.getItem("cncoder:autoFormat") === "true";
    if (autoFormat) {
      try {
        const formatted = await invoke<string | null>("format_file", { path: currentTab.path });
        if (formatted && formatted !== currentTab.content) {
          setTabs(prev => prev.map(t => t.path === currentTab.path ? { ...t, content: formatted, originalContent: formatted } : t));
          await invoke("write_file", { path: currentTab.path, content: formatted });
          toast("success", "已保存并格式化");
        } else {
          toast("success", "文件已保存");
        }
      } catch (fmtErr) {
        toast("warning", `格式化失败: ${fmtErr}（文件已保存）`);
      }
    } else {
      setTabs(prev => prev.map(t => t.path === activeTabRef.current ? { ...t, originalContent: t.content } : t));
      toast("success", "文件已保存");
    }

    // 3. 运行诊断
    try {
      const diags = await invoke<DiagnosticItem[]>("lint_file", { path: currentTab.path });
      const diagsWithPath = diags.map(d => ({ ...d, filePath: currentTab.path }));
      setDiagnostics(diagsWithPath);
      // 设置 Monaco 标记
      const model = editorRef.current?.getModel();
      const monaco = monacoRef.current;
      if (model && monaco) {
        monaco.editor.setModelMarkers(model, "cncoder", diags.map(d => ({
          severity: d.severity === "error" ? monaco.MarkerSeverity.Error : d.severity === "warning" ? monaco.MarkerSeverity.Warning : monaco.MarkerSeverity.Info,
          message: d.message + (d.code ? ` [${d.code}]` : ""),
          startLineNumber: d.line,
          startColumn: d.column,
          endLineNumber: d.endLine,
          endColumn: d.endColumn,
        })));
      }
      // 通过事件发送给 Layout 的 ProblemsPanel
      window.dispatchEvent(new CustomEvent("diagnostics-updated", { detail: diagsWithPath }));
    } catch {
      // 诊断失败静默处理
    }
  } catch (err) {
    toast("error", `保存文件失败: ${err}`);
  }
}, []);
```

### 1.6 JSX 渲染新增组件
在编辑器区域 `</div>` 之后、`<ConfirmDialog>` 之前添加：
```tsx
{/* Ctrl+K 内联编辑输入框 */}
{inlineEdit.mode === "input" && (
  <InlineEditInput
    position={inlineEdit.position}
    onSubmit={handleInlineEditSubmit}
    onCancel={handleInlineEditReject}
    loading={inlineEdit.loading}
  />
)}
{/* Ctrl+K 内联编辑 Diff 预览 */}
{inlineEdit.mode === "diff" && (
  <InlineEditDiff
    position={inlineEdit.position}
    originalText={inlineEdit.originalText}
    modifiedText={inlineEdit.modifiedText}
    onAccept={handleInlineEditAccept}
    onReject={handleInlineEditReject}
  />
)}
{/* Shift+F12 引用列表 */}
{refsWidget.open && (
  <ReferencesWidget
    position={refsWidget.position}
    references={refsWidget.references}
    onJumpTo={(filePath, line) => {
      window.dispatchEvent(new CustomEvent("open-file", { detail: filePath }));
      setTimeout(() => editorRef.current?.revealLineInCenter(line), 200);
    }}
    onClose={() => setRefsWidget(prev => ({ ...prev, open: false }))}
  />
)}
```

### 1.7 handleEditorMount 依赖数组
更新 `useCallback` 依赖数组，添加 `handleInlineEditSubmit`、`handleInlineEditAccept`、`handleInlineEditReject`。或者将这些 handler 定义在 `handleEditorMount` 内部以避免依赖问题。

---

## 变更 2：SearchPanel.tsx 替换模式

**文件**: `gui/src/components/SearchPanel.tsx`

### 2.1 新增 props 和状态
```typescript
interface SearchPanelProps {
  isOpen: boolean;
  initialMode?: "files" | "content" | "replace";  // 新增
  onClose: () => void;
  onOpenFile: (path: string) => void;
  projectRoot: string;
}

// 模式扩展
const [mode, setMode] = useState<"files" | "content" | "replace">("files");
const [replaceText, setReplaceText] = useState("");
const [useRegex, setUseRegex] = useState(false);
const [filePattern, setFilePattern] = useState("");
const [replacePreviews, setReplacePreviews] = useState<Array<{ filePath: string; line: number; oldText: string; newText: string }>>([]);
const [isReplacing, setIsReplacing] = useState(false);
```

### 2.2 initialMode 同步
```typescript
useEffect(() => {
  if (isOpen) {
    setQuery("");
    setResults([]);
    setSelectedIndex(0);
    if (initialMode) setMode(initialMode);
    setTimeout(() => inputRef.current?.focus(), 50);
  }
}, [isOpen, initialMode]);
```

### 2.3 替换预览函数
```typescript
const handlePreviewReplace = async () => {
  if (!query.trim() || !projectRoot) return;
  setIsReplacing(true);
  try {
    const previews = await invoke<Array<{ filePath: string; line: number; oldText: string; newText: string }>>(
      "replace_in_files",
      { path: projectRoot, pattern: query, replacement: replaceText, useRegex, filePattern: filePattern || null }
    );
    setReplacePreviews(previews);
  } catch (e) {
    toast("error", `替换预览失败: ${e}`);
  }
  setIsReplacing(false);
};

const handleApplyReplace = async () => {
  if (replacePreviews.length === 0) return;
  setIsReplacing(true);
  try {
    const count = await invoke<number>("apply_replacements", { replacements: replacePreviews });
    toast("success", `已替换 ${count} 个文件`);
    setReplacePreviews([]);
    setQuery("");
  } catch (e) {
    toast("error", `替换失败: ${e}`);
  }
  setIsReplacing(false);
};
```

### 2.4 UI 变更
- 添加 "替换" 模式按钮（第三个 tab）
- 替换模式下显示：搜索框 + 替换输入框 + 选项（正则复选框 + 文件过滤输入框）+ 预览/全部替换按钮
- 预览结果列表：文件名:行号 + 红色原文 + 绿色新文本
- 底部显示 "X 个匹配"

---

## 变更 3：Layout.tsx 集成

**文件**: `gui/src/components/Layout.tsx`

### 3.1 新增 imports
```typescript
import ProblemsPanel, { type DiagnosticItem } from "./ProblemsPanel";
import SymbolSearch from "./SymbolSearch";
```

### 3.2 新增状态
```typescript
const [bottomPanel, setBottomPanel] = useState<"terminal" | "problems" | null>(null);
const [showSymbolSearch, setShowSymbolSearch] = useState(false);
const [diagnostics, setDiagnostics] = useState<DiagnosticItem[]>([]);
const [searchInitialMode, setSearchInitialMode] = useState<"files" | "content" | "replace">("files");
```

### 3.3 监听 diagnostics-updated 事件
```typescript
useEffect(() => {
  const handler = (e: Event) => {
    const diags = (e as CustomEvent).detail as DiagnosticItem[];
    setDiagnostics(diags);
  };
  window.addEventListener("diagnostics-updated", handler);
  return () => window.removeEventListener("diagnostics-updated", handler);
}, []);
```

### 3.4 快捷键注册
在 `handleKeyDown` 中添加：
```typescript
// Ctrl+T - 符号搜索
if (e.ctrlKey && e.key === "t" && !e.shiftKey) {
  e.preventDefault();
  setShowSymbolSearch(true);
}
// Ctrl+H - 替换模式
if (e.ctrlKey && e.key === "h" && !e.shiftKey) {
  e.preventDefault();
  setSearchInitialMode("replace");
  setShowSearchPanel(true);
}
```

### 3.5 底部面板渲染
将现有终端面板逻辑扩展为可切换 terminal/problems：
```tsx
{(bottomPanel === "terminal" || bottomPanel === "problems") && !dashboardVisible && !diffViewerVisible && (
  <>
    <div className="h-1.5 cursor-row-resize ..." onMouseDown={(e) => handleMouseDown("terminal", e)} />
    <div style={{ height: terminalHeight }} className="flex-shrink-0 overflow-hidden flex flex-col">
      {/* 标签切换 */}
      <div className="flex items-center border-b border-border bg-surface-secondary">
        <button onClick={() => setBottomPanel("terminal")} className={...}>终端</button>
        <button onClick={() => setBottomPanel("problems")} className={...}>
          问题 {diagnostics.length > 0 && <span className="badge">{diagnostics.length}</span>}
        </button>
      </div>
      <div className="flex-1 overflow-hidden">
        {bottomPanel === "terminal" ? <Terminal onClose={() => setBottomPanel(null)} /> : <ProblemsPanel diagnostics={diagnostics} onJumpTo={handleJumpTo} onClose={() => setBottomPanel(null)} />}
      </div>
    </div>
  </>
)}
```
注意：`handleJumpTo` = `(filePath, line, column) => { handleOpenFile(filePath); }`（Editor 监听 open-file 事件）

### 3.6 修改终端切换逻辑
`handleToggleTerminal` 改为：
```typescript
const handleToggleTerminal = useCallback(() => {
  setBottomPanel(prev => prev === "terminal" ? null : "terminal");
}, []);
```

### 3.7 渲染 SymbolSearch
```tsx
<SymbolSearch
  isOpen={showSymbolSearch}
  onClose={() => setShowSymbolSearch(false)}
  onOpenFile={(path, line) => {
    handleOpenFile(path);
    // Editor 组件监听 open-file 事件后会打开文件，行号跳转需要额外事件
    setTimeout(() => window.dispatchEvent(new CustomEvent("goto-line", { detail: { path, line } })), 200);
  }}
  workingDir={config?.project_root || ""}
/>
```

### 3.8 SearchPanel props 更新
```tsx
<SearchPanel
  isOpen={showSearchPanel}
  initialMode={searchInitialMode}
  onClose={() => setShowSearchPanel(false)}
  onOpenFile={handleOpenFile}
  projectRoot={config?.project_root || ""}
/>
```
打开搜索面板时重置 initialMode：
```typescript
// Ctrl+P / Ctrl+Shift+F 打开时设为 files/content
if (e.ctrlKey && e.key === "p" && !e.shiftKey) {
  setSearchInitialMode("files");
  setShowSearchPanel(true);
}
if (e.ctrlKey && e.shiftKey && (e.key === "F" || e.key === "f")) {
  setSearchInitialMode("content");
  setShowSearchPanel(true);
}
```

### 3.9 命令面板新增
```typescript
{ id: "symbol-search", label: "转到符号...", shortcut: "Ctrl+T", group: "文件", action: () => setShowSymbolSearch(true) },
{ id: "replace-in-files", label: "在文件中替换...", shortcut: "Ctrl+H", group: "文件", action: () => { setSearchInitialMode("replace"); setShowSearchPanel(true); } },
{ id: "toggle-problems", label: "切换问题面板", group: "视图", action: () => setBottomPanel(prev => prev === "problems" ? null : "problems") },
```

---

## 变更 4：Settings.tsx autoFormat 开关

**文件**: `gui/src/components/Settings.tsx`

在 "appearance"（外观）标签页中添加 "保存时自动格式化" 开关：
```tsx
<ToggleSwitch
  checked={localStorage.getItem("cncoder:autoFormat") === "true"}
  onChange={(checked) => {
    localStorage.setItem("cncoder:autoFormat", String(checked));
    // 触发组件重渲染
    setConfig(prev => prev ? { ...prev } : prev);
  }}
  label="保存时自动格式化"
  description="Ctrl+S 保存文件时自动运行对应 formatter（rustfmt/prettier/black/gofmt）"
/>
```

需要在 appearance tab 的渲染区域找到合适位置插入。

---

## 变更 5：版本号升级 0.1.25 → 0.1.26

需修改的 12 个文件：
1. `Cargo.toml`（根，注释行 `# 版本: 0.1.25`）
2. `crates/cncoder-core/Cargo.toml`
3. `crates/cncoder-models/Cargo.toml`
4. `crates/cncoder-tools/Cargo.toml`
5. `crates/cncoder-sandbox/Cargo.toml`
6. `crates/cncoder-plugins/Cargo.toml`
7. `crates/cncoder-codegraph/Cargo.toml`
8. `crates/cncoder-cli/Cargo.toml`
9. `crates/cncoder-server/Cargo.toml`
10. `gui/src-tauri/Cargo.toml`
11. `gui/src-tauri/tauri.conf.json`
12. `gui/package.json`

注：`Cargo.lock` 会在 `cargo check` 时自动更新。

---

## 质量验证清单

- [ ] `cargo check --workspace` 通过
- [ ] `cargo clippy --package cncoder-gui -- -D warnings` 0 warnings
- [ ] `cargo clippy --package cncoder-tools -- -D warnings` 0 warnings
- [ ] `cargo test --package cncoder-tools --lib` 通过
- [ ] `npx tsc --noEmit` 0 errors（在 gui/ 目录下）
- [ ] `npx vitest run` 全部通过（在 gui/ 目录下）
- [ ] `npm run tauri build` 生成 MSI + NSIS
- [ ] 版本号 12 个文件统一为 0.1.26

## Git 提交

提交信息：`feat(editor): add inline AI edit (Ctrl+K), diagnostics, go-to-definition, find&replace, symbol search, auto-format (v0.1.26)`

---

## 假设与决策

1. **诊断通信使用 CustomEvent**：Editor dispatch `diagnostics-updated` 事件，Layout 监听并传给 ProblemsPanel，符合项目现有 pattern（open-file 事件）
2. **跳转行号使用 `goto-line` 事件**：SymbolSearch / ReferencesWidget 跳转时先 dispatch `open-file` 打开文件，再延迟 dispatch `goto-line` 让 Editor 跳转行号。Editor 需新增 `goto-line` 事件监听器
3. **bottomPanel 状态替换 terminalOpen**：原有 `terminalOpen` 布尔值扩展为 `bottomPanel: "terminal" | "problems" | null`，StatusBar 的 `terminalOpen` prop 改为 `bottomPanel === "terminal"`
4. **autoFormat 持久化用 localStorage**：不走后端 config，因为这是纯前端编辑器行为，与后端无关
5. **Editor.tsx 的 handler 定义在组件作用域**：为避免 `addCommand` 闭包捕获过期状态，使用 ref 持有最新 handler 引用
