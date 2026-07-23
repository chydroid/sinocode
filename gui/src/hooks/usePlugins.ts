import { useState, useCallback, useRef, useEffect } from "react";
import { invoke } from "@tauri-apps/api/core";

// 后端返回的插件信息格式
interface BackendPluginInfo {
  name: string;
  description: string;
  enabled: boolean;
  category: string;
  source: string;
  version: string;
}

// 前端扩展的插件信息
export interface FrontendPluginInfo extends BackendPluginInfo {
  category: "skill" | "hook" | "command" | "subagent";
  source: "local" | "registry" | "git";
  config: Record<string, unknown> | null;
}

// 市场技能条目
export interface MarketplaceSkillEntry {
  name: string;
  description: string;
  version: string;
  path: string;
  author: string | null;
  tags: string[];
  triggers: string[];
  entry_type: string;
}

// 市场源
export interface MarketplaceSource {
  name: string;
  source_type: string;
  source: string;
  url: string;
  branch: string;
  added_at: string;
  last_updated: string;
}

// 规范化分类
function normalizeCategory(cat: string): FrontendPluginInfo["category"] {
  if (cat === "skill" || cat === "hook" || cat === "command" || cat === "subagent") {
    return cat;
  }
  // 兜底：从名称推断
  const name = cat.toLowerCase();
  if (name.startsWith("/")) return "command";
  if (name.includes("agent") || name.includes("sub")) return "subagent";
  if (name.includes("hook")) return "hook";
  return "skill";
}

// 规范化来源
function normalizeSource(src: string): FrontendPluginInfo["source"] {
  if (src === "local" || src === "registry" || src === "git") return src;
  return "local";
}

export function usePlugins() {
  const [plugins, setPlugins] = useState<FrontendPluginInfo[]>([]);
  const [isLoading, setIsLoading] = useState(false);
  const [filter, setFilter] = useState<string>("all");
  const [installingSource, setInstallingSource] = useState("");
  const [isInstalling, setIsInstalling] = useState(false);
  const [editingPlugin, setEditingPlugin] = useState<string | null>(null);
  const [editConfig, setEditConfig] = useState<string>("");

  // 组件挂载状态，防止卸载后 setState
  const isMountedRef = useRef(true);
  useEffect(() => {
    isMountedRef.current = true;
    return () => {
      isMountedRef.current = false;
    };
  }, []);

  // 加载插件列表
  const loadPlugins = useCallback(async () => {
    setIsLoading(true);
    try {
      const result = await invoke<BackendPluginInfo[]>("list_plugins");
      if (!isMountedRef.current) return;
      const extended: FrontendPluginInfo[] = result.map((p) => ({
        ...p,
        category: normalizeCategory(p.category || p.name),
        source: normalizeSource(p.source || "local"),
        config: null,
      }));
      setPlugins(extended);
    } catch (err) {
      console.error("加载插件列表失败:", err);
    } finally {
      if (isMountedRef.current) {
        setIsLoading(false);
      }
    }
  }, []);

  // 切换插件启用/禁用
  const togglePlugin = useCallback(async (name: string, enabled: boolean) => {
    try {
      await invoke("toggle_plugin", { name, enabled });
      if (!isMountedRef.current) return true;
      setPlugins((prev) =>
        prev.map((p) => (p.name === name ? { ...p, enabled } : p))
      );
      return true;
    } catch (err) {
      console.error("切换插件状态失败:", err);
      return false;
    }
  }, []);

  // 安装插件（支持本地路径、git URL、市场引用）
  const installPlugin = useCallback(async (source: string, scope: string = "user") => {
    if (!source.trim()) return false;
    setIsInstalling(true);
    try {
      await invoke("install_plugin", { source: source.trim(), scope });
      await loadPlugins();
      if (!isMountedRef.current) return true;
      setInstallingSource("");
      return true;
    } catch (err) {
      console.error("安装插件失败:", err);
      return false;
    } finally {
      if (isMountedRef.current) {
        setIsInstalling(false);
      }
    }
  }, [loadPlugins]);

  // 卸载插件
  const uninstallPlugin = useCallback(async (name: string) => {
    try {
      await invoke("uninstall_plugin", { name });
      if (!isMountedRef.current) return true;
      setPlugins((prev) => prev.filter((p) => p.name !== name));
      return true;
    } catch (err) {
      console.error("卸载插件失败:", err);
      return false;
    }
  }, []);

  // 获取插件配置
  const loadPluginConfig = useCallback(async (name: string) => {
    try {
      const config = await invoke<Record<string, unknown>>("get_plugin_config", {
        name,
      });
      if (!isMountedRef.current) return config;
      setEditConfig(JSON.stringify(config, null, 2));
      setEditingPlugin(name);
      return config;
    } catch (err) {
      console.error("获取插件配置失败:", err);
      return null;
    }
  }, []);

  // 保存插件配置
  const savePluginConfig = useCallback(
    async (name: string, configJson: string) => {
      try {
        const config = JSON.parse(configJson);
        await invoke("update_plugin_config", { name, config });
        if (!isMountedRef.current) return true;
        setPlugins((prev) =>
          prev.map((p) =>
            p.name === name ? { ...p, config } : p
          )
        );
        setEditingPlugin(null);
        return true;
      } catch (err) {
        console.error("保存插件配置失败:", err);
        return false;
      }
    },
    []
  );

  // ── 市场系统方法 ──

  // 列出已配置的市场源
  const listMarketplaces = useCallback(async (): Promise<MarketplaceSource[]> => {
    try {
      return await invoke<MarketplaceSource[]>("marketplace_list");
    } catch (err) {
      console.error("列出市场源失败:", err);
      return [];
    }
  }, []);

  // 添加市场源
  const addMarketplace = useCallback(async (name: string, source: string): Promise<boolean> => {
    try {
      await invoke("marketplace_add", { name, source });
      return true;
    } catch (err) {
      console.error("添加市场源失败:", err);
      return false;
    }
  }, []);

  // 移除市场源
  const removeMarketplace = useCallback(async (name: string): Promise<boolean> => {
    try {
      await invoke("marketplace_remove", { name });
      return true;
    } catch (err) {
      console.error("移除市场源失败:", err);
      return false;
    }
  }, []);

  // 更新市场清单缓存
  const updateMarketplace = useCallback(async (name?: string): Promise<boolean> => {
    try {
      await invoke("marketplace_update", { name: name ?? null });
      return true;
    } catch (err) {
      console.error("更新市场清单失败:", err);
      return false;
    }
  }, []);

  // 搜索市场中的技能
  const searchMarketplace = useCallback(
    async (query: string, marketName?: string): Promise<MarketplaceSkillEntry[]> => {
      try {
        return await invoke<MarketplaceSkillEntry[]>("marketplace_search", {
          query,
          marketName: marketName ?? null,
        });
      } catch (err) {
        console.error("搜索市场技能失败:", err);
        return [];
      }
    },
    []
  );

  // 从市场安装技能
  const installFromMarketplace = useCallback(
    async (marketName: string, skillName: string, scope: string = "user"): Promise<boolean> => {
      setIsInstalling(true);
      try {
        await invoke("install_skill_from_marketplace", { marketName, skillName, scope });
        await loadPlugins();
        return true;
      } catch (err) {
        console.error("从市场安装技能失败:", err);
        return false;
      } finally {
        // R8.3g: 防止组件卸载后 setState
        if (isMountedRef.current) setIsInstalling(false);
      }
    },
    [loadPlugins]
  );

  // 从 Git URL 安装技能
  const installFromGit = useCallback(
    async (gitUrl: string, scope: string = "user"): Promise<boolean> => {
      setIsInstalling(true);
      try {
        await invoke("install_skill_from_git", { gitUrl, scope });
        await loadPlugins();
        return true;
      } catch (err) {
        console.error("从 Git 安装技能失败:", err);
        return false;
      } finally {
        if (isMountedRef.current) setIsInstalling(false);
      }
    },
    [loadPlugins]
  );

  // 按分类筛选
  const filteredPlugins =
    filter === "all"
      ? plugins
      : plugins.filter((p) => p.category === filter);

  return {
    plugins: filteredPlugins,
    allPlugins: plugins,
    isLoading,
    isInstalling,
    filter,
    installingSource,
    editingPlugin,
    editConfig,
    loadPlugins,
    togglePlugin,
    installPlugin,
    uninstallPlugin,
    loadPluginConfig,
    savePluginConfig,
    // 市场系统
    listMarketplaces,
    addMarketplace,
    removeMarketplace,
    updateMarketplace,
    searchMarketplace,
    installFromMarketplace,
    installFromGit,
    // setters
    setFilter,
    setInstallingSource,
    setEditConfig,
    setEditingPlugin,
  };
}
