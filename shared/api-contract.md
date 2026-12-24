# Phuket Switch local API v1

[types.ts](./types.ts) defines the route signatures and JSON types. Regenerate the tables with `node scripts/api-contract.mjs` after changing a signature. [constants.ts](./constants.ts) defines runtime defaults.

The loopback management listener serves the UI and the `/api` endpoints below. The separate inference listener honors enabled model routes (exact client/model match before `*`) and otherwise uses the current provider. `/v1/messages` and `/v1/responses` support JSON and SSE. Cross-protocol token counting is a local estimate. Logs contain request metadata, not message contents.

OpenAI Responses 默认通过 HTTP POST 发送，流式请求使用 SSE。新配置和缺少 `openaiWebSocket` 的旧配置默认关闭 WebSocket，已保存的布尔值继续生效。关闭时，`GET /v1/responses` 和 `GET /deepseek-harness/v1/responses` 的 WebSocket 升级均返回 426。HTTP POST 和速度档位的处理保持不变。

仅在 `ProxySettings.openaiWebSocket` 为 `true` 时接受 RFC 6455 升级，并在同步本地接管或兼容的直连供应商时向 Codex 声明 `supports_websockets`。单条连接可按顺序提交多次 `response.create`。空预热在本地完成，不写入日志。真实请求可使用上游 WebSocket，也可回退到 HTTP SSE 或 JSON，包括 Anthropic 路由。开始交付响应后不会重放。日志分别记录客户端连接与上游连接方式。

`POST /api/image-prompt/apply` accepts `codexNative: true` without prompt targets, or `targets` (`claude` and/or legacy `codex`). Native setup requires an active Codex chat provider, enables Codex proxy takeover, and removes the managed `AGENTS.md` image block unless explicitly retained (`cleanupLegacyCodexPrompt: false` or a `codex` prompt target). `removeCodexNative: true` on `/api/image-prompt/remove` removes native integration without disabling chat takeover; `targets` removes just the selected prompt blocks. Status reports native enablement, live config, takeover, listener, key presence and combined readiness. Management responses and prompt previews never return the raw image key.

`POST /v1/images/generations` and `/v1/images/edits` use only the dedicated image group, independent of chat routes, speed modes and failover. Codex `image_gen` uses JSON with `X-Codex-Image-Turn-Id`; the local proxy maps the model to the configured image model and never sends the local actor or `x-codex-*` headers upstream. Edits accept inline JSON images (one multipart retry on 400/415/422) or raw multipart. Successful image data is returned inline as `b64_json`, including when the image provider supplies a URL. Asset downloads send no credentials and are limited to the provider origin or a public address; redirects cannot change origin. Image requests have a 64 MiB body limit and a timeout of at least five minutes. A missing image key returns 503 `IMAGE_PROVIDER_MISSING`.

OpenAI Files API routes (`/v1/files`, `/v1/files/:id`, `/v1/files/:id/content` and their `/deepseek-harness/v1/files*` counterparts) proxy `POST` (`multipart/form-data` up to 512 MiB, preserving the exact boundary header), `GET`, and `DELETE` against the active OpenAI Responses provider (with optional `Only astra` routing when `routeAstraToOnlyAstra` is enabled and `x-phuket-model` or `?model=` matches an Astra model) and same-protocol failover, enforcing a timeout floor of five minutes, strict `:id` validation, loopback rejection, redirect rejection, streaming binary `/content` passthrough, and bounded key-redacted error responses. JSON inference requests and WebSocket messages accept payloads up to 128 MiB to support inline `input_audio` data URLs and `video_read` frame/audio turns verbatim.

Gemini native inference accepts `/v1beta/models` and the model actions below. `/gemini` and `/antigravity` prefixes pin the client selection. Caller `key` query parameters are removed; only the selected provider's credentials are sent upstream. Model routes do not translate Gemini-native requests. PhuketAI Gemini groups also support Claude Code and Claude Desktop via `anthropic-messages` at `https://ai.pukitcore.com` (upstream `/v1/messages`), and Codex via `openai-responses` at `https://ai.pukitcore.com/v1`. Routing uses the selected provider's protocol, not the group's native protocol.

Claude Code CLI and Claude Desktop share the `claude` provider, route source and takeover setting. A sync writes the installed client(s) in one backed-up plan (CLI by default). `/claude-desktop/v1/*` still identifies Desktop traffic in logs. Legacy `claude-desktop` provider and takeover inputs are accepted as `claude`.

`deepseek-harness` uses the selected group's native protocol by default. `/deepseek-harness/v1/*` and `/deepseek-harness/v1beta/*` use its current provider, explicit model routes on compatible inference requests, and same-protocol queued failover. The client stores its managed credential reference in `~/.dsh/.credentials.yaml` and its default model/provider in the desktop profile patch. Diffs redact credentials and headers. Direct-download rules use a marked block in `~/.dsh/AGENTS.md`.

A Claude CLI `/v1/models` request with `anthropic-version` uses the same Claude catalog as Desktop. DeepSeek Harness `/v1/models` returns the selected provider's catalog, including Gemini-native model IDs.

`PUT /api/routes` replaces the complete rule list and assigns IDs to new rules. Auto-populate preserves existing rules (including disabled ones). Catalog sync backs up changed files and updates only the Codex catalog; takeover is configured separately.

GET inputs are decoded query parameters; other inputs are JSON bodies. `NoBody` means absent, including on a 204 response. Responses are bare JSON, not upstream envelopes. Errors use `ApiErrorResponse`. Phuket key and monitor path IDs are numeric; local IDs are opaque strings. Encode path segments separately.

Upstream PhuketAI: unauthenticated `GET /api/v1/model-plaza` works **without an `Authorization` header**. Never send an `sk-` key to `/api/v1/model-plaza`. The public catalog does not grant group access. Keep account sessions and provider credentials on the server. Key and provider reads use masked views; only new key creation reveals the issued key.

Payment and redemption routes require a Phuket account session. Order IDs are positive integers. List queries accept `page` and `page_size` (defaults: 1 and 20); order filters use uppercase status names. The server fixes the hosted checkout return URL, exposes only credential-free HTTPS payment links, and masks redeem codes in history.

Connection diagnostics return `groupId` and, on failure, `guidance` for the failed stage. A 403 triggers a live account balance and key quota check. An unverified balance is `null`, not zero. The copyable report includes the guidance but no credentials. Creating a replacement key requires a separate, user-initiated request.

Provider creation requires exactly one credential source: `apiKey`, `phuketKeyId` (reuse an active account key), or `autoCreatePhuketKey: true` with `phuketGroupId`. The latter two require a Phuket session and resolve the secret server-side. Provider updates accept at most one source; omit all three to keep the current key. On update, the stored group is used unless a new group is supplied. Both routes return only the masked provider view.

Proxy logs may include `inputTokens`, `cachedTokens`, `outputTokens`, `totalTokens` and `cacheHitRatePct` from the upstream JSON or SSE usage report, even for translated requests. Missing measurements are null or absent, not inferred cache misses. Input includes Anthropic cache reads and writes; only cache reads are hits. No message text is stored.

`AppSettings.autoCheckUpdates` and `AppSettings.autoSilentUpdate` are independent optional booleans. Both default to `true` for new and existing databases; `PUT /api/settings` preserves either saved value when omitted. The desktop main process checks for updates after eight seconds and every four hours when automatic checks are enabled. On installed Windows (NSIS) builds, silent updates download and verify available releases in the background, then install on normal quit without relaunching. Only an explicit restart installs and relaunches immediately. With silent updates off, download and installation are manual; macOS and portable builds always use manual downloads.

`AppSettings.seenTutorialVersion` is an optional string, defaulting to `''` (no tutorial seen) for new and existing databases. `PUT /api/settings` trims it, accepts at most 64 characters after trimming, and preserves the saved version when the field is omitted.

`directBypass` is off by default. `physical-nic` binds connections and DNS to the selected Windows adapter and fails closed if that route is unavailable. `skip-proxy` skips HTTP proxies but uses normal OS routing (including VPN routes). Loopback URLs are exempt. A probe makes a single unauthenticated HTTP request; HTTP statuses below 500 indicate reachability, not successful API authentication. App settings are updated without rewriting installed downloader rules.

`GET /api/network/direct-bypass?refreshAdapters=false` reads the current config, bridge state and last known adapters without starting or waiting for adapter discovery. Omit the parameter (or pass `true`) to refresh the physical adapter inventory.

### WebSocket 断线恢复

上游 WebSocket 异常断开时，客户端可收到 502 和 `WS_UPSTREAM_INTERRUPTED`。代理不重放这次请求。后续新请求在相同供应商、凭据、出口和实际模型下暂用 HTTP，日志标记为 `fallbackReason: ws_interrupted`。回退状态保存在内存中，5 分钟后到期。客户端主动取消不触发回退。

`POST /api/assistant/rescue` 的 `diagnose_all` 使用最近 25 条记录区分客户端取消、近期异常和历史失败。检测到 Codex 接管场景下的 WS 502 时，可建议 `switch_to_http`。仅在用户确认后执行此操作，它会关闭 WebSocket 并同步配置，已有 WS 连接会断开。入口检测本身不发送推理请求。

### 网络优化

- `GET /api/network/startup-check` 仅读取结果，`POST /api/network/startup-check` 以空对象复测。服务源取自应用配置，不允许通过接口指定其他目标。旧字段 `dnsFlush` 和 `recheckedAfterFlush` 分别保持空值和假。
- `PUT /api/network/routing` 使用 `mode`、`allowDirect`、`allowProxy`、`proxyId`。后两种代理相关模式须从诊断结果取得已检测出口标识，不能传代理 URL。自动模式需要两项明确授权。恢复 `inherit` 不重写原有直连配置。
- `routing` 列出策略、当前出口及原因。`dns` 仅含解析类型、数量和耗时。`direct` 与 `proxy` 各记录首页、API 初次及再次请求的分段时间。`report` 是可复制的中文脱敏文本。

### 推理重试和限流

同一会话、供应商、路由及请求内容下，流式响应的失败事件决定本轮是否失败。客户端收到 HTTP 200 时仍需检查流里的最终事件。已向下游交付的流不会由代理自行重放。

- 上游明确失败且没有实际输出、工具调用或非零用量时，代理解除本次登记，允许客户端再次提交。仅有空输出、空消息占位或全零用量不会占用 120 秒的重复保护。
- 429 冷却独立于重复保护。支持 `Retry-After` 秒数或 HTTP 日期，以及错误事件中的 `retry_after`、`retry_after_ms`。没有给出时间时默认等待 400 毫秒。短限流只允许一个重试等待，最长等待 15 秒且不超过配置空闲超时的一半。长限流原样返回 429，过早重试不重置期限。HTTP 等待响应附带 `Retry-After`，WebSocket 等待响应附带 `retry_after_ms`。
- 已有输出、工具调用或用量，或超时、断流无法确认结果时，同一会话内容保护 30 秒，同一请求编号保护 120 秒。成功请求只保护相同编号，重复拦截返回 `409 DUPLICATE_REQUEST`。不缓存模型回复用于重放。
- `GET /api/proxy/logs` 中 `attempts: 0` 表示未发往上游。`outcome: rate_limited` 为本地限流等待，`outcome: duplicate` 为本地重复拦截。可选字段 `previousStatus`、`guardReason`、`guardRemainingMs` 和 `retryAfterMs` 记录上一条状态、原因和当时的剩余时间。诊断报告仅保留状态码、预定义原因和数值。

### 后台缓存优化

原生 Responses 请求默认保留隐式缓存和客户端缓存键。PhuketAI 线路仅在该供应商、分组、凭据和模型的对应能力已验证，或调用方明确开启时，自动添加缓存诊断对照或稳定文本断点。两项独立判断。只有对照返回命中或未命中结论才确认诊断能力，只有检测到指定边界的有效写入才确认断点能力。第三方默认策略不变。以下本地管理接口保留给集成调用方。启动、同步和正常转发都不会调用付费检测接口。

- `GET /api/proxy/native-cache` 返回匹配当前供应商和凭据的覆盖配置、暂停状态与可选检测结果。没有记录表示使用后台默认值。未执行检测时没有 `checkedAt` 和 `baseline`。不返回凭据摘要、响应编号、正文或上游错误原文。
- `PUT /api/proxy/native-cache` 接收 `providerId`、`model` 和布尔值 `diagnostics`、`breakpoints`，可选布尔值 `sessionKey` 控制仅 Astra 的缺键补齐。省略 `sessionKey` 且其他两项都关闭时也会关闭补键。该接口直接覆盖对应组合的策略并重置暂停状态，无需提前检测。切换设置不调用模型。
- `POST /api/proxy/native-cache/check` 只在明确发起检测时使用，接收 `providerId`、`model`。最多 3 次合成测试，可能收费。每次最多等待 60 秒，不使用真实聊天记录，不切换供应商。同一实例只能同时运行一项检测。
- 上游明确拒绝了自动附加字段时，`paused` 和 `resumeAt` 标识暂停的参数与恢复时间（毫秒时间戳）。暂停 24 小时，之后重新按对应能力和用户设置判断，不发送定时探测请求。未点明参数的 400 不会触发缓存重发。
- Codex 压缩后切换上下文窗口时，从新窗口建立对照基线。同一 WebSocket 的新一轮使用与原会话一致、序号递增的 `x-codex-window-id`，必要时重新连接上游。原有续接请求仍保留上一轮响应编号。
- 请求日志中的可选 `nativeCache` 只含诊断枚举、数值和本地变化信号。未返回的词元数不按零计算。预热、增量续接和超大输入不参与完整输入计数对比。

<!-- Generated route tables -->

## Management

| Method and path | Input | Status | Response |
| --- | --- | --- | --- |
| `GET /api/health` | `NoBody` | 200 | `HealthResponse` |
| `GET /api/network/direct-bypass` | `{ refreshAdapters?: boolean }` | 200 | `DirectBypassStatus` |
| `PUT /api/network/direct-bypass` | `UpdateDirectBypassRequest` | 200 | `DirectBypassStatus` |
| `POST /api/network/direct-bypass/probe` | `DirectBypassProbeRequest` | 200 | `DirectBypassProbeResult` |
| `GET /api/network/startup-check` | `NoBody` | 200 | `StartupNetworkCheckResult` |
| `PUT /api/network/routing` | `NetworkRouteConfig` | 200 | `StartupNetworkCheckResult` |
| `POST /api/network/startup-check` | `StartupNetworkCheckRequest` | 200 | `StartupNetworkCheckResult` |
| `GET /api/assistant/status` | `NoBody` | 200 | `AssistantStatus` |
| `PUT /api/assistant/config` | `UpdateAssistantConfigRequest` | 200 | `AssistantStatus` |
| `POST /api/assistant/chat` | `AssistantChatRequest` | 200 | `AssistantChatResponse` |
| `POST /api/assistant/decision` | `{ id: string; approved: boolean }` | 200 | `AssistantChatResponse` |
| `POST /api/assistant/rescue` | `AssistantRescueRequest` | 200 | `AssistantRescueResponse` |
| `GET /api/direct-download` | `NoBody` | 200 | `DirectDownloadStatus` |
| `POST /api/direct-download/preview-diff` | `ApplyDirectDownloadRequest` | 200 | `DirectDownloadDiffPreview` |
| `POST /api/direct-download/apply` | `ApplyDirectDownloadRequest` | 200 | `ApplyDirectDownloadResult` |
| `POST /api/direct-download/remove` | `RemoveDirectDownloadRequest` | 200 | `ApplyDirectDownloadResult` |
| `POST /api/direct-download/test` | `DirectDownloadTestRequest` | 200 | `DirectDownloadTestResult` |
| `GET /api/image-prompt` | `NoBody` | 200 | `ImagePromptStatus` |
| `POST /api/image-prompt/apply` | `ApplyImagePromptRequest` | 200 | `ApplyImagePromptResult` |
| `POST /api/image-prompt/remove` | `RemoveImagePromptRequest` | 200 | `ApplyImagePromptResult` |
| `GET /api/overview` | `NoBody` | 200 | `OverviewResponse` |
| `GET /api/providers` | `ProviderQuery` | 200 | `ProviderView[]` |
| `POST /api/providers` | `CreateProviderRequest` | 201 | `ProviderView` |
| `POST /api/providers/refresh-models` | `RefreshProviderModelsRequest` | 200 | `RefreshProviderModelsResult` |
| `PUT /api/providers/:id` | `UpdateProviderRequest` | 200 | `ProviderView` |
| `DELETE /api/providers/:id` | `NoBody` | 204 | `NoBody` |
| `POST /api/providers/:id/activate` | `ActivateProviderRequest` | 200 | `ActivateProviderResult` |
| `GET /api/providers/:id/preview-diff` | `NoBody` | 200 | `ConfigDiffPreview` |
| `POST /api/providers/:id/test` | `NoBody` | 200 | `ProviderTestResult` |
| `GET /api/fast-mode` | `NoBody` | 200 | `GptFastConfig` |
| `PUT /api/fast-mode` | `UpdateFastModeRequest` | 200 | `UpdateFastModeResult` |
| `POST /api/fast-mode/setup-astra-only` | `SetupAstraOnlyRequest` | 200 | `SetupAstraOnlyResult` |
| `POST /api/fast-mode/setup-ultrafast` | `SetupUltraFastRequest` | 200 | `SetupUltraFastResult` |
| `GET /api/phuket/status` | `NoBody` | 200 | `PhuketAuthStatus` |
| `POST /api/phuket/login` | `PhuketLoginRequest` | 200 | `PhuketAuthStatus` |
| `POST /api/phuket/logout` | `NoBody` | 204 | `NoBody` |
| `GET /api/phuket/account` | `NoBody` | 200 | `PhuketAccount` |
| `GET /api/phuket/payment/checkout-info` | `NoBody` | 200 | `PaymentCheckoutInfo` |
| `POST /api/phuket/payment/orders` | `CreatePaymentOrderRequest` | 201 | `PaymentOrderResult` |
| `GET /api/phuket/payment/orders` | `PaymentOrdersQuery` | 200 | `PaymentOrdersPage` |
| `GET /api/phuket/payment/orders/:id` | `NoBody` | 200 | `PaymentOrderItem` |
| `POST /api/phuket/payment/orders/:id/cancel` | `NoBody` | 200 | `{ ok: true }` |
| `POST /api/phuket/payment/orders/verify` | `VerifyPaymentOrderRequest` | 200 | `PaymentOrderItem` |
| `POST /api/phuket/redeem` | `RedeemRequest` | 200 | `RedeemResult` |
| `GET /api/phuket/redeem/history` | `PaymentPageQuery` | 200 | `RedeemHistoryPage` |
| `GET /api/phuket/groups` | `NoBody` | 200 | `PhuketGroupsResponse` |
| `GET /api/phuket/keys` | `PhuketKeysQuery` | 200 | `PhuketKeysPage` |
| `POST /api/phuket/keys` | `CreatePhuketKeyRequest` | 201 | `CreatePhuketKeyResult` |
| `PUT /api/phuket/keys/:id` | `UpdatePhuketKeyRequest` | 200 | `PhuketApiKeyView` |
| `DELETE /api/phuket/keys/:id` | `NoBody` | 204 | `NoBody` |
| `POST /api/phuket/keys/:id/import-provider` | `ImportPhuketKeyRequest` | 201 | `ProviderView` |
| `GET /api/phuket/usage` | `UsageQuery` | 200 | `PhuketUsageResponse` |
| `GET /api/monitors` | `NoBody` | 200 | `ChannelMonitorItem[]` |
| `GET /api/monitors/:id/status` | `NoBody` | 200 | `ChannelMonitorDetail` |
| `POST /api/monitors/probe-local` | `LocalProbeRequest` | 200 | `LocalProbeResult` |
| `GET /api/routes` | `NoBody` | 200 | `ModelRouteRule[]` |
| `PUT /api/routes` | `UpdateModelRoutesRequest` | 200 | `ModelRouteRule[]` |
| `POST /api/routes/auto-populate` | `AutoPopulateRoutesRequest` | 200 | `AutoPopulateRoutesResult` |
| `POST /api/routes/sync-codex-catalog` | `NoBody` | 200 | `SystemApplyResult` |
| `POST /api/routes/clear-codex-catalog` | `NoBody` | 200 | `SystemApplyResult` |
| `GET /api/proxy/status` | `NoBody` | 200 | `ProxyStatus` |
| `GET /api/proxy/native-cache` | `NoBody` | 200 | `NativeCacheProfile[]` |
| `POST /api/proxy/native-cache/check` | `NativeCacheTarget` | 200 | `NativeCacheProfile` |
| `PUT /api/proxy/native-cache` | `NativeCacheSettings` | 200 | `NativeCacheProfile` |
| `PUT /api/proxy/settings` | `ProxySettings` | 200 | `ProxyStatus` |
| `POST /api/proxy/start` | `NoBody` | 200 | `ProxyStatus` |
| `POST /api/proxy/stop` | `NoBody` | 200 | `ProxyStatus` |
| `POST /api/proxy/takeover` | `ProxyTakeoverRequest` | 200 | `ProxyTakeoverResult` |
| `GET /api/proxy/logs` | `ProxyLogsQuery` | 200 | `ProxyLogsPage` |
| `GET /api/proxy/billing` | `NoBody` | 200 | `ProxyBilling` |
| `DELETE /api/proxy/logs` | `NoBody` | 204 | `NoBody` |
| `POST /api/lab/speed-compare` | `SpeedCompareRequest` | 200 | `SpeedCompareResult` |
| `GET /api/diagnostics/workbench-models` | `WorkbenchModelsQuery` | 200 | `WorkbenchModelOption[]` |
| `POST /api/diagnostics/connection` | `ConnectionCheckRequest` | 200 | `ConnectionCheckResult` |
| `POST /api/lab/chat-test` | `ChatTestRequest` | 200 | `ChatTestResult` |
| `GET /api/extensions/mcp` | `NoBody` | 200 | `McpServerItem[]` |
| `POST /api/extensions/mcp` | `UpsertMcpRequest` | 200 | `McpServerItem` |
| `DELETE /api/extensions/mcp/:target/:name` | `NoBody` | 204 | `NoBody` |
| `GET /api/extensions/prompts` | `NoBody` | 200 | `PromptPreset[]` |
| `POST /api/extensions/prompts` | `CreatePromptRequest` | 201 | `PromptPreset` |
| `PUT /api/extensions/prompts/:id` | `UpdatePromptRequest` | 200 | `PromptPreset` |
| `DELETE /api/extensions/prompts/:id` | `NoBody` | 204 | `NoBody` |
| `POST /api/extensions/prompts/:id/apply` | `NoBody` | 200 | `SystemApplyResult` |
| `GET /api/extensions/skills` | `NoBody` | 200 | `SkillItem[]` |
| `GET /api/settings` | `NoBody` | 200 | `AppSettings` |
| `PUT /api/settings` | `AppSettings` | 200 | `AppSettings` |
| `GET /api/backups` | `NoBody` | 200 | `ConfigBackupItem[]` |
| `POST /api/backups/:id/restore` | `NoBody` | 200 | `SystemApplyResult` |
| `GET /api/cc-switch/detect` | `NoBody` | 200 | `CcSwitchDetectResult` |
| `POST /api/cc-switch/import` | `CcSwitchImportRequest` | 200 | `CcSwitchImportResult` |

## Inference

| Method and path | Input | Status | Response |
| --- | --- | --- | --- |
| `POST /deepseek-harness/v1/messages` | `InferenceJson` | 200 | `InferenceOutput` |
| `POST /deepseek-harness/v1/messages/count_tokens` | `InferenceJson` | 200 | `{ input_tokens: number }` |
| `GET /deepseek-harness/v1/responses` | `NoBody` | 101 | `NoBody` |
| `POST /deepseek-harness/v1/responses` | `InferenceJson` | 200 | `InferenceOutput` |
| `POST /deepseek-harness/v1/chat/completions` | `InferenceJson` | 200 | `InferenceOutput` |
| `POST /deepseek-harness/v1/files` | `FormData` | 200 | `InferenceJson` |
| `GET /deepseek-harness/v1/files` | `NoBody` | 200 | `InferenceJson` |
| `GET /deepseek-harness/v1/files/:id` | `NoBody` | 200 | `InferenceJson` |
| `GET /deepseek-harness/v1/files/:id/content` | `NoBody` | 200 | `FileContentOutput` |
| `DELETE /deepseek-harness/v1/files/:id` | `NoBody` | 200 | `InferenceJson` |
| `GET /deepseek-harness/v1/models` | `NoBody` | 200 | `InferenceJson` |
| `GET /deepseek-harness/v1beta/models` | `NoBody` | 200 | `InferenceJson` |
| `GET /deepseek-harness/v1beta/models/:model` | `NoBody` | 200 | `InferenceJson` |
| `POST /deepseek-harness/v1beta/models/:model:generateContent` | `InferenceJson` | 200 | `InferenceJson` |
| `POST /deepseek-harness/v1beta/models/:model:streamGenerateContent` | `InferenceJson` | 200 | `InferenceOutput` |
| `POST /deepseek-harness/v1beta/models/:model:countTokens` | `InferenceJson` | 200 | `{ totalTokens: number }` |
| `POST /claude-desktop/v1/messages` | `InferenceJson` | 200 | `InferenceOutput` |
| `POST /claude-desktop/v1/messages/count_tokens` | `InferenceJson` | 200 | `{ input_tokens: number }` |
| `GET /claude-desktop/v1/models` | `NoBody` | 200 | `InferenceJson` |
| `POST /v1/messages` | `InferenceJson` | 200 | `InferenceOutput` |
| `POST /v1/messages/count_tokens` | `InferenceJson` | 200 | `{ input_tokens: number }` |
| `POST /v1/images/generations` | `ImageInput` | 200 | `ImageOutput` |
| `POST /v1/images/edits` | `ImageInput` | 200 | `ImageOutput` |
| `GET /v1/responses` | `NoBody` | 101 | `NoBody` |
| `POST /v1/responses` | `InferenceJson` | 200 | `InferenceOutput` |
| `POST /v1/chat/completions` | `InferenceJson` | 200 | `InferenceOutput` |
| `POST /v1/files` | `FormData` | 200 | `InferenceJson` |
| `GET /v1/files` | `NoBody` | 200 | `InferenceJson` |
| `GET /v1/files/:id` | `NoBody` | 200 | `InferenceJson` |
| `GET /v1/files/:id/content` | `NoBody` | 200 | `FileContentOutput` |
| `DELETE /v1/files/:id` | `NoBody` | 200 | `InferenceJson` |
| `GET /v1/models` | `NoBody` | 200 | `InferenceJson` |
| `GET /v1beta/models` | `NoBody` | 200 | `InferenceJson` |
| `GET /v1beta/models/:model` | `NoBody` | 200 | `InferenceJson` |
| `POST /v1beta/models/:model:generateContent` | `InferenceJson` | 200 | `InferenceJson` |
| `POST /v1beta/models/:model:streamGenerateContent` | `InferenceJson` | 200 | `InferenceOutput` |
| `POST /v1beta/models/:model:countTokens` | `InferenceJson` | 200 | `{ totalTokens: number }` |
