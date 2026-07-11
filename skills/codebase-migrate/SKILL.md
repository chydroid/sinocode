---
name: codebase-migrate
description: Use this skill when performing large-scale codebase migrations or multi-file refactors, such as framework upgrades, API renames, or config format changes.
version: 1.0.0
tags:
  - refactoring
  - migration
  - batch
author: CnCoder
triggers:
  - 代码迁移
  - 框架升级
  - 批量重构
  - API 重命名
  - migrate
---

# codebase-migrate

大规模代码库迁移和多文件重构的标准工作流。核心原则：**分批次、可验证、可回滚**。

## 何时使用

- 框架/库版本升级（如 React 17 → 18、Tauri 1.x → 2.x）
- API 批量重命名或签名变更
- 配置文件格式迁移（如 YAML → TOML）
- 代码模式统一替换（如回调 → async/await）
- 跨模块的结构性重构

## 工作流

### 1. 定义转换规则

在动手前，把迁移规则写成可机器执行的形式：

- **文本规则**：精确的查找/替换模式（含正则）
- **结构规则**：AST 级别的变换（如函数签名调整、import 路径重写）
- **文件规则**：文件移动、重命名、删除

先在 1-2 个典型样本上手写验证规则正确性，再用 `search_content` 统计匹配范围。

### 2. 评估影响范围

用只读工具摸清需要改动的规模：

- `search_content`：按旧 API 名/旧模式搜索所有引用点
- `search_files`：按文件名模式定位需要移动的文件
- `git_log`：确认相关代码近期是否有活跃改动，避免冲突

输出影响清单：
```
受影响文件数：N
预计修改点：M 处
涉及模块：[列表]
高风险区域：[列表]
```

### 3. 分批处理

**绝不要一次性改完所有文件。** 按以下策略分批：

- **按模块分批**：每次处理一个独立模块，完整迁移后再下一批
- **按依赖层级分批**：先迁移底层（被依赖的），再迁移上层
- **按风险分批**：先处理低风险的纯文本替换，再处理需要人工判断的复杂变换

每批大小建议：单次不超过 20 个文件或 200 处改动，确保可review。

### 4. 每批测试验证

每完成一批：

1. `run_command` 执行编译/类型检查（如 `cargo check`、`tsc --noEmit`）
2. `run_command` 运行相关测试
3. `git_diff` 检查改动是否符合预期
4. `git_commit` 提交本批改动（commit message 注明批次和进度）

如果验证失败：
- 优先修复当前批次，不要带着错误继续下一批
- 若无法快速修复，`git_commit` 回退本批，记录问题后继续其他批次

### 5. 收尾

- 全量运行测试套件
- 更新相关文档和类型声明
- 检查是否有遗漏的旧 API 引用（`search_content` 搜旧名）
- 生成迁移摘要：已完成范围、已知遗留、后续清理项

## 工具使用要点

| 场景 | 工具 |
|------|------|
| 批量文本替换 | `edit_file`（单文件）或 `run_command` + `sed`/`perl`（跨文件） |
| 文件移动/重命名 | `move_file` |
| 查找引用点 | `search_content` |
| 定位文件 | `search_files` |
| 批量查看改动 | `git_diff` |
| 提交批次 | `git_commit` |

## 最佳实践

- **先建分支**：迁移工作始终在独立分支上进行，便于整体回滚。
- **保留旧 API 一段时间**：如果是公开 API 迁移，先保留旧版并标记 deprecated，分多个版本完成移除。
- **记录迁移映射**：维护一份"旧 → 新"对照表，方便 review 和排查。
- **小步快跑**：宁可多分几批，也不要单批过大导致难以定位问题。

## 常见陷阱

- 一次性改太多文件，编译错误堆积无法定位
- 忽略测试更新，迁移后测试失效但未发现
- 忘记更新配置文件/构建脚本中的路径引用
- 未检查生成代码（如 protobuf、codegen）是否需要重新生成
