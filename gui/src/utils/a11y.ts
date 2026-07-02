import React from "react";

/**
 * 为 div+onClick 模式补充键盘可访问性属性。
 *
 * 使屏幕阅读器将其识别为按钮，并允许键盘用户通过
 * Enter / Space 触发与鼠标点击相同的操作。
 *
 * `role` 参数允许覆盖默认的 "button" 角色，
 * 适用于 ARIA 复合组件（如 tab、menuitem 等）。
 */
export function accessibleClick(
  onClick: () => void,
  role: "button" | "tab" | "menuitem" | "option" = "button",
) {
  return {
    role,
    tabIndex: 0,
    onClick,
    onKeyDown: (e: React.KeyboardEvent<HTMLDivElement>) => {
      if (e.key === "Enter" || e.key === " ") {
        e.preventDefault();
        onClick();
      }
    },
  };
}
