// =============================================================================
// SinoCode GUI - ChatPanel 子模块：ask_user 交互卡片
// =============================================================================

import { memo, useEffect, useState } from "react";
import { FiMessageSquare, FiCheck } from "react-icons/fi";
import { type AskUserDisplayItem } from "../../utils/chatTransformers";
import { useI18n } from "../../i18n";
import { MarkdownRenderer } from "../MarkdownRenderer";

/// ask_user 交互卡片：按 ask_kind 渲染不同输入 UI——
/// select=选项单选（默认），confirm=确认按钮，input=单行文本输入，editor=多行编辑。
/// 支持 submission_schema 结构化回填：提交字段化对象而非纯字符串（A3）。
export const AskUserCard = memo(function AskUserCard({
  item,
  answered,
  onAnswer,
}: {
  item: AskUserDisplayItem;
  isRunning: boolean;
  answered: boolean;
  onAnswer: (answer: string | Record<string, unknown>) => void;
}) {
  const { t } = useI18n();
  const [customOpen, setCustomOpen] = useState(false);
  const [customText, setCustomText] = useState("");
  const [textValue, setTextValue] = useState("");
  // R-v1.0.309: select/confirm 两阶段交互 state
  // phase="choose"：展示选项按钮，等待用户选中
  // phase="confirm"：展示已选中项 + 补充输入框 + 提交按钮
  const [phase, setPhase] = useState<"choose" | "confirm">("choose");
  const [pendingChoice, setPendingChoice] = useState<string | Record<string, unknown>>("");
  const [extraNote, setExtraNote] = useState("");
  // Agent 暂停等待输入时 isRunning 为 true，但按钮应可点击；
  // 仅已回答或出错时禁用
  const disabled = answered || item.status === "error";

  // timed 提问的客户端倒计时：由卡片持有的 deadline 驱动，而不是组件挂载时长，
  // 因此面板隐藏/重渲染不会让等待越过后端截止时间（对标 DSH 的 carrier 口径）。
  const [remainingSecs, setRemainingSecs] = useState<number | undefined>(undefined);
  useEffect(() => {
    if (item.deadlineMs === undefined || item.continued === true || answered) {
      setRemainingSecs(undefined);
      return;
    }
    const tick = () =>
      setRemainingSecs(Math.max(0, Math.ceil((item.deadlineMs! - Date.now()) / 1000)));
    tick();
    const timer = window.setInterval(tick, 1000);
    return () => window.clearInterval(timer);
  }, [item.deadlineMs, item.continued, answered]);

  // 倒计时归零或后端投影标记为 continued：问题已超时但依然可回答。
  const isContinued =
    item.continued === true || (item.deadlineMs !== undefined && remainingSecs === 0);

  const kind = item.kind ?? "select";
  const schemaEntries = item.submissionSchema
    ? Object.entries(item.submissionSchema).map(([key, label]) => ({ key, label: String(label) }))
    : [];

  // 是否启用"两阶段：选项→下一步补充→提交"
  // select（有 options）和 confirm 都走两阶段；input/editor 本身是单阶段输入，保持原样
  const useTwoPhase = (kind === "select" && item.options.length > 0) || kind === "confirm";

  // 两阶段：用户点击 select 选项按钮，先记录选择进入 confirm 阶段
  const handleSelectOption = (opt: string) => {
    const isCustom = /其它|其他|other/i.test(opt);
    if (isCustom) {
      setCustomOpen(true);
      return;
    }
    setPendingChoice(opt);
    setPhase("confirm");
  };

  // 两阶段：用户点击 confirm 的"确认"/"取消"按钮，先记录选择进入 confirm 阶段
  const handleConfirmChoice = (choice: string | Record<string, unknown>) => {
    setPendingChoice(choice);
    setPhase("confirm");
  };

  // 两阶段：用户点击"返回重选"
  const handleBackToChoose = () => {
    setPhase("choose");
    setPendingChoice("");
    setExtraNote("");
  };

  // 两阶段：统一拼 answer（纯文本 / schema 结构化对象）
  const buildTwoPhaseAnswer = (
    choice: string | Record<string, unknown>,
    note: string,
  ): string | Record<string, unknown> => {
    const trimmedNote = note.trim();
    // 结构化 schema 单字段（非 field 前缀）：返回对象 { [key]: choice, note?: note }
    if (schemaEntries.length === 1 && !schemaEntries[0].key.startsWith("field")) {
      const base =
        typeof choice === "string"
          ? { [schemaEntries[0].key]: choice.trim() }
          : (choice as Record<string, unknown>);
      if (trimmedNote) {
        return { ...base, note: trimmedNote };
      }
      return base;
    }
    // 多字段 schema / 非 schema：纯文本拼接
    const choiceText = typeof choice === "string" ? choice.trim() : JSON.stringify(choice);
    if (trimmedNote) {
      return `${choiceText}\n${t("chat.ask_user.note_label")}：${trimmedNote}`;
    }
    return choiceText;
  };

  const submitTwoPhase = (skipNote = false) => {
    const finalNote = skipNote ? "" : extraNote;
    if (!pendingChoice || (typeof pendingChoice === "string" && !pendingChoice.trim())) return;
    onAnswer(buildTwoPhaseAnswer(pendingChoice, finalNote));
  };

  const buildStructuredFromText = (text: string): string | Record<string, unknown> => {
    const value = text.trim();
    if (schemaEntries.length === 1 && !schemaEntries[0].key.startsWith("field")) {
      return { [schemaEntries[0].key]: value };
    }
    return value;
  };

  const submitCustom = () => {
    const text = customText.trim();
    if (!text) return;
    onAnswer(buildStructuredFromText(text));
  };

  const submitText = () => {
    const text = textValue.trim();
    if (!text) return;
    onAnswer(buildStructuredFromText(text));
  };

  const headerLabel = kind === "confirm" ? "chat.ask_user.title" : "chat.ask_user.title";

  return (
    <div className="flex flex-col items-start fade-in">
      <div className="my-1 border rounded-xl bg-surface-active/50 border-accent/20 max-w-[90%] min-w-[280px]">
        <div className="flex items-center gap-2 px-3 py-2 text-xs border-b border-border/60">
          <FiMessageSquare className="w-3.5 h-3.5 text-accent shrink-0" />
          <span className="text-text-secondary font-medium">{t(headerLabel)}</span>
          {item.status === "running" && (
            <span className="text-warning subtle-pulse">{t("chat.tool.running")}</span>
          )}
          {item.status === "error" && <span className="text-error">{t("chat.tool.error")}</span>}
          {item.deadlineMs !== undefined && !isContinued && !answered && remainingSecs !== undefined && (
            <span className="text-warning" title={t("chat.ask_user.timed_hint", { seconds: item.timeoutSecs ?? 0 })}>
              {t("chat.ask_user.countdown", { seconds: remainingSecs })}
            </span>
          )}
          {isContinued && !answered && (
            <span className="text-text-muted" title={t("chat.ask_user.timed_hint", { seconds: item.timeoutSecs ?? 0 })}>
              {t("chat.ask_user.continued")}
            </span>
          )}
          {item.timeoutSecs !== undefined && item.timeoutSecs > 0 && item.deadlineMs === undefined && !isContinued && (
            <span className="text-text-muted" title={t("chat.ask_user.timed_hint", { seconds: item.timeoutSecs })}>
              {t("chat.ask_user.timed_badge", { seconds: item.timeoutSecs })}
            </span>
          )}
        </div>
        <div className="px-3 py-2.5">
          <div className="text-base text-text mb-2 leading-relaxed prose-sm"><MarkdownRenderer content={item.question || t("chat.ask_user.empty_question")} preprocess /></div>

          {/* confirm + select：两阶段交互，phase 驱动 */}
          {useTwoPhase && phase === "choose" && (
            <>
              {/* confirm：确认/取消 —— 进入 confirm 阶段而非直接提交 */}
              {kind === "confirm" && (
                <div className="flex items-center gap-2">
                  <button
                    type="button"
                    disabled={disabled}
                    onClick={() => handleConfirmChoice(
                      schemaEntries.length > 0
                        ? Object.fromEntries(schemaEntries.map((s) => [s.key, "是"]))
                        : "确认"
                    )}
                    className="px-3 py-1.5 text-xs bg-accent text-white rounded hover:bg-accent/90 disabled:opacity-50 disabled:cursor-not-allowed transition-colors"
                  >
                    {t("chat.ask_user.confirm")}
                  </button>
                  <button
                    type="button"
                    disabled={disabled}
                    onClick={() => handleConfirmChoice(
                      schemaEntries.length > 0
                        ? Object.fromEntries(schemaEntries.map((s) => [s.key, "否"]))
                        : "取消"
                    )}
                    className="px-3 py-1.5 text-xs border border-border bg-surface rounded hover:bg-surface-hover disabled:opacity-50 disabled:cursor-not-allowed transition-colors"
                  >
                    {t("chat.ask_user.cancel")}
                  </button>
                </div>
              )}

              {/* select：选项按钮 + 其它自定义输入（默认） */}
              {kind === "select" && item.options.length > 0 && (
                <div className="flex flex-col gap-1.5">
                  {item.options.map((opt, i) => (
                    <button
                      key={i}
                      type="button"
                      disabled={disabled}
                      onClick={() => handleSelectOption(opt)}
                      className="text-left text-xs px-3 py-1.5 rounded border border-border bg-surface hover:border-accent/50 hover:bg-surface-hover disabled:opacity-50 disabled:cursor-not-allowed transition-colors"
                    >
                      {opt}
                    </button>
                  ))}
                  {customOpen && (
                    <div className="flex items-center gap-1.5 mt-1">
                      <input
                        autoFocus
                        value={customText}
                        onChange={(e) => setCustomText(e.target.value)}
                        onKeyDown={(e) => {
                          if (e.key === "Enter") submitCustom();
                        }}
                        placeholder={t("chat.ask_user.custom_placeholder")}
                        className="flex-1 min-w-0 text-xs px-2 py-1.5 rounded border border-accent/40 bg-surface text-text focus:outline-none focus:border-accent"
                      />
                      <button
                        type="button"
                        onClick={submitCustom}
                        disabled={!customText.trim()}
                        className="shrink-0 px-2.5 py-1.5 text-xs bg-accent text-white rounded hover:bg-accent/90 disabled:opacity-50 transition-colors"
                      >
                        {t("chat.ask_user.submit")}
                      </button>
                    </div>
                  )}
                </div>
              )}
            </>
          )}

          {/* confirm 阶段：已选中项高亮 + 补充输入 + 提交/返回 */}
          {useTwoPhase && phase === "confirm" && (
            <div className="flex flex-col gap-2">
              {/* 已选中项高亮 */}
              <div className="flex items-center gap-1.5">
                <span className="text-2xs text-text-secondary">{t("chat.ask_user.selected")}</span>
                <span className="text-xs px-2 py-0.5 rounded bg-accent/15 text-accent border border-accent/30 font-medium">
                  {typeof pendingChoice === "string"
                    ? pendingChoice
                    : JSON.stringify(pendingChoice)}
                </span>
              </div>

              {/* 补充内容 textarea */}
              <div className="flex flex-col gap-1">
                <label className="text-2xs text-text-secondary">
                  {t("chat.ask_user.note_optional")}
                </label>
                <textarea
                  autoFocus
                  value={extraNote}
                  onChange={(e) => setExtraNote(e.target.value)}
                  rows={3}
                  placeholder={t("chat.ask_user.note_placeholder")}
                  className="w-full text-xs px-2 py-1.5 rounded border border-accent/40 bg-surface text-text focus:outline-none focus:border-accent resize-y"
                />
              </div>

              {/* 提交按钮行 */}
              <div className="flex items-center justify-between gap-2">
                <button
                  type="button"
                  disabled={disabled}
                  onClick={handleBackToChoose}
                  className="px-2.5 py-1.5 text-xs text-text-secondary hover:text-text disabled:opacity-50 transition-colors"
                >
                  {t("chat.ask_user.back")}
                </button>
                <div className="flex items-center gap-1.5">
                  <button
                    type="button"
                    disabled={disabled}
                    onClick={() => submitTwoPhase(true)}
                    className="px-3 py-1.5 text-xs border border-border bg-surface rounded hover:bg-surface-hover disabled:opacity-50 disabled:cursor-not-allowed transition-colors"
                  >
                    {t("chat.ask_user.submit_without_note")}
                  </button>
                  <button
                    type="button"
                    disabled={disabled}
                    onClick={() => submitTwoPhase(false)}
                    className="px-3 py-1.5 text-xs bg-accent text-white rounded hover:bg-accent/90 disabled:opacity-50 disabled:cursor-not-allowed transition-colors"
                  >
                    {t("chat.ask_user.submit")}
                  </button>
                </div>
              </div>
            </div>
          )}

          {/* input：单行文本输入 */}
          {kind === "input" && (
            <div className="flex items-center gap-1.5">
              <input
                autoFocus
                value={textValue}
                onChange={(e) => setTextValue(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter") submitText();
                }}
                placeholder={item.placeholder || t("chat.ask_user.custom_placeholder")}
                className="flex-1 min-w-0 text-xs px-2 py-1.5 rounded border border-accent/40 bg-surface text-text focus:outline-none focus:border-accent"
              />
              <button
                type="button"
                onClick={submitText}
                disabled={!textValue.trim()}
                className="shrink-0 px-2.5 py-1.5 text-xs bg-accent text-white rounded hover:bg-accent/90 disabled:opacity-50 transition-colors"
              >
                {t("chat.ask_user.submit")}
              </button>
            </div>
          )}

          {/* editor：多行编辑 */}
          {kind === "editor" && (
            <div className="flex flex-col gap-1.5">
              <textarea
                autoFocus
                value={textValue}
                onChange={(e) => setTextValue(e.target.value)}
                rows={4}
                placeholder={item.placeholder || t("chat.ask_user.editor_placeholder")}
                className="w-full text-xs px-2 py-1.5 rounded border border-accent/40 bg-surface text-text focus:outline-none focus:border-accent resize-y"
              />
              <div className="flex justify-end">
                <button
                  type="button"
                  onClick={submitText}
                  disabled={!textValue.trim()}
                  className="shrink-0 px-3 py-1.5 text-xs bg-accent text-white rounded hover:bg-accent/90 disabled:opacity-50 transition-colors"
                >
                  {t("chat.ask_user.submit")}
                </button>
              </div>
            </div>
          )}

          {/* 无可用输入方式（select 但无 options）兜底 */}
          {kind === "select" && item.options.length === 0 && (
            <p className="text-xs text-text-tertiary">{t("chat.ask_user.no_options")}</p>
          )}

          {answered && (
            <p className="mt-2 text-xs text-success flex items-center gap-1">
              <FiCheck className="w-3 h-3" /> {t("chat.ask_user.answered")}
            </p>
          )}
        </div>
      </div>
    </div>
  );
});
