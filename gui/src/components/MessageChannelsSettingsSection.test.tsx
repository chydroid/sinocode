import { describe, it, expect, beforeEach, vi } from "vitest";
import { render, screen, fireEvent, waitFor, act } from "@testing-library/react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import QRCode from "qrcode";
import MessageChannelsSettingsSection from "./MessageChannelsSettingsSection";
import type { AppConfig } from "../types";
import { I18nProvider } from "../i18n";
import { mockInvoke } from "../test/setup";

vi.mock("qrcode", () => ({
  default: { toDataURL: vi.fn() },
}));

const QR_URL = "https://liteapp.weixin.qq.com/q/abc?qrcode=test";
const QR_DATA_URL = "data:image/png;base64,AAAA";

describe("ClawBot 扫码绑定", () => {
  beforeEach(() => {
    const toDataUrl = vi.mocked(QRCode.toDataURL);
    toDataUrl.mockReset();
    toDataUrl.mockImplementation(() => Promise.resolve(QR_DATA_URL));
    mockInvoke((cmd) => {
      if (cmd === "message_channel_status") return Promise.resolve({});
      if (cmd === "get_config") return Promise.resolve({ language: "zh-CN" });
      if (cmd === "clawbot_start_login") return Promise.resolve(QR_URL);
      return Promise.resolve(undefined);
    });
  });

  async function openClawBotConfig() {
    render(
      <I18nProvider>
        <MessageChannelsSettingsSection
          config={null}
          onFieldChange={() => {}}
          onSave={() => Promise.resolve()}
        />
      </I18nProvider>
    );
    fireEvent.click(screen.getAllByText("配置")[3]);
    await screen.findByText("微信 ClawBot");
    const configButtons = screen.getAllByText("配置");
    fireEvent.click(configButtons[4]);
    await screen.findByText("扫码绑定");
  }

  it("点击扫码绑定后渲染二维码图片并保留原内容", async () => {
    await openClawBotConfig();
    fireEvent.click(screen.getByText("扫码绑定"));

    await waitFor(() => {
      expect(QRCode.toDataURL).toHaveBeenCalledWith(QR_URL, expect.any(Object));
      expect(screen.getByRole("img", { name: "微信绑定二维码" })).toHaveAttribute("src", QR_DATA_URL);
    });
    expect(screen.getByText(QR_URL)).toBeInTheDocument();
  });

  it("二维码生成失败时显示可复制内容兜底", async () => {
    const consoleError = vi.spyOn(console, "error").mockImplementation(() => {});
    vi.mocked(QRCode.toDataURL).mockRejectedValueOnce(new Error("bad payload"));
    await openClawBotConfig();
    fireEvent.click(screen.getByText("扫码绑定"));

    await waitFor(() => {
      expect(screen.getByText("二维码生成失败，请展开下方内容并复制到微信打开。")).toBeInTheDocument();
    });
    expect(screen.getByText(QR_URL)).toBeInTheDocument();
    consoleError.mockRestore();
  });
});

describe("消息渠道配置步骤", () => {
  beforeEach(() => {
    mockInvoke((cmd) => {
      if (cmd === "message_channel_status") return Promise.resolve({});
      if (cmd === "get_config") return Promise.resolve({ language: "zh-CN" });
      return Promise.resolve(undefined);
    });
  });

  async function openChannel(index: number) {
    render(
      <I18nProvider>
        <MessageChannelsSettingsSection
          config={null}
          onFieldChange={() => {}}
          onSave={() => Promise.resolve()}
        />
      </I18nProvider>
    );
    fireEvent.click(screen.getAllByText("配置")[index]);
  }

  it.each([
    [2, "1. 打开 open.dingtalk.com → 开发者后台 → 创建企业内部应用（或使用已有机器人应用）。"],
    [3, "1. 打开 developer.work.weixin.qq.com → 进入企业微信开发者中心，使用管理员账号登录。"],
    [4, "1. 点本页「扫码绑定」，页面会显示二维码；用微信扫码并在手机上确认授权。"],
  ])("渠道 %i 的步骤默认收起，点击后才展开", async (index, firstStep) => {
    await openChannel(index);
    expect(screen.queryByText(firstStep)).not.toBeInTheDocument();

    fireEvent.click(screen.getByText("平台配置步骤"));
    expect(screen.getByText(firstStep)).toBeInTheDocument();

    fireEvent.click(screen.getByText("平台配置步骤"));
    expect(screen.queryByText(firstStep)).not.toBeInTheDocument();
  });
});

describe("渠道任务进度回发间隔", () => {
  it("在消息渠道页展示并写回 channel_progress_interval", async () => {
    const onFieldChange = vi.fn();
    mockInvoke((cmd) => {
      if (cmd === "message_channel_status") return Promise.resolve({});
      if (cmd === "get_config") return Promise.resolve({ language: "zh-CN" });
      return Promise.resolve(undefined);
    });

    render(
      <I18nProvider>
        <MessageChannelsSettingsSection
          config={{ channel_progress_interval: 7 } as AppConfig}
          onFieldChange={onFieldChange}
          onSave={() => Promise.resolve()}
        />
      </I18nProvider>
    );

    const input = screen.getByLabelText("渠道任务进度回发间隔") as HTMLInputElement;
    expect(input.value).toBe("7");

    fireEvent.change(input, { target: { value: "3" } });
    expect(onFieldChange).toHaveBeenCalledWith("channel_progress_interval", 3);

    fireEvent.change(input, { target: { value: "-2" } });
    expect(onFieldChange).toHaveBeenLastCalledWith("channel_progress_interval", 0);
  });
});

describe("渠道连接状态实时同步", () => {
  it("channel-status-changed 到达后即时更新状态，无需手动刷新", async () => {
    type StatusHandler = (event: { payload: { channel: string; connected: boolean } }) => void;
    let statusHandler: StatusHandler | undefined;
    const listenMock = listen as unknown as ReturnType<typeof vi.fn>;
    listenMock.mockImplementation((event: string, handler: StatusHandler) => {
      if (event === "channel-status-changed") statusHandler = handler;
      return Promise.resolve(() => Promise.resolve());
    });
    mockInvoke((cmd) => {
      if (cmd === "message_channel_status") return Promise.resolve({ dingtalk: false });
      if (cmd === "get_config") return Promise.resolve({ language: "zh-CN" });
      return Promise.resolve(undefined);
    });

    render(
      <I18nProvider>
        <MessageChannelsSettingsSection
          config={null}
          onFieldChange={() => {}}
          onSave={() => Promise.resolve()}
        />
      </I18nProvider>
    );
    fireEvent.click(screen.getAllByText("配置")[2]); // 钉钉
    await screen.findByText(/连接状态/);
    expect(statusHandler).toBeDefined();
    expect(screen.getByText(/连接状态/)).toHaveTextContent("未连接");

    // 后台 Stream 退出后重连成功，后端 emit channel-status-changed
    await act(async () => {
      statusHandler!({ payload: { channel: "dingtalk", connected: true } });
    });
    expect(screen.getByText(/连接状态/)).toHaveTextContent("已连接");

    listenMock.mockReset();
    listenMock.mockResolvedValue(() => Promise.resolve());
  });
});

describe("单渠道断开", () => {
  it("点击「断开连接」只传当前渠道，不再无参全断", async () => {
    const invokeMock = vi.mocked(invoke);
    mockInvoke((cmd) => {
      if (cmd === "message_channel_status") return Promise.resolve({ dingtalk: true });
      if (cmd === "get_config") return Promise.resolve({ language: "zh-CN" });
      return Promise.resolve(undefined);
    });
    invokeMock.mockClear();

    render(
      <I18nProvider>
        <MessageChannelsSettingsSection
          config={null}
          onFieldChange={() => {}}
          onSave={() => Promise.resolve()}
        />
      </I18nProvider>
    );
    fireEvent.click(screen.getAllByText("配置")[2]); // 钉钉
    fireEvent.click(await screen.findByText("断开连接"));

    await waitFor(() => {
      expect(invokeMock).toHaveBeenCalledWith("message_channel_disconnect", {
        channel: "dingtalk",
      });
    });
    // 回归：不得再出现无参全断调用（会连企微 / ClawBot 一起断开）
    const withoutArgs = invokeMock.mock.calls.some(
      ([cmd, args]) => cmd === "message_channel_disconnect" && args === undefined
    );
    expect(withoutArgs).toBe(false);
  });
});
