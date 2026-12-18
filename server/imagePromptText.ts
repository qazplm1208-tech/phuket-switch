import type { ImagePromptConfig } from '../shared/types.js';
import { DEFAULT_PROXY_SETTINGS } from '../shared/constants.js';
import { redactRecognizable } from './common.js';

export const IMAGE_PROMPT_START = '<!-- PHUKET_SWITCH_IMAGE_GEN_START -->';
export const IMAGE_PROMPT_END = '<!-- PHUKET_SWITCH_IMAGE_GEN_END -->';
export function renderImagePromptBlock(config: ImagePromptConfig, port = DEFAULT_PROXY_SETTINGS.port) {
  const baseUrl = `http://127.0.0.1:${port}/v1`;
  const modelList = (config.models.length ? config.models : [config.defaultModel]).map(model => `\`${model}\``).join('、');
  return `${IMAGE_PROMPT_START}
## PhuketAI 生图适配（${config.groupName}）

你可以通过 PhuketAI 的 OpenAI 兼容 Images API 完成图片生成和编辑。收到生图或图片编辑请求时，不要拒绝，也不要只返回文字说明；请在终端运行脚本调用接口，把结果保存为本地文件，再向用户报告文件路径和实际使用的模型。

### 连接信息
- API Base URL：\`${baseUrl}\`
- 文生图：\`POST ${baseUrl}/images/generations\`
- 图生图 / 参考图编辑：\`POST ${baseUrl}/images/edits\`，使用 \`multipart/form-data\`，字段包括 \`model\`、\`prompt\`、\`image\` 或 \`image[]\`、\`size\`、\`quality\`、\`output_format\`
- 仅调用上述本机接口，生图凭据由 Phuket Switch 代理提供。请勿读取、索取或输出 API 密钥。如无法连接，请用户在「本地代理」启动服务。
- 默认生图模型：\`${config.defaultModel}\`
- 可选生图模型：${modelList}

### 使用规则
- \`size\` 可选 \`auto\`、\`1024x1024\`、\`1536x1024\`、\`1024x1536\`
- \`quality\` 可选 \`auto\`、\`low\`、\`medium\`、\`high\`
- \`output_format\` 可选 \`png\`、\`jpeg\`、\`webp\`；\`n\` 使用 \`1\`（默认值）
- 请求超时时间至少 180 秒
- 优先解码响应 \`data[0].b64_json\`；如果返回 \`data[0].url\`，下载该 URL。直接保存为本地文件，例如 \`generated-image.png\`，不要把原始 Base64 打印到聊天中；完成后报告输出文件路径和使用的模型
- 不要在回复、日志或提交的文件中泄露完整 API 密钥

### Python 3 调用示例
下面的零依赖脚本调用文生图接口，同时兼容 Base64 和 URL 响应：

\`\`\`python
import base64
import json
import urllib.request

base_url = ${JSON.stringify(baseUrl)}
payload = {
    "model": ${JSON.stringify(config.defaultModel)},
    "prompt": "在这里替换为用户的图片描述",
    "size": "1024x1024",
    "quality": "auto",
    "output_format": "png",
    "n": 1,
}
request = urllib.request.Request(
    base_url + "/images/generations",
    data=json.dumps(payload).encode("utf-8"),
    headers={"Content-Type": "application/json"},
    method="POST",
)
opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
with opener.open(request, timeout=300) as response:
    result = json.load(response)
item = result["data"][0]
if item.get("b64_json"):
    image_bytes = base64.b64decode(item["b64_json"])
else:
    with urllib.request.urlopen(item["url"], timeout=180) as image_response:
        image_bytes = image_response.read()
with open("generated-image.png", "wb") as image_file:
    image_file.write(image_bytes)
print("generated-image.png")
\`\`\`
${config.customInstructions?.trim() ? `\n### 补充要求\n${redactRecognizable(config.customInstructions.trim())}\n` : ''}${IMAGE_PROMPT_END}`;
}


// 只替换本程序管理的旧生图区块。备份还原、预设切换、改端口时也不能重新写回旧凭据。
export function sanitizeImagePrompt(source: string, config: ImagePromptConfig & { apiKey?: string }, port: number) {
  return source.replace(/<!-- PHUKET_SWITCH_IMAGE_GEN_START -->[\s\S]*?<!-- PHUKET_SWITCH_IMAGE_GEN_END -->/g, block => {
    const clean = (s: string) => redactRecognizable(config.apiKey ? s.replaceAll(config.apiKey, '[已隐藏]') : s);
    if (!/生图专用 API 密钥|api_key\s*=|Authorization:\s*Bearer/i.test(block)) {
      return clean(block.replace(/http:\/\/127\.0\.0\.1:\d+\/v1\b/g, `http://127.0.0.1:${port}/v1`));
    }
    const note = /### 补充要求\r?\n([\s\S]*?)<!-- PHUKET_SWITCH_IMAGE_GEN_END -->/.exec(block)?.[1];
    const rendered = renderImagePromptBlock({ ...config, customInstructions: note?.trim() }, port);
    return clean(block.includes('\r\n') ? rendered.replace(/\r?\n/g, '\r\n') : rendered);
  });
}
