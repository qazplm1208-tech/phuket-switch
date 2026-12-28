# Phuket Switch 原生版

**2.0.0 · Rust 正式版** · [下载与发行说明](https://github.com/qazplm1208-tech/phuket-switch/releases/tag/v2.0.0) · [1.x 旧版说明](../README-1.x.md)。

桌面用 Rust 和 egui/eframe 原生绘制，窗口、托盘、管理接口、SQLite、模型代理在同一进程。桌面不依赖浏览器、Electron 或 Node。执行下载、媒体解码和官方订阅操作时按需调用辅助程序。

[版本验收与性能数据](验证说明.md) · [离线打包](packaging/使用说明.md) · [构建与发布工作流](../.github/workflows/native-preview.yml)

## 在一个客户端里选多家供应商的模型

在「供应商」选客户端，再选右上角的连接模式。问号可查看三种模式的区别。

| 模式 | 谁来选线路 | 适合的情况 |
| --- | --- | --- |
| 直连 | 客户端直接访问当前供应商 | 只需要一家供应商，不需要本地转发 |
| 路由 | Switch 按已有规则转发 | 使用模型映射、故障转移或协议转换 |
| 聚合 | 你在客户端选模型，同时选定来源 | 想在同一份模型列表中切换供应商，或比较两个分组的同名模型 |

1. 先添加兼容的 API 供应商并选定主线路。聚合读取已保存的默认模型、可用模型和适用的模型映射。若列表不全，请先更新相应供应商的模型列表。
2. 点「聚合」，勾选来源，右侧按模型或供应商搜索。主线路始终保留，额外的跨协议线路需要手动加入。GPT Native 作为可选来源，在 Codex 下管理，不单独接管。官方登录不是 API 供应商；从官方订阅切换到 API 要另行确认。
3. 点「下一步」核对成员与模型数，再应用。路由与聚合会启动或复用本地代理，使用期间请保持 Switch 运行。配置或原线路发生变化时，请刷新预览再确认。
4. 在客户端选择模型。以 Codex 为例，打开 `/model`，同名模型按来源区分。若连供应商名称都相同，可用两边一致的方括号短编号核对，或在 Switch 搜索框输入编号。**如果列表没刷新，等当前任务结束后完全退出并重新打开 Codex。** 已运行的引擎可能继续使用旧目录。
5. 再点「聚合」可以更改成员。选「路由」恢复原规则，或选「直连」让当前客户端直连供应商。要回到 Codex 官方订阅，请使用官方账号入口；切为直连并不等于恢复官方订阅。

### 客户端差别

- Codex 写入原生模型目录。Claude Code 聚合期间使用专用网关地址并启用发现，桌面端使用独立入口。两者支持在兼容的文本请求上转换 Responses 与 Messages；专属压缩、上传等接口不能跨协议转换。
- Gemini CLI、Antigravity CLI 使用兼容的 Gemini 来源；Gemini CLI 写入默认模型，其他模型由本地目录提供。DeepSeek Harness 只列出与当前接口类型兼容的来源。不同版本的客户端不一定都提供相同的模型菜单。
- 供应商重名或提供同名模型时，按模型及来源选择。非主线路使用本地标识，Switch 转发前还原真实模型。失效标识不会退回其他供应商。变更来源后，只有旧响应编号、没有完整上下文时，请新开会话或带完整历史重试。
- 外部工具使用 `/v1/files` 时，请在请求头 `x-phuket-model` 或查询参数 `model` 中带上本地模型 ID，上传、读取和删除应指定同一来源。没有模型提示时只用主线路，不会尝试其他账号。
- 聚合不做多路并发询问、比价或跨成员故障转移。模型清单在本地生成；实际推理按选中来源计费。生图和视频生成不加入对话模型目录。

## 外观与常用功能

[2.0.0 变更说明](发行说明.md)

- 默认保留经典主题。打开外观设置，可调磨砂玻璃透明度、模糊、配色、圆角及壁纸焦点；可选内置「云上白龙守望者」或本机图片。
- 切换官方订阅与 API 后，到「用量 → Codex 官方 → 接续旧对话」选择需要的对话。核对来源、目标与预览后再创建分支。原对话不变，后续内容不双向同步。
- 「用量 → 本地代理」区分加权命中率、有效配对数、最近一次有效命中和账单实扣。未上报不等于零，缓存命中率不能换算成省下的钱。
- 左下角「反馈与建议」支持本机草稿、脱敏预览和导出。只有确认提交才发往私有收件箱。无需 GitHub 账号，查询码请妥善保管；若未确认送达，先用原码查看进度。

### 配置恢复与线路核对

在「扩展与设置 → 配置备份」或 `Ctrl+K` 搜索“恢复”即可预检具体快照。快照记录的是**执行所列操作之前**的内容。恢复时会先备份现状并再检查一次。快照依赖的代理已停时，先启动本应用的同一端口；不准备接管时，请改选直连快照。旧快照的原供应商无法可靠识别时，按页面提示核对，不自动选择陌生线路。

备份列表和救急工具箱显示同一个短编号。恢复前会显示当前拟用的上游源站和默认模型。旧版接管文件没有历史上游地址：Codex、DeepSeek Harness 仅在供应商名与模型能唯一匹配时还原，并提示核对；缺少证据或有多个候选时，改从「供应商」手动选择原线路并同步。新版会拒绝恢复目标地址、协议、分组或默认模型已变化的接管快照。恢复提示词时，按客户端单独核对原预设与正文；已编辑或删除的预设不被回写。

在「本地代理 → 跨协议路由」填充缺少的映射。多条候选时依次优先选择对应客户端的当前分组、其他兼容客户端的当前分组，再按原优先级与创建顺序选择。可在确认前单独改选或跳过；不自动改写已保存的规则。旧规则固定到非当前分组时，编辑前先核对目标。

旧接管快照上的供应商编号不能证明历史地址。请核对恢复预览中的**当前供应商地址**（包含可安全展示的路径）。预览后改址必须重新确认。选择「稍后处理」只保存偏好，工作台会持续提示未同步的默认模型，直到明确确认同步。不根据工作台的展示值推断客户端进程已重启。

使用「本地代理 → 请求日志」查看本地保留的全部记录（最多 1,000 条）。文件接口在“文件”中单列，保留原状态但不计入模型用量；不会擅自将旧记录中的 499 改为成功。脱敏故障报告默认只含最近 100 条摘要。日志先在内存中可见，再由后台批量写入。SQLite 被临时锁定时，最近 1,000 条仍可查，解锁后自动补写。正常退出时若锁还没释放，仅把未写入的脱敏日志元数据留在数据目录的 `native-pending-logs.jsonl`，下次启动按记录编号去重并恢复，不会重发请求。异常断电或磁盘不可写时，内存中的记录可能丢失。Files 成功标签“代理已读完”只表示代理收完上游响应，无法确认客户端落盘结果。

## 先看界面

| 入口 | 用途 |
|---|---|
| `phuket-switch.exe --demo` | 临时示例，展示供应商、分组、额度、日志等合成数据；不登录，不发送模型请求，退出清理演示目录。 |
| `phuket-switch.exe --preview` | 独立体验，使用本地应用数据目录下的 `Phuket Switch Native Preview`，首次选择单独的代理端口。此模式的配置写入隔离目录，不会替你切换日常客户端。主动登录、充值、创建密钥或调用模型仍是实际操作。 |
| `phuket-switch.exe` | 日常模式，读取原有工作区；默认使用 127.0.0.1:15720 和已保存的代理端口。若 1.x 在运行，先完成请求再从托盘退出旧版。不要同时让两版管理同一批文件。 |
| `--profile <目录>` | 开发验证：分别在该目录的 home、data 子目录处理模拟客户端和 SQLite，默认随机管理端口。 |
| `--headless` | 只运行管理 API 与代理，不创建窗口或托盘。可配合 `--port` 指定管理端口。 |

Windows 源码工作区使用 `PhuketSwitch-Native.cmd` 启动原生程序；原来的 `PhuketSwitch.bat` 仍供 1.x 回归使用。Windows 可直接解压便携 ZIP 使用，保留同目录运行库和整个 `resources`。安装程序只写当前用户的程序目录，不替换原来安装的 1.x。macOS 根据芯片下载对应的 DMG；应用只做临时签名，未经 Apple 公证。

## 页面和操作

沿用 1.x 的窗口尺寸、黑白配色、侧栏和顶部状态。Ctrl+K 快速定位，Ctrl+R 刷新；macOS 使用 Command。日常模式关闭窗口会收起到托盘，退出应用才会停止本机代理。

| 位置 | 常用操作 |
|---|---|
| 供应商 | 选择 Claude Code、Codex、GPT Native、Gemini CLI、Antigravity CLI 或 DeepSeek Harness。按分组添加或自定义服务，预览文件差异、测速、启用或仅切换不写入。Claude CLI 与桌面沿用合并入口。 |
| AI 配置助手 | 选择分组或模型，使用智能、自动配置或故障救急。变更先看预览，确认后执行；右栏可不调用模型直接诊断。 |
| 分组与密钥 | 查看公开和账户目录、导入或创建密钥、余额、充值、兑换和订单。编辑已有供应商时能原位换到兼容分组。 |
| 用量 | 查看网站账单、Codex 官方登录与额度、本地代理统计。缓存按读取词元占全部输入的比例统计；只把唯一匹配的账单视为已核实的实扣。 |
| 通道监控 | 网站通道、可用率、最近请求健康度和本地端点探活。 |
| 本地代理 | 代理与接管、极速模式、跨协议路由、请求日志。包含网络优化与原生音视频。未接管时保存速度只改偏好，主动同步才写客户端。 |
| 测速实验 | 连接检测、标准与 Fast 对比、协议对话测试。带模型的请求可能产生费用。 |
| 扩展与设置 | MCP、系统提示词、生图、AI 直连下载、Skills、配置备份、CC-Switch 导入和偏好设置。点击左下角版本号跳到更新区域。 |

### 迁移与恢复

- 默认业务目录 `~/.phuket-switch`。原生版第一次打开已有数据库前，先用 SQLite 在线备份将已提交内容保存到 `native-update-backups/before-native-migration-*.sqlite3`，完整性检查失败就停止转换。配置变更和代理接管另有文件备份。卸载不删除数据目录。
- 同一版重复启动会唤起本工作区窗口。若端口属于旧版或别的应用，不会结束它。若要返回 1.x，先在原生版解除不再需要的接管和专用下载规则，再退出原生版，使用原来的快捷方式启动旧版。两版使用同一业务库，并非两个相互独立的副本。
- 业务库沿用 1.x 数据格式，包含供应商密钥及网站授权。数据库及快照应留在自己的用户目录，不应随程序、屏幕截图或诊断资料分发。旧 Electron 备用账号密文不读取、不覆盖，需通过 Codex 官方授权重新添加。原生备用登录在 Windows 使用当前用户 DPAPI；macOS 代码使用系统钥匙串保存本应用密钥。切换官方账号不关闭 Codex，不删除会话；请在原任务结束后重启 Codex。
- PhuketAI 可用邮箱密码、二步验证或用户主动提供的授权登录；“仅打开官网”不会把系统浏览器登录自动带回应用。模型 API Key 与网站账号凭据不是一回事。
- 原生下载器 `resources/bin/phuket-dl` 不依赖 Python。旧版已写入客户端的脚本规则不会被后台替换，如需切换到原生下载器，在“AI 直连下载”里检查差异再应用。专用下载进程、FFmpeg、FFprobe 按需启动。Codex 官方登录和额度读取仍需要本机安装的 Codex。
- 原生更新器只接受本项目的正式 2.x 及之后的原生包和独立清单。Windows 安装版支持弱网重试、续传、差分与整包校验。预览版或未签名包不能免确认自动安装。Mac 和便携版采用手动替换。不会把 1.x 安装包当作原生升级。

## 构建

在代码库根目录执行。使用 Rust 2024 工具链、目标系统 SDK 和 Cargo.lock。Windows 要有 MSVC C++ 工具和 Windows SDK，macOS 使用 Xcode 命令行工具。依赖写在 [Cargo.toml](Cargo.toml)，不需要为应用安装 Node。

```sh
cargo build --manifest-path native/Cargo.toml --locked --release --bins
cargo run --manifest-path native/Cargo.toml --locked --release --bin phuket-switch -- --demo
cargo check --manifest-path native/Cargo.toml --locked --all-targets
cargo test --manifest-path native/Cargo.toml --locked --all-targets -- --include-ignored
cargo test --manifest-path native/Cargo.toml --locked --all-targets --no-default-features -- --include-ignored
cargo clippy --manifest-path native/Cargo.toml --locked --all-targets -- -D warnings
cargo fmt --manifest-path native/Cargo.toml --all -- --check
```

完整桌面包还需按 [离线打包说明](packaging/使用说明.md) 准备媒体工具与运行库。Windows 可在开发时使用 `PHUKET_SWITCH_RESOURCES` 将资源根目录指到含 bin 子目录的绝对路径。媒体测试读取 `PHUKET_FFMPEG_DIR`；启用 `PHUKET_TEST_NATIVE_DL=1` 后测试会使用同一构建目录中真实的下载器。单元与集成测试使用临时配置、合成账号、本地模拟上游，默认不使用付费模型。

## 验证与基准

- [管理接口测试](tests/management.rs) 逐项核对 [1.x 管理接口契约](../shared/api-contract.md) 中 90 条路由的方法、路径、是否无输入和成功状态码；典型操作另做读写与端到端测试。桌面账号、更新特权操作不通过管理 HTTP 暴露。管理端口不再提供 Electron 的 Web UI。
- 桌面交互回归在 [ui/tests.rs](src/ui/tests.rs)，用原生输入事件检查导航、窄屏、主题切换和弹窗。Windows 真实窗口检查：`python native/tests/desktop-smoke.py --native <原生程序>`。验收打包结果：`python native/tests/packages.py --packages <打包目录> --bin-dir <编译目录>`。脚本不执行安装器。
- 仅做兼容回归时需要 1.x 的 Node 依赖。用 Node 24 执行 `npx --no-install tsc -p tsconfig.server.json` 构建本仓库的 1.5.14，再执行 `node native/tests/legacy-roundtrip.mjs` 验证 1.5.14 建库、原生读写、旧版读回，程序路径可通过 `PHUKET_TEST_EXE` 指定。测试不使用当前用户的工作区。
- Windows 桌面实测：`python native/bench/desktop.py --legacy "<旧版解包目录>/Phuket Switch.exe" --native "<原生程序>" --rounds 5 --seconds 8 --output "<新结果文件>"`。逐轮交错、统计整个进程树，用临时副本关闭开机联网、记录首屏和自动退出。不能据此推算真实代理高负载下的内存。
- 转发实测：`node native/bench/proxy.mjs --native "<原生程序>"`。本机模拟上游，分开核验串行、8 并发、JSON、SSE、日志、连接池、缓存用量和首块可见性。页面加载时间与本地代理处理时间不是模型推理速度。

## 源码索引

| 目录 | 职责 |
|---|---|
| [src/ui](src/ui) | 原生控件、窗口和托盘 |
| [src/runtime.rs](src/runtime.rs)、[src/api](src/api)、[src/db.rs](src/db.rs) | 生命周期、管理路由、SQLite 与兼容 |
| [src/proxy](src/proxy)、[src/protocol](src/protocol)、[src/network](src/network) | 路由、SSE、WS、协议转换、网络出口与连接池 |
| [src/configs](src/configs)、[src/extensions](src/extensions)、[src/accounts](src/accounts) | 客户端设置、备份、扩展与官方账号 |
| [src/cloud](src/cloud)、[src/diagnostics](src/diagnostics)、[src/assistant](src/assistant) | 服务端账户、分组、用量、检测与 AI 配置助手 |
| [src/media](src/media)、[src/download](src/download)、[src/torrent](src/torrent) | 媒体、下载、断点和种子 |
| [src/updates](src/updates)、[packaging](packaging) | 原生独立更新器及安装包 |
