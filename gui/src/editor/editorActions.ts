/**
 * Monaco 编辑器动作贡献点：对话框状态由 Editor 注入，动作本身只处理快捷键按下时的行为。
 * 这里保留原有 Ctrl+K / F12 / Shift+F12 / Alt+Shift+C 键位与交互语义。
 */
import type { editor, IRange, Position, Selection } from "monaco-editor";
import type { Monaco } from "@monaco-editor/react";
import type { ReferenceItem } from "../components/ReferencesWidget";
import type { EditorActionFeature, EditorFeatureContext } from "./editorFeatures";
import { formatSelectionContext } from "../utils/editorAgentContext";

export interface InlineEditSelection {
  mode: "input";
  position: { top: number; left: number };
  loading: false;
  originalText: string;
  modifiedText: "";
  range: IRange;
}

export interface EditorActionHost {
  addCommand: (keybinding: number, run: () => void, context?: string) => unknown;
  addAction: (descriptor: {
    id: string;
    label: string;
    keybindings: number[];
    run: () => void;
  }) => unknown;
  getSelection(): Selection | null;
  getModel(): editor.ITextModel | null;
  getPosition(): Position | null;
  getLayoutInfo(): editor.EditorLayoutInfo;
  getTopForLineNumber(lineNumber: number): number;
  revealLineInCenter(lineNumber: number): void;
}

export interface EditorActionServices {
  monaco: Monaco;
  host: EditorActionHost;
  context: () => EditorFeatureContext;
  projectRoot: () => string;
  dismissCompletion: () => void;
  toast: (type: "warning" | "error" | "info", message: string) => void;
  openInlineEdit: (selection: InlineEditSelection) => void;
  openReferences: (widget: { open: true; position: { top: number; left: number }; references: ReferenceItem[] }) => void;
  openFile: (path: string, revealLine: (line: number) => void) => void;
  invoke: <T>(command: string, args?: Record<string, unknown>) => Promise<T>;
  addSelectionToConversation: (text: string) => void;
}

export function createEditorActionFeatures(services: EditorActionServices): EditorActionFeature[] {
  const { monaco, host } = services;
  return [
    {
      id: "sinocode.dismissCompletion",
      kind: "action",
      order: 10,
      register: () => {
        host.addCommand(monaco.KeyCode.Escape, () => services.dismissCompletion(), "!suggestWidgetVisible");
      },
    },
    {
      id: "sinocode.inlineEdit",
      kind: "action",
      order: 20,
      register: () => {
        host.addCommand(monaco.KeyMod.CtrlCmd | monaco.KeyCode.KeyK, () => {
          const selection = host.getSelection();
          if (!selection || selection.isEmpty()) {
            services.toast("warning", "请先选中要编辑的代码");
            return;
          }
          const model = host.getModel();
          if (!model) return;
          services.openInlineEdit({
            mode: "input",
            position: {
              top: host.getTopForLineNumber(selection.startLineNumber) + 60,
              left: host.getLayoutInfo().contentLeft + 20,
            },
            loading: false,
            originalText: model.getValueInRange(selection),
            modifiedText: "",
            range: selection,
          });
        });
      },
    },
    {
      id: "sinocode.addSelectionToConversation",
      kind: "action",
      order: 30,
      register: () => {
        host.addAction({
          id: "sinocode.addSelectionToConversation",
          label: "将选中代码加入对话",
          keybindings: [monaco.KeyMod.Alt | monaco.KeyMod.Shift | monaco.KeyCode.KeyC],
          run: () => {
            const selection = host.getSelection();
            const model = host.getModel();
            const context = services.context();
            if (!selection || selection.isEmpty() || !model || !context.path) {
              services.toast("warning", "请先选中要引用的代码");
              return;
            }
            const text = formatSelectionContext({
              path: context.path,
              language: context.language,
              text: model.getValueInRange(selection),
              startLine: selection.startLineNumber,
              endLine: selection.endLineNumber,
            }, services.projectRoot());
            if (text) services.addSelectionToConversation(text);
          },
        });
      },
    },
    {
      id: "sinocode.findDefinition",
      kind: "action",
      order: 40,
      register: () => {
        host.addCommand(monaco.KeyCode.F12, async () => {
          const position = host.getPosition();
          const model = host.getModel();
          if (!position || !model) return;
          const word = model.getWordAtPosition(position);
          if (!word?.word) {
            services.toast("warning", "未找到符号");
            return;
          }
          try {
            const result = await services.invoke<{ filePath: string; line: number } | null>(
              "codegraph_find_definition",
              { symbol: word.word },
            );
            if (result) {
              services.openFile(result.filePath, (line) => setTimeout(() => host.revealLineInCenter(line), 200));
            } else {
              services.toast("info", "未找到定义");
            }
          } catch (error) {
            services.toast("error", String(error));
          }
        });
      },
    },
    {
      id: "sinocode.findReferences",
      kind: "action",
      order: 50,
      register: () => {
        host.addCommand(monaco.KeyMod.Shift | monaco.KeyCode.F12, async () => {
          const position = host.getPosition();
          const model = host.getModel();
          if (!position || !model) return;
          const word = model.getWordAtPosition(position);
          if (!word?.word) {
            services.toast("warning", "未找到符号");
            return;
          }
          try {
            const references = await services.invoke<ReferenceItem[]>(
              "codegraph_find_references",
              { symbol: word.word },
            );
            services.openReferences({
              open: true,
              position: {
                top: host.getTopForLineNumber(position.lineNumber) + 40,
                left: host.getLayoutInfo().contentLeft + 40,
              },
              references,
            });
          } catch (error) {
            services.toast("error", String(error));
          }
        });
      },
    },
  ];
}
