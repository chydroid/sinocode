import { describe, it, expect } from "vitest";
import { AUTO_MODEL_SELECT } from "../types";
import {
  mergeRefreshedCatalog,
  type ModelCatalogEntry,
} from "./modelCatalog";

describe("mergeRefreshedCatalog (P1-1)", () => {
  it("空刷新结果原样保留现有状态并过滤自动选择标记", () => {
    const prev = ["m1", AUTO_MODEL_SELECT];
    const map = new Map<string, string[]>([
      ["a", ["m1", AUTO_MODEL_SELECT]],
    ]);

    const merged = mergeRefreshedCatalog(prev, map, []);

    expect(merged.availableModels).toEqual(["m1"]);
    expect(merged.providerModelsMap.get("a")).toEqual(["m1"]);
  });

  it("刷新结果整体覆盖同名 provider 分组，新增分组追加", () => {
    const prev = ["x", "y", "u"];
    const map = new Map<string, string[]>([
      ["a", ["x", "y"]],
      ["b", ["u"]],
    ]);
    const entries: ModelCatalogEntry[] = [
      { name: "a", provider_type: "openai", available_models: ["y", "z"] },
      { name: "c", provider_type: "anthropic", available_models: ["w"] },
    ];

    const merged = mergeRefreshedCatalog(prev, map, entries);

    // a 被整体覆盖（下线的 x 从 a 组消失），b 保留，c 新增
    expect(merged.providerModelsMap.get("a")).toEqual(["y", "z"]);
    expect(merged.providerModelsMap.get("b")).toEqual(["u"]);
    expect(merged.providerModelsMap.get("c")).toEqual(["w"]);
    // 全集由最终分组求并集：刷新结果在前，保留的旧分组补尾
    expect(merged.availableModels).toEqual(["y", "z", "w", "u"]);
  });

  it("跨 provider 重复模型去重并过滤内部自动选择标记", () => {
    const map = new Map<string, string[]>();
    const entries: ModelCatalogEntry[] = [
      {
        name: "a",
        provider_type: "openai",
        available_models: ["m1", AUTO_MODEL_SELECT, "m2"],
      },
      { name: "b", provider_type: "openai", available_models: ["m2", "m3"] },
    ];

    const merged = mergeRefreshedCatalog([], map, entries);

    expect(merged.availableModels).toEqual(["m1", "m2", "m3"]);
    expect(merged.providerModelsMap.get("a")).toEqual(["m1", "m2"]);
    expect(merged.providerModelsMap.get("b")).toEqual(["m2", "m3"]);
  });

  it("available_models 缺省时按空列表处理", () => {
    const prev = ["keep"];
    const map = new Map<string, string[]>([["old", ["keep"]]]);
    const entries = [
      { name: "empty", provider_type: "ollama" },
    ] as unknown as ModelCatalogEntry[];

    const merged = mergeRefreshedCatalog(prev, map, entries);

    expect(merged.providerModelsMap.get("empty")).toEqual([]);
    // old 不在刷新结果中 → 保留
    expect(merged.providerModelsMap.get("old")).toEqual(["keep"]);
    expect(merged.availableModels).toEqual(["keep"]);
  });
});
