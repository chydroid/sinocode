import { describe, it, expect } from "vitest";
import { AUTO_MODEL_SELECT } from "../types";
import {
  MAGPIE_PROVIDER_NAME,
  buildSelectModelGroups,
  groupModelsByProvider,
  magpieModelDisplayName,
  splitMagpieSubgroups,
} from "./modelGroups";

describe("groupModelsByProvider", () => {
  it("按 provider 顺序分组并回退到默认 model", () => {
    const groups = groupModelsByProvider([
      { name: "a", available_models: ["m2", "m1"] },
      { name: "b", model: "only" },
      { name: "c", available_models: [] },
    ]);

    expect(groups).toEqual([
      { provider: "a", models: ["m2", "m1"] },
      { provider: "b", models: ["only"] },
    ]);
  });

  it("跨 provider 重名各分组都保留，并过滤自动选择标记", () => {
    const groups = groupModelsByProvider([
      { name: "a", available_models: ["shared", AUTO_MODEL_SELECT, "x"] },
      { name: MAGPIE_PROVIDER_NAME, available_models: ["shared", "anthropic/claude"] },
    ]);

    expect(groups).toEqual([
      { provider: "a", models: ["shared", "x"] },
      { provider: MAGPIE_PROVIDER_NAME, models: ["shared", "anthropic/claude"] },
    ]);
  });
});

describe("buildSelectModelGroups", () => {
  it("普通 provider 保持单层分组", () => {
    expect(
      buildSelectModelGroups([
        { name: "alpha", available_models: ["a1", "a2"] },
      ]),
    ).toEqual([{ key: "alpha", label: "alpha", provider: "alpha", models: ["a1", "a2"] }]);
  });

  it("跨 provider 重名时各分组选项都在，provider 字段用于选项值加前缀", () => {
    expect(
      buildSelectModelGroups([
        { name: "a", available_models: ["shared"] },
        { name: "b", available_models: ["shared"] },
      ]),
    ).toEqual([
      { key: "a", label: "a", provider: "a", models: ["shared"] },
      { key: "b", label: "b", provider: "b", models: ["shared"] },
    ]);
  });

  it("Magpie 的二级分组展开为「magpie › 上游提供商」标签", () => {
    const groups = buildSelectModelGroups([
      { name: MAGPIE_PROVIDER_NAME, available_models: [
        "anthropic/claude-sonnet-5",
        "deepseek/deepseek-v4-pro",
        "anthropic/claude-opus-4",
        "legacy-model",
      ] },
    ]);

    expect(groups).toEqual([
      {
        key: "magpie:anthropic",
        label: "magpie › anthropic",
        provider: MAGPIE_PROVIDER_NAME,
        models: ["anthropic/claude-sonnet-5", "anthropic/claude-opus-4"],
      },
      {
        key: "magpie:deepseek",
        label: "magpie › deepseek",
        provider: MAGPIE_PROVIDER_NAME,
        models: ["deepseek/deepseek-v4-pro"],
      },
      {
        key: "magpie:其他",
        label: "magpie › 其他",
        provider: MAGPIE_PROVIDER_NAME,
        models: ["legacy-model"],
      },
    ]);
  });

  it("Magpie 目录没有 provider/model 形态时不展开二级分组", () => {
    expect(
      buildSelectModelGroups([
        { name: MAGPIE_PROVIDER_NAME, available_models: ["plain-a", "plain-b"] },
      ]),
    ).toEqual([
      { key: "magpie", label: "magpie", provider: MAGPIE_PROVIDER_NAME, models: ["plain-a", "plain-b"] },
    ]);
  });
});

describe("splitMagpieSubgroups", () => {
  it("按上游提供商切分并保持目录顺序", () => {
    const subgroups = splitMagpieSubgroups([
      "anthropic/claude-sonnet-5",
      "deepseek/deepseek-v4-pro",
      "anthropic/claude-opus-4",
    ]);

    expect(subgroups).toEqual([
      {
        label: "anthropic",
        models: ["anthropic/claude-sonnet-5", "anthropic/claude-opus-4"],
      },
      { label: "deepseek", models: ["deepseek/deepseek-v4-pro"] },
    ]);
  });

  it("路由组与无前缀模型分别归入「路由组」「其他」", () => {
    const subgroups = splitMagpieSubgroups([
      "group/coding",
      "anthropic/claude-sonnet-5",
      "legacy-model",
    ]);

    expect(subgroups).toEqual([
      { label: "路由组", models: ["group/coding"] },
      { label: "anthropic", models: ["anthropic/claude-sonnet-5"] },
      { label: "其他", models: ["legacy-model"] },
    ]);
  });

  it("没有任何 provider/model 形态时返回空数组（按扁平列表渲染）", () => {
    expect(splitMagpieSubgroups(["plain-a", "plain-b"])).toEqual([]);
    expect(splitMagpieSubgroups([])).toEqual([]);
  });
});

describe("magpieModelDisplayName", () => {
  it("去掉第一段 provider 前缀，仅保留模型名", () => {
    expect(magpieModelDisplayName("anthropic/claude-sonnet-5")).toBe("claude-sonnet-5");
    expect(magpieModelDisplayName("openrouter/meta-llama/Llama-3")).toBe("meta-llama/Llama-3");
    expect(magpieModelDisplayName("legacy-model")).toBe("legacy-model");
    expect(magpieModelDisplayName("/leading-slash")).toBe("/leading-slash");
  });
});
