import { useEffect, useMemo, useState } from 'react'
import { api, getToken, setToken, ApiError, NodeView, ProbeItem, Overview, SubscriptionView } from './api'

// ===========================================================================
// 通用 UI 原语
// ===========================================================================

function Card({
  title,
  right,
  children,
  className = '',
}: {
  title?: string
  right?: React.ReactNode
  children: React.ReactNode
  className?: string
}) {
  return (
    <div className={`bg-panel rounded-xl shadow-soft border border-line ${className}`}>
      {title && (
        <div className="flex items-center justify-between px-4 py-3 border-b border-line">
          <h3 className="font-semibold text-ink-strong">{title}</h3>
          {right}
        </div>
      )}
      <div className="p-4">{children}</div>
    </div>
  )
}

function Button({
  children,
  onClick,
  disabled,
  variant = 'primary',
  className = '',
}: {
  children: React.ReactNode
  onClick?: () => void
  disabled?: boolean
  variant?: 'primary' | 'ghost' | 'danger' | 'soft'
  className?: string
}) {
  const base =
    'inline-flex items-center justify-center gap-1 rounded-lg px-3 py-1.5 text-sm font-medium transition disabled:opacity-50 disabled:cursor-not-allowed'
  const styles: Record<string, string> = {
    primary: 'bg-accent text-white hover:opacity-90',
    ghost: 'bg-panel text-ink border border-line hover:bg-panel-muted',
    soft: 'bg-accent-weak text-accent hover:opacity-90',
    danger: 'bg-danger text-white hover:opacity-90',
  }
  return (
    <button className={`${base} ${styles[variant]} ${className}`} onClick={onClick} disabled={disabled}>
      {children}
    </button>
  )
}

function fmtBytes(n: number): string {
  if (!n) return '0 B'
  const u = ['B', 'KB', 'MB', 'GB', 'TB']
  const i = Math.floor(Math.log(n) / Math.log(1024))
  return (n / Math.pow(1024, i)).toFixed(1) + ' ' + u[i]
}
function fmtUptime(s: number): string {
  const h = Math.floor(s / 3600)
  const m = Math.floor((s % 3600) / 60)
  const d = Math.floor(h / 24)
  if (d > 0) return `${d}天${h % 24}时`
  if (h > 0) return `${h}时${m}分`
  return `${m}分`
}
function stateBadge(state: string, disabled?: boolean): { text: string; cls: string } {
  if (disabled) return { text: '已禁用', cls: 'bg-panel-muted text-ink' }
  switch (state) {
    case 'Healthy':
      return { text: '健康', cls: 'bg-ok-weak text-ok' }
    case 'Degraded':
      return { text: '降级', cls: 'bg-warn-weak text-warn' }
    case 'Dead':
      return { text: '失效', cls: 'bg-danger-weak text-danger' }
    case 'Draining':
      return { text: '下线中', cls: 'bg-accent-weak text-accent' }
    case 'Pending':
      return { text: '待探测', cls: 'bg-accent-weak text-accent' }
    default:
      return { text: state, cls: 'bg-panel-muted text-ink' }
  }
}

// 订阅同步状态识别色（状态识别色增强：连续语义 + 图例见订阅页）
function subStatusBadge(status: string): { text: string; cls: string } {
  switch (status) {
    case 'ok':
      return { text: '已同步', cls: 'bg-ok-weak text-ok' }
    case 'never':
      return { text: '未同步', cls: 'bg-panel-muted text-ink' }
    case 'syncing':
      return { text: '同步中', cls: 'bg-accent-weak text-accent' }
    case 'degraded':
      return { text: '部分失败', cls: 'bg-warn-weak text-warn' }
    case 'error':
      return { text: '失败', cls: 'bg-danger-weak text-danger' }
    default:
      return { text: status, cls: 'bg-panel-muted text-ink' }
  }
}

// 节点延迟连续色阶：返回 Tailwind 文字色类（<100ms 绿 … ≥800ms/超时 红）
function latencyColor(ms?: number | null): string {
  if (ms == null) return 'text-muted'
  if (ms < 100) return 'text-ok'
  if (ms < 250) return 'text-ok'
  if (ms < 500) return 'text-warn'
  if (ms < 800) return 'text-warn'
  return 'text-danger'
}

function useApi<T>(fn: () => Promise<T>, deps: any[] = []) {
  const [data, setData] = useState<T | null>(null)
  const [err, setErr] = useState<string | null>(null)
  const [loading, setLoading] = useState(true)
  const reload = () => {
    setLoading(true)
    setErr(null)
    fn()
      .then(setData)
      .catch((e) => setErr(e instanceof Error ? e.message : String(e)))
      .finally(() => setLoading(false))
  }
  useEffect(() => {
    reload()
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, deps)
  return { data, err, loading, reload, setData }
}

// ===========================================================================
// 主应用
// ===========================================================================

type View = 'dashboard' | 'nodes' | 'import' | 'credentials' | 'probe' | 'subscriptions' | 'exports'

const NAV: { key: View; label: string; icon: string }[] = [
  { key: 'dashboard', label: '概览', icon: '▦' },
  { key: 'nodes', label: '节点池', icon: '☰' },
  { key: 'import', label: '批量导入', icon: '↧' },
  { key: 'subscriptions', label: '机场订阅', icon: '☁' },
  { key: 'credentials', label: '南向凭据', icon: '🔑' },
  { key: 'exports', label: '分发订阅', icon: '⇪' },
  { key: 'probe', label: '探测', icon: '◎' },
]

export default function App() {
  const [view, setView] = useState<View>('dashboard')
  const [token, setTokenState] = useState(getToken())
  const [toast, setToast] = useState<{ kind: 'ok' | 'err'; msg: string } | null>(null)

  const notify = (kind: 'ok' | 'err', msg: string) => {
    setToast({ kind, msg })
    setTimeout(() => setToast(null), 3200)
  }

  const onSaveToken = (t: string) => {
    setToken(t)
    setTokenState(t)
    notify('ok', '管理 Token 已保存（本机浏览器）')
  }

  return (
    <div className="flex h-full">
      {/* 侧边栏（统一 panel，取消暗侧亮主割裂） */}
      <aside className="w-56 shrink-0 bg-panel border-r border-line flex flex-col">
        <div className="px-4 py-4 border-b border-line">
          <div className="flex items-center gap-2">
            <div className="w-8 h-8 rounded-lg bg-accent grid place-items-center text-white font-bold">i</div>
            <div>
              <div className="text-base font-bold text-ink-strong">iprelay</div>
              <div className="text-xs text-muted">IP 代理中转站</div>
            </div>
          </div>
        </div>
        <nav className="flex-1 p-2 space-y-1">
          {NAV.map((n) => (
            <button
              key={n.key}
              onClick={() => setView(n.key)}
              className={`w-full flex items-center gap-2 px-3 py-2 rounded-lg text-sm transition ${
                view === n.key ? 'bg-accent-weak text-accent font-medium' : 'hover:bg-panel-muted text-ink'
              }`}
            >
              <span className="w-4 text-center">{n.icon}</span>
              {n.label}
            </button>
          ))}
        </nav>
        <TokenBox token={token} onSave={onSaveToken} />
      </aside>

      {/* 主区 */}
      <main className="flex-1 flex flex-col overflow-hidden">
        <TopBar view={view} />
        <div className="flex-1 overflow-auto">
          {view === 'dashboard' && <Dashboard onNotify={notify} go={setView} />}
          {view === 'nodes' && <Nodes onNotify={notify} />}
          {view === 'import' && <Import onNotify={notify} />}
          {view === 'subscriptions' && <Subscriptions onNotify={notify} />}
          {view === 'credentials' && <Credentials onNotify={notify} />}
          {view === 'exports' && <Exports onNotify={notify} />}
          {view === 'probe' && <Probe onNotify={notify} />}
        </div>
      </main>

      {toast && (
        <div
          className={`fixed top-4 right-4 z-50 px-4 py-2 rounded-lg shadow-lg text-sm text-white ${
            toast.kind === 'ok' ? 'bg-ok' : 'bg-danger'
          }`}
        >
          {toast.msg}
        </div>
      )}
    </div>
  )
}

function TokenBox({ token, onSave }: { token: string; onSave: (t: string) => void }) {
  const [editing, setEditing] = useState(false)
  const [val, setVal] = useState(token)
  return (
    <div className="p-3 border-t border-line">
      {editing ? (
        <div className="space-y-2">
          <input
            className="w-full px-2 py-1 rounded bg-panel-muted border border-line text-xs text-ink"
            placeholder="粘贴 x-admin-token"
            value={val}
            onChange={(e) => setVal(e.target.value)}
          />
          <div className="flex gap-2">
            <Button
              variant="soft"
              className="flex-1"
              onClick={() => {
                onSave(val)
                setEditing(false)
              }}
            >
              保存
            </Button>
            <Button variant="ghost" className="flex-1" onClick={() => setEditing(false)}>
              取消
            </Button>
          </div>
        </div>
      ) : (
        <button
          className="w-full text-left text-xs text-muted hover:text-ink"
          onClick={() => {
            setVal(token)
            setEditing(true)
          }}
        >
          Token: {token ? `${token.slice(0, 6)}…` : '未设置（无需鉴权）'}
        </button>
      )}
    </div>
  )
}

// ===========================================================================
// 顶栏（参考 ai-control-console.html：breadcrumb + 状态 pill + 主题切换）
// ===========================================================================

function TopBar({ view }: { view: View }) {
  const nav = NAV.find((n) => n.key === view)
  const [stats, setStats] = useState<{ total?: number; healthy?: number } | null>(null)
  const [theme, setTheme] = useState<string>(
    () => document.documentElement.getAttribute('data-theme') || 'light',
  )

  useEffect(() => {
    api
      .overview()
      .then((r) => setStats({ total: r.stats.total, healthy: r.stats.healthy }))
      .catch(() => setStats(null))
  }, [view])

  const toggleTheme = () => {
    const next = theme === 'dark' ? 'light' : 'dark'
    document.documentElement.setAttribute('data-theme', next)
    try {
      localStorage.setItem('iprelay_theme', next)
    } catch {
      /* ignore */
    }
    setTheme(next)
  }

  return (
    <header className="flex items-center gap-4 border-b border-line bg-panel px-5 py-3">
      <div>
        <h1 className="text-base font-bold text-ink-strong">{nav?.label}</h1>
        <div className="text-xs text-muted">IP 代理中转站 · {nav?.label}</div>
      </div>
      <div className="flex-1" />
      {stats && (
        <span className="inline-flex items-center gap-2 rounded-full bg-panel-muted px-3 py-1.5 text-xs font-medium text-muted">
          <span className="dot ok" />
          节点池 {stats.healthy ?? 0}/{stats.total ?? 0} 在线
        </span>
      )}
      <button
        onClick={toggleTheme}
        className="rounded-lg border border-line bg-panel-muted px-3 py-1.5 text-sm text-ink hover:border-accent hover:text-accent transition"
      >
        {theme === 'dark' ? '🌞 亮色' : '🌙 暗色'}
      </button>
    </header>
  )
}

// ===========================================================================
// Dashboard
// ===========================================================================

function Dashboard({ onNotify, go }: { onNotify: (k: 'ok' | 'err', m: string) => void; go: (v: View) => void }) {
  const { data, err, loading, reload } = useApi<Overview>(() => api.overview(), [])
  const ov = data

  // 端到端可用性（南向代理 → 机场节点 → 外网）：验收「节点池放在机场上并可通」的实时可视化抓手
  const [subCount, setSubCount] = useState<number | null>(null)
  const [e2e, setE2e] = useState<{
    reachable: boolean
    latency_ms?: number | null
    exit_ip?: string | null
    http_status?: number | null
    target?: string
    proxy?: string
    error?: string | null
  } | null>(null)
  const [e2eLoading, setE2eLoading] = useState(false)
  const verifyE2e = () => {
    setE2eLoading(true)
    api
      .e2eDiagnose()
      .then(setE2e)
      .catch((e) => onNotify('err', '端到端检测失败：' + (e as Error).message))
      .finally(() => setE2eLoading(false))
  }
  useEffect(() => {
    verifyE2e()
    api
      .listSubs()
      .then((r) => setSubCount((r.items || []).length))
      .catch(() => setSubCount(null))
  }, [])

  return (
    <div className="p-6 space-y-5">
      <div className="flex items-center justify-between">
        <h1 className="text-xl font-bold text-ink-strong">概览</h1>
        <Button variant="ghost" onClick={reload}>
          刷新
        </Button>
      </div>

      {err && <div className="text-danger text-sm">加载失败：{err}</div>}
      {loading && !ov && <div className="text-muted text-sm">加载中…</div>}

      {ov && (
        <>
          <div className="grid grid-cols-2 md:grid-cols-4 gap-4">
            <Stat label="节点总数" value={ov.stats.total} accent="text-accent" />
            <Stat label="可分配" value={ov.stats.assignable} accent="text-ok" />
            <Stat label="健康 / 降级 / 失效" value={`${ov.stats.healthy} / ${ov.stats.degraded} / ${ov.stats.dead}`} />
            <Stat label="下线中" value={ov.stats.draining} accent="text-accent" />
            <Stat label="上行流量" value={fmtBytes(ov.stats.bytes_up)} />
            <Stat label="下行流量" value={fmtBytes(ov.stats.bytes_down)} />
            <Stat label="当前连接" value={ov.stats.conns} />
            <Stat label="强制关闭数" value={ov.forced_closed} />
          </div>

          <div className="grid grid-cols-1 md:grid-cols-3 gap-4">
            <Card title="运行信息">
              <dl className="text-sm space-y-2">
                <Row k="探测模式" v={ov.probe_mode} />
                <Row k="探测开关" v={ov.probe_enabled ? '开启' : '关闭'} />
                <Row k="调度策略" v={ov.strategy} />
                <Row k="默认 TTL" v={`${Math.round(ov.ttl_secs / 3600)} 小时`} />
                <Row k="快照代数" v={String(ov.snapshot_generation)} />
                <Row k="运行时长" v={fmtUptime(ov.uptime_secs)} />
              </dl>
            </Card>
            <Card title="监听地址">
              <dl className="text-sm space-y-2">
                <Row k="南向 HTTP" v={ov.listen.http} />
                <Row k="南向 SOCKS5" v={ov.listen.socks5} />
                <Row k="管理 / Web" v={ov.listen.admin} />
              </dl>
            </Card>
            <Card title="快捷操作">
              <div className="space-y-2">
                <Button className="w-full" onClick={() => go('probe')}>
                  去探测 / 批量验活
                </Button>
                <Button variant="soft" className="w-full" onClick={() => go('import')}>
                  批量导入代理
                </Button>
                <Button
                  variant="ghost"
                  className="w-full"
                  onClick={() => {
                    api
                      .probeKick([])
                      .then(() => onNotify('ok', '已触发全池探测'))
                      .catch((e) => onNotify('err', '触发失败：' + (e as Error).message))
                  }}
                >
                  立即全池探测一次
                </Button>
              </div>
            </Card>
          </div>

          {/* 验收可视化：南向凭证(订阅) → 节点池 → 端到端可通 */}
          <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
            <Card
              title="端到端可用性（南向代理 → 机场节点 → 外网）"
              right={
                <Button variant="ghost" disabled={e2eLoading} onClick={verifyE2e}>
                  {e2eLoading ? '检测中…' : '立即验证'}
                </Button>
              }
            >
              <div className="flex items-center gap-4">
                <span
                  className={`px-3 py-1 rounded-full text-sm font-medium whitespace-nowrap ${
                    e2e == null
                      ? 'bg-panel-muted text-muted'
                      : e2e.reachable
                      ? 'bg-ok-weak text-ok'
                      : 'bg-danger-weak text-danger'
                  }`}
                >
                  {e2e == null ? '待检测' : e2e.reachable ? '✓ 可通' : '✗ 不可通'}
                </span>
                {e2e && (
                  <dl className="text-sm space-y-1 flex-1">
                    <Row k="出口 IP" v={e2e.exit_ip || '-'} />
                    <Row k="延迟" v={e2e.latency_ms != null ? `${e2e.latency_ms} ms` : '-'} />
                    <Row k="HTTP" v={e2e.http_status != null ? String(e2e.http_status) : '-'} />
                    <Row k="代理入口" v={<span className="font-mono text-xs">{e2e.proxy}</span>} />
                    {e2e.error && <Row k="错误" v={<span className="text-danger break-all">{e2e.error}</span>} />}
                  </dl>
                )}
              </div>
            </Card>

            <Card title="机场订阅（南向凭证）">
              <div className="flex items-center gap-3">
                <div className="text-3xl font-bold text-accent">{subCount ?? '…'}</div>
                <div className="text-xs text-muted leading-relaxed">
                  已配置订阅数
                  <br />
                  节点池的来源（机场节点经此进入项目）
                </div>
              </div>
            </Card>
          </div>
        </>
      )}
    </div>
  )
}

function Stat({ label, value, accent = 'text-ink-strong' }: { label: string; value: React.ReactNode; accent?: string }) {
  return (
    <div className="bg-panel rounded-xl shadow-sm border border-line p-4">
      <div className="text-xs text-muted">{label}</div>
      <div className={`text-2xl font-bold mt-1 ${accent}`}>{value}</div>
    </div>
  )
}
function Row({ k, v }: { k: string; v: React.ReactNode }) {
  return (
    <div className="flex justify-between">
      <dt className="text-muted">{k}</dt>
      <dd className="font-medium text-ink-strong">{v}</dd>
    </div>
  )
}

// ===========================================================================
// 节点池
// ===========================================================================

function Nodes({ onNotify }: { onNotify: (k: 'ok' | 'err', m: string) => void }) {
  const [limit, setLimit] = useState(25)
  const [offset, setOffset] = useState(0)
  const [state, setState] = useState('')
  const [proto, setProto] = useState('')
  const [q, setQ] = useState('')
  const [items, setItems] = useState<NodeView[]>([])
  const [total, setTotal] = useState(0)
  const [loading, setLoading] = useState(true)
  const [err, setErr] = useState<string | null>(null)
  const [detail, setDetail] = useState<NodeView | null>(null)
  const [probes, setProbes] = useState<any[]>([])
  const [testingId, setTestingId] = useState<string | null>(null)
  const [testResult, setTestResult] = useState<{
    id: string
    reachable: boolean
    latency_ms?: number | null
    exit_ip?: string | null
    error?: string | null
  } | null>(null)

  const testNode = (n: NodeView) => {
    setTestingId(n.id)
    setTestResult(null)
    api
      .testNode(n.id)
      .then((r) => {
        setTestResult({
          id: n.id,
          reachable: r.reachable,
          latency_ms: r.latency_ms,
          exit_ip: r.exit_ip,
          error: r.error,
        })
        onNotify(
          r.reachable ? 'ok' : 'err',
          `${n.host}:${n.port} 测试${r.reachable ? '可达' : '不可达'}` +
            (r.latency_ms != null ? ` · ${r.latency_ms}ms` : '') +
            (r.exit_ip ? ` · 出口 ${r.exit_ip}` : ''),
        )
      })
      .catch((e) => onNotify('err', '测试失败：' + (e as Error).message))
      .finally(() => setTestingId(null))
  }

  const load = () => {
    setLoading(true)
    setErr(null)
    api
      .listNodes({ limit, offset, state, proto, q })
      .then((r) => {
        setItems(r.items)
        setTotal(r.total)
      })
      .catch((e) => setErr((e as Error).message))
      .finally(() => setLoading(false))
  }
  useEffect(load, [limit, offset, state, proto, q])

  const act = (label: string, fn: () => Promise<any>) => {
    fn()
      .then(() => {
        onNotify('ok', label + '成功')
        load()
        setDetail(null)
      })
      .catch((e) => onNotify('err', label + '失败：' + (e as Error).message))
  }

  const openDetail = (n: NodeView) => {
    setDetail(n)
    api.nodeProbes(n.id).then((r) => setProbes(r.items || [])).catch(() => setProbes([]))
  }

  return (
    <div className="p-6 space-y-4">
      <div className="flex items-center justify-between">
        <h1 className="text-xl font-bold text-ink-strong">节点池（{total}）</h1>
        <div className="flex gap-2 items-center text-sm">
          <input
            className="px-2 py-1 border rounded-lg text-sm"
            placeholder="搜索 host/用户"
            value={q}
            onChange={(e) => {
              setOffset(0)
              setQ(e.target.value)
            }}
          />
          <select className="px-2 py-1 border rounded-lg text-sm" value={state} onChange={(e) => { setState(e.target.value); setOffset(0) }}>
            <option value="">全部状态</option>
            <option value="Healthy">健康</option>
            <option value="Degraded">降级</option>
            <option value="Dead">失效</option>
            <option value="Draining">下线中</option>
            <option value="Pending">待探测</option>
          </select>
          <select className="px-2 py-1 border rounded-lg text-sm" value={proto} onChange={(e) => { setProto(e.target.value); setOffset(0) }}>
            <option value="">全部协议</option>
            <option value="Http">HTTP</option>
            <option value="Socks5">SOCKS5</option>
            <option value="Direct">Direct</option>
          </select>
        </div>
      </div>

      {err && <div className="text-danger text-sm">加载失败：{err}</div>}
      {loading && <div className="text-muted text-sm">加载中…</div>}

      <div className="bg-panel rounded-xl shadow-sm border border-line overflow-hidden">
        <table className="w-full text-sm">
          <thead className="bg-panel-muted text-muted">
            <tr>
              <th className="text-left px-3 py-2">出口</th>
              <th className="text-left px-3 py-2">协议</th>
              <th className="text-left px-3 py-2">状态</th>
              <th className="text-left px-3 py-2">评分</th>
              <th className="text-left px-3 py-2">延迟</th>
              <th className="text-left px-3 py-2">过期</th>
              <th className="text-right px-3 py-2">操作</th>
            </tr>
          </thead>
          <tbody>
            {items.map((n) => {
              const b = stateBadge(n.state, n.disabled)
              return (
                <tr key={n.id} className="border-t border-line hover:bg-panel-muted cursor-pointer" onClick={() => openDetail(n)}>
                  <td className="px-3 py-2 font-mono text-xs">
                    {n.host}:{n.port}
                    {n.username && <div className="text-muted">@{n.username}</div>}
                  </td>
                  <td className="px-3 py-2">{n.proto}</td>
                  <td className="px-3 py-2">
                    <span className={`px-2 py-0.5 rounded-full text-xs ${b.cls}`}>{b.text}</span>
                  </td>
                  <td className="px-3 py-2">{n.health?.score?.toFixed?.(1) ?? '-'}</td>
                  <td className={`px-3 py-2 ${latencyColor(n.health?.latency_ms)}`}>
                    {n.health?.latency_ms != null ? n.health.latency_ms + 'ms' : '-'}
                  </td>
                  <td className="px-3 py-2 text-xs text-muted">
                    {n.expire_at ? new Date(n.expire_at * 1000).toLocaleString() : '-'}
                  </td>
                  <td className="px-3 py-2 text-right space-x-1" onClick={(e) => e.stopPropagation()}>
                    <Button variant="ghost" disabled={testingId === n.id} onClick={() => testNode(n)}>
                      {testingId === n.id ? '测试中…' : '测试'}
                    </Button>
                    <Button variant="ghost" onClick={() => act(n.disabled ? '启用' : '禁用', () => api.disableNode(n.id, !n.disabled))}>
                      {n.disabled ? '启用' : '禁用'}
                    </Button>
                    <Button variant="soft" onClick={() => act('续期', () => api.renewNode(n.id))}>
                      续期
                    </Button>
                    <Button variant="danger" onClick={() => act('删除', () => api.deleteNode(n.id))}>
                      删
                    </Button>
                  </td>
                </tr>
              )
            })}
            {items.length === 0 && !loading && (
              <tr>
                <td colSpan={7} className="px-3 py-8 text-center text-muted">
                  暂无节点，去「批量导入」添加
                </td>
              </tr>
            )}
          </tbody>
        </table>
      </div>

      <div className="flex items-center justify-between text-sm text-muted">
        <span>
          第 {offset + 1}–{Math.min(offset + limit, total)} / 共 {total}
        </span>
        <div className="flex gap-2">
          <Button variant="ghost" disabled={offset === 0} onClick={() => setOffset(Math.max(0, offset - limit))}>
            上一页
          </Button>
          <Button variant="ghost" disabled={offset + limit >= total} onClick={() => setOffset(offset + limit)}>
            下一页
          </Button>
        </div>
      </div>

      {detail && (
        <Modal title={`节点详情 · ${detail.host}:${detail.port}`} onClose={() => setDetail(null)}>
          <div className="flex items-center gap-3 mb-3">
            <Button variant="soft" disabled={testingId === detail.id} onClick={() => testNode(detail)}>
              {testingId === detail.id ? '测试中…' : '单击测试'}
            </Button>
            {testResult && testResult.id === detail.id && (
              <span className={`text-sm ${testResult.reachable ? 'text-ok' : 'text-danger'}`}>
                {testResult.reachable ? '✓ 可达' : '✗ 不可达'}
                {testResult.latency_ms != null && ` · ${testResult.latency_ms}ms`}
                {testResult.exit_ip && ` · 出口 ${testResult.exit_ip}`}
                {!testResult.reachable && testResult.error && ` · ${testResult.error}`}
              </span>
            )}
          </div>
          <div className="grid grid-cols-2 gap-3 text-sm">
            <Row k="ID" v={<span className="font-mono text-xs">{detail.id}</span>} />
            <Row k="协议" v={detail.proto} />
            <Row k="状态" v={stateBadge(detail.state, detail.disabled).text} />
            <Row k="权重" v={String(detail.weight)} />
            <Row k="标签" v={detail.tags.join(', ') || '-'} />
            <Row k="国家/厂商" v={`${detail.country || '-'} / ${detail.vendor || '-'}`} />
            <Row k="代理 URL" v={<span className="font-mono text-xs break-all">{detail.proxy_url}</span>} />
            <Row k="健康分" v={String(detail.health?.score ?? '-')} />
            <Row k="连续失败" v={String(detail.health?.consecutive_fail ?? 0)} />
            <Row k="过期时间" v={detail.expire_at ? new Date(detail.expire_at * 1000).toLocaleString() : '-'} />
          </div>
          {detail.geo && (
            <div className="mt-4">
              <div className="font-semibold text-ink mb-2">地理定位（Melissa IP 定位）</div>
              <div className="grid grid-cols-2 gap-2 text-sm">
                <Row k="IP" v={detail.geo.ip || '-'} />
                <Row k="国家" v={detail.geo.country || '-'} />
                <Row k="省" v={detail.geo.province || '-'} />
                <Row k="市" v={detail.geo.city || '-'} />
                <Row k="邮编" v={detail.geo.postal || '-'} />
                <Row k="互联网服务提供商" v={detail.geo.isp || '-'} />
                <Row k="经纬度" v={detail.geo.lat != null ? `${detail.geo.lat}, ${detail.geo.lon}` : '-'} />
                <Row k="时区" v={detail.geo.utc_offset || '-'} />
                <Row k="连接速度" v={detail.geo.conn_speed || '-'} />
                <Row k="连接类型" v={detail.geo.conn_type || '-'} />
                <Row k="域名" v={detail.geo.domain || '-'} />
              </div>
            </div>
          )}
          <div className="mt-4">
            <div className="font-semibold text-ink mb-2">最近探测记录</div>
            {probes.length === 0 && <div className="text-muted text-sm">暂无记录</div>}
            <div className="space-y-1 max-h-48 overflow-auto">
              {probes.map((p, i) => (
                <div key={i} className="text-xs flex gap-2">
                  <span className={p.outcome?.ok ? 'text-ok' : 'text-danger'}>
                    {p.outcome?.ok ? '✓' : '✗'}
                  </span>
                  <span className="text-muted">
                    {p.target} · {p.outcome?.latency_ms != null ? p.outcome.latency_ms + 'ms' : '-'}
                    {p.outcome?.exit_ip ? ' · 出口 ' + p.outcome.exit_ip : ''}
                  </span>
                </div>
              ))}
            </div>
          </div>
        </Modal>
      )}
    </div>
  )
}

function Modal({ title, children, onClose }: { title: string; children: React.ReactNode; onClose: () => void }) {
  return (
    <div className="fixed inset-0 z-40 bg-black/30 flex items-center justify-center p-4" onClick={onClose}>
      <div className="bg-panel rounded-xl shadow-xl max-w-2xl w-full max-h-[85vh] overflow-auto" onClick={(e) => e.stopPropagation()}>
        <div className="flex items-center justify-between px-5 py-3 border-b border-line">
          <h3 className="font-semibold text-ink-strong">{title}</h3>
          <button className="text-muted hover:text-ink" onClick={onClose}>
            ✕
          </button>
        </div>
        <div className="p-5">{children}</div>
      </div>
    </div>
  )
}

// ===========================================================================
// 批量导入
// ===========================================================================

function Import({ onNotify }: { onNotify: (k: 'ok' | 'err', m: string) => void }) {
  const [text, setText] = useState('')
  const [proto, setProto] = useState('http')
  const [country, setCountry] = useState('')
  const [vendor, setVendor] = useState('')
  const [tags, setTags] = useState('')
  const [ttl, setTtl] = useState('')
  const [preview, setPreview] = useState<any>(null)
  const [loading, setLoading] = useState(false)

  const doPreview = () => {
    if (!text.trim()) return onNotify('err', '请先粘贴代理清单')
    setLoading(true)
    api
      .previewNodes({
        text,
        proto,
        country: country || undefined,
        vendor: vendor || undefined,
        tags: tags.split(',').map((s) => s.trim()).filter(Boolean),
        ttl_secs: ttl ? Number(ttl) * 3600 : undefined,
      })
      .then(setPreview)
      .catch((e) => onNotify('err', '预览失败：' + (e as Error).message))
      .finally(() => setLoading(false))
  }

  const doImport = () => {
    setLoading(true)
    api
      .importNodes({
        text,
        proto,
        country: country || undefined,
        vendor: vendor || undefined,
        tags: tags.split(',').map((s) => s.trim()).filter(Boolean),
        ttl_secs: ttl ? Number(ttl) * 3600 : undefined,
        import: true,
        import_only_ok: true,
      })
      .then((r) => {
        onNotify('ok', `导入完成：新增 ${r.inserted}，更新 ${r.updated}，失败 ${r.failed}`)
        setPreview(null)
      })
      .catch((e) => onNotify('err', '导入失败：' + (e as Error).message))
      .finally(() => setLoading(false))
  }

  return (
    <div className="p-6 space-y-4 max-w-4xl">
      <h1 className="text-xl font-bold text-ink-strong">批量导入</h1>
      <Card>
        <label className="block text-sm text-muted mb-1">
          代理清单（每行一条，支持 <code>ip:port:user:pass</code> / <code>ip port user pass</code> / <code>http://user:pass@ip:port</code>）
        </label>
        <textarea
          className="w-full h-40 border rounded-lg p-2 font-mono text-xs"
          placeholder={'1.2.3.4 8080 user1 pass1\n5.6.7.8:3128:user2:pass2'}
          value={text}
          onChange={(e) => setText(e.target.value)}
        />
        <div className="grid grid-cols-2 md:grid-cols-5 gap-3 mt-3">
          <Field label="默认协议">
            <select className="w-full border rounded px-2 py-1 text-sm" value={proto} onChange={(e) => setProto(e.target.value)}>
              <option value="http">HTTP</option>
              <option value="socks5">SOCKS5</option>
            </select>
          </Field>
          <Field label="国家">
            <input className="w-full border rounded px-2 py-1 text-sm" value={country} onChange={(e) => setCountry(e.target.value)} />
          </Field>
          <Field label="厂商">
            <input className="w-full border rounded px-2 py-1 text-sm" value={vendor} onChange={(e) => setVendor(e.target.value)} />
          </Field>
          <Field label="标签(逗号)">
            <input className="w-full border rounded px-2 py-1 text-sm" value={tags} onChange={(e) => setTags(e.target.value)} />
          </Field>
          <Field label="TTL(小时)">
            <input className="w-full border rounded px-2 py-1 text-sm" value={ttl} placeholder="24" onChange={(e) => setTtl(e.target.value)} />
          </Field>
        </div>
        <div className="flex gap-2 mt-3">
          <Button onClick={doPreview} disabled={loading}>
            预览解析
          </Button>
          <Button variant="soft" onClick={doImport} disabled={loading}>
            解析并入库（仅可用）
          </Button>
        </div>
      </Card>

      {preview && (
        <Card title={`解析报告：共 ${preview.report.total_lines} 行，成功 ${preview.report.parsed}，失败 ${preview.report.failed}`}>
          {preview.report.results?.filter((r: any) => !r.ok).length > 0 && (
            <div className="mb-3 text-danger text-xs">
              {preview.report.results
                .filter((r: any) => !r.ok)
                .slice(0, 5)
                .map((r: any) => `第 ${r.line_no} 行：${r.raw} — ${r.error}`)
                .join('\n')}
            </div>
          )}
          <div className="overflow-auto max-h-72">
            <table className="w-full text-xs">
              <thead className="text-muted">
                <tr>
                  <th className="text-left px-2 py-1">出口</th>
                  <th className="text-left px-2 py-1">协议</th>
                  <th className="text-left px-2 py-1">用户</th>
                  <th className="text-left px-2 py-1">代理 URL</th>
                </tr>
              </thead>
              <tbody>
                {preview.preview.map((n: any, i: number) => (
                  <tr key={i} className="border-t border-line">
                    <td className="px-2 py-1 font-mono">{n.host}:{n.port}</td>
                    <td className="px-2 py-1">{n.proto}</td>
                    <td className="px-2 py-1">{n.username || '-'}</td>
                    <td className="px-2 py-1 font-mono text-muted break-all">{n.proxy_url}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </Card>
      )}
    </div>
  )
}

function Field({ label, children }: { label: string; children: React.ReactNode }) {
  return (
    <label className="block">
      <span className="text-xs text-muted">{label}</span>
      <div className="mt-1">{children}</div>
    </label>
  )
}

// ===========================================================================
// 凭据
// ===========================================================================

function Credentials({ onNotify }: { onNotify: (k: 'ok' | 'err', m: string) => void }) {
  const [items, setItems] = useState<any[]>([])
  const [loading, setLoading] = useState(true)
  // 每个凭据被多少个分发订阅引用（厘清「南向凭据」与「分发订阅」的关系，避免误以为重叠）
  const [refCount, setRefCount] = useState<Record<string, number>>({})
  const [form, setForm] = useState({ username: '', password: '', enabled: true, remark: '', authorization_no: '', allowed_domains: '', max_conns: 0 })

  const load = () => {
    setLoading(true)
    Promise.all([
      api.listCreds().then((r) => setItems(r.items || [])).catch(() => setItems([])),
      api
        .listExports()
        .then((r) => {
          const m: Record<string, number> = {}
          ;(r.items || []).forEach((e: any) => {
            if (e.cred_id) m[e.cred_id] = (m[e.cred_id] || 0) + 1
          })
          setRefCount(m)
        })
        .catch(() => setRefCount({})),
    ])
      .catch((e) => onNotify('err', '加载失败：' + (e as Error).message))
      .finally(() => setLoading(false))
  }
  useEffect(load, [])

  const submit = () => {
    api
      .upsertCred({
        ...form,
        allowed_domains: form.allowed_domains.split(',').map((s) => s.trim()).filter(Boolean),
      })
      .then(() => {
        onNotify('ok', '凭据已保存')
        setForm({ username: '', password: '', enabled: true, remark: '', authorization_no: '', allowed_domains: '', max_conns: 0 })
        load()
      })
      .catch((e) => onNotify('err', '保存失败：' + (e as Error).message))
  }

  return (
    <div className="p-6 space-y-4 max-w-4xl">
      <h1 className="text-xl font-bold text-ink-strong">南向凭据</h1>
      <Card title="新增 / 更新凭据">
        <div className="grid grid-cols-2 md:grid-cols-3 gap-3">
          <Field label="用户名 *">
            <input className="w-full border rounded px-2 py-1 text-sm" value={form.username} onChange={(e) => setForm({ ...form, username: e.target.value })} />
          </Field>
          <Field label="密码 *">
            <input className="w-full border rounded px-2 py-1 text-sm" value={form.password} onChange={(e) => setForm({ ...form, password: e.target.value })} />
          </Field>
          <Field label="授权编号">
            <input className="w-full border rounded px-2 py-1 text-sm" value={form.authorization_no} onChange={(e) => setForm({ ...form, authorization_no: e.target.value })} />
          </Field>
          <Field label="备注">
            <input className="w-full border rounded px-2 py-1 text-sm" value={form.remark} onChange={(e) => setForm({ ...form, remark: e.target.value })} />
          </Field>
          <Field label="域名白名单(逗号)">
            <input className="w-full border rounded px-2 py-1 text-sm" value={form.allowed_domains} onChange={(e) => setForm({ ...form, allowed_domains: e.target.value })} />
          </Field>
          <Field label="最大连接">
            <input type="number" className="w-full border rounded px-2 py-1 text-sm" value={form.max_conns} onChange={(e) => setForm({ ...form, max_conns: Number(e.target.value) })} />
          </Field>
        </div>
        <label className="flex items-center gap-2 mt-3 text-sm">
          <input type="checkbox" checked={form.enabled} onChange={(e) => setForm({ ...form, enabled: e.target.checked })} /> 启用
        </label>
        <div className="mt-3">
          <Button onClick={submit}>保存</Button>
        </div>
      </Card>

      <Card title="已注册凭据">
        <div className="mb-3 rounded-lg border border-line bg-panel-muted px-3 py-2 text-xs text-muted">
          本页管理「身份与权限」（谁可连 iprelay 的 1088/8088、限流、域名白名单）。
          「分发订阅」页基于这里的某个凭据，把节点池导出成 Clash/v2Ray/SS 订阅链接——
          <b className="text-ink">二者不重叠、是串联互补</b>（1 个凭据可被多个分发引用）。
        </div>
        {loading && <div className="text-muted text-sm">加载中…</div>}
        <div className="overflow-auto">
          <table className="w-full text-sm">
            <thead className="text-muted">
              <tr>
                <th className="text-left px-2 py-1">用户名</th>
                <th className="text-left px-2 py-1">密码</th>
                <th className="text-left px-2 py-1">授权编号</th>
                <th className="text-left px-2 py-1">域名白名单</th>
                <th className="text-left px-2 py-1">分发引用</th>
                <th className="text-left px-2 py-1">状态</th>
                <th className="text-right px-2 py-1">操作</th>
              </tr>
            </thead>
            <tbody>
              {items.map((c) => (
                <tr key={c.id} className="border-t border-line">
                  <td className="px-2 py-1">{c.username}</td>
                  <td className="px-2 py-1 font-mono">{c.password}</td>
                  <td className="px-2 py-1">{c.authorization_no || '-'}</td>
                  <td className="px-2 py-1 text-xs text-muted">{(c.allowed_domains || []).join(', ') || '-'}</td>
                  <td className="px-2 py-1">
                    <span className="rounded bg-accent-weak px-2 py-0.5 text-xs font-medium text-accent">
                      {refCount[c.id] || 0} 个分发
                    </span>
                  </td>
                  <td className="px-2 py-1">{c.enabled ? '启用' : '停用'}</td>
                  <td className="px-2 py-1 text-right">
                    <Button
                      variant="danger"
                      onClick={() =>
                        api
                          .deleteCred(c.id)
                          .then(() => {
                            onNotify('ok', '已删除')
                            load()
                          })
                          .catch((e) => onNotify('err', '删除失败：' + (e as Error).message))
                      }
                    >
                      删除
                    </Button>
                  </td>
                </tr>
              ))}
              {items.length === 0 && !loading && (
                <tr>
                  <td colSpan={7} className="px-2 py-6 text-center text-muted">
                    暂无凭据
                  </td>
                </tr>
              )}
            </tbody>
          </table>
        </div>
      </Card>
    </div>
  )
}

// ===========================================================================
// 机场订阅（P0.5 补全模块）
// ===========================================================================

function Subscriptions({ onNotify }: { onNotify: (k: 'ok' | 'err', m: string) => void }) {
  const [items, setItems] = useState<SubscriptionView[]>([])
  const [loading, setLoading] = useState(true)
  const [showForm, setShowForm] = useState(false)
  const [syncingId, setSyncingId] = useState<string | null>(null)
  const [form, setForm] = useState({
    name: '',
    url: '',
    format: 'auto',
    interval_secs: 3600,
    enabled: true,
    tags: '',
  })
  const [selected, setSelected] = useState<SubscriptionView | null>(null)
  const [subNodes, setSubNodes] = useState<any[]>([])

  const load = () => {
    setLoading(true)
    api
      .listSubs()
      .then((r) => setItems(r.items || []))
      .catch((e) => onNotify('err', '加载订阅失败：' + (e as Error).message))
      .finally(() => setLoading(false))
  }
  useEffect(load, [])

  const submit = () => {
    if (!form.url.trim()) return onNotify('err', '请填写订阅链接')
    api
      .createSub({
        name: form.name.trim() || form.url.trim(),
        url: form.url.trim(),
        format: form.format,
        interval_secs: Number(form.interval_secs) || 0,
        enabled: form.enabled,
        tags: form.tags.split(',').map((s) => s.trim()).filter(Boolean),
      })
      .then(() => {
        onNotify('ok', '订阅已创建，正在后台自动同步')
        setShowForm(false)
        setForm({ name: '', url: '', format: 'auto', interval_secs: 3600, enabled: true, tags: '' })
        load()
      })
      .catch((e) => onNotify('err', '创建失败：' + (e as Error).message))
  }

  const doSync = (sub: SubscriptionView) => {
    setSyncingId(sub.id)
    api
      .syncSub(sub.id)
      .then((r) => {
        onNotify('ok', `同步完成：新增 ${r.report?.inserted ?? '-'}，更新 ${r.report?.updated ?? '-'}，失败 ${r.report?.failed ?? '-'}`)
        load()
      })
      .catch((e) => onNotify('err', '同步失败：' + (e as Error).message))
      .finally(() => setSyncingId(null))
  }

  const openNodes = (sub: SubscriptionView) => {
    setSelected(sub)
    setSubNodes([])
    api
      .subNodes(sub.id)
      .then((r) => setSubNodes(r.items || []))
      .catch(() => setSubNodes([]))
  }

  const remove = (sub: SubscriptionView) => {
    if (!confirm(`确认删除订阅「${sub.name}」？该订阅下节点也会一并移除。`)) return
    api
      .deleteSub(sub.id)
      .then(() => {
        onNotify('ok', '已删除')
        load()
      })
      .catch((e) => onNotify('err', '删除失败：' + (e as Error).message))
  }

  return (
    <div className="p-6 space-y-4 max-w-5xl">
      <div className="flex items-center justify-between">
        <h1 className="text-xl font-bold text-ink-strong">机场订阅</h1>
        <Button onClick={() => setShowForm((v) => !v)}>{showForm ? '收起' : '新增订阅'}</Button>
      </div>

      {showForm && (
        <Card title="新增订阅（创建即后台自动同步）">
          <div className="grid grid-cols-1 md:grid-cols-2 gap-3">
            <Field label="订阅名称">
              <input
                className="w-full border rounded px-2 py-1 text-sm"
                placeholder="yuyun-svip"
                value={form.name}
                onChange={(e) => setForm({ ...form, name: e.target.value })}
              />
            </Field>
            <Field label="订阅链接 *">
              <input
                className="w-full border rounded px-2 py-1 text-sm font-mono"
                placeholder="https://...?token=..."
                value={form.url}
                onChange={(e) => setForm({ ...form, url: e.target.value })}
              />
            </Field>
            <Field label="格式">
              <select
                className="w-full border rounded px-2 py-1 text-sm"
                value={form.format}
                onChange={(e) => setForm({ ...form, format: e.target.value })}
              >
                <option value="auto">自动探测</option>
                <option value="clash">Clash</option>
                <option value="v2ray">V2Ray</option>
                <option value="ss">Shadowsocks</option>
                <option value="trojan">Trojan</option>
              </select>
            </Field>
            <Field label="刷新周期(秒, 0=不自动)">
              <input
                type="number"
                className="w-full border rounded px-2 py-1 text-sm"
                value={form.interval_secs}
                onChange={(e) => setForm({ ...form, interval_secs: Number(e.target.value) })}
              />
            </Field>
            <Field label="标签(逗号)">
              <input
                className="w-full border rounded px-2 py-1 text-sm"
                value={form.tags}
                onChange={(e) => setForm({ ...form, tags: e.target.value })}
              />
            </Field>
            <label className="flex items-end gap-2 pb-2 text-sm">
              <input
                type="checkbox"
                checked={form.enabled}
                onChange={(e) => setForm({ ...form, enabled: e.target.checked })}
              />
              启用（参与定时刷新）
            </label>
          </div>
          <div className="mt-3">
            <Button onClick={submit}>创建并同步</Button>
          </div>
        </Card>
      )}

      {loading && <div className="text-muted text-sm">加载中…</div>}

      <Card title={`订阅列表（${items.length}）`}>
        <div className="overflow-auto">
          <table className="w-full text-sm">
            <thead className="text-muted">
              <tr>
                <th className="text-left px-2 py-1">名称</th>
                <th className="text-left px-2 py-1">链接</th>
                <th className="text-left px-2 py-1">状态</th>
                <th className="text-left px-2 py-1">节点数</th>
                <th className="text-left px-2 py-1">刷新周期</th>
                <th className="text-left px-2 py-1">上次同步</th>
                <th className="text-right px-2 py-1">操作</th>
              </tr>
            </thead>
            <tbody>
              {items.map((sub) => {
                const b = subStatusBadge(sub.last_status)
                return (
                  <tr key={sub.id} className="border-t border-line hover:bg-panel-muted">
                    <td className="px-2 py-1 font-medium">{sub.name}</td>
                    <td className="px-2 py-1 font-mono text-xs text-muted max-w-[220px] truncate" title={sub.url}>
                      {sub.url_masked || sub.url}
                    </td>
                    <td className="px-2 py-1">
                      <span className={`px-2 py-0.5 rounded-full text-xs ${b.cls}`}>{b.text}</span>
                      {sub.last_error && (
                        <div className="text-danger text-xs mt-0.5 max-w-[200px] truncate" title={sub.last_error}>
                          {sub.last_error}
                        </div>
                      )}
                    </td>
                    <td className="px-2 py-1">
                      <button className="text-accent hover:underline" onClick={() => openNodes(sub)}>
                        {sub.node_count}
                      </button>
                    </td>
                    <td className="px-2 py-1 text-xs">{sub.enabled ? `${sub.interval_secs}s` : '禁用'}</td>
                    <td className="px-2 py-1 text-xs text-muted">
                      {sub.last_sync_at ? new Date(sub.last_sync_at * 1000).toLocaleString() : '-'}
                    </td>
                    <td className="px-2 py-1 text-right space-x-1 whitespace-nowrap">
                      <Button variant="soft" disabled={syncingId === sub.id} onClick={() => doSync(sub)}>
                        {syncingId === sub.id ? '同步中…' : '同步'}
                      </Button>
                      <Button variant="ghost" onClick={() => openNodes(sub)}>
                        节点
                      </Button>
                      <Button variant="danger" onClick={() => remove(sub)}>
                        删
                      </Button>
                    </td>
                  </tr>
                )
              })}
              {items.length === 0 && !loading && (
                <tr>
                  <td colSpan={7} className="px-2 py-6 text-center text-muted">
                    暂无订阅，点「新增订阅」导入你的机场链接
                  </td>
                </tr>
              )}
            </tbody>
          </table>
        </div>
      </Card>

      {/* 状态识别色图例 */}
      <div className="flex flex-wrap gap-3 text-xs text-muted">
        <span className="px-2 py-0.5 rounded-full bg-ok-weak text-ok">已同步</span>
        <span className="px-2 py-0.5 rounded-full bg-accent-weak text-accent">同步中</span>
        <span className="px-2 py-0.5 rounded-full bg-warn-weak text-warn">部分失败</span>
        <span className="px-2 py-0.5 rounded-full bg-danger-weak text-danger">失败</span>
        <span className="px-2 py-0.5 rounded-full bg-panel-muted text-ink">未同步</span>
      </div>

      {selected && (
        <Modal title={`订阅节点 · ${selected.name}（${subNodes.length}）`} onClose={() => setSelected(null)}>
          <div className="text-xs text-muted mb-2">
            同步状态：
            <span className={`px-2 py-0.5 rounded-full ${subStatusBadge(selected.last_status).cls}`}>
              {subStatusBadge(selected.last_status).text}
            </span>
          </div>
          <div className="overflow-auto max-h-80 border rounded-lg">
            <table className="w-full text-xs">
              <thead className="bg-panel-muted text-muted sticky top-0">
                <tr>
                  <th className="text-left px-2 py-1">出口</th>
                  <th className="text-left px-2 py-1">协议</th>
                  <th className="text-left px-2 py-1">状态</th>
                  <th className="text-left px-2 py-1">延迟</th>
                </tr>
              </thead>
              <tbody>
                {subNodes.map((n, i) => {
                  const b = stateBadge(n.state, n.disabled)
                  return (
                    <tr key={i} className="border-t border-line">
                      <td className="px-2 py-1 font-mono">{n.host}:{n.port}</td>
                      <td className="px-2 py-1">{n.proto}</td>
                      <td className="px-2 py-1">
                        <span className={`px-2 py-0.5 rounded-full ${b.cls}`}>{b.text}</span>
                      </td>
                      <td className={`px-2 py-1 ${latencyColor(n.health?.latency_ms)}`}>
                        {n.health?.latency_ms != null ? n.health.latency_ms + 'ms' : '-'}
                      </td>
                    </tr>
                  )
                })}
                {subNodes.length === 0 && (
                  <tr>
                    <td colSpan={4} className="px-2 py-6 text-center text-muted">
                      该订阅暂无节点（尝试「同步」）
                    </td>
                  </tr>
                )}
              </tbody>
            </table>
          </div>
        </Modal>
      )}
    </div>
  )
}

// ===========================================================================
// 探测
// ===========================================================================

function Probe({ onNotify }: { onNotify: (k: 'ok' | 'err', m: string) => void }) {
  return (
    <div className="p-6 space-y-5 max-w-5xl">
      <h1 className="text-xl font-bold text-ink-strong">探测</h1>
      <BatchCheck onNotify={onNotify} />
      <PoolProbe onNotify={onNotify} />
      <ProbeStrategy onNotify={onNotify} />
    </div>
  )
}

function ResultTable({ items }: { items: ProbeItem[] }) {
  return (
    <div className="overflow-auto max-h-80 border rounded-lg mt-3">
      <table className="w-full text-xs">
        <thead className="bg-panel-muted text-muted sticky top-0">
          <tr>
            <th className="text-left px-2 py-1">出口</th>
            <th className="text-left px-2 py-1">协议</th>
            <th className="text-left px-2 py-1">可用</th>
            <th className="text-left px-2 py-1">延迟</th>
            <th className="text-left px-2 py-1">HTTP</th>
            <th className="text-left px-2 py-1">出口IP</th>
            <th className="text-left px-2 py-1">错误</th>
          </tr>
        </thead>
        <tbody>
          {items.map((it, i) => (
            <tr key={i} className="border-t border-line">
              <td className="px-2 py-1 font-mono">{it.endpoint}</td>
              <td className="px-2 py-1">{it.proto}</td>
              <td className="px-2 py-1">
                <span className={it.ok ? 'text-ok' : 'text-danger'}>{it.ok ? '✓' : '✗'}</span>
              </td>
              <td className="px-2 py-1">{it.latency_ms != null ? it.latency_ms + 'ms' : '-'}</td>
              <td className="px-2 py-1">{it.http_status ?? '-'}</td>
              <td className="px-2 py-1">{it.exit_ip ?? '-'}</td>
              <td className="px-2 py-1 text-danger">{it.error ?? ''}</td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  )
}

function BatchCheck({ onNotify }: { onNotify: (k: 'ok' | 'err', m: string) => void }) {
  const [text, setText] = useState('')
  const [url, setUrl] = useState('https://github.com')
  const [proto, setProto] = useState('http')
  const [concurrency, setConcurrency] = useState(64)
  const [timeoutMs, setTimeoutMs] = useState(10000)
  const [result, setResult] = useState<any>(null)
  const [loading, setLoading] = useState(false)

  const run = () => {
    if (!text.trim()) return onNotify('err', '请粘贴代理清单（验收#1）')
    setLoading(true)
    api
      .probeCheck({ text, url, proto, concurrency, timeout_ms: timeoutMs })
      .then((r) => {
        setResult(r)
        onNotify('ok', `完成：可用 ${r.usable} / 共 ${r.total}，耗时 ${r.elapsed_ms}ms`)
      })
      .catch((e) => onNotify('err', '验活失败：' + (e as Error).message))
      .finally(() => setLoading(false))
  }

  return (
    <Card title="批量验活（验收标准①：粘贴代理 + 测试网址 → 逐条可用）">
      <div className="grid grid-cols-1 md:grid-cols-2 gap-3">
        <textarea
          className="h-32 border rounded-lg p-2 font-mono text-xs md:col-span-2"
          placeholder={'1.2.3.4 8080 user1 pass1\n5.6.7.8:3128:user2:pass2'}
          value={text}
          onChange={(e) => setText(e.target.value)}
        />
        <Field label="测试网址">
          <input className="w-full border rounded px-2 py-1 text-sm" value={url} onChange={(e) => setUrl(e.target.value)} />
        </Field>
        <Field label="默认协议">
          <select className="w-full border rounded px-2 py-1 text-sm" value={proto} onChange={(e) => setProto(e.target.value)}>
            <option value="http">HTTP</option>
            <option value="socks5">SOCKS5</option>
          </select>
        </Field>
        <Field label="并发">
          <input type="number" className="w-full border rounded px-2 py-1 text-sm" value={concurrency} onChange={(e) => setConcurrency(Number(e.target.value))} />
        </Field>
        <Field label="单条超时(ms)">
          <input type="number" className="w-full border rounded px-2 py-1 text-sm" value={timeoutMs} onChange={(e) => setTimeoutMs(Number(e.target.value))} />
        </Field>
      </div>
      <div className="mt-3">
        <Button onClick={run} disabled={loading}>
          {loading ? '探测中…' : '开始验活'}
        </Button>
      </div>
      {result && (
        <div className="text-sm text-ink mt-3">
          可用 <b className="text-ok">{result.usable}</b> / 共 {result.total}（不可用 {result.unusable}）
          {result.imported && (
            <span className="ml-2 text-accent">· 已入库：新增 {result.imported.inserted}，更新 {result.imported.updated}</span>
          )}
        </div>
      )}
      {result && <ResultTable items={result.items} />}
    </Card>
  )
}

function PoolProbe({ onNotify }: { onNotify: (k: 'ok' | 'err', m: string) => void }) {
  const [url, setUrl] = useState('https://github.com')
  const [onlyAssignable, setOnlyAssignable] = useState(true)
  const [apply, setApply] = useState(true)
  const [limit, setLimit] = useState(200)
  const [ids, setIds] = useState('')
  const [result, setResult] = useState<any>(null)
  const [loading, setLoading] = useState(false)

  const run = () => {
    setLoading(true)
    api
      .probeUrl({
        url,
        only_assignable: onlyAssignable,
        apply,
        limit,
        ids: ids.split(',').map((s) => s.trim()).filter(Boolean),
      })
      .then((r) => {
        setResult(r)
        onNotify('ok', `池内探测：可用 ${r.usable} / ${r.total}`)
      })
      .catch((e) => onNotify('err', '探测失败：' + (e as Error).message))
      .finally(() => setLoading(false))
  }

  return (
    <Card title="池内按需 URL 探测（对已有节点探测指定网址）">
      <div className="grid grid-cols-1 md:grid-cols-2 gap-3">
        <Field label="测试网址">
          <input className="w-full border rounded px-2 py-1 text-sm" value={url} onChange={(e) => setUrl(e.target.value)} />
        </Field>
        <Field label="最多探测(个)">
          <input type="number" className="w-full border rounded px-2 py-1 text-sm" value={limit} onChange={(e) => setLimit(Number(e.target.value))} />
        </Field>
        <Field label="指定节点 ID(逗号，留空=全池)">
          <input className="w-full border rounded px-2 py-1 text-sm" value={ids} onChange={(e) => setIds(e.target.value)} />
        </Field>
        <div className="flex flex-col gap-2">
          <label className="flex items-center gap-2 text-sm">
            <input type="checkbox" checked={onlyAssignable} onChange={(e) => setOnlyAssignable(e.target.checked)} /> 仅测可分配节点
          </label>
          <label className="flex items-center gap-2 text-sm">
            <input type="checkbox" checked={apply} onChange={(e) => setApply(e.target.checked)} /> 结果写入健康度
          </label>
        </div>
      </div>
      <div className="mt-3">
        <Button onClick={run} disabled={loading}>
          {loading ? '探测中…' : '开始探测'}
        </Button>
      </div>
      {result && (
        <div className="text-sm text-ink mt-3">
          可用 <b className="text-ok">{result.usable}</b> / 共 {result.total}
        </div>
      )}
      {result && <ResultTable items={result.items} />}
    </Card>
  )
}

function ProbeStrategy({ onNotify }: { onNotify: (k: 'ok' | 'err', m: string) => void }) {
  const [cfg, setCfg] = useState<any>(null)
  const [mode, setMode] = useState('tiered')
  const [strategy, setStrategy] = useState('weighted')
  const [loading, setLoading] = useState(true)
  const [saving, setSaving] = useState(false)

  const load = () => {
    setLoading(true)
    api
      .getConfig()
      .then((r) => {
        setCfg(r.config)
        setMode(r.config.probe.mode)
        setStrategy(r.config.selector?.strategy ?? 'weighted')
      })
      .catch((e) => onNotify('err', '加载失败：' + (e as Error).message))
      .finally(() => setLoading(false))
  }
  useEffect(load, [])

  const saveMode = () => {
    setSaving(true)
    api
      .setProbeMode(mode)
      .then(() => onNotify('ok', `探测模式已切换为 ${mode}`))
      .catch((e) => onNotify('err', (e as Error).message))
      .finally(() => setSaving(false))
  }
  const saveStrategy = () => {
    setSaving(true)
    api
      .setStrategy(strategy)
      .then(() => onNotify('ok', `调度策略已切换为 ${strategy}`))
      .catch((e) => onNotify('err', (e as Error).message))
      .finally(() => setSaving(false))
  }
  const saveProbe = () => {
    if (!cfg) return
    const p = cfg.probe
    setSaving(true)
    api
      .setProbeCfg({
        enabled: p.enabled,
        full_interval_secs: p.full_interval_secs,
        timeout_ms: p.timeout_ms,
        concurrency: p.concurrency,
        passive_enabled: p.passive_enabled,
        full_targets: p.full_targets,
      })
      .then(() => onNotify('ok', '探测参数已保存'))
      .catch((e) => onNotify('err', (e as Error).message))
      .finally(() => setSaving(false))
  }

  if (loading && !cfg) return <Card title="探测策略"><div className="text-muted text-sm">加载中…</div></Card>
  if (!cfg) return null
  const p = cfg.probe

  return (
    <Card title="探测策略（运行时热切换）">
      <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
        <div>
          <div className="text-sm text-muted mb-1">探测模式（按时全量 / 分级+被动）</div>
          <div className="flex gap-2">
            <select className="border rounded px-2 py-1 text-sm flex-1" value={mode} onChange={(e) => setMode(e.target.value)}>
              <option value="full">full（按时全量）</option>
              <option value="tiered">tiered（分级+被动，默认省流量）</option>
            </select>
            <Button onClick={saveMode} disabled={saving}>切换</Button>
          </div>
          <div className="text-sm text-muted mt-4 mb-1">调度策略</div>
          <div className="flex gap-2">
            <select className="border rounded px-2 py-1 text-sm flex-1" value={strategy} onChange={(e) => setStrategy(e.target.value)}>
              <option value="weighted">weighted（加权随机）</option>
              <option value="round_robin">round_robin（轮询）</option>
              <option value="least_loaded">least_loaded（最少负载）</option>
              <option value="sticky_hash">sticky_hash（一致性哈希）</option>
            </select>
            <Button variant="soft" onClick={saveStrategy} disabled={saving}>切换</Button>
          </div>
        </div>

        <div className="space-y-2 text-sm">
          <label className="flex items-center gap-2">
            <input type="checkbox" checked={p.enabled} onChange={(e) => setCfg({ ...cfg, probe: { ...p, enabled: e.target.checked } })} /> 启用定时探测
          </label>
          <label className="flex items-center gap-2">
            <input type="checkbox" checked={p.passive_enabled} onChange={(e) => setCfg({ ...cfg, probe: { ...p, passive_enabled: e.target.checked } })} /> 被动健康（转发失败即扣分）
          </label>
          <Field label={`全量间隔（秒）：${p.full_interval_secs}`}>
            <input type="range" min={30} max={3600} className="w-full" value={p.full_interval_secs} onChange={(e) => setCfg({ ...cfg, probe: { ...p, full_interval_secs: Number(e.target.value) } })} />
          </Field>
          <Field label={`超时（ms）：${p.timeout_ms}`}>
            <input type="range" min={500} max={30000} step={500} className="w-full" value={p.timeout_ms} onChange={(e) => setCfg({ ...cfg, probe: { ...p, timeout_ms: Number(e.target.value) } })} />
          </Field>
          <Field label={`并发：${p.concurrency}`}>
            <input type="range" min={1} max={500} className="w-full" value={p.concurrency} onChange={(e) => setCfg({ ...cfg, probe: { ...p, concurrency: Number(e.target.value) } })} />
          </Field>
          <Button variant="ghost" onClick={saveProbe} disabled={saving}>保存探测参数</Button>
        </div>
      </div>
    </Card>
  )
}

// ===========================================================================
// 分发订阅（导出给 Clash / v2Ray / SS 等外部 App）
// ===========================================================================

function Exports({ onNotify }: { onNotify: (k: 'ok' | 'err', m: string) => void }) {
  const [items, setItems] = useState<any[]>([])
  const [creds, setCreds] = useState<any[]>([])
  const [subs, setSubs] = useState<any[]>([])
  const [loading, setLoading] = useState(true)

  // 新建表单
  const [credId, setCredId] = useState('')
  const [mode, setMode] = useState<'entry' | 'upstream'>('entry')
  const [subId, setSubId] = useState('')
  const [format, setFormat] = useState<'clash' | 'ss' | 'v2ray'>('clash')
  const [remark, setRemark] = useState('')
  // 对外基础地址：当 Clash 与 iprelay 不在同一台机器时，替换 127.0.0.1 使用
  const [extBase, setExtBase] = useState('')

  const load = () => {
    setLoading(true)
    Promise.all([
      api.listExports().then((r) => setItems(r.items || [])).catch(() => setItems([])),
      api.listCreds().then((r) => setCreds(r.items || [])).catch(() => setCreds([])),
      api.listSubs().then((r) => setSubs(r.items || [])).catch(() => setSubs([])),
    ])
      .catch((e) => onNotify('err', '加载失败：' + (e as Error).message))
      .finally(() => setLoading(false))
  }
  useEffect(load, [])

  // 预选凭据 / 订阅
  useEffect(() => {
    if (!credId && creds.length) setCredId(creds[0].id)
    if (mode === 'upstream' && !subId && subs.length) setSubId(subs[0].id)
  }, [creds, subs, credId, subId, mode])

  const submit = () => {
    if (!credId) return onNotify('err', '请先创建南向凭据')
    if (mode === 'upstream' && !subId) return onNotify('err', 'upstream 模式需选择上游订阅')
    api
      .createExport({
        cred_id: credId,
        mode,
        sub_id: mode === 'upstream' ? subId : undefined,
        format,
        remark: remark || undefined,
        tags: [],
      })
      .then(() => {
        onNotify('ok', '分发订阅已创建')
        setRemark('')
        load()
      })
      .catch((e) => onNotify('err', '创建失败：' + (e as Error).message))
  }

  const remove = (token: string) => {
    api
      .deleteExport(token)
      .then(() => {
        onNotify('ok', '已删除')
        load()
      })
      .catch((e) => onNotify('err', '删除失败：' + (e as Error).message))
  }

  // 把后端给的 url 中的 127.0.0.1:port 替换为用户填的对外地址（仅替换 host:port 部分）
  const rewriteUrl = (url: string) => {
    if (!extBase.trim()) return url
    try {
      const u = new URL(url)
      const base = new URL(extBase.trim())
      return url.replace(`${u.protocol}//${u.host}`, `${base.protocol}//${base.host}`)
    } catch {
      return url
    }
  }

  const copy = (url: string) => {
    const finalUrl = rewriteUrl(url)
    navigator.clipboard?.writeText(finalUrl).then(
      () => onNotify('ok', '已复制订阅链接'),
      () => onNotify('err', '复制失败，请手动复制'),
    )
  }

  return (
    <div className="p-6 space-y-4 max-w-5xl">
      <h1 className="text-xl font-bold text-ink-strong">分发订阅</h1>

      {/* 避坑提示：502 根因 */}
      <div className="rounded-lg border border-warn bg-warn-weak p-3 text-sm text-warn">
        <div className="font-semibold">⚠️ 导入到 Clash 出现 502？这是 Clash 端网络配置问题</div>
        <p className="mt-1 leading-relaxed">
          Clash Verge 在「系统代理」模式下，会用自身代理出口去拉订阅链接。如果你填的是
          <code className="mx-1 rounded bg-warn-weak px-1">127.0.0.1:18080</code>，
          请求被发到远端代理后无法访问本机回环地址 → <b>502 Bad Gateway</b>。
          解决办法（二选一）：
        </p>
        <ul className="mt-1 list-disc pl-5 space-y-0.5">
          <li>导入前在 Clash Verge 里<b>临时关闭「系统代理」</b>，导入完成后再打开；</li>
          <li>或者把下面链接里的 <code className="mx-1 rounded bg-warn-weak px-1">127.0.0.1</code> 换成
            iprelay 机器的<b>对外可达地址</b>（局域网 IP 或反代域名），在下方「对外基础地址」里填后复制。</li>
        </ul>
      </div>

      <Card title="新建分发">
        <div className="grid grid-cols-2 md:grid-cols-3 gap-3">
          <Field label="凭据 *">
            <select className="w-full border rounded px-2 py-1 text-sm" value={credId} onChange={(e) => setCredId(e.target.value)}>
              {creds.map((c) => (
                <option key={c.id} value={c.id}>{c.username || c.id}</option>
              ))}
            </select>
          </Field>
          <Field label="模式 *">
            <select className="w-full border rounded px-2 py-1 text-sm" value={mode} onChange={(e) => setMode(e.target.value as any)}>
              <option value="entry">entry（推荐：Clash 只看到 1088/8088 入口，由 iprelay 选节点）</option>
              <option value="upstream">upstream（Clash 直接看到上游机场节点）</option>
            </select>
          </Field>
          {mode === 'upstream' && (
            <Field label="上游订阅 *">
              <select className="w-full border rounded px-2 py-1 text-sm" value={subId} onChange={(e) => setSubId(e.target.value)}>
                {subs.map((s) => (
                  <option key={s.id} value={s.id}>{s.name}（{s.node_count} 节点）</option>
                ))}
              </select>
            </Field>
          )}
          <Field label="格式 *">
            <select className="w-full border rounded px-2 py-1 text-sm" value={format} onChange={(e) => setFormat(e.target.value as any)}>
              <option value="clash">clash（YAML，Clash Verge 用）</option>
              <option value="ss">ss（Shadowsocks）</option>
              <option value="v2ray">v2ray（JSON，v2RayN 用）</option>
            </select>
          </Field>
          <Field label="备注">
            <input className="w-full border rounded px-2 py-1 text-sm" value={remark} onChange={(e) => setRemark(e.target.value)} />
          </Field>
          <Field label="对外基础地址（可选）">
            <input className="w-full border rounded px-2 py-1 text-sm" placeholder="如 http://192.168.1.50:18080" value={extBase} onChange={(e) => setExtBase(e.target.value)} />
          </Field>
        </div>
        <div className="mt-3">
          <Button onClick={submit}>创建分发</Button>
        </div>
      </Card>

      <Card title="已分发订阅">
        {loading ? (
          <div className="text-sm text-muted">加载中…</div>
        ) : items.length === 0 ? (
          <div className="text-sm text-muted">暂无分发，先创建一个。</div>
        ) : (
          <div className="space-y-3">
            {items.map((it) => {
              const finalUrl = rewriteUrl(it.url)
              const credName = creds.find((c) => c.id === it.cred_id)?.username || it.cred_id
              return (
                <div key={it.token} className="rounded-lg border border-line p-3">
                  <div className="flex items-center justify-between">
                    <div className="flex flex-wrap items-center gap-2 text-sm">
                      <span className="rounded bg-accent-weak px-2 py-0.5 text-accent">{it.format}</span>
                      <span className="rounded bg-panel-muted px-2 py-0.5 text-muted">{it.mode}</span>
                      <span className="rounded bg-panel-muted px-2 py-0.5 text-muted">基于凭据 {credName}</span>
                      <span className="text-muted">{it.remark || '-'}</span>
                      {it.enabled ? (
                        <span className="rounded bg-ok-weak px-2 py-0.5 text-ok">启用</span>
                      ) : (
                        <span className="rounded bg-panel-muted px-2 py-0.5 text-ink">禁用</span>
                      )}
                      <span className="text-xs text-muted">命中 {it.hits} 次</span>
                    </div>
                    <Button variant="ghost" onClick={() => remove(it.token)}>删除</Button>
                  </div>
                  <div className="mt-2 flex items-center gap-2">
                    <input
                      className="flex-1 border border-line rounded px-2 py-1 font-mono text-xs text-ink bg-panel-muted"
                      readOnly
                      value={finalUrl}
                    />
                    <Button variant="soft" onClick={() => copy(it.url)}>复制链接</Button>
                  </div>
                  {extBase.trim() && finalUrl !== it.url && (
                    <div className="mt-1 text-xs text-warn">已把 127.0.0.1 替换为对外地址（复制的是替换后的链接）。</div>
                  )}
                </div>
              )
            })}
          </div>
        )}
      </Card>
    </div>
  )
}
