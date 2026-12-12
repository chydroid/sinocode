// =============================================================================
// SinoCode 设置页 - 项目提示词
// =============================================================================
// 项目级提示词写到项目根的本地覆盖文件（SINOCODE.local.md / AGENTS.local.md /
// CLAUDE.local.md），由 core 的指令加载器只在该项目根下合并进系统提示词。
// 读取、修改、保存都走专用 Tauri 命令；保存后后端会立即失效项目上下文缓存。
// =============================================================================

import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { FiRefreshCw, FiRotateCcw, FiSave } from "react-icons/fi";
import { useI18n } from "../i18n";
import type { ProjectPrompt } from "../types";

export default function ProjectPromptSettings({ projectRoot }: { projectRoot?: string }) {
  const { t } = useI18n();
  const [prompt, setPrompt] = useState<ProjectPrompt | null>(null);
  const [content, setContent] = useState("");
  const [baseline, setBaseline] = useState("");
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [saved, setSaved] = useState(false);
  const [error, setError] = useState("");
  const mountedRef = useRef(true);
  // t 用 ref 持有最新值：切换语言不应重建 load，否则会丢掉未保存的编辑。
  const tRef = useRef(t);
  tRef.current = t;

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const load = useCallback(async () => {
    setLoading(true);
    setError("");
    setSaved(false);
    try {
      const res = await invoke<ProjectPrompt>("project_prompt_load", {
        projectRoot: projectRoot ?? "",
      });
      if (!mountedRef.current) return;
      setPrompt(res);
      setContent(res.content);
      setBaseline(res.content);
    } catch (e) {
      if (mountedRef.current) {
        setError(tRef.current("settings.project_prompt.load_failed", { error: String(e) }));
      }
    } finally {
      if (mountedRef.current) setLoading(false);
    }
  }, [projectRoot]);

  const firstLoadRef = useRef(true);
  useEffect(() => {
    // 项目根输入框逐字符触发 config 更新：防抖，避免每敲一个字就重读一次
    if (firstLoadRef.current) {
      firstLoadRef.current = false;
      void load();
      return;
    }
    const timer = setTimeout(() => void load(), 300);
    return () => clearTimeout(timer);
  }, [load]);

  const dirty = content !== baseline;

  const save = async () => {
    if (saving || loading) return;
    setSaving(true);
    setError("");
    setSaved(false);
    try {
      const res = await invoke<ProjectPrompt>("project_prompt_save", {
        projectRoot: projectRoot ?? "",
        content,
      });
      if (!mountedRef.current) return;
      setPrompt(res);
      setContent(res.content);
      setBaseline(res.content);
      setSaved(true);
    } catch (e) {
      if (mountedRef.current) {
        setError(tRef.current("settings.project_prompt.save_failed", { error: String(e) }));
      }
    } finally {
      if (mountedRef.current) setSaving(false);
    }
  };

  const revert = () => {
    setContent(baseline);
    setSaved(false);
    setError("");
  };

  const reload = () => {
    if (dirty && !window.confirm(t("settings.project_prompt.discard_confirm"))) return;
    void load();
  };

  const status = loading
    ? t("settings.project_prompt.loading")
    : dirty
      ? t("settings.project_prompt.dirty")
      : saved
        ? t("settings.project_prompt.saved")
        : "";

  return (
    <div className="space-y-2">
      <div className="flex items-center justify-between gap-2 text-xs">
        <span className="min-w-0 truncate text-text-tertiary" title={prompt?.path}>
          {t("settings.project_prompt.file")}:{" "}
          <code className="text-text-secondary">{prompt?.fileName ?? "—"}</code>
          {prompt && !prompt.exists && (
            <span className="ml-1">
              （{t("settings.project_prompt.not_created")}）
            </span>
          )}
        </span>
        <span
          className={`shrink-0 ${dirty ? "text-warning" : saved ? "text-success" : "text-text-tertiary"}`}
        >
          {status}
        </span>
      </div>

      <textarea
        value={content}
        onChange={(e) => {
          setContent(e.target.value);
          setSaved(false);
        }}
        rows={12}
        spellCheck={false}
        disabled={loading || saving}
        placeholder={t("settings.project_prompt.placeholder")}
        aria-label={t("settings.project_prompt.title")}
        className="input w-full resize-y font-mono text-xs disabled:opacity-60"
      />

      <div className="flex flex-wrap items-center gap-2">
        <button
          type="button"
          onClick={() => void save()}
          disabled={loading || saving || !dirty}
          className="flex items-center gap-1 px-3 py-1.5 text-xs font-medium rounded bg-accent text-white hover:bg-accent-hover transition-colors disabled:opacity-50"
        >
          <FiSave className="w-3.5 h-3.5" />
          {saving ? t("settings.project_prompt.saving") : t("settings.project_prompt.save")}
        </button>
        <button
          type="button"
          onClick={revert}
          disabled={!dirty || saving}
          className="flex items-center gap-1 px-3 py-1.5 text-xs rounded bg-surface-active text-text-secondary hover:bg-surface-hover transition-colors disabled:opacity-50"
        >
          <FiRotateCcw className="w-3.5 h-3.5" />
          {t("settings.project_prompt.revert")}
        </button>
        <button
          type="button"
          onClick={reload}
          disabled={loading || saving}
          className="flex items-center gap-1 px-3 py-1.5 text-xs rounded bg-surface-active text-text-secondary hover:bg-surface-hover transition-colors disabled:opacity-50"
        >
          <FiRefreshCw className={`w-3.5 h-3.5 ${loading ? "animate-spin" : ""}`} />
          {t("settings.project_prompt.load")}
        </button>
        {error && (
          <span className="min-w-0 truncate text-xs text-error" title={error}>
            {error}
          </span>
        )}
      </div>
    </div>
  );
}
