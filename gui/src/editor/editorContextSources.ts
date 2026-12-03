/**
 * 编辑器 → Agent 的上下文源贡献点。每个 source 对应一个 `@problems` / `@selection` /
 * `@open-files` 候选，由注册表在用户选中候选时解析并写回 chat 输入框。
 */
import type { editor, Selection } from "monaco-editor";
import type { EditorContextSource, EditorFeatureContext } from "./editorFeatures";
import { formatOpenFilesContext, formatProblemsContext, formatSelectionContext } from "../utils/editorAgentContext";
import type { DiagnosticItem } from "../components/ProblemsPanel";

export interface EditorContextSourceHost {
  getSelection(): Selection | null;
  getModel(): editor.ITextModel | null;
}

export interface EditorContextSourceServices {
  host: EditorContextSourceHost;
  context: () => EditorFeatureContext;
  projectRoot: () => string;
  diagnostics: () => DiagnosticItem[];
  openFilePaths: () => string[];
}

export function createEditorContextSourceFeatures(
  services: EditorContextSourceServices,
): EditorContextSource[] {
  return [
    {
      id: "problems",
      kind: "context-source",
      order: 10,
      resolve: () => formatProblemsContext(services.diagnostics(), services.projectRoot()),
    },
    {
      id: "open-files",
      kind: "context-source",
      order: 20,
      resolve: () => formatOpenFilesContext(services.openFilePaths(), services.projectRoot()),
    },
    {
      id: "selection",
      kind: "context-source",
      order: 30,
      resolve: () => {
        const selection = services.host.getSelection();
        const model = services.host.getModel();
        const context = services.context();
        if (!selection || selection.isEmpty() || !model || !context.path) return null;
        return formatSelectionContext({
          path: context.path,
          language: context.language,
          text: model.getValueInRange(selection),
          startLine: selection.startLineNumber,
          endLine: selection.endLineNumber,
        }, services.projectRoot());
      },
    },
  ];
}
