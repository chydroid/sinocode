import { beforeEach, describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { invoke } from "@tauri-apps/api/core";
import MediaModelSettings from "./MediaModelSettings";
import type { AppConfig } from "../types";

vi.mock("./Toast", () => ({ toast: vi.fn() }));

const baseConfig = {
  image_model: {
    provider: "openai",
    base_url: "https://api.example.com/v1",
    model: "gpt-image-1",
    endpoint: "",
    timeout_secs: 0,
  },
} as AppConfig;

describe("MediaModelSettings", () => {
  beforeEach(() => {
    vi.mocked(invoke).mockReset();
  });

  it("渲染生图/视频两类标签文案并把 extra_body 作为 JSON 对象保存", async () => {
    const onSaved = vi.fn();
    vi.mocked(invoke).mockImplementation(async (cmd: string) => {
      if (cmd === "set_config") return undefined;
      if (cmd === "get_config") return baseConfig;
      return undefined;
    });

    render(
      <MediaModelSettings
        config={baseConfig}
        kind="image"
        providers={[{ name: "openai", base_url: "https://api.example.com/v1", available_models: [] }]}
        onSaved={onSaved}
      />
    );

    expect(screen.getByText("生图模型配置")).toBeInTheDocument();
    expect(screen.getByText("生图模型负责为网页、PPT、文档生成配图。文本推理模型会通过 spawn_image 工具调用它，并在生成后查看图片继续完成交付。")).toBeInTheDocument();

    const extraInput = screen.getByPlaceholderText('{"size":"2K","ratio":"16:9","extra_body":{"response_format":"url"}}');
    fireEvent.change(extraInput, { target: { value: '{"quality":"high"}' } });
    fireEvent.click(screen.getByRole("button", { name: "保存" }));

    await waitFor(() => {
      expect(invoke).toHaveBeenCalledWith("set_config", {
        key: "image_model",
        value: JSON.stringify({
          provider: "openai",
          base_url: "https://api.example.com/v1",
          model: "gpt-image-1",
          endpoint: "/images/generations",
          timeout_secs: 0,
          extra_body: { quality: "high" },
        }),
      });
    });
    expect(onSaved).toHaveBeenCalledWith(baseConfig);
  });

  it("视频配置保存时写入 video_model 并使用视频默认端点", async () => {
    vi.mocked(invoke).mockImplementation(async () => undefined);
    render(
      <MediaModelSettings
        config={{
          ...baseConfig,
          video_model: {
            provider: "openai",
            base_url: "https://api.example.com/v1",
            model: "kling-v1",
            endpoint: "",
            timeout_secs: 0,
          },
        }}
        kind="video"
        providers={[{ name: "openai", base_url: "https://api.example.com/v1", available_models: [] }]}
        onSaved={vi.fn()}
      />
    );

    expect(screen.getByText("视频模型配置")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "保存" }));

    await waitFor(() => {
      const call = vi.mocked(invoke).mock.calls.find(([cmd]) => cmd === "set_config");
      const args = call?.[1] as { key?: string; value?: string } | undefined;
      expect(args?.key).toBe("video_model");
      expect(JSON.parse(args?.value ?? "{}").endpoint).toBe("/videos");
    });
  });
});
