# iprelay

**高性能 IP 代理中继服务** — 将海量代理节点聚合成统一的 HTTP / SOCKS5 代理出口。

## 特性

- **节点池管理**：从文本 / Clash YAML 机场订阅批量导入代理节点，支持健康状态追踪、TTL 自动过期、故障自动摘除
- **智能探测**：分层探测（L0 TCP 握手 / L1 HTTP 204 / L2 HTTPS Trace），节省 90% 探测流量；被动模式实时响应故障
- **多协议支持**：HTTP CONNECT、SOCKS5、TLS 上游，支持用户名密码认证
- **流量优化**：加权轮询 / 最少负载 / 粘性哈希 等多种调度策略，EWMA 延迟评估
- **Web 管理界面**：零依赖前端，节点可视化管理、批量探测、策略热切换
- **生产就绪**：SQLite 零依赖启动，PostgreSQL 可切换；AES-GCM 凭据加密；结构化日志

## 架构

```
                    +-------------------------------------+
                    |       iprelay 管理面                 |
                    |   Web UI (axum + 静态资源)            |
                    |   REST API / WebSocket               |
                    +----------+--------------------------+
                               |
+----------+    +--------------+--------------+    +--------------+
| HTTP     |    |       iprelay 数据面         |    |  节点池       |
| 客户端   |--->|  +------------------------+  |--->|  (健康+调度)  |
| SOCKS5   |    |  |  协议解析 (HTTP/SOCKS5) |  |    |              |
+----------+    |  |  节点选择 (Selector)   |  |    +------+-------+
                |  |  转发 (Outbound)       |  |           |
                |  +------------------------+  |    +------+-------+
                +------------------------------+    | 探测调度器     |
                                                    | (L0/L1/L2)    |
                                                    +---------------+
```

## 目录结构

```
iprelay/
+- Cargo.toml              # Workspace 根配置
+- crates/
|   +- iprelay-cli/        # CLI 入口（run / check / gen-config）
|   +- iprelay-core/       # 核心类型、配置、解析、加密
|   +- iprelay-proto/      # 协议实现（HTTP/SOCKS5 入站 + 出站）
|   +- iprelay-pool/       # 节点池（生命周期、健康追踪、调度）
|   +- iprelay-probe/      # 探测引擎（分层探测 + 被动更新）
|   +- iprelay-store/      # 存储层（SQLite/PostgreSQL，凭据加密）
|   +- iprelay-api/        # 管理 API（axum 路由）
|   +- iprelay-dataplane/  # 数据面（南向代理转发）
|   +- iprelay-selector/   # 调度策略实现
|   +- iprelay-bridge/     # 协议桥接
|   +- iprelay-subscription/ # 订阅导入
+- web/                    # Web UI 静态资源（原生 JS，零构建）
+- iprelay.toml            # 默认配置
+- iprelay_test.toml       # 测试配置（端口避开冲突）
```

## 快速开始

### 环境要求

- Rust >= 1.80
- 操作系统：Windows / Linux / macOS

### 构建

```bash
cargo build
```

### 生成配置

```bash
cargo run --bin iprelay -- gen-config
```

### 启动服务

```bash
# 使用默认配置
cargo run --bin iprelay -- run

# 使用自定义配置
cargo run --bin iprelay -- run --config iprelay_test.toml

# 指定模式
cargo run --bin iprelay -- run --mode all      # 完整模式（默认）
cargo run --bin iprelay -- run --mode data     # 仅数据面
cargo run --bin iprelay -- run --mode control  # 仅管理面
```

### 离线检查代理

```bash
# 批量检查代理文件
cargo run --bin iprelay -- check --url https://github.com --file proxies.txt

# 管道输入
echo "1.2.3.4:8080:user:pass" | cargo run --bin iprelay -- check --url https://github.com
```

## 配置说明

### 服务端口

```toml
[server]
http_listen = "0.0.0.0:8080"     # HTTP 代理
socks5_listen = "0.0.0.0:1080"   # SOCKS5 代理
admin_listen = "0.0.0.0:8000"    # 管理 API / Web UI
idle_timeout_secs = 300
dial_timeout_ms = 10000
```

### 探测策略

```toml
[probe]
enabled = true
mode = "tiered"          # full = 全量 | tiered = 分层+被动（省流量，默认）
concurrency = 2000       # 并发探测数
timeout_ms = 8000

# 分层周期（越大层级频率越低）
l0_interval_secs = 60    # TCP 握手
l1_interval_secs = 300   # HTTP 204
l2_interval_secs = 1800  # HTTPS Trace

passive_enabled = true   # 转发失败时即时标记
```

### 存储

```toml
[storage]
data_dir = "./data"      # SQLite 数据目录
database_url = ""        # 留空 = SQLite；postgres://... 切换 PostgreSQL
```

### 安全

```toml
[security]
master_key = "change-me-in-production"

[auth]
require_proxy_auth = false
admin_token = ""          # Web UI / API 认证 Token
```

## 支持的代理格式

### 文本行格式

```
# IP:端口
1.2.3.4:8080

# IP:端口:用户名:密码
1.2.3.4:8080:user:pass

# 空格/逗号/Tab 分隔
1.2.3.4 8080 user pass
1.2.3.4,8080,user,pass

# 带协议前缀
socks5://user:pass@1.2.3.4:1080
http://user:pass@1.2.3.4:8080

# URL 风格
user:pass@1.2.3.4:8080

# 元数据标签
1.2.3.4 8080 u pw #country=us;vendor=abc;weight=200;tag=hot,cn;proto=socks5;ttl=3600
```

### Clash / Mihomo YAML 格式

支持从机场订阅导入，典型节点字段：
- `type`: HTTP / SOCKS5 / VLESS / Trojan / Hysteria / Hysteria2 等
- `server`, `port`, `username`, `password`, `uuid`
- `tls`, `sni`, `servername`, `skip-cert-verify`
- `reality-opts`, `http-opts`, `transport` 等传输配置

## API

| 方法 | 路径 | 说明 |
|------|------|------|
| GET | `/api/overview` | 系统概览 |
| GET | `/api/nodes` | 节点列表 |
| POST | `/api/nodes/import` | 批量导入节点 |
| POST | `/api/nodes/{id}/remove` | 摘除节点 |
| POST | `/api/probe/check` | 批量检查代理 |
| POST | `/api/probe/url` | 池内节点指定 URL 探测 |
| GET | `/api/config` | 获取配置 |
| POST | `/api/config` | 更新配置 |
| POST | `/api/config/probe-mode` | 切换探测模式 |
| POST | `/api/config/strategy` | 切换调度策略 |

API 认证：请求头 `x-admin-token: <token>`

## 调度策略

| 策略 | 说明 |
|------|------|
| `round` | 轮询 |
| `weighted` | 加权随机 |
| `lowlat` | 最低延迟优先（EWMA） |
| `best` | 最高评分优先 |
| `leastconn` | 最少连接 |
| `hash` | 一致性哈希（会话粘性） |

## 节点状态

| 状态 | 说明 |
|------|------|
| `Healthy` | 健康可用 |
| `Degraded` | 降级（延迟高/不稳定） |
| `Dead` | 失效，自动摘除 |
| `Draining` | 下线中，等待连接结束 |
| `Pending` | 等待首次探测 |

## 生产部署

1. **修改** `security.master_key` 为强随机密钥
2. **设置** `auth.admin_token` 保护管理面
3. **开启** `require_proxy_auth = true`
4. **切换** PostgreSQL（可选）
5. **HTTPS**：前端部署 Nginx/Caddy 做 TLS 终端
6. **日志**：`log.level = "warn"`，`json = true`

## 许可证

Proprietary (c) iprelay team
