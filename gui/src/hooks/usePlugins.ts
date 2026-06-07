import { useState, useCallback } from "react";
import { invoke } from "@tauri-apps/api/core";

// 后端返回的插件信息格式（简化版：name, description, enabled）
interface BackendPluginInfo {
  name: string;
  description: string;
  enabled: boolean;
}

// 前端扩展的插件信息
export interface FrontendPluginInfo extends BackendPluginInfo {
  version: string;
  source: "local" | "registry" | "git";
  category: "skill" | "hook" | "command" | "subagent";
  config: Record<string, unknown> | null;
}

export function usePlugins() {
  const [plugins, setPlugins] = useState<FrontendPluginInfo[]>([]);
  const [isLoading, setIsLoading] = useState(false);
  const [filter, setFilter] = useState<string>("all");
  const [installingSource, setInstallingSource] = useState("");
  const [isInstalling, setIsInstalling] = useState(false);
  const [editingPlugin, setEditingPlugin] = useState<string | null>(null);
  const [editConfig, setEditConfig] = useState<string>("");

  // 加载插件列表
  const loadPlugins = useCallback(async () => {
    setIsLoading(true);
    try {
      const result = await invoke<BackendPluginInfo[]>("list_plugins");
      // 将后端简化格式转换为前端扩展格式
      const extended: FrontendPluginInfo[] = result.map((p) => {
        // 从名称推断分类
        const name = p.name;
        let category: FrontendPluginInfo["category"] = "command";
        if (name.startsWith("/")) {
          category = "command";
        } else if (
          name.toLowerCase().includes("agent") ||
          name.toLowerCase().includes("sub")
        ) {
          category = "subagent";
        } else if (name.toLowerCase().includes("hook")) {
          category = "hook";
        } else if (name.toLowerCase().includes("skill")) {
          category = "skill";
        }

        return {
          ...p,
          version: "1.0.0",
          source: "local" as const,
          category,
          config: null,
        };
      });
      setPlugins(extended);
    } catch (err) {
      console.error("加载插件列表失败:", err);
    } finally {
      setIsLoading(false);
    }
  }, []);

  // 切换插件启用/禁用
  const togglePlugin = useCallback(async (name: string, enabled: boolean) => {
    try {
      // 后端 toggle_plugin 接受 name: String, enabled: bool
      await invoke("toggle_plugin", { name, enabled });
      // 更新本地状态
      setPlugins((prev) =>
        prev.map((p) => (p.name === name ? { ...p, enabled } : p))
      );
      return true;
    } catch (err) {
      console.error("切换插件状态失败:", err);
      return false;
    }
  }, []);

  // 安装插件
  const installPlugin = useCallback(async (source: string) => {
    if (!source.trim()) return false;
    setIsInstalling(true);
    try {
      // 后端 install_plugin 接受 source: String
      await invoke("install_plugin", { source: source.trim() });
      // 重新加载插件列表
      await loadPlugins();
      setInstallingSource("");
      return true;
    } catch (err) {
      console.error("安装插件失败:", err);
      return false;
    } finally {
      setIsInstalling(false);
    }
  }, [loadPlugins]);

  // 卸载插件
  const uninstallPlugin = useCallback(async (name: string) => {
    try {
      // 后端 uninstall_plugin 接受 name: String
      await invoke("uninstall_plugin", { name });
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
      // 后端 get_plugin_config 接受 name: String
      const config = await invoke<Record<string, unknown>>("get_plugin_config", {
        name,
      });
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
        // 后端 update_plugin_config 接受 name: String, config: serde_json::Value
        await invoke("update_plugin_config", { name, config });
        // 更新本地状态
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

  // 按分类筛选
  const filteredPlugins =
    filter === "all"
      ? plugins
      : plugins.filter((p) => p.category === filter);

  return {
    plugins: filteredPlugins,
    allPlugins: plugins,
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
  };
}
