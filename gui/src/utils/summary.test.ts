import { describe, it, expect } from "vitest";
import {
  preprocessMarkdown,
  isTaskSummaryContent,
  splitSummaryContent,
  stripSummaryMarkers,
  stripTaskStepMarkers,
  stripEmptyLinkRefs,
} from "./summary";

describe("isTaskSummaryContent", () => {
  it("内容以 <summary-start> 开头时判定为总结", () => {
    expect(isTaskSummaryContent("<summary-start>\n## 任务完成\n</summary-end>")).toBe(true);
  });

  it("内容中间出现 <summary-start>（模型先输出引导语）时判定为总结", () => {
    const content = "前三个阶段已全部完成。下面是项目总结：\n\n<summary-start>\n\n## 任务完成\n</summary-end>";
    expect(isTaskSummaryContent(content)).toBe(true);
  });

  it("无 <summary-start> 标志的普通消息不判定为总结", () => {
    expect(isTaskSummaryContent("## 任务完成\n已完成")).toBe(false);
    expect(isTaskSummaryContent("这是普通正文")).toBe(false);
  });

  it("兼容下划线方言 <summary_start>（2026-10-22 会话实证）", () => {
    expect(isTaskSummaryContent("<summary_start>\n任务完成\n</summary_end>")).toBe(true);
  });
});

describe("splitSummaryContent", () => {
  it("无引导语时 leadIn 为空、body 为完整内容", () => {
    const { leadIn, body } = splitSummaryContent("<summary-start>\n## 任务完成\n</summary-end>");
    expect(leadIn).toBe("");
    expect(body).toBe("<summary-start>\n## 任务完成\n</summary-end>");
  });

  it("有引导语时拆分为引导语与正文", () => {
    const content = "前三个阶段已全部完成。下面是项目总结：\n\n<summary-start>\n\n## 任务完成\n</summary-end>";
    const { leadIn, body } = splitSummaryContent(content);
    expect(leadIn).toBe("前三个阶段已全部完成。下面是项目总结：");
    expect(body).toBe("<summary-start>\n\n## 任务完成\n</summary-end>");
  });

  it("无标志时 leadIn 为空、body 为原内容", () => {
    const { leadIn, body } = splitSummaryContent("普通正文");
    expect(leadIn).toBe("");
    expect(body).toBe("普通正文");
  });

  it("兼容下划线方言，leadIn 与 body 按 <summary_start> 切分", () => {
    const content = "引导语\n\n<summary_start>\n\n已读取两项目顶层结构。\n\n</summary_end>\n\n";
    const { leadIn, body } = splitSummaryContent(content);
    expect(leadIn).toBe("引导语");
    expect(body.startsWith("<summary_start>")).toBe(true);
  });
});

describe("stripSummaryMarkers", () => {
  it("剥离开头与结尾的标志", () => {
    const result = stripSummaryMarkers("<summary-start>\n## 任务完成\n</summary-end>");
    expect(result).toBe("## 任务完成\n");
  });

  it("剥离内容中间的标志（兼容引导语场景）", () => {
    const content = "前三个阶段已全部完成。下面是项目总结：\n\n<summary-start>\n\n## 任务完成\n</summary-end>";
    const result = stripSummaryMarkers(content);
    expect(result).toContain("前三个阶段已全部完成。下面是项目总结：");
    expect(result).not.toContain("<summary-start>");
    expect(result).not.toContain("</summary-end>");
    expect(result).toContain("## 任务完成");
  });

  it("兼容省略结束斜杠的 </summary-end> 写法", () => {
    const result = stripSummaryMarkers("<summary-start>\n## 任务完成\n<summary-end>");
    expect(result).toBe("## 任务完成\n");
  });

  it("兼容残缺的 </summary-end（缺 >，流中断截断/模型退化）", () => {
    const result = stripSummaryMarkers("<summary-start>\n## 任务完成\n结论 已完成\n</summary-end");
    expect(result).toBe("## 任务完成\n结论 已完成\n");
    expect(result).not.toContain("</summary-end");
  });

  it("剥离下划线方言 <summary_start>/</summary_end>（2026-10-22 会话实证）", () => {
    const result = stripSummaryMarkers(
      "<summary_start>\n\n已读取两项目顶层结构。\n\n</summary_end>\n\n"
    );
    expect(result.trim()).toBe("已读取两项目顶层结构。");
    expect(result).not.toContain("summary_start");
    expect(result).not.toContain("summary_end");
  });

  it("剥离残缺的下划线闭合标签（缺 >）", () => {
    const result = stripSummaryMarkers("<summary_start>\n正文\n</summary_end");
    expect(result).not.toContain("summary_start");
    expect(result).not.toContain("summary_end");
    expect(result).toContain("正文");
  });
});

// v1.0.487：模型自造的私有思考频道块（<system-reasoning>/<thinking>/<reasoning>）
// 实证会话 session_202610180812318700000 两轮回复以 <system-reasoning>…</system-reasoning>
// 开头，正文与推理原文一起显示给用户。后端已在写历史/发事件前剥离，这里覆盖流式阶段
// 与旧会话重载两条后端管不到的渲染路径。
describe("stripSummaryMarkers 剥离自造推理块", () => {
  it("剥离成对 <system-reasoning> 块，保留其后的任务总结", () => {
    const content =
      "<system-reasoning>\n验证完成：tag v1.0.486 工具栏首个图标是 FiSidebar。\n</system-reasoning>\n\n" +
      "<summary-start>\n## 发布完成：v1.0.486\n已上传 NSIS 安装包。\n</summary-end>";
    const result = stripSummaryMarkers(content);
    expect(result).not.toContain("system-reasoning");
    expect(result).not.toContain("FiSidebar");
    expect(result).toContain("发布完成：v1.0.486");
  });

  it("流式阶段未闭合的推理块按持续到文末隐藏（用户不会先看到推理原文）", () => {
    const partial = "<system-reasoning>\n先确认 CHANGELOG 顶部有没有 1.0.486 标题，然后再…";
    expect(stripSummaryMarkers(partial).trim()).toBe("");
  });

  it("剥离同族的 <thinking> 与 <reasoning>", () => {
    expect(stripSummaryMarkers("<thinking>Precheck done: master branch.</thinking>\n预检通过")).toContain(
      "预检通过"
    );
    expect(stripSummaryMarkers("<thinking>Precheck done: master branch.</thinking>\n预检通过")).not.toContain(
      "Precheck"
    );
    expect(stripSummaryMarkers("<reasoning>内部权衡</reasoning>结论：可以发布")).toBe("结论：可以发布");
  });

  it("大小写不敏感，且不误伤同前缀标签与围栏内示例代码", () => {
    expect(stripSummaryMarkers("<SYSTEM-REASONING>暗中推演</SYSTEM-REASONING>正文").trim()).toBe("正文");
    expect(stripSummaryMarkers("<thinkingNote>这是正常内容</thinkingNote>")).toContain(
      "thinkingNote"
    );
    const explained = "提示词常用写法：\n\n```\n<thinking>模型内部推理</thinking>\n```\n\n以上是用法说明。";
    expect(stripSummaryMarkers(explained)).toContain("<thinking>模型内部推理</thinking>");
  });
});

describe("stripTaskStepMarkers", () => {
  it("移除 [task-step]/[/task-step]/[task-current N] 标记，保留标签文本", () => {
    const result = stripTaskStepMarkers(
      "[task-step]分析项目结构[/task-step][task-current 2]\n开始执行"
    );
    expect(result).toBe("分析项目结构\n开始执行");
  });

  it("移除无闭标签的尖括号分隔风格 <task-step>A <task-step>B（模型常见输出）", () => {
    const result = stripTaskStepMarkers(
      "理解，先把思路缕一下。<task-step>分析全库所有表字段 <task-step>生成字段改小写SQL <task-step>测试验证"
    );
    expect(result).toBe(
      "理解，先把思路缕一下。分析全库所有表字段 生成字段改小写SQL 测试验证"
    );
  });

  it("移除成对尖括号 <task-step>X</task-step> 标记", () => {
    const result = stripTaskStepMarkers("<task-step>步骤一</task-step>\n<task-step>步骤二</task-step>");
    expect(result).toBe("步骤一\n步骤二");
  });

  it("preprocessMarkdown 一并移除 task-step 标记", () => {
    const result = preprocessMarkdown(
      "<task-step>分析数据库字段 <task-step>生成SQL\n开始执行"
    );
    expect(result).toBe("分析数据库字段 生成SQL\n开始执行");
  });
});

describe("stripEmptyLinkRefs", () => {
  it("移除模型复读的空链接引用伪语法（file_path/intent/offset/path/pattern/content）", () => {
    const input = [
      "让我检查高级试题清理功能：",
      "",
      "[](file_path:csip-php/src/Controllers/Admin/QuizController.php)",
      "",
      "[](intent:检查高级清理功能)",
      "",
      "[](offset:215)",
      "",
      "[](path:csip-php/src/Views)",
      "",
      "[](pattern:import|导入|Excel)",
      "",
      "[](content:<h3>教师管理</h3>\\n<p>内容</p>)",
      "",
      "完成",
    ].join("\n");
    const result = stripEmptyLinkRefs(input);
    expect(result).not.toContain("[](file_path:");
    expect(result).not.toContain("[](intent:");
    expect(result).not.toContain("[](offset:");
    expect(result).not.toContain("[](path:");
    expect(result).not.toContain("[](pattern:");
    expect(result).not.toContain("[](content:");
    expect(result).toContain("让我检查高级试题清理功能");
    expect(result).toContain("完成");
  });

  it("保留有文本的正常链接与图片", () => {
    const input = "正常链接[点击这里](https://example.com) 图片![alt](https://example.com/img.png)";
    const result = stripEmptyLinkRefs(input);
    expect(result).toBe(input);
  });

  it("移除 U+FFFC 对象替换字符（空锚点占位符）", () => {
    const input = "文本\uFFFC\uFFFC应被移除";
    const result = stripEmptyLinkRefs(input);
    expect(result).not.toContain("\uFFFC");
    expect(result).toContain("文本应被移除");
  });

  it("折叠 3 个及以上连续空行", () => {
    const input = "第一行\n\n\n\n\n第二行";
    const result = stripEmptyLinkRefs(input);
    expect(result).toBe("第一行\n\n第二行");
  });

  it("移除单方括号闭合变体 [pattern:xxx|yyy)（v1.0.131）", () => {
    const input = [
      "让我继续检查代码质量：",
      "",
      "[pattern:TeacherController|advanced-clean|backupList)",
      "[pattern:advanced-clean|教师管理)",
      "[pattern:stuScoreBak)",
      "",
      "完成",
    ].join("\n");
    const result = stripEmptyLinkRefs(input);
    expect(result).not.toContain("[pattern:");
    expect(result).toContain("让我继续检查代码质量");
    expect(result).toContain("完成");
  });

  it("移除单方括号未闭合变体 [pattern:class TeacherController（行尾）", () => {
    const input = "让我检查关键功能：\n[pattern:class TeacherController\n[file_path:csip-php/src/Core/Response\n完成";
    const result = stripEmptyLinkRefs(input);
    expect(result).not.toContain("[pattern:class TeacherController");
    expect(result).not.toContain("[file_path:csip-php/src/Core/Response");
    expect(result).toContain("让我检查关键功能");
    expect(result).toContain("完成");
  });

  it("保留有文本的方括号内容（非空链接伪语法）", () => {
    const input = "参考 [pattern 说明](https://example.com) 与 [配置项](doc)";
    const result = stripEmptyLinkRefs(input);
    expect(result).toBe(input);
  });

  it("剥离 JS 内省泄漏/未插值占位符（v1.0.136 修复根因，对应聊天记录 undefined 场景）", () => {
    const input = concatMarkdown(
      "伪静态规则：宝塔面板 → 网站设置 → 伪静态 → 选择 thinkphp 或自定义。",
      "mod_rewrite 模块：SSH 执行：undefined",
      "参数值=${replace_token}",
      "请检查以上配置后告诉我具体是哪个链接404，我帮你排查。"
    );
    const result = stripEmptyLinkRefs(input);
    expect(result).not.toContain("SSH 执行：undefined");
    expect(result).not.toContain("参数值=${replace_token}");
    expect(result).toContain("伪静态规则");
    expect(result).toContain("mod_rewrite 模块：SSH 执行：");
    expect(result).toContain("请检查以上配置后告诉我");
  });

  it("JS 泄漏清洗为代码围栏感知：围栏内合法代码不被误删（与后端 strip_js_leak_refs 一致）", () => {
    const input =
      "排查脚本如下：\n```js\nconst foo = undefined;\nconst s = `${name}`;\n```\n正文残留一个 undefined。";
    const result = stripEmptyLinkRefs(input);
    expect(result).toContain("const foo = undefined;");
    expect(result).toContain("const s = `${name}`;");
    // 围栏外的独立 undefined 被删除
    expect(result).not.toContain("残留一个 undefined");
    expect(result).toContain("排查脚本如下");
  });
});

function concatMarkdown(...lines: string[]): string {
  return lines.join("\n");
}

describe("preprocessMarkdown", () => {
  it("标题 ### 后无空格时补空格", () => {
    expect(preprocessMarkdown("###任务完成")).toBe("### 任务完成");
  });

  it("中文后紧跟编号项时补换行，避免列表项被上一行吞并", () => {
    expect(preprocessMarkdown("功能5. 测试验证")).toBe("功能\n5. 测试验证");
  });

  it("中文后紧跟「数字.」且点后无空格时也补换行+补空格（修复图片5.提交黏连）", () => {
    expect(preprocessMarkdown("点击\"清除\"可移除已上传的图片5.提交表单后图片路径保存到数据库")).toBe(
      "点击\"清除\"可移除已上传的图片\n5. 提交表单后图片路径保存到数据库"
    );
  });

  it("中文后「数字.」后跟数字（小数/版本号）时不误断", () => {
    expect(preprocessMarkdown("价格1.5元")).toBe("价格1.5元");
    expect(preprocessMarkdown("版本2.0发布")).toBe("版本2.0发布");
  });

  it("中文后「数字.」后跟字母时不误断", () => {
    expect(preprocessMarkdown("图5.A所示")).toBe("图5.A所示");
  });

  it("行首中文序号「数字、」转为标准有序列表", () => {
    expect(preprocessMarkdown("1、分析项目结构")).toBe("1. 分析项目结构");
  });

  it("行首「数字.」后无空格时补空格", () => {
    expect(preprocessMarkdown("1.分析项目结构")).toBe("1. 分析项目结构");
  });

  it("行首孤立编号与下一行正文合并为有序列表项", () => {
    const input = "1\n配置数据库连接：编辑 config/app.php 中的 db 配置\n2\nWeb服务器指向 public/ 目录";
    const result = preprocessMarkdown(input);
    expect(result).toBe(
      "1. 配置数据库连接：编辑 config/app.php 中的 db 配置\n2. Web服务器指向 public/ 目录"
    );
  });

  it("行首孤立编号带点号时也与下一行正文合并", () => {
    expect(preprocessMarkdown("1.\n配置数据库连接")).toBe("1. 配置数据库连接");
  });

  it("孤立编号后跟空行时不合并（避免误伤）", () => {
    expect(preprocessMarkdown("1\n\n配置数据库连接")).toBe("1\n\n配置数据库连接");
  });

  it("表格行内的中文序号/黏连列表项不做补换行（表格语法保护）", () => {
    const input = [
      "## 任务完成",
      "",
      "| 步骤 | 内容 | 状态 |",
      "| --- | --- | --- |",
      "| 1、分析项目 | 完成结构梳理 | ✅ |",
      "| 功能2.实现 | 模块1、核心逻辑 | ✅ |",
      "| 描述- 补充 | 数据 - 说明 | ✅ |",
    ].join("\n");
    expect(preprocessMarkdown(input)).toBe(input);
  });

  it("表格行内「中文.数字」黏连补换行不破坏表格（v1.0.196 表格渲染修复回归）", () => {
    const input = "| 模块1.核心 | 完成重构 |";
    expect(preprocessMarkdown(input)).toBe("| 模块1.核心 | 完成重构 |");
  });

  // v1.0.478：实测事故（2026-10-16 20:26 会话）——模型总结里的表格行省略了首尾 `|`，
  // 旧 isTableLine 只认「首或尾带 |」，于是「中文.数字」「中文- 」补换行规则把单元格
  // 拦腰截断，GFM 表格解析失败、原始 `|` 源码外露（用户反馈"表格是乱的/未格式化"）。
  it("松写表格行（省略首尾 |）不做任何补换行（v1.0.478 表格源码外露修复）", () => {
    const input = [
      "名称 | 状态 | 备注",
      "--- | --- | ---",
      "功能5.实现 | 模块1、核心 | ✅ 完成",
      "描述- 补充 | 数据 - 说明 | ✅ 完成",
    ].join("\n");
    expect(preprocessMarkdown(input)).toBe(input);
  });

  it("两列松写表格行同样受保护（v1.0.478）", () => {
    const input = "功能5.实现 | 已完成";
    expect(preprocessMarkdown(input)).toBe(input);
  });

  it("代码围栏内的中文序号/黏连列表项不做格式修复（围栏保护）", () => {
    const input = "```text\n1、第一行\n功能5. 测试验证\n中文- 列表\n```";
    expect(preprocessMarkdown(input)).toBe(input);
  });

  it("表格外的中文黏连列表项仍正常修复", () => {
    const input = "功能5. 测试验证";
    expect(preprocessMarkdown(input)).toBe("功能\n5. 测试验证");
  });
});
