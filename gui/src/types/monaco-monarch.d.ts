/// Monaco 没有为内部 Monarch 编译器发布 .d.ts，
/// 测试直接调用它验证自定义分词器在运行时能被真实编译。
declare module "monaco-editor/esm/vs/editor/standalone/common/monarch/monarchCompile.js" {
  import type { languages } from "monaco-editor";
  export function compile(languageId: string, language: languages.IMonarchLanguage): unknown;
}
