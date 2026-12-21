// 轻量级 i18n 实现：Context + Provider + Hook + 持久化
//
// 设计目标：
// - 不引入额外依赖（react-i18next 等）
// - 类型安全：翻译键由 zh-CN 字典推导，未注册的键会在编译期报错
// - 持久化：语言切换通过后端 `set_config` 持久化，初始语言从 `get_config` 读取
// - 可扩展：新增翻译只需在 locales/zh-CN.ts 和 locales/en.ts 中添加键值

import {
  createContext,
  useContext,
  useState,
  useCallback,
  useEffect,
  useMemo,
  type ReactNode,
} from "react";
import { invoke } from "@tauri-apps/api/core";
import zhCN, { type TranslationDict } from "./locales/zh-CN";
import en from "./locales/en";

export type Language = "zh-CN" | "en";

export type TranslationKey = keyof TranslationDict;

const DICTIONARIES: Record<Language, TranslationDict> = {
  "zh-CN": zhCN,
  en: en,
};

interface I18nContextValue {
  /// 当前语言
  language: Language;
  /// 翻译函数：t("chat.title") → "AI 助手" / "AI Assistant"
  /// 支持插值：t("chat.summary.counts", { total: 3 }) 替换字符串中的 {total}
  t: (key: TranslationKey, params?: Record<string, string | number>) => string;
  /// 切换语言（同时持久化到后端配置）
  setLanguage: (lang: Language) => void;
  /// 是否已初始化（已从后端读取语言配置）
  ready: boolean;
}

const I18nContext = createContext<I18nContextValue | null>(null);

const STORAGE_KEY = "sinocode.language";

/// 从 localStorage 读取语言（同步，用于初始值）
function readLocalLanguage(): Language {
  try {
    const stored = localStorage.getItem(STORAGE_KEY);
    if (stored === "en" || stored === "zh-CN") return stored;
  } catch {
    // localStorage 不可用时忽略
  }
  return "zh-CN";
}

function writeLocalLanguage(lang: Language) {
  try {
    localStorage.setItem(STORAGE_KEY, lang);
  } catch {
    // 忽略写入失败
  }
}

export function I18nProvider({ children }: { children: ReactNode }) {
  const [language, setLanguageState] = useState<Language>(readLocalLanguage);
  const [ready, setReady] = useState(false);

  // 初始化：从后端读取语言配置
  useEffect(() => {
    let cancelled = false;
    (async () => {
      try {
        const config = await invoke<{ language?: string }>("get_config");
        if (cancelled) return;
        const lang = config.language;
        if (lang === "en" || lang === "zh-CN") {
          setLanguageState(lang);
          writeLocalLanguage(lang);
        }
      } catch {
        // 后端不可用时回退到 localStorage
      } finally {
        if (!cancelled) setReady(true);
      }
    })();
    return () => {
      cancelled = true;
    };
  }, []);

  const setLanguage = useCallback((lang: Language) => {
    setLanguageState(lang);
    writeLocalLanguage(lang);
    // 异步持久化到后端（失败不影响 UI）
    invoke("set_config", { key: "language", value: lang }).catch((e) => {
      console.error("Failed to persist language:", e);
    });
  }, []);

  const t = useCallback(
    (key: TranslationKey, params?: Record<string, string | number>): string => {
      const dict = DICTIONARIES[language];
      const value = dict[key];
      let resolved: string;
      if (value === undefined) {
        // 回退到中文字典
        resolved = zhCN[key] ?? String(key);
      } else {
        resolved = value;
      }
      // 插值：将 {param} 替换为传入值（split/join 兼容非 es2021 target）
      if (params) {
        for (const [k, v] of Object.entries(params)) {
          resolved = resolved.split(`{${k}}`).join(String(v));
        }
      }
      return resolved;
    },
    [language]
  );

  // R8.3n: useMemo 包裹 value，避免每次渲染都生成新对象导致所有消费者重渲染
  const value = useMemo<I18nContextValue>(
    () => ({ language, t, setLanguage, ready }),
    [language, t, setLanguage, ready]
  );

  return <I18nContext.Provider value={value}>{children}</I18nContext.Provider>;
}

export function useI18n(): I18nContextValue {
  const ctx = useContext(I18nContext);
  if (!ctx) {
    throw new Error("useI18n must be used within I18nProvider");
  }
  return ctx;
}

/// 非组件环境下的翻译工具（用于无法使用 Hook 的场景，如工具函数）
/// 注意：此函数仅返回中文，无法响应语言切换
export function translateStatic(key: TranslationKey): string {
  return zhCN[key] ?? String(key);
}

/// 可选 Provider 的翻译 Hook：不在 I18nProvider 内时回退到中文静态字典。
///
/// MarkdownRenderer 同时被聊天消息与 Markdown 文件预览复用，单测里常只包
/// ThemeProvider，硬性 useI18n() 会直接抛错把已有的渲染测试全部打挂。
/// 需要新增翻译的通用渲染组件请用这个 Hook（新增文案仍要中英双份注册）。
const STATIC_FALLBACK_I18N: I18nContextValue = {
  language: "zh-CN",
  // 插值必须与 useI18n 的 t 同口径：静态回退时也替换 {param}，
  // 否则仅包 ThemeProvider 的渲染里会原样出现 "{chars}"。
  t: (key, params) => {
    let resolved = translateStatic(key);
    if (params) {
      for (const [k, v] of Object.entries(params)) {
        resolved = resolved.split(`{${k}}`).join(String(v));
      }
    }
    return resolved;
  },
  setLanguage: writeLocalLanguage,
  ready: true,
};

export function useI18nOptional(): I18nContextValue {
  const ctx = useContext(I18nContext);
  return ctx ?? STATIC_FALLBACK_I18N;
}
