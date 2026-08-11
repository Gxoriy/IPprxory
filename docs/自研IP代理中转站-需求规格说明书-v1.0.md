# 自研 IP 代理中转站 — 需求规格说明书（SRS）

| 项目 | 内容 |
|---|---|
| 文档版本 | v1.0（草案，待评审） |
| 编写日期 | 2026-08-10 |
| 项目代号 | IPProxy Relay（暂定 `iprelay`） |
| 工作目录 | `E:\IPprxory` |
| 文档状态 | **草案** — 待用户审阅修订后进入 P0 实现 |
| 适用范围 | 公司内部**已获取许可**的爬虫业务的出口 IP 统一管理与流量中转 |

> 本文档在用户原始需求（`自研-ip代理中转站.md`，共 4 条要点）基础上扩写而成，所有架构结论均基于对开源项目实际仓库/文档的核查，未采用未经验证的假设。文中标注 **【待确认】** 的条目需用户拍板。

---

## 0. 关于参考项目的重要说明

### 0.1 `github.com/ipython/ipython` 与本项目无关

已核查该仓库实际内容：

| 核查项 | 实际情况 |
|---|---|
| 项目定位 | IPython = **Interactive Python**，交互式 Python 命令行解释器（REPL） |
| 仓库描述 | "Official repository for IPython itself" |
| 目录结构 | `IPython/`（core、magics、terminal、lib、utils、extensions）、`docs/`、`examples/`、`tests/`、`tools/` |
| 核心能力 | 对象内省、Tab 补全、magic 命令、输入历史、pdb 集成、Jupyter 内核 |
| 网络代理相关模块 | **完全没有** |

其中的 "IP" 指 **Interactive Python**，不是 **Internet Protocol**。该项目对 IP 代理中转站**没有直接借鉴价值**。

唯一勉强沾边的一点：IPython 的 `traitlets` 声明式配置系统与 magic 命令的插件注册机制，在"可扩展插件架构"这个通用工程话题上有参考性。但这属于通用实践，没必要专门去 IPython 学——Rust 生态用 `serde` + trait object 注册表就能达到同样效果。

**结论：该链接应视为误引用，本文档改以下列真正对口的项目作为参考基线。**

### 0.2 真正值得借鉴的对标项目

| 项目 | 语言 | 与本项目的关系 | 可直接借鉴的点 | 不适用的点 |
|---|---|---|---|---|
| **go-gost/gost** | Go | ⭐⭐⭐⭐⭐ 最高价值。多协议隧道，数据处理层与数据通道层解耦 | ① **协议双层解耦模型**（handler/listener + connector/dialer 任意组合，正是"多协议混转"的标准解法）<br>② **selector 选择器抽象**（round/rand/fifo/hash/parallel 五种策略 + `maxFails`/`failTimeout` 熔断 + `backup` 备用节点 + `weight` 加权）<br>③ chain/hop 多级转发链结构<br>④ bypass 路由控制、admission 准入控制、limiter 限速<br>⑤ 动态配置 Web API（运行时热更新节点，不重启） | 面向"隧道/内网穿透"通用场景，没有代理**资源池生命周期管理**（导入、测活、过期、评分），这部分是本项目必须自研的核心 |
| **jhao104/proxy_pool** | Python | ⭐⭐⭐ 代理池生命周期管理的经典范式 | ① 采集→验证→入库→分发→淘汰的完整生命周期<br>② `fetcher/sources/` 插件式代理源 + `BaseFetcher` 基类 + `importlib` 动态加载热更新<br>③ APScheduler 定时复验<br>④ `/get` `/pop` `/all` `/count` `/delete` 极简 API 语义 | ① 只做**池管理不做流量转发**（爬虫自己直连上游），与你选的"统一入口自动轮换"模式不符<br>② 采集免费公开代理，你的场景是导入付费代理，采集模块整块不需要<br>③ Python 同步架构撑不住几万 IP |
| **PolyProxy** (Samsepik9) | Go | ⭐⭐⭐⭐ 形态最接近你的需求 | ① 本地 HTTP(7890) + SOCKS5(7891) 双端口统一入口，上游池混合 direct/http/socks5<br>② **通过代理认证用户名指定上游**（`username = 上游名称` → 强制走该节点）——这正是你要的"手动选择"的成熟实现范式<br>③ 连接故障自动跳过不健康上游并回退<br>④ 实时连接看板：ID/主机/目标/代理/来源/上下行字节/开始时间/时长 | 单机小规模设计（~12MB RSS / 100 连接），几万 IP 需重构存储与调度 |
| **Xproxypool** (yehx6) | Python | ⭐⭐⭐ 评分淘汰与双池 | ① **评分模型**：init=50，成功 +10（上限 100），失败 -30，跌破 0 进 recheck<br>② 三态生命周期 success → recheck → 永久删除<br>③ 双池按地理分流（cn/intl 各自打不同测活目标）<br>④ Lua 脚本保证高并发下容量上限不超员 | 同样是免费代理采集导向 |
| **mutsuki** / **socks5d** / **sk5** | **Rust** | ⭐⭐⭐⭐ Rust 实现的可行性验证 | ① 已验证的 crate 组合：`tokio` + `hyper` + `rustls` + `fast-socks5`<br>② socks5d：Semaphore 限连接数、connect/idle 双超时、TCP_NODELAY、优雅关闭、metrics 端点、tracing 日志轮转<br>③ **sk5 的用户名扩展语法**：`rotation` 关键字轮换出口 vs 具体标识精确指定出口——与你"自动轮换 + 手动选择"需求完全对应<br>④ release profile：`lto = true` + `codegen-units = 1` | 均为单机单实例玩具级规模，无池管理与控制面 |

### 0.3 借鉴策略总结

```
本项目 = gost 的协议双层解耦 + selector 熔断模型
       + proxy_pool 的生命周期状态机
       + Xproxypool 的评分淘汰
       + PolyProxy/sk5 的用户名指令语法
       + 自研的「几万级 IP 池 + 控制面/数据面分离」调度层
```

**不建议直接 fork 任何一个**：gost 是 Go 且没有池管理，proxy_pool 是 Python 且没有转发。建议用 Rust 重写，但**协议解析层可直接依赖成熟 crate**（`fast-socks5` 已被 mutsuki、sk5 两个项目实战验证），不要手撸 RFC1928。

---

## 1. 项目背景与目标

### 1.1 背景

公司内部多个已获取授权许可的爬虫业务需要使用大量出口 IP。当前痛点（推断，**【待确认】**）：

- 代理资源以 `ip 端口 用户 密码` 文本形式从供应商处获得，散落在各业务方手中，无统一管理
- 供应商代理有效期通常 24 小时，过期 IP 混在配置里导致爬虫大量报错
- 各业务方自己实现测活逻辑，重复造轮子且探测口径不一致
- 上游代理协议不统一（HTTP / SOCKS5 混杂），爬虫端要写适配代码
- 无法统一观测哪个 IP 好用、哪个业务在用哪些 IP、出了问题如何溯源

### 1.2 目标

建设一个**内网统一代理中转站**，做到：

| 目标 | 衡量标准 |
|---|---|
| G1 **爬虫零改造接入** | 爬虫只配一个固定地址（如 `http://user:pass@10.0.0.5:8080`），换 IP 完全无感知 |
| G2 **资源池自治** | IP 导入后自动测活、自动评分、自动过期回收，无需人工介入 |
| G3 **协议屏蔽** | 上游是 HTTP 还是 SOCKS5，爬虫端不需要知道 |
| G4 **可观测** | 任意时刻能回答：池子有多少可用 IP？哪些业务在跑？某次访问走的哪个出口 IP？ |
| G5 **可溯源（合规）** | 全量访问审计日志，满足"已获取许可"业务的内部合规要求 |
| G6 **规模** | 支撑 **3-5 万**上游 IP、**≥2 万**并发连接 |

### 1.3 明确不做的事（Out of Scope）

- ❌ 不做免费代理采集（proxy_pool 那套抓公开代理源）—— 本项目只管理**采购/授权获得**的代理
- ❌ 不做任何反爬对抗、指纹伪造、验证码绕过
- ❌ 不做爬虫调度与任务管理（那是业务方的事）
- ❌ 不做代理服务器本体（不自建出口节点，只做中转和管理）
- ❌ 不对外网暴露服务（仅内网可达）

---

## 2. 术语表

| 术语 | 定义 |
|---|---|
| **上游节点 / Upstream Node** | 一条采购来的代理记录，形如 `1.2.3.4 8080 user pass`，是流量的实际出口 |
| **南向 / Southbound** | 中转站面向爬虫客户端的一侧（中转站作为 server） |
| **北向 / Northbound** | 中转站面向上游代理的一侧（中转站作为 client） |
| **混转** | 南向协议与北向协议不同时的转换转发，如 客户端 SOCKS5 → 上游 HTTP |
| **数据面 / Data Plane** | 实际承载流量转发的进程 |
| **控制面 / Control Plane** | 负责测活调度、池管理、API、Web UI 的进程 |
| **主动探测 / Active Probe** | 中转站主动发起的测活请求 |
| **被动健康 / Passive Health** | 从真实业务流量的成败中推断节点健康度 |
| **会话粘性 / Sticky Session** | 同一逻辑会话在 TTL 内固定走同一出口 IP |
| **EWMA** | 指数加权移动平均，用于平滑延迟指标 |

---

## 3. 已确认的关键决策

| # | 决策项 | 结论 |
|---|---|---|
| D1 | 客户端接入方式 | **统一入口端口 + 自动轮换**（主）+ **手动选择指定出口**（辅） |
| D2 | 技术栈 | **Rust** |
| D3 | 规模量级 | **超大规模，几万 IP** |
| D4 | 管理端形态 | **Web 管理界面** |

---

## 4. 功能需求

### 4.1 上游代理资源管理（FR-100）

#### FR-101 导入格式解析

原始需求格式为 `ip 端口 用户 密码`。实现上应做**容错解析**，支持以下所有形式（自动嗅探分隔符）：

```
1.2.3.4 8080 user pass          # 空格分隔（需求原始格式）
1.2.3.4:8080:user:pass          # 冒号分隔（供应商最常见）
1.2.3.4,8080,user,pass          # 逗号分隔
1.2.3.4\t8080\tuser\tpass       # Tab 分隔
user:pass@1.2.3.4:8080          # URL 认证式
http://user:pass@1.2.3.4:8080   # 带协议前缀
socks5://user:pass@1.2.3.4:1080
1.2.3.4:8080                    # 无认证（user/pass 为空）
```

**扩展字段**（可选，追加在行尾，`key=value` 形式）：

```
1.2.3.4 8080 user pass proto=socks5 country=US vendor=abc expire=2026-08-11T10:00:00Z tag=high-quality
```

| 字段 | 必填 | 默认值 | 说明 |
|---|---|---|---|
| `ip` / `host` | 是 | — | 支持 IPv4 / IPv6 / 域名 |
| `port` | 是 | — | 1-65535 |
| `user` / `pass` | 否 | 空 | 空表示无认证 |
| `proto` | 否 | `auto` | `http` / `https` / `socks5` / `socks4` / `auto` |
| `country` | 否 | 探测填充 | 由 L2 探测从 Cloudflare trace 自动回填 |
| `vendor` | 否 | `unknown` | 供应商标识，用于分池与成本核算 |
| `expire` | 否 | `imported_at + 24h` | **对应原始需求"超 24 小时自动删除"** |
| `tag` | 否 | 空 | 自由标签，可多个，用于业务分池 |

> **`proto=auto` 的处理**：首次探测时按 `socks5 → http` 顺序试探，成功后固化协议类型并写回数据库。避免供应商不标注协议导致全池不可用。

#### FR-102 导入渠道

| 渠道 | 优先级 | 说明 |
|---|---|---|
| Web 界面粘贴文本框 | P0 | 多行粘贴，实时预览解析结果与错误行 |
| Web 界面上传 `.txt` / `.csv` | P0 | 大批量导入，异步处理 + 进度条 |
| REST API `POST /api/v1/nodes/batch` | P0 | 供业务方或采购脚本自动推送 |
| 定时从供应商 API 拉取 | P1 | 插件式 `VendorFetcher` trait，参考 proxy_pool 的 `BaseFetcher` 设计 |

#### FR-103 去重与冲突处理

- **去重键**：`(host, port, user)` 三元组
- 重复导入时的行为**【待确认】**，建议默认：**更新** `expire_at` 与 `pass`，**保留**历史统计数据（成功率、延迟 EWMA），状态重置为 `PENDING` 并立即触发一次探测
- 单次导入需返回：`新增 N 条 / 更新 M 条 / 解析失败 K 条（附错误行号与原因）`

#### FR-104 容量保护

参考 Xproxypool 的做法，池容量设上限（默认 100,000，可配）。超出时拒绝导入并告警，防止误操作导入百万级脏数据打爆探测调度器。

---

### 4.2 生命周期与过期回收（FR-200）

#### FR-201 节点状态机

```
                    导入
                     │
                     ▼
                 [PENDING] ──首次探测失败×3──> [DEAD]
                     │                           │
                首次探测成功                  半开探测成功
                     │                           │
                     ▼                           │
   ┌──────────> [HEALTHY] <────────────────────-─┘
   │                │
探测恢复         探测失败(未达阈值)
   │                ▼
   └──────────[DEGRADED] ──连续失败≥N──> [DEAD] ──DEAD超时T──> [REMOVED]
                     
   任意状态 ──到达 expire_at──> [EXPIRED] ──优雅下线完成──> [REMOVED]
   任意状态 ──人工操作──> [DISABLED] ──人工恢复──> [PENDING]
```

| 状态 | 参与流量分配 | 继续探测 | 说明 |
|---|---|---|---|
| `PENDING` | ❌ | ✅ 高频 | 刚导入，等待首次验证 |
| `HEALTHY` | ✅ | ✅ 常规 | 正常可用 |
| `DEGRADED` | ✅（降权） | ✅ 升频 | 近期有失败但未达熔断阈值，权重下调 |
| `DEAD` | ❌ | ✅ 半开低频 | 熔断中，参考 gost 的 `maxFails`/`failTimeout` |
| `EXPIRED` | ❌ | ❌ | 已过期，等待优雅下线 |
| `DISABLED` | ❌ | ❌ | 人工禁用 |
| `REMOVED` | ❌ | ❌ | 已删除，数据归档至历史表 |

#### FR-202 24 小时自动删除（对应原始需求）

- 每个节点有 `expire_at` 字段，导入未指定则默认 `imported_at + 24h`（TTL 可全局配置、可按 `vendor` 覆盖）
- 控制面每 **10 秒**扫描一次即将过期节点（用 Redis ZSET 按 `expire_at` 排序，`ZRANGEBYSCORE` 取到期项，O(log N)，几万级毫秒完成）
- **不能粗暴删除**，必须走"优雅下线"（见 FR-203）

#### FR-203 优雅下线（Graceful Drain）

这是原始需求里没写、但**几万并发下必须有**的一环，否则每天会造成大量爬虫任务无故中断。

| 阶段 | 时长（可配） | 行为 |
|---|---|---|
| **1. 预告警** | `expire_at - 5min` | 节点标记 `draining`，**停止分配新连接**，Web UI 显示黄色告警，但**存量连接不受影响** |
| **2. 排空等待** | `expire_at` 起 `grace_period`（默认 60s） | 等待存量连接自然结束；每秒上报剩余连接数 |
| **3. 强制断开** | grace 超时后 | 强制关闭剩余连接，记录被强断的连接数（这是一个需要监控的指标） |
| **4. 归档删除** | 立即 | 节点转 `REMOVED`，统计数据写入历史表，从活跃池移除 |

> **【待确认】** 是否需要"临期自动续期"：若供应商支持续费/换绑，可在 `expire_at - 30min` 时调用供应商 API 尝试续期，成功则延长 `expire_at`。

---

### 4.3 健康检查（FR-300）—— 本项目最需要慎重设计的模块

#### FR-301 ⚠️ 关键风险：探测流量成本

原始需求写的是"**固定 1min 轮询查活**"。在几万 IP 规模下，这条需求会带来严重的隐性成本，**必须在设计阶段解决**：

**成本测算（3 万 IP，1 分钟全量 HTTPS 探测）**

| 指标 | 计算 | 结果 |
|---|---|---|
| 探测 QPS | 30,000 ÷ 60s | **500 次/秒**（常驻） |
| 在途并发探测数 | 500/s × 平均 3s（跨境延迟） | **~1,500 并发连接**（常驻） |
| 单次 HTTPS 探测流量 | TLS 握手证书链 ~4-5KB + 请求响应 ~0.5KB | **~6 KB** |
| 单 IP 单日探测流量 | 1440 次 × 6 KB | **8.6 MB/天** |
| **全池单日探测流量** | 30,000 × 8.6 MB | **≈ 259 GB/天** |
| **全池单月探测流量** | × 30 | **≈ 7.8 TB/月** |

**大多数代理供应商按流量计费**（住宅代理常见 $3-15/GB，数据中心代理 $0.5-2/GB）。按最低 $0.5/GB 保守估算，**仅测活一项每月成本就是 3,900 美元**，很可能**远超实际业务流量成本**。此外，每分钟对同一批 IP 发起固定探测，也容易被供应商风控识别为异常行为。

**这是本文档提出的最重要的一条修正建议。**

#### FR-302 分级探测策略（替代方案）

| 层级 | 探测内容 | 单次流量 | 默认频率 | 判定 |
|---|---|---|---|---|
| **L0 存活探测** | 仅 TCP connect 到代理端口 + 代理协议握手/认证（SOCKS5 auth 或 HTTP CONNECT 到一个不建连的目标），**不发出站请求** | **~0.3 KB** | **60s**（满足原始需求的"1min 轮询"） | 代理服务本身是否在线、认证是否有效 |
| **L1 轻量连通** | 通过代理访问 `http://www.gstatic.com/generate_204`（**HTTP 非 HTTPS**，返回 204 空 body） | **~1 KB** | 5 min | 出站链路是否真的通 |
| **L2 完整验证** | 通过代理访问 `https://www.cloudflare.com/cdn-cgi/trace`，解析返回的 `ip=` 与 `loc=` | **~6 KB** | 30 min（或首次导入/状态跃迁时立即触发） | ① 真实出口 IP 是否与声明一致（检测透明代理/IP 造假）<br>② 自动回填 `country` 字段<br>③ 完整 HTTPS 链路可用性 |
| **L3 业务面探测** | 通过代理访问业务方指定的真实目标域名 | 视目标 | 按需/低频 | 目标站是否封禁该 IP（**【待确认】** 是否需要） |

**成本对比**

| 方案 | 单 IP 日流量 | 3 万 IP 月流量 | 相对成本 |
|---|---|---|---|
| 原始方案（1min 全量 HTTPS） | 8.6 MB | 7.8 TB | 100% |
| **分级方案** | L0: 1440×0.3KB=0.42MB<br>L1: 288×1KB=0.29MB<br>L2: 48×6KB=0.29MB<br>合计 **≈1.0 MB** | **≈0.9 TB** | **≈12%** |

**分级方案在保留"1 分钟感知代理掉线"能力的同时，把探测流量降到 1/8。**

#### FR-303 自适应频率调节

在分级基础上再叠加自适应，进一步降本：

| 节点情况 | 频率调整 |
|---|---|
| 连续 N 小时 100% 健康且延迟稳定 | L0 降至 180s，L1 降至 15min |
| 最近 10 分钟内有失败 | L0 升至 20s，L1 升至 60s |
| `DEAD` 状态 | 半开探测，指数退避：30s → 60s → 120s → 300s（封顶） |
| 临近 `expire_at`（<10min） | 停止 L2，只保 L0 |
| 当前有活跃业务连接的节点 | **降低主动探测**，改用被动健康（见 FR-304） |

#### FR-304 被动健康检查（Passive Health Check）

业界成熟做法（nginx `max_fails`、Envoy outlier detection）。**这是降本最有效的一招**：真实业务流量本身就是最好的探针。

| 事件 | 处理 |
|---|---|
| 业务连接经该节点成功建立并完成传输 | 刷新 `last_success_at`，视同一次 L1 探测成功，**跳过下一轮主动 L1** |
| 业务连接建连上游失败 / 认证失败 / 上游主动断开 | 计入失败窗口，**立即触发一次 L0 主动探测**确认 |
| 短窗口内（30s）失败次数 ≥ 阈值 | 直接熔断进 `DEAD`，不等下一轮探测周期 |

> 对于高频使用的热点节点，被动健康可以让主动探测频率降到接近 0。

#### FR-305 「单次用时」的测量口径（对应原始需求）

原始需求提到要记录"单次用时"。需要拆解为 4 段，否则无法定位是代理慢还是目标站慢：

| 指标 | 定义 | 用途 |
|---|---|---|
| `t_tcp` | TCP 三次握手到上游代理完成的耗时 | 反映到代理服务器的网络质量（最能代表代理本身的地理/线路质量） |
| `t_auth` | 代理协议握手 + 认证完成耗时（SOCKS5 auth / HTTP CONNECT 200 返回） | 反映代理服务器负载 |
| `t_ttfb` | 从发出目标请求到收到首字节 | 反映代理出口到目标站的链路质量 |
| `t_total` | 端到端总耗时 | 综合指标 |

**排序与选择必须用 EWMA 而非瞬时值**，避免单次网络抖动导致节点排名剧烈震荡：

```
ewma_new = α × sample + (1 - α) × ewma_old      // α 默认 0.2
```

同时保留滑动窗口的 **P50 / P95 / P99** 分位数用于 Web UI 展示和告警（均值会掩盖长尾）。

#### FR-306 探测目标选型

| 目标 URL | 协议 | 用途 | 特点 |
|---|---|---|---|
| `http://www.gstatic.com/generate_204` | HTTP | L1 主选 | 返回 204，body 为空，全球 CDN，极轻 |
| `http://cp.cloudflare.com/generate_204` | HTTP | L1 备选 | 同上，做双目标交叉验证防单点误判 |
| `https://www.cloudflare.com/cdn-cgi/trace` | HTTPS | **L2 主选** | 纯文本返回 `ip=`、`loc=`、`colo=`，**一次请求同时拿到出口 IP + 国家码 + 接入机房**，性价比最高 |
| `https://api.ipify.org?format=json` | HTTPS | L2 备选 | 只返回 IP，无地理信息 |

**探测目标必须可配置**，并支持"多目标取多数"策略（3 个目标中 ≥2 个成功才算成功），避免某个探测站自身故障导致全池误判为不可用——这是代理池最容易踩的坑。

#### FR-307 探测调度器的并发控制

几万级探测的工程要点：

- **全局信号量**限制在途探测并发（默认 2000，可配），防止探测流量把网卡/conntrack 打满，影响业务转发
- **打散执行**：不能整点齐刷刷全量探测。用 `hash(node_id) % 60` 把节点均匀打散到 60 秒的各个 tick 上，削峰
- **探测与转发分离资源**：探测任务跑在独立的 tokio runtime（或独立进程），设置更低的调度优先级，**业务流量永远优先**
- **超时必须严格**：L0 超时 3s，L1 超时 8s，L2 超时 15s。跨境代理慢是常态，但超时设太长会导致在途探测堆积
- **分布式部署时必须选主**：探测调度器只能有一个 leader 实例（Redis 分布式锁 / etcd lease），否则 N 个实例重复探测 = N 倍流量成本

---

### 4.4 多协议混转（FR-400）—— 对应原始需求"多种协议混转"

#### FR-401 协议支持矩阵

借鉴 gost 的**双层解耦**思想：南向 handler 与北向 connector 完全独立，任意组合。

**南向（爬虫 → 中转站）**

| 协议 | 优先级 | 说明 |
|---|---|---|
| HTTP CONNECT（HTTPS 隧道） | **P0** | 爬虫访问 HTTPS 站点的主要方式，占比最高 |
| HTTP 普通转发（absolute-URI） | **P0** | 爬虫访问 HTTP 站点 |
| SOCKS5（CONNECT，含用户名密码认证 RFC1929） | **P0** | 通用性最好 |
| SOCKS5 UDP ASSOCIATE | P2 | 爬虫场景极少用到，**【待确认】** 是否需要 |
| SOCKS4 / SOCKS4a | P2 | 老旧协议，按需 |
| HTTPS 代理（南向 TLS 加密） | P1 | 内网环境可先不加密，跨机房部署时需要 |

**北向（中转站 → 上游代理）**

| 协议 | 优先级 | 说明 |
|---|---|---|
| HTTP 代理（CONNECT + `Proxy-Authorization: Basic`） | **P0** | 供应商最常见 |
| HTTPS 代理（HTTP 代理 over TLS） | P1 | 部分高端供应商提供 |
| SOCKS5（RFC1928 + RFC1929 认证） | **P0** | 供应商次常见 |
| SOCKS4 / SOCKS4a | P2 | 少见 |
| direct（不走代理，直连） | P1 | 用于对比基线测试与内网直连白名单 |

**混转矩阵**（✅ = P0 必须支持）

| 南向 ↓ / 北向 → | HTTP 上游 | SOCKS5 上游 | HTTPS 上游 | direct |
|---|---|---|---|---|
| HTTP CONNECT | ✅ | ✅ | P1 | P1 |
| HTTP 普通 | ✅ | ✅ | P1 | P1 |
| SOCKS5 | ✅ | ✅ | P1 | P1 |

#### FR-402 关键转换逻辑（实现要点）

这部分容易写错，明确规定：

**① 南向 SOCKS5 → 北向 HTTP 上游**
```
客户端 SOCKS5 CONNECT example.com:443
  → 中转站向上游发送：
      CONNECT example.com:443 HTTP/1.1
      Host: example.com:443
      Proxy-Authorization: Basic base64(user:pass)
      Proxy-Connection: Keep-Alive
  → 上游返回 200 Connection Established
  → 中转站向客户端回 SOCKS5 成功响应 (REP=0x00)
  → 此后双向裸字节转发（tokio::io::copy_bidirectional）
```
> ⚠️ 注意：SOCKS5 请求中的目标可能是**域名**（ATYP=0x03）。**必须原样透传域名给上游代理，绝不能在中转站本地做 DNS 解析**。否则出口 IP 与 DNS 解析出口不一致，会导致 CDN 调度错误、地域内容不匹配，且泄露中转站的 DNS 特征。

**② 南向 HTTP CONNECT → 北向 SOCKS5 上游**
```
客户端 CONNECT example.com:443 HTTP/1.1
  → 中转站执行 SOCKS5 握手：
      [VER=05, NMETHODS=1, METHODS=02]        (用户名密码认证)
      [VER=01, ULEN, UNAME, PLEN, PASSWD]
      [VER=05, CMD=01(CONNECT), RSV=00, ATYP=03(域名), DOMAIN, PORT]
  → 上游返回 REP=0x00
  → 中转站向客户端回 HTTP/1.1 200 Connection Established\r\n\r\n
  → 双向裸转发
```

**③ 南向 HTTP 普通请求 → 北向 HTTP 上游**
```
客户端 GET http://example.com/path HTTP/1.1
  → 剥离所有 hop-by-hop 头（Proxy-Authorization、Proxy-Connection、
     Connection 及其列出的头、Keep-Alive、TE、Trailer、
     Transfer-Encoding、Upgrade）
  → 换上上游的 Proxy-Authorization
  → 以 absolute-URI 形式转发给上游
```
> ⚠️ hop-by-hop 头的正确剥离是 HTTP 代理最常见的 bug 来源。**必须严格按 RFC 7230 §6.1 处理**，尤其是 `Connection` 头中列举的自定义头也要一并剥离。

**④ 通用规则**
- 隧道建立后一律使用 `tokio::io::copy_bidirectional`，**不解析、不缓存、不修改任何应用层内容**（既是性能要求，也是合规要求——中转站不窥探业务数据）
- 上游连接失败时，按 selector 策略**自动重试下一个节点**（重试次数默认 2，可配）。仅在**隧道尚未建立**时可以重试；隧道已建立后失败只能返回错误给客户端
- 所有连接必须设置 `TCP_NODELAY`（爬虫多为小请求，Nagle 算法会引入 40ms 延迟）

---

### 4.5 出口选择与路由（FR-500）—— 对应决策 D1

#### FR-501 统一入口 + 自动轮换（主模式）

爬虫端配置**一个固定地址**，永不变更：

```python
# 爬虫端唯一需要的配置
proxies = {
    "http":  "http://spider_a:SECRET@10.0.0.5:8080",
    "https": "http://spider_a:SECRET@10.0.0.5:8080",
}
requests.get("https://target.com", proxies=proxies)
```

每次新建连接时，中转站从健康池中按策略选一个出口。

#### FR-502 选择策略（借鉴 gost selector）

| 策略 | 标识 | 说明 | 适用场景 |
|---|---|---|---|
| 轮询 | `round` | 依次轮转（`AtomicUsize` 递增取模） | **默认**，出口使用最均衡 |
| 随机 | `rand` | 均匀随机 | 无状态，实现最简单 |
| 加权随机 | `weighted` | 按节点 `weight` 加权（weight 由评分动态计算） | **推荐生产默认**，好 IP 多用，差 IP 少用 |
| 最低延迟 | `lowlat` | 从 `t_total` EWMA 最低的 Top-K（K=20）中随机选一个 | 对延迟敏感的业务；**必须从 Top-K 随机而非固定选最优**，否则最快的节点被打爆 |
| 会话粘性 | `sticky` | 由客户端指定 session key，TTL 内固定同一出口 | 需要登录态/多步流程的爬虫 |
| 目标哈希 | `hash` | 按目标域名哈希 | 同一站点固定出口，降低目标站看到的 IP 波动 |
| 最少连接 | `leastconn` | 选当前活跃连接数最少的 | 长连接业务 |

**熔断参数**（完全对齐 gost 语义）：

| 参数 | 默认值 | 说明 |
|---|---|---|
| `max_fails` | 3 | 失败次数超过此值标记为失败状态 |
| `fail_timeout` | 30s | 失败状态持续时长，超时后重新参与选择（半开） |
| `backup` | false | 备用节点，仅当所有非备用节点都失败时才参与选择 |
| `weight` | 由评分算出 | 加权策略下的权重 |

#### FR-503 手动选择（辅模式）—— 用户名指令语法

借鉴 PolyProxy（`username = 上游名称`）和 sk5（`rotation` vs 具体标识）的做法，业界标准（BrightData、Oxylabs 同款）。

**语法**：在代理认证用户名中以 `-` 分隔追加指令

```
基础用户名-指令1_值1-指令2_值2
```

| 指令 | 示例 | 效果 |
|---|---|---|
| （无指令） | `spider_a` | 默认策略自动轮换 |
| `node` | `spider_a-node_38271` | **精确指定**某个上游节点 ID |
| `ip` | `spider_a-ip_1.2.3.4` | 指定出口 IP（同 IP 多端口时取任一健康的） |
| `sess` | `spider_a-sess_abc123` | 会话粘性，同 sess 值固定同一出口 |
| `ttl` | `spider_a-sess_abc123-ttl_600` | 粘性有效期 600 秒（默认 300s，上限 3600s） |
| `pool` | `spider_a-pool_us` | 限定在某个子池（按 tag/country/vendor 划分） |
| `country` | `spider_a-country_us` | 限定出口国家 |
| `vendor` | `spider_a-vendor_abc` | 限定供应商 |
| `strategy` | `spider_a-strategy_lowlat` | 覆盖默认选择策略 |
| `retry` | `spider_a-retry_5` | 覆盖默认重试次数 |

**组合示例**
```bash
# 自动轮换
curl -x "http://spider_a:PWD@10.0.0.5:8080" https://ifconfig.me

# 精确指定节点 38271
curl -x "http://spider_a-node_38271:PWD@10.0.0.5:8080" https://ifconfig.me

# 美国出口 + 会话粘性 10 分钟
curl -x "http://spider_a-country_us-sess_task001-ttl_600:PWD@10.0.0.5:8080" https://ifconfig.me

# SOCKS5 接入 + 最低延迟策略
curl --socks5-hostname "spider_a-strategy_lowlat:PWD@10.0.0.5:1080" https://ifconfig.me
```

> ⚠️ 注意 `--socks5-hostname` 而非 `--socks5`：前者把域名交给代理解析（正确），后者在本地解析（错误，见 FR-402 的 DNS 说明）。

**多端口快捷方式**（可选，P1）：为常用策略各开一个端口，方便不支持复杂用户名的老客户端

| 端口 | 协议 | 策略 |
|---|---|---|
| 8080 | HTTP | 加权随机（默认） |
| 8081 | HTTP | 最低延迟 |
| 8082 | HTTP | 会话粘性（按客户端源 IP 自动分配 session） |
| 1080 | SOCKS5 | 加权随机 |
| 1081 | SOCKS5 | 最低延迟 |

#### FR-504 节点评分模型

综合 Xproxypool 的加减分思路与延迟因素：

```
score = 100 × ( w_succ × 成功率  +  w_lat × 延迟得分  +  w_life × 剩余寿命得分 )

  成功率     = 滑动窗口(最近100次) 成功数 / 总数
  延迟得分   = clamp(1 - (t_total_ewma - t_min) / (t_max - t_min), 0, 1)
  剩余寿命   = clamp((expire_at - now) / total_ttl, 0, 1)

  默认权重：w_succ = 0.5, w_lat = 0.35, w_life = 0.15
```

- `weight`（加权随机用）= `max(1, round(score))`
- `score < 20` 自动降级为 `DEGRADED`
- `score < 5` 自动进 `DEAD`
- 权重与阈值全部可在 Web UI 调整，**不硬编码**

---

### 4.6 客户端接入与认证（FR-600）

| 需求 | 说明 |
|---|---|
| FR-601 | **强制认证**：南向必须启用用户名密码认证，禁止匿名接入（sk5 的做法） |
| FR-602 | **凭据即业务方**：每个爬虫业务分配独立凭据（`spider_a` / `spider_b`），用于配额、隔离、审计溯源 |
| FR-603 | **源 IP 白名单**：只允许内网网段接入（如 `10.0.0.0/8`、`192.168.0.0/16`），双重保险 |
| FR-604 | **配额与限流**（借鉴 gost limiter）：每凭据可配 ① 最大并发连接数 ② 每秒新建连接数 ③ 日流量上限 ④ 可用子池范围 |
| FR-605 | **目标域名管控**（借鉴 gost bypass）：**【待确认】** 是否需要目标域名白名单。对"已获取许可的爬虫"场景，建议**启用白名单模式**——只有登记过的目标域名才允许通过，这是"许可范围内使用"最有力的技术保证 |
| FR-606 | **凭据轮换**：支持在线签发/吊销凭据，吊销后存量连接在 grace period 内断开 |

---

### 4.7 Web 管理界面（FR-700）—— 对应决策 D4

| 页面 | 优先级 | 内容 |
|---|---|---|
| **总览看板** | P0 | 池容量（总数/健康/降级/熔断/待验证/即将过期）、实时 QPS、活跃连接数、上下行带宽、24h 可用率曲线、延迟 P50/P95/P99 曲线、Top 失败原因 |
| **节点列表** | P0 | 表格：IP、端口、协议、国家、供应商、状态、评分、`t_total` EWMA、成功率、活跃连接数、剩余有效期、标签。支持多维筛选、排序、分页（几万行必须**服务端分页 + 虚拟滚动**） |
| **节点详情** | P0 | 单节点的探测历史时序图（4 段耗时分解）、成功/失败事件流、当前活跃连接、被哪些业务使用 |
| **批量导入** | P0 | 粘贴框 / 文件上传 / 解析预览（高亮错误行）/ 导入结果报告 |
| **批量操作** | P0 | 多选 → 启用/禁用/删除/立即测活/延长有效期/打标签 |
| **实时连接监控** | P1 | 借鉴 PolyProxy：连接 ID、客户端凭据、源 IP、目标 host、出口节点、上下行字节、开始时间、持续时长；支持按任意列筛选、手动断开单个/全部；1s 自动刷新 |
| **客户端凭据管理** | P0 | 凭据 CRUD、配额配置、可用子池配置、目标域名白名单、当前用量 |
| **策略配置** | P1 | 探测层级频率、超时、评分权重、熔断阈值、选择策略、TTL 默认值 —— **全部支持热更新，不重启生效**（借鉴 gost 动态配置 API） |
| **审计日志查询** | P1 | 按时间/凭据/出口 IP/目标域名多维检索，支持导出 |
| **供应商管理** | P2 | 供应商列表、各供应商 IP 数量、可用率对比、流量消耗、成本核算 —— **用于评估该续费哪家** |

**前端技术栈【待确认】**：
- 选项 A：React + Vite + TS + Tailwind（与你 aigen-panel 一致）
- 选项 B：Vue3 + Element Plus（与号池管理中心 Ruoyi-Vue3 一致，可直接复用组件与权限体系）

---

### 4.8 可观测性（FR-800）

| 项 | 说明 |
|---|---|
| FR-801 **Prometheus 指标** | 参考 socks5d 的 metrics 设计并扩展：<br>`iprelay_nodes_total{state}` 各状态节点数<br>`iprelay_active_connections{credential,node}` 活跃连接<br>`iprelay_connections_total{credential,result}` 累计连接数<br>`iprelay_bytes_transferred{direction,credential}` 流量<br>`iprelay_probe_duration_seconds{level,phase}` 探测耗时直方图（phase = tcp/auth/ttfb/total）<br>`iprelay_probe_total{level,result}` 探测结果<br>`iprelay_upstream_errors_total{node,reason}` 上游失败原因<br>`iprelay_node_drained_connections_total` **过期强断连接数**（关键健康指标） |
| FR-802 **结构化日志** | `tracing` + JSON 格式 + 按日轮转（socks5d 同款）。每条连接记录 trace_id 贯穿南北向 |
| FR-803 **告警** | 健康节点数 < 阈值、池可用率 < 80%、探测失败率突增、某供应商全量掉线、强断连接数突增、探测流量超预算 |
| FR-804 **tokio-console** | 开发/压测环境接入，用于诊断任务堆积与调度问题 |

---

### 4.9 合规与审计（FR-900）

针对"公司内部已获取许可的爬虫"这一定位，合规能力是**一等需求**，不是附加项。

| 需求 | 说明 |
|---|---|
| FR-901 **全量访问审计** | 每条连接落审计日志：时间戳、业务凭据、客户端源 IP、目标 host:port、选中的出口节点 ID 与出口 IP、上下行字节、耗时、结果码。**留存期【待确认】，建议 ≥180 天** |
| FR-902 **不记录报文内容** | 只记录元数据，**绝不落盘任何请求/响应 body**。既是隐私保护，也避免中转站成为敏感数据汇聚点 |
| FR-903 **许可范围绑定** | 每个凭据关联一份"授权清单"（允许的目标域名列表 + 授权文件编号 + 授权有效期）。超出清单的请求默认拒绝并告警（对应 FR-605） |
| FR-904 **操作审计** | 管理端所有写操作（导入、删除、禁用、改配额、改策略）留操作人、时间、变更前后值 |
| FR-905 **数据安全** | 上游代理的 `password` 字段在数据库中**加密存储**（AES-GCM，密钥从环境变量/KMS 读取，不入库不入代码）；Web UI 与 API 返回时默认脱敏 |
| FR-906 **内网隔离** | 服务仅监听内网网卡，不做任何公网暴露；管理端接入需二次认证 |

---

## 5. 非功能需求

| 类别 | 指标 | 目标值 |
|---|---|---|
| **容量** | 上游节点数 | 支撑 50,000（设计上限 100,000） |
| | 并发连接数 | ≥ 20,000（南北向合计 ≥ 40,000 socket） |
| | 新建连接速率 | ≥ 2,000 conn/s |
| **性能** | 中转站引入的额外延迟 | P99 < 5 ms（不含上游代理与目标站延迟） |
| | 单连接内存开销 | < 32 KB（tokio 任务 + 双向缓冲区） |
| | 全量节点选择耗时 | < 50 μs（内存快照 + 无锁读） |
| **可用性** | 服务可用性 | 99.9%（内网） |
| | 配置变更 | 热更新，不断连、不重启 |
| | 升级 | 支持优雅重启（listen fd 传递或 SO_REUSEPORT 双实例切换） |
| **资源** | 内存 | 20,000 并发连接下 < 4 GB |
| | CPU | 满负载 < 8 core |
| **可维护性** | 部署 | 单二进制 + 配置文件，或 Docker 单镜像 |
| | 依赖 | 仅 Redis（必需）+ PostgreSQL/MySQL（持久化） |

---

## 6. 技术架构方案（Rust）

### 6.1 整体架构：控制面 / 数据面分离

```
┌───────────────────────────────────────────────────────────────────┐
│                        控制面 Control Plane                        │
│  ┌─────────────┐ ┌──────────────┐ ┌──────────┐ ┌───────────────┐  │
│  │ 探测调度器   │ │ 生命周期管理  │ │ 评分引擎  │ │ 管理 API/UI   │  │
│  │ (leader选主) │ │ (过期/下线)   │ │          │ │ (axum)        │  │
│  └──────┬──────┘ └──────┬───────┘ └────┬─────┘ └───────┬───────┘  │
└─────────┼───────────────┼──────────────┼───────────────┼──────────┘
          │               │              │               │
          ▼               ▼              ▼               ▼
    ┌─────────────────────────────────────────────────────────┐
    │   Redis (热状态: 节点快照/健康/会话粘性/配额/选主锁)      │
    │   PostgreSQL (冷数据: 节点档案/审计日志/统计/凭据)        │
    └─────────────────────────────────────────────────────────┘
          ▲                                          ▲
          │  订阅节点变更 (Redis Pub/Sub)             │  异步写审计
          │                                          │
┌─────────┼──────────────────────────────────────────┼──────────────┐
│         │            数据面 Data Plane (可水平扩展) │                │
│  ┌──────┴──────────────────────────────────────────┴───────────┐  │
│  │  ArcSwap<RoutingTable>  ← 无锁读快照，秒级整体替换           │  │
│  └──────┬──────────────────────────────────┬────────────────────┘ │
│         │                                  │                       │
│  ┌──────▼───────┐  ┌──────────────┐  ┌────▼─────────────────────┐ │
│  │ 南向 Listener │→ │  Selector    │→ │ 北向 Connector           │ │
│  │ http / socks5 │  │ round/rand/  │  │ http-connect / socks5 /  │ │
│  │ (hyper /      │  │ weighted/    │  │ direct                   │ │
│  │  fast-socks5) │  │ sticky/hash  │  │ (tokio-socks / 自研)      │ │
│  └───────────────┘  └──────────────┘  └──────────────────────────┘ │
│                        copy_bidirectional 裸转发                    │
└─────────────────────────────────────────────────────────────────────┘
     ▲                                                    │
     │ 爬虫客户端 (统一入口 10.0.0.5:8080 / :1080)         ▼ 上游代理 (几万个)
```

**为什么必须分离**：

1. 探测调度器在几万节点下是持续的 CPU + 网络负载，与业务转发抢资源 → 隔离
2. 数据面需要水平扩展（多实例），但探测**只能有一个 leader 执行**，否则 N 倍探测流量成本
3. 数据面可以做到近乎无状态，扩缩容简单

### 6.2 Rust 技术选型

| 层次 | crate | 版本 | 选型理由 |
|---|---|---|---|
| 异步运行时 | `tokio` (multi_thread) | 1.x | 唯一选择。Task ≈ 2KB 栈 vs 线程 1MB，几万连接的前提 |
| 南向 SOCKS5 | `fast-socks5` | 0.10+ | **已被 mutsuki、sk5 两个项目生产验证**，不要手撸 RFC1928 |
| 南向 HTTP | `hyper` 1.x + `hyper-util` | 1.x | CONNECT 走 `hyper::upgrade::on()` 拿到裸流 |
| 北向 SOCKS5 客户端 | `tokio-socks` | 0.5+ | 成熟，支持 RFC1929 认证与域名透传 |
| 北向 HTTP CONNECT | **自研**（~80 行） | — | 逻辑极简（发 CONNECT + 读 200），引第三方 client 反而带来连接池语义冲突 |
| 管理 API | `axum` | 0.8 | 与 tokio/hyper 同生态，无额外运行时 |
| TLS | `rustls` + `tokio-rustls` | — | 纯 Rust，无 OpenSSL 依赖，交叉编译友好 |
| 无锁路由表 | `arc-swap` | 1.x | **关键**：`ArcSwap<RoutingTable>` 读路径零锁零竞争，控制面整体替换快照 |
| 并发映射 | `dashmap` | 6.x | 活跃连接表、会话粘性表 |
| Redis | `redis` + `deadpool-redis` | — | 连接池 |
| 关系库 | `sqlx` (PostgreSQL) | 0.8 | 编译期 SQL 校验，异步原生 |
| 指标 | `metrics` + `metrics-exporter-prometheus` | — | |
| 日志 | `tracing` + `tracing-subscriber` + `tracing-appender` | — | JSON 结构化 + 按日轮转（socks5d 同款） |
| 配置 | `serde` + `figment` | — | 文件 + 环境变量 + 热重载 |
| 定时任务 | `tokio-cron-scheduler` 或自研 tick wheel | — | 几万节点建议**自研时间轮**，通用 cron 库在几万任务下开销大 |
| 加密 | `aes-gcm` + `argon2` | — | 上游密码加密存储 / 客户端凭据哈希 |
| CLI | `clap` | 4.x | |

**release profile**（mutsuki 同款）：
```toml
[profile.release]
lto = true
codegen-units = 1
panic = "abort"
opt-level = 3
```

### 6.3 crate 模块划分（workspace）

```
iprelay/
├── Cargo.toml                  # workspace
├── crates/
│   ├── iprelay-core/           # 共享类型：Node, NodeState, Credential, Protocol, Score
│   ├── iprelay-proto/          # 协议层：南向 handler + 北向 connector（gost 双层解耦）
│   │   ├── inbound/            #   http.rs, socks5.rs, socks4.rs
│   │   └── outbound/           #   http_connect.rs, socks5.rs, direct.rs
│   ├── iprelay-selector/       # 选择器：round/rand/weighted/lowlat/sticky/hash/leastconn + 熔断
│   ├── iprelay-pool/           # 路由表快照、ArcSwap 管理、Redis 同步、状态机
│   ├── iprelay-probe/          # 分级探测器 L0/L1/L2、时间轮调度、并发信号量、自适应频率
│   ├── iprelay-store/          # sqlx 仓储层 + Redis 客户端封装
│   ├── iprelay-api/            # axum 管理 API + 鉴权
│   ├── iprelay-dataplane/      # bin: 数据面进程
│   └── iprelay-controlplane/   # bin: 控制面进程
└── web/                        # 前端（React 或 Vue，见 FR-700）
```

### 6.4 几万级规模的关键工程决策

| 问题 | 方案 | 依据 |
|---|---|---|
| **路由表如何存放** | 全量常驻内存。50,000 节点 × ~200 B ≈ **10 MB**，完全无压力。用 `ArcSwap<Arc<RoutingTable>>`，控制面每 1-5s 生成新快照整体替换，数据面读路径**零锁** | 加锁的 HashMap 在 2000 conn/s 下会成为竞争热点 |
| **加权随机怎么做到 O(1)** | 构建快照时预计算 **Alias Method（别名表）**，选择时 O(1)。或前缀和 + 二分 O(log N) | 每次遍历 50,000 节点算权重是不可接受的 |
| **文件描述符** | `ulimit -n` 提至 **200,000**（`/etc/security/limits.conf` 硬软限一起改）。20,000 并发 × 2（南北向）= 40,000 fd，留足冗余 | C100k 实践：默认 1024 在 1024 连接时就崩 |
| **本地端口耗尽** | `net.ipv4.ip_local_port_range = 1024 65535`。**本项目风险较低**——上游是几万个不同的 `IP:PORT`，四元组天然分散，不像连单一后端那样容易耗尽 | 单目标场景 30,000 连接就会撞墙 |
| **TIME_WAIT 堆积** | `net.ipv4.tcp_tw_reuse = 1`、`tcp_fin_timeout = 30`。爬虫短连接会产生海量 TIME_WAIT | 实践中开启后端口复用速度翻倍 |
| **conntrack 表** | 若链路上有 iptables/NAT：`nf_conntrack_max = 1048576`，`nf_conntrack_buckets = 262144`。**或直接不加载 conntrack 模块** | 几万并发极易打满默认 65536 的 conntrack 表 |
| **其他内核参数** | `net.core.somaxconn = 65535`、`tcp_max_syn_backlog = 65535`、`net.core.rmem_max/wmem_max` 调大 | 参数不调，OS 会在流量到达应用前就丢包 |
| **日志开销** | **生产环境只在「连接建立 / 异常断开 / 超时」三处打点**，其余降到 debug 级并默认关闭 | 实测 info 级全量日志可使 QPS 掉 60% |
| **探测与转发资源隔离** | 探测跑独立 tokio runtime（或独立进程），全局 Semaphore 限并发 2000 | 探测是常驻 1500 并发的持续负载 |
| **水平扩展** | 数据面无状态化：会话粘性映射（`sess_key → node_id`）存 Redis，任意实例可服务任意请求。前置 L4 LB（LVS/HAProxy）轮询即可 | |
| **探测选主** | Redis 分布式锁（`SET NX PX` + 续租）或 etcd lease。**只有 leader 执行探测** | N 个实例重复探测 = N 倍代理流量费 |

### 6.5 部署拓扑

| 环境 | 拓扑 |
|---|---|
| **开发** | 单进程（控制面 + 数据面合并，`--all-in-one`）+ Docker Redis + Docker PG |
| **生产** | 控制面 ×2（主备，Redis 锁选主）<br>数据面 ×N（N ≥ 2，L4 LB 轮询，按并发量扩）<br>Redis 主从 / Sentinel<br>PostgreSQL 主从 |

---

## 7. 数据模型

### 7.1 PostgreSQL 主要表

```sql
-- 上游节点档案
CREATE TABLE upstream_node (
    id              BIGSERIAL PRIMARY KEY,
    host            VARCHAR(255) NOT NULL,
    port            INT          NOT NULL,
    username        VARCHAR(128),
    password_enc    BYTEA,                       -- AES-GCM 加密存储 (FR-905)
    protocol        VARCHAR(16)  NOT NULL DEFAULT 'auto',  -- http/https/socks5/socks4/auto
    protocol_fixed  BOOLEAN      NOT NULL DEFAULT FALSE,   -- auto 探测后是否已固化
    country         CHAR(2),                     -- L2 探测自动回填
    region          VARCHAR(64),
    vendor          VARCHAR(64)  NOT NULL DEFAULT 'unknown',
    tags            TEXT[]       NOT NULL DEFAULT '{}',
    state           VARCHAR(16)  NOT NULL DEFAULT 'PENDING',
    score           SMALLINT     NOT NULL DEFAULT 50,
    weight          SMALLINT     NOT NULL DEFAULT 1,
    is_backup       BOOLEAN      NOT NULL DEFAULT FALSE,
    -- 探测统计
    t_tcp_ewma_ms      INT,
    t_auth_ewma_ms     INT,
    t_ttfb_ewma_ms     INT,
    t_total_ewma_ms    INT,
    t_total_p95_ms     INT,
    probe_success_cnt  BIGINT NOT NULL DEFAULT 0,
    probe_fail_cnt     BIGINT NOT NULL DEFAULT 0,
    consecutive_fails  SMALLINT NOT NULL DEFAULT 0,
    real_exit_ip       INET,                     -- L2 探测到的真实出口 IP
    ip_mismatch        BOOLEAN NOT NULL DEFAULT FALSE,  -- 真实出口≠声明 IP
    last_probe_at      TIMESTAMPTZ,
    last_success_at    TIMESTAMPTZ,
    -- 生命周期
    imported_at     TIMESTAMPTZ  NOT NULL DEFAULT now(),
    expire_at       TIMESTAMPTZ  NOT NULL,       -- 默认 imported_at + 24h (FR-202)
    drain_start_at  TIMESTAMPTZ,
    removed_at      TIMESTAMPTZ,
    UNIQUE (host, port, username)                -- 去重键 (FR-103)
);
CREATE INDEX idx_node_state_score ON upstream_node(state, score DESC) WHERE removed_at IS NULL;
CREATE INDEX idx_node_expire      ON upstream_node(expire_at)         WHERE removed_at IS NULL;
CREATE INDEX idx_node_country     ON upstream_node(country, state);
CREATE INDEX idx_node_vendor      ON upstream_node(vendor, state);

-- 客户端凭据（业务方）
CREATE TABLE client_credential (
    id                  BIGSERIAL PRIMARY KEY,
    username            VARCHAR(64) UNIQUE NOT NULL,
    password_hash       VARCHAR(255) NOT NULL,       -- argon2
    business_name       VARCHAR(128) NOT NULL,
    owner               VARCHAR(64),
    -- 配额 (FR-604)
    max_connections     INT    NOT NULL DEFAULT 1000,
    max_conn_rate       INT    NOT NULL DEFAULT 100,   -- conn/s
    daily_traffic_limit BIGINT,                        -- bytes
    -- 范围限制
    allowed_pools       TEXT[] NOT NULL DEFAULT '{}',
    allowed_countries   TEXT[] NOT NULL DEFAULT '{}',
    allowed_src_cidrs   CIDR[] NOT NULL DEFAULT '{}',
    -- 合规 (FR-903)
    allowed_domains     TEXT[] NOT NULL DEFAULT '{}',  -- 空=不限制；建议强制填写
    license_no          VARCHAR(128),                  -- 授权文件编号
    license_expire_at   TIMESTAMPTZ,
    enabled             BOOLEAN NOT NULL DEFAULT TRUE,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- 探测事件（时序，按天分区）
CREATE TABLE probe_event (
    id          BIGSERIAL,
    node_id     BIGINT      NOT NULL,
    level       SMALLINT    NOT NULL,   -- 0=L0, 1=L1, 2=L2
    success     BOOLEAN     NOT NULL,
    t_tcp_ms    INT, t_auth_ms INT, t_ttfb_ms INT, t_total_ms INT,
    err_kind    VARCHAR(32),            -- timeout/refused/auth_failed/tls_error/proto_error/...
    exit_ip     INET,
    probed_at   TIMESTAMPTZ NOT NULL DEFAULT now()
) PARTITION BY RANGE (probed_at);

-- 访问审计（FR-901，按天分区，保留 ≥180 天）
CREATE TABLE access_audit (
    id             BIGSERIAL,
    trace_id       UUID        NOT NULL,
    credential     VARCHAR(64) NOT NULL,
    client_ip      INET        NOT NULL,
    target_host    VARCHAR(255) NOT NULL,
    target_port    INT         NOT NULL,
    node_id        BIGINT,
    exit_ip        INET,
    inbound_proto  VARCHAR(16),
    outbound_proto VARCHAR(16),
    bytes_up       BIGINT,
    bytes_down     BIGINT,
    duration_ms    INT,
    result         VARCHAR(32),        -- ok/upstream_fail/denied_domain/quota_exceeded/...
    started_at     TIMESTAMPTZ NOT NULL,
    ended_at       TIMESTAMPTZ
) PARTITION BY RANGE (started_at);
```

> **审计表写入必须异步批量**：几万并发下同步写库会成为瓶颈。走 `mpsc` channel → 批量攒 1000 条或 500ms → `COPY` 批量入库。

### 7.2 Redis Key 设计

| Key | 类型 | 说明 | TTL |
|---|---|---|---|
| `ipr:snapshot:version` | String | 路由表快照版本号，数据面据此判断是否需要拉新 | — |
| `ipr:snapshot:data` | String (bincode/msgpack) | 序列化的路由表快照 | — |
| `ipr:node:{id}:rt` | Hash | 节点实时状态（state / score / active_conns / last_success） | — |
| `ipr:expire:zset` | ZSet | `score = expire_at 时间戳`，`ZRANGEBYSCORE` 高效取到期节点 | — |
| `ipr:probe:zset:l0` / `l1` / `l2` | ZSet | 各层级探测计划，`score = next_probe_at` | — |
| `ipr:sticky:{cred}:{sess}` | String → node_id | 会话粘性映射 | 按 `ttl` 参数 |
| `ipr:quota:{cred}:conn` | String (计数) | 当前并发连接数 | — |
| `ipr:quota:{cred}:rate` | String (计数) | 每秒新建连接数，滑动窗口 | 2s |
| `ipr:quota:{cred}:traffic:{date}` | String (计数) | 当日流量 | 48h |
| `ipr:lock:prober` | String | 探测调度器选主锁（`SET NX PX 15000` + 5s 续租） | 15s |
| `ipr:events` | Pub/Sub | 节点变更事件广播，数据面订阅后触发快照刷新 | — |

---

## 8. API 设计（管理面，`/api/v1`）

| 方法 | 路径 | 说明 |
|---|---|---|
| `POST` | `/nodes/batch` | 批量导入（支持 text/plain 原始文本 与 application/json） |
| `GET` | `/nodes` | 分页查询，支持 `state` / `country` / `vendor` / `tag` / `score_min` / `latency_max` / `q` 筛选 |
| `GET` | `/nodes/{id}` | 节点详情（含探测历史） |
| `PATCH` | `/nodes/{id}` | 修改（启禁用、标签、权重、备用标记、延长有效期） |
| `DELETE` | `/nodes/{id}` | 删除（走优雅下线） |
| `POST` | `/nodes/{id}/probe` | 立即触发一次指定层级探测 |
| `POST` | `/nodes/bulk-action` | 批量操作（enable/disable/delete/probe/tag/extend） |
| `GET` | `/pool/stats` | 池统计（各状态计数、可用率、延迟分位、按国家/供应商聚合） |
| `GET` | `/connections` | 实时活跃连接列表（支持筛选） |
| `DELETE` | `/connections/{id}` | 断开指定连接 |
| `GET`/`POST`/`PATCH`/`DELETE` | `/credentials[/{id}]` | 客户端凭据 CRUD |
| `GET`/`PUT` | `/config` | 策略配置读取/热更新（探测频率、超时、评分权重、熔断阈值） |
| `GET` | `/audit` | 审计日志查询 |
| `GET` | `/metrics` | Prometheus 指标（独立端口） |
| `GET` | `/healthz` `/readyz` | 存活/就绪探针 |

**兼容层（P1，可选）**：保留一组 proxy_pool 风格的极简接口，方便存量脚本迁移
`GET /get` · `GET /pop` · `GET /all` · `GET /count` · `GET /delete?proxy=`

---

## 9. 关键风险与决策清单

| # | 风险/问题 | 影响 | 建议对策 | 状态 |
|---|---|---|---|---|
| R1 | **1min 全量 HTTPS 测活的流量成本**（3 万 IP ≈ 7.8 TB/月） | 🔴 极高，可能月增数千美元且触发供应商风控 | 采用 FR-302 分级探测 + FR-304 被动健康，降至 ~12% | **【需拍板】** |
| R2 | **过期强断导致爬虫任务失败** | 🔴 高，每天固定时段大批任务中断 | FR-203 优雅下线（临期停分配 + grace 排空） | 已设计 |
| R3 | **DNS 解析位置错误** | 🟠 中高，出口 IP 与 DNS 出口不一致导致 CDN 调度错乱、地域内容错误 | FR-402：域名一律透传上游解析，中转站绝不本地解析 | 已明确 |
| R4 | **分布式部署重复探测** | 🔴 高，N 倍流量成本 | Redis 选主，只有 leader 执行探测 | 已设计 |
| R5 | **探测目标站自身故障导致全池误判** | 🟠 中高，可能瞬间把全池判死 | FR-306 多目标交叉验证（3 选 2）+ 全池失败率突增时**熔断探测器本身**而非熔断节点 | **【需补充设计】** |
| R6 | **Rust 团队能力储备** | 🟠 中，Rust 学习曲线陡峭，异步生命周期是主要门槛 | ① 协议层全部用成熟 crate 不手撸<br>② P0 先做单进程 all-in-one 跑通<br>③ **【待确认】团队 Rust 经验如何？** | **【需确认】** |
| R7 | **上游代理密码明文泄露** | 🟠 中高，代理凭据即金钱 | FR-905 AES-GCM 加密存储 + UI/API 脱敏 + 密钥走环境变量/KMS | 已设计 |
| R8 | **内核参数未调优** | 🟠 中高，1024 连接即崩 | 6.4 节参数清单，写入部署脚本并在启动时自检告警 | 已设计 |
| R9 | **供应商 IP 造假/透明代理** | 🟡 中，付了住宅代理的钱拿到机房 IP | L2 探测校验 `real_exit_ip` 与声明 IP，`ip_mismatch` 标记并在供应商看板暴露 | 已设计 |
| R10 | **合规边界** | 🟠 中高，"已获取许可"需要技术证据链 | FR-903 域名白名单绑定授权编号 + FR-901 全量审计 | **【需法务/合规确认留存期与白名单强制性】** |

---

## 10. 实施路线图

### P0 — 最小可用（目标：跑通端到端，单机 all-in-one）

| # | 任务 | 交付物 |
|---|---|---|
| P0-1 | workspace 骨架 + 配置 + 日志 + 指标基础设施 | 可启动的空壳二进制 |
| P0-2 | 导入解析器（多分隔符容错 + 扩展字段）+ PG 表结构 | `POST /nodes/batch` 可用 |
| P0-3 | 北向 connector：HTTP CONNECT + SOCKS5 | 单元测试覆盖 |
| P0-4 | 南向 listener：HTTP CONNECT + HTTP 普通 + SOCKS5 | 混转矩阵 3×2 全通 |
| P0-5 | 内存路由表 + ArcSwap 快照 + round/rand/weighted 选择器 + 熔断 | 压测 5,000 并发 |
| P0-6 | L0 + L1 探测器 + 时间轮调度 + 并发信号量 | 1,000 节点稳定探测 |
| P0-7 | 节点状态机 + 24h 过期 + 优雅下线 | 过期不断连验证 |
| P0-8 | 管理 API（nodes CRUD / stats / credentials） | OpenAPI 文档 |
| P0-9 | Web UI：总览看板 + 节点列表 + 批量导入 | 可用管理界面 |

### P1 — 生产就绪

| # | 任务 |
|---|---|
| P1-1 | L2 探测 + 出口 IP 校验 + 国家自动回填 |
| P1-2 | 被动健康检查 + 自适应探测频率 |
| P1-3 | 会话粘性 + 用户名指令语法全集（`node`/`sess`/`ttl`/`pool`/`country`/`strategy`） |
| P1-4 | 配额限流 + 目标域名白名单 + 审计日志 |
| P1-5 | 控制面/数据面拆分 + Redis 选主 + 水平扩展验证 |
| P1-6 | 实时连接监控页 + 策略热配置页 + 审计查询页 |
| P1-7 | Prometheus + Grafana 看板 + 告警规则 |
| P1-8 | 内核参数自检 + 部署脚本 + Docker 镜像 + 压测报告（20,000 并发） |

### P2 — 增强

| # | 任务 |
|---|---|
| P2-1 | 供应商 API 自动拉取（插件式 `VendorFetcher`） |
| P2-2 | 供应商质量对比看板与成本核算 |
| P2-3 | SOCKS5 UDP ASSOCIATE / SOCKS4 支持 |
| P2-4 | 南向 TLS（HTTPS 代理 / SOCKS5 over TLS） |
| P2-5 | 优雅重启（SO_REUSEPORT 零断连升级） |
| P2-6 | 与号池管理中心（Ruoyi）打通，共享权限体系 |

---

## 11. 待确认问题清单

| # | 问题 | 影响模块 |
|---|---|---|
| Q1 | **是否接受用分级探测替代 1min 全量 HTTPS 探测？**（关系到每月数千美元成本） | FR-301/302 |
| Q2 | 上游代理是按流量计费还是按 IP 数/时长计费？各供应商单价？ | 探测策略、成本模型 |
| Q3 | 重复导入同一节点时：更新还是跳过？历史统计保留还是清零？ | FR-103 |
| Q4 | 是否需要"临期自动续期"（调用供应商 API）？ | FR-202 |
| Q5 | 是否需要 L3 业务面探测（探目标站是否封禁该 IP）？ | FR-302 |
| Q6 | 是否需要 SOCKS5 UDP ASSOCIATE？ | FR-401 |
| Q7 | **目标域名白名单是否强制启用？**（对"许可范围"合规最关键） | FR-605/903 |
| Q8 | 审计日志留存期？（建议 ≥180 天） | FR-901 |
| Q9 | 前端选 React+Vite+TS+Tailwind 还是 Vue3+Element Plus（复用 Ruoyi）？ | FR-700 |
| Q10 | 团队 Rust 经验储备？是否需要在 P0 阶段安排技术预研/培训？ | R6 |
| Q11 | 部署环境：物理机 / 虚机 / K8s？出口带宽上限？ | 6.5 |
| Q12 | 是否需要与号池管理中心（`F:\HcWork`）共用权限与用户体系？ | P2-6 |
| Q13 | 预估并发峰值与日均请求量的真实数字？（本文档按 20,000 并发 / 2,000 conn/s 设计） | 非功能需求 |

---

## 附录 A：Linux 内核参数清单（部署必做）

```bash
# /etc/security/limits.conf
*  soft  nofile  200000
*  hard  nofile  200000

# /etc/sysctl.d/99-iprelay.conf
net.core.somaxconn              = 65535
net.core.netdev_max_backlog     = 65535
net.core.rmem_max               = 16777216
net.core.wmem_max               = 16777216
net.ipv4.tcp_max_syn_backlog    = 65535
net.ipv4.ip_local_port_range    = 1024 65535
net.ipv4.tcp_tw_reuse           = 1
net.ipv4.tcp_fin_timeout        = 30
net.ipv4.tcp_slow_start_after_idle = 0
# 若链路上有 conntrack
net.netfilter.nf_conntrack_max     = 1048576
net.netfilter.nf_conntrack_buckets = 262144
```

服务启动时应自检这些参数，不满足则输出 WARN 日志并在 Web UI 顶部横幅提示。

## 附录 B：参考资料

| 来源 | 用途 |
|---|---|
| https://gost.run/concepts/selector/ | selector 策略、maxFails/failTimeout/backup/weight 语义 |
| https://gost.run/tutorials/protocols/overview/ | 数据处理层与数据通道层解耦模型、协议清单 |
| https://github.com/jhao104/proxy_pool | 代理池生命周期、插件式 fetcher、极简 API 语义 |
| https://github.com/Samsepik9/PolyProxy | 上游池 + 用户名指定上游 + 实时连接看板 |
| https://github.com/yehx6/Xproxypool | 评分淘汰模型、三态生命周期、双池分流 |
| https://github.com/xutianyi1999/mutsuki | Rust: tokio+hyper+rustls+fast-socks5 组合验证 |
| https://github.com/fb0sh/socks5d | Rust: Semaphore 限连接、双超时、metrics、优雅关闭 |
| RFC 1928 / RFC 1929 | SOCKS5 协议与用户名密码认证 |
| RFC 7230 §6.1 | HTTP hop-by-hop 头处理规范 |
| ~~https://github.com/ipython/ipython~~ | ❌ 与本项目无关，见 §0.1 |

---

**文档结束｜等待评审意见后进入 P0 任务拆解**
