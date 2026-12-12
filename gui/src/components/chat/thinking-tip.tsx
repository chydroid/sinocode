import { useEffect, useState, useSyncExternalStore } from "react";
import {
  applyThinkingTipsSettings,
  getThinkingTipSnapshot,
  loadThinkingTipsSettings,
  subscribeThinkingTipRotation,
  subscribeThinkingTipsSettings,
  type ThinkingTipsSettings,
} from "../../services/thinkingTips";

/// 「思考中...」右侧的轮换提示：每 4.5 秒换一条，字号/字体可在设置中调整。
///
/// 轮播状态放在模块级 store（见 services/thinkingTips.ts）：
/// 等待区由 Virtuoso 的 Footer 渲染，ChatPanel 重渲染会让 Footer 重挂，
/// 组件内计时器会被重置；订阅外部快照则不受重挂影响。
export function ThinkingTip() {
  const [settings, setSettings] = useState<ThinkingTipsSettings>(() => loadThinkingTipsSettings());
  const tip = useSyncExternalStore(
    subscribeThinkingTipRotation,
    getThinkingTipSnapshot,
    getThinkingTipSnapshot,
  );

  useEffect(() => subscribeThinkingTipsSettings(setSettings), []);
  useEffect(() => {
    applyThinkingTipsSettings(settings);
  }, [settings]);

  if (!settings.enabled || !tip) return null;
  return (
    <span
      className={`thinking-tip ml-[2rem] min-w-0 flex-1 select-none ${
        settings.fontStyle === "normal" ? "not-italic" : "italic"
      }`}
      style={{
        fontSize: `${settings.fontSize}px`,
        ...(settings.fontFamily ? { fontFamily: settings.fontFamily } : {}),
        ...(settings.color ? { color: settings.color } : {}),
      }}
      aria-hidden="true"
      data-testid="thinking-tip"
      title={tip}
    >
      {/* key 随文本变化 → 重新挂载，触发淡入动画 */}
      <span key={tip} className="tip-swap block truncate">
        {tip}
      </span>
    </span>
  );
}
