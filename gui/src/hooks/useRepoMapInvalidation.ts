import { useEffect } from "react";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { invoke } from "@tauri-apps/api/core";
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
  nodes: number;
  edges: number;
  files: number;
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

    // 项目文件变更 → 提示刷新符号索引
    track(
      listen<RepoMapInvalidatedPayload>("repo_map_invalidated", (_ev) => {
        toastApi.withAction(
          "info",
          t("repoMap.stale"),
          {
            label: t("repoMap.refresh"),
            onClick: () => {
              invoke("codegraph_refresh")
                .then((res) => {
                  const started = res as { started: boolean; already_running?: boolean };
                  if (started && started.started === false && started.already_running) {
                    toastApi.info(t("repoMap.alreadyRunning"));
                  }
                })
                .catch((err: unknown) => {
                  toastApi.error(
                    t("repoMap.refreshFailed", {
                      err: (err as Error)?.message ?? String(err),
                    }),
                  );
                });
            },
          },
          6000,
          "default",
        );
      }),
    );

    // 刷新完成 → 成功提示
    track(
      listen<CodegraphIndexedPayload>("codegraph_indexed", (ev) => {
        toastApi.success(
          t("repoMap.refreshed", {
            files: ev.payload.files,
            nodes: ev.payload.nodes,
          }),
        );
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