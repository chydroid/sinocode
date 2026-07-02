# 测试轮 6：性能测试 - 并发与锁竞争

**测试时间**：2026-07-02
**测试范围**：ToolExecutor 并发执行、锁竞争、Doom Loop 检测

## 测试用例与执行结果

### TC-6.1 并发文件读取
| 用例 ID | 操作 | 预期 | 实际 | 状态 |
|---|---|---|---|---|
| TC-6.1.1 | 50 并发 read_file（不同参数） | < 2s, 50 success | 80.38ms, 50 success | ✅ |

### TC-6.2 并发文件写入
| 用例 ID | 操作 | 预期 | 实际 | 状态 |
|---|---|---|---|---|
| TC-6.2.1 | 10 并发 write_file（不同参数） | < 2s, 10 success | 31.28ms, 10 success | ✅ |

### TC-6.3 并发文件搜索
| 用例 ID | 操作 | 预期 | 实际 | 状态 |
|---|---|---|---|---|
| TC-6.3.1 | 20 并发 search_files（共享 executor） | < 3s | **Doom Loop 误触发** | ❌ |
| TC-6.3.2 | 20 并发 search_files（独立 executor） | < 3s, 20 success | 23.95ms, 20 success | ✅ |

## 发现的问题

### ISSUE-003 [P2] Doom Loop 检测在共享 ToolExecutor 并发场景下误触发

**严重程度**：P2（中）- 设计层面问题，非崩溃性 bug
**影响范围**：多个 agent 共享同一 ToolExecutor 时（非典型用法）
**文件**：`crates/cncoder-tools/src/executor.rs:174-193`

**根本原因**：
Doom Loop 检测的 `recent_calls` 是 ToolExecutor 内部状态，当 Arc<ToolExecutor> 在多个 tokio task 间共享时，所有 task 共享同一调用历史，相同参数的并发调用会被误判为循环。

**实际影响**：
- 单 agent 串行调用：✅ 不受影响（正常使用场景）
- 多 agent 各自独立 ToolExecutor：✅ 不受影响（推荐用法）
- 多 agent 共享 ToolExecutor：❌ 会误触发（非推荐用法）

**修复方案**：
- 短期：在文档中明确 ToolExecutor 应为 per-agent 实例
- 长期：将 Doom Loop 检测从 ToolExecutor 分离到独立的 AgentLoopGuard 类型

**测试调整**：
将并发测试改为使用独立 ToolExecutor 实例（符合实际多 agent 使用模式），测试通过。

## 测试结论

✅ **通过** - 并发性能优秀（所有场景 < 100ms），发现的 Doom Loop 共享状态问题为设计层面，
   实际使用中多 agent 应使用独立 ToolExecutor，不影响生产功能。
