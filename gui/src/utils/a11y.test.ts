import { describe, it, expect, vi } from "vitest";
import { accessibleClick } from "./a11y";

describe("accessibleClick", () => {
  it("返回 role=button 和 tabIndex=0", () => {
    const props = accessibleClick(() => {});
    expect(props.role).toBe("button");
    expect(props.tabIndex).toBe(0);
  });

  it("onClick 触发回调", () => {
    const fn = vi.fn();
    const props = accessibleClick(fn);
    props.onClick();
    expect(fn).toHaveBeenCalledTimes(1);
  });

  it("Enter 键触发回调并 preventDefault", () => {
    const fn = vi.fn();
    const props = accessibleClick(fn);
    const preventDefault = vi.fn();
    props.onKeyDown({
      key: "Enter",
      preventDefault,
    } as unknown as React.KeyboardEvent<HTMLDivElement>);
    expect(fn).toHaveBeenCalledTimes(1);
    expect(preventDefault).toHaveBeenCalledTimes(1);
  });

  it("Space 键触发回调", () => {
    const fn = vi.fn();
    const props = accessibleClick(fn);
    props.onKeyDown({
      key: " ",
      preventDefault: () => {},
    } as unknown as React.KeyboardEvent<HTMLDivElement>);
    expect(fn).toHaveBeenCalledTimes(1);
  });

  it("其他键不触发回调", () => {
    const fn = vi.fn();
    const props = accessibleClick(fn);
    props.onKeyDown({
      key: "ArrowDown",
      preventDefault: () => {},
    } as unknown as React.KeyboardEvent<HTMLDivElement>);
    expect(fn).not.toHaveBeenCalled();
  });

  it("支持自定义 role 覆盖", () => {
    const tabProps = accessibleClick(() => {}, "tab");
    expect(tabProps.role).toBe("tab");
    expect(tabProps.tabIndex).toBe(0);

    const menuItemProps = accessibleClick(() => {}, "menuitem");
    expect(menuItemProps.role).toBe("menuitem");
  });
});
