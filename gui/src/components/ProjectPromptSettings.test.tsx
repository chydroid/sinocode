import { describe, expect, it, beforeEach, vi } from "vitest";
import { render, screen, fireEvent, waitFor } from "@testing-library/react";
import { invoke } from "@tauri-apps/api/core";
import ProjectPromptSettings from "./ProjectPromptSettings";
import { I18nProvider } from "../i18n";
import { mockInvoke } from "../test/setup";
import type { ProjectPrompt } from "../types";

const PROMPT: ProjectPrompt = {
  fileName: "SINOCODE.local.md",
  path: "/workspace/demo/SINOCODE.local.md",
  content: "# 项目规则\n使用 pnpm",
  exists: true,
};

describe("项目提示词设置", () => {
  beforeEach(() => {
    mockInvoke((cmd) => {
      if (cmd === "get_config") return Promise.resolve({ language: "zh-CN" });
      if (cmd === "project_prompt_load") return Promise.resolve(PROMPT);
      if (cmd === "project_prompt_save") return Promise.resolve(PROMPT);
      return Promise.resolve(undefined);
    });
  });

  it("加载当前项目的提示词与文件名", async () => {
    render(
      <I18nProvider>
        <ProjectPromptSettings projectRoot="/workspace/demo" />
      </I18nProvider>
    );

    const textarea = (await screen.findByLabelText("项目提示词")) as HTMLTextAreaElement;
    await waitFor(() => expect(textarea.value).toBe(PROMPT.content));
    expect(screen.getByText("SINOCODE.local.md")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /保存/ })).toBeDisabled();
  });

  it("修改后保存并把内容写回后端", async () => {
    render(
      <I18nProvider>
        <ProjectPromptSettings projectRoot="/workspace/demo" />
      </I18nProvider>
    );

    const textarea = (await screen.findByLabelText("项目提示词")) as HTMLTextAreaElement;
    await waitFor(() => expect(textarea.value).toBe(PROMPT.content));

    fireEvent.change(textarea, { target: { value: "# 新规则" } });
    expect(screen.getByText("有未保存的修改")).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: /保存/ }));

    await waitFor(() => {
      expect(invoke).toHaveBeenCalledWith("project_prompt_save", {
        projectRoot: "/workspace/demo",
        content: "# 新规则",
      });
    });
    await waitFor(() => expect(screen.getByText("已保存，新消息生效")).toBeInTheDocument());
  });

  it("留空保存会请求删除提示词", async () => {
    mockInvoke((cmd, args) => {
      if (cmd === "get_config") return Promise.resolve({ language: "zh-CN" });
      if (cmd === "project_prompt_load") return Promise.resolve(PROMPT);
      if (cmd === "project_prompt_save") {
        expect(args).toEqual({ projectRoot: "/workspace/demo", content: "" });
        return Promise.resolve({ ...PROMPT, content: "", exists: false });
      }
      return Promise.resolve(undefined);
    });

    render(
      <I18nProvider>
        <ProjectPromptSettings projectRoot="/workspace/demo" />
      </I18nProvider>
    );

    const textarea = (await screen.findByLabelText("项目提示词")) as HTMLTextAreaElement;
    await waitFor(() => expect(textarea.value).toBe(PROMPT.content));
    fireEvent.change(textarea, { target: { value: "" } });
    fireEvent.click(screen.getByRole("button", { name: /保存/ }));

    await waitFor(() => expect(vi.mocked(invoke)).toHaveBeenCalledWith("project_prompt_save", {
      projectRoot: "/workspace/demo",
      content: "",
    }));
    expect(screen.getByText(/尚未创建/)).toBeInTheDocument();
  });
});
