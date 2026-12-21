import type { McpTokenInfo } from '@/types';
import { api } from './api';

export function endpoint() {
  return new URL(api.getUri({ url: '/mcp' }), window.location.origin).href;
}

export async function listTokens(signal: AbortSignal) {
  const { data } = await api.get<McpTokenInfo[]>('/mcp/tokens', { signal });
  return data;
}

export async function issueToken(name: string, scope: 'read' | 'create' | 'manage') {
  const { data } = await api.post<{ info: McpTokenInfo; token: string }>('/mcp/tokens', {
    name,
    can_create: scope === 'create' || scope === 'manage',
    can_manage: scope === 'manage',
  });
  return data;
}

export async function revokeToken(id: string) {
  await api.delete(`/mcp/tokens/${id}`);
}
