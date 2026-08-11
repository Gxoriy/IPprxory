// iprelay Web UI —— 零依赖静态实现（无构建步骤），由管理面 API 托管。
// 与后端 /api 对齐：概览、节点池、批量导入、南向凭据、探测（验收#1 + 按需 URL + 策略热切换）。
(function () {
  'use strict'

  var TOKEN_KEY = 'iprelay_admin_token'
  function getToken() { return localStorage.getItem(TOKEN_KEY) || '' }
  function setToken(t) { t ? localStorage.setItem(TOKEN_KEY, t) : localStorage.removeItem(TOKEN_KEY) }

  // ---- UI 状态持久化（刷新页面后保留当前视图与筛选条件）----
  var UI_KEY = 'iprelay_ui_state'
  function saveUI() {
    try {
      localStorage.setItem(UI_KEY, JSON.stringify({
        view: App.view,
        ns: { state: App.ns.state, proto: App.ns.proto, q: App.ns.q, limit: App.ns.limit },
      }))
    } catch (e) { /* 忽略：隐私模式等可能抛错 */ }
  }
  function loadUI() {
    try {
      var raw = localStorage.getItem(UI_KEY)
      if (!raw) return
      var s = JSON.parse(raw)
      if (s && s.view) App.view = s.view
      if (s && s.ns) {
        App.ns.state = s.ns.state || ''
        App.ns.proto = s.ns.proto || ''
        App.ns.q = s.ns.q || ''
        if (s.ns.limit) App.ns.limit = s.ns.limit
      }
    } catch (e) { /* 忽略损坏数据 */ }
  }

  // ---- 自动刷新定时器（概览/节点页轮询）----
  App._timer = null
  App.stopAutoRefresh = function () {
    if (App._timer) { clearInterval(App._timer); App._timer = null }
  }
  App.startAutoRefresh = function (fn, ms) {
    App.stopAutoRefresh()
    App._timer = setInterval(fn, ms || 5000)
  }

  function esc(s) {
    if (s == null) return ''
    return String(s).replace(/[&<>"']/g, function (c) {
      return { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]
    })
  }

  function fmtBytes(n) {
    if (!n) return '0 B'
    var u = ['B', 'KB', 'MB', 'GB', 'TB']
    var i = Math.floor(Math.log(n) / Math.log(1024))
    return (n / Math.pow(1024, i)).toFixed(1) + ' ' + u[i]
  }
  function fmtUptime(s) {
    var h = Math.floor(s / 3600), m = Math.floor((s % 3600) / 60), d = Math.floor(h / 24)
    if (d > 0) return d + '天' + (h % 24) + '时'
    if (h > 0) return h + '时' + m + '分'
    return m + '分'
  }
  function stateBadge(state, disabled) {
    if (disabled) return { text: '已禁用', cls: 'b-slate' }
    switch (state) {
      case 'Healthy': return { text: '健康', cls: 'b-ok' }
      case 'Degraded': return { text: '降级', cls: 'b-warn' }
      case 'Dead': return { text: '失效', cls: 'b-bad' }
      case 'Draining': return { text: '下线中', cls: 'b-violet' }
      case 'Pending': return { text: '待探测', cls: 'b-sky' }
      default: return { text: state, cls: 'b-slate' }
    }
  }

  // ---- API 客户端 ----
  function api(path, opts) {
    opts = opts || {}
    var headers = {}
    var tk = getToken()
    if (tk) headers['x-admin-token'] = tk
    if (opts.body) headers['content-type'] = 'application/json'
    return fetch('/api' + path, { method: opts.method || 'GET', headers: headers, body: opts.body })
      .then(function (res) {
        return res.text().then(function (text) {
          var data = text ? JSON.parse(text) : {}
          if (!res.ok || data.ok === false) throw new Error(data.error || 'HTTP ' + res.status)
          return data
        })
      })
  }

  var App = {
    view: 'dashboard',
    nav: [
      { key: 'dashboard', label: '概览', ic: '▦' },
      { key: 'nodes', label: '节点池', ic: '☰' },
      { key: 'import', label: '批量导入', ic: '↧' },
      { key: 'credentials', label: '南向凭据', ic: '🔑' },
      { key: 'probe', label: '探测', ic: '◎' },
      { key: 'subscriptions', label: '机场订阅', ic: '🛰' },
      { key: 'exports', label: '导出订阅', ic: '⇪' },
    ],
    // 节点视图状态
    ns: { limit: 25, offset: 0, state: '', proto: '', q: '', items: [], total: 0, loading: false, err: null },
    detail: null,
    detailProbes: [],
    // 配置（探测策略页）
    cfg: null,
  }

  // ---- 通知 ----
  App.notify = function (kind, msg) {
    var t = document.createElement('div')
    t.className = 'toast ' + (kind === 'ok' ? 'toast-ok' : 'toast-err')
    t.textContent = msg
    document.body.appendChild(t)
    setTimeout(function () { t.remove() }, 3200)
  }

  App.go = function (v) {
    App.stopAutoRefresh()
    App.view = v
    saveUI()
    App.render()
  }

  // ---- 模态框 ----
  App.openModal = function (title, html) {
    var m = document.getElementById('modal')
    m.innerHTML =
      '<div class="modal-card"><div class="m-h"><h3 style="margin:0;font-weight:600">' + esc(title) +
      '</h3><button class="btn btn-ghost" onclick="App.closeModal()">✕</button></div><div class="m-b">' + html + '</div></div>'
    m.classList.remove('modal-hidden')
  }
  App.closeModal = function () {
    var m = document.getElementById('modal')
    m.classList.add('modal-hidden')
    m.innerHTML = ''
    App.detail = null
  }

  // =========================================================================
  // 渲染主框架
  // =========================================================================
  App.render = function () {
    var token = getToken()
    var navHtml = App.nav.map(function (n) {
      return '<button class="nav-item ' + (App.view === n.key ? 'active' : '') + '" onclick="App.go(\'' + n.key + '\')"><span class="ic">' + n.ic + '</span>' + n.label + '</button>'
    }).join('')

    var app = document.getElementById('app')
    app.innerHTML =
      '<aside class="sidebar">' +
        '<div class="brand"><b>iprelay</b><span>IP 代理中转站</span></div>' +
        '<nav>' + navHtml + '</nav>' +
        '<div class="token-box">' +
          '<button onclick="App.editToken()">Token: ' + (token ? esc(token.slice(0, 6)) + '…' : '未设置（无需鉴权）') + '</button>' +
        '</div>' +
      '</aside>' +
      '<main class="main" id="main"></main>'

    var main = document.getElementById('main')
    if (App.view === 'dashboard') main.innerHTML = App.renderDashboard()
    else if (App.view === 'nodes') { main.innerHTML = App.renderNodes(); App.nodesLoad() }
    else if (App.view === 'import') main.innerHTML = App.renderImport()
    else if (App.view === 'credentials') { main.innerHTML = App.renderCredentials(); App.credLoad() }
    else if (App.view === 'probe') { main.innerHTML = App.renderProbe(); App.probeStrategyLoad() }
    else if (App.view === 'subscriptions') { main.innerHTML = App.renderSubscriptions(); App.subLoad() }
    else if (App.view === 'exports') { main.innerHTML = App.renderExports(); App.expLoad() }
  }

  App.editToken = function () {
    var cur = getToken()
    App.openModal('管理 Token',
      '<input class="inp" id="tk" value="' + esc(cur) + '" placeholder="粘贴 x-admin-token"/>' +
      '<div style="margin-top:12px"><button class="btn btn-soft" onclick="App.saveToken()">保存</button> ' +
      '<button class="btn btn-ghost" onclick="App.closeModal()">取消</button></div>')
  }
  App.saveToken = function () {
    var v = document.getElementById('tk').value.trim()
    setToken(v)
    App.closeModal()
    App.notify('ok', '管理 Token 已保存（本机浏览器）')
    App.render()
  }

  // =========================================================================
  // Dashboard
  // =========================================================================
  App.renderDashboard = function () {
    return '<div><div class="row-between"><h1>概览</h1><button class="btn btn-ghost" onclick="App.dashReload()">刷新</button></div>' +
      '<div id="dash-body"><div class="muted">加载中…</div></div></div>'
  }
  App.dashReload = function () { App.nodesLoadDashboard() }

  App.nodesLoadDashboard = function () {
    api('/overview').then(function (ov) {
      var s = ov.stats
      var stats = [
        ['节点总数', s.total, 'text'],
        ['可分配', s.assignable, 'em'],
        ['健康/降级/失效', s.healthy + ' / ' + s.degraded + ' / ' + s.dead, 'text'],
        ['下线中', s.draining, 'violet'],
        ['上行流量', fmtBytes(s.bytes_up), 'text'],
        ['下行流量', fmtBytes(s.bytes_down), 'text'],
        ['当前连接', s.conns, 'text'],
        ['强制关闭数', s.forced_closed, 'text'],
      ]
      var statsHtml = '<div class="stat-grid">' + stats.map(function (x) {
        var color = x[2] === 'em' ? 'color:#059669' : x[2] === 'violet' ? 'color:#6d28d9' : ''
        return '<div class="stat"><div class="l">' + x[0] + '</div><div class="v" style="' + color + '">' + x[1] + '</div></div>'
      }).join('') + '</div>'

      var info = '<div class="card"><div class="card-h"><h3>运行信息</h3></div><div class="card-b"><table style="width:100%">' +
        row('探测模式', ov.probe_mode) + row('探测开关', ov.probe_enabled ? '开启' : '关闭') +
        row('调度策略', ov.strategy) + row('默认 TTL', Math.round(ov.ttl_secs / 3600) + ' 小时') +
        row('快照代数', ov.snapshot_generation) + row('运行时长', fmtUptime(ov.uptime_secs)) +
        '</table></div></div>'

      var listen = '<div class="card"><div class="card-h"><h3>监听地址</h3></div><div class="card-b"><table style="width:100%">' +
        row('南向 HTTP', ov.listen.http) + row('南向 SOCKS5', ov.listen.socks5) + row('管理 / Web', ov.listen.admin) +
        '</table></div></div>'

      var quick = '<div class="card"><div class="card-h"><h3>快捷操作</h3></div><div class="card-b" style="display:flex;flex-direction:column;gap:8px">' +
        '<button class="btn btn-primary" style="width:100%" onclick="App.go(\'probe\')">去探测 / 批量验活</button>' +
        '<button class="btn btn-soft" style="width:100%" onclick="App.go(\'import\')">批量导入代理</button>' +
        '<button class="btn btn-ghost" style="width:100%" onclick="App.kick()">立即全池探测一次</button>' +
        '</div></div>'

      document.getElementById('dash-body').innerHTML = statsHtml +
        '<div style="display:grid;grid-template-columns:repeat(3,1fr);gap:16px;margin-top:16px">' + info + listen + quick + '</div>'
    }).catch(function (e) {
      document.getElementById('dash-body').innerHTML = '<div class="err">加载失败：' + esc(e.message) + '</div>'
    })
  }
  App.kick = function () {
    api('/probe/kick', { method: 'POST', body: JSON.stringify({ ids: [] }) })
      .then(function () { App.notify('ok', '已触发全池探测') })
      .catch(function (e) { App.notify('err', '触发失败：' + e.message) })
  }
  function row(k, v) {
    return '<tr><td style="color:#94a3b8;padding:4px 0">' + esc(k) + '</td><td style="text-align:right;font-weight:500;padding:4px 0">' + esc(v) + '</td></tr>'
  }

  // =========================================================================
  // 节点池
  // =========================================================================
  App.renderNodes = function () {
    var ns = App.ns
    return '<div>' +
      '<div class="row-between"><h1>节点池（' + ns.total + '）</h1>' +
      '<div style="display:flex;gap:8px;align-items:center">' +
        '<input class="inp" style="width:180px" id="n-q" value="' + esc(ns.q) + '" placeholder="搜索 host/用户" oninput="App.nsInput()"/>' +
        '<select class="inp" style="width:110px" id="n-state" onchange="App.nsFilter()">' + stateOpts(ns.state) + '</select>' +
        '<select class="inp" style="width:110px" id="n-proto" onchange="App.nsFilter()">' + protoOpts(ns.proto) + '</select>' +
      '</div></div>' +
      '<div id="nodes-body"></div>' +
      '</div>'
  }
  function stateOpts(sel) {
    var o = ['', 'Healthy', 'Degraded', 'Dead', 'Draining', 'Pending']
    var t = { '': '全部状态', Healthy: '健康', Degraded: '降级', Dead: '失效', Draining: '下线中', Pending: '待探测' }
    return o.map(function (v) { return '<option value="' + v + '"' + (v === sel ? ' selected' : '') + '>' + t[v] + '</option>' }).join('')
  }
  function protoOpts(sel) {
    var o = ['', 'Http', 'Socks5', 'Direct']
    return o.map(function (v) { return '<option value="' + v + '"' + (v === sel ? ' selected' : '') + '>' + (v || '全部协议') + '</option>' }).join('')
  }
  App.nsInput = function () { /* 输入即存，回车/筛选时应用 */ }
  App.nsFilter = function () {
    App.ns.state = document.getElementById('n-state').value
    App.ns.proto = document.getElementById('n-proto').value
    App.ns.offset = 0
    App.nodesLoad()
  }
  App.nodesLoad = function () {
    var ns = App.ns
    // 搜索框回车提交
    var qEl = document.getElementById('n-q')
    if (qEl) ns.q = qEl.value
    var sp = new URLSearchParams()
    sp.set('limit', ns.limit); sp.set('offset', ns.offset)
    if (ns.state) sp.set('state', ns.state)
    if (ns.proto) sp.set('proto', ns.proto)
    if (ns.q) sp.set('q', ns.q)
    document.getElementById('nodes-body').innerHTML = '<div class="muted">加载中…</div>'
    api('/nodes?' + sp.toString()).then(function (r) {
      ns.items = r.items; ns.total = r.total
      App.paintNodes()
    }).catch(function (e) {
      document.getElementById('nodes-body').innerHTML = '<div class="err">加载失败：' + esc(e.message) + '</div>'
    })
  }
  App.paintNodes = function () {
    var ns = App.ns
    var rows = ns.items.map(function (n) {
      var b = stateBadge(n.state, n.disabled)
      return '<tr onclick="App.nodeDetail(\'' + esc(n.id) + '\')" style="cursor:pointer">' +
        '<td class="mono">' + esc(n.host) + ':' + n.port + (n.username ? '<div class="muted">@' + esc(n.username) + '</div>' : '') + '</td>' +
        '<td>' + esc(n.proto) + '</td>' +
        '<td><span class="badge ' + b.cls + '">' + b.text + '</span></td>' +
        '<td>' + (n.health && n.health.score != null ? Number(n.health.score).toFixed(1) : '-') + '</td>' +
        '<td>' + (n.health && n.health.latency_ms != null ? n.health.latency_ms + 'ms' : '-') + '</td>' +
        '<td class="muted" style="font-size:12px">' + (n.expire_at ? new Date(n.expire_at * 1000).toLocaleString() : '-') + '</td>' +
        '<td style="text-align:right;white-space:nowrap" onclick="event.stopPropagation()">' +
          '<button class="btn btn-ghost" onclick="App.nodeToggle(\'' + esc(n.id) + '\',' + !!n.disabled + ')">' + (n.disabled ? '启用' : '禁用') + '</button> ' +
          '<button class="btn btn-soft" onclick="App.nodeRenew(\'' + esc(n.id) + '\')">续期</button> ' +
          '<button class="btn btn-danger" onclick="App.nodeDelete(\'' + esc(n.id) + '\')">删</button>' +
        '</td></tr>'
    }).join('')
    if (ns.items.length === 0) rows = '<tr><td colspan="7" style="text-align:center;padding:32px" class="muted">暂无节点，去「批量导入」添加</td></tr>'
    var html = '<div class="card"><table>' +
      '<thead><tr><th>出口</th><th>协议</th><th>状态</th><th>评分</th><th>延迟</th><th>过期</th><th style="text-align:right">操作</th></tr></thead>' +
      '<tbody>' + rows + '</tbody></table></div>'
    html += '<div style="display:flex;align-items:center;justify-content:space-between" class="muted">' +
      '<span>第 ' + (ns.offset + 1) + '–' + Math.min(ns.offset + ns.limit, ns.total) + ' / 共 ' + ns.total + '</span>' +
      '<div style="display:flex;gap:8px">' +
        '<button class="btn btn-ghost" ' + (ns.offset === 0 ? 'disabled' : '') + ' onclick="App.nsPrev()">上一页</button>' +
        '<button class="btn btn-ghost" ' + (ns.offset + ns.limit >= ns.total ? 'disabled' : '') + ' onclick="App.nsNext()">下一页</button>' +
      '</div></div>'
    document.getElementById('nodes-body').innerHTML = html
  }
  App.nsPrev = function () { App.ns.offset = Math.max(0, App.ns.offset - App.ns.limit); App.nodesLoad() }
  App.nsNext = function () { App.ns.offset += App.ns.limit; App.nodesLoad() }
  App.nodeToggle = function (id, disabled) {
    api('/nodes/' + encodeURIComponent(id) + '/disable', { method: 'POST', body: JSON.stringify({ disabled: !disabled }) })
      .then(function () { App.notify('ok', (disabled ? '启用' : '禁用') + '成功'); App.nodesLoad() })
      .catch(function (e) { App.notify('err', e.message) })
  }
  App.nodeRenew = function (id) {
    api('/nodes/' + encodeURIComponent(id) + '/renew', { method: 'POST', body: '{}' })
      .then(function () { App.notify('ok', '续期成功'); App.nodesLoad() })
      .catch(function (e) { App.notify('err', e.message) })
  }
  App.nodeDelete = function (id) {
    if (!confirm('确认删除该节点？')) return
    api('/nodes/' + encodeURIComponent(id), { method: 'DELETE' })
      .then(function () { App.notify('ok', '已删除'); App.nodesLoad() })
      .catch(function (e) { App.notify('err', e.message) })
  }
  App.nodeDetail = function (id) {
    api('/nodes/' + encodeURIComponent(id)).then(function (r) {
      App.detail = r.node
      return api('/nodes/' + encodeURIComponent(id) + '/probes').then(function (p) { App.detailProbes = p.items || [] })
    }).then(function () { App.paintDetail() }).catch(function (e) { App.notify('err', e.message) })
  }
  App.paintDetail = function () {
    var n = App.detail
    if (!n) return
    var b = stateBadge(n.state, n.disabled)
    var rows = [
      ['ID', '<span class="mono" style="font-size:12px">' + esc(n.id) + '</span>'],
      ['协议', esc(n.proto)],
      ['状态', b.text],
      ['权重', n.weight],
      ['标签', (n.tags || []).join(', ') || '-'],
      ['国家/厂商', (n.country || '-') + ' / ' + (n.vendor || '-')],
      ['代理 URL', '<span class="mono" style="font-size:12px;word-break:break-all">' + esc(n.proxy_url) + '</span>'],
      ['健康分', n.health ? n.health.score : '-'],
      ['连续失败', n.health ? n.health.consecutive_fail : 0],
      ['过期时间', n.expire_at ? new Date(n.expire_at * 1000).toLocaleString() : '-'],
    ].map(function (x) { return '<tr><td style="color:#94a3b8;padding:4px 0">' + x[0] + '</td><td style="text-align:right;padding:4px 0">' + x[1] + '</td></tr>' }).join('')
    var probes = App.detailProbes.map(function (p) {
      return '<div style="font-size:12px;display:flex;gap:8px"><span class="' + (p.outcome && p.outcome.ok ? 'ok' : 'err') + '">' + (p.outcome && p.outcome.ok ? '✓' : '✗') + '</span>' +
        '<span class="muted">' + esc(p.target) + ' · ' + (p.outcome && p.outcome.latency_ms != null ? p.outcome.latency_ms + 'ms' : '-') + (p.outcome && p.outcome.exit_ip ? ' · 出口 ' + esc(p.outcome.exit_ip) : '') + '</span></div>'
    }).join('') || '<div class="muted">暂无记录</div>'
    App.openModal('节点详情 · ' + esc(n.host) + ':' + n.port,
      '<table style="width:100%">' + rows + '</table>' +
      '<div style="font-weight:600;margin:16px 0 8px">最近探测记录</div>' +
      '<div style="max-height:192px;overflow:auto">' + probes + '</div>')
  }

  // =========================================================================
  // 批量导入
  // =========================================================================
  App.renderImport = function () {
    return '<div style="max-width:880px"><h1>批量导入</h1>' +
      '<div class="card"><div class="card-b">' +
        '<label style="font-size:13px;color:#64748b">代理清单（每行一条，支持 <code>ip:port:user:pass</code> / <code>ip port user pass</code> / <code>http://user:pass@ip:port</code>）</label>' +
        '<textarea class="inp" id="imp-text" style="height:160px;margin-top:6px" placeholder="1.2.3.4 8080 user1 pass1\n5.6.7.8:3128:user2:pass2"></textarea>' +
        '<div class="grid5" style="margin-top:12px">' +
          field('默认协议', '<select class="inp" id="imp-proto"><option value="http">HTTP</option><option value="socks5">SOCKS5</option></select>') +
          field('国家', '<input class="inp" id="imp-country"/>') +
          field('厂商', '<input class="inp" id="imp-vendor"/>') +
          field('标签(逗号)', '<input class="inp" id="imp-tags"/>') +
          field('TTL(小时)', '<input class="inp" id="imp-ttl" placeholder="24"/>') +
        '</div>' +
        '<div style="margin-top:12px;display:flex;gap:8px">' +
          '<button class="btn btn-primary" onclick="App.impPreview()">预览解析</button>' +
          '<button class="btn btn-soft" onclick="App.impDo()">解析并入库（仅可用）</button>' +
        '</div>' +
      '</div></div>' +
      '<div id="imp-result"></div></div>'
  }
  function field(label, control) {
    return '<label class="field"><span>' + label + '</span>' + control + '</label>'
  }
  function impBody(importFlag) {
    return JSON.stringify({
      text: document.getElementById('imp-text').value,
      proto: document.getElementById('imp-proto').value,
      country: document.getElementById('imp-country').value || undefined,
      vendor: document.getElementById('imp-vendor').value || undefined,
      tags: document.getElementById('imp-tags').value.split(',').map(function (s) { return s.trim() }).filter(Boolean),
      ttl_secs: document.getElementById('imp-ttl').value ? Number(document.getElementById('imp-ttl').value) * 3600 : undefined,
      import: importFlag,
      import_only_ok: true,
    })
  }
  App.impPreview = function () {
    if (!document.getElementById('imp-text').value.trim()) return App.notify('err', '请先粘贴代理清单')
    api('/nodes/preview', { method: 'POST', body: impBody(false) }).then(function (r) {
      var rep = r.report
      var fails = (rep.results || []).filter(function (x) { return !x.ok }).slice(0, 5).map(function (x) { return '第 ' + x.line_no + ' 行：' + esc(x.raw) + ' — ' + esc(x.error) }).join('<br/>')
      var prev = r.preview.map(function (n) {
        return '<tr><td class="mono">' + esc(n.host) + ':' + n.port + '</td><td>' + esc(n.proto) + '</td><td>' + esc(n.username || '-') + '</td><td class="mono muted" style="word-break:break-all">' + esc(n.proxy_url) + '</td></tr>'
      }).join('')
      document.getElementById('imp-result').innerHTML = '<div class="card"><div class="card-h"><h3>解析报告：共 ' + rep.total_lines + ' 行，成功 ' + rep.parsed + '，失败 ' + rep.failed + '</h3></div>' +
        '<div class="card-b">' + (fails ? '<div class="err" style="margin-bottom:8px">' + fails + '</div>' : '') +
        '<div style="max-height:288px;overflow:auto"><table><thead><tr><th>出口</th><th>协议</th><th>用户</th><th>代理 URL</th></tr></thead><tbody>' + prev + '</tbody></table></div></div></div>'
    }).catch(function (e) { App.notify('err', '预览失败：' + e.message) })
  }
  App.impDo = function () {
    api('/nodes/batch', { method: 'POST', body: impBody(true) }).then(function (r) {
      App.notify('ok', '导入完成：新增 ' + r.inserted + '，更新 ' + r.updated + '，失败 ' + r.failed)
      document.getElementById('imp-result').innerHTML = ''
    }).catch(function (e) { App.notify('err', '导入失败：' + e.message) })
  }

  // =========================================================================
  // 凭据
  // =========================================================================
  App.renderCredentials = function () {
    return '<div style="max-width:880px"><h1>南向凭据</h1>' +
      '<div class="card"><div class="card-h"><h3>新增 / 更新凭据</h3></div><div class="card-b">' +
        '<div class="grid3">' +
          field('用户名 *', '<input class="inp" id="cred-username"/>') +
          field('密码 *', '<input class="inp" id="cred-password"/>') +
          field('授权编号', '<input class="inp" id="cred-auth"/>') +
          field('备注', '<input class="inp" id="cred-remark"/>') +
          field('域名白名单(逗号)', '<input class="inp" id="cred-domains"/>') +
          field('最大连接', '<input class="inp" type="number" id="cred-max" value="0"/>') +
        '</div>' +
        '<label style="display:flex;gap:8px;align-items:center;margin-top:12px;font-size:13px"><input type="checkbox" id="cred-enabled" checked/> 启用</label>' +
        '<div style="margin-top:12px"><button class="btn btn-primary" onclick="App.credSubmit()">保存</button></div>' +
      '</div></div>' +
      '<div class="card"><div class="card-h"><h3>已注册凭据</h3></div><div class="card-b"><div id="cred-body"></div></div></div>' +
      '</div>'
  }
  App.credLoad = function () {
    api('/credentials').then(function (r) {
      var items = r.items || []
      var rows = items.map(function (c) {
        return '<tr><td>' + esc(c.username) + '</td><td class="mono">' + esc(c.password) + '</td><td>' + esc(c.authorization_no || '-') + '</td>' +
          '<td style="font-size:12px;color:#64748b">' + esc((c.allowed_domains || []).join(', ')) + '</td><td>' + (c.enabled ? '启用' : '停用') + '</td>' +
          '<td style="text-align:right"><button class="btn btn-danger" onclick="App.credDelete(\'' + esc(c.id) + '\')">删除</button></td></tr>'
      }).join('')
      if (items.length === 0) rows = '<tr><td colspan="6" style="text-align:center;padding:24px" class="muted">暂无凭据</td></tr>'
      document.getElementById('cred-body').innerHTML = '<table><thead><tr><th>用户名</th><th>密码</th><th>授权编号</th><th>域名白名单</th><th>状态</th><th style="text-align:right">操作</th></tr></thead><tbody>' + rows + '</tbody></table>'
    }).catch(function (e) { App.notify('err', '加载失败：' + e.message) })
  }
  App.credSubmit = function () {
    api('/credentials', { method: 'POST', body: JSON.stringify({
      username: document.getElementById('cred-username').value,
      password: document.getElementById('cred-password').value,
      authorization_no: document.getElementById('cred-auth').value,
      remark: document.getElementById('cred-remark').value,
      allowed_domains: document.getElementById('cred-domains').value.split(',').map(function (s) { return s.trim() }).filter(Boolean),
      max_conns: Number(document.getElementById('cred-max').value),
      enabled: document.getElementById('cred-enabled').checked,
    }) }).then(function () {
      App.notify('ok', '凭据已保存')
      document.getElementById('cred-username').value = ''
      document.getElementById('cred-password').value = ''
      App.credLoad()
    }).catch(function (e) { App.notify('err', '保存失败：' + e.message) })
  }
  App.credDelete = function (id) {
    if (!confirm('确认删除该凭据？')) return
    api('/credentials/' + encodeURIComponent(id), { method: 'DELETE' })
      .then(function () { App.notify('ok', '已删除'); App.credLoad() })
      .catch(function (e) { App.notify('err', e.message) })
  }

  // =========================================================================
  // 探测
  // =========================================================================
  App.renderProbe = function () {
    return '<div style="max-width:1040px"><h1>探测</h1>' +
      '<div class="card"><div class="card-h"><h3>批量验活（验收①：粘贴代理 + 测试网址 → 逐条可用）</h3></div><div class="card-b">' +
        '<textarea class="inp" id="bc-text" style="height:128px" placeholder="1.2.3.4 8080 user1 pass1\n5.6.7.8:3128:user2:pass2"></textarea>' +
        '<div class="grid2" style="margin-top:12px">' +
          field('测试网址', '<input class="inp" id="bc-url" value="https://github.com"/>') +
          field('默认协议', '<select class="inp" id="bc-proto"><option value="http">HTTP</option><option value="socks5">SOCKS5</option></select>') +
          field('并发', '<input class="inp" type="number" id="bc-conc" value="64"/>') +
          field('单条超时(ms)', '<input class="inp" type="number" id="bc-timeout" value="10000"/>') +
        '</div>' +
        '<div style="margin-top:12px"><button class="btn btn-primary" onclick="App.bcRun()">开始验活</button></div>' +
        '<div id="bc-result"></div>' +
      '</div></div>' +
      '<div class="card"><div class="card-h"><h3>池内按需 URL 探测（对已有节点探测指定网址）</h3></div><div class="card-b">' +
        '<div class="grid2">' +
          field('测试网址', '<input class="inp" id="pp-url" value="https://github.com"/>') +
          field('最多探测(个)', '<input class="inp" type="number" id="pp-limit" value="200"/>') +
          field('指定节点 ID(逗号，留空=全池)', '<input class="inp" id="pp-ids"/>') +
          '<div style="display:flex;flex-direction:column;gap:8px;justify-content:center">' +
            '<label style="font-size:13px;display:flex;gap:8px;align-items:center"><input type="checkbox" id="pp-assign" checked/> 仅测可分配节点</label>' +
            '<label style="font-size:13px;display:flex;gap:8px;align-items:center"><input type="checkbox" id="pp-apply" checked/> 结果写入健康度</label>' +
          '</div>' +
        '</div>' +
        '<div style="margin-top:12px"><button class="btn btn-primary" onclick="App.ppRun()">开始探测</button></div>' +
        '<div id="pp-result"></div>' +
      '</div></div>' +
      '<div class="card"><div class="card-h"><h3>探测策略（运行时热切换）</h3></div><div class="card-b" id="ps-body"><div class="muted">加载中…</div></div></div>' +
      '</div>'
  }
  function resultTable(items) {
    var rows = items.map(function (it) {
      return '<tr><td class="mono">' + esc(it.endpoint) + '</td><td>' + esc(it.proto) + '</td>' +
        '<td class="' + (it.ok ? 'ok' : 'err') + '">' + (it.ok ? '✓' : '✗') + '</td>' +
        '<td>' + (it.latency_ms != null ? it.latency_ms + 'ms' : '-') + '</td><td>' + (it.http_status != null ? it.http_status : '-') + '</td>' +
        '<td>' + (it.exit_ip || '-') + '</td><td class="err">' + esc(it.error || '') + '</td></tr>'
    }).join('')
    return '<div style="max-height:320px;overflow:auto;border:1px solid #e2e8f0;border-radius:8px;margin-top:8px"><table>' +
      '<thead><tr><th>出口</th><th>协议</th><th>可用</th><th>延迟</th><th>HTTP</th><th>出口IP</th><th>错误</th></tr></thead><tbody>' + rows + '</tbody></table></div>'
  }
  App.bcRun = function () {
    if (!document.getElementById('bc-text').value.trim()) return App.notify('err', '请粘贴代理清单（验收①）')
    api('/probe/check', { method: 'POST', body: JSON.stringify({
      text: document.getElementById('bc-text').value,
      url: document.getElementById('bc-url').value,
      proto: document.getElementById('bc-proto').value,
      concurrency: Number(document.getElementById('bc-conc').value),
      timeout_ms: Number(document.getElementById('bc-timeout').value),
    }) }).then(function (r) {
      App.notify('ok', '完成：可用 ' + r.usable + ' / 共 ' + r.total + '，耗时 ' + r.elapsed_ms + 'ms')
      document.getElementById('bc-result').innerHTML =
        '<div style="font-size:13px;color:#475569;margin-top:8px">可用 <b class="ok">' + r.usable + '</b> / 共 ' + r.total + '（不可用 ' + r.unusable + '）' +
        (r.imported ? '<span style="margin-left:8px;color:#1f63d6">· 已入库：新增 ' + r.imported.inserted + '，更新 ' + r.imported.updated + '</span>' : '') + '</div>' +
        resultTable(r.items)
    }).catch(function (e) { App.notify('err', '验活失败：' + e.message) })
  }
  App.ppRun = function () {
    api('/probe/url', { method: 'POST', body: JSON.stringify({
      url: document.getElementById('pp-url').value,
      only_assignable: document.getElementById('pp-assign').checked,
      apply: document.getElementById('pp-apply').checked,
      limit: Number(document.getElementById('pp-limit').value),
      ids: document.getElementById('pp-ids').value.split(',').map(function (s) { return s.trim() }).filter(Boolean),
    }) }).then(function (r) {
      App.notify('ok', '池内探测：可用 ' + r.usable + ' / ' + r.total)
      document.getElementById('pp-result').innerHTML =
        '<div style="font-size:13px;color:#475569;margin-top:8px">可用 <b class="ok">' + r.usable + '</b> / 共 ' + r.total + '</div>' + resultTable(r.items)
    }).catch(function (e) { App.notify('err', '探测失败：' + e.message) })
  }

  // 探测策略
  App.probeStrategyLoad = function () {
    api('/config').then(function (r) {
      App.cfg = r.config
      var p = r.config.probe
      var strat = (r.config.selector && r.config.selector.strategy) || 'weighted'
      var modeOpts = [['full', 'full（按时全量）'], ['tiered', 'tiered（分级+被动，默认省流量）']]
        .map(function (x) { return '<option value="' + x[0] + '"' + (x[0] === p.mode ? ' selected' : '') + '>' + x[1] + '</option>' }).join('')
      var strOpts = [['weighted', 'weighted（加权随机）'], ['round_robin', 'round_robin（轮询）'], ['least_loaded', 'least_loaded（最少负载）'], ['sticky_hash', 'sticky_hash（一致性哈希）']]
        .map(function (x) { return '<option value="' + x[0] + '"' + (x[0] === strat ? ' selected' : '') + '>' + x[1] + '</option>' }).join('')
      document.getElementById('ps-body').innerHTML =
        '<div class="grid2">' +
          '<div><div style="font-size:13px;color:#64748b;margin-bottom:4px">探测模式（按时全量 / 分级+被动）</div>' +
            '<div style="display:flex;gap:8px"><select class="inp" style="flex:1" id="ps-mode">' + modeOpts + '</select><button class="btn btn-primary" onclick="App.psMode()">切换</button></div>' +
            '<div style="font-size:13px;color:#64748b;margin:16px 0 4px">调度策略</div>' +
            '<div style="display:flex;gap:8px"><select class="inp" style="flex:1" id="ps-strategy">' + strOpts + '</select><button class="btn btn-soft" onclick="App.psStrategy()">切换</button></div>' +
          '</div>' +
          '<div style="display:flex;flex-direction:column;gap:8px;font-size:13px">' +
            '<label style="display:flex;gap:8px;align-items:center"><input type="checkbox" id="ps-enabled"' + (p.enabled ? ' checked' : '') + ' onchange="App.psToggle(\'enabled\',this.checked)"/> 启用定时探测</label>' +
            '<label style="display:flex;gap:8px;align-items:center"><input type="checkbox" id="ps-passive"' + (p.passive_enabled ? ' checked' : '') + ' onchange="App.psToggle(\'passive_enabled\',this.checked)"/> 被动健康（转发失败即扣分）</label>' +
            slider('全量间隔（秒）', 'ps-full', p.full_interval_secs, 30, 3600, 1) +
            slider('超时（ms）', 'ps-timeout', p.timeout_ms, 500, 30000, 500) +
            slider('并发', 'ps-conc', p.concurrency, 1, 500, 1) +
            '<button class="btn btn-ghost" onclick="App.psSave()">保存探测参数</button>' +
          '</div>' +
        '</div>'
    }).catch(function (e) { document.getElementById('ps-body').innerHTML = '<div class="err">加载失败：' + esc(e.message) + '</div>' })
  }
  function slider(label, id, val, min, max, step) {
    return '<div><div style="display:flex;justify-content:space-between"><span>' + label + '</span><span id="' + id + '-lbl">' + val + '</span></div>' +
      '<input type="range" min="' + min + '" max="' + max + '" step="' + step + '" value="' + val + '" style="width:100%" oninput="document.getElementById(\'' + id + '-lbl\').textContent=this.value" onchange="App.psVal(\'' + id + '\',this.value)"/></div>'
  }
  App.psToggle = function (k, v) { App.cfg.probe[k] = v }
  App.psVal = function (k, v) { App.cfg.probe[k] = Number(v) }
  App.psMode = function () {
    api('/config/probe-mode', { method: 'POST', body: JSON.stringify({ mode: document.getElementById('ps-mode').value }) })
      .then(function () { App.notify('ok', '探测模式已切换为 ' + document.getElementById('ps-mode').value) })
      .catch(function (e) { App.notify('err', e.message) })
  }
  App.psStrategy = function () {
    api('/config/strategy', { method: 'POST', body: JSON.stringify({ strategy: document.getElementById('ps-strategy').value }) })
      .then(function () { App.notify('ok', '调度策略已切换为 ' + document.getElementById('ps-strategy').value) })
      .catch(function (e) { App.notify('err', e.message) })
  }
  App.psSave = function () {
    var p = App.cfg.probe
    api('/config/probe', { method: 'POST', body: JSON.stringify({
      enabled: p.enabled, full_interval_secs: p.full_interval_secs, timeout_ms: p.timeout_ms,
      concurrency: p.concurrency, passive_enabled: p.passive_enabled, full_targets: p.full_targets,
    }) }).then(function () { App.notify('ok', '探测参数已保存') }).catch(function (e) { App.notify('err', e.message) })
  }

  // =========================================================================
  // 机场订阅（P0.5）
  // =========================================================================
  App.sub = { items: [] }
  App.renderSubscriptions = function () {
    return '<div>' +
      '<div class="row-between"><h1>机场订阅</h1>' +
        '<div style="display:flex;gap:8px">' +
          '<button class="btn btn-soft" onclick="App.subSyncAll()">同步全部</button>' +
          '<button class="btn btn-primary" onclick="App.subAdd()">+ 新增订阅</button>' +
        '</div></div>' +
      '<div class="muted" style="margin:4px 0 12px">从机场订阅链接拉取节点并自动入库；可设定刷新周期，后台定时增量同步（自动清理下线节点、保留健康度）。</div>' +
      '<div id="sub-body"></div>' +
      '</div>'
  }
  App.subLoad = function () {
    var el = document.getElementById('sub-body')
    if (el) el.innerHTML = '<div class="muted">加载中…</div>'
    api('/subscriptions').then(function (r) {
      App.sub.items = r.items || []
      App.paintSubscriptions()
    }).catch(function (e) {
      var b = document.getElementById('sub-body')
      if (b) b.innerHTML = '<div class="err">加载失败：' + esc(e.message) + '</div>'
    })
  }
  function subStatusBadge(st) {
    switch (st) {
      case 'ok': return { text: '正常', cls: 'b-ok' }
      case 'partial': return { text: '部分', cls: 'b-warn' }
      case 'error': return { text: '失败', cls: 'b-bad' }
      default: return { text: '未同步', cls: 'b-slate' }
    }
  }
  App.paintSubscriptions = function () {
    var items = App.sub.items
    if (!items.length) {
      document.getElementById('sub-body').innerHTML =
        '<div class="card" style="text-align:center;padding:32px" class="muted">还没有订阅，点右上角「+ 新增订阅」添加机场链接。</div>'
      return
    }
    var fmtMap = { clash: 'Clash', uri: 'URI', base64: 'Base64', auto: '自动' }
    var rows = items.map(function (s) {
      var b = subStatusBadge(s.last_status)
      var lastSync = s.last_sync_at ? new Date(s.last_sync_at * 1000).toLocaleString() : '从未'
      var errTip = s.last_error ? ' title="' + esc(s.last_error) + '"' : ''
      return '<tr>' +
        '<td><div style="font-weight:600">' + esc(s.name || s.id) + '</div>' +
          '<div class="muted" style="font-size:12px">' + esc(s.url_masked || s.url) + '</div></td>' +
        '<td>' + (fmtMap[s.format] || s.format || '-') + '</td>' +
        '<td><span class="badge ' + b.cls + '">' + b.text + '</span>' +
          (s.last_error ? '<div class="muted" style="font-size:11px;max-width:200px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap"' + errTip + '>' + esc(s.last_error) + '</div>' : '') + '</td>' +
        '<td>' + (s.node_count || 0) + '</td>' +
        '<td>' + (s.enabled ? '开启' : '关闭') + '<div class="muted" style="font-size:11px">' + (s.interval_secs > 0 ? '每 ' + s.interval_secs + 's' : '不自动') + '</div></td>' +
        '<td class="muted" style="font-size:12px">' + lastSync + '</td>' +
        '<td style="text-align:right;white-space:nowrap" onclick="event.stopPropagation()">' +
          '<button class="btn btn-soft" onclick="App.subSync(\'' + esc(s.id) + '\')">同步</button> ' +
          '<button class="btn btn-ghost" onclick="App.subNodes(\'' + esc(s.id) + '\')">节点</button> ' +
          '<button class="btn btn-ghost" onclick="App.subEdit(\'' + esc(s.id) + '\')">编辑</button> ' +
          '<button class="btn btn-danger" onclick="App.subDelete(\'' + esc(s.id) + '\')">删</button>' +
        '</td></tr>'
    }).join('')
    document.getElementById('sub-body').innerHTML =
      '<div class="card"><table>' +
        '<thead><tr><th>名称 / 链接</th><th>格式</th><th>同步状态</th><th>节点数</th><th>刷新</th><th>最近同步</th><th style="text-align:right">操作</th></tr></thead>' +
        '<tbody>' + rows + '</tbody></table></div>'
  }
  App.subAdd = function () { App.subForm(null) }
  App.subEdit = function (id) {
    api('/subscriptions/' + encodeURIComponent(id)).then(function (r) { App.subForm(r.subscription) })
      .catch(function (e) { App.notify('err', e.message) })
  }
  App.subForm = function (s) {
    s = s || {}
    var fmtOpts = ['auto', 'clash', 'uri', 'base64'].map(function (f) {
      return '<option value="' + f + '"' + (f === (s.format || 'auto') ? ' selected' : '') + '>' + f + '</option>'
    }).join('')
    App.openModal(s.id ? '编辑订阅' : '新增订阅',
      '<div style="display:flex;flex-direction:column;gap:10px">' +
      '<label>名称<input class="inp" id="sf-name" value="' + esc(s.name || '') + '" placeholder="我的机场"/></label>' +
      '<label>订阅链接<input class="inp" id="sf-url" value="' + esc(s.url || '') + '" placeholder="https://.../subscribe?token=..."/></label>' +
      '<div style="display:flex;gap:10px">' +
        '<label style="flex:1">格式<select class="inp" id="sf-format">' + fmtOpts + '</select></label>' +
        '<label style="flex:1">刷新周期(秒)<input class="inp" id="sf-interval" type="number" value="' + (s.interval_secs || 0) + '" placeholder="0=不自动"/></label>' +
      '</div>' +
      '<label>User-Agent<input class="inp" id="sf-ua" value="' + esc(s.user_agent || '') + '" placeholder="留空用默认"/></label>' +
      '<label>标签(逗号分隔)<input class="inp" id="sf-tags" value="' + (s.tags || []).join(',') + '"/></label>' +
      '<label style="display:flex;gap:8px;align-items:center"><input type="checkbox" id="sf-enabled" ' + (s.enabled !== false ? 'checked' : '') + '/> 启用（参与定时刷新与同步）</label>' +
      '<div style="display:flex;gap:8px;justify-content:flex-end;margin-top:6px">' +
        '<button class="btn btn-ghost" onclick="App.closeModal()">取消</button>' +
        '<button class="btn btn-primary" onclick="App.subSave(\'' + esc(s.id || '') + '\')">保存</button>' +
      '</div></div>')
  }
  App.subSave = function (id) {
    var body = {
      name: document.getElementById('sf-name').value.trim() || '未命名订阅',
      url: document.getElementById('sf-url').value.trim(),
      format: document.getElementById('sf-format').value,
      interval_secs: Number(document.getElementById('sf-interval').value) || 0,
      user_agent: document.getElementById('sf-ua').value.trim(),
      enabled: document.getElementById('sf-enabled').checked,
      tags: document.getElementById('sf-tags').value.split(',').map(function (t) { return t.trim() }).filter(Boolean),
    }
    if (id) body.id = id
    if (!body.url) { App.notify('err', '订阅链接不能为空'); return }
    var p = id
      ? api('/subscriptions/' + encodeURIComponent(id), { method: 'PUT', body: JSON.stringify(body) })
      : api('/subscriptions', { method: 'POST', body: JSON.stringify(body) })
    p.then(function () { App.notify('ok', '已保存'); App.closeModal(); App.subLoad() })
     .catch(function (e) { App.notify('err', e.message) })
  }
  App.subDelete = function (id) {
    if (!confirm('确认删除该订阅？其下节点也会被清理。')) return
    api('/subscriptions/' + encodeURIComponent(id), { method: 'DELETE' })
      .then(function () { App.notify('ok', '已删除'); App.subLoad() })
      .catch(function (e) { App.notify('err', e.message) })
  }
  App.subSync = function (id) {
    App.notify('ok', '开始同步…')
    api('/subscriptions/' + encodeURIComponent(id) + '/sync', { method: 'POST' })
      .then(function (r) {
        var rep = r.report || {}
        App.notify(rep.status === 'error' ? 'err' : 'ok',
          '同步完成：新增 ' + (rep.inserted || 0) + ' / 更新 ' + (rep.updated || 0) + ' / 移除 ' + (rep.removed || 0) +
          (rep.error ? '（' + rep.error + '）' : ''))
        App.subLoad()
      }).catch(function (e) { App.notify('err', e.message) })
  }
  App.subSyncAll = function () {
    App.notify('ok', '开始同步全部订阅…')
    api('/subscriptions/sync-all', { method: 'POST' })
      .then(function (r) {
        var all = (r.results || []).length
        var ok = (r.results || []).filter(function (x) { return x.status !== 'error' }).length
        App.notify('ok', '同步完成：' + ok + ' / ' + all + ' 个订阅成功')
        App.subLoad()
      }).catch(function (e) { App.notify('err', e.message) })
  }
  App.subNodes = function (id) {
    App.openModal('订阅节点', '<div class="muted">加载中…</div>')
    api('/subscriptions/' + encodeURIComponent(id) + '/nodes').then(function (r) {
      var items = r.items || []
      if (!items.length) { App.openModal('订阅节点', '<div class="muted">该订阅暂无节点。</div>'); return }
      var rows = items.map(function (n) {
        var b = stateBadge(n.state, n.disabled)
        return '<tr><td class="mono">' + esc(n.host) + ':' + n.port + (n.username ? '<div class="muted">@' + esc(n.username) + '</div>' : '') + '</td>' +
          '<td>' + esc(n.proto) + '</td>' +
          '<td><span class="badge ' + b.cls + '">' + b.text + '</span></td>' +
          '<td>' + (n.health && n.health.score != null ? Number(n.health.score).toFixed(1) : '-') + '</td></tr>'
      }).join('')
      App.openModal('订阅节点（' + items.length + '）',
        '<div class="card"><table><thead><tr><th>出口</th><th>协议</th><th>状态</th><th>评分</th></tr></thead><tbody>' + rows + '</tbody></table></div>')
    }).catch(function (e) { App.openModal('订阅节点', '<div class="err">加载失败：' + esc(e.message) + '</div>') })
  }

  // =========================================================================
  // 导出订阅（P3）
  // entry    ：导出中转站南向入口，外部 App 经 iprelay 统一出网
  // upstream ：把上游机场节点原样重发，外部 App 直连机场
  // =========================================================================
  App.exp = { items: [], creds: [], subs: [] }

  App.renderExports = function () {
    return '<div>' +
      '<div class="row-between"><h1>导出订阅</h1>' +
        '<button class="btn btn-primary" onclick="App.expAdd()">+ 新建导出链接</button>' +
      '</div>' +
      '<div class="muted" style="margin:4px 0 12px">生成可直接给 Clash / v2rayN / SS 客户端订阅的链接。' +
        '<b>入口模式</b>把中转站自身作为节点（流量经 iprelay 统一出网、按凭据计量）；' +
        '<b>重发模式</b>把上游机场节点原样导出（客户端直连机场，不经过本站转发）。链接凭 token 鉴权，泄露即等于放行，请谨慎分发。</div>' +
      '<div id="exp-body"></div>' +
      '</div>'
  }

  App.expLoad = function () {
    var el = document.getElementById('exp-body')
    if (el) el.innerHTML = '<div class="muted">加载中…</div>'
    Promise.all([
      api('/exports'),
      api('/credentials').catch(function () { return { items: [] } }),
      api('/subscriptions').catch(function () { return { items: [] } }),
    ]).then(function (rs) {
      App.exp.items = rs[0].items || []
      App.exp.creds = rs[1].items || []
      App.exp.subs = rs[2].items || []
      App.paintExports()
    }).catch(function (e) {
      var b = document.getElementById('exp-body')
      if (b) b.innerHTML = '<div class="err">加载失败：' + esc(e.message) + '</div>'
    })
  }

  function credName(id) {
    for (var i = 0; i < App.exp.creds.length; i++) {
      if (App.exp.creds[i].id === id) return App.exp.creds[i].username
    }
    return id ? id.slice(0, 8) : '-'
  }
  function subName(id) {
    if (!id) return '全部上游节点'
    for (var i = 0; i < App.exp.subs.length; i++) {
      if (App.exp.subs[i].id === id) return App.exp.subs[i].name || id
    }
    return id.slice(0, 8)
  }

  App.paintExports = function () {
    var items = App.exp.items
    if (!items.length) {
      document.getElementById('exp-body').innerHTML =
        '<div class="card muted" style="text-align:center;padding:32px">还没有导出链接，点右上角「+ 新建导出链接」创建。</div>'
      return
    }
    var modeMap = { entry: { t: '入口模式', c: 'b-ok' }, upstream: { t: '重发模式', c: 'b-warn' } }
    var rows = items.map(function (t) {
      var m = modeMap[t.mode] || { t: t.mode, c: 'b-slate' }
      var hit = t.last_hit_at ? new Date(t.last_hit_at * 1000).toLocaleString() : '从未'
      return '<tr>' +
        '<td><div style="font-weight:600">' + esc(t.remark || '(未命名)') + '</div>' +
          '<div class="muted mono" style="font-size:12px">' + esc(t.token_mask) + '</div></td>' +
        '<td><span class="badge ' + m.c + '">' + m.t + '</span>' +
          (t.mode === 'upstream' ? '<div class="muted" style="font-size:11px">' + esc(subName(t.sub_id)) + '</div>' : '') + '</td>' +
        '<td>' + esc(t.format) + '</td>' +
        '<td>' + esc(credName(t.cred_id)) + '</td>' +
        '<td>' + (t.enabled ? '<span class="badge b-ok">启用</span>' : '<span class="badge b-slate">停用</span>') + '</td>' +
        '<td>' + (t.hits || 0) + '<div class="muted" style="font-size:11px">' + hit + '</div></td>' +
        '<td style="text-align:right;white-space:nowrap" onclick="event.stopPropagation()">' +
          '<button class="btn btn-soft" onclick="App.expShow(\'' + esc(t.token) + '\')">链接</button> ' +
          '<button class="btn btn-ghost" onclick="App.expToggle(\'' + esc(t.token) + '\')">' + (t.enabled ? '停用' : '启用') + '</button> ' +
          '<button class="btn btn-danger" onclick="App.expDelete(\'' + esc(t.token) + '\')">删</button>' +
        '</td></tr>'
    }).join('')
    document.getElementById('exp-body').innerHTML =
      '<div class="card"><table>' +
        '<thead><tr><th>备注 / Token</th><th>模式</th><th>格式</th><th>绑定凭据</th><th>状态</th><th>访问次数</th><th style="text-align:right">操作</th></tr></thead>' +
        '<tbody>' + rows + '</tbody></table></div>'
  }

  App.expAdd = function () {
    if (!App.exp.creds.length) {
      App.notify('err', '请先在「南向凭据」创建一个凭据，导出链接必须绑定凭据用于计量与吊销')
      return
    }
    var credOpts = App.exp.creds.map(function (c) {
      return '<option value="' + esc(c.id) + '">' + esc(c.username) + (c.remark ? '（' + esc(c.remark) + '）' : '') + '</option>'
    }).join('')
    var subOpts = '<option value="">全部上游节点</option>' + App.exp.subs.map(function (s) {
      return '<option value="' + esc(s.id) + '">' + esc(s.name || s.id) + '</option>'
    }).join('')
    App.openModal('新建导出链接',
      '<div style="display:flex;flex-direction:column;gap:10px">' +
      '<label>备注<input class="inp" id="ef-remark" placeholder="给谁用 / 用途"/></label>' +
      '<label>导出模式<select class="inp" id="ef-mode" onchange="App.expModeChange()">' +
        '<option value="entry">入口模式 — 客户端经 iprelay 出网（推荐）</option>' +
        '<option value="upstream">重发模式 — 直接下发机场节点</option>' +
      '</select></label>' +
      '<div id="ef-sub-wrap" style="display:none"><label>限定订阅<select class="inp" id="ef-sub">' + subOpts + '</select></label></div>' +
      '<label>绑定凭据<select class="inp" id="ef-cred">' + credOpts + '</select></label>' +
      '<label>默认格式<select class="inp" id="ef-format">' +
        '<option value="clash">Clash (YAML)</option>' +
        '<option value="ss">Shadowsocks (base64)</option>' +
        '<option value="v2ray">v2Ray (JSON)</option>' +
      '</select></label>' +
      '<label style="display:flex;gap:8px;align-items:center"><input type="checkbox" id="ef-enabled" checked/> 立即启用</label>' +
      '<div style="display:flex;gap:8px;justify-content:flex-end;margin-top:6px">' +
        '<button class="btn btn-ghost" onclick="App.closeModal()">取消</button>' +
        '<button class="btn btn-primary" onclick="App.expSave()">创建</button>' +
      '</div></div>')
  }

  App.expModeChange = function () {
    var m = document.getElementById('ef-mode').value
    document.getElementById('ef-sub-wrap').style.display = m === 'upstream' ? 'block' : 'none'
  }

  App.expSave = function () {
    var mode = document.getElementById('ef-mode').value
    var body = {
      remark: document.getElementById('ef-remark').value.trim(),
      mode: mode,
      cred_id: document.getElementById('ef-cred').value,
      format: document.getElementById('ef-format').value,
      enabled: document.getElementById('ef-enabled').checked,
    }
    if (mode === 'upstream') {
      var sid = document.getElementById('ef-sub').value
      if (sid) body.sub_id = sid
    }
    api('/exports', { method: 'POST', body: JSON.stringify(body) })
      .then(function (r) {
        App.closeModal()
        App.notify('ok', '已创建')
        App.expLoad()
        if (r.item) App.expShowUrl(r.item.url, true)
      })
      .catch(function (e) { App.notify('err', e.message) })
  }

  App.expShow = function (token) {
    var it = null
    for (var i = 0; i < App.exp.items.length; i++) {
      if (App.exp.items[i].token === token) { it = App.exp.items[i]; break }
    }
    if (!it) return
    App.expShowUrl(it.url, false)
  }

  App.expShowUrl = function (url, isNew) {
    var base = url.split('?')[0]
    App.openModal(isNew ? '导出链接已生成' : '订阅链接',
      '<div style="display:flex;flex-direction:column;gap:10px">' +
      (isNew ? '<div class="muted">请复制保存，链接本身即凭证；如泄露请立即删除该链接。</div>' : '') +
      '<label>Clash<input class="inp mono" readonly onclick="this.select()" value="' + esc(base + '?format=clash') + '"/></label>' +
      '<label>Shadowsocks<input class="inp mono" readonly onclick="this.select()" value="' + esc(base + '?format=ss') + '"/></label>' +
      '<label>v2Ray<input class="inp mono" readonly onclick="this.select()" value="' + esc(base + '?format=v2ray') + '"/></label>' +
      '<div class="muted" style="font-size:12px">若地址里的主机名不对，请在配置里设置 <code>server.public_host</code> 为公网域名 / IP。</div>' +
      '<div style="display:flex;gap:8px;justify-content:flex-end;margin-top:6px">' +
        '<button class="btn btn-soft" onclick="App.copyText(\'' + esc(base + '?format=clash') + '\')">复制 Clash 链接</button>' +
        '<button class="btn btn-primary" onclick="App.closeModal()">关闭</button>' +
      '</div></div>')
  }

  App.copyText = function (t) {
    if (navigator.clipboard) {
      navigator.clipboard.writeText(t).then(function () { App.notify('ok', '已复制') })
        .catch(function () { App.notify('err', '复制失败，请手动选中') })
    } else {
      App.notify('err', '当前环境不支持自动复制，请手动选中')
    }
  }

  App.expToggle = function (token) {
    var it = null
    for (var i = 0; i < App.exp.items.length; i++) {
      if (App.exp.items[i].token === token) { it = App.exp.items[i]; break }
    }
    if (!it) return
    api('/exports/' + encodeURIComponent(it.token), { method: 'PUT', body: JSON.stringify({
      cred_id: it.cred_id, mode: it.mode, sub_id: it.sub_id,
      format: it.format, remark: it.remark, enabled: !it.enabled,
    }) }).then(function () { App.notify('ok', it.enabled ? '已停用' : '已启用'); App.expLoad() })
      .catch(function (e) { App.notify('err', e.message) })
  }

  App.expDelete = function (token) {
    if (!confirm('确认删除该导出链接？已分发出去的订阅地址会立即失效。')) return
    api('/exports/' + encodeURIComponent(token), { method: 'DELETE' })
      .then(function () { App.notify('ok', '已删除'); App.expLoad() })
      .catch(function (e) { App.notify('err', e.message) })
  }

  // =========================================================================
  // 启动
  // =========================================================================
  App.render()
  App.nodesLoadDashboard() // 默认进入概览即拉数据
  window.App = App
})()
