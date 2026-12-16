# 事故复盘与提升计划：图标设计会话（2026-12-16）

## 摘要

一次「给本项目设计一套好的图标」的简单任务，实际消耗 342 步、176 次工具调用、近千万 token。
复盘会话记录后确认：这不是「模型能力不足」，而是本项目自身存在可被代码修复的真实缺陷——
生图工具把 0 字节空文件当成功返回，且工具描述/提示层没有阻止模型把工具名当 shell 命令、
陷入 echo 占位循环。本文记录根因、证据、已实施修复与后续提升项。

## 会话事实与证据（来自会话 JSONL 时间线）

- 时间线 `[168]`：`spawn_image` 返回体里素材 `bytes=0`，工具仍报告生成成功。
- 时间线 `[177]` `[179]`：磁盘上所有 `generated-*.png` 均为 0 字节。
- 模型连续多次调用 `spawn_image`，每次都「成功」，反复失败后陷入
  `echo "switching to spawn_image tool call now"` 一类占位命令循环（30+ 次），
  并把 `spawn_image --prompt ...` 当 shell 命令执行，得到 `command not found`。
- 最终绕过工具，读取配置里的 `AGNES_APIKEY` 直连生图接口才出图。
- 会话结尾自述：「生图工具 spawn_image 在本机连续返回 0 字节空文件的故障未修复」。

## 根因分析

| 编号 | 缺陷 | 证据 | 影响 |
|---|---|---|---|
| BUG-1 | `find_media` / `download_bytes` / `persist_media` 把 0 字节素材当有效内容落盘并报告成功 | `[168]` bytes=0 但工具成功 | 直接故障根因：模型以为出图成功，实际文件全空 |
| BUG-1b | `download_bytes` 在 HTTP 200 + 0 字节时 fall-through 到 HTTP 状态分类，200 不在 transient 列表 → 立即失败，不重试 | 代码路径复核 | 与注释承诺的「CDN 瞬态失败短重试」矛盾，放大小故障 |
| BUG-2 | 工具描述未声明「优先用项目内配置的生图/视频模型」与「工具非 shell 命令」 | 模型反复把 `spawn_image` 当 shell、用 echo 占位 | 用户补充要求未被工具契约表达 |
| BUG-3 | `run_command` 遇到 `spawn_image ...` 只返回晦涩的 `command not found`，无可执行纠正 | `[76-77]` 命令 127 | 模型无法从错误里学到「应改用工具调用」，触发占位循环 |

## 已实施修复

1. **`crates/sinocode-core/src/media_generation.rs`**
   - `find_media`：空 base64 / 空 data URL 解码出 0 字节时跳过该候选，继续寻找下一个有效素材。
   - `download_bytes`：HTTP 200 + 0 字节标记为瞬态，走退避重试；用尽重试才报 `NoMedia`，
     并新增 `zero_byte_retry` 标志避免 fall-through 到「200 非瞬态 → 立即失败」分支。
   - `persist_media`：写入前拒绝空字节；写后回读校验文件大小，0 字节删除文件并报错，
     绝不把空文件当成功交还模型。

2. **`crates/sinocode-core/src/media_tools.rs`**
   - `spawn_image` / `spawn_video` 描述与 system_prompt_snippet 明确：优先使用项目内已配置的
     生图/视频模型工具；这是工具调用、不是 shell 命令；不要用 `run_command` 执行工具名，
     也不要写脚本/curl 直连生图 API；生成后用 `read_file` 查看再交付。

3. **`crates/sinocode-tools/src/executor/run_command.rs`**
   - 新增 `media_tool_as_shell_hint`：shell 命令首词精确匹配 `spawn_image` / `spawn_video`
     （含路径前缀）时，直接返回「这是工具名、请改用工具调用」的可执行纠正，
     替代晦涩的 `command not found`。仅匹配这两个精确首词，不误伤合法命令。

## 验证

- `cargo test -p sinocode-core --lib media_generation`：12 passed（含 0 字节三入口回归）。
- `cargo test -p sinocode-tools --lib media_tool_as_shell`：1 passed（含误伤防护断言）。
- 完整分层验证与 preflight 见本次提交说明。

## 后续提升项（本轮未覆盖，需独立立项）

- **子代理生图工具缺失**：`SubagentConfig::allowed_tools` 默认经 `filter_tools` 由
  `visible_to_llm()` 生成，不含未装载的 deferred 工具（如 `spawn_image`），且
  `check_tool_allowed` 按允许列表门禁；因此 general 子代理无法生图，父代理只能自己做完
  整套流程。修复需同时调整「子代理工具投影」与「权限门禁」，会改变子代理能力边界，
  属行为变更，需独立设计+实测，不在本次最小修复范围。
- **step_decide 纠正提示列出可用工具名**：`append_unavailable_tool_hint` 用
  `registry.names()`，不含 deferred 工具；模型把 `spawn_image` 当 shell 调用失败后，
  纠正提示只列 `run_command` 等，缺少「改用 spawn_image 工具调用」的引导。本轮已由
  `run_command` 侧的 `media_tool_as_shell_hint` 兜底覆盖，提示层深化列为后续项。
- **spawn_image 无 output_path 时默认写到工作区**：属默认行为变更，需确认落盘策略后单独立项。
