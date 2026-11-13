import { useEffect, useRef } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { toast } from "../components/Toast";

/**
 * 启动期项目根恢复（`--project-root` 传入的项目）。
 *
 * # 为什么必须是常驻 hook，而不是放进 FileTree
 *
 * 这套逻辑此前长在 `FileTree` 组件里，但 Layout 在 `fileTreeCollapsed` / 仪表盘 /
 * 专注模式下**直接不渲染** FileTree，组件一卸载，三条恢复路径同时失效：
 *
 *   1. `app-start-open-project` 事件监听（setup 延迟 1.5s / 2.5s emit）；
 *   2. 800ms 后 `get_pending_project_root` 兜底查询；
 *   3. `get_config` 读回上一次的项目根。
 *
 * 更糟的是 `get_pending_project_root` 是**读后清空**的（take 语义），没人取也不会
 * 留着，于是「隐藏文件树 → 重开 App」就表现为：聊天记录还在（会话按 session 落盘），
 * 但项目根目录没了（`project_root` 从未落盘，标题栏/文件树都是空项目）。
 *
 * 所以把它提到 Layout 层常驻：无论文件树是否显示、是否切到仪表盘，恢复都会发生。
 * FileTree 只负责「渲染当前根」，通过 `config-changed` 事件跟随更新。
 */
export function useStartupProjectRoot(): void {
  // 启动期同一路径会有三路触发（事件 1.5s / 事件重发 2.5s / 兜底查询 800ms），
  // 用 ref 做幂等去重：同一项目只真正 set_config 一次，避免重复重置会话。
  const handledRef = useRef<string | null>(null);

  useEffect(() => {
    let disposed = false;
    let unlisten: UnlistenFn | null = null;

    const applyProjectRoot = async (path: string) => {
      if (!path || handledRef.current === path) return;
      // 同步占位，防并发触发（兜底查询与事件时间接近）双跑
      handledRef.current = path;
      try {
        // 必须先让后端 project_root 落盘，再通知前端切换：
        // list_files 会校验路径在 project_root 内，顺序反了会读到旧根而显示空目录。
        await invoke("set_config", { key: "project_root", value: path });
        if (disposed) return;
        // Layout / ChatPanel / FileTree 都监听这个事件重新读 config
        window.dispatchEvent(new CustomEvent("config-changed"));
        toast("success", `已加载项目: ${path.split(/[/\\]/).pop() || path}`, 3000);
      } catch (err) {
        // 失败时放行，允许后续事件/兜底重试
        handledRef.current = null;
        console.error("[useStartupProjectRoot] 加载项目失败:", err);
        toast("error", `自动加载项目失败: ${err}`, 5000);
      }
    };

    // 保险 A：监听 setup 的延迟 emit
    (async () => {
      try {
        unlisten = await listen<string>("app-start-open-project", (event) => {
          void applyProjectRoot(event.payload);
        });
        if (disposed) {
          unlisten();
          unlisten = null;
        }
      } catch (e) {
        console.error("[useStartupProjectRoot] 注册事件监听失败:", e);
      }
    })();

    // 保险 B：setup 的 emit 可能早于 useEffect 注册，主动查一次（读后清空）
    const timer = setTimeout(async () => {
      try {
        const pending = await invoke<string | null>("get_pending_project_root");
        if (pending) {
          console.log("[useStartupProjectRoot] get_pending_project_root 命中:", pending);
          await applyProjectRoot(pending);
        }
      } catch (e) {
        console.warn("[useStartupProjectRoot] get_pending_project_root 异常:", e);
      }
    }, 800);

    return () => {
      disposed = true;
      clearTimeout(timer);
      unlisten?.();
    };
  }, []);
}
