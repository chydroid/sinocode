import { describe, expect, it, vi } from "vitest";
import {
  EditorFeatureRegistry,
  type EditorActionFeature,
  type EditorContextSource,
} from "./editorFeatures";
import { createEditorActionFeatures, type EditorActionServices } from "./editorActions";
import { createEditorContextSourceFeatures, type EditorContextSourceServices } from "./editorContextSources";

const context = { path: "src/main.rs", language: "rust" };

function action(id: string, register = vi.fn()): EditorActionFeature {
  return { id, kind: "action", register };
}

function source(id: string, resolve = () => "text"): EditorContextSource {
  return { id, kind: "context-source", resolve };
}

describe("EditorFeatureRegistry", () => {
  it("按 order 过滤并启用贡献点", () => {
    const registry = new EditorFeatureRegistry();
    const late = action("late", vi.fn());
    const early = { ...action("early", vi.fn()), order: 1 };
    const disabled = { ...action("disabled"), when: () => false };
    registry.register(late);
    registry.register(early);
    registry.register(disabled);

    expect(registry.list(context).map((feature) => feature.id)).toEqual(["early", "late"]);
    const sink = { registerAction: vi.fn(), resolveContext: vi.fn(() => "text") };
    expect(registry.activate(context, sink)).toEqual({ actions: 2, contextSources: 0, issues: [] });
    expect(sink.registerAction.mock.calls.map(([feature]) => feature.id)).toEqual(["early", "late"]);
  });

  it("拒绝重复 id，并允许注销后重新注册", () => {
    const registry = new EditorFeatureRegistry();
    const first = action("duplicate");
    const unregister = registry.register(first);
    expect(() => registry.register(action("duplicate"))).toThrow(/duplicate/);
    unregister();
    expect(() => registry.register(action("duplicate"))).not.toThrow();
  });

  it("单个贡献点抛错不会阻断其它贡献点", () => {
    const registry = new EditorFeatureRegistry();
    const good = { ...action("good"), order: 1 };
    const bad = action("bad", vi.fn(() => { throw new Error("boom"); }));
    bad.order = 2;
    registry.register(bad);
    registry.register(good);
    const broken = source("broken", () => { throw new Error("bad source"); });
    broken.order = 3;
    registry.register(broken);

    const sink = {
      registerAction: vi.fn((feature: EditorActionFeature) => feature.register()),
      resolveContext: vi.fn((feature: EditorContextSource) => feature.resolve()),
    };
    const result = registry.activate(context, sink);
    expect(sink.registerAction).toHaveBeenCalledWith(good);
    expect(result.issues.map((issue) => [issue.id, issue.phase])).toEqual([
      ["bad", "register"],
      ["broken", "resolve"],
    ]);
  });
});

describe("editor action features", () => {
  function services(): EditorActionServices & { commands: Map<number | string, () => void>; actions: Map<string, () => void> } {
    const commands = new Map<number | string, () => void>();
    const actions = new Map<string, () => void>();
    return {
      commands,
      actions,
      monaco: {
        KeyCode: { Escape: 1, KeyK: 2, F12: 3, KeyC: 4 },
        KeyMod: { CtrlCmd: 1024, Shift: 512, Alt: 2048 },
      } as unknown as EditorActionServices["monaco"],
      host: {
        addCommand: (key: number, run: () => void) => { commands.set(key, run); },
        addAction: (descriptor: { id: string; run: () => void }) => {
          actions.set(descriptor.id, descriptor.run);
        },
        getSelection: () => null,
        getModel: () => null,
        getPosition: () => null,
        getLayoutInfo: () => ({ contentLeft: 100 }),
        getTopForLineNumber: () => 20,
        revealLineInCenter: vi.fn(),
      } as unknown as EditorActionServices["host"],
      context: () => context,
      projectRoot: () => "D:/repo",
      dismissCompletion: vi.fn(),
      toast: vi.fn(),
      openInlineEdit: vi.fn(),
      openReferences: vi.fn(),
      openFile: vi.fn(),
      invoke: vi.fn(),
      addSelectionToConversation: vi.fn(),
    };
  }

  it("注册全部原生动作并保留快捷键数值", () => {
    const editorServices = services();
    const registry = new EditorFeatureRegistry();
    createEditorActionFeatures(editorServices).forEach((feature) => registry.register(feature));

    const result = registry.activate(context, {
      registerAction: (feature) => feature.register(),
      resolveContext: () => null,
    });
    expect(result.actions).toBe(5);
    expect(result.issues).toEqual([]);
    expect([...editorServices.commands.keys()]).toEqual([1, 1026, 3, 515]);
    expect(editorServices.actions.has("sinocode.addSelectionToConversation")).toBe(true);
  });

  it("Ctrl+K 有选区时打开内联编辑", () => {
    const editorServices = services();
    const selection = {
      startLineNumber: 4,
      isEmpty: () => false,
    };
    editorServices.host = {
      ...editorServices.host,
      getSelection: () => selection,
      getModel: () => ({ getValueInRange: () => "let x = 1;" }),
    } as unknown as EditorActionServices["host"];
    const feature = createEditorActionFeatures(editorServices).find((item) => item.id === "sinocode.inlineEdit")!;
    feature.register();

    editorServices.commands.get(1026)!();
    expect(editorServices.openInlineEdit).toHaveBeenCalledWith(expect.objectContaining({
      originalText: "let x = 1;",
      position: { top: 80, left: 120 },
    }));
  });

  it("Alt+Shift+C 把选区写入对话桥", () => {
    const editorServices = services();
    const selection = {
      startLineNumber: 3,
      endLineNumber: 3,
      isEmpty: () => false,
    };
    editorServices.host = {
      ...editorServices.host,
      getSelection: () => selection,
      getModel: () => ({ getValueInRange: () => "fn main() {}" }),
    } as unknown as EditorActionServices["host"];
    const feature = createEditorActionFeatures(editorServices)
      .find((item) => item.id === "sinocode.addSelectionToConversation")!;
    feature.register();

    editorServices.actions.get("sinocode.addSelectionToConversation")!();
    expect(editorServices.addSelectionToConversation).toHaveBeenCalledWith(
      expect.stringContaining("@selection src/main.rs"),
    );
  });
});

describe("editor context source features", () => {
  function services(): EditorContextSourceServices {
    return {
      host: {
        getSelection: () => null,
        getModel: () => null,
      } as unknown as EditorContextSourceServices["host"],
      context: () => context,
      projectRoot: () => "D:/repo",
      diagnostics: () => [
        { severity: "error", message: "boom", line: 2, column: 1, endLine: 2, endColumn: 2, filePath: "D:/repo/src/main.rs" },
      ],
      openFilePaths: () => ["D:/repo/src/main.rs", "D:/repo/src/lib.rs"],
    };
  }

  it("三个上下文源按需解析出可用内容", () => {
    const contextServices = services();
    const registry = new EditorFeatureRegistry();
    createEditorContextSourceFeatures(contextServices).forEach((feature) => registry.register(feature));

    const resolved: Record<string, string> = {};
    const result = registry.activate(context, {
      registerAction: () => {},
      resolveContext: (feature) => {
        const text = feature.resolve();
        if (text !== null) resolved[feature.id] = text;
        return text;
      },
    });

    expect(result.contextSources).toBe(2);
    expect(resolved.problems).toContain("src/main.rs:2:1: error: boom");
    expect(resolved["open-files"]).toBe("@file:src/main.rs\n@file:src/lib.rs");
    expect(resolved.selection).toBeUndefined();
  });
});
