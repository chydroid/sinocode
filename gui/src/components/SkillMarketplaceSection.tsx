import { useState, useEffect, useRef, useCallback } from "react";
import {
  FiSearch,
  FiDownload,
  FiRefreshCw,
  FiCheck,
  FiGlobe,
  FiExternalLink,
} from "react-icons/fi";
import { usePlugins } from "../hooks/usePlugins";
import type { MarketplaceSkillEntry, MarketplaceSource } from "../hooks/usePlugins";
import { toastApi, TOAST_DURATION } from "./Toast";

// 生态入口元数据：链接 + 默认市场源（与后端 MarketplaceSource::ecosystem 派生口径一致）
interface EcosystemMeta {
  key: string;
  label: string;
  repo: string;
  desc: string;
  // 无匹配源时用于「添加市场源」的 owner/repo（后端 parse_source 对已知生态仓库用规范分支）
  fallbackSource: { name: string; source: string } | null;
  match: (m: MarketplaceSource) => boolean;
}

const ECOSYSTEMS: EcosystemMeta[] = [
  {
    key: "claude",
    label: "Claude Code",
    repo: "https://github.com/anthropics/claude-plugins-official",
    desc: "Anthropic 官方插件与技能市场（marketplace.json）",
    fallbackSource: null,
    match: (m) =>
      m.source.startsWith("anthropics/") ||
      m.name.includes("anthropic") ||
      m.name.includes("claude"),
  },
  {
    key: "codex",
    label: "Codex",
    repo: "https://github.com/openai/skills",
    desc: "OpenAI 官方技能仓库（skills/.curated，SKILL.md 兼容）",
    fallbackSource: { name: "codex-skills", source: "openai/skills" },
    match: (m) => m.source.startsWith("openai/") || m.name.includes("codex"),
  },
  {
    key: "dsh",
    label: "DeepSeek Harness",
    repo: "https://github.com/deepseek-ai/deepseek-harness/tree/master/.agents/skills",
    desc: "DSH 官方技能（无独立市场仓，技能在 harness 仓 .agents/skills）",
    fallbackSource: { name: "deepseek-harness", source: "deepseek-ai/deepseek-harness" },
    match: (m) =>
      m.source.startsWith("deepseek-ai/") ||
      m.name.includes("deepseek") ||
      m.name.includes("dsh"),
  },
  {
    key: "pi",
    label: "Pi",
    repo: "https://github.com/badlogic/pi-skills",
    desc: "Pi 官方技能集合（目录式 SKILL.md，官方文档引用）",
    fallbackSource: { name: "pi-skills", source: "badlogic/pi-skills" },
    match: (m) =>
      m.source.startsWith("badlogic/") ||
      m.source.startsWith("earendil-works/") ||
      m.name === "pi-skills",
  },
];

function ecosystemOf(m: MarketplaceSource): string {
  const eco = ECOSYSTEMS.find((e) => e.match(m));
  return eco ? eco.key : "community";
}

// 字母头像兜底色板（按名称哈希确定性取色，同一技能颜色稳定）
const ICON_COLORS = [
  "#6366f1",
  "#0ea5e9",
  "#10b981",
  "#f59e0b",
  "#ef4444",
  "#8b5cf6",
  "#ec4899",
  "#14b8a6",
];

function iconColor(name: string): string {
  let h = 0;
  for (let i = 0; i < name.length; i++) h = (h * 31 + name.charCodeAt(i)) >>> 0;
  return ICON_COLORS[h % ICON_COLORS.length];
}

/**
 * 技能/插件卡片图标：图片 URL → <img>（加载失败回退字母头像）；
 * emoji/短文本 → 直接展示；缺失或仓库相对路径 → 首字母头像。
 */
function SkillIcon({ entry }: { entry: MarketplaceSkillEntry }) {
  const [failed, setFailed] = useState(false);
  const icon = (entry.icon ?? "").trim();
  const isUrl = /^(https?:|data:image\/)/i.test(icon);
  const isShortText = !isUrl && icon.length > 0 && icon.length <= 4 && !/[/\\]/.test(icon);
  if (isUrl && !failed) {
    return (
      <img
        src={icon}
        alt=""
        className="w-8 h-8 rounded-md object-cover flex-shrink-0 bg-surface-active"
        onError={() => setFailed(true)}
      />
    );
  }
  if (isShortText) {
    return (
      <span
        className="w-8 h-8 rounded-md bg-surface-active flex items-center justify-center text-base flex-shrink-0"
        aria-hidden
      >
        {icon}
      </span>
    );
  }
  return (
    <span
      className="w-8 h-8 rounded-md flex items-center justify-center text-sm font-semibold text-white flex-shrink-0"
      style={{ backgroundColor: iconColor(entry.name) }}
      aria-hidden
    >
      {entry.name.charAt(0).toUpperCase()}
    </span>
  );
}

/**
 * 设置「插件/技能」页内联技能市场：生态入口链接 + 卡片式技能名/介绍 + 一键安装。
 * 复用 usePlugins 的市场命令（marketplace_list/search/install），空官方目录不再是死胡同。
 */
export default function SkillMarketplaceSection() {
  const {
    listMarketplaces,
    addMarketplace,
    searchMarketplace,
    installFromMarketplace,
    isInstalling,
  } = usePlugins();

  const [marketplaces, setMarketplaces] = useState<MarketplaceSource[]>([]);
  const [selectedMarket, setSelectedMarket] = useState<string>("");
  const [query, setQuery] = useState("");
  const [results, setResults] = useState<MarketplaceSkillEntry[]>([]);
  const [isSearching, setIsSearching] = useState(false);
  const [installingSkill, setInstallingSkill] = useState<string | null>(null);
  const [loaded, setLoaded] = useState(false);

  const mountedRef = useRef(true);
  const searchSeqRef = useRef(0);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const loadMarketplaces = useCallback(async () => {
    const sources = await listMarketplaces();
    if (!mountedRef.current) return;
    setMarketplaces(sources);
    setLoaded(true);
    if (sources.length > 0) {
      setSelectedMarket((prev) => prev || sources[0].name);
    }
  }, [listMarketplaces]);

  useEffect(() => {
    loadMarketplaces();
  }, [loadMarketplaces]);

  const runSearch = useCallback(
    async (market: string, q: string) => {
      if (!market) return;
      const seq = ++searchSeqRef.current;
      setIsSearching(true);
      try {
        const res = await searchMarketplace(q.trim(), market);
        if (seq !== searchSeqRef.current || !mountedRef.current) return;
        setResults([...res].sort((a, b) => a.name.localeCompare(b.name, "zh-Hans")));
      } catch (err) {
        if (seq !== searchSeqRef.current || !mountedRef.current) return;
        const msg = String(err);
        if (msg.includes("超时") || msg.includes("timeout") || msg.includes("无法连接")) {
          toastApi.network(
            "市场源拉取超时，国内访问 GitHub 可能不稳定，可配置代理或改用 Gitee 镜像",
            TOAST_DURATION.persistent
          );
        } else {
          toastApi.network(`市场源拉取失败：${msg}`, TOAST_DURATION.extended);
        }
        setResults([]);
      } finally {
        if (seq === searchSeqRef.current && mountedRef.current) setIsSearching(false);
      }
    },
    [searchMarketplace]
  );

  // 选择市场源后自动展示全部技能
  useEffect(() => {
    if (selectedMarket) void runSearch(selectedMarket, query);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [selectedMarket]);

  // 点击生态入口：选中匹配源（无则按需添加），再拉取技能卡片
  const browseEcosystem = async (eco: EcosystemMeta) => {
    let sources = marketplaces;
    let target = sources.find((m) => eco.match(m));
    if (!target && eco.fallbackSource) {
      const ok = await addMarketplace(eco.fallbackSource.name, eco.fallbackSource.source);
      if (!ok) {
        toastApi.network(`添加 ${eco.label} 市场源失败`, TOAST_DURATION.extended);
        return;
      }
      sources = await listMarketplaces();
      if (!mountedRef.current) return;
      setMarketplaces(sources);
      target = sources.find((m) => eco.match(m));
    }
    if (!target) {
      toastApi.network(
        `${eco.label} 暂无可用市场源，可在下方手动添加，或用「高级安装」粘贴 Git URL`,
        TOAST_DURATION.extended
      );
      return;
    }
    setSelectedMarket(target.name);
    void runSearch(target.name, query);
  };

  const handleInstall = async (entry: MarketplaceSkillEntry) => {
    if (!selectedMarket) return;
    setInstallingSkill(entry.name);
    const ok = await installFromMarketplace(selectedMarket, entry.name);
    if (!mountedRef.current) return;
    if (ok) {
      toastApi.success(`已安装 ${entry.name}`);
      window.dispatchEvent(new Event("plugins-changed"));
    } else {
      toastApi.network(`安装 ${entry.name} 失败`, TOAST_DURATION.extended);
    }
    setInstallingSkill(null);
  };

  return (
    <div className="space-y-3">
      <div className="text-xs font-medium text-text-tertiary uppercase tracking-wide">
        技能市场（在线安装）
      </div>

      {/* 生态入口卡片 */}
      <div className="grid grid-cols-1 sm:grid-cols-2 gap-2">
        {ECOSYSTEMS.map((eco) => (
          <div
            key={eco.key}
            className="p-2.5 border border-border rounded-lg bg-surface/50 space-y-1.5"
          >
            <div className="flex items-center justify-between gap-2">
              <span className="text-sm text-text font-medium">{eco.label}</span>
              <a
                href={eco.repo}
                target="_blank"
                rel="noreferrer"
                className="inline-flex items-center gap-1 text-2xs text-accent hover:underline flex-shrink-0"
                title={eco.repo}
              >
                <FiExternalLink className="w-3 h-3" />
                仓库
              </a>
            </div>
            <p className="text-2xs text-text-tertiary leading-relaxed">{eco.desc}</p>
            <button
              type="button"
              onClick={() => browseEcosystem(eco)}
              className="btn-secondary flex items-center gap-1 text-xs w-full justify-center"
            >
              <FiGlobe className="w-3 h-3" />
              浏览技能
            </button>
          </div>
        ))}
      </div>

      {/* 市场源选择 + 搜索 */}
      <div className="flex items-center gap-2">
        <select
          value={selectedMarket}
          onChange={(e) => setSelectedMarket(e.target.value)}
          className="input py-1.5 w-56 text-xs"
        >
          <option value="">选择市场源…</option>
          {marketplaces.map((m) => (
            <option key={m.name} value={m.name}>
              {m.name}（{ecosystemOf(m)}）
            </option>
          ))}
        </select>
        <input
          type="text"
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          placeholder="搜索技能（留空显示全部）…"
          className="input flex-1 py-1.5 text-xs"
          onKeyDown={(e) => {
            if (e.key === "Enter" && selectedMarket) void runSearch(selectedMarket, query);
          }}
        />
        <button
          type="button"
          onClick={() => selectedMarket && void runSearch(selectedMarket, query)}
          disabled={isSearching || !selectedMarket}
          className="btn-primary flex items-center gap-1 text-xs"
        >
          <FiSearch className="w-3 h-3" />
          {isSearching ? "搜索中…" : "搜索"}
        </button>
        <button
          type="button"
          onClick={() => selectedMarket && void runSearch(selectedMarket, query)}
          disabled={!selectedMarket}
          className="btn-secondary flex items-center gap-1 text-xs"
          title="重新拉取市场清单"
        >
          <FiRefreshCw className="w-3 h-3" />
        </button>
      </div>

      {/* 结果卡片 */}
      <div className="border border-border rounded-lg overflow-hidden">
        {isSearching && (
          <div className="flex items-center justify-center py-6 text-text-tertiary text-xs">
            <FiRefreshCw className="w-4 h-4 animate-spin mr-1" />
            正在从市场源拉取技能清单…
          </div>
        )}
        {!isSearching && loaded && !selectedMarket && (
          <div className="py-6 text-center text-xs text-text-tertiary">
            点击上方生态入口「浏览技能」，或选择一个市场源开始在线安装。
          </div>
        )}
        {!isSearching && selectedMarket && results.length === 0 && (
          <div className="py-6 text-center text-xs text-text-tertiary">
            未找到匹配技能。可输入关键词筛选，或确认市场源仓库地址正确。
          </div>
        )}
        {!isSearching &&
          results.map((entry) => (
            <div
              key={`${entry.name}-${entry.path}`}
              className="border-b border-border/50 last:border-b-0 px-3 py-2 hover:bg-surface-hover/50"
            >
              <div className="flex items-start gap-2.5">
                <SkillIcon entry={entry} />
                <div className="flex-1 min-w-0">
                  <div className="flex items-center gap-2">
                    <span className="text-sm text-text truncate">{entry.name}</span>
                    <span className="text-2xs text-text-tertiary">v{entry.version}</span>
                    {entry.author && (
                      <span className="text-2xs text-text-tertiary">by {entry.author}</span>
                    )}
                  </div>
                  {entry.description && (
                    <div className="text-xs text-text-tertiary mt-0.5">{entry.description}</div>
                  )}
                  {entry.tags.length > 0 && (
                    <div className="flex items-center gap-1 mt-1 flex-wrap">
                      {entry.tags.map((tag) => (
                        <span
                          key={tag}
                          className="text-2xs px-1.5 py-0.5 rounded bg-surface-active text-text-tertiary"
                        >
                          #{tag}
                        </span>
                      ))}
                    </div>
                  )}
                </div>
                <button
                  type="button"
                  onClick={() => handleInstall(entry)}
                  disabled={installingSkill === entry.name || isInstalling}
                  className="btn-primary flex items-center gap-1 text-xs flex-shrink-0"
                >
                  {installingSkill === entry.name ? (
                    <FiRefreshCw className="w-3 h-3 animate-spin" />
                  ) : (
                    <FiDownload className="w-3 h-3" />
                  )}
                  {installingSkill === entry.name ? "安装中…" : "安装"}
                </button>
              </div>
            </div>
          ))}
      </div>
      {results.length > 0 && (
        <div className="text-2xs text-text-tertiary">
          共 {results.length} 个技能 · {selectedMarket}
          <FiCheck className="w-2.5 h-2.5 inline ml-1 text-success" />
          安装后自动热加载，可在聊天中 @技能 调用
        </div>
      )}
    </div>
  );
}
