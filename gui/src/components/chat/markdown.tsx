// =============================================================================
// SinoCode GUI - ChatPanel 子模块：思考过程与 Markdown 渲染
// =============================================================================

import { memo, useMemo } from "react";
import { FiChevronDown, FiChevronRight } from "react-icons/fi";
import { MarkdownRenderer } from "../MarkdownRenderer";
import { stripEmptyLinkRefs } from "../../utils/summary";
import { useI18nOptional } from "../../i18n";

/// 预处理 Markdown 内容（实现见 ../utils/summary）
export const MarkdownContent = memo(({ content }: { content: string }) => (
  <MarkdownRenderer content={content} preprocess enableSkillInstall />
));

/// 默认思考过程段落折叠预览长度（字符数）
export const DEFAULT_REASONING_PREVIEW_LEN = 150;

/// 单个思考段落：内容用 MarkdownRenderer 渲染（支持思考里的列表/代码块/伪代码等），
/// 但不启 enableSkillInstall（思考里不会有 skill:// 链接）。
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
    return (
      <div className="reasoning-block border-l-2 border-accent/40 pl-2.5 py-1 text-sm text-text-secondary bg-surface-active/40 rounded-r-md">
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

/// 思考过程渲染：与 TUI 同源的两级控制。
///
/// 1. 全局（隐藏/显示，Ctrl+T 或 `/thoughts`）：由父级通过 hidden 传入。隐藏时：
///    - 未结束（isStreaming）→ 连标题一起隐藏（TUI 只保留实时「思考中」状态行）；
///    - 已结束 → 只显示一行折叠占位（字数 + 点击展开 + Ctrl+T 提示），
///      不渲染任何思考正文；
///    - 隐藏态下若该条被鼠标点击单独展开（expanded），则该条显示完整思考，
///      标题行提示「点击标题收起」，点击即收起。
/// 2. 展开态按段落拆分，流式期间仅展示最近若干段（DOM 安全防冻结），
///    完成态最多展示 MAX_FINAL_BLOCKS 段；超长流式尾部由 reasoningPreviewLen
///    控制（realtime 只保留最新 N 字，previewLen=0 时不限）。
///
/// 导出供单元测试直接验证「思考折叠预览字符数」设置（0=不折叠）。
export const ReasoningBlocks = memo(function ReasoningBlocks({
  reasoning,
  isStreaming,
  reasoningPreviewLen,
  hidden = false,
  expanded = false,
  onToggleExpand,
}: {
  reasoning: string;
  isStreaming: boolean;
  reasoningPreviewLen?: number;
  /// 全局隐藏思考（Ctrl+T / `/thoughts`；只影响展示，模型照常推理）
  hidden?: boolean;
  /// 全局隐藏时，该条是否被鼠标点击单独展开
  expanded?: boolean;
  /// 鼠标点击折叠占位行 / 已展开标题行：切换该条单独展开状态
  onToggleExpand?: () => void;
}) {
  const { t } = useI18nOptional();
  const blocks = useMemo(() => {
    return reasoning
      .split(/\n\n+/)
      .map((b) => b.trim())
      .filter((b) => b.length > 0);
  }, [reasoning]);

  // 占位行字数口径与 TUI 一致：非空白字符数
  const placeholderChars = useMemo(
    () => (reasoning.match(/\S/g) ?? []).length,
    [reasoning],
  );

  // 预览长度为 0 表示永不折叠
  const noCollapse = reasoningPreviewLen === 0;
  const previewLen = reasoningPreviewLen ?? DEFAULT_REASONING_PREVIEW_LEN;
  // 流式期间尊重预览字符数：实时思考可能一次输出成千上万字，完整展开会把最新
  // 输出与任务过程挤出视口；超长时只保留最新的 previewLen 字符串（尾部 = 最新流出的
  // 内容），保证用户始终看到最新思考。previewLen=0 时不限。
  const streamingCapped = isStreaming && !noCollapse && reasoning.length > previewLen;

  const headerLabel = t("chat.reasoning.header");

  if (blocks.length === 0) return null;

  if (hidden) {
    // 流式进行中被全局折叠：实时区留「思考中」状态行（Footer），不画思考标题/正文
    if (isStreaming) return null;
    // 全局折叠 + 点开单条（仅完成态）
    if (expanded) {
      return (
        <div className="mb-2 space-y-1.5">
          <div className="flex items-center gap-1 text-2xs font-medium text-text-tertiary select-none uppercase tracking-wide">
            <button
              type="button"
              className="flex items-center gap-1 hover:text-accent transition-colors"
              onClick={onToggleExpand}
              aria-label={t("chat.reasoning.collapse")}
              aria-expanded={true}
              title={t("chat.reasoning.expandedItem")}
            >
              <FiChevronDown className="w-3 h-3" />
              <span>{headerLabel}</span>
            </button>
            <span className="normal-case tracking-normal text-text-tertiary/80">
              · {t("chat.reasoning.expandedItem")}
            </span>
          </div>
          {blocks.map((block, idx) => (
            <ReasoningBlock key={idx} block={block} showCursor={false} />
          ))}
        </div>
      );
    }
    // 全局折叠：只画一行占位，正文一行不画；整行可点击展开这一条
    return (
      <div className="mb-2">
        <button
          type="button"
          className="reasoning-block w-full text-left border-l-2 border-accent/40 rounded-r-md flex items-center gap-1 px-2.5 py-1 text-sm text-text-tertiary hover:text-accent bg-surface-active/40 transition-colors"
          onClick={onToggleExpand}
          aria-label={t("chat.reasoning.expand")}
          aria-expanded={false}
          title={t("chat.reasoning.collapsed", { chars: placeholderChars })}
        >
          <FiChevronRight className="w-3 h-3 shrink-0" />
          <span>{t("chat.reasoning.collapsed", { chars: placeholderChars })}</span>
        </button>
      </div>
    );
  }

  if (streamingCapped) {
    const tail = stripEmptyLinkRefs(reasoning.slice(-previewLen));
    return (
      <div className="mb-2">
        <div className="reasoning-block border-l-2 border-accent/40 pl-2.5 py-1 text-sm text-text-secondary bg-surface-active/40 rounded-r-md">
          <div className="flex items-center gap-1 text-2xs font-medium text-text-tertiary select-none uppercase tracking-wide mb-0.5">
            <FiChevronRight className="w-3 h-3" />
            <span>{headerLabel}</span>
            <span className="normal-case tracking-normal text-text-tertiary/80">
              · {t("chat.reasoning.streaming", { len: previewLen })}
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

  return (
    <div className="mb-2 space-y-1.5">
      <div className="flex items-center gap-1 text-2xs font-medium text-text-tertiary select-none uppercase tracking-wide">
        <FiChevronDown className="w-3 h-3" />
        <span>{headerLabel}</span>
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
