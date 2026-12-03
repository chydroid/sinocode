/**
 * 借鉴 OpenIDEA `EditorContribution` 的分层思想，用 Monaco 原生 API 表达轻量贡献点。
 * 贡献点只描述动作/上下文源的装配规则，不接管编辑器生命周期。
 */

export interface EditorFeatureContext {
  path: string;
  language: string;
}

export interface EditorFeature {
  id: string;
  order?: number;
  when?: (context: EditorFeatureContext) => boolean;
}

export interface EditorActionFeature extends EditorFeature {
  kind: "action";
  register: () => void;
}

export interface EditorContextSource extends EditorFeature {
  kind: "context-source";
  resolve: () => string | null;
}

export type RegisteredEditorFeature = EditorActionFeature | EditorContextSource;

export interface EditorFeatureIssue {
  id: string;
  phase: "register" | "resolve";
  error: unknown;
}

export interface EditorFeatureResult {
  actions: number;
  contextSources: number;
  issues: EditorFeatureIssue[];
}

export type EditorFeatureSink = {
  registerAction: (feature: EditorActionFeature) => void;
  resolveContext: (feature: EditorContextSource) => string | null;
};

export class EditorFeatureRegistry {
  private readonly features = new Map<string, RegisteredEditorFeature>();

  register(feature: RegisteredEditorFeature): () => void {
    if (this.features.has(feature.id)) {
      throw new Error(`duplicate editor feature: ${feature.id}`);
    }
    this.features.set(feature.id, feature);
    return () => {
      if (this.features.get(feature.id) === feature) {
        this.features.delete(feature.id);
      }
    };
  }

  get(id: string): RegisteredEditorFeature | null {
    return this.features.get(id) ?? null;
  }

  list(context: EditorFeatureContext): RegisteredEditorFeature[] {
    return [...this.features.values()]
      .filter((feature) => !feature.when || feature.when(context))
      .sort((left, right) => (left.order ?? 100) - (right.order ?? 100));
  }

  activate(context: EditorFeatureContext, sink: EditorFeatureSink): EditorFeatureResult {
    const result: EditorFeatureResult = { actions: 0, contextSources: 0, issues: [] };
    for (const feature of this.list(context)) {
      try {
        if (feature.kind === "action") {
          sink.registerAction(feature);
          result.actions += 1;
        } else {
          const text = sink.resolveContext(feature);
          if (text !== null) result.contextSources += 1;
        }
      } catch (error) {
        result.issues.push({ id: feature.id, phase: feature.kind === "action" ? "register" : "resolve", error });
      }
    }
    return result;
  }
}
