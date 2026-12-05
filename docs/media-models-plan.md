# 生图 / 视频模型能力规划与接线契约

## 目标

让 SinoCode 在「生成精美网页、PPT、小短剧」等任务中，由文本推理模型负责规划与验收，
由生图 / 视频模型负责素材产出，二者通过工具调用形成闭环。

## 架构决策

1. **配置独立于聊天路由器**：生图 / 视频不是 `/chat/completions` 推理模型，新增
   `[image_model]` / `[video_model]` 两个 TOML 段，不放进 `general.providers`。
2. **凭据复用既有 provider**：槽位通过 `provider` 指向已配置提供商，运行时读取该
   提供商的 API Key 池与环境变量池；不新增第二套凭据体系。
3. **任务型工具而非提示词约定**：文本模型通过 `spawn_image` / `spawn_video` 调用，
   工具结果同时返回结构化路径和图片内容，后续轮次可读取成品继续编辑与交付。
4. **素材落盘**：base64 / data URL / URL 响应统一保存到当前项目目录，不把大块素材
   直接塞进聊天上下文；输出路径可由模型指定，默认带时间戳防覆盖。
5. **GUI 两组配置 Tab**：`模型设置` 下新增 `生图模型` / `视频模型`，可保存、测试连接；
   配置变更立即刷新执行器中的工具执行体。

## 生产接线点

- GUI：`gui/src-tauri/src/state.rs` 启动时注册 `spawn_image` / `spawn_video`；
  `commands/config.rs` 保存媒体配置后重新注册工具；`commands/media.rs` 提供测试命令。
- CLI：`runtime.rs`、`main.rs`、`provider_factory.rs`、`headless.rs` 四类入口注册媒体工具。
- Server：`crates/sinocode-server/src/main.rs` 注册媒体工具。

`scripts/check-wiring.ps1` 用 `media-tool-registration` / `media-model-config` 两条契约
防止上述接线被删。

## 协议假设

默认生图端点为 `/images/generations`，默认视频端点为 `/videos/generations`；
都使用 OpenAI 兼容的 JSON 请求体：`model` + `prompt` + 可选 `size` / `negative_prompt`
（视频另加 `duration`）。用户可在配置中覆盖端点，并用 `extra_body` 补供应商特有字段。
`extra_body` 在配置、RPC 与请求体中始终是 JSON 对象，不由前端字符串化。
凭据解析顺序为 provider 已声明的环境变量 → 明文密钥池 → 空串，测试命令与真实生成共用此顺序。

响应支持三种常见形态：

- `data[].b64_json`
- `data[].url`（data URL 或需 Bearer 鉴权的 HTTP URL）
- 顶层 `id` / `task_id`（异步任务；本项目当前仅记录 id，不模拟轮询）

请求体由 `media_generation::build_request_body` 统一构造：真实生成（`spawn_image` /
`spawn_video`）与 GUI「测试连接」（`test_media_model`）共用同一函数，`extra_body`
在两条路径上都是最后合并、可覆盖默认字段。视频测试连接使用视频端点与视频提示词，
不再复用生图的 `1x1` 提示。

当供应商返回 400 且指明必填字段时（`data.param` / `error.param` / `message` 中的
`<name> is required`），`missing_param_hint` 会在错误信息末尾追加「请在额外请求体补充
`<name>`」的提示；该字段**不硬编码**进默认请求体，仍由用户按供应商文档填写。

## 已知边界

- 不硬编码任何厂商特定路径；非兼容服务需用户填写完整端点与 `extra_body`。
- 视频服务的异步轮询/下载协议差异较大，当前实现面向「响应中直接给素材或 URL」的
  兼容端点；异步任务 id 仅记录，后续可扩展轮询适配器。
- 工具返回图片只覆盖生图；视频返回本地路径，由文本模型继续处理。
- 媒体模型未配置时，文本模型调用 `spawn_image` / `spawn_video` 会收到明确配置错误，而非静默失败。
