# 自研 IP 代理中转站 · 开源参考项目印证报告（v1.0）

> 目的：在 GitHub 上检索与「自研 IP 代理中转站」对口的开源项目，逐一审阅其架构，
> 用以**印证** `自研IP代理中转站-需求规格说明书-v1.0.md` 中的实施方案是否成立，
> 并标记哪些设计被证实、哪些需要调整、哪些必须自研。
>
> 背景：技术栈已定为 **Rust**；规模为**几万 IP**；接入方式为**统一入口端口 + 手动选择**；
> 需求为统一入口自动轮换 + 用认证用户名手动指定出口；多协议（HTTP/HTTPS/SOCKS5）混转。

---

## 一、检索到的候选参考项目清单

| # | 项目 | 语言 | 类型 | 星标量级 | 与本站最相关的能力 | 地址 |
|---|------|------|------|---------|-------------------|------|
| 1 | **sk5** (youyao666/sk5) | Rust | 数据面 | ★★★★★ | 单端口双栈 + 强制认证 + **用户名携带指令指定出口**（rotation / 精确 IPv6） | github.com/youyao666/sk5 |
| 2 | **wuthercore** (bruce019/wuthercore) | Rust | 架构参考 | ★★★★★ | 13-crate workspace **控制面/数据面分离** + GroupSelector（Manual/LB/URLTest/Smart）+ 管理 API | github.com/bruce019/wuthercore |
| 3 | **moproxy** (sorz/moproxy) | Rust | 数据面 | ★★★★ | 多上游 SOCKS5/HTTP 混转 + **存活/延迟探测 + 评分选择** + Prometheus + SIGHUP 热重载 | github.com/sorz/moproxy |
| 4 | **proxy5** (Xiao-VoV/rust_socks5_server) | Rust | 数据面 | ★★★★ | **零拷贝 splice** 高性能 SOCKS5 + UDP Associate + TOML/多用户 + LimitNOFILE | github.com/Xiao-VoV/rust_socks5_server |
| 5 | **wmproxy** (shiftwinting/wmproxy) | Rust | 数据面 | ★★★ | 仿 nginx：http/https/socks5 代理 + 负载均衡 + 反向代理 + 四层转发 | github.com/shiftwinting/wmproxy |
| 6 | **dispa** (iannil/dispa) | Rust | 数据面 | ★★★ | 域名拦截转发 + **LB 策略（轮询/加权/随机/最少连接）** + 健康检查 + Prometheus | github.com/iannil/dispa |
| 7 | **jhao104/proxy_pool** (python3webspider) | Python | 控制面 | ★★★★ | fetcher/scheduler/api/db 模块拆分 + BaseFetcher 插件 + /get /pop /all /count /delete + Docker | github.com/jhao104/proxy_pool |
| 8 | **langchou/proxyPool** | Go | 控制面 | ★★★ | 多协议（HTTP/HTTPS/SOCKS4/SOCKS5）+ 质量评分 + **Basic Auth / API Key / 限流** | github.com/langchou/proxyPool |
| 9 | **1837620622/proxypool** | Go/Web | 控制面 | ★★★ | **Web 管理界面** + REST（country/protocol/anonymity 过滤）+ 导出 | github.com/1837620622/proxypool |

> 注：前文分析过的 **gost**（协议双层解耦）、**PolyProxy/sk5**（认证用户名选出口）、
> **proxy_pool 评分模型** 仍有效，但 gost/PolyProxy 非 Rust，本报告聚焦 Rust 实现以印证技术栈选择。

---

## 二、v1.0 实施方案逐项印证

### 2.1 数据面（转发层）

| v1.0 设计点 | 印证来源 | 结论 |
|-------------|---------|------|
| **统一入口端口 + 认证用户名携带指令指定出口** | sk5（核心机制）、PolyProxy 模式 | ✅ **已被实证**。sk5 用 `rotation` 触发轮询出口、用 `u128` 十进制串精确反解出口 IPv6，正是「单端口 + 无额外协议头指定上游」的生产实现。直接照抄该模式。 |
| **多协议混转（HTTP/HTTPS/SOCKS5）** | moproxy（SOCKS5+HTTP 上游）、wmproxy（http/https/socks5） | ✅ 证实 Rust 可同时做三类协议转发与协议间混转。 |
| **探测（存活/延迟）+ 评分选择** | moproxy（score=延迟加权移动平均+错误惩罚，排序选优）、dispa（health_check interval） | ✅ 证实「探测+评分+选择」是成熟模式。建议直接采用 moproxy 的**加权移动平均 + 错误惩罚**评分，而非简单计数。 |
| **负载均衡策略** | dispa（轮询/加权/随机/最少连接）、wuthercore（LB/URLTest/Smart） | ✅ 证实需内置多种策略。建议最少包含：round / weighted / random / least-conn。 |
| **高性能转发（几万 IP 高并发）** | proxy5（Linux `splice` 零拷贝）、proxy5/ sk5 的 Tokio 多线程 + `copy_bidirectional` 回退 | ✅ 证实性能天花板靠**零拷贝 + Tokio**。务必在 systemd 设 `LimitNOFILE=65536`（proxy5 已示范）。 |
| **UDP Associate（DNS 解析用）** | proxy5（完整 UDP Associate）、sk5（仅 TCP CONNECT，不支持 UDP） | ⚠️ **注意**：若爬虫需要代理 DNS（socks5h），必须用 proxy5/fast-socks5 的 UDP 支持；sk5 不支持 UDP，仅作认证路由参考，不可直接套用其转发。 |
| **DNS 解析位置：SOCKS5 收到域名必须透传给上游** | fast-socks5（"Can skip DNS resolution"）、sk5（**服务端本地解析**，与本方案相反） | ⚠️ **关键修正点**：sk5 是**服务端解析**域名，这与本方案「域名透传上游、出口与 DNS 出口一致」的要求**相反**。应参照 fast-socks5 的 *skip DNS resolution*（socks5h 行为），把域名原样交给上游 SOCKS5；HTTP 的 CONNECT 天然带域名，无此问题。 |

### 2.2 控制面（池管理）

| v1.0 设计点 | 印证来源 | 结论 |
|-------------|---------|------|
| **生命周期：采集→验证→入库→服务→淘汰** | jhao104/proxy_pool（fetcher/scheduler/api/db）、langchou（评分） | ✅ 经典模型被实证。jhao104 的 `BaseFetcher` 插件化（新增源零配置热加载）值得照搬。 |
| **评分/淘汰阈值** | langchou/proxyPool（质量评分）、Xproxypool（init 50/成功+10/失败-30） | ✅ 建议采用「初始分 + 成功加分 + 失败扣分 + 跌破阈值进 recheck/淘汰」模型，并在文档 §6 写明常量。 |
| **24h TTL 自动删除 + 优雅下线（临期停分配→grace 排空→强断）** | **无开源直接对应**（sk5 仅有 SIGINT 优雅关闭 grace secs） | ❌ **需自研**。开源项目普遍不做「到期自动淘汰 + 排空」。可借鉴 sk5 的 `SHUTDOWN_GRACE_SECS` 优雅关闭机制实现单连接排空，但「到期调度 + 停分配」逻辑要自己写。 |
| **分级探测 L0/L1/L2 + 被动健康** | moproxy（周期探测+评分）、dispa（health_check interval=30s） | △ 周期探测 + 评分被证实；但**分级 + 被动健康**是我们在几万 IP 下的成本优化，开源未提供，需自研并压测验证。 |
| **存储：PostgreSQL + Redis** | jhao104（Redis zset+hash）、langchou（Redis 6.0+） | ✅ Redis 作热状态层（zset 存分数、hash 存详情）被实证；PG 作持久审计/配置层是合理补充（开源多用纯 Redis，我们因合规审计需要 PG）。 |

### 2.3 管理端 / 可观测

| v1.0 设计点 | 印证来源 | 结论 |
|-------------|---------|------|
| **Web 管理界面（IP 列表/健康/延迟/禁用/监控）** | 1837620622/proxypool（Web UI + 过滤 + 导出）、sk5（只读 WebUI + Basic Auth） | ✅ 证实 Web 管理是主流形态。建议照抄「列表 + 协议/国家过滤 + 导出」三件套；认证参考 sk5 的 WebUI Basic Auth。 |
| **Prometheus 指标 + Grafana** | moproxy（OpenMetrics/Prometheus）、dispa（Prometheus）、proxy5（tracing） | ✅ 直接用 moproxy 的指标命名风格（`_bytes_rx_total` / `_connections_error` / `_dns_delay_seconds`）做看板。 |
| **控制面/数据面分离 + 管理 API** | wuthercore（core-api 的 /v1 原生 + Clash 兼容 API，GroupSelector 经 API 切换） | ✅ **最强架构印证**。wuthercore 用 13 个 crate 把 inbound/runtime/route/outbound/api/observe 拆开，且手动选择（selector）经管理 API 下发——正是我们「数据面只转发、控制面经 API 指挥」的范本。 |

### 2.4 合规审计链

| v1.0 设计点 | 印证来源 | 结论 |
|-------------|---------|------|
| 凭据绑定授权编号 + 目标域名白名单 + 全量元数据审计（不记 body） | **无开源对应** | ❌ 完全自研。开源代理项目均无合规维度（它们面向公开免费代理）。这是本项目的差异化硬性需求，必须在数据面埋点（连接五元组 + 用户名 + 时间 + 字节数，拒绝记录 body）。 |

---

## 三、对 v1.0 方案的修正建议（具体）

1. **DNS 透传必须显式写进技术约束**
   原方案原则正确，但 sk5 是反例（服务端解析）。落地时：SOCKS5 上游用 fast-socks5 的 *skip DNS resolution* 把域名交给上游；HTTP 上游用 CONNECT（天然透传）。在 §4 协议处理章节补一句「中转站**绝不**对 SOCKS5 域名做本地解析」。

2. **UDP Associate 纳入 MVP 而非可选**
   proxy5 证明 Rust 做 UDP 转发成熟。爬虫用 socks5h 走代理 DNS 是刚需，故数据面必须支持 UDP Associate（sk5 不支持 UDP，仅借鉴其认证路由，不借鉴其转发内核）。

3. **评分模型采用「加权移动平均 + 错误惩罚」**
   不要简单「成功+1/失败-1」。moproxy 的延迟加权移动平均对几万 IP 更稳，避免单点抖动误杀好 IP。

4. **systemd `LimitNOFILE=65536` 写进部署规范**
   proxy5 已示范。几万 IP × 高并发下 fd 是硬瓶颈，P0 部署文档必须包含该设置 + `ulimit -n` 校验。

5. **优雅下线：借 sk5 的 grace secs 模式自研 TTL 排空**
   单连接的 grace 关闭可直接复用（停收新连→grace 等待→强断）；但「24h 到期停分配 + 批量排空」是排程逻辑，需自研调度器（参考 jhao104 的 scheduler 进程拆分思路）。

6. **Web 管理端三件套**
   列表 + 过滤（协议/国家/健康状态）+ 导出，直接对齐 1837620622/proxypool；认证对齐 sk5 WebUI Basic Auth。

---

## 四、推荐采纳的架构（印证后的定稿方向）

```
                          ┌─────────────────────────────────────┐
   爬虫客户端              │          控制面 (Rust, 独立进程)        │
   (统一入口端口)          │  - pool-scheduler : 入池/24h TTL/分级探测 │
        │                 │  - pool-api       : REST + Web 管理      │
        ▼                 │  - pool-store     : PG(审计) + Redis(热)  │
  ┌──────────────┐        └───────────────┬─────────────────────┘
  │  数据面 relay │◄── 管理 API 下发选择策略/手动指定 ──┘
  │ (Rust/Tokio) │
  │  - 入站: HTTP+SOCKS5 单端口            借鉴 wuthercore core-inbound
  │  - 认证: 用户名=路由指令(rotation/精确) 借鉴 sk5
  │  - 选择: 评分(加权移动平均)+ 手动覆盖   借鉴 moproxy + sk5
  │  - 转发: splice 零拷贝 + UDP Associate  借鉴 proxy5
  │  - DNS : SOCKS5 域名透传上游(跳过本地解析) 借鉴 fast-socks5
  │  - 指标: Prometheus(OpenMetrics)       借鉴 moproxy
  └──────┬───────┘
         ▼
  上游代理池 (几万 IP: ip:port:user:pass, HTTP/HTTPS/SOCKS5)
```

**crate 划分（参考 wuthercore 的 13-crate workspace 思路）**
- `relay-core`：入站监听（HTTP CONNECT + SOCKS5 握手/认证）
- `relay-selector`：评分选择 + 手动指定（用户名指令解析）
- `relay-upstream`：上游连接建立（含 splice 零拷贝、UDP Associate、DNS 透传）
- `relay-observe`：Prometheus 指标 + 结构化日志
- `pool-scheduler`：入池验证 / 分级探测 / 24h TTL / 优雅排空
- `pool-api`：REST + Web 管理 + 过滤/导出
- `pool-store`：PG + Redis 封装
- `pool-audit`：合规审计埋点（五元组/用户/字节，禁 body）

---

## 五、落地优先级（先照抄 / 再自研）

| 优先级 | 内容 | 来源 | 说明 |
|--------|------|------|------|
| P0 照抄 | 数据面入口 + 认证路由（用户名指定出口） | sk5 | 模式已被实证，直接复用 fast-socks5 |
| P0 照抄 | crate / 进程分离架构 | wuthercore | 控制面数据面解耦范本 |
| P0 照抄 | 探测 + 评分选择 | moproxy | 加权移动平均 + 错误惩罚 |
| P0 照抄 | 零拷贝转发 + LimitNOFILE | proxy5 | 性能与 fd 上限 |
| P0 照抄 | Prometheus 指标命名 | moproxy | 直接做 Grafana 看板 |
| P1 自研 | 24h TTL + 优雅排空调度 | — | 开源无对应，借 sk5 grace 模式 |
| P1 自研 | 分级探测 L0/L1/L2 + 被动健康 | — | 成本优化，需压测 |
| P1 自研 | Web 管理（过滤+导出+Basic Auth） | 1837620622 + sk5 | 组合借鉴 |
| P2 自研 | 合规审计链 | — | 完全自研，差异化刚需 |
| P2 照抄 | 生命周期/插件化采集 | jhao104 | BaseFetcher 模式 |

---

## 六、结论与待确认

**实施方案总体成立**，且关键设计点（统一入口+认证选出口、控制面/数据面分离、多协议混转、探测评分、零拷贝高性能、Prometheus 可观测）均有 1~2 个高质量 Rust 开源项目实证，技术风险可控。

**三个必须自研、开源无法提供支撑的点**：
1. 24h TTL 自动删除 + 优雅排空（仅 sk5 提供单连接 grace 关闭素材）；
2. 分级探测 + 被动健康（成本优化，需自己压测验证是否真能降到原方案 12%）；
3. 合规审计链（开源代理项目无合规维度）。

**需你拍板的原方案待确认项（同 SRS §11，此处重申）**：
- 代理**计费方式**（流量 / IP 数 / 时长）——决定能否保留「固定 1min 轮询」还是改分级探测；
- 目标域名白名单是否**强制启用**；
- 团队 **Rust 异步经验**储备（Rust 生命周期是主要门槛，建议在 P0 前排 1 周预研）。

**下一步建议**：本报告印证通过后，将「§三 修正建议」回写进 SRS v1.0（主要改 §4 协议处理补 DNS 透传约束、§6 评分模型改加权移动平均、§9 部署规范补 LimitNOFILE），随后按 P0 任务清单开工。
