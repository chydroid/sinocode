import { describe, it, expect } from "vitest";
import {
  preprocessMarkdown,
  isTaskSummaryContent,
  splitSummaryContent,
  stripSummaryMarkers,
  stripTaskStepMarkers,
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
});

describe("stripTaskStepMarkers", () => {
  it("移除 [task-step]/[/task-step]/[task-current N] 标记，保留标签文本", () => {
    const result = stripTaskStepMarkers(
      "[task-step]分析项目结构[/task-step][task-current 2]\n开始执行"
    );
    expect(result).toBe("分析项目结构\n开始执行");
  });
});

describe("preprocessMarkdown", () => {
  it("标题 ### 后无空格时补空格", () => {
    expect(preprocessMarkdown("###任务完成")).toBe("### 任务完成");
  });

  it("中文后紧跟编号项时补换行，避免列表项被上一行吞并", () => {
    expect(preprocessMarkdown("功能5. 测试验证")).toBe("功能\n5. 测试验证");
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
});
