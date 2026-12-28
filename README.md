# Phuket Switch

> **[Rust 原生预览版 2.0.0-preview.3](https://github.com/qazplm1208-tech/phuket-switch/releases/tag/v2.0.0-preview.3)** · [打开原生版指南](native/README.md) · [构建及打包](native/packaging/使用说明.md) · [原生源代码](native/src/)
>
> 预览版用 Rust 实现桌面窗口、托盘、代理及业务逻辑。安装包不含 Electron、Node、Python 或 WebView。原生版可用 `--preview` 与旧版隔离体验，默认启动则复用本机业务库和管理端口。目录中原有 TypeScript、前端、Electron 和 Python 是 1.x 正式版与回归参考；下文的版本、更新源和安装说明仅对应 1.x。两条发行线相互独立。

## 1.x 正式版

**v1.5.14 · Windows x64 / macOS arm64（Apple Silicon）与 x64（Intel）**　[下载正式版](https://github.com/qazplm1208-tech/phuket-switch/releases/latest) · [更新日志](CHANGELOG.md) · [本地 API](shared/api-contract.md)

Phuket Switch 是面向 [PhuketAI](https://ai.pukitcore.com) 的 Windows 和 macOS 桌面工作台。在本机管理供应商、切换客户端、接管代理、检查分组额度与渠道状态；也可为不同工具配置自己的兼容端点。

## 1.5.14 对话接续、用量与反馈

- 切换官方订阅与 API 后，到「用量 → Codex 官方 → 接续旧对话」选择需要的对话。核对来源、目标与预览后再创建分支。原对话不变，后续内容不双向同步。
- 「用量 → 本地代理」区分加权命中率、有效配对数、最近一次有效命中和账单实扣。未上报不等于零，缓存命中率不能换算成省下的钱。
- 左下角「反馈与建议」支持本机草稿、脱敏预览和导出。只有确认提交才发往私有收件箱。无需 GitHub 账号，查询码请妥善保管；若未确认送达，先用原码查看进度。
- Windows 更新清单或差分块表异常时会尝试同版本的备用入口，并保留上次已验证的可安装包。

## 1.5.13 请求重试与弱网更新

Windows 安装版支持差分和完整安装包断点续传。网络中断时会自动重试，可在「扩展与设置 → 偏好设置 → 软件更新」查看进度或手动继续下载。旧版首次升级仍使用旧更新器；若无法更新，可从[正式发布页](https://github.com/qazplm1208-tech/phuket-switch/releases/latest)下载 Windows 安装包，退出旧版后按原路径升级。

已移除「本地代理」的 OpenAI WebSocket 勾选项。新配置默认使用 HTTP 流式连接，已有接管和连接配置继续生效。

Switch 不再按请求内容、编号或幂等键拦截重复提交。客户端重发会作为新请求转发，包括上一次仍在执行、已完成、部分输出或限流时。每次提交都可能产生费用或触发工具操作。上游返回的 409 和 429 仍会显示，限流时请按上游建议等待。

「本地代理 → 报错自动重试」只控制代理在**单次请求内**的恢复行为。已有输出、工具调用、非零用量或结果不明时，代理不会自行重放。若响应中途断开，请先核对上一次结果。

## 1.5.12 修复 Codex 续聊 400

部分 PhuketAI 线路能命中隐式缓存，却会拒绝额外的缓存对照参数或显式断点，表现为首轮正常、续聊返回 400。新版按线路和模型分别确认这两项能力，保留客户端的缓存键、原始消息、工具及已有配置。无需降级 Codex 或手动清除缓存。

使用 WebSocket 时，Codex 压缩后可能在同一连接切换上下文窗口。代理会让新窗口使用独立的上游连接，并在回退到 HTTP 时同步窗口编号。若仍报 400，请在「本地代理 → 请求日志」导出脱敏报告，注明 Codex 版本和触发步骤。

## 原生音视频输入

- 「本地代理 → 代理与接管 → 本地音视频」默认允许所有本地目录。本轮用户附加音视频或提及其完整本地路径时，代理会自动读取并发给供应商。可关闭读取，也可填写目录来限制范围。已有的目录限制会保留，清空并保存即可取消。
- 仅 Astra 使用 OpenAI Responses 原生音视频协议。代理将完整视频（含音轨）上传至该分组的 Files 接口，并以 `input_video_reference` 和 `video_read` 提交。音频使用 `input_audio`，通过 `audio_url` 或 `file_id` 传入。若上游拒绝媒体，直接返回错误。
- 2026-12-25 使用 `gpt-6.3-astra` 和合成样本，在「仅 Astra」（155）和普通「Pro 500」（49）上，独立 WAV、MP3、服务端上传的带声和无声 MP4 都能得到正确回答。普通 Pro 500 的客户端视频读取模式返回 400，不能将服务端测试结果当作默认客户端模式也可用。测试只验证当时线路的输入和结果。

## 1.5.8 DNS 预选与连接预热

启动时会为直连和已有代理分别比较入口，提前建立可复用的连接。在「本地代理 → 代理与接管 → 网络优化」展开「DNS 对比」即可查看选中原因。功能默认开启，可随时关闭。[查看适用范围和缓存规则](#dns-预选与连接预热)

## 会话对账与通道健康度

| 想了解的问题 | 在哪里看 |
|---|---|
| 同一请求发了几次，Fast 是否生效？ | 「本地代理 → 请求日志」分别显示客户端要求、代理发出和上游返回的档位，以及发送次数、重试和回退原因。 |
| 这段对话花了多少？ | 登录 PhuketAI 后打开「用量 → 本地代理」，选择会话查看实扣、缓存读写费和计费档位。缓存费已包含在实扣里。 |
| 哪个分组更稳定？ | 「通道监控 → 本机分组健康度」按最终分组展示成功率、首字延迟中位数、断流率和按输入词元加权的缓存读取率。取消和未发送请求不计入成功率。 |
| 如何反馈问题？ | 在左下角「反馈与建议」预览后提交，或只导出本机文档。「本地代理 → 请求日志」或「AI 配置助手 → 离线救急工具箱」可导出中文 Markdown 报告，包含最近 100 条请求概要和已有的网络检测结果。报告使用临时代号，不含对话正文、账号、密钥、地址或上游错误原文。 |

**会话对账范围**采用最近 1,000 条本地记录和最多 10 页网站账单。仅将分组、模型、时间和词元用量能双向唯一匹配的记录计入合计。待核对、尚未入账或缺少明细的记录不推算费用。会话使用本地匿名标记，应用重启前后可能分开显示。核对本身不调用模型。

## 1.5.6 WebSocket 断线恢复与 502 排查

当上游 WebSocket 在回复完成前异常断开，Switch 会让同一供应商、凭据、网络出口和模型的后续新请求在 5 分钟内暂用 HTTP。断线时 Switch 不会自行重放已经发出的推理请求。Codex 仍可能主动重试，涉及执行命令或修改文件时请先确认上一次任务的结果。

1. 在「本地代理 → 请求日志」检查失败记录。若 WS → WS 连续报 502，而同一供应商和模型的 HTTP 请求成功，可在「AI 配置助手 → 一键全面体检」按提示改用 HTTP。
2. 完全退出并重开 Codex，保留原对话，发一条短消息验证。临时回退时可见 WS → HTTP，手动切换后应见 HTTP → HTTP。确认最新记录为 200、完成，且客户端收到回复。若 HTTP 也失败，到「测速实验 → 连接检测」核对在线和本地结果，检测可能计费。

## 1.5.5 连接与后台缓存优化

OpenAI Responses 新配置默认使用 HTTP 流式连接。升级不会重置已有接管和连接设置。Codex 更新后，添加官方账号或刷新额度时会重新检查程序路径。

通过 Switch 转发的 GPT-5.6 及更新模型的原生 Responses 请求默认使用后台缓存策略。无需在界面开启，启动应用不会额外发送付费检测或预热请求。直连的 Codex 官方订阅、跨协议翻译和 UltraFast 专用分组不受影响。原有用量页仍按上游上报的缓存读取量统计。

- 有可靠会话标识时，程序仅在同一供应商、密钥和模型下对照上次完成的响应。没有返回诊断结论不代表没有缓存读取。
- Codex 压缩后可能给工具清单重新编号。本地比较会忽略清单的外层编号，保留工具定义、参数和顺序检查。转发时沿用原始编号。
- PhuketAI 仅 Astra 分组收到缺少 `prompt_cache_key` 的 Astra 请求时，会按供应商、分组、客户端、模型和会话补一个稳定键。已有键原样保留。没有明确的会话标识、切到备用线路或使用其他服务时不补键。
- 在保留自动缓存的前提下，对连续出现、前文未变化的长文本块最多加一个断点。程序优先沿用已有缓存设置，不改消息角色、内容、顺序、顶层指令、速度档位或有效期。供应商可能对缓存写入单独计费。
- PhuketAI 各分组默认保留隐式缓存。额外的诊断对照和显式断点只在相应能力已被确认，或通过本地管理接口明确开启后使用。已有缓存读取、写入或单次 HTTP 200 均不足以证明两项扩展可用。第三方供应商的默认策略不变。
- 如果服务明确拒绝程序添加的参数，程序会为这条线路和模型暂停该参数 24 小时。只有尚未开始交付，且上游明确报告参数错误、没有输出和用量时，才会恢复一次。恢复时保留已被接受的同会话键，除非被拒绝的正是键本身。断线、超时或已经开始生成均不会因缓存功能重发。
- 会话对照最多保留 512 条，30 分钟后不再用于比较。响应编号及内容摘要只保留在内存。清空日志或停止代理会重置对照。关闭请求日志后仍能优化缓存，不写入新日志。

参考 [OpenAI 提示缓存](https://developers.openai.com/api/docs/guides/prompt-caching) 和 [原生诊断](https://developers.openai.com/api/docs/guides/prompt-caching/diagnostics)。实际支持范围和扣费以供应商为准。

## 1.5.4 Codex 官方账号与额度（桌面端）

打开「供应商 → Codex → 官方账号与额度」，也可以从「用量 → Codex 官方」进入。无需登录 PhuketAI。

1. 首次打开时会识别本机 Codex 的 ChatGPT 登录，查询当前账号的套餐、剩余额度和本地重置时间。只显示官方返回的时间窗口，额外点数与 PhuketAI 余额分开计算。
2. 点「添加账号」在系统浏览器完成官方登录。添加或刷新备用账号不会改变当前账号。点「刷新全部」可更新各账号的额度，查询失败会标明上次成功时间。
3. 选「切换账号」或「使用官方订阅」，确认后再等当前任务结束，完全退出并重启 Codex。切回中转时，在「供应商 → Codex」点「切到供应商」，会恢复此前的接管方式。
4. 「移除备用账号」只删除本机副本。备用登录使用系统加密，当前登录仍由 Codex 管理。请勿分享登录文件或账号存储目录。

需要本机安装支持 [App Server 登录与额度查询](https://learn.chatgpt.com/docs/app-server) 的 Codex 桌面端或 CLI。切换功能面向默认目录下的[文件凭据](https://learn.chatgpt.com/docs/auth)。独立 `CODEX_HOME`、系统钥匙串、原生多账号存储或自定义官方服务地址不会被覆盖。

## 网络优化

打开「本地代理 → 代理与接管」或「扩展与设置 → 偏好设置」，在「网络优化」点击「一键诊断」。报告可直接复制。启动时会检查当前服务的模型列表和首页，不发送模型密钥、对话内容或推理请求。系统代理自身要求的认证只会发给已配置代理。

| 策略 | 说明 |
| --- | --- |
| 沿用原设置 | 默认。保留原有直连开关、代理和例外规则，可随时恢复。 |
| 仅直连路径 | 已启用物理网卡时沿用物理网卡桥，否则使用不显式指定代理的系统路由，可能经过 TUN。 |
| 仅已有代理 | 需确认当前已配置的 HTTP(S) 代理。代理失效时不回退直连，代理地址有变化须再次确认。 |
| 自动择优 | 需同时批准两个出口。按 API 首次及再次请求的平均延迟比较。差异需至少 80 ms 且达到 20%，5 分钟保持期内不因小幅波动切换，明确失效除外。启动、手动诊断、距上次检测满 10 分钟后的新请求会触发复查。 |

- 仅影响本程序发往当前 PhuketAI 服务源的请求。第三方供应商、更新下载器、系统代理、DNS 与 Hosts 不变。显式环境代理优先，命中强制代理策略时不检测直连。
- API 返回 401 表示登录前已到达鉴权入口，不能证明模型可用。首页用 HEAD 检查，不测试登录、静态资源、生成速度或账单。代理隧道耗时可能包含代理侧的 DNS 和目标建连，无法单独拆出。
### DNS 预选与连接预热

默认开启，可在「网络优化」关闭。启动时后台比较入口，预选未完成时，业务请求走原线路。关闭后清除优选缓存，保留原有出口设置和基础诊断。

- **直连**会比较原有解析、[阿里 DNS](https://alidns.com/)、[腾讯 DNSPod](https://cloud.tencent.com/document/product/302/110744)、[Cloudflare](https://developers.cloudflare.com/1.1.1.1/ip-addresses/) 和 [Google](https://developers.google.com/speed/public-dns/docs/using)。额外查询仅限 `ai.pukitcore.com`。发现 Fake-IP、内网地址或隧道迹象时，跳过系统直连预选。物理网卡直连使用所选网卡解析和建连。
- **已有代理**会比较原有隧道与经同一代理访问的 [Cloudflare 加密 DNS](https://developers.cloudflare.com/1.1.1.1/encryption/dns-over-https/make-api-requests/dns-json/) 和 [Google 加密 DNS](https://developers.google.com/speed/public-dns/docs/doh/json)。强制代理只预热原有隧道，保留代理的解析规则，不尝试直连。
- 展开「DNS 对比」查看解析、API 首次响应与合计耗时。相同地址合并测量，优先选合计耗时较低且复测通过的入口。跳数只供参考，`≤` 表示上限，目标未回复或无法观察代理内部路径时显示“未知”。
- 优选结果仅存在本机内存，最多保留 120 秒，并遵循更短的已知 DNS 有效期。直连和代理各自缓存。网络环境改变、出口切换或建连失败会使对应结果失效。新连接保留原域名和 TLS 校验，已有流式请求不会为换入口重发。

## 1.5.2 升级说明

- 旧生图提示词改用本机代理，保留用户自定义内容。首次打开会清理受管区块，已发送的历史对话及旧备份可能仍含旧密钥，建议轮换。脚本生图需要先启动本地代理。
- 「用量 → 本地代理」可筛选会话和上游传输。会话标签由进程临时密钥生成，不记录会话原文。仅在上游提供档位时显示实际值。缓存命中率按输入词元加权。
- AI 助手执行写操作前会请求确认，确认仅对当前批次有效，两分钟后过期。此前已确认并完成的变更不随取消撤销。

## 安装与更新

从[官方 GitHub Releases](https://github.com/qazplm1208-tech/phuket-switch/releases) 的 **Assets** 中选择适合你设备的版本。

| 发行包 | 首次使用 | 之后怎样更新 |
| --- | --- | --- |
| `Phuket.Switch.Setup.1.5.14.exe`（NSIS 安装版） | 运行安装向导，选择目录，使用开始菜单或桌面快捷方式启动 | 默认在后台下载并校验更新，正常退出应用时静默安装。也可在「偏好设置 → 软件更新」确认立即重启安装，或关闭「后台静默更新」改为手动下载和安装。 |
| `Phuket.Switch.1.5.14.exe`（便携版） | 将单文件放到可写目录，直接运行，无需安装 | 同一面板会显示新版说明和下载入口。下载后退出旧程序，再手动替换；不会自动覆盖运行中的文件。 |
| `Phuket.Switch.1.5.14-arm64.dmg` / `Phuket.Switch.1.5.14-x64.dmg`（macOS） | Apple Silicon 选 `arm64`，Intel 选 `x64`。打开磁盘映像，将 Phuket Switch 拖到「应用程序」。 | 「软件更新」会在浏览器中打开对应架构的新版下载；退出旧版后手动替换应用。 |
| `Phuket.Switch.1.5.14-arm64.zip` / `Phuket.Switch.1.5.14-x64.zip`（macOS） | 选择同架构的 ZIP，解压后把 `.app` 移到「应用程序」。 | 与 DMG 相同，不会在后台安装。 |

macOS 应用包包含完整的 ad-hoc 签名，但未做 Developer ID 签名或公证。若从浏览器下载后因隔离标记无法打开，先核实应用来自上述官方 Release，再运行 `xattr -cr "/Applications/Phuket Switch.app"` 并重新打开即可。无需自行重签名或关闭系统 Gatekeeper。

桌面版自带 Electron 和后端。物理网卡直连和 AI 下载脚本需要 Python 3.10+；macOS 可用 Homebrew 安装：`brew install python@3.13`。若未自动检测到，可在启动后端前将 `PHUKET_SWITCH_PYTHON` 设为 Python 解释器的绝对路径。仅让桌面后端跳过系统代理不需要 Python。便携指程序免安装，业务数据默认仍在当前用户的 `~/.phuket-switch/`。首次运行可在「供应商」添加兼容端点，或先登录 PhuketAI 选择分组密钥；预览 Diff 后再决定是否写入客户端。关闭窗口会收起到托盘，**退出 Phuket Switch** 才会关闭自有后台。

**弱网更新**　在「扩展与设置 → 偏好设置 → 软件更新」查看下载进度或下次重试时间。默认启动 8 秒后检查，正常时每 4 小时一次。失败后等待 30 秒、2 分钟、5 分钟、15 分钟、30 分钟，之后最多每小时一次。断网后恢复可提前重试；服务器要求等待更久时优先遵守。关闭自动检查可停用定时任务，仍可手动检查。

- Windows 安装版优先复用上一版安装包中的相同数据块。缺少安装包或差分信息时下载全包。弱网中断后保留已写入部分，重启后取得匹配清单仍能续传；若服务器不支持分段请求，则从头开始。损坏的文件不会安装。
- 检查版本和下载仅使用本项目 GitHub Releases 和 GitHub 官方 API，沿用系统网络，不发送应用登录信息或模型密钥。若所有入口长期无法访问，仍需先恢复网络，或通过可信设备取得正式安装包。便携版与 macOS 仍需手动替换。
- 安装包未做 Windows 代码签名，更新器使用 `latest.yml` 中的 SHA-512 校验安装包完整性；这不等同于发布者签名。安装或替换前请先完成本地代理上的活跃请求。

## 能力一览

| 范围 | 支持内容 |
| --- | --- |
| 六类客户端 | Claude（CLI / 桌面端）、Codex、Gemini CLI、Antigravity、DeepSeek Harness、Grok / 国产（GPT 原生）。切换供应商前可预览配置差异。Claude 也可通过 Anthropic Messages 使用 PhuketAI Gemini 分组的模型。 |
| AI 配置助手 | 内置零依赖轻量 Harness，默认使用 DeepSeek 分组（可随时切换其他分组、本地供应商或自定义端点），用大白话打字即可自动完成配置与故障排障；常驻零模型依赖「离线救急工具箱」，断网或余额不足也能一键体检、检查 DNS、切直连、重启代理或回滚备份。 |
| 本地代理 | 按客户端接管、故障转移、模型路由、标准 / Fast / UltraFast 与 Codex 目录同步。OpenAI Responses 默认使用 HTTP，支持 SSE 流式输出。升级保留已有连接配置。支持 Anthropic Messages ↔ OpenAI Responses 跨协议转换与 Gemini 原生转发。 |
| Astra 分流 | 默认关闭。在 Codex 速度栏选择「一键配置并启用 Only astra」可复用或新建分组密钥并开启代理接管。标准 / Fast 的 Astra 模型优先使用 Only astra（分组 155，参考倍率 0.08x）；其他模型仍走当前分组，UltraFast 仍走 Pro500 ultrafast。 |
| 网络直连 | 默认关闭。「扩展与设置 → 偏好设置」可绑定 Windows 或 macOS 物理网卡（Wi-Fi / 有线网卡）、自选 DNS 并测试直连；也可仅跳过 HTTP 代理，沿用系统路由。在「本地代理」可快速开关。 |
| AI 直连下载 | 在「扩展与设置 → AI 直连下载」部署可选脚本，向八种 AI 客户端写入可单独移除的标记规则。支持 HTTP(S) 断点续传、并行分片、批量并发、`.torrent` / `magnet:`、哈希校验、限速、安全解压与元数据探测；可预览变更并从配置备份恢复。 |
| PhuketAI 账号 | 密码 / Token / 桌面网页登录、双重认证、分组与密钥、余额与用量、充值与订单、兑换、渠道状态及连通性 / 测速诊断。 |
| 用量 | 左侧「用量」页可按时段查看 PhuketAI 账户消耗与调用明细，以及本地代理请求的 Token 和延迟。 |
| 扩展与生图 | MCP 服务、提示词预设、Skills 浏览；Codex 原生生图与编辑，Claude Code / 旧版 Codex 生图提示词适配；配置备份恢复和 CC-Switch 只读导入。 |
| 软件更新 | 标题栏与托盘展示更新状态；NSIS 支持分块下载、校验及重启安装。便携版、macOS 与 Electron 开发模式在浏览器中下载新版，找不到对应安装包时打开发布页；普通浏览器不调用本机安装接口。 |

## Claude 与 DeepSeek Harness

「Claude」是供应商切换和本地代理接管的共同入口。只检测到 Claude Code CLI 或 Claude Desktop 时，仅更新该端；两者共存时同步更新。供应商页会列出检测结果，配置不一致时可预览 Diff 再「同步写入」。未检测到任一端时默认写入 CLI。升级会自动迁移旧版 `claude-desktop` 记录。

选择 **DeepSeek Harness** 时，PhuketAI 分组会带入协议和地址；自定义供应商可选 OpenAI Responses、Anthropic Messages 或 Gemini 原生协议。切换供应商或接管代理会更新 `~/.dsh/.credentials.yaml` 与 `~/.dsh/profiles/desktop/cordis.patch.yml`，保留原有登录、其他模型和 `!!js` 表达式。重启 DeepSeek Harness 后生效。「AI 直连下载」将下载规则写入 `~/.dsh/AGENTS.md`。

## 架构与数据安全

- `electron/` 管理桌面窗口、托盘和更新。渲染层使用受限 preload 接口，主进程检查窗口、主框架和来源。安装前关闭托盘、登录窗口与**本实例启动的**后端，不终止独立启动的服务。
- `web/` 是 React 界面，`server/` 是 Node.js + SQLite 本地后端；`shared/` 保存类型、端点与契约。管理服务默认 `127.0.0.1:15720`，推理代理默认 `127.0.0.1:15722`，均只绑定回环地址。不要将端口转发到公网。
- `~/.cc-switch/` 只读，不写入源库；WAL 数据库通过私有副本读取。配置写入限定在受管理路径，使用临时文件后原子替换。可在偏好设置控制切换前备份，从「配置备份」恢复。
- 管理视图与 Diff 隐藏密钥，代理日志记录元数据而不是提示词。**脱敏不等于加密**：本机数据库、配置及备份可能包含可用凭据，请限制目录访问，不要将其上传到问题单或仓库。
- 已保存的官方旧端点会在 SQLite 初始化事务内更新为 `https://ai.pukitcore.com`，保留 `/v1` 等路径；第三方域名不会被替换。

## 开发、测试与打包

Windows 与 macOS 开发环境均使用 **Node.js 24.x**、npm 和 **Python 3.13**（服务最低要求 3.10）。在仓库目录中**先隔离再运行**。Windows 使用 PowerShell：

```powershell
$fixture = Join-Path ([IO.Path]::GetTempPath()) ('phuket-test-' + [guid]::NewGuid())
$env:PHUKET_SWITCH_USER_HOME = Join-Path $fixture 'home'
$env:PHUKET_SWITCH_HOME = Join-Path $fixture 'db'
New-Item -ItemType Directory -Force $env:PHUKET_SWITCH_USER_HOME | Out-Null
$env:PYTHONUTF8 = '1'
$env:npm_config_cache = Join-Path (Get-Location) '.npm-cache\npm'
$env:npm_config_logs_max = '0'
$env:npm_config_update_notifier = 'false'
npm.cmd ci
```

macOS 在单独的终端中准备测试目录：

```sh
fixture=$(mktemp -d)
trap 'rm -rf "$fixture"' EXIT
export PHUKET_SWITCH_USER_HOME="$fixture/home" PHUKET_SWITCH_HOME="$fixture/db"
mkdir -p "$PHUKET_SWITCH_USER_HOME" "$PHUKET_SWITCH_HOME"
npm ci
```

`npm run dev` 启动前后端热更新。`npm run build` 构建 `dist/`；`npm run desktop:start` 启动桌面模式。如果首次开发运行缺少 Electron 可执行文件，可运行 `node node_modules/electron/install.js`。

在**同一隔离终端**执行完整验证。下例使用 PowerShell；macOS 将 `python` 替换为 `python3.13`，将 `npm.cmd` 替换为 `npm`。测试使用临时目录和本地模拟上游，不需要真实 API 密钥或 GitHub 发布权限。设置 `PHUKET_SWITCH_USER_HOME` 后，Windows 用户环境变量操作不会写入真实注册表。

```powershell
python -m py_compile direct/direct_dns.py direct/direct_net.py direct/direct_bridge.py direct/direct_torrent.py direct/direct_download.py
python -m unittest discover -s direct -p "test_*.py" -v
node scripts/api-contract.mjs --check
npm.cmd run typecheck
npm.cmd test
npm.cmd run build
```

本地打包请在对应系统上运行 `npm run dist:win` 或 `npm run dist:mac`（均为 `--publish never`，无需 `GH_TOKEN`）。Windows 的 `release/` 下应有两个 `.exe`、安装包的 `.blockmap` 和 `latest.yml`；macOS 会生成 `arm64` 和 `x64` 各一份 DMG 与 ZIP。`win-unpacked/resources/app-update.yml` 是内嵌更新源配置，不单独上传。完成测试并退出应用后，可删除临时测试目录；上述 macOS 终端退出时会自动清理。

维护者发版时同步 `package.json`、锁文件、`shared/constants.ts` 中的版本与变更记录，验证后推送对应的稳定标签（如 `v1.5.14`）。[发布工作流](.github/workflows/release.yml) 在 Windows 和 macOS 分别检查标签、运行测试并打包；Windows 和 macOS 独立上传产物到同一个 GitHub Release。也可对已有标签手动运行。不要把发布令牌写入应用或配置文件。
