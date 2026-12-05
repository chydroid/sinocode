import { useCallback, useMemo, useState } from "react";
import { FiAlertCircle, FiCheck, FiLoader, FiSave, FiWifi } from "react-icons/fi";
import { invoke } from "@tauri-apps/api/core";
import { toast } from "./Toast";
import {
  emptyMediaModelConfig,
  type AppConfig,
  type AppMediaModelConfig,
} from "../types";

interface MediaModelSettingsProps {
  config: AppConfig;
  kind: "image" | "video";
  providers: Array<{ name: string; base_url?: string; available_models: string[] }>;
  onSaved: (next: AppConfig) => void;
}

interface TestResult {
  success: boolean;
  message: string;
  latency_ms: number;
}

const DEFAULT_ENDPOINT = {
  image: "/images/generations",
  video: "/videos",
};

const normalize = (value: AppMediaModelConfig | undefined): AppMediaModelConfig => ({
  ...emptyMediaModelConfig(),
  ...(value ?? {}),
});

const parseExtraBody = (value: AppMediaModelConfig | undefined): string => {
  const extra = value?.extra_body;
  if (!extra) return "";
  return JSON.stringify(extra, null, 2);
};

export default function MediaModelSettings({
  config,
  kind,
  providers,
  onSaved,
}: MediaModelSettingsProps) {
  const stored = kind === "image" ? config.image_model : config.video_model;
  const [draft, setDraft] = useState<AppMediaModelConfig>(() => normalize(stored));
  const [extraBodyText, setExtraBodyText] = useState(() => parseExtraBody(stored));
  const [saving, setSaving] = useState(false);
  const [testing, setTesting] = useState(false);
  const [result, setResult] = useState<TestResult | null>(null);

  const title = kind === "image" ? "生图模型" : "视频模型";
  const providerModels = useMemo(() => {
    const selected = providers.find((p) => p.name === draft.provider);
    return selected?.available_models ?? [];
  }, [draft.provider, providers]);

  const update = useCallback(<K extends keyof AppMediaModelConfig>(key: K, value: AppMediaModelConfig[K]) => {
    setDraft((prev) => ({ ...prev, [key]: value }));
    setResult(null);
  }, []);

  const buildPayload = useCallback((): AppMediaModelConfig | null => {
    let extra_body: Record<string, unknown> | undefined;
    if (extraBodyText.trim()) {
      try {
        const parsed: unknown = JSON.parse(extraBodyText);
        if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
          toast("error", "额外请求体必须是 JSON 对象", 4000);
          return null;
        }
        extra_body = parsed as Record<string, unknown>;
      } catch {
        toast("error", "额外请求体不是合法 JSON", 4000);
        return null;
      }
    }
    const selected = providers.find((p) => p.name === draft.provider);
    return {
      ...draft,
      provider: draft.provider.trim(),
      model: draft.model.trim(),
      base_url: draft.base_url.trim() || selected?.base_url || "",
      endpoint: draft.endpoint.trim() || DEFAULT_ENDPOINT[kind],
      extra_body,
    };
  }, [draft, extraBodyText, kind, providers]);

  const handleSave = async () => {
    const payload = buildPayload();
    if (!payload) return;
    if (!payload.model) {
      toast("error", `请先填写${title}名称`, 3000);
      return;
    }
    if (!payload.provider) {
      toast("error", "请选择所属提供商：未指定提供商时无法解析 API Key", 4000);
      return;
    }
    setSaving(true);
    try {
      await invoke("set_config", {
        key: kind === "image" ? "image_model" : "video_model",
        value: JSON.stringify(payload),
      });
      const next = await invoke<AppConfig>("get_config");
      onSaved(next);
      toast("success", `${title}配置已保存`, 3000);
    } catch (error) {
      toast("error", `保存失败：${String(error)}`, 5000);
    } finally {
      setSaving(false);
    }
  };

  const handleTest = async () => {
    setTesting(true);
    setResult(null);
    try {
      const payload = buildPayload();
      if (!payload) {
        setTesting(false);
        return;
      }
      if (!payload.provider) {
        setTesting(false);
        toast("error", "请选择所属提供商：未指定提供商时无法解析 API Key", 4000);
        return;
      }
      const response = await invoke<TestResult>("test_media_model", {
        kind,
        config: payload,
      });
      setResult(response);
      if (response.success) {
        toast("success", `${title}连接测试成功`, 3000);
      } else {
        toast("error", response.message, 6000);
      }
    } catch (error) {
      toast("error", `测试失败：${String(error)}`, 6000);
    } finally {
      setTesting(false);
    }
  };

  return (
    <div className="space-y-5">
      <div className="flex items-start gap-2 p-3 bg-accent/10 border border-accent/20 rounded-lg">
        <FiAlertCircle className="w-4 h-4 text-accent flex-shrink-0 mt-0.5" />
        <p className="text-xs text-text-secondary">
          {kind === "image"
            ? "生图模型负责为网页、PPT、文档生成配图。文本推理模型会通过 spawn_image 工具调用它，并在生成后查看图片继续完成交付。"
            : "视频模型负责为小短剧、演示动画生成片段。文本推理模型会通过 spawn_video 工具调用它，再继续剪辑或嵌入最终交付物。"}
        </p>
      </div>

      <div className="border border-border rounded-lg p-4 space-y-4">
        <div className="flex items-center justify-between">
          <h3 className="text-sm font-medium text-text">{title}配置</h3>
          <span className="text-2xs text-text-tertiary">配置保存在 ~/.sinocode/config.toml</span>
        </div>

        <div className="grid grid-cols-2 gap-3">
          <div>
            <label className="block text-xs text-text-secondary mb-1">所属提供商</label>
            <select
              className="input w-full"
              value={draft.provider}
              onChange={(event) => {
                const next = event.target.value;
                const selected = providers.find((p) => p.name === next);
                setDraft((prev) => ({
                  ...prev,
                  provider: next,
                  base_url: selected?.base_url ?? prev.base_url,
                  model: "",
                }));
              }}
            >
              <option value="">请选择已配置提供商</option>
              {providers.map((provider) => (
                <option key={provider.name} value={provider.name}>{provider.name}</option>
              ))}
            </select>
          </div>
          <div>
            <label className="block text-xs text-text-secondary mb-1">模型名称</label>
            <input
              className="input w-full"
              list={`media-models-${kind}`}
              value={draft.model}
              placeholder={kind === "image" ? "如 agnes-image-2.5-flash / gpt-image-1" : "如 agnes-video-2.5-flash"}
              onChange={(event) => update("model", event.target.value)}
            />
            <datalist id={`media-models-${kind}`}>
              {providerModels.map((model) => <option key={model} value={model} />)}
            </datalist>
          </div>
          <div>
            <label className="block text-xs text-text-secondary mb-1">API 端点（可留空用默认）</label>
            <input
              className="input w-full font-mono"
              value={draft.endpoint}
              placeholder={DEFAULT_ENDPOINT[kind]}
              onChange={(event) => update("endpoint", event.target.value)}
            />
          </div>
          <div>
            <label className="block text-xs text-text-secondary mb-1">自定义 Base URL（可留空继承提供商）</label>
            <input
              className="input w-full font-mono"
              value={draft.base_url}
              placeholder="https://api.example.com/v1"
              onChange={(event) => update("base_url", event.target.value)}
            />
          </div>
          <div>
            <label className="block text-xs text-text-secondary mb-1">超时（秒，0 = 默认）</label>
            <input
              className="input w-full"
              type="number"
              min={0}
              value={draft.timeout_secs}
              onChange={(event) => {
                const next = Number(event.target.value);
                // 负数会被后端 u64 反序列化拒绝，这里直接归零（0 = 使用默认超时）。
                update("timeout_secs", Number.isFinite(next) && next > 0 ? Math.floor(next) : 0);
              }}
            />
          </div>
          <div>
            <label className="block text-xs text-text-secondary mb-1">额外请求体（JSON 对象）</label>
            <input
              className="input w-full font-mono"
              value={extraBodyText}
              placeholder={kind === "video"
                ? '{"mode":"text","seconds":"5","size":"720P","aspect_ratio":"16:9"}'
                : '{"size":"2K","ratio":"16:9","extra_body":{"response_format":"url"}}'}
              onChange={(event) => {
                setExtraBodyText(event.target.value);
                setResult(null);
              }}
            />
          </div>
        </div>

        <p className="text-2xs text-text-tertiary">
          凭据复用所选提供商已配置的 API Key（同样支持密钥池与环境变量）。会把生成素材保存到当前项目目录。
        </p>
        <p className="text-2xs text-text-tertiary">
          供应商要求但默认未发送的字段（如部分视频服务的 mode、resolution）请填在「额外请求体」，
          测试连接报错会指出缺少哪个字段。
        </p>
        <p className="text-2xs text-text-tertiary">
          Agnes 2.5 Flash：生图 size 必填，response_format 必须写成嵌套的 extra_body.response_format；
          视频 mode 仅 text / keyframe / reference，size 仅 720P，seconds 为字符串。视频创建任务后需轮询，
          当前实现不支持轮询，测试连接会明确提示而不是误报成功。
        </p>

        {result && (
          <div className={`flex items-start gap-2 p-2.5 rounded text-xs ${
            result.success ? "bg-success/10 text-success" : "bg-error/10 text-error"
          }`}>
            {result.success
              ? <FiCheck className="w-3.5 h-3.5 mt-0.5 flex-shrink-0" />
              : <FiAlertCircle className="w-3.5 h-3.5 mt-0.5 flex-shrink-0" />}
            <span className="break-all">{result.message}（{result.latency_ms} ms）</span>
          </div>
        )}

        <div className="flex items-center justify-end gap-2">
          <button
            type="button"
            onClick={handleTest}
            disabled={testing || !draft.model.trim()}
            className="px-3 py-1.5 text-xs rounded bg-accent/20 text-accent hover:bg-accent/30 disabled:opacity-50 flex items-center gap-1"
          >
            {testing ? <FiLoader className="w-3 h-3 animate-spin" /> : <FiWifi className="w-3 h-3" />}
            测试连接
          </button>
          <button
            type="button"
            onClick={handleSave}
            disabled={saving}
            className="px-3 py-1.5 text-xs rounded bg-success/20 text-success hover:bg-success/30 disabled:opacity-50 flex items-center gap-1"
          >
            {saving ? <FiLoader className="w-3 h-3 animate-spin" /> : <FiSave className="w-3 h-3" />}
            保存
          </button>
        </div>
      </div>
    </div>
  );
}
