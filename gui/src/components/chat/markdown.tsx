// =============================================================================
// SinoCode GUI - ChatPanel 子模块：思考过程与 Markdown 渲染
// =============================================================================

import { memo, useMemo, useState, useEffect } from "react";
import { FiChevronDown, FiChevronRight } from "react-icons/fi";
import { MarkdownRenderer } from "../MarkdownRenderer";
import { stripEmptyLinkRefs } from "../../utils/summary";

/// 预处理 Markdown 内容（实现见 ../utils/summary）
export const MarkdownContent = memo(({ content }: { content: string }) => (
  <MarkdownRenderer content={content} preprocess enableSkillInstall />
));

/// 默认思考过程段落折叠预览长度（字符数）
export const DEFAULT_REASONING_PREVIEW_LEN = 150;

/// 单个思考段落：流式期间最近若干段全展开，更早的段落折叠为预览，
/// 回合整体完成后超长段自动折叠
///
/// 自定义比较器：ReasoningBlocks 每次 reasoning 变化都会重新 split 生成全新的
/// 字符串对象，默认 memo 的引用比较（Object.is）会全部失效，导致所有段落随每次
/// thinking 更新重渲染（DOM 爆炸 → 主线程冻结根因）。改为按内容比较，
/// 内容未变的段落跳过重渲染。
const ReasoningBlock = memo(
  function ReasoningBlock({
    block,
    showCursor,
  }: {
    block: string;
    showCursor: boolean;
  }) {
    // 单段思考始终全量展开，不再按长度单独折叠。
    // 折叠统一由父级 ReasoningBlocks 在"完整思考过程结束后"整轮折叠。
    // 内容用 MarkdownRenderer 渲染（支持思考里的列表/代码块/伪代码等），
    // 但不启 enableSkillInstall（思考里不会有 skill:// 链接）。
    return (
      <div className="reasoning-block border-l-2 border-accent/40 pl-2.5 py-1 text-xs text-text-secondary bg-surface-active/40 rounded-r-md">
        <div className="leading-[1.6]">
          {showCursor ? (
            <>
              <MarkdownRenderer content={block} preprocess streaming />
              <span className="md-cursor-line" aria-hidden>
                <span className="streaming-cursor" />
              </span>
            </>
          ) : (
            <MarkdownRenderer content={block} preprocess />
          )}
        </div>
      </div>
    );
  },
  // 内容级比较：block 字符串内容未变则跳过重渲染（split 每次生成新对象，引用比较会失效）
  (prev, next) => prev.block === next.block && prev.showCursor === next.showCursor
);

/// 思考过程渲染：按 \n\n 分段。流式期间展示最近若干段（DOM 安全防冻结）；
/// 完整思考过程结束后，若整轮超长则"整轮折叠"为单一预览块（保留字符数由
/// reasoningPreviewLen 控制），单段不再按长度单独折叠。最后一段显示流式光标。
///
/// 导出供单元测试直接验证「思考折叠预览字符数」设置（0=不折叠）。
export const ReasoningBlocks = memo(function ReasoningBlocks({
  reasoning,
  isStreaming,
  reasoningPreviewLen,
}: {
  reasoning: string;
  isStreaming: boolean;
  reasoningPreviewLen?: number;
}) {
  const blocks = useMemo(() => {
    return reasoning
      .split(/\n\n+/)
      .map((b) => b.trim())
      .filter((b) => b.length > 0);
  }, [reasoning]);

  // 预览长度为 0 表示永不折叠
  const noCollapse = reasoningPreviewLen === 0;
  const previewLen = reasoningPreviewLen ?? DEFAULT_REASONING_PREVIEW_LEN;
  // 整轮思考是否超长（决定完成态是否折叠整轮）
  const wholeLong = !noCollapse && reasoning.length > previewLen;
  // v1.0.387：流式期间同样尊重预览字符数。实时思考可能一次输出成千上万字，
  // 完整展开会把最新输出与任务过程挤出视口；超长时只保留最新的 previewLen 字符
  // （尾部 = 最新流出的内容），保证用户始终看到最新思考。previewLen=0 时不限。
  const streamingCapped = isStreaming && !noCollapse && reasoning.length > previewLen;

  // 整轮折叠开关：流式期间始终展开；完整思考过程结束且超长时折叠为整轮预览。
  const [collapsed, setCollapsed] = useState(false);
  useEffect(() => {
    if (!isStreaming && wholeLong) {
      setCollapsed(true);
    } else {
      setCollapsed(false);
    }
  }, [isStreaming, wholeLong, reasoningPreviewLen]);

  if (blocks.length === 0) return null;

  // 流式进行中且超出预览长度：只渲染最新的 previewLen 字符（尾部纯文本，
  // 与完成态折叠预览一致），顶部渐隐提示更早的实时思考已被收起；点击暂停跟随
  // 可滚动查看历史（完整思考在该轮结束后仍可展开）。previewLen=0 时不走此分支。
  if (streamingCapped) {
    const tail = stripEmptyLinkRefs(reasoning.slice(-previewLen));
    return (
      <div className="mb-2">
        <div className="reasoning-block border-l-2 border-accent/40 pl-2.5 py-1 text-xs text-text-secondary bg-surface-active/40 rounded-r-md">
          <div className="flex items-center gap-1 text-2xs font-medium text-text-tertiary select-none uppercase tracking-wide mb-0.5">
            <FiChevronRight className="w-3 h-3" />
            <span>思考过程</span>
            <span className="normal-case tracking-normal text-text-tertiary/80">
              · 实时输出中，仅显示最新 {previewLen} 字
            </span>
            <span className="streaming-cursor" />
          </div>
          <div className="relative leading-[1.6] whitespace-pre-wrap break-words">
            <div className="absolute inset-x-0 top-0 h-3 bg-gradient-to-b from-surface-active/90 to-transparent pointer-events-none" />
            {tail}
          </div>
        </div>
      </div>
    );
  }

  // 流式期间仅展示最近若干段：防止思考内容无限增长时全量渲染导致
  // 主线程冻结（DOM 爆炸死亡螺旋）。非流式完成态也设上限防止超长一次性渲染。
  const STREAMING_EXPANDED_BLOCKS = 3;
  const MAX_FINAL_BLOCKS = 500;
  const renderStartEffective = isStreaming
    ? Math.max(0, blocks.length - STREAMING_EXPANDED_BLOCKS)
    : Math.max(0, blocks.length - MAX_FINAL_BLOCKS);
  const visibleBlocks = blocks.slice(renderStartEffective);
  const showCursor = isStreaming && visibleBlocks.length > 0;

  // 完成态 + 超长 + 收起 → 整轮折叠为单一预览块（保留字符数由设置控制）
  if (!isStreaming && wholeLong && collapsed) {
    const previewText = stripEmptyLinkRefs(reasoning.slice(0, previewLen) + "…");
    return (
      <div className="mb-2">
        <div className="reasoning-block border-l-2 border-accent/40 rounded-r-md flex items-start gap-1">
          <button
            type="button"
            className="mt-[7px] text-text-tertiary hover:text-accent transition-colors shrink-0"
            onClick={() => setCollapsed(false)}
            aria-label="展开此思考过程"
          >
            <FiChevronRight className="w-3 h-3" />
          </button>
          <div className="flex-1 min-w-0 py-1 pr-1">
            <div className="text-2xs font-medium text-text-tertiary select-none uppercase tracking-wide mb-0.5">
              思考过程
            </div>
            <div className="whitespace-pre-wrap break-words text-text-secondary text-xs leading-[1.6]">
              {previewText}
            </div>
          </div>
        </div>
      </div>
    );
  }

  return (
    <div className="mb-2 space-y-1.5">
      <div className="flex items-center gap-1 text-2xs font-medium text-text-tertiary select-none uppercase tracking-wide">
        {!isStreaming && wholeLong ? (
          <button
            type="button"
            className="flex items-center gap-1 hover:text-accent transition-colors"
            onClick={() => setCollapsed(true)}
            aria-label="收起此思考过程"
          >
            <FiChevronDown className="w-3 h-3" />
            <span>思考过程</span>
          </button>
        ) : (
          <>
            <FiChevronRight className="w-3 h-3" />
            <span>思考过程</span>
          </>
        )}
      </div>
      {visibleBlocks.map((block, idx) => (
        <ReasoningBlock
          key={renderStartEffective + idx}
          block={block}
          showCursor={showCursor && idx === visibleBlocks.length - 1}
        />
      ))}
    </div>
  );
});
