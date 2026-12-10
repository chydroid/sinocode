import { describe, it, expect } from "vitest";
import { readFileSync } from "node:fs";
import { join } from "node:path";

/**
 * 提供商管理统一约束（两套列表 / 两套添加入口的去重）
 *
 * # 为什么用静态源码断言而不是渲染测试
 *
 * Settings.tsx 有 4900+ 行，渲染它需要 mock 大量 Tauri invoke 与配置状态，
 * 成本高且脆弱（同 Settings.providerDialog.test.ts 的理由）。
 * 本约束的本质是「某个重复入口不得再出现在源码里」，静态断言精准。
 *
 * # 背景
 *
 * 模型设置页曾有两套提供商列表：「已配置提供商」与「自定义 OpenAI 提供商」
 * （后者是前者按非内置名称过滤出的子集，同一份数据显示两遍），
 * 以及两套添加入口（完整对话框 save_provider 与内联表单 add_custom_provider）。
 * 现统一为：单一「已配置提供商」列表 + 单一「添加提供商」对话框，
 * 对话框类型下拉提供「自定义 OpenAI 兼容」与「自定义 Anthropic 兼容」。
 */
const SETTINGS_PATH = join(__dirname, "Settings.tsx");
const source = readFileSync(SETTINGS_PATH, "utf-8");

describe("提供商管理：单一列表 + 单一添加入口", () => {
  it("不得再出现独立的「自定义 OpenAI 提供商」面板与内联表单", () => {
    expect(source).not.toContain("自定义 OpenAI 提供商");
    expect(source).not.toContain("showCustomForm");
    expect(source).not.toContain("handleAddCustomProvider");
    expect(source).not.toContain("newCustomName");
  });

  it("前端不得调用已移除的 add_custom_provider 命令", () => {
    expect(source).not.toContain("add_custom_provider");
  });

  it("添加入口统一为 openAddProviderDialog 对话框", () => {
    expect(source).toMatch(/onClick=\{openAddProviderDialog\}/);
  });
});

describe("提供商对话框：自定义 Anthropic 兼容入口", () => {
  it("类型下拉提供 custom_anthropic 选项", () => {
    expect(source).toContain('<option value="custom_anthropic">自定义 Anthropic 兼容</option>');
  });

  it("编辑非内置 anthropic/custom_anthropic 条目时归入「自定义 Anthropic 兼容」", () => {
    expect(source).toMatch(/provider\.provider_type === "anthropic"/);
    expect(source).toMatch(/provider\.provider_type === "custom_anthropic"/);
  });

  it("已配置列表的自定义条目带协议格式徽章", () => {
    expect(source).toContain("Anthropic 兼容");
    expect(source).toContain("OpenAI 兼容");
    expect(source).toMatch(/BUILTIN_PROVIDER_NAMES\.has\(p\.name\)/);
  });

  it("custom_anthropic 列入 needsKey：编辑留空密钥跳过连接测试（与内置 anthropic 同口径）", () => {
    // Anthropic 协议必须带 x-api-key；原密钥前端拿不到，若漏列则编辑保存会被
    // 空钥探活 401 挡住（v1.0.489 同类事故的新类型回归防线）。
    expect(source).toMatch(/const needsKey = \[[^\]]*"custom_anthropic"[^\]]*\]\.includes\(provider_type\)/);
  });
});
