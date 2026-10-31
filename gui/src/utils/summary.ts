/// 预处理 Markdown 内容：
/// - 标题 `###xxx` 无空格 → `### xxx`（CommonMark 要求 # 后必须有空格才识别为标题）
/// - 行首中文序号 "数字、" → 标准 Markdown 有序列表 "数字. "
/// - 行首 "数字." 后无空格 → 补空格
/// - 中文后紧跟编号项（如 "功能5. 测试验证"）→ 补换行，避免列表项被上一行吞并
/// - 中文后紧跟无序列表项（如 "迁移- PSR-4"）→ 补换行
/// - 行首孤立编号（如 "1" 或 "1." 独占一行）与下一行正文合并为有序列表项
/// 移除任务步骤声明标记，避免其在聊天正文中显示为原始文本（仅用于驱动任务进度条）。
/// 兼容：
/// - 成对 `[task-step]X[/task-step]` / `<task-step>X</task-step>`
/// - 无闭标签、以开标签作分隔的 `<task-step>A <task-step>B`（模型常把 `<task-step>` 当列表项前缀）
/// - `[task-current N]`（已完成的步骤数标记）
export function stripTaskStepMarkers(text: string): string {
  // 成对标签：保留标签内文本
  text = text.replace(
    /(?:\[task-step\]|<task-step>)([\s\S]*?)(?:\[\/task-step\]|<\/task-step>)/g,
    "$1"
  );
  // 残留的未配对开标签（分隔风格）与 [task-current N]：整体移除
  text = text.replace(
    /\[task-step\]|<task-step>|\[\/task-step\]|<\/task-step>|\[task-current \d+\]/g,
    ""
  );
  return text;
}

/// 判断一行是否属于 Markdown 表格（数据行 / 对齐分隔行）。
/// 表格行必须原样保留：任何「补换行/补空格」修复都会把单元格拦腰截断，
/// 打断 GFM 表格语法导致整表渲染错乱（用户报告的"表格是乱的"根因）。
function isTableLine(line: string): boolean {
  const t = line.trim();
  if (!t) return false;
  const pipeCount = t.split("|").length - 1;
  // 数据行：| 单元格 | 单元格 |（允许首尾省略一个 |）
  if ((t.startsWith("|") || t.endsWith("|")) && t.includes("|")) return true;
  // 对齐分隔行：--- | :---: | ---（无 | 时为 hr，不在此列）
  if (/^\|?[\s:|-]*-[\s:|-]*\|/.test(t) || (/^[\s:|-]*-[\s:|-]*$/.test(t) && t.includes("|"))) return true;
  // v1.0.478：松写表格行——模型常省略首尾 `|`（如 `名称 | 状态 | 备注`）。
  // 只要含 >=2 个 `|`（>=3 列）即判为表格行；两列松写（`名称 | 状态`）在
  // 无句子终止标点、无行内代码、各单元格非空且不过长时同样判为表格行。
  // 若不加此规则，下方的 CJK 补换行/补空格修复会把表格单元格拦腰截断，
  // 导致 GFM 表格解析失败、原始 `|` 源码外露（用户报告的"表格显示为原始源码"根因）。
  if (pipeCount >= 2) return true;
  if (pipeCount === 1 && !/[。！？]/.test(t) && !t.includes("`")) {
    const cells = t.split("|").map((c) => c.trim());
    if (cells.length === 2 && cells.every((c) => c.length > 0 && c.length <= 30)) return true;
  }
  return false;
}

/// 对一段（围栏外）文本做格式修复，表格行原样跳过
function preprocessSegment(seg: string): string {
  const lines = seg.split("\n").map((line) => {
    if (isTableLine(line)) return line;
    let l = line;
    l = l.replace(/^(#{1,6})(?!#)(?=\S)/, "$1 ");
    l = l.replace(/^(\d+)[、]/, "$1. ");
    l = l.replace(/^(\d+\.)(?! )/, "$1 ");
    l = l.replace(/([\u4e00-\u9fa5])(\d+\.\s)/g, "$1\n$2");
    // 点后无空格的黏连列表项：LLM 流式输出常把「图片5.提交表单后…」并进上一行，
    // 「点号后直接跟中文」说明是新列表项序号而非小数/版本号，补换行并补空格。
    // lookahead 限定点后紧跟中文，排除「价格1.5元」(数字)「版本2.0」(数字)「图5.A」(字母)。
    l = l.replace(/([\u4e00-\u9fa5])(\d+\.(?=[\u4e00-\u9fa5]))/g, "$1\n$2 ");
    l = l.replace(/([\u4e00-\u9fa5])(\d+、)/g, "$1\n$2");
    l = l.replace(/([\u4e00-\u9fa5])-\s/g, "$1\n- ");
    return l;
  });
  let out = lines.join("\n");
  // 行首孤立编号与下一行正文合并为有序列表项；下一行是表格行时不合并（会打断表格）
  out = out.replace(/^(\d+)\.?[ \t]*$\n(?!\s*\|)(?=\S)/gm, "$1. ");
  return out;
}

export function preprocessMarkdown(text: string): string {
  text = stripTaskStepMarkers(text);
  // 代码围栏感知：围栏内是合法代码/模型输出的原始内容，不做任何格式修复
  // （否则「中文1.」「中文、」等代码内容会被补换行破坏）。
  const parts = text.split("```");
  for (let i = 0; i < parts.length; i += 2) {
    parts[i] = preprocessSegment(parts[i]);
  }
  return parts.join("```");
}

/// 判断是否为「任务完成总结」：内容中出现 `<summary-start>` 或 `<interrupt-start>` 标志即判定为总结。
/// 兼容模型在标志前输出引导语（如「前三个阶段已全部完成。下面是项目总结：」）的情况，
/// 避免总结被误判为普通长消息而折叠。
export function isTaskSummaryContent(content: string): boolean {
  return (
    content.includes("<summary-start>") ||
    // 下划线方言（2026-10-22 会话实证：模型输出 <summary_start>/</summary_end>）
    content.includes("<summary_start>") ||
    content.includes("<interrupt-start>") ||
    content.includes("<interrupt_start>") ||
    // v1.0.476：模型偶尔不按提示词用 <summary-start>，而是输出裸 <summary> 标签
    // （2026-10-16 08:33 会话实证）。同样视为任务总结，渲染为总结卡片而非普通文本。
    content.includes("<summary>")
  );
}

/// 判断是否为「中断总结」：内容中出现 `<interrupt-start>` 标志即判定为中断。
/// 用于区分正常任务完成和用户手工中断，显示不同的标题。
export function isInterruptSummaryContent(content: string): boolean {
  return content.includes("<interrupt-start>") || content.includes("<interrupt_start>");
}

/// 将总结内容拆分为「引导语」与「总结正文」：
/// 引导语为 `<summary-start>` 或 `<interrupt-start>` 之前的文本（如「前三个阶段已全部完成。下面是项目总结：」），
/// 总结正文为标志之后的 Markdown。无引导语时 leadIn 为空字符串。
export function splitSummaryContent(content: string): { leadIn: string; body: string } {
  // 优先查找 <interrupt-start>，其次 <summary-start>，最后裸 <summary>。
  // 同时兼容下划线方言（<interrupt_start>/<summary_start>），取最早出现的标志。
  const firstIndex = (...needles: string[]): number => {
    let found = -1;
    for (const needle of needles) {
      const i = content.indexOf(needle);
      if (i >= 0 && (found < 0 || i < found)) found = i;
    }
    return found;
  };
  const interruptIdx = firstIndex("<interrupt-start>", "<interrupt_start>");
  let idx = interruptIdx >= 0
    ? interruptIdx
    : firstIndex("<summary-start>", "<summary_start>");
  if (idx < 0) idx = content.indexOf("<summary>");
  if (idx < 0) return { leadIn: "", body: content };
  return {
    leadIn: content.slice(0, idx).trim(),
    body: content.slice(idx),
  };
}

/// 剥离模型自造的「私有思考频道」块（`<system-reasoning>` / `<thinking>` / `<reasoning>`）。
///
/// 弱模型会模仿应用注入的 `<system-reminder>` 标记，把内部推演套上自造标签当正文输出
/// （实证会话 session_202610180812318700000 的两轮回复以 `<system-reasoning>…` 开头）。
/// 后端 v1.0.487 已在写历史与 InferenceComplete 事件前剥离，本函数覆盖两处后端管不到的地方：
/// 1. 流式阶段——token 逐字进入界面，此时推理块尚未闭合，按「持续到文末」整体隐藏，
///    用户不会先看到推理原文再看到答案；
/// 2. 旧会话重载——修复前落盘的 sessions/*.json 正文仍带标签，渲染时兜底剥离。
///
/// 代码围栏感知（与 stripJsLeakOutsideFence 同样按 ``` 奇偶切分）：讲解 JSX/提示词
/// 格式时围栏内的 `<thinking>` 是合法示例代码，原样保留。
function stripReasoningLeakBlocks(content: string): string {
  // 标签名后必须紧跟 `>` 或空白，避免误伤 `<thinkingNote>` 等同前缀标签
  const patterns = [
    /<system-reasoning(?=[\s>])[\s\S]*?(?:<\/system-reasoning[^>]*>|$)/gi,
    /<thinking(?=[\s>])[\s\S]*?(?:<\/thinking[^>]*>|$)/gi,
    /<reasoning(?=[\s>])[\s\S]*?(?:<\/reasoning[^>]*>|$)/gi,
  ];
  const parts = content.split("```");
  for (let i = 0; i < parts.length; i += 2) {
    // 奇数段为围栏内代码，保持原样
    let p = parts[i];
    for (const re of patterns) p = p.replace(re, "");
    parts[i] = p;
  }
  return parts.join("```").replace(/\n{3,}/g, "\n\n");
}

/// 移除 LLM 输出包裹总结内容的确定性标志标签，仅保留内部 Markdown
/// 兼容所有 summary/interrupt 标签变体：
/// - `<summary-start>`、`</summary-start>`、`<summary-end>`、`</summary-end>`
/// - `<interrupt-start>`、`</interrupt-start>`、`<interrupt-end>`、`</interrupt-end>`
/// 且无论标签出现在内容何处都剥离（模型可能在标签前残留引导语或多余内容）。
/// 同时兼容残缺的标签（流中断截断/模型退化缺 `>`），
/// 避免残缺标签残留显示在总结正文里。
/// v1.0.487：一并剥离模型自造的 `<system-reasoning>` 等私有思考频道块——本函数是
/// 所有 assistant 正文渲染路径（流式/完成/折叠首尾/重载）的统一出口，在此挂钩即全覆盖。
export function stripSummaryMarkers(content: string): string {
  return stripReasoningLeakBlocks(content)
    // 处理所有 summary/interrupt 标签（开始和结束，包括异常的关闭开始标签）。
    // [-_] 兼容下划线方言（2026-10-22 会话实证：<summary_start>/</summary_end>）。
    .replace(/<\/?(?:summary|interrupt)[-_](?:start|end)\s*>?\s*/g, "")
    // 处理可能的残缺标签（没有 > 结尾的情况）
    .replace(/<\/?(?:summary|interrupt)[-_](?:start|end)\s*/g, "")
    // v1.0.476：裸 <summary>/</summary>（模型把 <summary-start> 退化写成 <summary>）。
    // 注意正则要求标签名后立即闭合，不会误伤 <summary-start>/<summary-end>。
    .replace(/<\/?summary\s*>\s*/g, "")
    // v1.0.533：剥离模型工具调用协议残留 <function_results_placeholder/>（GLM 系模型
    // 把内部「函数结果占位」模板标签直接打进正文，实证 session_202610301112593100000
    // 三处泄露）。后端 task_completion 清洗链已同步剥离并切断进历史→被下一轮模仿的
    // 反馈环；此处覆盖旧会话重载与流式渲染两条后端管不到的路径。自闭合与残缺
    // （缺 `/`）变体一并处理；该标签在合法代码/文档中几乎不可能出现，不做围栏感知。
    .replace(/<function_results_placeholder\s*\/?\s*>\s*/g, "");
}

/// 移除总结正文**开头**的「任务完成」标题行（一级/多级 Markdown 标题、加粗、或裸文字行）。
/// 前端会在总结正文起始处统一渲染规范样式的「任务完成」标题，
/// 此处剥离模型自带的开头标题，避免重复。仅处理正文最开头的整行，不误伤正文内其它出现。
export function stripLeadingDoneHeading(content: string): string {
  return content
    .replace(
      /^\s*(?:#{1,6}\s*)?(?:\*{1,2})?\s*任务完成\s*(?:\*{1,2})?\s*[：:]?\s*[；;。!！.。 、\t]*\s*$/m,
      ""
    )
    // 兼容「任务完成，以下是…」这类嵌在引导句开头的（删除仅开头并列无碍，靠上面的整行匹配兜底）
    .replace(/^#{1,6}\s*\*{1,2}\s*任务完成\s*\*{1,2}\s*$/m, "");
}

/// 剥离 JS 内省泄漏 / 未插值模板占位符（与后端 strip_js_leak_refs 一致的代码围栏感知版）
///
/// mimo 等国产模型会把 `${...}` 占位符或 undefined/NaN/null/[object Object]
/// 直接打进正文（如「mod_rewrite 模块：SSH 执行：undefined」）。仅在代码围栏
/// （``` ``` ```）之外清洗，围栏内这些字面量可能是合法代码（`const x = undefined;`），
/// 保留原样不误伤。按围栏分隔符切分（奇偶切换里外），内联单/双反引号不参与判定，
/// 因此不会像按单反引号切分那样被 `` `${name}` `` 翻转奇偶而误删图表内代码。
function stripJsLeakOutsideFence(content: string): string {
  const parts = content.split("```");
  const out: string[] = new Array(parts.length);
  for (let i = 0; i < parts.length; i++) {
    let p = parts[i];
    if (i % 2 === 0) {
      // 围栏外：剥离泄漏；每次新建 /g 正则避免 lastIndex 共享副作用
      p = p
        .replace(/\$\{[^{}]*\}/g, "")
        .replace(/\bundefined\b/gi, "")
        .replace(/\bnull\b/gi, "")
        .replace(/\bNaN\b/g, "")
        .replace(/\[object\s+Object\]/gi, "");
    }
    out[i] = p;
  }
  return out.join("```");
}

/// 移除模型退化输出的"空链接引用"伪语法与对象替换字符（U+FFFC）。
///
/// mimo 等模型在正文中复读工具调用轨迹式语法：
///   `[](file_path:...)` / `[](intent:...)` / `[](offset:...)` /
///   `[](path:...)` / `[](pattern:...)` / `[](content:...)`
/// 这类链接**没有链接文本**（`[]` 直接跟 `(`），react-markdown 将其渲染为
/// 空 `<a href=""></a>`，浏览器以 U+FFFC（对象替换字符）占位，产生大量 `￼`。
///
/// 匹配策略（与后端 agent.rs::strip_empty_link_refs 保持一致）：
/// 1. `[](content:...,file_path:...,intent:...)` 组合引用：内容可能含 `)`（HTML 属性），
///    匹配到非 HTML 续行的 `)` 后跟换行/行尾/下一个引用为止；
/// 1b. content 简单引用（内部无 `)`），可能后跟同行文本（如 `[](content:abc) 完成`）；
/// 2. 其他闭合空链接 `[](file_path:...)` 等；
/// 2b. 单方括号闭合变体（v1.0.131 修复）：模型退化输出 `[pattern:xxx|yyy)`、
///    `[file_path:xxx)` 等仅含单个 `[` 的空链接伪语法（无 `](`），双括号正则匹配不到；
/// 3. 未闭合空链接（流中断截断，如 `[](path:csip-php/src/Core/Response`）匹配到行尾；
/// 3b. 单方括号未闭合变体 `[pattern:class TeacherController`（行尾）。
/// 绝不影响有文本的正常链接 `[文本](url)` 或图片 `![alt](url)`。
/// 同时移除 U+FFFC 隐式占位并折叠连续空行。
export function stripEmptyLinkRefs(content: string): string {
  let s = content
    // 1. content 组合引用（内容可能含 `)`，`(?!\n\s*<)` 排除多行 HTML 中被换行+标签分隔的 `)`）
    .replace(/\[\]\(content:[\s\S]*?\)(?!\n\s*<)(?=\n|$|\[\()/g, "")
    // 1b. content 简单引用（内部无 `)`，可能后跟同行文本）
    .replace(/\[\]\(content:[^)\n]*\)/g, "")
    // 2. 其他闭合空链接
    .replace(/\[\]\((?:file_path|intent|offset|path|pattern):[^)\n]*\)/g, "")
    // 2b. 单方括号闭合变体（v1.0.131）
    .replace(/\[(?:file_path|intent|offset|path|pattern|content):[^)\n]*\)/g, "")
    // 3. 未闭合空链接（流中断截断，匹配到行尾）
    .replace(/\[\]\([^)\n]*$/gm, "")
    // 3b. 单方括号未闭合变体（v1.0.131，匹配到行尾）
    .replace(/\[(?:file_path|intent|offset|path|pattern|content):[^)\n]*$/gm, "")
    // 移除 U+FFFC（对象替换字符，空锚点占位符）
  s = s.replace(/\uFFFC/g, "");
  // v1.0.136: 剥离 JS 内省泄漏 / 未插值模板占位符（与后端 strip_js_leak_refs
  // 保持一致的代码围栏感知：只清围栏外正文，围栏内合法代码不变）
  s = stripJsLeakOutsideFence(s);
  // 折叠 3 个及以上连续空行为 1 个空行，消除清洗后残留的大量空白
  s = s.replace(/\n{3,}/g, "\n\n");
  return s;
}

// =============================================================================
// 压缩摘要结构化解析：用 <read-files> / <modified-files> XML 标签块
// 让运行层把「已读文件」「已修改文件」从摘要正文中结构化分离，
// 前端由此避免重复读取/修改，并能在压缩卡片里分层展示。
// =============================================================================

export interface ParsedCompactionSummary {
  /** 正文（已剥离尾部文件清单块与 summary/interrupt 标记） */
  body: string;
  /** 已完整读取过的文件路径列表 */
  readFiles: string[];
  /** 已修改/创建/删除的文件路径列表 */
  modifiedFiles: string[];
}

const FILE_SECTION_RE =
  /<(read-files|modified-files)>\s*([\s\S]*?)\s*<\/\1>/g;
const TRAILING_FILE_SECTIONS_RE =
  /(?:\r?\n){2,}((?:[ \t]*<(?:read-files|modified-files)>[ \t]*\r?\n[\s\S]*?\r?\n[ \t]*<\/(?:read-files|modified-files)>[ \t]*(?:\r?\n)?)+)\s*$/;

export function parseCompactionSummary(summary: string): ParsedCompactionSummary {
  const readFiles: string[] = [];
  const modifiedFiles: string[] = [];
  const metadataMatch = summary.match(TRAILING_FILE_SECTIONS_RE);
  const metadataBlock = metadataMatch?.[1] ?? "";
  const body = metadataMatch?.index === undefined
    ? summary
    : summary.slice(0, metadataMatch.index);

  metadataBlock.replace(FILE_SECTION_RE, (_match, section: string, content: string) => {
    const files = content
      .split(/\r?\n/)
      .map(line => line.trim())
      .filter(Boolean);
    if (section === "read-files") readFiles.push(...files);
    else modifiedFiles.push(...files);
    return "";
  });

  return {
    body: stripSummaryMarkers(body).trim(),
    readFiles,
    modifiedFiles,
  };
}
