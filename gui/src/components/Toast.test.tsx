import { describe, it, expect, beforeEach, afterEach } from "vitest";
import { render, screen, act, fireEvent } from "@testing-library/react";
import {
  ToastContainer,
  toast,
  toastApi,
  toastWithAction,
  TOAST_DURATION,
  clearToastHistory,
  getToastHistory,
  setToastTaskProgress,
} from "./Toast";
import { resetChatAreaTopForTest, setChatAreaTop } from "../utils/chatAnchor";

describe("Toast", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    clearToastHistory();
    setToastTaskProgress(null);
    resetChatAreaTopForTest();
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it("toast() 调用后渲染对应消息", () => {
    render(<ToastContainer />);
    act(() => {
      toast("success", "操作成功");
    });
    expect(screen.getByText("操作成功")).toBeInTheDocument();
  });

  it("不同类型渲染对应图标", () => {
    const { container } = render(<ToastContainer />);
    act(() => {
      toast("error", "失败提示");
    });
    // error 类型渲染 SVG 图标，关闭按钮也是 SVG
    expect(container.querySelectorAll("svg").length).toBeGreaterThanOrEqual(2);
    expect(screen.getByText("失败提示")).toBeInTheDocument();
  });

  it("duration 后自动消失", () => {
    render(<ToastContainer />);
    act(() => {
      toast("info", "短暂提示", 1000);
    });
    expect(screen.getByText("短暂提示")).toBeInTheDocument();
    act(() => {
      vi.advanceTimersByTime(1100);
    });
    expect(screen.queryByText("短暂提示")).not.toBeInTheDocument();
  });

  it("多 toast 堆叠同时显示", () => {
    render(<ToastContainer />);
    act(() => {
      toast("info", "第一条");
      toast("success", "第二条");
      toast("error", "第三条");
    });
    expect(screen.getByText("第一条")).toBeInTheDocument();
    expect(screen.getByText("第二条")).toBeInTheDocument();
    expect(screen.getByText("第三条")).toBeInTheDocument();
  });

  it("不同 variant 渲染不同图标", () => {
    const { container } = render(<ToastContainer />);
    act(() => {
      toast("info", "信息消息");
    });
    // info 类型渲染 SVG 图标
    expect(screen.getByText("信息消息")).toBeInTheDocument();
    expect(container.querySelectorAll("svg").length).toBeGreaterThanOrEqual(1);

    act(() => {
      toast("success", "成功消息");
    });
    expect(screen.getByText("成功消息")).toBeInTheDocument();
    // success 图标（额外 SVG）
    expect(container.querySelectorAll("svg").length).toBeGreaterThanOrEqual(2);
  });

  it("warning 类型渲染图标", () => {
    const { container } = render(<ToastContainer />);
    act(() => {
      toast("warning", "警告消息");
    });
    expect(container.querySelectorAll("svg").length).toBeGreaterThanOrEqual(1);
    expect(screen.getByText("警告消息")).toBeInTheDocument();
  });

  it("info 类型渲染图标", () => {
    const { container } = render(<ToastContainer />);
    act(() => {
      toast("info", "信息消息");
    });
    expect(container.querySelectorAll("svg").length).toBeGreaterThanOrEqual(1);
  });

  it("长 duration 的 toast 在 advanceTimersByTime 不足时不消失", () => {
    render(<ToastContainer />);
    act(() => {
      toast("info", "长存活消息", 5000);
    });
    expect(screen.getByText("长存活消息")).toBeInTheDocument();
    act(() => {
      vi.advanceTimersByTime(4000); // 未到 5000ms
    });
    expect(screen.getByText("长存活消息")).toBeInTheDocument();
    act(() => {
      vi.advanceTimersByTime(1500); // 总计 5500ms > 5000ms
    });
    expect(screen.queryByText("长存活消息")).not.toBeInTheDocument();
  });

  // ── v1.0.429：默认时长整体 +50% ──
  //
  // 用户反馈「错误提示看不清就消失」。这条测试的价值不在于「4500 对不对」，
  // 而在于**锁死档位之间的相对关系**：错误类必须比信息类留得久，
  // 需要用户去处理的必须比默认错误更久。将来若有人把某个数字改回去，
  // 这里会立刻变红。
  it("默认时长整体上调：各档位关系固定", () => {
    // 分档语义：brief < normal < action < extended < persistent
    expect(TOAST_DURATION.brief).toBeLessThan(TOAST_DURATION.normal);
    expect(TOAST_DURATION.normal).toBeLessThan(TOAST_DURATION.action);
    expect(TOAST_DURATION.action).toBeLessThan(TOAST_DURATION.extended);
    expect(TOAST_DURATION.extended).toBeLessThan(TOAST_DURATION.persistent);

    // 相对 1.0.428 的原值（3000/4000/5000/6000/8000）恰好 +50%
    expect(TOAST_DURATION.brief).toBe(4500);
    expect(TOAST_DURATION.normal).toBe(6000);
    expect(TOAST_DURATION.action).toBe(7500);
    expect(TOAST_DURATION.extended).toBe(9000);
    expect(TOAST_DURATION.persistent).toBe(12000);
  });

  it("错误提示未显式传 duration 时用 normal 档（6000ms），而非旧值 4000ms", () => {
    render(<ToastContainer />);
    act(() => {
      toastApi.error("出错了");
    });
    // 旧默认 4000ms 时，此刻（4500ms）消息应已消失
    act(() => {
      vi.advanceTimersByTime(TOAST_DURATION.brief);
    });
    expect(screen.getByText("出错了")).toBeInTheDocument();

    act(() => {
      vi.advanceTimersByTime(TOAST_DURATION.normal - TOAST_DURATION.brief);
    });
    expect(screen.queryByText("出错了")).not.toBeInTheDocument();
  });

  it("信息类用 brief 档，比错误类先消失", () => {
    render(<ToastContainer />);
    act(() => {
      toastApi.success("已保存");
      toastApi.error("出错了");
    });
    act(() => {
      vi.advanceTimersByTime(TOAST_DURATION.brief + 1);
    });
    expect(screen.queryByText("已保存")).not.toBeInTheDocument();
    expect(screen.getByText("出错了")).toBeInTheDocument();
  });

  // ── 提示记录（帮助 → 提示记录）──

  it("所有 toast 都会写入历史，最新一条在最前", () => {
    act(() => {
      toast("info", "第一条提示");
      toast("error", "第二条提示");
    });

    const history = getToastHistory();
    expect(history).toHaveLength(2);
    expect(history[0].message).toBe("第二条提示");
    expect(history[0].type).toBe("error");
    expect(typeof history[0].createdAt).toBe("number");
    expect(history[1].message).toBe("第一条提示");
  });

  it("带操作按钮的 toast 也会记录，并保留按钮文案", () => {
    act(() => {
      toastWithAction("warning", "需要处理", {
        label: "去设置",
        onClick: () => {},
      });
    });

    const [record] = getToastHistory();
    expect(record.message).toBe("需要处理");
    expect(record.action?.label).toBe("去设置");
  });

  it("toast 消失后历史仍然保留", () => {
    render(<ToastContainer />);
    act(() => {
      toast("success", "稍后消失", 1000);
    });
    act(() => {
      vi.advanceTimersByTime(1100);
    });
    expect(screen.queryByText("稍后消失")).not.toBeInTheDocument();
    expect(getToastHistory().some((r) => r.message === "稍后消失")).toBe(true);
  });

  it("清空提示记录后历史为空", () => {
    act(() => {
      toast("info", "待清空");
    });
    expect(getToastHistory()).toHaveLength(1);
    act(() => {
      clearToastHistory();
    });
    expect(getToastHistory()).toHaveLength(0);
  });

  // ── 任务进度（右上角提示区）──

  it("右上角展示任务进度与最新已完成条目", () => {
    render(<ToastContainer />);
    act(() => {
      setToastTaskProgress({
        steps: ["读取文件", "修改代码", "运行测试"],
        current: 2,
        running: true,
      });
    });

    const card = screen.getByTestId("toast-task-progress");
    expect(card).toHaveTextContent("2/3");
    expect(card).not.toHaveTextContent("步已完成");
    expect(card).toHaveTextContent("执行中");
    // 只展示最新一条已完成条目，避免整份清单把提示区撑满
    expect(card).toHaveTextContent("修改代码");
    expect(card).not.toHaveTextContent("读取文件");
    // 未完成条目不在提示区展开
    expect(card).not.toHaveTextContent("运行测试");
  });

  it("任务结束后显示已结束，进度更新为最新完成数", () => {
    render(<ToastContainer />);
    act(() => {
      setToastTaskProgress({
        steps: ["步骤一", "步骤二"],
        current: 1,
        running: true,
      });
    });
    act(() => {
      setToastTaskProgress({
        steps: ["步骤一", "步骤二"],
        current: 2,
        running: false,
      });
    });

    const card = screen.getByTestId("toast-task-progress");
    expect(card).toHaveTextContent("2/2");
    expect(card).not.toHaveTextContent("步已完成");
    expect(card).not.toHaveTextContent("已结束");
    expect(card).toHaveTextContent("步骤二");
  });

  it("可手动隐藏任务进度，进度再次更新时重新出现", () => {
    render(<ToastContainer />);
    act(() => {
      setToastTaskProgress({
        steps: ["步骤一", "步骤二"],
        current: 1,
        running: true,
      });
    });
    fireEvent.click(screen.getByLabelText("隐藏任务进度"));
    expect(screen.queryByTestId("toast-task-progress")).not.toBeInTheDocument();

    act(() => {
      setToastTaskProgress({
        steps: ["步骤一", "步骤二"],
        current: 2,
        running: true,
      });
    });
    expect(screen.getByTestId("toast-task-progress")).toHaveTextContent("2/2");
    expect(screen.getByTestId("toast-task-progress")).toHaveTextContent("执行中");
  });

  it("任务步骤清空后不再展示进度卡片", () => {
    render(<ToastContainer />);
    act(() => {
      setToastTaskProgress({
        steps: ["步骤一"],
        current: 0,
        running: true,
      });
    });
    expect(screen.getByTestId("toast-task-progress")).toHaveTextContent("0/1");

    act(() => {
      setToastTaskProgress({ steps: [], current: 0, running: false });
    });
    expect(screen.queryByTestId("toast-task-progress")).not.toBeInTheDocument();
  });

  it("悬停任务进度 toast 展开完整步骤清单，移出 100ms 后向上收缩收起", () => {
    render(<ToastContainer />);
    act(() => {
      setToastTaskProgress({
        steps: ["读取文件", "修改代码", "运行测试"],
        current: 2,
        running: true,
      });
    });

    const region = screen.getByTestId("toast-task-progress-region");
    // 默认不展开完整清单
    expect(screen.queryByTestId("task-steps-list")).not.toBeInTheDocument();

    // 悬停 toast 条：停留满 100ms 才展开完整步骤（hover-intent），文本可选中复制
    fireEvent.mouseEnter(region);
    act(() => {
      vi.advanceTimersByTime(100);
    });
    const list = screen.getByTestId("task-steps-list");
    expect(list).toHaveTextContent("读取文件");
    expect(list).toHaveTextContent("修改代码");
    expect(list).toHaveTextContent("运行测试");
    // 展开方向：从顶边向下展开（纵向），不再复用横向的 slide-in
    const expandedPanel = list.parentElement;
    expect(expandedPanel?.className).toContain("animate-expand-down");
    expect(expandedPanel?.className).toContain("origin-top");
    expect(expandedPanel?.className).not.toContain("animate-slide-in");

    // 移出后 100ms 延迟内仍完整显示（重新进入可取消收起）
    fireEvent.mouseLeave(region);
    act(() => {
      vi.advanceTimersByTime(99);
    });
    expect(screen.queryByTestId("task-steps-list")).toBeInTheDocument();

    // 满 100ms：进入向上收缩的收起动画（100ms），清单还在 DOM 里
    act(() => {
      vi.advanceTimersByTime(1);
    });
    const closingList = screen.getByTestId("task-steps-list");
    expect(closingList.parentElement?.className).toContain("animate-collapse-up");
    expect(closingList.parentElement?.className).toContain("origin-top");

    // 动画播完（再 100ms）才真正卸载
    act(() => {
      vi.advanceTimersByTime(99);
    });
    expect(screen.queryByTestId("task-steps-list")).toBeInTheDocument();
    act(() => {
      vi.advanceTimersByTime(1);
    });
    expect(screen.queryByTestId("task-steps-list")).not.toBeInTheDocument();
  });

  it("悬停不足 100ms 不展开（鼠标路过/想点关闭按钮时不弹整份清单）", () => {
    render(<ToastContainer />);
    act(() => {
      setToastTaskProgress({
        steps: ["读取文件", "修改代码", "运行测试"],
        current: 1,
        running: true,
      });
    });

    const region = screen.getByTestId("toast-task-progress-region");
    fireEvent.mouseEnter(region);
    // 99ms 时还不该展开
    act(() => {
      vi.advanceTimersByTime(99);
    });
    expect(screen.queryByTestId("task-steps-list")).not.toBeInTheDocument();

    // 未满就移出：待展开必须被撤销，之后即使时间过去也一次都不出现
    fireEvent.mouseLeave(region);
    act(() => {
      vi.advanceTimersByTime(2000);
    });
    expect(screen.queryByTestId("task-steps-list")).not.toBeInTheDocument();
  });

  it("展开后收起等待期内重新进入，不需要再等 100ms", () => {
    // 已展开的状态下移进移出（例如在清单里选文字）应保持展开，不该重新计入延迟
    render(<ToastContainer />);
    act(() => {
      setToastTaskProgress({
        steps: ["步骤一", "步骤二"],
        current: 1,
        running: false,
      });
    });

    const region = screen.getByTestId("toast-task-progress-region");
    fireEvent.mouseEnter(region);
    act(() => {
      vi.advanceTimersByTime(100);
    });
    expect(screen.getByTestId("task-steps-list")).toBeInTheDocument();

    fireEvent.mouseLeave(region);
    act(() => {
      vi.advanceTimersByTime(50);
    });
    // 重新进入：取消隐藏定时器，且无需再等展开延迟（立刻仍可见）
    fireEvent.mouseEnter(region);
    expect(screen.getByTestId("task-steps-list")).toBeInTheDocument();
    act(() => {
      vi.advanceTimersByTime(300);
    });
    expect(screen.getByTestId("task-steps-list")).toBeInTheDocument();
  });

  it("移出后 100ms 内重新进入会取消收起", () => {
    render(<ToastContainer />);
    act(() => {
      setToastTaskProgress({
        steps: ["步骤一", "步骤二"],
        current: 1,
        running: false,
      });
    });

    const region = screen.getByTestId("toast-task-progress-region");
    fireEvent.mouseEnter(region);
    act(() => {
      vi.advanceTimersByTime(100);
    });
    expect(screen.getByTestId("task-steps-list")).toBeInTheDocument();

    fireEvent.mouseLeave(region);
    act(() => {
      vi.advanceTimersByTime(50);
    });
    // 重新进入：取消待执行的隐藏定时器
    fireEvent.mouseEnter(region);
    act(() => {
      vi.advanceTimersByTime(300);
    });
    expect(screen.getByTestId("task-steps-list")).toBeInTheDocument();
  });

  it("收起动画进行中重新进入：撤销卸载，清单恢复完整显示", () => {
    render(<ToastContainer />);
    act(() => {
      setToastTaskProgress({
        steps: ["步骤一", "步骤二"],
        current: 1,
        running: false,
      });
    });

    const region = screen.getByTestId("toast-task-progress-region");
    fireEvent.mouseEnter(region);
    act(() => {
      vi.advanceTimersByTime(100);
    });
    expect(screen.getByTestId("task-steps-list")).toBeInTheDocument();

    // 移出满 100ms：进入收起动画
    fireEvent.mouseLeave(region);
    act(() => {
      vi.advanceTimersByTime(100);
    });
    expect(
      screen.getByTestId("task-steps-list").parentElement?.className,
    ).toContain("animate-collapse-up");

    // 动画中途重新进入：收起动画被撤销，清单不会在之后被卸载
    fireEvent.mouseEnter(region);
    expect(
      screen.getByTestId("task-steps-list").parentElement?.className,
    ).not.toContain("animate-collapse-up");
    act(() => {
      vi.advanceTimersByTime(500);
    });
    expect(screen.getByTestId("task-steps-list")).toBeInTheDocument();
  });

  // ── TODO 条的位置与图层（用户反馈：位置跑高 / 打开仪表盘后被压住）──

  it("TODO 条顶边贴齐聊天内容区上边缘，不会高过它", () => {
    resetChatAreaTopForTest();
    render(<ToastContainer />);
    act(() => {
      setToastTaskProgress({ steps: ["第一步", "第二步"], current: 1, running: true });
      // ChatPanel 实测：标题栏 44 + 标签行 34 + 对话名行 44 = 122
      setChatAreaTop(122);
    });

    const region = screen.getByTestId("toast-task-progress-region");
    // 容器钉在标题栏下方 48px；卡片偏移必须正好是 122 - 48 = 74px，
    // 这样卡片顶边（48 + 74 = 122）才是聊天区上边缘。
    expect(region.style.marginTop).toBe("74px");
  });

  it("锚点变高（如出现回放进度条）时卡片跟着下移，不留旧值", () => {
    resetChatAreaTopForTest();
    render(<ToastContainer />);
    act(() => {
      setToastTaskProgress({ steps: ["第一步"], current: 0, running: true });
      setChatAreaTop(162);
    });
    expect(screen.getByTestId("toast-task-progress-region").style.marginTop).toBe("114px");

    act(() => {
      setChatAreaTop(122);
    });
    expect(screen.getByTestId("toast-task-progress-region").style.marginTop).toBe("74px");
  });

  it("锚点缺失时退回 96px（与 v1.0.517 行为一致，不做惊喜式跳动）", () => {
    resetChatAreaTopForTest();
    render(<ToastContainer />);
    act(() => {
      setToastTaskProgress({ steps: ["第一步"], current: 0, running: true });
    });
    // 96 - 48 = 48
    expect(screen.getByTestId("toast-task-progress-region").style.marginTop).toBe("48px");
  });

  it("TODO 条单独占一层，层级高于标题栏下拉菜单与面板弹层", () => {
    render(<ToastContainer />);
    act(() => {
      setToastTaskProgress({ steps: ["第一步"], current: 0, running: true });
    });
    // 标题栏「工具 / 帮助」菜单与右侧面板弹层都是 z-[60]，卡片必须在其上，
    // 否则菜单展开时会被卡片压住（v1.0.529 的回归）。
    const layer = screen.getByTestId("toast-task-progress").parentElement?.parentElement;
    expect(layer?.className).toContain("z-[80]");
  });

  // ── 当前目标（固定显示在清单最下一行，与正常步骤用分隔线分开）──

  const goalSnapshot = {
    description: "修复主循环缺陷并发布新版本",
    criteria: ["测试全部通过", "新版本已发布"],
    evaluations: [
      { index: 0, met: true, reason: "workspace 测试绿" },
      null,
    ] as Array<{ index: number; met: boolean; reason: string } | null>,
    completed: false,
    phase: "active" as const,
    blockedReason: null,
  };

  it("目标固定显示在清单最下一行，与正常步骤用分隔线分开", () => {
    render(<ToastContainer />);
    act(() => {
      setToastTaskProgress({
        steps: ["步骤一", "步骤二"],
        current: 1,
        running: true,
        goal: goalSnapshot,
      });
    });
    const region = screen.getByTestId("toast-task-progress-region");
    fireEvent.mouseEnter(region);
    act(() => {
      vi.advanceTimersByTime(100);
    });
    const list = screen.getByTestId("task-steps-list");
    const goalRow = screen.getByTestId("task-goal-row");
    // 分隔线：border-t；且目标行是清单最后一个子节点
    expect(goalRow.className).toContain("border-t");
    expect(list.lastElementChild).toBe(goalRow);
    expect(goalRow).toHaveTextContent("修复主循环缺陷并发布新版本");
  });

  it("criteria 达成态在目标行内（group-hover 显示），未评估项不显示假勾选", () => {
    render(<ToastContainer />);
    act(() => {
      setToastTaskProgress({
        steps: ["步骤一"],
        current: 0,
        running: true,
        goal: goalSnapshot,
      });
    });
    fireEvent.mouseEnter(screen.getByTestId("toast-task-progress-region"));
    act(() => {
      vi.advanceTimersByTime(100);
    });
    const goalRow = screen.getByTestId("task-goal-row");
    expect(goalRow.className).toContain("group");
    const criteria = screen.getByTestId("task-goal-criteria");
    // hover 才可见（jsdom 不算 CSS，这里断言 hover 门控类存在）
    expect(criteria.className).toContain("hidden");
    expect(criteria.className).toContain("group-hover:block");
    expect(criteria).toHaveTextContent("已达成");
    expect(criteria).toHaveTextContent("测试全部通过");
    expect(criteria).toHaveTextContent("workspace 测试绿");
    expect(criteria).toHaveTextContent("未评估");
    expect(criteria).toHaveTextContent("新版本已发布");
    expect(criteria).not.toHaveTextContent("未达成");
  });

  it("仅目标无步骤时也显示卡片（目标行不带分隔线）", () => {
    render(<ToastContainer />);
    act(() => {
      setToastTaskProgress({
        steps: [],
        current: 0,
        running: true,
        goal: goalSnapshot,
      });
    });
    const card = screen.getByTestId("toast-task-progress");
    expect(card).toHaveTextContent("修复主循环缺陷并发布新版本");
    expect(card).not.toHaveTextContent("0/0");
    fireEvent.mouseEnter(screen.getByTestId("toast-task-progress-region"));
    act(() => {
      vi.advanceTimersByTime(100);
    });
    const goalRow = screen.getByTestId("task-goal-row");
    expect(goalRow.className).not.toContain("border-t");
  });

  it("目标清除后卡片随之消失（steps 也为空时）", () => {
    render(<ToastContainer />);
    act(() => {
      setToastTaskProgress({
        steps: [],
        current: 0,
        running: false,
        goal: goalSnapshot,
      });
    });
    expect(screen.getByTestId("toast-task-progress")).toBeInTheDocument();
    act(() => {
      setToastTaskProgress({ steps: [], current: 0, running: false, goal: null });
    });
    expect(screen.queryByTestId("toast-task-progress")).not.toBeInTheDocument();
  });

  it("steps 全部完成但目标未完成时不显示已完成", () => {
    render(<ToastContainer />);
    act(() => {
      setToastTaskProgress({
        steps: ["步骤一"],
        current: 1,
        running: false,
        goal: goalSnapshot,
      });
    });
    expect(screen.getByTestId("toast-task-progress")).not.toHaveTextContent("已完成");
    act(() => {
      setToastTaskProgress({
        steps: ["步骤一"],
        current: 1,
        running: false,
        goal: { ...goalSnapshot, completed: true },
      });
    });
    expect(screen.getByTestId("toast-task-progress")).toHaveTextContent("已完成");
  });

  it("paused/blocked 相位显示对应徽标，受阻原因进 title", () => {
    render(<ToastContainer />);
    act(() => {
      setToastTaskProgress({
        steps: [],
        current: 0,
        running: false,
        goal: { ...goalSnapshot, phase: "paused" },
      });
    });
    fireEvent.mouseEnter(screen.getByTestId("toast-task-progress-region"));
    act(() => {
      vi.advanceTimersByTime(100);
    });
    expect(screen.getByTestId("task-goal-phase")).toHaveTextContent("已暂停");
    act(() => {
      setToastTaskProgress({
        steps: [],
        current: 0,
        running: false,
        goal: {
          ...goalSnapshot,
          phase: "blocked",
          blockedReason: { code: "round-limit", message: "自动续轮达到上限" },
        },
      });
    });
    const badge = screen.getByTestId("task-goal-phase");
    expect(badge).toHaveTextContent("受阻");
    expect(badge.getAttribute("title")).toBe("自动续轮达到上限");
    expect(screen.getByTestId("toast-task-progress")).not.toHaveTextContent("已完成");
  });
});
