# Round 2 + Round 3 详细实施计划

## Round 2: 工作流自动化

### 2.1 自动提交（auto_commit_after_task）

**文件**：`crates/cncoder-core/src/agent.rs`

1. 在 `AgentLoopConfig` 结构体添加字段：
```rust
#[serde(default)]
pub auto_commit_after_task: bool,
```
Default: `false`（避免意外提交）

2. 在 `impl Default for AgentLoopConfig` 添加 `auto_commit_after_task: false`

3. 在 `Responding` 状态处理（~line 2815-2828），返回前插入自动提交钩子：
```rust
AgentState::Responding => {
    self.emit_state_change(AgentState::Responding);
    self.handle_event(AgentEvent::FinalResponse).await?;
    let final_text = self.extract_final_response();
    
    // 自动提交钩子
    if self.config.auto_commit_after_task {
        if let Err(e) = self.auto_commit(&final_text).await {
            warn!("自动提交失败: {}", e);
        }
    }
    
    let output = AgentOutput::Text(final_text);
    // ... existing code
}
```

4. 新增 `auto_commit` 方法：
- 运行 `git add -A`
- 检查是否有变更（`git diff --cached --quiet`）
- 如有变更，生成提交信息并提交
- 提交信息格式：`feat: {用户原始消息前50字符}` 或 `chore: auto-commit`

### 2.2 增量测试运行器（test_affected 工具）

**文件**：`crates/cncoder-tools/src/registry.rs` + `executor.rs` + `codegraph_tools.rs`

注册 `test_affected` 工具在 codegraph_tools.rs（因为依赖 CodeGraph）：

参数：
- `file_path`（必需）：被编辑的文件路径
- `max_depth`（可选，默认 3）：影响分析深度

执行逻辑：
1. 打开 CodeGraph
2. 获取该文件中所有节点
3. 对每个节点调用 `get_callers(node_id, max_depth)` 获取调用者
4. 筛选调用者中名称匹配 `test_*` 或 `*_test` 的函数节点
5. 收集受影响的测试函数名
6. 按项目类型运行测试：
   - Rust: `cargo test <test_name1> <test_name2> ...`
   - Python: `pytest -k <pattern>`
   - JS/TS: `npm test -- -g <pattern>`
   - Go: `go test -run <pattern> ./...`
7. 返回测试结果

## Round 3: 高级重构工具

### 3.1 跨文件重命名（rename_symbol 工具）

**文件**：`crates/cncoder-tools/src/codegraph_tools.rs` + `executor.rs`

注册 `rename_symbol` 工具：

参数：
- `node_id`（必需）：要重命名的符号节点 ID
- `new_name`（必需）：新名称

执行逻辑：
1. 打开 CodeGraph
2. 获取目标节点信息（`get_node(node_id)` → 获取 `name`, `file_path`, `start_line`, `start_column`）
3. 调用 `find_usages(node_id)` 获取所有引用位置
4. 收集所有需要修改的 (file_path, line, column) 位置
5. 按文件分组，对每个文件：
   - 读取文件内容
   - 在每个位置替换旧名称为新名称（使用行号+列号精确定位）
   - 写回文件
6. 返回修改的文件列表和替换数量

风险级别：`High`（跨文件修改，需审批）

### 3.2 提取函数（extract_function 工具）

**文件**：`crates/cncoder-tools/src/registry.rs` + `executor.rs`

注册 `extract_function` 工具：

参数：
- `file_path`（必需）：目标文件
- `start_line`（必需）：选中代码起始行
- `end_line`（必需）：选中代码结束行
- `function_name`（必需）：新函数名
- `parameters`（可选）：参数列表（JSON 数组，如 `[{"name": "x", "type": "i32"}]`）
- `return_type`（可选）：返回类型

执行逻辑：
1. 读取目标文件
2. 提取 `start_line` 到 `end_line` 的代码作为函数体
3. 确定插入位置（文件末尾或当前函数之后）
4. 生成函数定义：
   ```rust
   fn {function_name}({parameters}) -> {return_type} {
       {extracted_code}
   }
   ```
5. 将选中代码替换为函数调用
6. 在适当位置插入函数定义
7. 写回文件

风险级别：`Medium`

## 验证

1. `cargo clippy --workspace --all-targets -- -D warnings` 零警告
2. `cargo test --workspace --lib` 全通过
3. 新增测试覆盖：
   - `test_auto_commit_config_default_false`
   - `test_test_affected_registered`
   - `test_rename_symbol_registered`
   - `test_extract_function_registered`

## 实施状态

### Round 2: ✅ 完成

- **2.1 自动提交** ✅
  - `AgentLoopConfig.auto_commit_after_task: bool` 字段（默认 false）
  - `auto_commit()` 方法：git add → git diff --cached --quiet → git commit
  - Windows CREATE_NO_WINDOW 支持
  - 测试：`test_auto_commit_config_default_false`

- **2.2 增量测试运行器** ✅
  - `test_affected` 工具注册（CodeAnalysis/Low/300s）
  - `execute_test_affected()`：spawn_blocking 查询 CodeGraph → get_nodes_by_file → get_callers → 启发式测试函数识别 → 按项目类型执行测试命令
  - `is_test_function()` 启发式判定（test_*/_test/it_/spec_/should_/itShould/test 前缀）
  - 复用 `detect_project_type_tool` 和 `run_tool_command`（改为 `pub(crate)`）
  - 测试：5 个（3 个 is_test_function + 2 个 execute_test_affected 错误路径）

- **Round 2 质量门禁** ✅
  - clippy 零警告
  - 全工作区 1351 测试通过

### Round 3: ✅ 完成

- **3.1 跨文件重命名** ✅
  - `rename_symbol` 工具注册（CodeAnalysis/Medium/60s）
  - `execute_rename_symbol()`：spawn_blocking 查询 CodeGraph → get_node + find_usages → 收集 (file_path, line) 位置 → 按文件分组 → 正则全词匹配替换
  - `is_valid_identifier()` 标识符验证
  - `RenamePlan` 内部结构
  - 测试：4 个（2 个参数缺失 + 1 个非法名称 + 1 个未初始化）

- **3.2 提取函数** ✅
  - `extract_function` 工具注册（CodeAnalysis/Medium/30s）
  - `execute_extract_function()`：读取文件 → 提取行范围 → `analyze_variable_scope()` 作用域分析 → `generate_function()` 生成函数 → `generate_call()` 生成调用 → 替换原代码
  - `analyze_variable_scope()`：正则提取标识符，输入=范围前定义+范围内使用，输出=范围内定义+范围后使用
  - `is_keyword()` 多语言关键字过滤
  - 测试：9 个（2 个参数验证 + 1 个非法名称 + 1 个行范围 + 1 个文件不存在 + 1 个成功路径 + 3 个作用域分析 + 4 个生成函数/调用）

- **Round 3 质量门禁** ✅
  - clippy 零警告
  - 全工作区 1370 测试通过（1369 passed + 1 ignored）

## 新增工具汇总

| 工具名 | 类别 | 风险 | Round | 描述 |
|--------|------|------|-------|------|
| `test_affected` | CodeAnalysis | Low | 2.2 | 增量测试运行器 |
| `rename_symbol` | CodeAnalysis | Medium | 3.1 | 跨文件重命名符号 |
| `extract_function` | CodeAnalysis | Medium | 3.2 | 提取函数 |

## 新增测试汇总

| 测试名 | 模块 | 数量 |
|--------|------|------|
| `test_is_test_function_*` | codegraph_tools | 3 |
| `test_test_affected_*` | codegraph_tools | 2 |
| `test_is_valid_identifier` | codegraph_tools | 1 |
| `test_is_keyword` | codegraph_tools | 1 |
| `test_analyze_variable_scope_*` | codegraph_tools | 2 |
| `test_generate_function_*` | codegraph_tools | 2 |
| `test_generate_call_*` | codegraph_tools | 4 |
| `test_rename_symbol_*` | codegraph_tools | 4 |
| `test_extract_function_*` | codegraph_tools | 5 |
| `test_auto_commit_config_default_false` | agent | 1 |
| **合计** | | **25** |
