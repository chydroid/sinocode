---
name: harness-guard
description: 评估 harness 变体示例技能。演示插件包里的 Skills 元数据如何经 render_skill_metadata_summary 注入系统提示；本身不含工具副作用。
disable-model-invocation: true
---

# harness-guard

本技能是 `plugins/harness` 插件包的一部分，供 `sinocode-evals` 的
`HarnessVariant.package_dir` 显式加载。

- 它的 `description` 会出现在系统提示的「可用的 Skills」摘要里，用于验证
  Skills 元数据装配路径。
- `disable-model-invocation: true` 同时覆盖连字符键的解析（见
  `crates/sinocode-plugins/src/skills.rs` 的回归测试）。

本技能不做任何事，也不应被模型自动调用。
