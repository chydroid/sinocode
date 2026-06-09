import { useState, useEffect } from "react";
import {
  FiX,
  FiPlus,
  FiTrash2,
  FiSettings,
  FiPackage,
  FiCheck,
  FiAlertCircle,
  FiChevronDown,
  FiChevronRight,
  FiSave,
  FiRotateCcw,
} from "react-icons/fi";
import { usePlugins } from "../hooks/usePlugins";
import { ConfirmDialog } from "./ConfirmDialog";
import type { FrontendPluginInfo } from "../hooks/usePlugins";

interface PluginManagerProps {
  onClose: () => void;
}

// 分类标签配置
const CATEGORY_TABS = [
  { key: "all", label: "全部" },
  { key: "skill", label: "Skills" },
  { key: "hook", label: "Hooks" },
  { key: "command", label: "Commands" },
  { key: "subagent", label: "Subagents" },
] as const;

// 分类标签颜色（使用主题变量）
const CATEGORY_COLORS: Record<string, string> = {
  skill: "bg-accent/15 text-accent",
  hook: "bg-warning/15 text-warning",
  command: "bg-info/15 text-info",
  subagent: "bg-error/15 text-error",
};

// 来源标签
const SOURCE_LABELS: Record<string, string> = {
  local: "本地",
  registry: "仓库",
  git: "Git",
};

export default function PluginManager({ onClose }: PluginManagerProps) {
  const {
    plugins,
    isLoading,
    filter,
    installingSource,
    isInstalling,
    editingPlugin,
    editConfig,
    loadPlugins,
    togglePlugin,
    installPlugin,
    uninstallPlugin,
    loadPluginConfig,
    savePluginConfig,
    setFilter,
    setInstallingSource,
    setEditConfig,
    setEditingPlugin,
  } = usePlugins();

  // 展开的插件详情
  const [expandedPlugin, setExpandedPlugin] = useState<string | null>(null);

  // 安装面板显示
  const [showInstall, setShowInstall] = useState(false);

  // 操作反馈
  const [feedback, setFeedback] = useState<{
    type: "success" | "error";
    message: string;
  } | null>(null);

  // 卸载确认对话框
  const [uninstallConfirm, setUninstallConfirm] = useState<{
    open: boolean;
    pluginName: string;
  }>({ open: false, pluginName: "" });

  // 初始化加载
  useEffect(() => {
    loadPlugins();
  }, [loadPlugins]);

  // 反馈自动消失
  useEffect(() => {
    if (feedback) {
      const timer = setTimeout(() => setFeedback(null), 3000);
      return () => clearTimeout(timer);
    }
  }, [feedback]);

  // 显示反馈
  const showFeedback = (type: "success" | "error", message: string) => {
    setFeedback({ type, message });
  };

  // 切换插件
  const handleToggle = async (name: string, enabled: boolean) => {
    const success = await togglePlugin(name, enabled);
    if (success) {
      showFeedback("success", enabled ? `已启用 ${name}` : `已禁用 ${name}`);
    } else {
      showFeedback("error", "操作失败");
    }
  };

  // 安装插件
  const handleInstall = async () => {
    if (!installingSource.trim()) return;
    const success = await installPlugin(installingSource);
    if (success) {
      showFeedback("success", "插件安装成功");
      setShowInstall(false);
    } else {
      showFeedback("error", "插件安装失败");
    }
  };

  // 卸载插件（带确认）
  const handleUninstallRequest = (name: string) => {
    setUninstallConfirm({ open: true, pluginName: name });
  };

  const handleUninstallConfirm = async () => {
    const name = uninstallConfirm.pluginName;
    const success = await uninstallPlugin(name);
    if (success) {
      showFeedback("success", `已卸载 ${name}`);
      if (expandedPlugin === name) setExpandedPlugin(null);
    } else {
      showFeedback("error", "卸载失败");
    }
    setUninstallConfirm({ open: false, pluginName: "" });
  };

  // 打开配置编辑
  const handleEditConfig = async (name: string) => {
    await loadPluginConfig(name);
  };

  // 保存配置
  const handleSaveConfig = async () => {
    if (!editingPlugin) return;
    const success = await savePluginConfig(editingPlugin, editConfig);
    if (success) {
      showFeedback("success", "配置已保存");
    } else {
      showFeedback("error", "配置保存失败，请检查 JSON 格式");
    }
  };

  // 重置配置编辑
  const handleResetConfig = async () => {
    if (!editingPlugin) return;
    await loadPluginConfig(editingPlugin);
  };

  return (
    <div className="flex flex-col h-full">
      {/* 标题栏 */}
      <div className="flex items-center justify-between px-3 py-2 border-b border-border">
        <span className="text-xs font-semibold text-text-secondary uppercase tracking-wider">
          插件管理
        </span>
        <div className="flex items-center gap-1">
          <button
            onClick={() => setShowInstall(!showInstall)}
            className="btn-primary flex items-center gap-1"
          >
            <FiPlus className="w-3 h-3" />
            安装
          </button>
          <button
            onClick={onClose}
            className="p-1 rounded text-text-secondary hover:bg-surface-hover hover:text-text transition-colors"
            title="关闭"
          >
            <FiX className="w-4 h-4" />
          </button>
        </div>
      </div>

      {/* 安装面板 */}
      {showInstall && (
        <div className="px-3 py-2 border-b border-border bg-surface-active/30">
          <div className="text-xs text-text-secondary mb-1.5">
            输入插件来源（URL 或本地路径）
          </div>
          <div className="flex items-center gap-2">
            <input
              type="text"
              value={installingSource}
              onChange={(e) => setInstallingSource(e.target.value)}
              placeholder="https://... 或 /path/to/plugin"
              className="input flex-1 py-1.5"
              onKeyDown={(e) => {
                if (e.key === "Enter") handleInstall();
              }}
            />
            <button
              onClick={handleInstall}
              disabled={!installingSource.trim() || isInstalling}
              className="btn-primary"
            >
              {isInstalling ? "安装中..." : "安装"}
            </button>
          </div>
        </div>
      )}

      {/* 分类标签 */}
      <div className="flex items-center gap-1 px-3 py-1.5 border-b border-border overflow-x-auto">
        {CATEGORY_TABS.map((tab) => (
          <button
            key={tab.key}
            onClick={() => setFilter(tab.key)}
            className={`px-2.5 py-1 text-xs rounded-full transition-colors whitespace-nowrap ${
              filter === tab.key
                ? "bg-accent text-white"
                : "text-text-secondary hover:bg-surface-hover hover:text-text"
            }`}
          >
            {tab.label}
          </button>
        ))}
      </div>

      {/* 反馈消息 */}
      {feedback && (
        <div
          className={`flex items-center gap-2 px-3 py-1.5 text-xs ${
            feedback.type === "success"
              ? "bg-success/15 text-success"
              : "bg-error/15 text-error"
          }`}
        >
          {feedback.type === "success" ? (
            <FiCheck className="w-3 h-3" />
          ) : (
            <FiAlertCircle className="w-3 h-3" />
          )}
          {feedback.message}
        </div>
      )}

      {/* 插件列表 */}
      <div className="flex-1 overflow-auto">
        {isLoading && (
          <div className="flex items-center justify-center py-8 text-text-tertiary text-sm">
            加载中...
          </div>
        )}

        {!isLoading && plugins.length === 0 && (
          <div className="flex items-center justify-center py-8 text-text-tertiary text-sm">
            <div className="text-center">
              <FiPackage className="w-8 h-8 mx-auto mb-2 text-text-tertiary" />
              <p>暂无插件</p>
              <p className="text-xs mt-1 text-text-tertiary">
                点击上方"安装"按钮添加插件
              </p>
            </div>
          </div>
        )}

        {plugins.map((plugin: FrontendPluginInfo) => (
          <div key={plugin.name} className="border-b border-border/50">
            {/* 插件条目 */}
            <div
              className="px-3 py-2 hover:bg-surface-hover/50 cursor-pointer transition-colors"
              onClick={() =>
                setExpandedPlugin(
                  expandedPlugin === plugin.name ? null : plugin.name
                )
              }
            >
              <div className="flex items-center gap-2">
                {/* 展开/折叠图标 */}
                {expandedPlugin === plugin.name ? (
                  <FiChevronDown className="w-3 h-3 text-text-tertiary flex-shrink-0" />
                ) : (
                  <FiChevronRight className="w-3 h-3 text-text-tertiary flex-shrink-0" />
                )}

                {/* 插件信息 */}
                <div className="flex-1 min-w-0">
                  <div className="flex items-center gap-2">
                    <span className="text-sm text-text truncate">
                      {plugin.name}
                    </span>
                    <span className="text-[10px] text-text-tertiary">
                      v{plugin.version}
                    </span>
                    <span
                      className={`text-[10px] px-1.5 py-0.5 rounded ${
                        CATEGORY_COLORS[plugin.category] ||
                        "bg-surface-active text-text-tertiary"
                      }`}
                    >
                      {plugin.category}
                    </span>
                    <span className="text-[10px] px-1.5 py-0.5 rounded bg-surface-active text-text-tertiary">
                      {SOURCE_LABELS[plugin.source] || plugin.source}
                    </span>
                  </div>
                  <div className="text-xs text-text-tertiary mt-0.5 truncate">
                    {plugin.description}
                  </div>
                </div>

                {/* 启用/禁用开关 */}
                <button
                  onClick={(e) => {
                    e.stopPropagation();
                    handleToggle(plugin.name, !plugin.enabled);
                  }}
                  className={`relative w-9 h-5 rounded-full transition-colors flex-shrink-0 ${
                    plugin.enabled ? "bg-accent" : "bg-surface-active"
                  }`}
                >
                  <span
                    className={`absolute top-0.5 w-4 h-4 rounded-full bg-white transition-transform ${
                      plugin.enabled ? "left-[18px]" : "left-0.5"
                    }`}
                  />
                </button>
              </div>
            </div>

            {/* 展开详情 */}
            {expandedPlugin === plugin.name && (
              <div className="px-3 py-2 bg-surface-active/30">
                {/* 插件详情 */}
                <div className="space-y-1.5 text-xs text-text-secondary">
                  <div className="flex items-center gap-2">
                    <span className="text-text-tertiary w-12">名称:</span>
                    <span className="text-text">{plugin.name}</span>
                  </div>
                  <div className="flex items-center gap-2">
                    <span className="text-text-tertiary w-12">版本:</span>
                    <span className="text-text">{plugin.version}</span>
                  </div>
                  <div className="flex items-center gap-2">
                    <span className="text-text-tertiary w-12">来源:</span>
                    <span className="text-text">
                      {SOURCE_LABELS[plugin.source] || plugin.source}
                    </span>
                  </div>
                  <div className="flex items-center gap-2">
                    <span className="text-text-tertiary w-12">分类:</span>
                    <span className="text-text">{plugin.category}</span>
                  </div>
                  <div className="flex items-start gap-2">
                    <span className="text-text-tertiary w-12 flex-shrink-0">
                      描述:
                    </span>
                    <span className="text-text-secondary">{plugin.description}</span>
                  </div>
                </div>

                {/* 操作按钮 */}
                <div className="flex items-center gap-2 mt-3">
                  <button
                    onClick={() => handleEditConfig(plugin.name)}
                    className="flex items-center gap-1 text-xs text-text-secondary hover:text-text transition-colors"
                  >
                    <FiSettings className="w-3 h-3" />
                    配置
                  </button>
                  <button
                    onClick={() => handleUninstallRequest(plugin.name)}
                    className="flex items-center gap-1 text-xs text-error hover:text-error/80 transition-colors"
                  >
                    <FiTrash2 className="w-3 h-3" />
                    卸载
                  </button>
                </div>

                {/* 配置编辑器 */}
                {editingPlugin === plugin.name && (
                  <div className="mt-3 border-t border-border pt-3">
                    <div className="text-xs text-text-secondary mb-1.5">
                      插件配置（JSON）
                    </div>
                    <textarea
                      value={editConfig}
                      onChange={(e) => setEditConfig(e.target.value)}
                      className="input w-full h-40 font-mono"
                      spellCheck={false}
                    />
                    <div className="flex items-center gap-2 mt-2">
                      <button
                        onClick={handleSaveConfig}
                        className="btn-primary flex items-center gap-1"
                      >
                        <FiSave className="w-3 h-3" />
                        保存
                      </button>
                      <button
                        onClick={handleResetConfig}
                        className="btn-secondary flex items-center gap-1"
                      >
                        <FiRotateCcw className="w-3 h-3" />
                        重置
                      </button>
                      <button
                        onClick={() => setEditingPlugin(null)}
                        className="btn-secondary"
                      >
                        取消
                      </button>
                    </div>
                  </div>
                )}
              </div>
            )}
          </div>
        ))}
      </div>

      {/* 卸载确认对话框 */}
      <ConfirmDialog
        open={uninstallConfirm.open}
        title="卸载插件"
        message={`确定要卸载插件「${uninstallConfirm.pluginName}」吗？此操作不可撤销。`}
        confirmLabel="卸载"
        cancelLabel="取消"
        variant="danger"
        onConfirm={handleUninstallConfirm}
        onCancel={() => setUninstallConfirm({ open: false, pluginName: "" })}
      />
    </div>
  );
}
