import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import {
  FiPackage,
  FiDownload,
  FiTrash2,
  FiPower,
  FiRefreshCw,
  FiZap,
  FiExternalLink,
  FiFolder,
  FiGithub,
  FiCheckCircle,
  FiXCircle,
  FiDatabase,
} from "react-icons/fi";
import { toast } from "./Toast";
import { ConfirmDialog } from "./ConfirmDialog";
import SkillMarketplaceSection from "./SkillMarketplaceSection";

// =============================================================================
// 类型（与 gui/src-tauri/src/plugin_catalog.rs 的 DTO 对齐）
// =============================================================================

interface CatalogParamField {
  id: string;
  label: string;
  required: boolean;
  secret: boolean;
  default: string;
  placeholder: string;
  help: string;
}

interface CatalogInstalledInfo {
  scope: string;
  params: Record<string, string>;
  secrets_set: Record<string, boolean>;
  enabled: boolean;
}

interface CatalogItem {
  id: string;
  name: string;
  description: string;
  version: string;
  homepage: string;
  params: CatalogParamField[];
  installed: CatalogInstalledInfo | null;
}

// =============================================================================
// 单张官方插件卡片
// =============================================================================

interface PluginCardProps {
  item: CatalogItem;
  onChanged: () => Promise<void>;
}

function PluginCard({ item, onChanged }: PluginCardProps) {
  const initialValues = useCallback((): Record<string, string> => {
    const vals: Record<string, string> = {};
    for (const p of item.params) {
      vals[p.id] = item.installed?.params?.[p.id] ?? p.default ?? "";
    }
    return vals;
  }, [item]);

  const [values, setValues] = useState<Record<string, string>>(initialValues);
  const [busy, setBusy] = useState(false);
  const [testing, setTesting] = useState(false);
  const [testResult, setTestResult] = useState<"ok" | "fail" | null>(null);
  const [confirmUninstall, setConfirmUninstall] = useState(false);

  // 列表刷新（安装/卸载/改参）后用后端回填值重置表单
  useEffect(() => {
    setValues(initialValues());
    setTestResult(null);
  }, [initialValues]);

  const info = item.installed;
  const installed = info !== null;

  const setValue = (id: string, v: string) =>
    setValues((prev) => ({ ...prev, [id]: v }));

  const handleTest = async () => {
    const urlField = item.params.find((p) => !p.secret);
    const keyField = item.params.find((p) => p.secret);
    const url = (urlField ? values[urlField.id] : "").trim();
    if (!url) {
      toast("error", "请先填写服务地址", 3000);
      return;
    }
    setTesting(true);
    setTestResult(null);
    try {
      await invoke("plugin_catalog_test_connection", {
        url,
        apiKey: keyField ? values[keyField.id] ?? "" : "",
      });
      setTestResult("ok");
      toast("success", "连接测试成功", 2500);
    } catch (e) {
      setTestResult("fail");
      toast("error", `连接失败：${String(e)}`, 5000);
    } finally {
      setTesting(false);
    }
  };

  const handleInstall = async () => {
    // 必填校验；密钥已保存时允许留空（后端保留旧值）
    const missing = item.params.find((p) => {
      const v = (values[p.id] ?? "").trim();
      if (v) return false;
      if (p.secret && info?.secrets_set?.[p.id]) return false;
      return p.required;
    });
    if (missing) {
      toast("error", `请填写：${missing.label}`, 3000);
      return;
    }
    setBusy(true);
    try {
      const dest = await invoke<string>("plugin_catalog_install", {
        id: item.id,
        params: values,
      });
      toast(
        "success",
        installed ? `插件「${item.name}」配置已更新` : `插件「${item.name}」已安装到 ${dest}`,
        3500
      );
      await onChanged();
    } catch (e) {
      toast("error", `安装失败：${String(e)}`, 5000);
    } finally {
      setBusy(false);
    }
  };

  const handleToggle = async () => {
    if (!info) return;
    setBusy(true);
    try {
      await invoke("plugin_catalog_set_enabled", {
        id: item.id,
        enabled: !info.enabled,
      });
      toast("success", info.enabled ? "插件已禁用" : "插件已启用", 2500);
      await onChanged();
    } catch (e) {
      toast("error", `操作失败：${String(e)}`, 4000);
    } finally {
      setBusy(false);
    }
  };

  const handleUninstall = async () => {
    setConfirmUninstall(false);
    setBusy(true);
    try {
      await invoke("plugin_catalog_uninstall", { id: item.id });
      toast("success", `插件「${item.name}」已卸载`, 3000);
      await onChanged();
    } catch (e) {
      toast("error", `卸载失败：${String(e)}`, 4000);
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="border border-border rounded-lg overflow-hidden">
      {/* 头部 */}
      <div className="flex items-start gap-3 px-4 py-3 bg-surface-hover border-b border-border">
        <div className="w-9 h-9 rounded-lg bg-accent/15 text-accent flex items-center justify-center flex-shrink-0">
          <FiPackage className="w-4 h-4" />
        </div>
        <div className="flex-1 min-w-0">
          <div className="flex items-center gap-2 flex-wrap">
            <span className="text-sm font-medium">{item.name}</span>
            <span className="text-2xs px-1.5 py-0.5 rounded bg-surface text-text-tertiary border border-border">
              v{item.version}
            </span>
            {installed ? (
              info!.enabled ? (
                <span className="text-2xs px-1.5 py-0.5 rounded bg-green-500/15 text-green-600 dark:text-green-400 inline-flex items-center gap-1">
                  <FiCheckCircle className="w-3 h-3" /> 已启用·{info!.scope === "user" ? "用户级" : "项目级"}
                </span>
              ) : (
                <span className="text-2xs px-1.5 py-0.5 rounded bg-surface text-text-tertiary border border-border inline-flex items-center gap-1">
                  <FiXCircle className="w-3 h-3" /> 已禁用
                </span>
              )
            ) : (
              <span className="text-2xs px-1.5 py-0.5 rounded bg-accent/10 text-accent">
                未安装
              </span>
            )}
          </div>
          <p className="text-xs text-text-secondary mt-1 leading-relaxed">
            {item.description}
          </p>
          {item.homepage && (
            <a
              href={item.homepage}
              target="_blank"
              rel="noreferrer noopener"
              className="inline-flex items-center gap-1 text-2xs text-accent hover:underline mt-1"
            >
              <FiExternalLink className="w-3 h-3" /> 项目主页
            </a>
          )}
        </div>
      </div>

      {/* 参数表单 */}
      <div className="px-4 py-3 space-y-3">
        {item.params.map((p) => {
          const secretSaved = p.secret && info?.secrets_set?.[p.id];
          return (
            <div key={p.id}>
              <label className="block text-xs font-medium text-text-secondary mb-1">
                {p.label}
                {p.required && <span className="text-red-500 ml-0.5">*</span>}
              </label>
              <input
                type={p.secret ? "password" : "text"}
                value={values[p.id] ?? ""}
                onChange={(e) => setValue(p.id, e.target.value)}
                placeholder={
                  secretSaved ? "已保存（留空保持不变）" : p.placeholder || ""
                }
                autoComplete="off"
                spellCheck={false}
                className="w-full px-2.5 py-1.5 text-xs rounded-md bg-surface border border-border focus:border-accent focus:outline-none focus:ring-1 focus:ring-accent/30 text-text"
              />
              {p.help && (
                <p className="text-2xs text-text-tertiary mt-1 leading-relaxed">
                  {p.help}
                </p>
              )}
            </div>
          );
        })}

        {/* 连接测试结果 */}
        {testResult && (
          <div
            className={`text-2xs flex items-center gap-1 ${
              testResult === "ok"
                ? "text-green-600 dark:text-green-400"
                : "text-red-500"
            }`}
          >
            {testResult === "ok" ? (
              <>
                <FiCheckCircle className="w-3 h-3" /> MCP 握手成功，服务可用
              </>
            ) : (
              <>
                <FiXCircle className="w-3 h-3" /> 无法建立连接，请检查地址与密钥
              </>
            )}
          </div>
        )}

        {/* 操作按钮 */}
        <div className="flex items-center gap-2 flex-wrap pt-1">
          <button
            type="button"
            onClick={handleInstall}
            disabled={busy}
            className="inline-flex items-center gap-1 px-3 py-1.5 text-xs rounded-md bg-accent text-white hover:bg-accent/90 disabled:opacity-50 disabled:cursor-not-allowed transition-colors"
          >
            {installed ? (
              <>
                <FiRefreshCw className={`w-3.5 h-3.5 ${busy ? "animate-spin" : ""}`} />
                保存配置
              </>
            ) : (
              <>
                <FiDownload className="w-3.5 h-3.5" />
                {busy ? "安装中..." : "一键安装"}
              </>
            )}
          </button>

          {item.params.some((p) => !p.secret) && (
            <button
              type="button"
              onClick={handleTest}
              disabled={testing}
              className="inline-flex items-center gap-1 px-3 py-1.5 text-xs rounded-md border border-border text-text-secondary hover:bg-surface-hover disabled:opacity-50 transition-colors"
            >
              <FiZap className={`w-3.5 h-3.5 ${testing ? "animate-pulse" : ""}`} />
              {testing ? "测试中..." : "测试连接"}
            </button>
          )}

          {installed && (
            <>
              <button
                type="button"
                onClick={handleToggle}
                disabled={busy}
                className="inline-flex items-center gap-1 px-3 py-1.5 text-xs rounded-md border border-border text-text-secondary hover:bg-surface-hover disabled:opacity-50 transition-colors"
              >
                <FiPower className="w-3.5 h-3.5" />
                {info!.enabled ? "禁用" : "启用"}
              </button>
              <button
                type="button"
                onClick={() => setConfirmUninstall(true)}
                disabled={busy}
                className="inline-flex items-center gap-1 px-3 py-1.5 text-xs rounded-md border border-red-500/40 text-red-500 hover:bg-red-500/10 disabled:opacity-50 transition-colors"
              >
                <FiTrash2 className="w-3.5 h-3.5" />
                卸载
              </button>
            </>
          )}
        </div>
      </div>

      <ConfirmDialog
        open={confirmUninstall}
        title="卸载插件"
        message={`确定卸载「${item.name}」吗？将删除插件目录（含 MCP 声明与技能），配置过的服务连接也会断开。`}
        confirmLabel="卸载"
        variant="danger"
        onConfirm={handleUninstall}
        onCancel={() => setConfirmUninstall(false)}
      />
    </div>
  );
}

// =============================================================================
// 高级安装（本地目录 / Git URL，复用 install_plugin）
// =============================================================================

function AdvancedInstall({ onInstalled }: { onInstalled: () => Promise<void> }) {
  const [source, setSource] = useState("");
  const [busy, setBusy] = useState(false);

  const pickDir = async () => {
    const selected = await open({ directory: true, multiple: false });
    if (typeof selected === "string") {
      setSource(selected);
    }
  };

  const doInstall = async () => {
    const src = source.trim();
    if (!src) {
      toast("error", "请选择本地插件目录或填写 Git 地址", 3000);
      return;
    }
    setBusy(true);
    try {
      await invoke("install_plugin", { source: src, scope: "user" });
      toast("success", "插件已安装", 3000);
      setSource("");
      await onInstalled();
    } catch (e) {
      toast("error", `安装失败：${String(e)}`, 5000);
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="border border-border rounded-lg p-4 space-y-2.5">
      <div className="text-sm font-medium flex items-center gap-2">
        <FiFolder className="w-4 h-4 text-accent" />
        高级安装（本地目录 / Git）
      </div>
      <p className="text-xs text-text-tertiary leading-relaxed">
        适用于未收录进官方目录的插件包：选择本地插件目录，或填写 Git 仓库地址（需含
        .claude-plugin/plugin.json）。
      </p>
      <div className="flex items-center gap-2">
        <input
          type="text"
          value={source}
          onChange={(e) => setSource(e.target.value)}
          placeholder="本地目录路径 或 https://github.com/.../plugin.git"
          spellCheck={false}
          className="flex-1 px-2.5 py-1.5 text-xs rounded-md bg-surface border border-border focus:border-accent focus:outline-none focus:ring-1 focus:ring-accent/30 text-text"
        />
        <button
          type="button"
          onClick={pickDir}
          className="inline-flex items-center gap-1 px-2.5 py-1.5 text-xs rounded-md border border-border text-text-secondary hover:bg-surface-hover transition-colors"
        >
          <FiFolder className="w-3.5 h-3.5" />
          浏览
        </button>
        <button
          type="button"
          onClick={doInstall}
          disabled={busy}
          className="inline-flex items-center gap-1 px-3 py-1.5 text-xs rounded-md bg-accent text-white hover:bg-accent/90 disabled:opacity-50 transition-colors"
        >
          <FiGithub className="w-3.5 h-3.5" />
          {busy ? "安装中..." : "安装"}
        </button>
      </div>
    </div>
  );
}

// =============================================================================
// 本地持久记忆（FTS5 零 LLM 成本的自动召回 + 任务完成自动沉淀）
// =============================================================================

interface MemoryStats {
  path: string;
  count: number;
  autoCapture: boolean;
  recallBudgetChars: number;
}

function LocalMemorySection() {
  const [stats, setStats] = useState<MemoryStats | null>(null);
  const [saving, setSaving] = useState(false);
  // 召回字符预算编辑态：独立于 stats，避免输入时被 stats 回填覆盖
  const [budgetDraft, setBudgetDraft] = useState("");
  const [budgetSaving, setBudgetSaving] = useState(false);

  const load = useCallback(async () => {
    try {
      const s = await invoke<MemoryStats>("memory_stats");
      setStats(s);
    } catch (e) {
      console.error("读取持久记忆状态失败:", e);
    }
  }, []);

  useEffect(() => {
    load();
  }, [load]);

  const toggleAutoCapture = async () => {
    if (!stats || saving) return;
    const next = !stats.autoCapture;
    setSaving(true);
    try {
      await invoke("set_config", {
        key: "memory.auto_capture",
        value: String(next),
      });
      setStats((prev) => (prev ? { ...prev, autoCapture: next } : prev));
      toast(
        "success",
        next ? "已开启任务完成自动沉淀" : "已关闭任务完成自动沉淀",
        2500
      );
    } catch (e) {
      toast("error", `设置失败：${String(e)}`, 4000);
    } finally {
      setSaving(false);
    }
  };

  const saveBudget = async () => {
    if (!stats || budgetSaving) return;
    const n = parseInt(budgetDraft, 10);
    if (isNaN(n) || n < 100 || n > 20_000) {
      toast("error", "召回字符预算须为 100–20000 之间的整数", 3000);
      return;
    }
    setBudgetSaving(true);
    try {
      await invoke("set_config", {
        key: "memory.recall_budget_chars",
        value: String(n),
      });
      setStats((prev) => (prev ? { ...prev, recallBudgetChars: n } : prev));
      setBudgetDraft("");
      toast("success", "召回字符预算已更新", 2000);
    } catch (e) {
      toast("error", `设置失败：${String(e)}`, 4000);
    } finally {
      setBudgetSaving(false);
    }
  };

  return (
    <div className="border border-border rounded-lg p-4 space-y-3">
      <div className="flex items-center justify-between gap-3">
        <div className="flex items-center gap-2 min-w-0">
          <FiDatabase className="w-4 h-4 text-accent flex-shrink-0" />
          <span className="text-sm font-medium">本地持久记忆</span>
          {stats && (
            <span className="text-2xs px-1.5 py-0.5 rounded bg-surface text-text-tertiary border border-border">
              {stats.count} 条
            </span>
          )}
        </div>
        {/* 自动沉淀开关 */}
        <button
          type="button"
          onClick={toggleAutoCapture}
          disabled={saving || !stats}
          role="switch"
          aria-checked={stats?.autoCapture ?? false}
          className={`relative inline-flex h-5 w-9 flex-shrink-0 items-center rounded-full transition-colors disabled:opacity-50 ${
            stats?.autoCapture ? "bg-accent" : "bg-text-tertiary/40"
          }`}
        >
          <span
            className={`inline-block h-3.5 w-3.5 transform rounded-full bg-white transition-transform ${
              stats?.autoCapture ? "translate-x-[18px]" : "translate-x-1"
            }`}
          />
        </button>
      </div>
      <p className="text-xs text-text-tertiary leading-relaxed">
        对话开始时按语义在本地 FTS5
        索引中自动召回相关记忆，零额外模型调用；任务完成后自动把任务摘要沉淀为决策条目（同一内容
        24 小时内不重复沉淀）。开关：{stats?.autoCapture ? "自动沉淀已开启" : "自动沉淀已关闭"}。
      </p>
      {stats && (
        <div className="text-2xs text-text-tertiary flex items-center gap-1">
          <FiFolder className="w-3 h-3 flex-shrink-0" />
          <code className="truncate" title={stats.path}>
            {stats.path}
          </code>
        </div>
      )}
      {/* 召回字符预算 */}
      <div className="flex items-end gap-2">
        <div className="flex-1">
          <label className="text-2xs text-text-tertiary block mb-1">
            召回字符预算（100–20000）
          </label>
          <input
            type="number"
            min={100}
            max={20000}
            step={100}
            value={budgetDraft}
            onChange={(e) => setBudgetDraft(e.target.value)}
            placeholder={stats ? String(stats.recallBudgetChars) : ""}
            disabled={budgetSaving || !stats}
            className="w-full px-2 py-1.5 text-sm rounded bg-surface border border-border focus:outline-none focus:ring-1 focus:ring-accent disabled:opacity-50"
          />
        </div>
        <button
          type="button"
          onClick={saveBudget}
          disabled={budgetSaving || !stats || !budgetDraft}
          className="px-3 py-1.5 text-xs rounded bg-accent text-white hover:bg-accent/90 transition-colors disabled:opacity-50"
        >
          {budgetSaving ? "保存中..." : "保存"}
        </button>
      </div>
    </div>
  );
}

// =============================================================================
// 设置 → 插件 Tab 主体
// =============================================================================

export default function PluginSettingsSection() {
  const [items, setItems] = useState<CatalogItem[]>([]);
  const [loading, setLoading] = useState(true);
  const mountedRef = useRef(true);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const load = useCallback(async () => {
    try {
      const list = await invoke<CatalogItem[]>("plugin_catalog_list");
      if (mountedRef.current) setItems(list);
    } catch (e) {
      console.error("加载插件目录失败:", e);
      toast("error", `加载插件目录失败：${String(e)}`, 4000);
    } finally {
      if (mountedRef.current) setLoading(false);
    }
  }, []);

  useEffect(() => {
    load();
  }, [load]);

  const openPluginManager = () => {
    window.dispatchEvent(
      new CustomEvent("open-tool-tab", {
        detail: {
          path: "__tool__pluginManager",
          name: "插件管理",
          component: "PluginManager",
        },
      })
    );
  };

  return (
    <div className="space-y-5">
      {/* 说明栏 */}
      <div className="flex items-start justify-between gap-3 p-3 bg-accent/10 border border-accent/20 rounded-lg">
        <div className="flex items-start gap-2">
          <FiPackage className="w-4 h-4 text-accent flex-shrink-0 mt-0.5" />
          <p className="text-xs text-text-secondary leading-relaxed">
            官方插件一键安装到 <code className="text-accent">~/.sinocode/plugins/</code>。
            按需连接型插件在使用相关技能前不会建立任何 MCP 连接、不占用工具列表；
            API Key 仅保存在本地，界面不会回显。
          </p>
        </div>
        <button
          type="button"
          onClick={openPluginManager}
          className="inline-flex items-center gap-1 px-2 py-1 text-xs rounded bg-accent/20 text-accent hover:bg-accent/30 transition-colors flex-shrink-0"
        >
          <FiPackage className="w-3 h-3" />
          插件管理器
        </button>
      </div>

      {/* 官方目录 */}
      <div className="space-y-3">
        <div className="text-xs font-medium text-text-tertiary uppercase tracking-wide">
          官方插件
        </div>
        {loading ? (
          <div className="text-xs text-text-tertiary py-6 text-center">
            <FiRefreshCw className="w-4 h-4 animate-spin inline mr-1" />
            正在加载插件目录...
          </div>
        ) : items.length === 0 ? (
          <div className="text-xs text-text-tertiary py-6 text-center border border-dashed border-border rounded-lg">
            官方插件目录为空。OpenViking、Playwright、Tavily 等连接器已移除，请在「MCP 服务器」中按需自行配置。
          </div>
        ) : (
          items.map((item) => <PluginCard key={item.id} item={item} onChanged={load} />)
        )}
      </div>

      {/* 技能市场（在线安装，多生态入口链接 + 卡片 + 一键安装） */}
      <SkillMarketplaceSection />

      {/* 本地持久记忆 */}
      <LocalMemorySection />

      {/* 高级安装 */}
      <AdvancedInstall onInstalled={load} />
    </div>
  );
}
