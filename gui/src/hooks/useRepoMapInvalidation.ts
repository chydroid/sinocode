import { useEffect } from "react";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { toastApi } from "../components/Toast";
import { useI18n } from "../i18n";

/**
 * #10 索引/索引失效的增量事件：repo_map_invalidated
 *
 * 后端在项目根目录下订阅 fs 变更，并以去抖合并后的方式 emit `repo_map_invalidated`。
 * 本 hook 监听该事件：
 *  - 提示用户符号索引可能已过期；
 *  - 提供"刷新索引"按钮，调用后端 `codegraph_refresh` 命令重建 CodeGraph 索引；
 *  - 监听 `codegraph_indexed` / `codegraph_index_pending` 同步索引状态。
 *
 * 与后端配套：gui/src-tauri/src/fs_watch.rs（事件源）+ lib.rs `codegraph_refresh` 命令。
 *
 * 应在顶层组件（如 App.tsx）内调用一次：
 *   useRepoMapInvalidation();
 */
interface RepoMapInvalidatedPayload {
  project_root: string;
  paths: string[];
  timestamp: string;
}
interface CodegraphIndexedPayload {
  op?: string;
  summary?: string;
  nodes?: number;
  edges?: number;
  files?: number;
}

export function useRepoMapInvalidation(): void {
  const { t } = useI18n();

  useEffect(() => {
    const unlisteners: UnlistenFn[] = [];
    let cancelled = false;

    const track = (unf: Promise<UnlistenFn>) =>
      unf
        .then((fn) => {
          if (cancelled) fn();
          else unlisteners.push(fn);
        })
        .catch((e) => {
          // 浏览器环境（vitest jsdom）无 @tauri-apps/api/event，静默失败
          console.warn("useRepoMapInvalidation: 无法监听事件", e);
        });

    // 项目文件变更 → 索引已由 CodeGraph 运行时自动监听增量同步保持新鲜
    // （spawn_auto_sync_watcher：代码一改索引即自动增量更新），
    // 因此不再弹出"索引可能已过期"提示，避免 agent 编辑文件时的提示轰炸。
    // 仅静默记录，供调试。
    track(
      listen<RepoMapInvalidatedPayload>("repo_map_invalidated", (ev) => {
        console.debug(
          "repo_map_invalidated (auto-sync 已处理):",
          ev.payload.project_root,
          ev.payload.paths?.length ?? 0,
        );
      }),
    );

    // 刷新完成 → 成功提示
    track(
      listen<CodegraphIndexedPayload>("codegraph_indexed", (ev) => {
        const p = ev.payload;
        // 后端可能只带 summary（增量同步/全量索引），也可能只带 files/nodes（手动刷新）。
        // 优先展示后端生成的真实摘要文本，避免读到 undefined 计数导致"undefined 个文件"的乱码 toast。
        if (typeof p.summary === "string" && p.summary.length > 0) {
          toastApi.success(p.summary);
        } else if (typeof p.files === "number" && typeof p.nodes === "number") {
          toastApi.success(
            t("repoMap.refreshed", {
              files: p.files,
              nodes: p.nodes,
            }),
          );
        }
      }),
    );

    // 已在进行中 → 轻提示（避免重复点击误判）
    track(
      listen("codegraph_index_pending", () => {
        toastApi.info(t("repoMap.alreadyRunning"));
      }),
    );

    return () => {
      cancelled = true;
      unlisteners.forEach((fn) => fn());
    };
  }, [t]);
}