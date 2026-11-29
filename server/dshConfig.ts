import { providerModelNames } from '../shared/constants.js';
import type { Provider } from '../shared/types.js';
import { conflict, httpBase, normalizeV1Base, stripV1, stripV1Beta } from './common.js';
import { cliPaths, managedText, type Plan } from './configFiles.js';
import { dshCredentials, dshMap, dshPatch, dumpDshYaml, isDshMap } from './dshYaml.js';

export const DSH_PROVIDER_ID = 'phuket-switch';
export const DSH_API_KEY_ENV = 'PHUKET_SWITCH_API_KEY';
const llm = 'llm-pi-ai', agent = 'agent-default-model';
type Files = ReturnType<typeof cliPaths>;
export function dshEndpoint(p: Provider, proxyRoot?: string) {
  const local = proxyRoot && `${stripV1(proxyRoot)}/deepseek-harness`;
  if (p.protocol === 'anthropic-messages') return { api: 'anthropic-messages', baseURL: local || stripV1(p.baseUrl) };
  if (p.protocol === 'gemini-native') return { api: 'google-generative-ai', baseURL: `${local || stripV1Beta(p.baseUrl)}/v1beta` };
  const domestic = /deepseek|kimi|glm|zhipu|moonshot|qwen|minimax|grok/i.test(`${p.phuketPlatform ?? ''} ${p.phuketGroupName ?? ''} ${p.model ?? ''}`);
  return { api: domestic ? 'openai-completions' : 'openai-responses', baseURL: normalizeV1Base(local || p.baseUrl) };
}
const plugin = (items: unknown[], id: string) => items.filter(isDshMap).find(item => item.id === id);
export function dshPlan(f: Files, p: Provider, proxyRoot?: string): Plan {
  const credentials = dshCredentials(managedText(f.dshCredentials));
  const refs = { ...dshMap(credentials.refs), [DSH_API_KEY_ENV]: proxyRoot ? 'phuket-switch-local' : p.apiKey };
  const patch = dshPatch(managedText(f.dshDesktopPatch));
  const models = providerModelNames(p);
  if (!models.length) throw conflict('Select a model for the DeepSeek Harness provider before syncing.');
  const reasoningEfforts = { off: null, low: 'low', medium: 'medium', high: 'high', xhigh: 'xhigh', max: 'max' };
  const provider = { displayName: p.name, apiKeyEnv: DSH_API_KEY_ENV, ...dshEndpoint(p, proxyRoot),
    models: models.map(id => ({ id, name: id, input: ['text', 'image'], reasoningEfforts })) };
  function upsert(id: string, edit: (config: Record<string, unknown>) => Record<string, unknown>) {
    const current = plugin(patch, id);
    const next = { ...current, id, name: `@deepseek-ai/dsh-${id}`, config: edit(dshMap(current?.config)) };
    if (current) patch[patch.indexOf(current)] = next; else patch.push(next);
  }
  upsert(llm, config => ({ ...config, providers: { ...dshMap(config.providers), [DSH_PROVIDER_ID]: provider } }));
  upsert(agent, config => ({ ...config, provider: DSH_PROVIDER_ID, model: models[0], reasoningEffort: 'max' }));
  return new Map([[f.dshCredentials, dumpDshYaml({ version: 1, records: {}, ...credentials, refs })], [f.dshDesktopPatch, dumpDshYaml(patch)]]);
}
export function readDshState(f: Files) {
  const patch = dshPatch(managedText(f.dshDesktopPatch));
  const selection = dshMap(plugin(patch, agent)?.config), providers = dshMap(dshMap(plugin(patch, llm)?.config).providers);
  const provider = dshMap(typeof selection.provider === 'string' && Object.hasOwn(providers, selection.provider) ? providers[selection.provider] : undefined);
  const refs = dshMap(dshCredentials(managedText(f.dshCredentials)).refs);
  const key = typeof provider.apiKeyEnv === 'string' && Object.hasOwn(refs, provider.apiKeyEnv) ? refs[provider.apiKeyEnv] : undefined;
  return { base: typeof provider.baseURL === 'string' && httpBase(provider.baseURL) ? provider.baseURL : null,
    api: provider.api, model: typeof selection.model === 'string' ? selection.model : null, key: typeof key === 'string' ? key : undefined };
}
