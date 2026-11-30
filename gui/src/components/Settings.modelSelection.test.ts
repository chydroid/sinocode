import { describe, it, expect } from "vitest";
import { readFileSync } from "node:fs";
import { join } from "node:path";

const source = readFileSync(join(__dirname, "Settings.tsx"), "utf-8");

describe("设置页模型配置保存", () => {
  it("default_model 与 default_provider 走原子命令，不再并行 set_config", () => {
    const start = source.indexOf("const saveModelConfig");
    expect(start).toBeGreaterThan(-1);
    const body = source.slice(start, start + 4000);
    expect(body).toContain('invoke("select_model_provider"');
    expect(body).not.toContain('["default_provider", providerKey]');
    expect(body).not.toContain('["default_model", modelDraft.default_model]');
  });
});
