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

// 分类标签颜色
const CATEGORY_COLORS: Record<string, string> = {
  skill: "bg-purple-900/30 text-purple-400",
  hook: "bg-orange-900/30 text-orange-400",
  command: "bg-cyan-900/30 text-cyan-400",
  subagent: "bg-pink-900/30 text-pink-400",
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

  // 卸载插件
  const handleUninstall = async (name: string) => {
    const success = await uninstallPlugin(name);
    if (success) {
      showFeedback("success", `已卸载 ${name}`);
      if (expandedPlugin === name) setExpandedPlugin(null);
    } else {
      showFeedback("error", "卸载失败");
    }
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
        <span className="text-xs font-semibold text-gray-400 uppercase tracking-wider">
          插件管理
        </span>
        <div className="flex items-center gap-1">
          <button
            onClick={() => setShowInstall(!showInstall)}
            className="flex items-center gap-1 px-2 py-1 text-xs bg-primary-600 hover:bg-primary-700 text-white rounded transition-colors"
          >
            <FiPlus className="w-3 h-3" />
            安装
          </button>
          <button
            onClick={onClose}
            className="p-1 rounded text-gray-400 hover:bg-surface-light hover:text-white transition-colors"
            title="关闭"
          >
            <FiX className="w-4 h-4" />
          </button>
        </div>
      </div>

      {/* 安装面板 */}
      {showInstall && (
        <div className="px-3 py-2 border-b border-border bg-surface-lighter/30">
          <div className="text-xs text-gray-400 mb-1.5">
            输入插件来源（URL 或本地路径）
          </div>
          <div className="flex items-center gap-2">
            <input
              type="text"
              value={installingSource}
              onChange={(e) => setInstallingSource(e.target.value)}
              placeholder="https://... 或 /path/to/plugin"
              className="flex-1 bg-surface-light text-sm text-gray-200 border border-border rounded-lg px-3 py-1.5 outline-none focus:border-primary-500 placeholder-gray-600"
              onKeyDown={(e) => {
                if (e.key === "Enter") handleInstall();
              }}
            />
            <button
              onClick={handleInstall}
              disabled={!installingSource.trim() || isInstalling}
              className="px-3 py-1.5 text-xs bg-primary-600 hover:bg-primary-700 disabled:opacity-50 disabled:cursor-not-allowed text-white rounded-lg transition-colors"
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
                ? "bg-primary-600 text-white"
                : "text-gray-400 hover:bg-surface-light hover:text-gray-200"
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
              ? "bg-green-900/20 text-green-400"
              : "bg-red-900/20 text-red-400"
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
          <div className="flex items-center justify-center py-8 text-gray-500 text-sm">
            加载中...
          </div>
        )}

        {!isLoading && plugins.length === 0 && (
          <div className="flex items-center justify-center py-8 text-gray-500 text-sm">
            <div className="text-center">
              <FiPackage className="w-8 h-8 mx-auto mb-2 text-gray-600" />
              <p>暂无插件</p>
              <p className="text-xs mt-1 text-gray-600">
                点击上方"安装"按钮添加插件
              </p>
            </div>
          </div>
        )}

        {plugins.map((plugin: FrontendPluginInfo) => (
          <div key={plugin.name} className="border-b border-border/50">
            {/* 插件条目 */}
            <div
              className="px-3 py-2 hover:bg-surface-light/50 cursor-pointer transition-colors"
              onClick={() =>
                setExpandedPlugin(
                  expandedPlugin === plugin.name ? null : plugin.name
                )
              }
            >
              <div className="flex items-center gap-2">
                {/* 展开/折叠图标 */}
                {expandedPlugin === plugin.name ? (
                  <FiChevronDown className="w-3 h-3 text-gray-500 flex-shrink-0" />
                ) : (
                  <FiChevronRight className="w-3 h-3 text-gray-500 flex-shrink-0" />
                )}

                {/* 插件信息 */}
                <div className="flex-1 min-w-0">
                  <div className="flex items-center gap-2">
                    <span className="text-sm text-gray-200 truncate">
                      {plugin.name}
                    </span>
                    <span className="text-[10px] text-gray-500">
                      v{plugin.version}
                    </span>
                    <span
                      className={`text-[10px] px-1.5 py-0.5 rounded ${
                        CATEGORY_COLORS[plugin.category] ||
                        "bg-gray-700/30 text-gray-400"
                      }`}
                    >
                      {plugin.category}
                    </span>
                    <span className="text-[10px] px-1.5 py-0.5 rounded bg-gray-700/30 text-gray-400">
                      {SOURCE_LABELS[plugin.source] || plugin.source}
                    </span>
                  </div>
                  <div className="text-xs text-gray-500 mt-0.5 truncate">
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
                    plugin.enabled ? "bg-primary-600" : "bg-gray-600"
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
              <div className="px-3 py-2 bg-surface-lighter/30">
                {/* 插件详情 */}
                <div className="space-y-1.5 text-xs text-gray-400">
                  <div className="flex items-center gap-2">
                    <span className="text-gray-500 w-12">名称:</span>
                    <span className="text-gray-200">{plugin.name}</span>
                  </div>
                  <div className="flex items-center gap-2">
                    <span className="text-gray-500 w-12">版本:</span>
                    <span className="text-gray-200">{plugin.version}</span>
                  </div>
                  <div className="flex items-center gap-2">
                    <span className="text-gray-500 w-12">来源:</span>
                    <span className="text-gray-200">
                      {SOURCE_LABELS[plugin.source] || plugin.source}
                    </span>
                  </div>
                  <div className="flex items-center gap-2">
                    <span className="text-gray-500 w-12">分类:</span>
                    <span className="text-gray-200">{plugin.category}</span>
                  </div>
                  <div className="flex items-start gap-2">
                    <span className="text-gray-500 w-12 flex-shrink-0">
                      描述:
                    </span>
                    <span className="text-gray-300">{plugin.description}</span>
                  </div>
                </div>

                {/* 操作按钮 */}
                <div className="flex items-center gap-2 mt-3">
                  <button
                    onClick={() => handleEditConfig(plugin.name)}
                    className="flex items-center gap-1 text-xs text-gray-400 hover:text-gray-200 transition-colors"
                  >
                    <FiSettings className="w-3 h-3" />
                    配置
                  </button>
                  <button
                    onClick={() => handleUninstall(plugin.name)}
                    className="flex items-center gap-1 text-xs text-red-400 hover:text-red-300 transition-colors"
                  >
                    <FiTrash2 className="w-3 h-3" />
                    卸载
                  </button>
                </div>

                {/* 配置编辑器 */}
                {editingPlugin === plugin.name && (
                  <div className="mt-3 border-t border-border pt-3">
                    <div className="text-xs text-gray-400 mb-1.5">
                      插件配置（JSON）
                    </div>
                    <textarea
                      value={editConfig}
                      onChange={(e) => setEditConfig(e.target.value)}
                      className="w-full h-40 bg-surface-light text-xs text-gray-200 border border-border rounded-lg px-3 py-2 resize-none outline-none focus:border-primary-500 font-mono"
                      spellCheck={false}
                    />
                    <div className="flex items-center gap-2 mt-2">
                      <button
                        onClick={handleSaveConfig}
                        className="flex items-center gap-1 px-2.5 py-1 text-xs bg-primary-600 hover:bg-primary-700 text-white rounded transition-colors"
                      >
                        <FiSave className="w-3 h-3" />
                        保存
                      </button>
                      <button
                        onClick={handleResetConfig}
                        className="flex items-center gap-1 px-2.5 py-1 text-xs text-gray-400 hover:text-gray-200 border border-border rounded transition-colors"
                      >
                        <FiRotateCcw className="w-3 h-3" />
                        重置
                      </button>
                      <button
                        onClick={() => setEditingPlugin(null)}
                        className="flex items-center gap-1 px-2.5 py-1 text-xs text-gray-400 hover:text-gray-200 border border-border rounded transition-colors"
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
    </div>
  );
}
