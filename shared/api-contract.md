# Phuket Switch local API v1

[types.ts](./types.ts) defines the route signatures and JSON types. Regenerate the tables with `node scripts/api-contract.mjs` after changing a signature. [constants.ts](./constants.ts) defines runtime defaults.

The loopback management listener serves the UI and the `/api` endpoints below. The separate inference listener honors enabled model routes (exact client/model match before `*`) and otherwise uses the current provider. `/v1/messages` and `/v1/responses` support JSON and SSE. Cross-protocol token counting is a local estimate. Logs contain request metadata, not message contents.

The inference listener also accepts an RFC 6455 upgrade (`GET /v1/responses` or `GET /deepseek-harness/v1/responses`). `ProxySettings.openaiWebSocket` defaults to `true`, including for existing databases and legacy settings requests. Disabling it rejects upgrades with 426; HTTP POST is unchanged. Codex sync advertises `supports_websockets` on the custom provider for local takeover and eligible direct providers. A client socket can carry multiple sequential `response.create` turns. Empty prewarms complete locally; real turns use the selected provider's persistent WebSocket or transparently bridge HTTP SSE/JSON, including Anthropic routes. Once a turn has delivered an event it is never replayed. Logs may identify the **client** transport (`http` or `websocket`); empty prewarms are not logged.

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

### 网络优化

- `GET /api/network/startup-check` 仅读取结果，`POST /api/network/startup-check` 以空对象复测。服务源取自应用配置，不允许通过接口指定其他目标。旧字段 `dnsFlush` 和 `recheckedAfterFlush` 分别保持空值和假。
- `PUT /api/network/routing` 使用 `mode`、`allowDirect`、`allowProxy`、`proxyId`。后两种代理相关模式须从诊断结果取得已检测出口标识，不能传代理 URL。自动模式需要两项明确授权。恢复 `inherit` 不重写原有直连配置。
- `routing` 列出策略、当前出口及原因。`dns` 仅含解析类型、数量和耗时。`direct` 与 `proxy` 各记录首页、API 初次及再次请求的分段时间。`report` 是可复制的中文脱敏文本。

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
| `PUT /api/proxy/settings` | `ProxySettings` | 200 | `ProxyStatus` |
| `POST /api/proxy/start` | `NoBody` | 200 | `ProxyStatus` |
| `POST /api/proxy/stop` | `NoBody` | 200 | `ProxyStatus` |
| `POST /api/proxy/takeover` | `ProxyTakeoverRequest` | 200 | `ProxyTakeoverResult` |
| `GET /api/proxy/logs` | `ProxyLogsQuery` | 200 | `ProxyLogsPage` |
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
