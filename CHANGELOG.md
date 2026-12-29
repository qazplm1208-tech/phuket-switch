# Phuket Switch

## v2.0.1 · 经典界面与小窗口操作

- **首页**：重排六个客户端、连接模式和供应商操作。常用上下文档位不再自动展开自定义设置；配置预览加载时，关闭按钮保持原位。
- **供应商编辑**：点模型名称设为默认，只有非默认项的 × 可以移除。分组模型已齐时禁用批量加入。保存不可用时显示缺少的内容；带草稿前往分组广场时可选择继续填写。
- **分组与用量**：920 × 620 小窗也能并排比较两个分组。用量筛选显示匹配数，区分可按会话筛选和未标记的请求。清除筛选不再推动图表跳动。
- **外观**：统一经典浅色和深色的图标、按钮与文字层次，修复缩放下侧栏黑缝。磨砂模式为工具和说明补上底色，保留自定义壁纸及颜色。
- **设置**：外观可从设置页直接打开；直连详情直接定位到相应区域。网络未测时不再重复显示空读数。

## v2.0.0 · Rust 原生正式版

- **聚合模式**：在「供应商」切换直连、路由或聚合，勾选兼容来源并预览模型。按客户端和来源分流，同名模型可区分，退出后保留原有规则。Codex 模型列表未刷新时请完全退出并重新打开。
- **跨协议兼容**：修复从 Codex 调用 Claude 时，上游未提供缓存读量可能导致完成后重连的问题。未上报和明确为零继续区分。
- **桌面与外观**：改用 Rust 原生桌面、托盘、代理与下载器。保留经典主题，新增可调磨砂玻璃、圆角、壁纸与配色，附可选的「云上白龙守望者」。
- **用量与性能**：跨页账单归属或金额冲突时不纳入已核实费用；减少长会话、WebSocket 续接的内存复制及隐藏窗口的空闲唤醒。
- **升级**：独立安装目录和原生更新清单。1.x 用户请手动下载；普通启动使用原业务库。安装与迁移见 [2.0.0 发行说明](https://github.com/qazplm1208-tech/phuket-switch/releases/tag/v2.0.0)。

## v1.5.14

- **接续 Codex 旧对话**：切换官方订阅与 API 供应商后，从「用量 → Codex 官方 → 接续旧对话」查找本机对话，核对来源、目标和内容，确认后在目标线路创建分支。原对话保留，两边后续消息不会自动同步。任务未结束、账号切换中或来源已变化时会提示重新核对。
- **缓存与账单**：「用量 → 本地代理」分开展示加权命中率、有效配对数和最新有效命中率。缺少统计时显示「—」，不视为零。只合计能唯一匹配的网站实扣，缓存读写费不重复相加；命中率不代表省下的金额。
- **代理记录**：补齐大响应、流式分帧和跨协议转换中的用量；减少成功响应被误记为失败的情况。区分 Codex 和 DeepSeek Harness 的同名会话，不用未完成的响应推断下一轮缓存连续性。
- **弱网更新**：更新清单或差分块表异常时核对同版本的备用来源；保留已校验的可安装包，区分继续下载和安装已有版本。
- **反馈与建议**：左下角可以保存本机加密草稿、预览脱敏内容和导出 Markdown。诊断信息按需勾选，确认后才提交到维护者的私有收件箱。无需 GitHub 登录，可凭查询码查进度和更新处理结果；连接中断时先用原码查询，不自动补交。

**升级说明**：Windows 安装版可通过软件更新升级；若旧版一直无法下载，请退出旧版后运行本次发布的 `Phuket.Switch.Setup.1.5.14.exe`。便携版和 macOS 请按架构手动替换。

## v1.5.13

- 移除本地重复提交保护。同内容、同编号或相同幂等键的请求不再被代理拦截。已有输出或结果不明时，代理仍不会自行重放。客户端再次提交可能重复计费或执行工具。
- Windows 安装版支持差分及全包断点续传，下载中断后可跨重启恢复。检查和下载增加 GitHub 官方备用入口、网络恢复重试、限流等待和文件校验。可在「软件更新」查看进度及下一次重试时间。
- 移除「本地代理」的 OpenAI WebSocket 勾选项。新配置默认使用 HTTP 流式连接，升级不强制更改已有连接配置。
- 修复窄窗口下 Codex 上下文预设按钮超出页面的问题。

**升级说明**：从旧版首次升级仍使用旧版更新器。若自动更新一直失败，请从本次发布的附件中下载 `Phuket.Switch.Setup.1.5.13.exe`，退出旧版后按原路径安装。新版的断点续传从安装后开始生效。Windows 便携版与 macOS 仍需手动替换。

## v1.5.12

- 修复部分 PhuketAI 分组在 Codex 首轮成功、续聊时返回 HTTP 400 的问题。保留原生缓存键和隐式缓存，不再根据模型名称或已有缓存用量推断上游支持额外参数。缓存对照和显式断点分别依据同一线路、模型的有效检测结果或手动设置启用。
- Codex 压缩上下文并切换窗口后，代理使用新的窗口编号，不再把旧的 WebSocket 握手信息带入下一轮或 HTTP 回退。压缩后重新建立缓存对照基线，不重放上一轮。
- 请求日志和连接检测可识别流内的参数错误，不再把这类错误记为普通 502。脱敏报告区分自动附加、客户端自带和未附加的缓存扩展，方便定位 400。

升级后保持原有接管和速度设置。若仍遇到 400，请提供「本地代理 → 请求日志」中的脱敏报告，并注明分组、模型、Codex 版本，以及是否仅在续聊、上下文压缩或添加附件后发生。无需发送密钥或聊天正文。

## v1.5.11

- 修复上游返回 429 或 502 后，Codex 自动重试连续遇到本地 409 的问题。代理会检查整轮流式事件。上游明确失败且没有实际输出、工具调用或非零用量时，客户端可以用原请求编号重试。
- 429 限流单独处理。短暂限流时，代理允许一条重试等待上游恢复。等待时间过长时，返回 429 和剩余等待时间。重复请求不会延长限流期限。
- 已经输出部分内容、触发工具调用、报告用量或断流后执行结果不明时，保留重复提交保护。后续拦截提示会说明前一次故障和保护原因。
- 「本地代理 → 请求日志」和脱敏报告分别显示限流等待、重复拦截和实际发送次数。体检不再把本地等待计为新的上游故障。

若仍遇到 409，请先查看上一条请求及账单。「发送 0 次」表示本次请求没有发往上游。已执行的任务仍可能产生用量。

## v1.5.10

- 修复点击停止后立即重发相同内容被误拦为 HTTP 409 的问题，覆盖等待首字、输出中途和 WebSocket 转 HTTP 等场景。
- 新请求比旧连接的关闭通知先到时，代理最多等待 150 毫秒。确认上一条已取消后，只放行一个重发请求。其他内容照常发送。
- 修复 WebSocket 上游不回应停止指令时，后续消息长时间排队的问题。
- 保留并发重复提交、显式幂等键、上游超时和异常断流的保护。有剩余保护时间时，本地 409 提示会显示秒数。

如仍出现 409，请在「本地代理 → 请求日志」查看发送次数。「拦截重复请求」且「发送 0 次」表示本地拦截。「上游 HTTP 409」表示供应商返回冲突。停止前已产生的用量仍可能计费。

## v1.5.9

- **本地音视频默认允许所有本地目录。** 修复目录列表留空时，Codex 附件被本地代理拦截并返回 400 的问题。开启读取后，本轮用户消息中的附件和完整媒体路径都可能触发文件发送。已有的指定目录和关闭设置会保留。可在「本地代理 → 代理与接管 → 本地音视频」限制目录或关闭读取。
- **仅 Astra 改用 OpenAI Responses 原生输入。** 本地视频通过 Files 接口上传原片，保留音轨。音频通过 `input_audio` 传入。上游拒绝时会返回实际错误，不会自动去掉声音、抽帧或改发转写文本。
- **区分本地文件与上游错误。** 附件失效时提示重新附加。上游明确拒绝音频时，HTTP 请求日志会标明音频输入或视频音轨不受支持。

**已知限制**　本次在仅 Astra 分组实测，无声 MP4 的画面可读。带音轨的 MP4 和单独的音频仍收到上游 HTTP 400，需等待该分组支持音频。

## v1.5.8

- **启动时预选 DNS 并预热连接。** 直连和已有代理分别缓存验证通过的入口，后续请求可复用已建立的连接。预选没有完成时，业务请求照常发送。
- **查看各 DNS 的实测结果。** 在「本地代理 → 代理与接管 → 网络优化」展开「DNS 对比」，可查看解析耗时、入口编号、API 响应耗时、合计耗时和跳数。相同入口合并测量，按合计耗时和复测结果选优。跳数只作参考，无法确认时显示上限或“未知”。
- **尊重出口策略。** 物理网卡模式使用所选网卡。遇到 Fake-IP、内网地址或隧道迹象时跳过系统直连预选。强制代理只预热原隧道，不额外查询公共 DNS，也不尝试直连。
- **缓存自动失效。** 结果仅保存在本机内存中，最长 120 秒，遵循更短的已知 DNS 有效期。切换网络或建连失败后重新选择，已发送的推理请求不会为更换入口而重发。

默认开启，可在「网络优化」关闭「DNS 预选与连接预热」。额外 DNS 查询只涉及官方服务域名 `ai.pukitcore.com`，不包含模型密钥或对话内容。功能不修改系统代理、DNS 或 Hosts。

## v1.5.7

- **减少重复提交。** HTTP、WebSocket 和 WS 转 HTTP 现在都会检查失败响应中的输出和用量。上游已返回生成结果或用量时，代理停止重试和切换供应商。Fast 模型后缀回退与同一供应商的自动重试共用上限，设为 0 可关闭两者。
- **核对会话实扣。** 登录 PhuketAI 后，打开「用量 → 本地代理」即可按会话查看已匹配的消费、缓存读写费和网站计费档位。未能唯一匹配的账单不计入合计。
- **查看分组健康度。** 「通道监控」新增本机实际请求的成功率、首字延迟中位数、断流率和缓存读取率。客户端取消和重复拦截单列。
- **排查失败。** 「本地代理 → 请求日志」可对照客户端要求、实际发出和上游返回的速度档位，查看每次重试与回退。这里和 AI 配置助手的离线救急工具箱都能导出脱敏报告。
- 修复只收到 `[DONE]` 的空流被计为成功，以及临时改走 HTTP 后误判 WS 已恢复的问题。

若看到 409 和“重复请求”提示，请先查看上一轮回复及账单。去重依赖客户端提供的会话、续接或请求标识，无法保证所有匿名请求都能识别。

## v1.5.6

- 修复 Codex 在上游 WebSocket 异常断开后反复重连的问题。接下来 5 分钟，同一供应商、凭据、网络出口和模型的新请求会暂用 HTTP 流式连接。Switch 不会因这次断线自行重放已发送的请求。
- 「AI 配置助手 → 一键全面体检」会区分 WS 失败、HTTP 成功和客户端取消。检测到适合切换的情况时，可确认改用 HTTP，保留原分组、密钥和速度档位。
- 「本地代理 → 请求日志」标明断线后的临时回退。相同供应商和模型已有新的成功记录时，体检会把之前的错误归入历史。入口测网不再被当作模型回复验证。

若仍遇到 502，请在其他任务结束后关闭「本地代理 → 代理与接管 → OpenAI WebSocket」，保存并重开 Codex。用一条短消息验证，确认收到回复且最新日志显示 HTTP → HTTP、200、完成。

## v1.5.5

- OpenAI Responses 新配置默认使用 HTTP 流式连接。需要 WebSocket 时，可在「本地代理 → 代理与接管」手动开启。升级会保留已有连接设置。
- 缓存优化在后台运行。仅 Astra 分组会为有明确会话标识、缺少缓存键的请求补齐稳定键。客户端已有的键保持不变，不同对话独立处理。
- 支持原生缓存对照和稳定文本断点。仅 Astra 分组会先确认写入能力。服务明确拒绝新增字段时，自动暂停对应参数 24 小时。启动时不发送付费检测请求。
- 修复 Codex 压缩后工具清单换号导致的误报。仍能识别工具定义、参数和排列顺序变化，发给上游的编号保持原样。
- 修复 Codex 更新后旧路径失效，导致无法添加官方账号或刷新额度的问题。已启动的登录和额度请求不会重复发送。

## v1.5.4

- 新增「用量 → Codex 官方」。可直接查看当前 ChatGPT 账号的套餐、剩余额度、重置时间与额外点数，无需登录 PhuketAI。只显示官方返回的额度窗口。
- 支持通过系统浏览器添加多个官方账号，备用登录由本机系统加密。可单独刷新或刷新全部账号的额度，查询时保持当前登录。刷新失败时标明上次结果。
- 在「供应商 → Codex → 官方账号与额度」确认切换后，完全退出并重启 Codex 即可生效。切到官方订阅会暂停 Codex 接管，切回供应商时恢复原来的接管方式。
- 修正首页把保留的中转配置误标为当前线路的问题。使用官方订阅时，修改供应商速度预设或 WebSocket 设置不会自动切回中转。

本功能需要安装支持 App Server 的 Codex 桌面端或命令行，并使用默认目录的文件登录。自定义服务地址、独立 `CODEX_HOME`、系统钥匙串和原生多账号存储不会被覆盖。

## v1.5.3

- 「本地代理」及「扩展与设置 → 偏好设置」新增网络优化。启动时静默检测当前服务首页和 API 入口，列出建连、代理隧道、TLS、响应等待、超时及连接复用证据。可复制中文脱敏报告。
- 只读检查系统解析，区分无记录、超时、常见 Fake-IP、非公网地址与多地址。停用旧版双路失败时自动清理系统 DNS 的行为。
- 新增服务专用出口选择。默认保留原设置，手动指定或授权自动择优后仅作用于当前服务的新请求。遵守强制代理、排除本地回环、校验代理地址变化，并对短时速度波动保持当前出口。
- HTTP(S) 按目标和出口复用连接，流式响应与 WS 续接沿用原有超时和取消语义。诊断与业务使用独立连接池。

## v1.5.2

- 生图提示词改用本地代理。升级时迁移受管区块，应用预设、改端口和还原旧备份时同步清理。旧密钥可能已随历史对话发送，请在平台轮换。
- WebSocket 换组时从本地有界缓存恢复完整历史，隔离上游路由状态。历史不完整时要求客户端重发。明确拒绝续接时只重建一次。
- 推理请求已提交但没有响应时不再因首字超时或不明断线自动重放。仅对明确的临时拒绝和未送达错误继续重试。备用按模型和凭据筛选，拒绝请求的备用短暂冷却。
- 日志区分客户端与上游协议、请求与实际档位、流中断与正常完成。代理用量新增匿名会话筛选和缓存趋势，测速区分首字等待、全程速度与估计解码速度。
- 本地音视频桥仅处理最新一条用户输入中获授权目录的文件。在「本地代理」设置授权目录。直接传入的多模态内容不受影响。
- AI 助手写操作前显示脱敏预览，取消或超时不执行待确认的操作。

## v1.5.1

- **修复本地代理导致的 Prompt 缓存失效与上游分片横跳**：
  - **Codex WebSocket & HTTP 会话/粘性头完整透传**：白名单补齐下划线 `session_id`、`thread_id`、`conversation_id` 及 `x-codex-turn-state`、`x-codex-routing-hint`、`x-codex-window-id`、`x-codex-installation-id`、`x-codex-root-turn-id`、`x-codex-beta-features`、`x-openai-subagent`、`user-agent`、`originator`（同时继续严格屏蔽 `x-codex-turn-metadata`、`x-openai-actor-authorization` 与 `cookie`）。HTTP 响应与 WebSocket `101` 握手均捕获并回传 `x-codex-turn-state`，断线重连与 HTTP 回退自动续传，彻底消除同会话在多账号/分片间漂移。
  - **稳定会话 Identity 与完整 WS Prewarm 字段**：`ResponsesSession` 跨轮次持久化稳定会话 ID，HTTP 缺头请求改用确定性前缀哈希并补齐 `session_id` 头，杜绝每轮随机 `randomUUID()`；WS `Prewarm` 同步保留 `prompt_cache_key`、`prompt_cache_retention`、`reasoning` 等缓存与参数字段。
  - **原生 Claude Code 粘性会话透传**：转发 `x-claude-code-session-id` 与 `x-app` 等头，保持多号池 CCMax/OAuth 场景的缓存亲和。
  - **跨协议路由补齐缓存断点**：Codex → Claude 自动注入 Anthropic `cache_control: { type: 'ephemeral' }` 断点并映射 `x-claude-code-session-id` / `metadata.user_id`；Claude → GPT 从 `x-claude-code-session-id` / `metadata.user_id` 或稳定前缀派生固定 `prompt_cache_key` 与 `session_id` 请求头。

---

## v1.5.0

- **内置「AI 配置助手」轻量 Harness（大白话自动配置）**：侧边栏新增「AI 配置助手」工作台，纯内置零外部 CLI 依赖，Windows / macOS 开箱即用；默认自动绑定 PhuketAI **DeepSeek 分组**（`Deepseek-1017` / `deepseek-v4.1-flash`，自动适配 `/v1/chat/completions` 并保留思考模式 `reasoning_content`），支持随时在顶部切换为任意本地供应商、PhuketAI 分组或自定义端点（自动兼容 OpenAI Chat Completions / OpenAI Responses SSE / Anthropic Messages / Gemini Native）。打字用日常大白话即可自动完成客户端供应商配置与切换、Codex 极速/Only astra/上下文设置、代理启停与接管、网络直连与 DNS、跨协议路由、Codex 原生生图及日志排障，全程展示执行步骤、自动备份配置并严格脱敏隐藏 API 密钥。
- **新增零模型依赖「离线救急工具箱」**：在 AI 配置助手右侧常驻本地救急面板，即使 DeepSeek 或所有模型不可达、余额不足或代理卡死，也能不依赖 AI 一键完成**全面体检、双路测网与自动清 DNS、网络直连切换、重启本地代理、紧急解除故障接管**与**恢复最近配置备份**；当模型调用失败时自动提示并引导进入离线救急。

---

## v1.4.11

- **新增 Codex 上下文窗口与自动压缩阈值设置**：在「供应商 → Codex」与「本地代理 → 极速模式」两处新增统一的 Codex 上下文设置栏，支持 `跟随默认 / 200K / 272K / 500K / 1M / 1.05M` 快捷预设、自定义 tokens（`32,000–2,000,000`）及自动压缩阈值（含一键设为 `90%`）；保存后同步写入 `~/.codex/config.toml`（`model_context_window` / `model_auto_compact_token_limit`，恢复默认时无损移除）与 `phuket-switch-model-catalog.json`（保留 `auto_compact_token_limit` 且不再被 Diff 预览误脱敏，`gpt-6.3-*` 默认 `1,050,000` 上下文）。
- **明确 Antigravity CLI 名称与适用范围**：将客户端与分组广场中的 `Antigravity` / `反重力` 显示名称统一更新为 `Antigravity CLI` / `反重力 CLI`，明确说明仅同步终端版 `agy`（Antigravity 桌面端官方暂不支持自定义 `GOOGLE_GEMINI_BASE_URL`）。

---

## v1.4.10

- **视频与音频上游兼容自动回退**：保留官方 OpenAI API Key 的原生 `video_read` 与 `input_audio` 优先路径；当 Codex OAuth 等上游渠道返回 `Unsupported tool type: video_read` 或 `codex_unsupported_capability`（`codex 暂不支持音频或视频输入`）时，HTTP 与 WebSocket 代理在返回客户端前自动拦截并透明重试——视频通过内置 FFmpeg 抽取带时间戳关键帧（`input_image`，并附分辨率/时长/内嵌字幕摘录），音频自动移除原生音频负载并附带 `ffprobe` 元信息与原文件路径；增加 15 分钟供应商能力缓存并修复 WebSocket 会话 `sessionVideoIds` 污染问题。
- **修复 Antigravity（反重力）分组缺失与同步稳定性**：分组广场「反重力」分类现已展示所有支持 Antigravity 的分组（含 `0.6 gemini`、`0.35 Gemini`），表单新建按当前客户端分组排序并优先推荐 Gemini 4 旗舰分组；优化 Windows 用户环境变量写入为直写 `HKCU:\Environment` 注册表 + 短超时单次广播，避免切换启用卡死；代理转发 Gemini 上游报错时保留脱敏错误详情。
- **新增启动后台静默双路网络检测与自动 DNS 清理**：每次启动自动在后台并行探测「直连」与「经过系统代理」两条链路，对比延迟并给出可一键应用的切换建议；当两条链路均不可达时，自动静默清空系统 DNS 缓存并复测，并在「本地代理」与「网络直连」面板展示检测详情。

---

## v1.4.9

- **代理层首字前报错拦截与自动重试**：HTTP 与 WebSocket 代理在尚未向客户端返回数据时，自动拦截 `408 / 429 / 500 / 502 / 503 / 504 / 529`、发送前网络错误及长时间无首字假死并退避重试（有备用节点时优先故障转移，落到最后/唯一节点时按设定重试；尊重 `Retry-After`）。在「本地代理」新增「报错自动重试」设置（`0–5` 次，默认 `2`）与实时日志「重试 ×N」标识。
- **WebSocket 续写恢复与预热加固**：复用旧连接在首帧前断开时先重连新上游 WS，不再直接降级 HTTP；修复 32 MiB 历史缓存重复计字节问题；拦截 HTTP 回退触发的 `previous_response_id` `400` 报错并自动展开上下文重试或转为 `previous_response_not_found` 引导客户端补发；无损本地处理带初始输入的 `generate: false` 启动预热，避免 Codex 新会话 15 秒预热超时产生 `499`。

---

## v1.4.8

- **修复长时间流式推理中断**：HTTP 与 WebSocket 代理改用空闲超时。收到上游响应头、数据块或事件时自动续期，持续输出不再因超过 60 秒而中断。协议转换、音频重试和客户端视频工具调用也使用同一计时器。
- **空闲超时默认 5 分钟**：可在「本地代理」中调整，最高 30 分钟。首次升级时，旧默认值 60 秒会自动改为 5 分钟，其他自定义值不变；之后手动改回 60 秒仍会保留。

---

## v1.4.7

- **OpenAI 2026-12-11 Responses API 官方原生音视频媒体桥（`server/mediaBridge.ts`）**：HTTP 与 WebSocket `/v1/responses` 同步接入。Codex 本地音频以 `input_audio` 发送，过大、过长或格式不常见的音频自动经 `ffmpeg` 压缩转码，并支持音频分组路由重试；纯官方原生 `video_read` 默认采用 `client` 模式在本地完成 `video_metadata_call*` / `video_read_call*` 循环，也可切换为 `server` 模式经 `/v1/files` 上传；WebSocket 续写新增 32 MiB 上下文缓存。
- **内置跨平台独立静态 `ffmpeg 6.1.1` + `ffprobe`**：Windows x64 与 macOS arm64 / x64 安装包均自带免依赖的 `ffmpeg` 与 `ffprobe`（打包至 `resources/bin/`），由 `scripts/fetch-ffmpeg.mjs` 下载校验并通过 `extraResources` 打包；运行时优先使用内置二进制，找不到时再回退到系统路径。

---

## v1.4.6

- **OpenAI 2026-12-11 Responses API Files API 本地代理**：新增 `/v1/files*` 与 `/deepseek-harness/v1/files*` 代理路由，支持最高 512 MiB `multipart/form-data` 文件上传、列表查询、单文件元数据查询、流式 `/content` 内容下载与 `DELETE` 删除，复用分组选择、故障转移与脱敏日志。
- **HTTP 与 WebSocket `/v1/responses` 原生音视频无损透传与大载荷加固**：完整透传 `video_read`、`input_video_reference`、`input_audio`、`video_metadata_call*`、`video_read_call*` 等多模态事件与请求字段；将本地代理 JSON 与 WebSocket 单消息载荷上限提升至 128 MiB；修复 WebSocket 回退 HTTP 时的上游错误体保留，并支持二进制 `Uint8Array` 请求体在备用路由与故障转移重试时无损重放。
- **全局极速模式档位修复与测速基准优化**：修复 `fastMode` 在 `respectClientServiceTier` 关闭时客户端发送 `"default"`/`"standard"` 意外覆盖全局 Fast / UltraFast 档位的问题（开启该选项时仍尊重客户端档位）；将测速实验室默认对比提示词与最大输出上限（384 tokens）调整为约 160–220 tokens 稳定长度，减少首字延迟对解码 tok/s 指标的干扰。

---

## 1.4.5

- **全新极简黑白灰单色工作台（Vercel / Raycast 质感）**：与 Phuket Agent v2.0.1 统一视觉语言，全面去除亮/暗双主题中的钴蓝主色块、复选框高亮与彩色底偏；深色采用纯炭黑画布（`#09090B`）+ 纯白高对比主按钮，浅色采用纯白/微灰画布（`#FAFAFA`）+ 纯黑主按钮，图表与徽章同步收敛为纯单色层级，仅保留 6px 语义状态点，并更新 Electron 窗口启动背景消除启动闪色。
- **启动自动刷新模型列表与弹窗一键刷新**：每次打开应用自动在后台静默拉取各供应商实时模型（合并 PhuketAI 分组目录与 `/v1/models` / `/v1beta/models`），按版本倒序排序（自动识别 `gpt-6.3-astra` 等新模型置顶且不覆盖已选默认模型）；当当前 Codex 或 `Only astra` / `Pro500 ultrafast` 通道模型更新时，自动同步刷新 Codex 模型目录。编辑供应商弹窗内新增「刷新模型」按钮支持随时手动刷新。
- **支持 `persistent`（持久思考）档位与多模态音频/大载荷转发**：Codex 目录生成为 GPT-6+ / Astra 系列（含 `gpt-6.3-astra`）统一补齐 `low / medium / high / xhigh / max / ultra / persistent` 全部 7 档思考深度，并在 `input_modalities` 中补齐 `audio`（输出 `['text', 'image', 'audio']`，不写入 Codex 不支持的 `video`）；本地代理 HTTP JSON 请求体与 WebSocket 单消息上限同步提升至 64 MB，保障大体积多模态音频/媒体请求不触发 413/1009。

---

## 1.4.4

- **默认启用 OpenAI Responses WebSocket 长连接**：本地代理通过零依赖的 RFC 6455 服务端与客户端处理 `/v1/responses` 和 `/deepseek-harness/v1/responses` 升级，按供应商复用上游连接，沿用物理网卡直连桥、系统代理、Fast / UltraFast / Only Astra 分流、跨协议翻译与故障转移。Codex 空输入预热在本地完成，带输入的预热透传以保留上下文与缓存。上游不支持 WebSocket 或在返回本轮首个事件前断开时，自动回退 HTTP SSE。
- **Codex 配置同步与界面控制**：同步 Codex 配置时自动写入 `supports_websockets = true`，直连模式下跳过 DeepSeek / Grok 等不支持 WebSocket 的模型。「本地代理」新增默认勾选的「OpenAI WebSocket」开关；关闭后，升级请求返回 `426`，并同步移除 Codex 配置项。实时请求日志以 `WS` 徽章标识 WebSocket 请求。
- **发布工作流稳定性加固**：发布 GitHub Release 后，若发布列表尚未更新，校验步骤每 3 秒重试一次，最多检查 6 次，避免因接口同步延迟误报失败。

---

## 1.4.3

- **Codex 原生生图模型接入（内置 `image_gen`）**：启用「生图适配」后，应用自动启动本地代理并接管 Codex，在配置的 `[features]` 段写入 `image_generation = true`，同时配置本地生图代理请求头。旧版 `AGENTS.md` 中的生图脚本块会自动清理，无需再通过脚本调用。
- **本地代理 `/v1/images/*` 适配与安全防护**：代理使用生图分组密钥转发请求，将 `gpt-image-2` 映射到所选的默认生图模型，不向上游传递 Codex 内部请求头。编辑接口收到上游 `400`、`415` 或 `422` 时自动以 `multipart/form-data` 重试。若上游返回 `url`，代理会校验 DNS 解析结果、固定公网地址下载图片，再转换为 Codex 所需的 `b64_json`；生图请求的超时下限为 300 秒。
- **界面与配置同步**：生图适配面板与分组管理页同步显示 Codex 原生生图接管状态和默认生图模型设置。

---

## 1.4.2

- **后台静默更新（默认开启）**：启动 8 秒后检查更新，驻留期间每 4 小时再检查一次。Windows 安装版发现新版后在后台优先差分下载并校验；下载失败时回到可下载状态，不弹窗。正常退出应用时才自动静默覆盖安装（`/S`），不会为更新强制重启或中断正在运行的代理和任务。
- **就绪提示与一键静默重启**：更新准备就绪后，设置页、系统托盘和左下角版本徽章都会提示。可点击「立即静默重启安装」，也可在设置中随时开关静默更新，即时生效。macOS 与便携版同样支持每 4 小时后台静默检测和提示，仍需手动安装。

---

## 1.4.1

- **账户用量**：未登录时，`/usage` 与 `/groups` 的账户用量页立即显示登录引导，不再请求 `/api/phuket/usage`，避免骨架屏挂起和 502 报错。
- **网络直连**：`/proxy` 的「网络直连（绕过代理）」开关不再卡在「正在读取…」。开关与直连桥状态独立读取，偏好设置在后台探测网卡；DNS 输入框可完整显示示例地址。
- **卡片与操作**：首页供应商卡片底栏对齐，「切换启用 | ▾」合并为分体按钮。分组广场的「添加为供应商」贴底对齐，「前往官网充值」移回充值卡片内。
- **显示与交互**：隐藏 Chromium 的 `select::picker-icon`，消除双下拉箭头；`/lab` 左右卡片等高。代理用量采用响应式五列 KPI 网格；代理页与首页统一客户端图标和名称，通道延迟数值右对齐，教程打开时聚焦弹窗而非关闭按钮。

---

## 1.4.0 · 2026-12-01

- **全新极简桌面工作台**：钴蓝亮、暗双主题共用顶部状态条，可随时查看本地代理、极速模式和账户状态。首页集中展示六个客户端的当前供应商和模型，可直接切源。
- **交互式使用教程**：首次安装和每次更新后首次启动时自动弹出。看过的版本保存在 `seenTutorialVersion` 中；需要重看时，点击左侧边栏左下角的「使用教程」。
- **代理工具独立**：单子代理（`gpt-astra-subagent`）与多代理编排（`phuket-harness`）已移至独立项目 Phuket Agent。Phuket Switch 专注供应商切源、分组与密钥、本地代理与极速模式、直链下载、通道监控和用量分析；旧版数据库可直接打开，无需手动迁移。

### 下载与更新

- **Windows x64**：安装版 `Phuket.Switch.Setup.1.4.0.exe`；便携版 `Phuket.Switch.1.4.0.exe`。
- **macOS**：Apple Silicon 选 `Phuket.Switch.1.4.0-arm64.dmg` 或 `Phuket.Switch.1.4.0-arm64.zip`；Intel 选 `Phuket.Switch.1.4.0-x64.dmg` 或 `Phuket.Switch.1.4.0-x64.zip`。请从[官方发布页](https://github.com/qazplm1208-tech/phuket-switch/releases)下载。

---

## Phuket Switch v1.3.1 · 2026-12-01

- **按任务动态派单与自由选模**：Multi-Agent Harness（预览版）彻底移除预设「职能子代理列表」。主代理按实际任务动态具名创建子代理，从已启用的模型分组中自由选模，并分别为每个子代理指定独立工作区与运行器；仅需按需为分组或模型补充一段简短可选说明。
- **全面完善 Claude Code 与客户端适配**：Harness 运行器列表与默认运行器清晰展示 **Claude Code**，支持 GUI 启动脱离 `PATH` 时的多路径自动探测与 `ANTHROPIC_AUTH_TOKEN` / `ANTHROPIC_API_KEY` 规范化调用；客户端部署列表清晰标示 **Claude（CLI / 桌面端）** 及双端同步路径。

## 下载与更新

- **Windows x64**：安装版 `Phuket.Switch.Setup.1.3.1.exe`；便携版 `Phuket.Switch.1.3.1.exe`。
- **macOS**：Apple Silicon 选 `Phuket.Switch.1.3.1-arm64.dmg` 或 `Phuket.Switch.1.3.1-arm64.zip`；Intel 选 `Phuket.Switch.1.3.1-x64.dmg` 或 `Phuket.Switch.1.3.1-x64.zip`。请从[官方发布页](https://github.com/qazplm1208-tech/phuket-switch/releases)下载。

---

## Phuket Switch v1.3.0 · 2026-11-30

- **独立的 Multi-Agent Harness（预览版）**：按角色为每个子代理选择运行时、连接分组和工作区，支持独立目录、Git worktree 或共享目录。子代理以描述职责的 ID 直接交换契约问题、答案和交接信息；严格沟通规则禁止可自行查证的问题、催进度和无效确认。原「子代理」部署可继续共存。
- **主代理仅派单**：默认由主代理拆分目标、明确验收标准并指派专家，阅读代码、设计、实现和验证由专家在各自工作区完成。每轮自动记录具体实现；需要交接文档、总结或发布说明时，只按需读取一个子代理的记录，不唤醒全队。
- **冲突预防留言板**：并行派单前登记可能互斥的命令和资源。资源被占用时，代理立即取消本次执行、按 FIFO 排队并处理其他工作；收到轮到自己的通知后再执行，完成后才撤下占用公告。

## 下载与更新

- **Windows x64**：安装版 `Phuket.Switch.Setup.1.3.0.exe`；便携版 `Phuket.Switch.1.3.0.exe`。
- **macOS**：Apple Silicon 选 `Phuket.Switch.1.3.0-arm64.dmg` 或 `Phuket.Switch.1.3.0-arm64.zip`；Intel 选 `Phuket.Switch.1.3.0-x64.dmg` 或 `Phuket.Switch.1.3.0-x64.zip`。请从[官方发布页](https://github.com/qazplm1208-tech/phuket-switch/releases)下载。

---

## Phuket Switch v1.2.1 · 2026-11-30

- **Claude CLI 与桌面端合二为一**：供应商切换、本地代理接管与子代理部署共用「Claude」入口。自动检测 Claude Code CLI 和 Claude Desktop，只写入已安装的一端；两者共存时同步双写，并提示配置漂移。升级时自动迁移旧版 `claude-desktop` 记录。
- **全面适配 DeepSeek Harness（`~/.dsh/`）**：供应商切换与代理接管无损写入 `.credentials.yaml` 和 `profiles/desktop/cordis.patch.yml`，保留现有登录、其他模型与 `!!js` 表达式。按供应商协议及模型自动映射 `openai-responses`、`openai-completions`、`anthropic-messages` 或 `google-generative-ai`；重启 DeepSeek Harness 后生效。子代理 MCP 通过 `~/.dsh/cordis.patch.yml` 的 `@deepseek-ai/dsh-mcp-client` 部署，直连下载规则写入 `~/.dsh/AGENTS.md`。

## 下载与更新

- **Windows x64**：安装版 `Phuket.Switch.Setup.1.2.1.exe`；便携版 `Phuket.Switch.1.2.1.exe`。安装版可在「软件更新」检查并安装，便携版请退出后手动替换。
- **macOS**：Apple Silicon 选 `Phuket.Switch.1.2.1-arm64.dmg` 或 `Phuket.Switch.1.2.1-arm64.zip`；Intel 选 `Phuket.Switch.1.2.1-x64.dmg` 或 `Phuket.Switch.1.2.1-x64.zip`。从[官方发布页](https://github.com/qazplm1208-tech/phuket-switch/releases)下载对应架构，退出旧版后替换应用。

---

## Phuket Switch v1.2.0 · 2026-11-29

- **模型自由选择与跨分组多子代理（Astra MCP v1.7.0）**：在「子代理」页从 PhuketAI 分组、已有供应商或手动密钥添加扩展分组。启用的分组及密钥写入 `0o600` 私有 `profiles.json`，支持热加载。主模型可用新增的 `astra_list_profiles` 查看目录，按任务传入 `model` 或 `profile`；仅在一个分组出现的模型会自动路由。同一主模型可并行启动使用不同分组、协议与密钥的后台 worker。「用量 → 子代理」显示各会话与 worker 的分组标识。
- **macOS 打包签名加固**：构建时对整个应用包执行 ad-hoc 重签名；CI 使用 `codesign --verify --deep --strict` 校验两个架构，避免原始签名破损导致的「已损坏」提示。

### 下载与更新

Windows x64 安装版：**`Phuket.Switch.Setup.1.2.0.exe`**；便携版：**`Phuket.Switch.1.2.0.exe`**。安装版可在「软件更新」检查更新；便携版请从[官方发布页](https://github.com/qazplm1208-tech/phuket-switch/releases)下载后手动替换。

macOS：Apple Silicon 选 `Phuket.Switch.1.2.0-arm64.dmg` 或 `Phuket.Switch.1.2.0-arm64.zip`；Intel 选 `Phuket.Switch.1.2.0-x64.dmg` 或 `Phuket.Switch.1.2.0-x64.zip`。退出旧版后将新应用移入「应用程序」。

已有子代理部署请在「子代理」页选中原客户端，点击「部署到所选客户端」，以同步 Astra MCP v1.7.0 和新版分工规则。

---

## Phuket Switch v1.1.6 · 2026-11-29

- **macOS 原生适配（Apple Silicon `arm64` / Intel `x64`）**：标题栏使用原生红绿灯（`hiddenInset`），App / Edit / Window 菜单支持原生快捷键。新增 1024×1024 Dock 图标与 Retina 菜单栏模板图标，左键点击菜单栏图标即可打开菜单。更新检查按架构匹配 DMG 或 ZIP。
  - **物理网卡与代理**：通过 `networksetup`、`netstat`、`ifconfig` 和 `scutil --dns` 识别网卡、路由与 DNS，使用 `IP_BOUND_IF` / `IPV6_BOUND_IF` 绑定物理网卡；通过 `scutil --proxy` 发现系统代理。
  - **Python 与下载器**：自动探测 Homebrew、Python.org 和 pyenv 安装的 Python 3.10+；直连下载器提供 POSIX 启动脚本 `phuket-dl`。
- **PhuketAI 会话标识修复（Astra MCP v1.6.1）**：内置子代理、本地代理（含协议转换）、连通性诊断与测速实验室调用 PhuketAI 官方域名的 `/v1/responses` 时，在 `client_metadata` 中附带稳定的 `session_id` / `thread_id`，修复 `cyber_session_identity_required`（HTTP 400）。第三方 OpenAI 兼容站点不受影响；同时增强错误码脱敏，改善 macOS 路径与 Shell 兼容性。

### 下载与更新

Windows x64 安装版：**`Phuket.Switch.Setup.1.1.6.exe`**；便携版：**`Phuket.Switch.1.1.6.exe`**。安装版可在「扩展与设置 → 偏好设置 → 软件更新」检查更新；便携版请从[官方发布页](https://github.com/qazplm1208-tech/phuket-switch/releases)下载后手动替换。

macOS：Apple Silicon 选 `Phuket.Switch.1.1.6-arm64.dmg` 或 `Phuket.Switch.1.1.6-arm64.zip`；Intel 选 `Phuket.Switch.1.1.6-x64.dmg` 或 `Phuket.Switch.1.1.6-x64.zip`。退出旧版后，将新应用放入「应用程序」。macOS 包未签名；若首次打开被拦截，请先核实来自官方发布页，再到「系统设置 → 隐私与安全性」允许打开。若仍受隔离标记限制，可运行 `xattr -cr "/Applications/Phuket Switch.app"` 后重新打开。

已有子代理部署请在「子代理」页选中原客户端，点击「部署到所选客户端」，即可同步 Astra MCP v1.6.1。

---

## Phuket Switch v1.1.5 · 2026-11-27

- **子代理 1M 上下文与动态调整**：内置 Astra MCP 服务升级为 **v1.6.0**。会话上下文默认仍为 272K，最高可设为 **1M（1,000,000 词元）**；配置面板新增 `400K` 和 `1M` 快捷预设。主模型可在 `astra_run_task` 或 `astra_spawn_worker` 中传入 `max_context_tokens` 指定会话上限。子代理也可通过 `compact_context(action="set_limit", max_context_tokens=...)` 实时调整当前会话上限，自动压缩的触发阈值随之重算。
- **独立「用量」页面**：左侧导航新增「用量」，按来源分别统计：
  - **PhuketAI 账户**：查看当前余额，按今天、近 7 天或近 30 天查看消耗与请求趋势、模型消耗明细及近期调用日志。
  - **本地代理**：汇总最近 1,000 条本地请求日志的输入、输出和缓存 Token，以及平均耗时与首字延迟。缓存命中率仅统计有缓存读数的请求，按输入 Token 加权。
  - **子代理**：从本地快照只读汇总各会话及模型的累计 Token 和缓存命中率，列出会话上下文占比、压缩次数与最近的后台 Worker 记录。Worker 用量不重复计入总量。

### 下载与更新

Windows x64 安装版：**`Phuket.Switch.Setup.1.1.5.exe`**；便携版：**`Phuket.Switch.1.1.5.exe`**。安装版可在「扩展与设置 → 偏好设置 → 软件更新」检查更新；便携版请从[官方发布页](https://github.com/qazplm1208-tech/phuket-switch/releases)下载后手动替换。

已有子代理部署请在「子代理」页重新应用配置：选中原客户端，点击「部署到所选客户端」，即可同步 Astra MCP v1.6.0。

---

## Phuket Switch v1.1.4 · 2026-11-27

- **Gemini 分组**：`0.6 gemini`、`0.35 Gemini` 等分组现可用于 Claude Code CLI 和 Claude Desktop，通过 PhuketAI 的 `/v1/messages` 调用 Gemini 模型；继续支持 Gemini CLI、Antigravity 和 Codex。
- **模型推荐与映射**：仅有 Gemini 模型时，默认模型、Opus 和 Sonnet 优先选择非 Lite 的旗舰对话模型；Haiku 优先使用非 Lite 的 Flash，没有 Flash 时沿用 Sonnet。推荐和映射均排除生图模型。
- **添加配置**：优先预选当前客户端的原生分组；仍可手动选择其他兼容分组并绑定或新建密钥。

### 下载与更新

Windows x64 安装版：**`Phuket.Switch.Setup.1.1.4.exe`**；便携版：**`Phuket.Switch.1.1.4.exe`**。安装版可在「扩展与设置 → 偏好设置 → 软件更新」检查更新；便携版请从[官方发布页](https://github.com/qazplm1208-tech/phuket-switch/releases)下载后手动替换。

---

## Phuket Switch v1.1.3 · 2026-11-26

- **子代理可靠性**：流式响应意外中断时可重试，不执行未收全的工具调用。修复取消任务、多任务等待和会话续跑时的状态处理。
- **物理网卡直连与下载**：区分 DNS 否定应答与临时故障，改善直连隧道关闭；续传前验证文件版本，避免拼接不同内容，并防止并发下载或种子任务覆盖已有文件。
- **本地代理与凭据**：仅在确认请求未送达时才重试推理请求，降低重复计费风险。编辑供应商时，跨来源更改端点须重新指定密钥。
- **配置恢复与接管**：恢复备份时保护现有 Codex 登录和子代理环境变量密钥；修复恢复后接管状态与客户端实际配置不一致的问题。
- **Electron 与更新**：限制桌面窗口加载来源；重启安装更新失败时提示并退出。更新检查与下载独立使用系统网络。
- **界面与状态同步**：Codex 接管期间更改速度或通道会同步模型菜单；区分已配置与代理运行中，未接管也可填充跨协议路由。直连开关跨页同步，下载规则可按所选目标移除，子代理本地端口预设与移除后的草稿保持正确。

### 下载与更新

Windows x64 安装版：**`Phuket.Switch.Setup.1.1.3.exe`**；便携版：**`Phuket.Switch.1.1.3.exe`**。安装版可在「扩展与设置 → 偏好设置 → 软件更新」检查更新；便携版请从[官方发布页](https://github.com/qazplm1208-tech/phuket-switch/releases)下载后手动替换。已部署子代理或直连下载器的用户请重新应用，以同步新版脚本。

---

## Phuket Switch v1.1.2 · 2026-11-25

- **仅 Astra 自动分流**：在 Codex 速度栏一键绑定 PhuketAI 的 `Only astra` 分组（155，参考倍率 0.08x）并开启本地代理接管。保留当前 Codex 供应商；标准与 Fast 的 Astra 请求使用专属密钥，其他模型不变，UltraFast 仍走 Pro500 ultrafast。此功能默认关闭。
- **模型目录**：启用后，代理和 Codex 菜单会列出绑定供应商的 Astra 型号，包括可用的 `gpt-6.2-astra-pro` 及其 Fast 直选项。子代理选用 Astra 模型时，分组列表优先显示 Only astra。

### 下载与更新

Windows x64 安装版：**`Phuket.Switch.Setup.1.1.2.exe`**；便携版：**`Phuket.Switch.1.1.2.exe`**。安装版可在「扩展与设置 → 偏好设置 → 软件更新」检查更新；便携版请从[官方发布页](https://github.com/qazplm1208-tech/phuket-switch/releases)下载后手动替换。

---

## Phuket Switch v1.1.1 · 2026-11-25

- **子代理步数**：取消默认 30 步和最高 60 步的限制。默认 `max_steps=0`，由自动压缩兜底，直到任务完成；显式传入正整数仍可限步，减少任务做到一半需要确认续跑的情况。
- **异步派活**：`astra_spawn_worker` 持久化进度和完整报告，并返回 `watch_command`。主模型在宿主中后台启动该命令后即可结束本回合，完成时会被自动唤醒，无需反复轮询 `astra_wait_worker`。`--wait-worker` 支持多 worker 联合等待，也能检测 MCP 父进程提前退出。
- **网络稳定性**：子代理请求遇到瞬时断流、TLS EOF 或 HTTP 502/503/504 时最多自动重试两次。内置 Astra MCP 服务升级为 **v1.5.0**。

### 下载与更新

Windows x64 安装版：**`Phuket.Switch.Setup.1.1.1.exe`**；便携版：**`Phuket.Switch.1.1.1.exe`**。请从[官方发布页](https://github.com/qazplm1208-tech/phuket-switch/releases)下载。v1.0.0 至 v1.1.0 安装版可在「扩展与设置 → 偏好设置 → 软件更新」检查并安装更新；便携版请退出旧程序后手动替换。升级后请在「子代理」页重新应用配置，以同步 v1.5.0 服务和派活规则。

---

## Phuket Switch v1.1.0 · 2026-11-24

- **AI 直连下载**：在「扩展与设置 → AI 直连下载」按需部署 Python 3.10+ 下载脚本与 Windows 启动器。HTTP(S) 支持断点续传、并行分片与 URL 清单批量并发；可跟随网络直连设置、绑定物理网卡，或仅跳过代理并沿用系统路由。
- **种子与磁力链接**：支持 `.torrent` 与 `magnet:`、Tracker 和 DHT 节点发现、按文件选择、分片校验与续传。
- **下载检查**：可先用 `--info` 探测文件名、大小及续传支持，再按需限速、校验 SHA-256 / MD5 或安全解压。面板可单独自检脚本，也可探测指定的 HTTP(S) 地址。
- **客户端规则**：可向 Codex、Claude Code、Gemini CLI、Antigravity、Windsurf、OpenCode 和 Cline 中的所选客户端写入规则。支持先预览文件差异；写入和移除只调整下载器标记区块，保留其他规则。Cursor、Claude Desktop 等工具可手动复制规则。
- **子代理与恢复**：启用下载器后，在子代理页重新应用即可向 Astra MCP 提供脚本路径。部署和移除前会备份变更，可从「配置备份」恢复规则、脚本及原下载配置。

### 下载与更新

Windows x64 安装版：**`Phuket.Switch.Setup.1.1.0.exe`**；便携版：**`Phuket.Switch.1.1.0.exe`**。请从[官方发布页](https://github.com/qazplm1208-tech/phuket-switch/releases)下载。使用 v1.0.0、v1.0.1 或 v1.0.2 安装版的用户可在「扩展与设置 → 偏好设置 → 软件更新」检查并安装更新。便携版请退出旧程序后手动替换。

---

## Phuket Switch v1.0.2 · 2026-11-24

- **可选网络直连**：PhuketAI 请求、本地代理转发与测速现在可绑定 Windows 物理网卡，用该网卡的 DNS 解析域名，避开 HTTP 代理、TUN/VPN 虚拟路由与 fake-IP DNS。此选项默认关闭，不修改系统代理或路由表。物理模式需要 Python 3.10+；网卡不可用时会报告错误，不会悄悄改走代理。
- **仅跳过系统代理**：无需 Python，桌面后端直接用 Node.js 发送请求。此模式仍使用操作系统的路由和 DNS，不保证避开 VPN。
- **设置与测试**：在「扩展与设置 → 偏好设置 → 网络直连（绕过代理）」选择网卡或自定义 DNS，测试指定网址，查看 HTTP 状态、延迟与实际使用的路径。「本地代理」页可快速开关直连或进入详细设置。
- **子代理同步**：可选择将直连模式同步给 Astra MCP。修改偏好不会写入客户端文件；请前往「子代理」页预览并重新应用。

### 下载与更新

Windows x64 安装版：**`Phuket.Switch.Setup.1.0.2.exe`**；便携版：**`Phuket.Switch.1.0.2.exe`**。请从[官方发布页](https://github.com/qazplm1208-tech/phuket-switch/releases)下载。使用 v1.0.0 或 v1.0.1 安装版的用户可在「扩展与设置 → 偏好设置 → 软件更新」检查并安装更新。便携版请下载新文件，退出旧程序后手动替换。

---

## Phuket Switch v1.0.1 · 2026-11-23

- **子代理切换 API 地址时可直接填写密钥**：将「接口 Base URL」改为其他来源后，下方会立即显示「新地址 API 密钥」，支持显示或隐藏。部署和上游探测只使用为新地址填写的密钥，不会把原地址的密钥发往新接口。如果只更新部分客户端，而其他客户端仍使用 Windows 用户环境变量，可一键改用 `mcp-env` 独立存储，避免跨来源冲突。
- **第三方兼容 API 地址**：子代理请求与模型列表探测现在保留火山方舟 `/api/v3`、智谱 `/api/paas/v4`、阿里云百炼 `/compatible-mode/v1` 和 OpenRouter `/api/v1` 等版本路径。可以粘贴完整接口端点，也可以填写裸域名或中转前缀。常用接口提供快捷按钮，「实际请求」会实时显示最终 URL，方便核对。
- **发版与稳定性**：改进 Windows 8.3 短路径兼容性。安装版、便携版和更新元数据通过单个 GitHub Release 原子发布并校验；本地日志保留测试可在连接意外重置后重试读取。

### 下载与更新

Windows x64 安装版：**`Phuket.Switch.Setup.1.0.1.exe`**；便携版：**`Phuket.Switch.1.0.1.exe`**。请从[官方发布页](https://github.com/qazplm1208-tech/phuket-switch/releases)下载。已安装 **v1.0.0 安装版**的用户可直接在「扩展与设置 → 偏好设置 → 软件更新」检查并安装本次更新。便携版请退出后手动替换程序。

---

## Phuket Switch v1.0.0 · 2026-11-23

首个正式版，面向 Windows x64。Phuket Switch 将 [PhuketAI](https://ai.pukitcore.com) 的账号、供应商、客户端配置与本地代理整合到一个桌面工作台。

### 本版内容

- **六类客户端**：管理 Claude Code、Codex、Claude Desktop、Gemini CLI、Antigravity 和 Grok / 国产（GPT 原生）供应商；支持配置预览、切换和连通性诊断。
- **本地代理与模型路由**：支持按客户端接管、故障转移、按模型路由、Anthropic Messages 与 OpenAI Responses 的 JSON / SSE 转换，以及 Gemini 原生转发。支持标准、Fast、UltraFast 预设与 Codex 模型目录同步。
- **PhuketAI 工作台**：支持账号登录、双重认证、分组和密钥管理、余额与用量、充值订单和兑换、渠道监控及模型测速。
- **自定义模型子代理**：内置 Astra MCP 服务 **v1.4.0**；支持四种模型协议、只读与编辑模式、并行任务和会话恢复。九种 Harness 可按需部署。支持模型主动分块压缩、保留最近交互及自动全量压缩。
- **扩展与恢复**：管理 MCP 服务、系统提示词和本地 Skills；为 Codex / Claude 配置生图提示词。可预览脱敏差异、恢复配置备份，并从 CC-Switch 只读导入供应商。
- **桌面与升级**：支持托盘操作与浅色 / 深色主题。从本版开始，安装版可通过 GitHub Releases 检查、下载并在退出时安装更新，也可确认后立即重启安装。便携版提示新版下载地址，不覆盖运行中的程序。启动检查可关闭。
- **已有配置**：保留 Windows 应用标识；首次打开时自动迁移官方旧端点，保留路径、自定义供应商及其他偏好设置。

### 下载

在本页 Assets 中选择 **`Phuket.Switch.Setup.1.0.0.exe`**（安装版，推荐）或 **`Phuket.Switch.1.0.0.exe`**（便携版）。`latest.yml` 与 `.blockmap` 供更新器使用，无需手动打开。两个版本均未进行 Windows 代码签名，请只从[官方发布页](https://github.com/qazplm1208-tech/phuket-switch/releases)下载。使用子代理需另备 Python 3.10 或更高版本。
