// =============================================================================
// SinoCode 设置页 - QQ 官方机器人双向通知区块
// =============================================================================
// 与飞书区块的差异：QQ 官方机器人只能「被动回复」（引用最近一次入站消息），
// 没有 target 字段；出站通知复用最近入站消息的被动窗口。

import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { FiLoader, FiSend, FiMessageCircle, FiInfo } from "react-icons/fi";
import type { AppConfig } from "../types";
import { useI18n } from "../i18n";
import { toast } from "./Toast";

interface Props {
  config: AppConfig | null;
  onFieldChange: (key: string, value: string | boolean | number) => void;
  onSave: () => Promise<void>;
}

export default function QQSettingsSection({ config, onFieldChange, onSave }: Props) {
  const { t } = useI18n();
  const [testing, setTesting] = useState(false);
  const [sending, setSending] = useState(false);
  const [guideOpen, setGuideOpen] = useState(false);
  // 后端在网关循环状态变化时 emit qq-conn-state；消费它以呈现连接死活与失败原因。
  const [conn, setConn] = useState<{ connected: boolean; reason: string } | null>(null);

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let cancelled = false;
    listen<{ connected: boolean; reason: string }>("qq-conn-state", (event) => {
      if (!cancelled) setConn(event.payload);
    })
      .then((fn) => {
        if (cancelled) fn();
        else unlisten = fn;
      })
      .catch(() => undefined);
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, []);

  const enabled = config?.qq_enabled ?? false;
  const appId = config?.qq_app_id ?? "";
  const appSecret = config?.qq_app_secret ?? "";

  const canTest = appId.trim() !== "" && appSecret.trim() !== "";

  const handleTest = async () => {
    if (!canTest) return;
    setTesting(true);
    try {
      const result = await invoke<string>("qq_test_connection", {
        appId: appId.trim(),
        appSecret: appSecret.trim(),
      });
      toast("success", result, 4000);
    } catch (e: any) {
      const msg = e?.toString?.() ?? String(e);
      toast("error", `${t("settings.qq.testing")}: ${msg}`, 5000);
    } finally {
      setTesting(false);
    }
  };

  const handleSend = async () => {
    // 先触发保存（确保最新配置生效）
    await onSave();
    setSending(true);
    try {
      const result = await invoke<string>("qq_send_test_message", {
        probeText: `${t("settings.qq.testing")} - ${new Date().toLocaleString()}`,
      });
      toast("success", result, 6000);
    } catch (e: any) {
      const msg = e?.toString?.() ?? String(e);
      toast("error", msg, 6000);
    } finally {
      setSending(false);
    }
  };

  return (
    <section className="border border-border rounded-lg p-4">
      <div className="flex items-center justify-between mb-3">
        <div className="flex items-center gap-2">
          <FiMessageCircle className="w-4 h-4 text-accent" />
          <h3 className="text-sm font-semibold text-text">
            {t("settings.qq.title")}
          </h3>
          {conn && (
            <span
              className={`text-2xs ${conn.connected ? "text-accent" : "text-text-tertiary"}`}
              title={conn.reason}
            >
              ({conn.connected
                ? t("settings.channels.connected")
                : t("settings.channels.disconnected")})
            </span>
          )}
        </div>
        <button
          type="button"
          onClick={() => setGuideOpen((v) => !v)}
          className="flex items-center gap-1 text-2xs text-text-secondary hover:text-accent transition-colors"
        >
          <FiInfo className="w-3 h-3" />
          {t("settings.qq.guide_title")}
        </button>
      </div>

      {guideOpen && (
        <div className="mb-4 p-3 rounded bg-accent/5 border border-accent/20 text-2xs text-text-secondary leading-relaxed">
          <div className="space-y-0.5">
            <div>{t("settings.qq.guide_1")}</div>
            <div>{t("settings.qq.guide_2")}</div>
            <div>{t("settings.qq.guide_3")}</div>
            <div>{t("settings.qq.guide_4")}</div>
            <div>{t("settings.qq.guide_5")}</div>
          </div>
        </div>
      )}

      <div className="space-y-3">
        {/* 启用开关 */}
        <div className="flex items-center justify-between">
          <div>
            <div className="text-xs text-text font-medium">
              {t("settings.qq.enabled")}
            </div>
            <div className="text-2xs text-text-tertiary">
              {t("settings.qq.enabled_desc")}
            </div>
          </div>
          <label className="relative inline-flex items-center cursor-pointer">
            <input
              type="checkbox"
              checked={enabled}
              onChange={(e) => onFieldChange("qq_enabled", e.target.checked)}
              className="sr-only peer"
            />
            <div className="w-9 h-5 bg-border peer-checked:bg-accent rounded-full transition-colors after:content-[''] after:absolute after:top-0.5 after:left-0.5 after:bg-white after:rounded-full after:h-4 after:w-4 after:transition-all peer-checked:after:translate-x-4"></div>
          </label>
        </div>

        <div className={`space-y-3 ${enabled ? "" : "opacity-40 pointer-events-none"}`}>
          {/* App ID / Secret 两列 */}
          <div className="grid grid-cols-2 gap-3">
            <div>
              <label className="block text-2xs text-text-secondary mb-1">
                {t("settings.qq.app_id")}
              </label>
              <input
                type="text"
                value={appId}
                onChange={(e) => onFieldChange("qq_app_id", e.target.value)}
                placeholder="AppID"
                className="input w-full text-xs"
                autoComplete="off"
              />
            </div>
            <div>
              <label className="block text-2xs text-text-secondary mb-1">
                {t("settings.qq.app_secret")}
              </label>
              <input
                type="password"
                value={appSecret}
                onChange={(e) => onFieldChange("qq_app_secret", e.target.value)}
                placeholder="••••••••"
                className="input w-full text-xs"
                autoComplete="off"
              />
            </div>
          </div>

          {/* 测试按钮 */}
          <div className="flex items-center gap-2 pt-1">
            <button
              type="button"
              disabled={!canTest || testing}
              onClick={handleTest}
              className="flex items-center gap-1.5 px-3 py-1.5 text-xs border border-border hover:border-accent/50 hover:bg-surface-hover disabled:opacity-40 disabled:cursor-not-allowed rounded transition-colors"
            >
              {testing ? (
                <FiLoader className="w-3 h-3 animate-spin" />
              ) : (
                <FiInfo className="w-3 h-3" />
              )}
              {testing ? t("settings.qq.testing") : t("settings.qq.test_conn")}
            </button>
            <button
              type="button"
              disabled={sending}
              onClick={handleSend}
              className="flex items-center gap-1.5 px-3 py-1.5 text-xs bg-accent hover:bg-accent/90 disabled:opacity-40 disabled:cursor-not-allowed rounded text-white transition-colors"
            >
              {sending ? (
                <FiLoader className="w-3 h-3 animate-spin" />
              ) : (
                <FiSend className="w-3 h-3" />
              )}
              {t("settings.qq.test_send")}
            </button>
          </div>
          <div className="text-2xs text-text-tertiary">
            {t("settings.qq.test_send_hint")}
          </div>
        </div>
      </div>
    </section>
  );
}
