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
  `get_config` 经 AppConfig DTO 原样回显 `image_model` / `video_model`，设置页表单重开不再为空。
- CLI：`runtime.rs`、`main.rs`、`provider_factory.rs`、`headless.rs` 四类入口注册媒体工具。
- Server：`crates/sinocode-server/src/main.rs` 注册媒体工具。

`scripts/check-wiring.ps1` 用 `media-tool-registration` / `media-model-config` 两条契约
防止上述接线被删。

## 协议假设

默认生图端点为 `/images/generations`，默认视频端点为 `/videos`（OpenAI Videos 兼容，
Agnes Video 2.5 亦为此路径）；
都使用 OpenAI 兼容的 JSON 请求体：`model` + `prompt` + 可选 `size` / `negative_prompt`
（视频另加 `duration`）。用户可在配置中覆盖端点，并用 `extra_body` 补供应商特有字段。
`extra_body` 在配置、RPC 与请求体中始终是 JSON 对象，不由前端字符串化。
凭据解析顺序为 provider 已声明的环境变量 → 明文密钥池 → 空串，测试命令与真实生成共用此顺序。

响应支持三种常见形态：

- `data[].b64_json`
- `data[].url`（data URL 或需 Bearer 鉴权的 HTTP URL）
- 顶层 `id` / `task_id` / `video_id`（异步任务）：**自动轮询直到取回素材**。默认走
  OpenAI Videos 兼容的 `GET {生成端点}/{id}`；非兼容服务用 `poll_endpoint`（完整 URL 或
  相对 base_url 的路径，支持 `{id}` 占位符）、`poll_method`（GET/POST，默认 GET）、
  `poll_body`（JSON 模板，字符串值支持 `{id}` / `{model}` 占位符）覆盖。
  `poll_interval_secs` 默认 5，`poll_timeout_secs` 默认 600。轮询响应复用素材判定
  （含 `metadata.url`）；明确失败状态（failed/error/cancelled/timeout）或 `error` 字段
  立即终止；401/403 立即终止；404/405 连续 3 次终止；其余错误在预算内重试。
  测试连接与真实生成共用同一条轮询路径，真正取回素材才报成功。

请求体由 `media_generation::build_request_body` 统一构造：真实生成（`spawn_image` /
`spawn_video`）与 GUI「测试连接」（`test_media_model`）共用同一函数，`extra_body`
在两条路径上都是最后合并、可覆盖默认字段。视频测试连接使用视频端点与视频提示词，
不再复用生图的 `1x1` 提示。

当供应商返回 400 且指明必填字段时（`data.param` / `error.param` / `message` 中的
`<name> is required`），`missing_param_hint` 会在错误信息末尾追加「请在额外请求体补充
`<name>`」的提示；该字段**不硬编码**进默认请求体，仍由用户按供应商文档填写。

## Agnes Image / Video 2.5 Flash 官方契约对照

依据 <https://www.agnes-ai.com/zh-Hans/docs/agnes-image-25-flash.md> 与
<https://www.agnes-ai.com/zh-Hans/docs/agnes-video-25-flash.md> 核验（2026-12-05）：

| 槽位 | 模型 | base_url | 端点 | 额外请求体（必填项优先） |
| - | - | - | - | - |
| 生图 | `agnes-image-2.5-flash` | `https://apihub.agnes-ai.com/v1` | `/images/generations` | `{"size":"2K","ratio":"16:9","extra_body":{"response_format":"url"}}` |
| 视频 | `agnes-video-2.5-flash` | `https://apihub.agnes-ai.com/v1` | `/videos` | `{"mode":"text","seconds":"5","size":"720P","aspect_ratio":"16:9"}` |

- 生图 `size` 为必填（`1K`/`2K`/`3K`/`4K` 或历史精确尺寸）；`response_format` **不能放顶层**，
  必须在请求体 `extra_body.response_format` 内。GUI 的「额外请求体」会整体合并到请求体顶层，
  因此这里需要写成嵌套的 `extra_body` 对象。`image`（图生图）也走该嵌套对象。
- 视频 `mode` 必填且仅 `text` / `keyframe` / `reference`；`seconds` 是字符串（"4"–"12"），
  `size` 仅 `720P`；本项目默认发送的 `duration` 是数字，Agnes 不识别，需用 `extra_body`
  的 `seconds` 补充。`mode=reference` 时不要传 `videos`。
- 视频创建任务只返回 `id` / `task_id` / `video_id`。实测（2026-12-16）本网关支持
  OpenAI Videos 兼容的 `GET {base_url}/videos/{id}`：完成后返回 `status:"completed"`
  与 `metadata.url`（mp4），默认轮询路径直接可用，无需额外轮询配置。旧文档的
  `POST /agnesapi`（`video_id`+`model_name`）契约在本网关返回前端 HTML，已废弃；
  如遇确需该契约的服务，用 `poll_endpoint` / `poll_method` / `poll_body` 配置覆盖。
  另实测 `mode="std"` 被拒（invalid mode），合法取值仅 `text` / `keyframe` / `reference`。
  素材下载优先 `GET {base_url}/videos/{id}/content`（实测稳定，网关鉴权直接回 mp4）；
  `metadata.url` CDN 直链带 Bearer 持续 401，需等对象公开后无鉴权才可下载。
- 生图响应 `data[].url`（需 Bearer）或 `data[].b64_json` 均可被现有解析器处理；
  官方建议客户端超时 `60s–360s`，本项目默认 300s 在范围内。

## 已知边界

- 不硬编码任何厂商特定路径；非兼容服务需用户填写完整端点与 `extra_body`。
- 异步轮询默认 OpenAI Videos 兼容 GET；协议不同的服务用 poll_endpoint / poll_method /
  poll_body 配置覆盖，不硬编码厂商路径。视频轮询完成后优先走 `{端点}/{id}/content`
  下载（网关鉴权直接回素材），不支持 content 的服务回退响应里的 URL。素材下载对瞬态
  失败（401/403/404/429/5xx/网络错误）最多重试 5 次（5/10/20/40s 退避），401/403 后的
  重试交替去掉鉴权头（实测 Agnes 视频 CDN 直链带 Bearer 持续 401、无鉴权反而可下载）。
- 工具返回图片只覆盖生图；视频返回本地路径，由文本模型继续处理。
- 媒体模型未配置时，文本模型调用 `spawn_image` / `spawn_video` 会收到明确配置错误，而非静默失败。
