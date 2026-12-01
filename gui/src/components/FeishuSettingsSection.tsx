// =============================================================================
// SinoCode 设置页 - 飞书双向通知区块（R-v1.0.309）
// =============================================================================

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

export default function FeishuSettingsSection({ config, onFieldChange, onSave }: Props) {
  const { t } = useI18n();
  const [testing, setTesting] = useState(false);
  const [sending, setSending] = useState(false);
  const [filling, setFilling] = useState(false);
  const [guideOpen, setGuideOpen] = useState(false);
  // 后端在长连接建立/断开时 emit feishu-conn-state；消费它让用户能看到连接死活，
  // 否则 emit 无监听、状态上报形同虚设（对齐报告「状态上报已修复」的声明）。
  const [conn, setConn] = useState<{ connected: boolean; reason: string } | null>(null);

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let cancelled = false;
    listen<{ connected: boolean; reason: string }>("feishu-conn-state", (event) => {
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

  const enabled = config?.feishu_enabled ?? false;
  const appId = config?.feishu_app_id ?? "";
  const appSecret = config?.feishu_app_secret ?? "";
  const targetOpenId = config?.feishu_target_open_id ?? "";
  const timeoutMin = config?.feishu_timeout_minutes ?? 30;

  const canTest = appId.trim() !== "" && appSecret.trim() !== "";

  const handleTest = async () => {
    if (!canTest) return;
    setTesting(true);
    try {
      const result = await invoke<string>("feishu_test_connection", {
        appId: appId.trim(),
        appSecret: appSecret.trim(),
      });
      toast("success", result, 4000);
    } catch (e: any) {
      const msg = e?.toString?.() ?? String(e);
      toast("error", `${t("settings.feishu.testing")}: ${msg}`, 5000);
    } finally {
      setTesting(false);
    }
  };

  const handleFillOpenId = async () => {
    if (!enabled) {
      toast("error", t("settings.feishu.fill_open_id_not_connected"), 6000);
      return;
    }
    if (!appId.trim() || !appSecret.trim()) {
      toast("error", t("settings.feishu.fill_open_id_not_connected"), 6000);
      return;
    }
    setFilling(true);
    try {
      // 从长连接收到过的最新一条消息里取发送者 open_id（app 侧已缓存）
      const openId = await invoke<string | null>("feishu_last_sender_open_id");
      if (!openId) {
        toast("error", t("settings.feishu.fill_open_id_empty"), 9000);
        return;
      }
      onFieldChange("feishu_target_open_id", openId);
      toast("success", `${t("settings.feishu.fill_open_id_done")}${openId}`, 6000);
    } catch (e: any) {
      toast("error", e?.toString?.() ?? String(e), 5000);
    } finally {
      setFilling(false);
    }
  };

  const handleSend = async () => {
    // 先触发保存（确保最新配置生效）
    await onSave();
    setSending(true);
    try {
      const result = await invoke<string>("feishu_send_test_message", {
        probeText: `${t("settings.feishu.testing")} - ${new Date().toLocaleString()}`,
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
            {t("settings.feishu.title")}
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
          {t("settings.feishu.guide_title")}
        </button>
      </div>

      {guideOpen && (
        <div className="mb-4 p-3 rounded bg-accent/5 border border-accent/20 text-2xs text-text-secondary leading-relaxed">
          <div className="space-y-0.5">
            <div>{t("settings.feishu.guide_1")}</div>
            <div>{t("settings.feishu.guide_2")}</div>
            <div>{t("settings.feishu.guide_3")}</div>
            <div>{t("settings.feishu.guide_4")}</div>
            <div>{t("settings.feishu.guide_5")}</div>
            <div>{t("settings.feishu.guide_6")}</div>
            <div>{t("settings.feishu.guide_7")}</div>
            <div>{t("settings.feishu.guide_8")}</div>
          </div>
        </div>
      )}

      <div className="space-y-3">
        {/* 启用开关 */}
        <div className="flex items-center justify-between">
          <div>
            <div className="text-xs text-text font-medium">
              {t("settings.feishu.enabled")}
            </div>
            <div className="text-2xs text-text-tertiary">
              {t("settings.feishu.enabled_desc")}
            </div>
          </div>
          <label className="relative inline-flex items-center cursor-pointer">
            <input
              type="checkbox"
              checked={enabled}
              onChange={(e) => onFieldChange("feishu_enabled", e.target.checked)}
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
                {t("settings.feishu.app_id")}
              </label>
              <input
                type="text"
                value={appId}
                onChange={(e) => onFieldChange("feishu_app_id", e.target.value)}
                placeholder="cli_xxxxx"
                className="input w-full text-xs"
                autoComplete="off"
              />
            </div>
            <div>
              <label className="block text-2xs text-text-secondary mb-1">
                {t("settings.feishu.app_secret")}
              </label>
              <input
                type="password"
                value={appSecret}
                onChange={(e) => onFieldChange("feishu_app_secret", e.target.value)}
                placeholder="••••••••"
                className="input w-full text-xs"
                autoComplete="off"
              />
            </div>
          </div>

          {/* 接收方 */}
          <div>
            <div className="flex items-center justify-between mb-1">
              <label className="block text-2xs text-text-secondary">
                {t("settings.feishu.target")}
              </label>
              <button
                type="button"
                disabled={filling || !enabled || !appId.trim() || !appSecret.trim()}
                onClick={handleFillOpenId}
                className="text-2xs text-accent hover:underline disabled:opacity-40 disabled:cursor-not-allowed"
                title={!enabled || !appId.trim() || !appSecret.trim() ? t("settings.feishu.fill_open_id_not_connected") : ""}
              >
                {filling ? t("settings.feishu.testing") : t("settings.feishu.fill_open_id")}
              </button>
            </div>
            <input
              type="text"
              value={targetOpenId}
              onChange={(e) => onFieldChange("feishu_target_open_id", e.target.value)}
              placeholder="ou_xxxxx 或 oc_xxxxx"
              className="input w-full text-xs"
              autoComplete="off"
            />
            <div className="text-2xs text-text-tertiary mt-0.5">
              {t("settings.feishu.target_hint")}
              {!enabled || !appId.trim() || !appSecret.trim() ? "" : (
                <span className="ml-2 text-accent/70">{t("settings.feishu.fill_open_id_hint")}</span>
              )}
            </div>
          </div>

          {/* 超时分钟 */}
          <div>
            <label className="block text-2xs text-text-secondary mb-1">
              {t("settings.feishu.timeout")}
            </label>
            <input
              type="number"
              min={5}
              max={1440}
              value={timeoutMin}
              onChange={(e) =>
                onFieldChange("feishu_timeout_minutes", Math.max(5, Math.min(1440, Number(e.target.value) || 30)))
              }
              className="input w-full text-xs w-24"
            />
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
              {testing ? t("settings.feishu.testing") : t("settings.feishu.test_conn")}
            </button>
            <button
              type="button"
              disabled={!targetOpenId.trim() || sending}
              onClick={handleSend}
              className="flex items-center gap-1.5 px-3 py-1.5 text-xs bg-accent hover:bg-accent/90 disabled:opacity-40 disabled:cursor-not-allowed rounded text-white transition-colors"
            >
              {sending ? (
                <FiLoader className="w-3 h-3 animate-spin" />
              ) : (
                <FiSend className="w-3 h-3" />
              )}
              {t("settings.feishu.test_send")}
            </button>
          </div>
        </div>
      </div>
    </section>
  );
}
