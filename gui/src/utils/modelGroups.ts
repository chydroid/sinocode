/**
 * 模型下拉列表的分组工具（纯函数，便于单测）。
 *
 * 设置页的自动选择模型链与兜底模型按提供商分为一级分组；聊天输入框的模型
 * 下拉同样按提供商分组。
 */
import { AUTO_MODEL_SELECT } from "../types";

export interface ProviderModelGroup {
  provider: string;
  models: string[];
}

export interface ConfiguredProviderLike {
  name: string;
  model?: string;
  available_models?: string[];
}

/** 原生 select 的单层 optgroup */
export interface SelectModelGroup {
  /** React key：保证同一 select 内唯一 */
  key: string;
  /** optgroup 显示名 */
  label: string;
  /** 该分组的提供商名：下拉选项值写成 `provider/model` 以区分不同提供商的同名模型 */
  provider: string;
  models: string[];
}

/**
 * 按提供商分组，保持配置里的 provider 顺序与模型顺序。
 *
 * - `available_models` 为空时回退到 `model`（与设置页原有行为一致）；
 * - 跨 provider 重名的模型在各分组中都保留——不同提供商提供同名模型很常见，
 *   下拉选项值带 `provider/` 前缀消歧，不能按模型名跨组去重；
 * - 同一分组内去重（重复选项无意义），内部自动选择标记不进入分组。
 */
export function groupModelsByProvider(
  providers: readonly ConfiguredProviderLike[],
): ProviderModelGroup[] {
  const groups: ProviderModelGroup[] = [];

  for (const provider of providers) {
    const available = (provider.available_models ?? []).filter(Boolean);
    const source = available.length > 0
      ? available
      : (provider.model ? [provider.model] : []);
    const seen = new Set<string>();
    const models: string[] = [];
    for (const model of source) {
      if (model === AUTO_MODEL_SELECT || seen.has(model)) continue;
      seen.add(model);
      models.push(model);
    }
    if (models.length > 0) {
      groups.push({ provider: provider.name, models });
    }
  }

  return groups;
}

/**
 * 构造原生 `<select>` 的单层 optgroup 分组（一个提供商一组）。
 */
export function buildSelectModelGroups(
  providers: readonly ConfiguredProviderLike[],
): SelectModelGroup[] {
  return groupModelsByProvider(providers).map((group) => ({
    key: group.provider,
    label: group.provider,
    provider: group.provider,
    models: group.models,
  }));
}
