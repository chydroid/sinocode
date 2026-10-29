/**
 * 模型下拉列表的分组工具（纯函数，便于单测）。
 *
 * 设置页的自动选择模型链与兜底模型按提供商分为一级分组；聊天输入框的模型
 * 下拉在 Magpie 分组内再按 Magpie 的上游提供商做二级分组。
 */
import { AUTO_MODEL_SELECT } from "../types";

/** Magpie 网关 provider 名称（与后端 `MAGPIE_PROVIDER_NAME` 一致） */
export const MAGPIE_PROVIDER_NAME = "magpie";

/** Magpie 目录里路由组的前缀（`group/<id>`，不是上游提供商） */
const MAGPIE_ROUTING_GROUP_PREFIX = "group";
/** 不符合 `provider/model` 形态的模型归入该二级分组 */
const MAGPIE_UNGROUPED_LABEL = "其他";
/** 路由组的展示名（避免直接显示英文前缀 group） */
const MAGPIE_ROUTING_GROUP_LABEL = "路由组";

export interface ModelSubgroup {
  /** 二级分组标题（Magpie 上游提供商名或「路由组」） */
  label: string;
  /** 分组内的模型 ID（完整名，用于请求与持久化） */
  models: string[];
}

export interface ProviderModelGroup {
  provider: string;
  models: string[];
  /** 仅 Magpie 有：按上游提供商再分组；无 `provider/model` 形态时为 undefined */
  subgroups?: ModelSubgroup[];
}

export interface ConfiguredProviderLike {
  name: string;
  model?: string;
  available_models?: string[];
}

/** 原生 select 的单层 optgroup（二级分组展开为「provider › 上游提供商」标签） */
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
 * 构造原生 `<select>` 的分组：HTML 的 `<optgroup>` 不能嵌套，因此把 Magpie
 * 的二级分组展开为多个单层分组，标签写成「magpie › anthropic」保留层级关系。
 */
export function buildSelectModelGroups(
  providers: readonly ConfiguredProviderLike[],
): SelectModelGroup[] {
  return groupModelsByProvider(providers).flatMap((group) => {
    if (group.provider !== MAGPIE_PROVIDER_NAME) {
      return [{ key: group.provider, label: group.provider, provider: group.provider, models: group.models }];
    }
    const subgroups = splitMagpieSubgroups(group.models);
    if (subgroups.length === 0) {
      return [{ key: group.provider, label: group.provider, provider: group.provider, models: group.models }];
    }
    return subgroups.map((subgroup) => ({
      key: `${group.provider}:${subgroup.label}`,
      label: `${group.provider} › ${subgroup.label}`,
      provider: group.provider,
      models: subgroup.models,
    }));
  });
}

/**
 * 把 Magpie 的 `provider/model` 目录按上游提供商切成二级分组。
 *
 * - 顺序跟随目录原始顺序（首次出现即分组顺序）；
 * - `group/<id>` 归入「路由组」而非上游提供商；
 * - 缺少 `/` 的模型归入「其他」；
 * - 目录里没有任何 `provider/model` 形态时返回空数组，调用方按扁平列表渲染。
 */
export function splitMagpieSubgroups(models: readonly string[]): ModelSubgroup[] {
  const order: string[] = [];
  const byLabel = new Map<string, string[]>();
  let hasProviderPrefix = false;

  for (const model of models) {
    const slash = model.indexOf("/");
    let label = MAGPIE_UNGROUPED_LABEL;
    if (slash > 0) {
      const prefix = model.slice(0, slash);
      label = prefix === MAGPIE_ROUTING_GROUP_PREFIX
        ? MAGPIE_ROUTING_GROUP_LABEL
        : prefix;
      hasProviderPrefix = true;
    }
    let bucket = byLabel.get(label);
    if (!bucket) {
      bucket = [];
      byLabel.set(label, bucket);
      order.push(label);
    }
    bucket.push(model);
  }

  if (!hasProviderPrefix) return [];
  return order.map((label) => ({ label, models: byLabel.get(label)! }));
}

/**
 * Magpie 模型在二级分组下的展示短名：去掉 `provider/` 或 `group/` 前缀。
 * 分组标题已经表达了归属，行内只留模型名。
 */
export function magpieModelDisplayName(model: string): string {
  const slash = model.indexOf("/");
  if (slash <= 0 || slash === model.length - 1) return model;
  return model.slice(slash + 1);
}
