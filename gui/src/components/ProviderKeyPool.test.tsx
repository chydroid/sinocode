import { describe, it, expect, vi } from "vitest";
import { render, screen, fireEvent, waitFor } from "@testing-library/react";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { AddKeyButton, ProviderKeyPool, keyPoolOf, withFirstKey } from "./ProviderKeyPool";

describe("keyPoolOf", () => {
  it("先按原名再按小写名查（后端键统一小写，历史数据可能是原始大小写）", () => {
    const map = { ECloud: ["a"], openai: ["b", "c"] };
    expect(keyPoolOf(map, "ECloud")).toEqual(["a"]);
    expect(keyPoolOf(map, "OpenAI")).toEqual(["b", "c"]);
    expect(keyPoolOf(undefined, "openai")).toEqual([]);
  });
});

describe("withFirstKey", () => {
  it("替换第 1 把但保留 2..N", () => {
    expect(withFirstKey(["old", "k2", "k3"], "new")).toEqual(["new", "k2", "k3"]);
  });

  it("空池时写出的就是单把", () => {
    expect(withFirstKey(undefined, "new")).toEqual(["new"]);
  });
});

describe("ProviderKeyPool（第 2..N 把）", () => {
  const secretProps = () => ({
    kind: "secret" as const,
    values: ["sk-second", "sk-third"],
    onChange: vi.fn(),
  });

  it("按优先级编号，序号从 #2 起（第 1 把由主输入框承担）", () => {
    render(<ProviderKeyPool {...secretProps()} />);
    expect(screen.getByText("#2")).toBeInTheDocument();
    expect(screen.getByText("#3")).toBeInTheDocument();
    // 用 displayValue 而不是 getByRole("textbox")：明文行默认是 password 输入框，
    // 不在 textbox 角色查询范围内
    expect(screen.getByDisplayValue("sk-second")).toBeInTheDocument();
    expect(screen.getByDisplayValue("sk-third")).toBeInTheDocument();
  });

  it("编辑一行只改这一行，其余原样保留", () => {
    const props = secretProps();
    render(<ProviderKeyPool {...props} />);
    fireEvent.change(screen.getByDisplayValue("sk-third"), { target: { value: "sk-3-new" } });
    expect(props.onChange).toHaveBeenCalledWith(["sk-second", "sk-3-new"]);
  });

  it("删除一行后顺序不变", () => {
    const props = secretProps();
    render(<ProviderKeyPool {...props} />);
    fireEvent.click(screen.getAllByTitle("从池中移除这一把")[0]);
    expect(props.onChange).toHaveBeenCalledWith(["sk-third"]);
  });

  it("明文行默认掩码，点眼睛才显示", () => {
    render(<ProviderKeyPool {...secretProps()} />);
    const first = screen.getByDisplayValue("sk-second") as HTMLInputElement;
    expect(first.type).toBe("password");
    fireEvent.click(screen.getAllByTitle("显示")[0]);
    expect((screen.getByDisplayValue("sk-second") as HTMLInputElement).type).toBe("text");
  });

  it("env 行会逐行检查变量是否存在，未设置时给出警告", async () => {
    const check = vi.fn(async (name: string) => name !== "MISSING_KEY");
    render(
      <ProviderKeyPool kind="env" values={["PRESENT_KEY", "MISSING_KEY"]} onChange={vi.fn()} check={check} />
    );
    await waitFor(() => expect(screen.getByText(/MISSING_KEY 未设置或为空/)).toBeInTheDocument());
    expect(screen.queryByText(/PRESENT_KEY 未设置或为空/)).toBeNull();
  });

  it("「再加一把」按钮把追加动作交给调用方（追加逻辑属于表单状态）", () => {
    const onClick = vi.fn();
    render(<AddKeyButton onClick={onClick} label="再加一把 API Key" />);
    fireEvent.click(screen.getByRole("button", { name: "再加一把 API Key" }));
    expect(onClick).toHaveBeenCalledTimes(1);
  });
});

/**
 * 编辑对话框合成凭据池的三态语义（Settings.tsx 里的 dialogCredentialPool）。
 *
 * 用静态源码断言而非渲染：Settings.tsx 逾 5200 行，渲染它要 mock 大量 Tauri invoke。
 *
 * # 两个分支的默认值不能互换
 * - env 名池**必须始终下发**（含空数组）：它只是变量名、对话框已回填整组，
 *   空数组 = 用户真删光了追加行；若退化成 null，「删掉最后一把环境变量」会静默失效。
 * - 明文池**空时必须传 null**：界面里显示的是掩码，用户没重新输入时
 *   不能把真 key 覆盖掉（v1.0.318 起的老约束）。
 */
describe("dialogCredentialPool 的三态语义", () => {
  const source = readFileSync(join(__dirname, "Settings.tsx"), "utf-8");

  function poolFn(): string {
    const start = source.indexOf("const dialogCredentialPool");
    expect(start, "应能找到 dialogCredentialPool").toBeGreaterThan(-1);
    return source.slice(start, source.indexOf("}, [providerDialogForm]);", start) + 22);
  }

  it("env 分支始终下发名字数组，不做 length>0 退化", () => {
    const fn = poolFn();
    expect(fn).toMatch(/if \(use_env\)[\s\S]*?apiKeyEnvs: extra_envs\.map/);
    expect(fn.split("if (use_env)")[1].split("const pool")[0]).not.toMatch(/\? envs : null/);
  });

  it("明文分支仍保持「空池传 null = 不改动已有 key」", () => {
    expect(poolFn()).toMatch(/apiKeys: pool\.length > 0 \? pool : null/);
  });
});
