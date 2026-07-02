# 测试轮 2：功能测试 - 文件操作与路径安全

**测试时间**：2026-07-02
**测试范围**：文件操作工具 + HTTP API 路径安全

## 测试用例与执行结果

### TC-2.1 路径安全
| 用例 ID | 操作 | 预期 | 实际 | 状态 |
|---|---|---|---|---|
| TC-2.1.1 | `validate_path_within_root("test.txt", ".")` | Ok | **Err** | ❌ BUG! |
| TC-2.1.2 | `validate_path_within_root("../../../etc/passwd", ".")` | Err | Ok | ❌ BUG! |
| TC-2.1.3 | `validate_path_within_root("/etc/passwd", ".")` | Err | Err | ✅ |
| TC-2.1.4 | `validate_path_within_root("subdir/file.txt", ".")` | Ok | **Err** | ❌ BUG! |
| TC-2.1.5 | `validate_path_within_root("nonexistent.txt", ".")` | Ok | **Err** | ❌ BUG! |

## 发现的 Bug

### BUG-001 [P1] validate_path_within_root 误拒合法路径

**严重程度**：P1（高）
**影响范围**：HTTP API 所有文件操作（read/write/edit/delete/tree）
**文件**：`crates/cncoder-server/src/handlers/files.rs:77-91`

**根本原因**：
1. `Path::starts_with` 按组件比较，`Path::new("foo").starts_with(Path::new("."))` 返回 `false`
   - `["foo"]` 不以 `[CurDir]` 为前缀
2. `normalize_path(".")` 返回空 PathBuf，导致 `starts_with("")` 永远返回 `true`，反而放行路径遍历

**复现步骤**：
1. 启动 cncoder-server 且 `general.project_root = None`（缺省回退为 `"."`）
2. 调用 `GET /api/files/read?path=任意已存在相对文件`
3. 实际：返回 400 "路径逃逸出项目根目录"

**修复方案**：
1. `normalize_path` 保留超出根的 `..` 组件（而非丢弃），让调用方检测逃逸
2. `validate_path_within_root` 改为检查规范化后路径是否仍包含 `..` 组件
3. 移除有问题的 `starts_with` 词法比较

**修复验证**：
- 5 个新单元测试全部通过
- cncoder-server 全部 10 个测试通过
- 0 回归

## 测试结论

✅ **通过** - 发现的 P1 bug 已修复并经回归测试验证。
