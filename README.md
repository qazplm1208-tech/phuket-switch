# Phuket Switch

**[v2.0.3 · Rust 原生正式版](https://github.com/qazplm1208-tech/phuket-switch/releases/tag/v2.0.3)**　[使用指南](native/README.md) · [更新日志](CHANGELOG.md) · [构建与打包](native/packaging/使用说明.md) · [旧版 1.x](README-1.x.md)

Phuket Switch 在本机管理多个 AI 供应商、模型目录、账号和代理。支持 Codex、Claude Code 与 Claude 桌面端、Gemini CLI、Antigravity CLI 和 DeepSeek Harness。既可以用 [PhuketAI](https://ai.pukitcore.com) 的分组，也可以添加自己的兼容 API。

## 下载

| 设备 | 对应版本 |
| --- | --- |
| Windows x64 | [安装版](https://github.com/qazplm1208-tech/phuket-switch/releases/download/v2.0.3/Phuket.Switch.Native.Setup.2.0.3.exe) · [便携 ZIP](https://github.com/qazplm1208-tech/phuket-switch/releases/download/v2.0.3/Phuket.Switch.Native.2.0.3.zip) · [便携自解压](https://github.com/qazplm1208-tech/phuket-switch/releases/download/v2.0.3/Phuket.Switch.Native.2.0.3.exe) |
| Mac（Apple Silicon） | [ARM64 DMG](https://github.com/qazplm1208-tech/phuket-switch/releases/download/v2.0.3/Phuket.Switch.Native.2.0.3-arm64.dmg) |
| Mac（Intel） | [x64 DMG](https://github.com/qazplm1208-tech/phuket-switch/releases/download/v2.0.3/Phuket.Switch.Native.2.0.3-x64.dmg) |

安装包自带下载器、FFmpeg 和 FFprobe，不需要安装 Electron、Node 或 Python。Windows 为当前用户安装，无发行商签名；macOS 为临时签名，未经 Apple 公证。请核对[文件摘要](https://github.com/qazplm1208-tech/phuket-switch/releases/download/v2.0.3/SHA256SUMS.txt)。

## 2.0.3 更新重点

- **VIP 分流**：在「本地代理 → 极速模式 → 专属通道」打开 Astra 分流。VIP 主线的标准和 Fast 请求走 VIP Only Astra，普通主线走 Only Astra。两套绑定分别保存，缺少 VIP 专线时提示配置，不会转到普通组。
- **新旧站登录**：仍用 [ai.pukitcore.com](https://ai.pukitcore.com)。旧站用邮箱，新站支持用户名、已绑定的邮箱、动态验证码和个人访问令牌。登录前先识别接口，不会拿密码依次尝试两套服务。
- **分组与密钥**：按账号权限列出分组，绑定受限密钥时收窄模型列表。连接检测先验证工作台，成功后再测本机连接。
- **用量与监控**：新站分开显示账号余额、密钥额度和网站消耗，未上报的数据不当作零。通道监控区分质量检查与近 24 小时请求成功率。

[查看完整更新和升级提醒](native/发行说明.md)

## 把不同供应商的模型放到同一份列表

例如，两个分组都提供同一个模型。打开「供应商 → Codex → 聚合」，勾选两个来源，在右侧核对模型，再点「下一步」并确认。回到 Codex，打开 `/model`，按来源选取其中一个。供应商同名时，对照两边相同的方括号短编号。列表未更新时，等当前任务完成后完全退出并重新打开 Codex。

| 连接模式 | 选择方式 |
| --- | --- |
| **直连** | 客户端直接连接当前供应商，不经过 Switch 转发。 |
| **路由** | 本机代理按规则处理请求，支持热切换、故障转移和协议转换。 |
| **聚合** | 同时列出已勾选来源的兼容模型，按选中项转发，不自动换到另一家。 |

聚合不是并发请求。预览目录无需调用推理接口，实际请求按选中的 API 来源计费。只接入你信任的供应商。不同客户端的发现方式、可用协议和重载要求见[聚合指南](native/README.md#在一个客户端里选多家供应商的模型)。

## 更新与迁移

- Rust 原生版用户可点击左下角版本号检查更新。Windows 未签名包需确认安装；便携版与 Mac 手动替换。1.x 请手动下载新版，不会覆盖原 Electron 安装目录。
- **先等请求结束，再从托盘退出旧程序。** 普通启动沿用本机业务数据和端口，首次迁移前备份数据库。便携包也使用同一工作区。只看界面可用 `--demo`，独立体验用 `--preview`。
- 已有供应商和分组可继续使用。1.x 另存的 Codex 备用登录需重新授权。切换官方账号与 API 后可接续旧对话，生成独立分支，不双向同步。
- 回退到 [1.5.14](https://github.com/qazplm1208-tech/phuket-switch/releases/tag/v1.5.14) 前，先在原生版退出聚合，解除不再使用的接管与下载规则，再退出原生版。

## 其他功能

- **外观**：默认沿用经典主题，也可用磨砂玻璃，自定义透明度、颜色、模糊、圆角和壁纸。内置「云上白龙守望者」为可选壁纸。
- **用量**：查看官方额度、分组状态、请求记录与缓存命中率，和可核实的账单实扣分开显示。
- **诊断**：比较可用网络出口，检查 DNS、代理和模型配置，导出脱敏报告。
- **反馈**：左下角保存草稿、预览和导出。确认后才发送到私有收件箱，凭码查询进度，无需 GitHub 账号。

## 开发

当前桌面程序的入口、版本和依赖均在 [native/](native/)，见[构建说明](native/README.md#构建)、[验证记录](native/验证说明.md)和[发布工作流](.github/workflows/native-preview.yml)。仓库根目录的 TypeScript、Electron 与 `package.json` 保留给 1.x，不代表当前原生版本。
