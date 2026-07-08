import React, { useState, useEffect, useRef, useMemo, useCallback } from 'react';
import { useI18n } from '../i18n';

export interface PaletteCommand {
  id: string;
  label: string;
  shortcut?: string;
  group: string;
  action: () => void;
}

interface CommandPaletteProps {
  open: boolean;
  onClose: () => void;
  commands: PaletteCommand[];
}

export const CommandPalette: React.FC<CommandPaletteProps> = ({ open, onClose, commands }) => {
  const { t } = useI18n();
  const [query, setQuery] = useState('');
  const [selectedIndex, setSelectedIndex] = useState(0);
  const inputRef = useRef<HTMLInputElement>(null);
  const listRef = useRef<HTMLDivElement>(null);

  // 打开时重置状态并聚焦输入框
  useEffect(() => {
    if (open) {
      setQuery('');
      setSelectedIndex(0);
      // 延迟聚焦以确保 DOM 已渲染
      requestAnimationFrame(() => {
        inputRef.current?.focus();
      });
    }
  }, [open]);

  // 过滤命令（简单子串匹配，大小写不敏感）
  const filteredCommands = useMemo(() => {
    if (!query.trim()) return commands;
    const q = query.toLowerCase();
    return commands.filter((cmd) => cmd.label.toLowerCase().includes(q));
  }, [commands, query]);

  // 按 group 分组（保持原始顺序）
  const groupedCommands = useMemo(() => {
    const groups: { group: string; commands: PaletteCommand[] }[] = [];
    const groupMap = new Map<string, number>();
    for (const cmd of filteredCommands) {
      const idx = groupMap.get(cmd.group);
      if (idx === undefined) {
        groupMap.set(cmd.group, groups.length);
        groups.push({ group: cmd.group, commands: [cmd] });
      } else {
        groups[idx].commands.push(cmd);
      }
    }
    return groups;
  }, [filteredCommands]);

  // 扁平化索引列表（用于键盘导航）
  const flatCommands = useMemo(() => groupedCommands.flatMap((g) => g.commands), [groupedCommands]);

  // 选中项变化时滚动到可视区域
  useEffect(() => {
    if (!listRef.current) return;
    const selectedEl = listRef.current.querySelector(`[data-idx="${selectedIndex}"]`);
    if (selectedEl) {
      selectedEl.scrollIntoView({ block: 'nearest' });
    }
  }, [selectedIndex]);

  // 当过滤结果变化时重置选中索引
  useEffect(() => {
    setSelectedIndex(0);
  }, [query]);

  const executeCommand = useCallback(
    (cmd: PaletteCommand) => {
      cmd.action();
      onClose();
    },
    [onClose]
  );

  const handleKeyDown = useCallback(
    (e: React.KeyboardEvent) => {
      if (e.key === 'ArrowDown') {
        e.preventDefault();
        setSelectedIndex((prev) => (prev + 1) % Math.max(flatCommands.length, 1));
      } else if (e.key === 'ArrowUp') {
        e.preventDefault();
        setSelectedIndex((prev) => (prev - 1 + flatCommands.length) % Math.max(flatCommands.length, 1));
      } else if (e.key === 'Enter') {
        e.preventDefault();
        const cmd = flatCommands[selectedIndex];
        if (cmd) executeCommand(cmd);
      } else if (e.key === 'Escape') {
        e.preventDefault();
        onClose();
      }
    },
    [flatCommands, selectedIndex, executeCommand, onClose]
  );

  if (!open) return null;

  return (
    <div
      className="fixed inset-0 z-50 flex items-start justify-center pt-[15vh] bg-black/40"
      onClick={onClose}
    >
      <div
        className="w-[600px] max-w-[90vw] bg-surface border border-border rounded-lg shadow-2xl overflow-hidden"
        onClick={(e) => e.stopPropagation()}
      >
        {/* 搜索输入框 */}
        <input
          ref={inputRef}
          type="text"
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          onKeyDown={handleKeyDown}
          placeholder={t('cmd.palette.placeholder')}
          className="w-full px-4 py-3 text-sm bg-transparent text-text border-b border-border outline-none placeholder:text-text-tertiary"
        />

        {/* 命令列表 */}
        <div ref={listRef} className="max-h-[400px] overflow-y-auto py-1">
          {flatCommands.length === 0 ? (
            <div className="px-4 py-8 text-center text-sm text-text-tertiary">
              {t('cmd.palette.empty')}
            </div>
          ) : (
            groupedCommands.map((group) => (
              <div key={group.group}>
                <div className="px-3 py-1 text-xs font-semibold text-text-tertiary uppercase tracking-wide">
                  {group.group}
                </div>
                {group.commands.map((cmd) => {
                  const flatIdx = flatCommands.indexOf(cmd);
                  const isSelected = flatIdx === selectedIndex;
                  return (
                    <button
                      key={cmd.id}
                      data-idx={flatIdx}
                      onClick={() => executeCommand(cmd)}
                      onMouseEnter={() => setSelectedIndex(flatIdx)}
                      className={`w-full flex items-center justify-between px-4 py-2 text-sm text-left transition-colors ${
                        isSelected
                          ? 'bg-accent text-white'
                          : 'text-text hover:bg-surface-tertiary'
                      }`}
                    >
                      <span>{cmd.label}</span>
                      {cmd.shortcut && (
                        <span
                          className={`text-xs ml-2 px-1.5 py-0.5 rounded ${
                            isSelected ? 'bg-white/20 text-white' : 'bg-surface-tertiary text-text-tertiary'
                          }`}
                        >
                          {cmd.shortcut}
                        </span>
                      )}
                    </button>
                  );
                })}
              </div>
            ))
          )}
        </div>
      </div>
    </div>
  );
};
