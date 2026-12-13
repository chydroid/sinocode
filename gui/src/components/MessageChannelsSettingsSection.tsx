// =============================================================================
// SinoCode 设置页 - 消息渠道
// =============================================================================
// 飞书用独立 SDK 长连接（沿用原配置面板）；钉钉 / 企业微信 / 微信 ClawBot
// 用群机器人 Webhook，配置最少、无需公网回调。每个渠道独立启用与测试。
// =============================================================================

import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import QRCode from "qrcode";
import { FiInfo } from "react-icons/fi";
import type { AppConfig } from "../types";
import { useI18n, type TranslationKey } from "../i18n";
import { toast } from "./Toast";
import FeishuSettingsSection from "./FeishuSettingsSection";
import QQSettingsSection from "./QQSettingsSection";

interface Props {
  config: AppConfig | null;
  onFieldChange: (key: string, value: string | boolean | number) => void;
  onSave: () => Promise<void>;
}

type ChannelId = "feishu" | "qq" | "dingtalk" | "wecom" | "clawbot";

const WEBHOOK_CHANNELS: Array<{
  id: Exclude<ChannelId, "feishu">;
  nameKey: TranslationKey;
  descKey: TranslationKey;
  enabledKey: keyof AppConfig;
  webhookKey: keyof AppConfig;
}> = [
  {
    id: "dingtalk",
    nameKey: "settings.channels.dingtalk_name",
    descKey: "settings.channels.dingtalk_desc",
    enabledKey: "dingtalk_enabled",
    webhookKey: "dingtalk_webhook",
  },
  {
    id: "wecom",
    nameKey: "settings.channels.wecom_name",
    descKey: "settings.channels.wecom_desc",
    enabledKey: "wecom_enabled",
    webhookKey: "wecom_webhook",
  },
  {
    id: "clawbot",
    nameKey: "settings.channels.clawbot_name",
    descKey: "settings.channels.clawbot_desc",
    enabledKey: "clawbot_enabled",
    webhookKey: "clawbot_webhook",
  },
];

export default function MessageChannelsSettingsSection({ config, onFieldChange, onSave }: Props) {
  const { t } = useI18n();
  const [active, setActive] = useState<ChannelId | null>(null);
  const [testing, setTesting] = useState<string | null>(null);
  const [connected, setConnected] = useState<Record<string, boolean>>({});
  const [qrContent, setQrContent] = useState("");
  const [qrImage, setQrImage] = useState("");
  const [activeGuide, setActiveGuide] = useState<Exclude<ChannelId, "feishu"> | null>(null);

  const refreshStatus = () => {
    invoke<Record<string, boolean>>("message_channel_status")
      .then((s) => setConnected(s))
      .catch(() => undefined);
  };

  // t 用 ref 持有最新值，避免空依赖 [] 闭包在切换语言后使用旧翻译。
  const tRef = useRef(t);
  tRef.current = t;
  useEffect(() => {
    refreshStatus();
    let unlistenLogin: (() => void) | undefined;
    let unlistenStatus: (() => void) | undefined;
    let cancelled = false;

    // 后端在钉钉/企微/ClawBot 断连或重连时 emit channel-status-changed。
    // 不监听则 connected 停留在 mount 快照，后台状态变化后 UI 永久显示错误值。
    listen<{ channel: string; connected: boolean }>("channel-status-changed", (event) => {
      if (cancelled) return;
      const { channel, connected: isConnected } = event.payload;
      setConnected((prev) => ({ ...prev, [channel]: isConnected }));
    })
      .then((fn) => {
        if (cancelled) fn();
        else unlistenStatus = fn;
      })
      .catch(() => undefined);

    listen<string>("clawbot-login-result", (event) => {
      if (cancelled) return;
      const payload = event.payload;
      if (payload.startsWith("ERROR:")) {
        toast("error", payload, 6000);
        return;
      }
      void invoke("set_config", { key: "clawbot_credentials", value: payload }).then(() => {
        if (cancelled) return;
        toast("success", tRef.current("settings.channels.clawbot_name"), 4000);
      });
    }).then((fn) => {
      // 组件在 listen 的 promise resolve 前卸载时，cleanup 拿不到 unlisten；
      // 这里补一次取消，避免监听器永久残留并在卸载后执行 toast/setState。
      if (cancelled) fn();
      else unlistenLogin = fn;
    });
    return () => {
      cancelled = true;
      unlistenLogin?.();
      unlistenStatus?.();
    };
  }, []);

  const connect = async (id: Exclude<ChannelId, "feishu">) => {
    try {
      const result = await invoke<string>("message_channel_connect", { channel: id });
      toast("success", result, 4000);
      refreshStatus();
    } catch (err) {
      toast("error", `${t("settings.channels.connect")}: ${err}`, 6000);
    }
  };

  const startQr = async () => {
    try {
      const content = await invoke<string>("clawbot_start_login");
      setQrContent(content);
      try {
        const dataUrl = await QRCode.toDataURL(content, {
          margin: 2,
          width: 220,
          errorCorrectionLevel: "M",
        });
        setQrImage(dataUrl);
      } catch (err) {
        setQrImage("");
        console.error("[clawbot] 二维码生成失败", err);
      }
    } catch (err) {
      toast("error", `${t("settings.channels.clawbot_qr")}: ${err}`, 6000);
    }
  };

  const testWebhook = async (id: Exclude<ChannelId, "feishu">) => {
    const item = WEBHOOK_CHANNELS.find((c) => c.id === id)!;
    const webhook = String(config?.[item.webhookKey] ?? "");
    if (!webhook.trim()) {
      toast("error", t("settings.channels.webhook_required"), 4000);
      return;
    }
    setTesting(id);
    try {
      const result = await invoke<string>("message_channel_test", {
        channel: id,
        webhook,
        probeText: `SinoCode 渠道测试 - ${new Date().toLocaleString()}`,
      });
      toast("success", `${t("settings.channels.test_ok")}: ${result}`, 5000);
      await onSave();
    } catch (err) {
      toast("error", `${t("settings.channels.test")}: ${err}`, 6000);
    } finally {
      setTesting(null);
    }
  };

  if (active === "feishu") {
    return (
      <div className="space-y-3">
        <button
          type="button"
          onClick={() => setActive(null)}
          className="text-xs text-accent hover:underline"
        >
          ← {t("settings.channels.back")}
        </button>
        <FeishuSettingsSection config={config} onFieldChange={onFieldChange} onSave={onSave} />
      </div>
    );
  }

  if (active === "qq") {
    return (
      <div className="space-y-3">
        <button
          type="button"
          onClick={() => setActive(null)}
          className="text-xs text-accent hover:underline"
        >
          ← {t("settings.channels.back")}
        </button>
        <QQSettingsSection config={config} onFieldChange={onFieldChange} onSave={onSave} />
      </div>
    );
  }

  const webhookChannel = WEBHOOK_CHANNELS.find((c) => c.id === active);

  const channelGuideKeys: Record<Exclude<ChannelId, "feishu">, TranslationKey[]> = {
    qq: [
      "settings.qq.guide_1",
      "settings.qq.guide_2",
      "settings.qq.guide_3",
      "settings.qq.guide_4",
      "settings.qq.guide_5",
    ],
    dingtalk: [
      "settings.channels.dingtalk_guide_1",
      "settings.channels.dingtalk_guide_2",
      "settings.channels.dingtalk_guide_3",
      "settings.channels.dingtalk_guide_4",
      "settings.channels.dingtalk_guide_5",
      "settings.channels.dingtalk_guide_6",
    ],
    wecom: [
      "settings.channels.wecom_guide_1",
      "settings.channels.wecom_guide_2",
      "settings.channels.wecom_guide_3",
      "settings.channels.wecom_guide_4",
      "settings.channels.wecom_guide_5",
      "settings.channels.wecom_guide_6",
    ],
    clawbot: [
      "settings.channels.clawbot_guide_1",
      "settings.channels.clawbot_guide_2",
      "settings.channels.clawbot_guide_3",
      "settings.channels.clawbot_guide_4",
      "settings.channels.clawbot_guide_5",
      "settings.channels.clawbot_guide_6",
    ],
  };

  return (
    <div className="space-y-4">
      <p className="text-sm text-text-secondary">{t("settings.channels.desc")}</p>

      <div className="space-y-3">
        <div className="flex items-center justify-between gap-3 p-3 rounded-lg border border-border bg-surface">
          <div className="flex items-start gap-3">
            <span className="flex h-9 w-9 shrink-0 items-center justify-center rounded-lg bg-accent/15 text-accent font-semibold">
              飞
            </span>
            <div>
              <div className="text-sm font-medium text-text">{t("settings.channels.feishu_name")}</div>
              <div className="text-xs text-text-tertiary">{t("settings.channels.feishu_desc")}</div>
            </div>
          </div>
          <button
            type="button"
            onClick={() => setActive("feishu")}
            className="px-3 py-1.5 text-xs rounded bg-accent/20 text-accent hover:bg-accent/30 transition-colors"
          >
            {t("settings.channels.config")}
          </button>
        </div>

        <div className="flex items-center justify-between gap-3 p-3 rounded-lg border border-border bg-surface">
          <div className="flex items-start gap-3">
            <span className="flex h-9 w-9 shrink-0 items-center justify-center rounded-lg bg-accent/15 text-accent font-semibold">
              Q
            </span>
            <div>
              <div className="text-sm font-medium text-text">{t("settings.channels.qq_name")}</div>
              <div className="text-xs text-text-tertiary">{t("settings.channels.qq_desc")}</div>
            </div>
          </div>
          <button
            type="button"
            onClick={() => setActive("qq")}
            className="px-3 py-1.5 text-xs rounded bg-accent/20 text-accent hover:bg-accent/30 transition-colors"
          >
            {t("settings.channels.config")}
          </button>
        </div>

        {WEBHOOK_CHANNELS.map((item) => (
          <div
            key={item.id}
            className="flex items-center justify-between gap-3 p-3 rounded-lg border border-border bg-surface"
          >
            <div className="flex items-start gap-3">
              <span className="flex h-9 w-9 shrink-0 items-center justify-center rounded-lg bg-accent/15 text-accent font-semibold">
                {item.id === "dingtalk" ? "钉" : item.id === "wecom" ? "企" : "微"}
              </span>
              <div>
                <div className="text-sm font-medium text-text">{t(item.nameKey)}</div>
                <div className="text-xs text-text-tertiary">{t(item.descKey)}</div>
              </div>
            </div>
            <button
              type="button"
              onClick={() => setActive(item.id)}
              className="px-3 py-1.5 text-xs rounded bg-accent/20 text-accent hover:bg-accent/30 transition-colors"
            >
              {t("settings.channels.config")}
            </button>
          </div>
        ))}
      </div>

      <div className="rounded-lg border border-border bg-surface p-3">
        <div className="flex items-center justify-between gap-3">
          <div className="min-w-0">
            <div className="text-sm font-medium text-text">
              {t("settings.channels.progress_interval")}
            </div>
            <div className="mt-1 text-xs text-text-tertiary">
              {t("settings.channels.progress_interval_desc")}
            </div>
          </div>
          <input
            type="number"
            min={0}
            step={1}
            value={Number(config?.channel_progress_interval ?? 5)}
            onChange={(e) => {
              const n = Number(e.target.value);
              if (Number.isNaN(n)) return;
              onFieldChange("channel_progress_interval", Math.max(0, Math.floor(n)));
            }}
            aria-label={t("settings.channels.progress_interval")}
            className="input w-24 shrink-0"
          />
        </div>
      </div>

      {webhookChannel && (
        <div className="space-y-4 p-4 rounded-lg border border-accent/30 bg-accent/5">
          <button
            type="button"
            onClick={() => setActive(null)}
            className="text-xs text-accent hover:underline"
          >
            ← {t("settings.channels.back")}
          </button>
          <div className="flex items-center justify-between gap-2">
            <h4 className="text-sm font-medium text-text">{t(webhookChannel.nameKey)}</h4>
            <button
              type="button"
              onClick={() => setActiveGuide((id) => (id === webhookChannel.id ? null : webhookChannel.id))}
              className="flex items-center gap-1 text-2xs text-text-secondary hover:text-accent transition-colors"
            >
              <FiInfo className="w-3 h-3" />
              {t("settings.channels.guide_title")}
            </button>
          </div>
          {activeGuide === webhookChannel.id && (
            <div className="p-3 rounded bg-accent/5 border border-accent/20 text-2xs text-text-secondary leading-relaxed">
              <div className="space-y-0.5">
                {channelGuideKeys[webhookChannel.id].map((key) => (
                  <div key={key}>{t(key)}</div>
                ))}
              </div>
            </div>
          )}
          <label className="flex items-center gap-2 text-sm text-text">
            <input
              type="checkbox"
              checked={Boolean(config?.[webhookChannel.enabledKey])}
              onChange={(e) => onFieldChange(webhookChannel.enabledKey, e.target.checked)}
            />
            {t("settings.channels.enabled")}
          </label>
          {webhookChannel.id === "dingtalk" && (
            <div className="grid grid-cols-2 gap-2">
              <label className="block space-y-1.5">
                <span className="text-sm text-text">{t("settings.channels.dingtalk_client_id")}</span>
                <input
                  className="input w-full"
                  value={String(config?.dingtalk_client_id ?? "")}
                  onChange={(e) => onFieldChange("dingtalk_client_id", e.target.value)}
                />
              </label>
              <label className="block space-y-1.5">
                <span className="text-sm text-text">{t("settings.channels.dingtalk_client_secret")}</span>
                <input
                  type="password"
                  className="input w-full"
                  value={String(config?.dingtalk_client_secret ?? "")}
                  onChange={(e) => onFieldChange("dingtalk_client_secret", e.target.value)}
                />
              </label>
            </div>
          )}
          {webhookChannel.id === "wecom" && (
            <div className="grid grid-cols-2 gap-2">
              <label className="block space-y-1.5">
                <span className="text-sm text-text">{t("settings.channels.wecom_bot_id")}</span>
                <input
                  className="input w-full"
                  value={String(config?.wecom_bot_id ?? "")}
                  onChange={(e) => onFieldChange("wecom_bot_id", e.target.value)}
                />
              </label>
              <label className="block space-y-1.5">
                <span className="text-sm text-text">{t("settings.channels.wecom_bot_secret")}</span>
                <input
                  type="password"
                  className="input w-full"
                  value={String(config?.wecom_bot_secret ?? "")}
                  onChange={(e) => onFieldChange("wecom_bot_secret", e.target.value)}
                />
              </label>
            </div>
          )}
          {webhookChannel.id === "clawbot" && (
            <div className="space-y-2">
              <button
                type="button"
                onClick={() => void startQr()}
                className="px-3 py-1.5 text-xs rounded bg-accent/20 text-accent hover:bg-accent/30"
              >
                {t("settings.channels.clawbot_qr")}
              </button>
              <p className="text-xs text-text-tertiary">{t("settings.channels.clawbot_qr_hint")}</p>
              {qrContent && (
                <div className="space-y-1">
                  <p className="text-xs text-text-secondary">{t("settings.channels.clawbot_qr_label")}</p>
                  {qrImage ? (
                    <img
                      src={qrImage}
                      alt={t("settings.channels.clawbot_qr_label")}
                      title={t("settings.channels.clawbot_qr_label")}
                      className="h-56 w-56 rounded border border-border bg-white p-2"
                    />
                  ) : (
                    <p className="text-xs text-error">{t("settings.channels.clawbot_qr_failed")}</p>
                  )}
                  <details className="text-xs text-text-tertiary">
                    <summary className="cursor-pointer">{t("settings.channels.clawbot_qr_ready")}</summary>
                    <code className="mt-1 block break-all rounded border border-border bg-surface-active p-2 text-xs text-text">
                      {qrContent}
                    </code>
                  </details>
                </div>
              )}
              <label className="block space-y-1.5">
                <span className="text-sm text-text">{t("settings.channels.credentials")}</span>
                <textarea
                  rows={3}
                  className="input w-full font-mono text-xs"
                  value={String(config?.clawbot_credentials ?? "")}
                  onChange={(e) => onFieldChange("clawbot_credentials", e.target.value)}
                />
              </label>
            </div>
          )}
          <label className="block space-y-1.5">
            <span className="text-sm text-text">{t("settings.channels.webhook")}</span>
            <input
              type="url"
              value={String(config?.[webhookChannel.webhookKey] ?? "")}
              onChange={(e) => onFieldChange(webhookChannel.webhookKey, e.target.value)}
              placeholder="https://..."
              className="input w-full"
            />
            <span className="block text-xs text-text-tertiary">{t("settings.channels.webhook_hint")}</span>
          </label>
          <button
            type="button"
            disabled={testing !== null}
            onClick={() => void testWebhook(webhookChannel.id)}
            className="px-3 py-1.5 text-xs rounded bg-accent text-white hover:bg-accent-hover transition-colors disabled:opacity-50"
          >
            {testing === webhookChannel.id ? t("settings.feishu.testing") : t("settings.channels.test")}
          </button>
          <div className="flex items-center gap-2 border-t border-border pt-3">
            <span className="text-xs text-text-secondary">
              {t("settings.channels.status")}: {connected[webhookChannel.id] ? t("settings.channels.connected") : t("settings.channels.disconnected")}
            </span>
            <button
              type="button"
              onClick={() => void connect(webhookChannel.id)}
              className="px-3 py-1.5 text-xs rounded bg-accent text-white hover:bg-accent-hover"
            >
              {t("settings.channels.connect")}
            </button>
            <button
              type="button"
              onClick={() => {
                // 只断当前面板对应的渠道：无参调用会 disconnect_all，
                // 把其它已连接的渠道一并 abort（2026-12-13 审计修复）。
                void invoke("message_channel_disconnect", {
                  channel: webhookChannel.id,
                }).then(() => refreshStatus());
              }}
              className="px-3 py-1.5 text-xs rounded border border-border text-text-secondary hover:text-text"
            >
              {t("settings.channels.disconnect")}
            </button>
          </div>
        </div>
      )}
    </div>
  );
}
