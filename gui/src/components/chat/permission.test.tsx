import { describe, it, expect, vi } from "vitest";
import { render, screen, fireEvent } from "@testing-library/react";
import { PermissionApprovalCard } from "./permission";
import { I18nProvider } from "../../i18n";
import type { ChatDisplayItem } from "../../utils/chatTransformers";

type PermissionItem = Extract<ChatDisplayItem, { type: "permission" }>;

const makeItem = (
  tools: PermissionItem["tools"],
  id = "perm-1",
): PermissionItem => ({ type: "permission", tools, id });

const renderCard = (
  item: PermissionItem,
  onApproval = vi.fn(),
  isRunning = true,
) => {
  render(
    <I18nProvider>
      <PermissionApprovalCard
        item={item}
        isRunning={isRunning}
        onApproval={onApproval}
      />
    </I18nProvider>,
  );
  return onApproval;
};

describe("PermissionApprovalCard", () => {
  it("执行器判定解不开时，「允许」按钮禁用", () => {
    renderCard(
      makeItem([
        {
          tool_name: "run_command",
          reason: "命令包含危险操作",
          args: '{"command":"rm -rf /"}',
          can_grant: false,
          path_target: null,
        },
      ]),
    );

    expect(screen.getByText("允许")).toBeDisabled();
    expect(screen.getByText("加入白名单")).toBeDisabled();
    // 拒绝永远可用：用户总得能拒绝
    expect(screen.getByText("拒绝")).not.toBeDisabled();
  });

  it("执行器判定可放行时，「允许」按钮可用", () => {
    renderCard(
      makeItem([
        {
          tool_name: "read_file",
          reason: "工具 'read_file' 需要审批（权限规则要求确认）",
          args: '{"file_path":"E:/proj/a.rs"}',
          can_grant: true,
          path_target: null,
        },
      ]),
    );

    expect(screen.getByText("允许")).not.toBeDisabled();
  });

  it("有目标路径时按路径放行预填目录通配（不再从参数猜路径）", () => {
    const onApproval = renderCard(
      makeItem([
        {
          tool_name: "read_file",
          reason: "访问受保护文件被拒绝",
          args: '{"file_path":"E:/proj/.env"}',
          can_grant: false,
          path_target: "E:/proj/.env",
        },
      ]),
    );

    fireEvent.click(screen.getByText("加入白名单"));
    // 建议路径由后端给的权威目标路径推出（目录通配），不再从参数里猜 key
    const input = screen.getByPlaceholderText("E:/proj/**") as HTMLInputElement;
    expect(input).toBeInTheDocument();

    fireEvent.click(screen.getByText("确认加入白名单"));
    expect(onApproval).toHaveBeenCalledWith(true, false, "E:/proj/**", "perm-1");
  });

  it("没有目标路径时直接按工具名放行（不弹路径输入框）", () => {
    const onApproval = renderCard(
      makeItem([
        {
          tool_name: "read_file",
          reason: "工具 'read_file' 需要审批（权限规则要求确认）",
          args: '{"file_path":"E:/proj/a.rs"}',
          can_grant: true,
          path_target: null,
        },
      ]),
    );

    fireEvent.click(screen.getByText("加入白名单"));
    expect(onApproval).toHaveBeenCalledWith(true, true, undefined, "perm-1");
    expect(screen.queryByText("确认加入白名单")).toBeNull();
  });

  it("提交后不再重复提交（第二次点击不会再次上报决定）", () => {
    const onApproval = renderCard(
      makeItem([
        {
          tool_name: "read_file",
          reason: "需要审批",
          args: "{}",
          can_grant: true,
          path_target: null,
        },
      ]),
    );

    fireEvent.click(screen.getByText("允许"));
    expect(onApproval).toHaveBeenCalledTimes(1);
    expect(screen.getByText("已提交审批决定")).toBeInTheDocument();
    // 提交后按钮整体撤下：第二次点击没有入口，决定不会被上报两次
    expect(screen.queryByText("拒绝")).toBeNull();
    expect(screen.queryByText("允许")).toBeNull();
  });

  it("父组件标记已处理时按钮全部禁用", () => {
    const onApproval = vi.fn();
    render(
      <I18nProvider>
        <PermissionApprovalCard
          item={makeItem([
            {
              tool_name: "read_file",
              reason: "需要审批",
              args: "{}",
              can_grant: true,
              path_target: null,
            },
          ])}
          isRunning
          resolved
          onApproval={onApproval}
        />
      </I18nProvider>,
    );

    expect(screen.queryByText("允许")).toBeNull();
    expect(screen.getByText("已提交审批决定")).toBeInTheDocument();
  });
});
