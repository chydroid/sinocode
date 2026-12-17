# 持久化格式目录与指纹门禁

本文件说明 SinoCode 的**持久化格式盘点清单**与**指纹门禁**如何工作。清单本体是同目录
`persistence-schema.json`（机器可读），门禁测试是
`crates/sinocode-core/tests/persistence_fingerprint.rs`。

## 为什么需要

各持久化根类型虽然都带 `schema_version` 常量，但没有机制阻止 **serde 字段漂移**：
删掉一个 `skip_serializing_if`、改一个字段名、换一个 `flatten` 外壳，编译全绿，
旧文件却在下次加载时才炸，或更糟——静默读出不同的语义。指纹门禁把「序列化字节
形状」钉进仓库：形状一变，普通测试立即失败。

## 覆盖范围

| 清单 id | 根类型 | 持久化位置 | 版本常量 |
|---|---|---|---|
| `session_data` | `SessionData` | `~/.sinocode/sessions/<id>.json` | `SESSION_JSONL_VERSION` |
| `trajectory_record` | `TrajectoryRecord`（含全部 `TrajectoryEvent` 变体） | `~/.sinocode/trajectory/<id>.jsonl` | `TRAJECTORY_SCHEMA_VERSION` |
| `training_trace` | `TrainingTrace` | OpenEnv 侧车落盘投影 | `TRAINING_TRACE_SCHEMA_VERSION` |
| `usage_daily_record` | `DailyUsageRecord` | 用量 JSONL + `usage_state`(SQLite) | `USAGE_SCHEMA_VERSION` |
| `scheduled_task_plain` | `ScheduledTask`（无回执） | `~/.sinocode/scheduled_tasks.json` | 无（以兼容语义为准） |
| `scheduled_task_with_receipt` | `ScheduledTask`（`last_delivery` / `delivery_history`） | 同上 | 无 |

注意 `scheduled_task_plain`：`last_delivery` / `delivery_history` 带
`skip_serializing_if`，**没有回执时新键不得写出**——测试除指纹外还显式断言这两个键
不出现，防止有人去掉属性后旧宿主读到的字节形状变化。

未来新增持久化根类型时，必须同时登记清单条目（路径 / 版本常量位置 / 样本指纹）。

## 指纹如何计算

1. 测试为每个根类型构造**确定性样本**：固定时间戳、固定路径、固定 id（见测试源码中
   `*_sample()` 函数）。
2. `serde_json::to_string` 紧凑序列化（字段顺序 = 结构体声明顺序，`serde_json::Map`
   默认有序），取 SHA-256。
3. 与 `persistence-schema.json` 中登记的 `sha256` 及 `schema_version` 逐条比对。

## 变更流程（什么算「有意变更」）

1. 判断这次字段形状变化是否**兼容**：
   - 新增带回 `#[serde(default)]` 的可选字段 → 兼容，但仍需刷新指纹；
   - 删除/重命名字段、去掉 `default`/`skip_serializing_if`、改变
     `flatten`/`tag` 结构 → **不兼容**，必须递增对应 `schema_version` 常量
     并在加载侧提供迁移（旧文件 → 新结构）。
2. 递增版本常量（无版本常量的调度任务表跳过此步，靠 `#[serde(default)]` 保证兼容）。
3. 刷新清单（这是**唯一**允许改写清单的方式，普通 `cargo test` 只比对）：

   ```bash
   SINOCODE_UPDATE_PERSISTENCE_FINGERPRINTS=1 \
     cargo test -p sinocode-core --test persistence_fingerprint
   ```

4. 单独 review 清单 diff：diff 里必须能看出「哪些字段形状变了」；如果 diff 只有
   sha256 变化而提交说明解释不了，说明改错了地方。
5. 同步 `docs/json.md` / `docs/rpc.md` 中对应的持久化契约（如适用）。

## 门禁接线

- 普通 CI：`cargo test --workspace` 覆盖 `persistence_fingerprint`；
- `scripts/check-wiring.ps1` 的发布链契约断言「清单文件存在」且「测试文件引用清单」，
  防止有人删掉清单或把测试改成不读清单。
