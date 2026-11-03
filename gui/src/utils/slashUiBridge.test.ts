import { describe, it, expect } from "vitest";
import { readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";
import zhCN from "../i18n/locales/zh-CN";
import en from "../i18n/locales/en";

/**
 * 斜杠命令 → 界面动作的跨语言接线守卫。
 *
 * 后端 `src-tauri/src/commands/slash.rs` 用 `slash-ui` 事件把动作交给前端，两端
 * 之间只有字符串、没有类型：动作名拼错、设置页标签 id 写成界面上没有的值，
 * Rust 照编、前端照跑，症状是「命令按了没反应」——正是这批命令最要命的假动作。
 * 用静态源码断言把这两条缝钉住，成本比渲染整棵 App 低一个数量级。
 */

const GUI_ROOT = join(__dirname, "..", "..");
const CORE_ROOT = join(GUI_ROOT, "..", "crates", "sinocode-core", "src");

/** 递归收集某目录里指定后缀的文件内容 */
function sources(dir: string, exts: string[], skipTests: boolean): string {
  let out = "";
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = join(dir, entry.name);
    if (entry.isDirectory()) {
      out += sources(full, exts, skipTests);
      continue;
    }
    if (!exts.some((ext) => entry.name.endsWith(ext))) continue;
    if (skipTests && /\.test\.(ts|tsx)$/.test(entry.name)) continue;
    out += readFileSync(full, "utf-8");
  }
  return out;
}

const rustSources = () => sources(join(GUI_ROOT, "src-tauri", "src"), [".rs"], false);
/** 测试文件里出现同名动作串不代表有人在监听，搜索域排除它们 */
const frontendSources = () => sources(join(GUI_ROOT, "src"), [".ts", ".tsx"], true);

/** 后端发出的 slash-ui 动作名（`send_ui(app, "…"` 与 `send_ui_value(app, "…"`） */
function emittedActions(): string[] {
  const matches = [
    ...rustSources().matchAll(/send_ui(?:_value)?\(\s*app,\s*"([a-z][a-z-]*)"/g),
  ];
  return [...new Set(matches.map((m) => m[1]))];
}

describe("slash-ui 动作总线", () => {
  it("后端确实发出动作（锚点失效时不许假通过）", () => {
    expect(emittedActions().length).toBeGreaterThan(5);
  });

  it("每个后端发出的动作在前端都有人接", () => {
    const front = frontendSources();
    for (const action of emittedActions()) {
      expect(
        front.includes(`"${action}"`),
        `后端发出 slash-ui 动作 "${action}"，但前端没有任何监听分支`,
      ).toBe(true);
    }
  });
});

describe("斜杠命令打开的设置页标签", () => {
  /** 后端 SETTINGS_TAB_* 常量的值 */
  function tabIds(): string[] {
    const matches = [
      ...rustSources().matchAll(/const SETTINGS_TAB_[A-Z]+: &str = "([a-z-]+)"/g),
    ];
    return matches.map((m) => m[1]);
  }

  /** Settings.tsx 里 `type TabId = …` 声明的合法标签 */
  function declaredTabs(): string {
    const settings = readFileSync(join(GUI_ROOT, "src", "components", "Settings.tsx"), "utf-8");
    const decl = settings.match(/type TabId = ([^;]+);/);
    expect(decl, "应能在 Settings.tsx 里找到 type TabId 声明").not.toBeNull();
    return decl![1];
  }

  it("常量存在且都落在 TabId 联合类型里", () => {
    const ids = tabIds();
    expect(ids.length).toBeGreaterThan(0);
    const tabs = declaredTabs();
    for (const id of ids) {
      expect(
        tabs.includes(`"${id}"`),
        `后端要切的标签 "${id}" 不在 Settings.tsx 的 TabId 里，界面会原地不动`,
      ).toBe(true);
    }
  });
});

describe("斜杠命令补全的分类徽标", () => {
  /** 某个 Rust 函数体里 `=> "slug"` 形式产出的分类串 */
  function categoryArms(file: string, fnName: string): string[] {
    const src = readFileSync(file, "utf-8");
    const start = src.indexOf(`fn ${fnName}`);
    expect(start, `应能在 ${file} 里找到 fn ${fnName}`).toBeGreaterThan(-1);
    const body = src.slice(start, src.indexOf("\n}", start));
    return [...new Set([...body.matchAll(/=>\s*"([a-z][a-z-]*)"/g)].map((m) => m[1]))];
  }

  /** ChatPanel.tsx 里 SLASH_CATEGORY_LABEL 映射覆盖的分类 */
  function mappedCategories(): string[] {
    const src = readFileSync(join(GUI_ROOT, "src", "components", "ChatPanel.tsx"), "utf-8");
    const block = src.match(
      /const SLASH_CATEGORY_LABEL: Record<string, TranslationKey> = \{([\s\S]*?)\n\};/,
    );
    expect(block, "应能在 ChatPanel.tsx 里找到 SLASH_CATEGORY_LABEL 映射").not.toBeNull();
    return [...block![1].matchAll(/^\s*([a-z][a-z-]*):/gm)].map((m) => m[1]);
  }

  /** 下拉里可能出现的分类：core 枚举列表 + GUI 从命令目录追加的条目 */
  const backendCategories = () => [
    ...categoryArms(join(CORE_ROOT, "slash_commands.rs"), "list_commands_with_category"),
    ...categoryArms(join(GUI_ROOT, "src-tauri", "src", "commands", "slash.rs"), "category_slug"),
  ];

  it("后端确实给出分类（锚点失效时不许假通过）", () => {
    expect(backendCategories().length).toBeGreaterThan(6);
  });

  it("每个后端分类在前端都有对应徽标", () => {
    const mapped = mappedCategories();
    for (const slug of backendCategories()) {
      expect(
        mapped,
        `后端给出分类 "${slug}"，但 ChatPanel 的 SLASH_CATEGORY_LABEL 没这一项，下拉里会显示成兜底分类`,
      ).toContain(slug);
    }
  });

  it("每个映射到的键在两份词典里都翻好了", () => {
    const zh = zhCN as Record<string, string>;
    const enDict = en as Record<string, string>;
    for (const slug of mappedCategories()) {
      const key = `slash.category.${slug}`;
      expect(zh[key], `zh-CN 词典缺键 ${key}`).toBeTruthy();
      expect(enDict[key], `en 词典缺键 ${key}`).toBeTruthy();
    }
  });
});
