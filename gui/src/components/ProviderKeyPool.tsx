import { useCallback, useEffect, useMemo, useState } from "react";
import { FiAlertCircle, FiEye, FiEyeOff, FiPlus, FiTrash2 } from "react-icons/fi";

/**
 * 提供商 API Key 池的「第 2..N 把」编辑器。
 *
 * 第 1 把仍由调用方自己的主输入框承担（提供商名、环境变量名、明文 key 都各有
 * 一套既有校验逻辑），本组件只负责追加的若干行 —— 顺序即使用优先级，
 * 运行期第一把返回 429/配额错误时才按序切到下一把。
 *
 * 为什么要单独成文件：Settings.tsx 已逾 5100 行，受源码体积棘轮约束。
 */

/** 读取某提供商的明文 key 池（后端键名统一小写，历史数据可能是原始大小写） */
export function keyPoolOf(
  apiKeys: Record<string, string[]> | undefined,
  provider: string
): string[] {
  return apiKeys?.[provider] ?? apiKeys?.[provider.toLowerCase()] ?? [];
}

/**
 * 用 `first` 替换池的第 1 把，保留 2..N。
 *
 * 与后端 `set_config` 的 `api_key.<provider>` 分支同语义：那个入口一次只写一把，
 * 若整体覆盖成单把，用户改一次密钥就悄悄丢掉了整个轮换池。
 */
export function withFirstKey(pool: string[] | undefined, first: string): string[] {
  return [first, ...(pool ?? []).slice(1)];
}

interface ProviderKeyPoolProps {
  /** secret = 明文密钥（可显示/隐藏）；env = 环境变量名 */
  kind: "secret" | "env";
  values: string[];
  onChange: (next: string[]) => void;
  placeholder?: string;
  /**
   * 逐行存在性检查（只有 `env` 用得上）：返回 false 时行下方提示变量未设置。
   * 必须是稳定引用（useCallback），否则会造成检查无限循环。
   */
  check?: (name: string) => Promise<boolean>;
}

export function ProviderKeyPool({ kind, values, onChange, placeholder, check }: ProviderKeyPoolProps) {
  const [revealed, setRevealed] = useState<Record<number, boolean>>({});
  // 按变量名存检查结果：行可能被增删，用下标做键会串位
  const [envStatus, setEnvStatus] = useState<Record<string, boolean>>({});

  const names = useMemo(() => values.map(v => v.trim()).filter(Boolean), [values]);

  useEffect(() => {
    if (!check || names.length === 0) return;
    // 防抖 300ms：逐字输入时不必每个字符都 invoke 一次
    const timer = setTimeout(() => {
      void Promise.all(
        names.map(async (name) => [name, await check(name)] as const)
      ).then((pairs) => {
        setEnvStatus((prev) => {
          const next = { ...prev };
          for (const [name, ok] of pairs) next[name] = ok;
          for (const name of Object.keys(next)) {
            if (!names.includes(name)) delete next[name];
          }
          return next;
        });
      });
    }, 300);
    return () => clearTimeout(timer);
  }, [names, check]);

  const setValue = useCallback(
    (index: number, value: string) => {
      onChange(values.map((v, i) => (i === index ? value : v)));
    },
    [values, onChange]
  );

  return (
    <div className="space-y-1.5">
      {values.map((value, index) => (
        <div key={index} className="flex items-center gap-1.5">
          <span className="w-6 flex-shrink-0 text-right text-2xs text-text-tertiary">
            #{index + 2}
          </span>
          <div className="relative flex-1">
            <input
              type={kind === "secret" && !revealed[index] ? "password" : "text"}
              value={value}
              onChange={(e) => setValue(index, e.target.value)}
              placeholder={placeholder}
              className={`input w-full ${kind === "secret" ? "pr-8" : ""} ${
                kind === "env" ? "font-mono" : ""
              }`}
            />
            {kind === "secret" && (
              <button
                type="button"
                onClick={() => setRevealed((prev) => ({ ...prev, [index]: !prev[index] }))}
                className="absolute right-2 top-1/2 -translate-y-1/2 text-text-tertiary hover:text-text transition-colors"
                title={revealed[index] ? "隐藏" : "显示"}
              >
                {revealed[index] ? <FiEyeOff className="w-3.5 h-3.5" /> : <FiEye className="w-3.5 h-3.5" />}
              </button>
            )}
          </div>
          <button
            type="button"
            onClick={() => onChange(values.filter((_, i) => i !== index))}
            className="p-1 text-text-tertiary hover:text-error transition-colors"
            title="从池中移除这一把"
          >
            <FiTrash2 className="w-3.5 h-3.5" />
          </button>
        </div>
      ))}
      {kind === "env" &&
        names
          .filter((name) => envStatus[name] === false)
          .map((name) => (
            <p key={name} className="flex items-center gap-1 text-2xs text-warning">
              <FiAlertCircle className="w-3 h-3 flex-shrink-0" />
              环境变量 {name} 未设置或为空 —— 换到它时仍会失败
            </p>
          ))}
    </div>
  );
}

/** 「再加一把」按钮：与池编辑器放在一起，避免调用方各写一遍样式 */
export function AddKeyButton({ onClick, label }: { onClick: () => void; label: string }) {
  return (
    <button
      type="button"
      onClick={onClick}
      className="flex items-center gap-1 text-2xs text-accent hover:underline"
    >
      <FiPlus className="w-3 h-3" />
      {label}
    </button>
  );
}
