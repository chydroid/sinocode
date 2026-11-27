// 快捷键设置面板：设置 → 快捷键 Tab 主体。
//
// 能力（对齐参考图的交互形态）：
// - 按分组展示全部动作，右侧显示当前生效组合键；「未设置」动作可点右侧按键区
//   进入录制态（按下任意组合键即绑定，Esc 取消，Backspace/再点 删除绑定）。
// - 冲突检测：同一组合键被多个动作认领时，相关条目红色高亮。
// - 持久化：写 localStorage（即时生效，useHotkeys 监听 sinocode:hotkeys-changed
//   热切换）+ 后端 set_config("gui_hotkeys")（跨机迁移，随 config.toml）。
// - 「恢复默认」一键清空全部自定义。

import { useState, useEffect, useMemo, useRef } from "react";
import { FiX, FiAlertCircle, FiRefreshCw } from "react-icons/fi";
import { toast } from "./Toast";
import {
  HOTKEY_ACTIONS,
  HOTKEY_GROUPS,
  loadHotkeys,
  effectiveChord,
  findConflicts,
  chordFromEvent,
  displayChord,
  type HotkeyBindings,
} from "../utils/hotkeys";
import { commitHotkeyBindings } from "../hooks/useHotkeys";

const isMac =
  typeof navigator !== "undefined" && /Mac/i.test(navigator.userAgent);

interface HotkeysPanelProps {
  /** 后端持久化（get_config 返回的 gui_hotkeys），用于初始化与回写 */
  initialBindings?: HotkeyBindings;
  /** 持久化到后端 config.toml（失败静默，localStorage 已生效） */
  onPersist?: (bindings: HotkeyBindings) => void;
}

export function HotkeysPanel({ initialBindings, onPersist }: HotkeysPanelProps) {
  const [bindings, setBindings] = useState<HotkeyBindings>(() => {
    const local = loadHotkeys();
    // 后端配置优先于 localStorage（跨机迁移来源），两者合并（后端字段缺省保留本地）
    const merged: HotkeyBindings = { ...local };
    if (initialBindings) {
      for (const [k, v] of Object.entries(initialBindings)) {
        if (v === "") delete merged[k];
        else merged[k] = v;
      }
    }
    return merged;
  });
  const [recording, setRecording] = useState<string | null>(null);
  const [conflictIds, setConflictIds] = useState<Set<string>>(new Set());
  const [query, setQuery] = useState("");
  // 录制态的 window keydown 监听器在 recording 变化时重新挂载，
  // 此时若用函数式 setBindings(prev => ...) 会读到上一次挂载时的闭包值；
  // 用 ref 持有最新 bindings 才能让 Backspace 删除与重新绑定基于最新状态。
  const bindingsRef = useRef(bindings);
  bindingsRef.current = bindings;
  const onPersistRef = useRef(onPersist);
  onPersistRef.current = onPersist;

  const conflicts = useMemo(() => findConflicts(bindings), [bindings]);
  useEffect(() => {
    const ids = new Set<string>();
    for (const idsOfChord of conflicts.values()) idsOfChord.forEach((i) => ids.add(i));
    setConflictIds(ids);
  }, [conflicts]);

  // 录制态：监听 window keydown（capture），Esc 取消，Backspace 删除，其他键生成组合键
  useEffect(() => {
    if (!recording) return;
    const onKey = (e: KeyboardEvent) => {
      e.preventDefault();
      e.stopPropagation();
      const id = recording;
      if (e.key === "Escape") {
        setRecording(null);
        return;
      }
      if (e.key === "Backspace") {
        // 删除该 action 的绑定（录制态本身也是输入，需同步清 localStorage，
        // 否则下次打开设置页时 loadHotkeys 会把旧绑定读回来）
        const next0: HotkeyBindings = { ...bindingsRef.current };
        delete next0[id];
        commitHotkeyBindings(next0);
        onPersistRef.current?.(next0);
        setBindings(next0);
        setRecording(null);
        return;
      }
      const chord = chordFromEvent(e);
      if (!chord) {
        toast("warning", "无效的组合键：至少需要包含 Ctrl/Cmd/Alt 修饰键");
        return;
      }
      const nextRec: HotkeyBindings = { ...bindingsRef.current, [id]: chord };
      commitHotkeyBindings(nextRec);
      onPersistRef.current?.(nextRec);
      setBindings(nextRec);
      setRecording(null);
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [recording]);

  const removeBinding = (id: string) => {
    const next: HotkeyBindings = { ...bindings };
    delete next[id];
    commitHotkeyBindings(next);
    onPersist?.(next);
    setBindings(next);
    toast("success", "已删除该快捷键绑定");
  };

  const resetAll = () => {
    commitHotkeyBindings({});
    onPersist?.({});
    setBindings({});
    toast("success", "已恢复全部默认快捷键");
  };

  const visibleActions = useMemo(() => {
    const all = HOTKEY_ACTIONS;
    if (!query.trim()) return all;
    const q = query.trim().toLowerCase();
    return all.filter((a) => a.label.toLowerCase().includes(q));
  }, [query]);

  const grouped = useMemo(
    () =>
      HOTKEY_GROUPS.map((g) => ({
        group: g,
        items: visibleActions.filter((a) => a.group === g.key),
      })).filter((g) => g.items.length > 0),
    [visibleActions]
  );

  return (
    <div className="space-y-4">
      {/* 搜索 */}
      <input
        type="text"
        value={query}
        onChange={(e) => setQuery(e.target.value)}
        placeholder="搜索快捷键"
        className="input w-full"
      />

      {/* 冲突提示 */}
      {conflicts.size > 0 && (
        <div className="flex items-start gap-2 p-2.5 rounded-lg text-xs bg-error/15 text-error border border-error/30">
          <FiAlertCircle className="w-3.5 h-3.5 flex-shrink-0 mt-0.5" />
          <div>
            发现组合键冲突：
            {[...conflicts.entries()].map(([chord, ids]) => (
              <div key={chord}>
                「{displayChord(chord, isMac)}」被 {ids.length} 个动作同时使用，
                按下时仅最先注册的动作生效
              </div>
            ))}
          </div>
        </div>
      )}

      {/* 分组列表 */}
      {grouped.map(({ group, items }) => (
        <div key={group.key}>
          <div className="flex items-center justify-between px-3 py-1.5 text-xs font-semibold text-text-tertiary uppercase tracking-wide">
            <span>{group.label}</span>
          </div>
          <div className="rounded border border-border bg-surface-secondary overflow-hidden">
            {items.map((action, idx) => {
              const chord = effectiveChord(action, bindings);
              const isCustom = bindings[action.id] !== undefined;
              const isRecording = recording === action.id;
              const hasConflict = conflictIds.has(action.id);
              return (
                <div
                  key={action.id}
                  className={`flex items-center justify-between px-3 py-2.5 text-sm ${
                    idx > 0 ? "border-t border-border" : ""
                  } ${hasConflict ? "bg-error/10" : ""}`}
                >
                  <div className="min-w-0">
                    <div className={`truncate ${hasConflict ? "text-error" : "text-text"}`}>
                      {action.label}
                    </div>
                    {action.note && (
                      <div className="text-xs text-text-tertiary mt-0.5">{action.note}</div>
                    )}
                  </div>
                  <div className="flex items-center gap-2 flex-shrink-0 ml-3">
                    {isRecording ? (
                      <button
                        type="button"
                        className="px-2 py-0.5 rounded text-xs bg-accent/30 text-accent animate-pulse"
                        tabIndex={-1}
                      >
                        按下组合键…
                      </button>
                    ) : (
                      <button
                        type="button"
                        onClick={() => setRecording(action.id)}
                        className={`min-w-[110px] text-right px-2 py-0.5 rounded text-xs border transition-colors ${
                          chord
                            ? "bg-surface-active text-text-secondary border-border hover:border-accent"
                            : "bg-transparent text-text-tertiary border-dashed border-border hover:border-accent"
                        }`}
                        title={chord ? "点击重新录制" : "点击绑定快捷键"}
                      >
                        {chord ? displayChord(chord, isMac) : "未设置"}
                      </button>
                    )}
                    {isCustom && !isRecording && (
                      <button
                        type="button"
                        onClick={() => removeBinding(action.id)}
                        className="p-1 rounded text-text-tertiary hover:text-error transition-colors"
                        title="删除绑定"
                      >
                        <FiX className="w-3 h-3" />
                      </button>
                    )}
                  </div>
                </div>
              );
            })}
          </div>
        </div>
      ))}

      {/* 底部操作 */}
      <div className="flex items-center justify-between pt-1">
        <button
          type="button"
          onClick={resetAll}
          disabled={bindings === undefined || Object.keys(bindings).length === 0}
          className="flex items-center gap-1 px-2.5 py-1.5 text-xs rounded bg-surface-active text-text-secondary hover:bg-surface-hover transition-colors disabled:opacity-40 disabled:cursor-not-allowed"
        >
          <FiRefreshCw className="w-3 h-3" />
          恢复默认
        </button>
        <span className="text-xs text-text-tertiary">
          {Object.keys(bindings).length} 项自定义
        </span>
      </div>
    </div>
  );
}
