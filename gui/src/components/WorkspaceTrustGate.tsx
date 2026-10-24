import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { toast } from "./Toast";

type TrustStatus = "trusted" | "untrusted" | "unconfirmed";

/**
 * 工作区信任门禁：首次打开未确认信任的工作区时，明确告知哪些项目资源未加载，
 * 并让用户一次性确认。未信任时后端只加载全局 Skills/Hooks/插件。
 */
export function WorkspaceTrustGate() {
  const [status, setStatus] = useState<TrustStatus | null>(null);
  const [dismissed, setDismissed] = useState(false);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    // 浏览器开发环境无 Tauri IPC，查询失败时视为已信任（不拦截）
    invoke<TrustStatus>("get_workspace_trust")
      .then(setStatus)
      .catch(() => setStatus("trusted"));
  }, []);

  if (status !== "unconfirmed" || dismissed) return null;

  const handleTrust = async () => {
    setBusy(true);
    try {
      await invoke("trust_current_workspace");
      setStatus("trusted");
      toast(
        "success",
        "已信任当前工作区，项目 hooks/扩展已加载；项目 config.toml 将在下次启动生效",
        5000,
      );
    } catch (e) {
      toast("error", `信任工作区失败: ${e}`, 4000);
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="fixed inset-0 z-[100] flex items-center justify-center bg-black/60">
      <div className="w-[540px] max-w-[92vw] rounded-xl border border-amber-500/40 bg-slate-900 p-6 shadow-2xl">
        <h2 className="text-lg font-semibold text-amber-300">工作区尚未确认信任</h2>
        <div className="mt-3 space-y-2 text-sm text-slate-300">
          <p>为避免克隆的仓库直接执行命令或改写模型配置，当前只加载全局资源。</p>
          <p>以下项目内资源暂未生效：</p>
          <ul className="list-disc pl-5 text-slate-400">
            <li>.sinocode / .claude 下的 hooks 与扩展</li>
            <li>项目级 MCP 服务器</li>
            <li>项目级 config.toml</li>
            <li>SINOCODE.md / CLAUDE.md 项目指令</li>
          </ul>
        </div>
        <div className="mt-5 flex justify-end gap-3">
          <button
            type="button"
            disabled={busy}
            onClick={() => setDismissed(true)}
            className="rounded-lg border border-slate-600 px-4 py-2 text-sm text-slate-300 hover:bg-slate-800 disabled:opacity-50"
          >
            保持未信任
          </button>
          <button
            type="button"
            disabled={busy}
            onClick={handleTrust}
            className="rounded-lg bg-amber-500 px-4 py-2 text-sm font-medium text-slate-900 hover:bg-amber-400 disabled:opacity-50"
          >
            {busy ? "处理中…" : "信任并加载项目资源"}
          </button>
        </div>
      </div>
    </div>
  );
}
