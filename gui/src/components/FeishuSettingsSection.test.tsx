import { describe, it, expect, beforeEach } from "vitest";
import { render, screen, fireEvent } from "@testing-library/react";
import FeishuSettingsSection from "./FeishuSettingsSection";
import { I18nProvider } from "../i18n";
import { mockInvoke } from "../test/setup";

describe("飞书配置步骤", () => {
  beforeEach(() => {
    mockInvoke((cmd) => {
      if (cmd === "get_config") return Promise.resolve({ language: "zh-CN" });
      return Promise.resolve(undefined);
    });
  });

  it("默认收起，点击配置步骤后才展开", () => {
    const firstStep =
      "1. 打开 open.feishu.cn/app → 顶部「企业自建应用」→ 点「创建企业自建应用」";
    render(
      <I18nProvider>
        <FeishuSettingsSection
          config={null}
          onFieldChange={() => {}}
          onSave={() => Promise.resolve()}
        />
      </I18nProvider>
    );
    expect(screen.queryByText(firstStep)).not.toBeInTheDocument();

    fireEvent.click(screen.getByText("飞书开放平台配置步骤"));
    expect(screen.getByText(firstStep)).toBeInTheDocument();

    fireEvent.click(screen.getByText("飞书开放平台配置步骤"));
    expect(screen.queryByText(firstStep)).not.toBeInTheDocument();
  });
});
