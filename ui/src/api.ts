// iprelay 管理面 API 客户端。所有接口挂在 /api 前缀下；
// 变更类接口需要 x-admin-token（来自配置 [auth].admin_token），空则不校验。

const TOKEN_KEY = 'iprelay_admin_token'

export function getToken(): string {
  return localStorage.getItem(TOKEN_KEY) || ''
}
export function setToken(t: string) {
  if (t) localStorage.setItem(TOKEN_KEY, t)
  else localStorage.removeItem(TOKEN_KEY)
}

export class ApiError extends Error {}

async function request<T = any>(path: string, opts: RequestInit = {}): Promise<T> {
  const headers = new Headers(opts.headers)
  const token = getToken()
  if (token) headers.set('x-admin-token', token)
  if (opts.body) headers.set('content-type', 'application/json')

  const res = await fetch('/api' + path, { ...opts, headers })
  const text = await res.text()
  const data = text ? JSON.parse(text) : {}
  if (!res.ok || data.ok === false) {
    throw new ApiError(data.error || `HTTP ${res.status}`)
  }
  return data as T
}

export const api = {
  // 概览 / 健康
  overview: () => request('/overview'),
  stats: () => request('/pool/stats'),

  // 节点
  listNodes: (q: Record<string, any> = {}) => {
    const sp = new URLSearchParams()
    Object.entries(q).forEach(([k, v]) => {
      if (v !== undefined && v !== null && v !== '') sp.set(k, String(v))
    })
    return request('/nodes?' + sp.toString())
  },
  nodeDetail: (id: string) => request('/nodes/' + encodeURIComponent(id)),
  nodeProbes: (id: string) => request('/nodes/' + encodeURIComponent(id) + '/probes'),
  disableNode: (id: string, disabled: boolean) =>
    request('/nodes/' + encodeURIComponent(id) + '/disable', {
      method: 'POST',
      body: JSON.stringify({ disabled }),
    }),
  renewNode: (id: string, secs?: number) =>
    request('/nodes/' + encodeURIComponent(id) + '/renew', {
      method: 'POST',
      body: JSON.stringify({ secs }),
    }),
  deleteNode: (id: string) => request('/nodes/' + encodeURIComponent(id), { method: 'DELETE' }),
  deleteMany: (ids: string[]) =>
    request('/nodes/delete', { method: 'POST', body: JSON.stringify({ ids }) }),
  clearNodes: () => request('/nodes/clear', { method: 'POST' }),

  // 导入
  previewNodes: (body: any) =>
    request('/nodes/preview', { method: 'POST', body: JSON.stringify(body) }),
  importNodes: (body: any) =>
    request('/nodes/batch', { method: 'POST', body: JSON.stringify(body) }),

  // 凭据
  listCreds: () => request('/credentials'),
  upsertCred: (body: any) =>
    request('/credentials', { method: 'POST', body: JSON.stringify(body) }),
  deleteCred: (id: string) =>
    request('/credentials/' + encodeURIComponent(id), { method: 'DELETE' }),

  // 配置 / 探测策略
  getConfig: () => request('/config'),
  setProbeMode: (mode: string) =>
    request('/config/probe-mode', { method: 'POST', body: JSON.stringify({ mode }) }),
  setStrategy: (strategy: string) =>
    request('/config/strategy', { method: 'POST', body: JSON.stringify({ strategy }) }),
  setProbeCfg: (body: any) =>
    request('/config/probe', { method: 'POST', body: JSON.stringify(body) }),

  // 探测（验收核心）
  probeCheck: (body: any) =>
    request('/probe/check', { method: 'POST', body: JSON.stringify(body) }),
  probeUrl: (body: any) =>
    request('/probe/url', { method: 'POST', body: JSON.stringify(body) }),
  probeKick: (ids: string[] = []) =>
    request('/probe/kick', { method: 'POST', body: JSON.stringify({ ids }) }),
}

// ---- 通用类型（与后端 Node 对齐，前端只取展示需要的字段）----
export interface NodeView {
  id: string
  host: string
  port: number
  username?: string | null
  password: string // 已脱敏（***）
  proto: string
  country?: string | null
  vendor?: string | null
  tags: string[]
  weight: number
  state: string
  created_at: number
  updated_at: number
  expire_at: number
  draining_since?: number | null
  disabled: boolean
  health: { score: number; last_ok: boolean; consecutive_fail: number; last_seen: number; latency_ms?: number | null }
  proxy_url: string
}

export interface ProbeItem {
  endpoint: string
  username?: string | null
  proto: string
  ok: boolean
  latency_ms?: number | null
  http_status?: number | null
  exit_ip?: string | null
  error?: string | null
}

export interface Overview {
  stats: {
    total: number
    assignable: number
    healthy: number
    degraded: number
    dead: number
    draining: number
    bytes_up: number
    bytes_down: number
    conns: number
  }
  probe_mode: string
  probe_enabled: boolean
  strategy: string
  snapshot_generation: number
  listen: { http: string; socks5: string; admin: string }
  ttl_secs: number
  forced_closed: number
  uptime_secs: number
}
