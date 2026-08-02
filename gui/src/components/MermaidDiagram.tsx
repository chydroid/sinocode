import { useEffect, useRef, useState, memo } from "react";
import mermaid from "mermaid";
import { useTheme } from "../hooks/useTheme";

interface MermaidDiagramProps {
  /** Mermaid 图表源码（不含 ```mermaid 围栏） */
  code: string;
}

/// 全局唯一 ID 计数器，确保每次渲染生成不同的 mermaid 容器 ID
/// （mermaid.render 需要一个唯一 id 用于内部 SVG 标识与临时 DOM 节点）
let mermaidIdCounter = 0;

function MermaidDiagramImpl({ code }: MermaidDiagramProps) {
  const { isDark } = useTheme();
  const [svg, setSvg] = useState<string>("");
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  // 卸载守卫：与 ChatPanel 的 isMountedRef 模式一致，防止异步 mermaid.render
  // 完成后对已卸载组件调用 setState
  const isMountedRef = useRef(true);

  useEffect(() => {
    isMountedRef.current = true;
    return () => {
      isMountedRef.current = false;
    };
  }, []);

  useEffect(() => {
    // 取消标志：依赖变化时（如 isDark 切换或 code 变化）让上一次渲染结果作废
    let cancelled = false;
    const id = `mermaid-diagram-${++mermaidIdCounter}`;

    const render = async () => {
      setLoading(true);
      setError(null);
      try {
        // 在 effect 内部 initialize 以响应主题切换；startOnLoad:false 禁用自动扫描
        // securityLevel 显式设为 'strict'，剥离潜在危险内容（配合 dangerouslySetInnerHTML 防御 XSS）
        mermaid.initialize({
          startOnLoad: false,
          theme: isDark ? "dark" : "default",
          fontFamily: "inherit",
          securityLevel: "strict",
        });
        const result = await mermaid.render(id, code);
        if (cancelled || !isMountedRef.current) return;
        setSvg(result.svg);
        setError(null);
      } catch (e) {
        if (cancelled || !isMountedRef.current) return;
        setError(e instanceof Error ? e.message : String(e));
      } finally {
        if (!cancelled && isMountedRef.current) {
          setLoading(false);
        }
        // mermaid.render 失败时可能在 body 留下临时节点，统一清理
        const leftover = document.getElementById(id);
        if (leftover) leftover.remove();
      }
    };

    render();

    return () => {
      cancelled = true;
      // 卸载/重渲染时清理 mermaid 残留的临时 DOM 节点
      const leftover = document.getElementById(id);
      if (leftover) leftover.remove();
    };
  }, [code, isDark]);

  // 加载态：仅在没有 svg 和 error 时显示
  if (loading && !svg && !error) {
    return (
      <div
        className="flex items-center justify-center p-4 text-text-secondary text-xs"
        role="status"
        aria-live="polite"
      >
        <span className="w-3 h-3 border-2 border-text-tertiary/30 border-t-text-secondary rounded-full animate-spin" />
        <span className="ml-2">渲染图表...</span>
      </div>
    );
  }

  if (error) {
    return (
      <div className="my-2 p-2 rounded border border-error/30 bg-error/10 text-xs">
        <div className="text-error font-mono mb-1">Mermaid 渲染失败</div>
        <pre className="whitespace-pre-wrap text-text-secondary">{error}</pre>
        <pre className="mt-1 whitespace-pre-wrap text-text-tertiary text-[10px]">{code}</pre>
      </div>
    );
  }

  // mermaid 已通过 securityLevel: strict 剥离危险内容，SVG 来自本地渲染
  return (
    <div
      className="my-2 flex justify-center overflow-x-auto"
      dangerouslySetInnerHTML={{ __html: svg }}
    />
  );
}

export const MermaidDiagram = memo(MermaidDiagramImpl);
