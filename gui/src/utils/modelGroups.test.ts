import { describe, it, expect } from "vitest";
import { AUTO_MODEL_SELECT } from "../types";
import {
  buildSelectModelGroups,
  groupModelsByProvider,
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
      { name: "b", available_models: ["shared", "anthropic/claude"] },
    ]);

    expect(groups).toEqual([
      { provider: "a", models: ["shared", "x"] },
      { provider: "b", models: ["shared", "anthropic/claude"] },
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
});
