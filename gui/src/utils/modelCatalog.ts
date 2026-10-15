/**
 * P1-1 动态模型目录合并工具（纯函数，便于单测）。
 *
 * GUI 通过 Tauri 命令 `refresh_model_catalog` 强制刷新各 provider 的
 * `/models` 端点后，用本函数把刷新结果合并进现有的模型下拉状态。
 */
import { AUTO_MODEL_SELECT } from "../types";

/** refresh_model_catalog 命令返回的单条 provider 目录 */
export interface ModelCatalogEntry {
  /** 提供商名称 */
  name: string;
  /** 提供商类型标识（openai/anthropic/...） */
  provider_type: string;
  /** 刷新后的模型列表（动态 ∪ 静态，后端已过滤内部自动选择标记） */
  available_models: string[];
}

/** 合并后的下拉状态 */
export interface MergedModelCatalog {
  /** 去重后的全部可用模型（按刷新结果顺序，旧分组补尾） */
  availableModels: string[];
  /** provider -> 模型列表 的分组映射 */
  providerModelsMap: Map<string, string[]>;
}

/**
 * 将刷新结果合并进现有模型状态。
 *
 * 规则：
 * - 出现在刷新结果中的 provider 分组以刷新结果整体覆盖（模型下线即消失）；
 * - 未出现在结果中的 provider 保留原分组（刷新结果理应包含全部已注册
 *   provider 的回退列表，此分支仅作容错）；
 * - 刷新结果为空时原样返回（避免异常响应清空下拉）；
 * - 内部自动选择标记 `__sinocode_auto__` 始终过滤；
 * - `availableModels` 完全由最终分组映射求并集去重得到，顺序为
 *   「刷新返回的 provider 顺序 → 保留的旧分组顺序」。
 */
export function mergeRefreshedCatalog(
  prevAvailable: readonly string[],
  prevProviderMap: ReadonlyMap<string, readonly string[]>,
  entries: readonly ModelCatalogEntry[],
): MergedModelCatalog {
  // 空结果容错：返回深拷贝保持不可变更新语义
  if (entries.length === 0) {
    return {
      availableModels: prevAvailable.filter((m) => m !== AUTO_MODEL_SELECT),
      providerModelsMap: new Map(
        Array.from(prevProviderMap, ([name, models]) => [
          name,
          models.filter((m) => m !== AUTO_MODEL_SELECT),
        ]),
      ),
    };
  }

  const providerModelsMap = new Map<string, string[]>();
  const refreshedProviders = new Set<string>();
  const availableModels: string[] = [];
  const pushUnique = (model: string): void => {
    if (model !== AUTO_MODEL_SELECT && !availableModels.includes(model)) {
      availableModels.push(model);
    }
  };

  // 1) 刷新结果覆盖
  for (const entry of entries) {
    const models = (entry.available_models ?? []).filter(
      (m) => m !== AUTO_MODEL_SELECT,
    );
    providerModelsMap.set(entry.name, [...models]);
    refreshedProviders.add(entry.name);
    models.forEach(pushUnique);
  }

  // 2) 保留未出现在刷新结果中的旧分组
  for (const [name, models] of prevProviderMap) {
    if (refreshedProviders.has(name)) continue;
    const kept = models.filter((m) => m !== AUTO_MODEL_SELECT);
    providerModelsMap.set(name, [...kept]);
    kept.forEach(pushUnique);
  }

  return { availableModels, providerModelsMap };
}
