//! iprelay-pool —— 节点池：唯一权威状态 + 状态机 + TTL + 优雅下线 + 路由快照。
//!
//! ## 数据面 / 控制面分离
//! - 控制面（本 crate）：持有全量 `Node`，处理探测回写、状态迁移、TTL、落库；
//! - 数据面：只读 `ArcSwap<RouteSnapshot>`，**零锁**取路由表（`load()` 是原子指针读）。
//!
//! ## 24h TTL 优雅下线时间线
//! ```text
//!  expire_at - pre_expire_stop_alloc(默认300s)   expire_at        expire_at + drain_grace(默认60s)
//!             │                                    │                        │
//!  HEALTHY ───┼──────► DRAINING（停止分配新连接） ──┼──► 强制关闭存量连接 ────┼──► REMOVED
//!             │        存量连接继续跑完             │    并计数上报           │
//! ```

use arc_swap::ArcSwap;
use dashmap::DashMap;
use iprelay_bridge::BridgeManager;
use iprelay_core::config::{Config, ProbeCfg};
use iprelay_core::metrics::{self, names};
use iprelay_core::types::{Node, NodeId, NodeState, PoolStats, ProbeLevel};
use iprelay_probe::{ProbeRecord, ProbeTarget};
use iprelay_selector::{ConnCount, RouteSnapshot};
use iprelay_store::{BatchResult, Store};
use parking_lot::RwLock;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::Arc;

pub mod lifecycle;

// ---------------------------------------------------------------------------
// 连接计数（leastconn 策略 + 优雅下线判定都要用）
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct ConnTracker {
    per_node: DashMap<NodeId, Arc<AtomicI64>>,
    total: AtomicI64,
}

impl ConnTracker {
    fn slot(&self, id: &NodeId) -> Arc<AtomicI64> {
        self.per_node
            .entry(id.clone())
            .or_insert_with(|| Arc::new(AtomicI64::new(0)))
            .clone()
    }
    pub fn acquire(&self, id: &NodeId) -> ConnGuard {
        let s = self.slot(id);
        s.fetch_add(1, Ordering::Relaxed);
        self.total.fetch_add(1, Ordering::Relaxed);
        ConnGuard {
            slot: s,
            total: &self.total as *const AtomicI64,
        }
    }
    pub fn active(&self, id: &NodeId) -> i64 {
        self.per_node.get(id).map(|v| v.load(Ordering::Relaxed)).unwrap_or(0)
    }
    pub fn total_active(&self) -> i64 {
        self.total.load(Ordering::Relaxed)
    }
    pub fn forget(&self, id: &NodeId) {
        self.per_node.remove(id);
    }
}

impl ConnCount for ConnTracker {
    fn active(&self, id: &NodeId) -> i64 {
        ConnTracker::active(self, id)
    }
}

/// RAII 连接计数守卫
pub struct ConnGuard {
    slot: Arc<AtomicI64>,
    total: *const AtomicI64,
}
unsafe impl Send for ConnGuard {}
unsafe impl Sync for ConnGuard {}

impl Drop for ConnGuard {
    fn drop(&mut self) {
        self.slot.fetch_sub(1, Ordering::Relaxed);
        unsafe { (*self.total).fetch_sub(1, Ordering::Relaxed) };
    }
}

// ---------------------------------------------------------------------------
// Pool
// ---------------------------------------------------------------------------

pub struct Pool {
    nodes: DashMap<NodeId, Node>,
    snapshot: ArcSwap<RouteSnapshot>,
    generation: AtomicU64,
    pub conns: Arc<ConnTracker>,
    store: Store,
    cfg: RwLock<Config>,
    /// 待落库的运行时变更（批量刷盘，避免每次探测都写库）
    dirty: DashMap<NodeId, ()>,
    /// 累计流量
    pub bytes_up: AtomicU64,
    pub bytes_down: AtomicU64,
    pub total_conns: AtomicU64,
    /// 优雅下线时强制关闭的连接数
    pub forced_closed: AtomicU64,
    /// sing-box 桥接管理器（P2；桥接未启用时为 None）
    pub bridge: Option<Arc<BridgeManager>>,
}

impl Pool {
    pub async fn new(cfg: Config, store: Store) -> Arc<Self> {
        let bridge = if cfg.bridge.enabled {
            Some(BridgeManager::new(
                cfg.bridge.clone(),
                cfg.storage.data_dir.clone(),
            ))
        } else {
            None
        };
        let pool = Arc::new(Pool {
            nodes: DashMap::new(),
            snapshot: ArcSwap::from_pointee(RouteSnapshot::build(0, vec![], vec![])),
            generation: AtomicU64::new(0),
            conns: Arc::new(ConnTracker::default()),
            store,
            cfg: RwLock::new(cfg),
            dirty: DashMap::new(),
            bytes_up: AtomicU64::new(0),
            bytes_down: AtomicU64::new(0),
            total_conns: AtomicU64::new(0),
            forced_closed: AtomicU64::new(0),
            bridge,
        });
        pool.reload_from_store().await;
        pool
    }

    /// 启动时从库里热身
    pub async fn reload_from_store(&self) {
        match self.store.load_nodes().await {
            Ok(list) => {
                let n = list.len();
                // 桥接启用时，为需要桥接的节点分配本地端口并回写（订阅同步走 store.upsert_nodes、
                // 不经过 pool.import，故在此统一补齐 bridge_port，避免节点永不桥接）。
                let nodes = if let Some(b) = &self.bridge {
                    let mut nodes = list;
                    b.assign_ports(&mut nodes);
                    if let Err(e) = self.store.upsert_nodes(&nodes).await {
                        tracing::error!(error = %e, "回写桥接端口失败");
                    }
                    nodes
                } else {
                    list
                };
                for node in nodes {
                    self.nodes.insert(node.id.clone(), node);
                }
                tracing::info!(count = n, "从存储载入节点");
                self.rebuild_snapshot();
                // 桥接实例对账（端口分配已随节点落库，这里负责拉起进程）
                if let Some(b) = &self.bridge {
                    b.reconcile(&self.all()).await;
                }
            }
            Err(e) => tracing::error!(error = %e, "载入节点失败"),
        }
        // 探测模式可能被前端改过，以库中设置为准
        if let Ok(Some(v)) = self.store.get_setting("probe.mode").await {
            if let Ok(m) = v.parse() {
                self.cfg.write().probe.mode = m;
                tracing::info!(mode = %v, "恢复探测模式");
            }
        }
        if let Ok(Some(v)) = self.store.get_setting("selector.strategy").await {
            if let Ok(s) = v.parse() {
                self.cfg.write().selector.strategy = s;
            }
        }
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    /// 停止所有 sing-box 桥接实例（进程退出时调用）
    pub async fn stop_bridges(&self) {
        if let Some(b) = &self.bridge {
            b.stop_all().await;
        }
    }

    pub fn config(&self) -> Config {
        self.cfg.read().clone()
    }

    pub fn snapshot(&self) -> Arc<RouteSnapshot> {
        self.snapshot.load_full()
    }

    // -----------------------------------------------------------------------
    // 导入 / 查询
    // -----------------------------------------------------------------------

    /// 批量导入（已解析好的节点）。返回 新增/更新/失败 计数。
    pub async fn import(&self, mut nodes: Vec<Node>) -> Result<BatchResult, String> {
        let now = chrono::Utc::now().timestamp();
        let ttl = self.cfg.read().pool.default_ttl_secs;
        for n in nodes.iter_mut() {
            n.updated_at = now;
            if n.created_at == 0 {
                n.created_at = now;
            }
            // expire_at 未显式给出时按默认 TTL（24h）计算
            if n.expire_at <= 0 {
                n.expire_at = now + ttl;
            }
            // 已存在的节点：保留原健康度与状态，只刷新连接信息
            if let Some(old) = self.nodes.get(&n.id) {
                n.health = old.health.clone();
                n.state = if old.state == NodeState::Removed {
                    NodeState::Pending
                } else {
                    old.state
                };
                n.created_at = old.created_at;
            }
        }

        // 桥接：为需要桥接的节点分配本地端口（并落库 bridge_port）
        if let Some(b) = &self.bridge {
            b.assign_ports(&mut nodes);
        }

        let res = self.store.upsert_nodes(&nodes).await.map_err(|e| e.to_string())?;
        for n in nodes {
            self.nodes.insert(n.id.clone(), n);
        }
        self.rebuild_snapshot();
        // 桥接实例对账（启动新节点 / 停止已下线节点）
        if let Some(b) = &self.bridge {
            b.reconcile(&self.all()).await;
        }
        metrics::counter(names::NODES_IMPORTED, &[]).add((res.inserted + res.updated) as u64);
        Ok(res)
    }

    pub fn get(&self, id: &str) -> Option<Node> {
        self.nodes.get(id).map(|v| v.clone())
    }

    pub fn all(&self) -> Vec<Node> {
        self.nodes.iter().map(|e| e.value().clone()).collect()
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// 按条件筛选 + 分页
    pub fn query(&self, f: &NodeFilter) -> (Vec<Node>, usize) {
        let mut list: Vec<Node> = self
            .nodes
            .iter()
            .map(|e| e.value().clone())
            .filter(|n| f.matches(n))
            .collect();
        list.sort_by(|a, b| {
            b.health
                .score
                .partial_cmp(&a.health.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.id.cmp(&b.id))
        });
        let total = list.len();
        let start = f.offset.min(total);
        let end = (start + f.limit.max(1)).min(total);
        (list[start..end].to_vec(), total)
    }

    pub async fn delete(&self, ids: &[String]) -> Result<u64, String> {
        for id in ids {
            self.nodes.remove(id);
            self.conns.forget(id);
        }
        let n = self.store.delete_nodes(ids).await.map_err(|e| e.to_string())?;
        self.rebuild_snapshot();
        // 节点被删，停掉对应的桥接实例
        if let Some(b) = &self.bridge {
            b.reconcile(&self.all()).await;
        }
        Ok(n)
    }

    pub async fn clear(&self) -> Result<u64, String> {
        self.nodes.clear();
        let n = self.store.clear_nodes().await.map_err(|e| e.to_string())?;
        self.rebuild_snapshot();
        Ok(n)
    }

    pub fn set_disabled(&self, id: &str, disabled: bool) -> bool {
        if let Some(mut e) = self.nodes.get_mut(id) {
            e.disabled = disabled;
            e.updated_at = chrono::Utc::now().timestamp();
            self.dirty.insert(id.to_string(), ());
            drop(e);
            self.rebuild_snapshot();
            true
        } else {
            false
        }
    }

    /// 续期：把 expire_at 往后推 secs（默认按配置 TTL）
    pub fn renew(&self, id: &str, secs: Option<i64>) -> bool {
        let ttl = secs.unwrap_or(self.cfg.read().pool.default_ttl_secs);
        let now = chrono::Utc::now().timestamp();
        if let Some(mut e) = self.nodes.get_mut(id) {
            e.expire_at = now + ttl;
            e.draining_since = None;
            if e.state == NodeState::Draining {
                e.state = NodeState::Pending;
            }
            e.updated_at = now;
            self.dirty.insert(id.to_string(), ());
            drop(e);
            self.rebuild_snapshot();
            true
        } else {
            false
        }
    }

    // -----------------------------------------------------------------------
    // 健康度回写（探测 + 被动）
    // -----------------------------------------------------------------------

    /// 应用一批探测结果：更新健康度 → 跑状态机 → 标脏 → 重建快照
    pub fn apply_probe(&self, records: &[ProbeRecord]) {
        if records.is_empty() {
            return;
        }
        let cfg = self.cfg.read().clone();
        let now = chrono::Utc::now().timestamp();
        for r in records {
            let Some(mut e) = self.nodes.get_mut(&r.outcome.node_id) else {
                continue;
            };
            if r.outcome.ok {
                let lat = r.outcome.latency_ms.unwrap_or(0) as f64;
                e.health.on_success(lat, now);
                if let Some(ip) = &r.outcome.exit_ip {
                    // L2 回填出口 IP，并检测"声明 IP ≠ 真实出口 IP"
                    e.health.ip_mismatch = ip != &e.host && !e.host.is_empty();
                    e.health.exit_ip = Some(ip.clone());
                }
                metrics::counter(names::PROBE_TOTAL, &[("result", "ok")]).inc();
            } else {
                e.health
                    .on_failure(r.outcome.error.clone().unwrap_or_default(), now);
                metrics::counter(names::PROBE_TOTAL, &[("result", "fail")]).inc();
            }
            transition(&mut e, &cfg, now);
            self.dirty.insert(r.outcome.node_id.clone(), ());
        }
        self.rebuild_snapshot();
    }

    /// 被动健康：真实业务请求的成败也计入健康度（Tiered 模式下的主要信号源）
    pub fn passive_report(&self, id: &NodeId, ok: bool, latency_ms: u64, err: Option<String>) {
        if !self.cfg.read().probe.passive_enabled {
            return;
        }
        let cfg = self.cfg.read().clone();
        let now = chrono::Utc::now().timestamp();
        if let Some(mut e) = self.nodes.get_mut(id) {
            if ok {
                e.health.on_success(latency_ms as f64, now);
            } else {
                e.health.on_failure(err.unwrap_or_else(|| "业务请求失败".into()), now);
            }
            let before = e.state;
            transition(&mut e, &cfg, now);
            let changed = before != e.state;
            self.dirty.insert(id.clone(), ());
            drop(e);
            if changed {
                self.rebuild_snapshot();
            }
        }
    }

    pub fn add_traffic(&self, up: u64, down: u64) {
        self.bytes_up.fetch_add(up, Ordering::Relaxed);
        self.bytes_down.fetch_add(down, Ordering::Relaxed);
    }

    // -----------------------------------------------------------------------
    // 快照
    // -----------------------------------------------------------------------

    /// 重建路由快照：HEALTHY → 主池，DEGRADED → 兜底池。
    /// 数据面通过 ArcSwap 无锁读取，切换是一次原子指针写。
    pub fn rebuild_snapshot(&self) {
        let cfg = self.cfg.read().clone();
        let now = chrono::Utc::now().timestamp();
        let win = cfg.pool.pre_expire_stop_alloc_secs;

        let mut healthy = Vec::new();
        let mut backup = Vec::new();
        for e in self.nodes.iter() {
            let n = e.value();
            // 需要桥接但未实际分配到本地端口（sing-box 未启用 / 未就绪）的节点不能参与转发
            if n.needs_bridge() && !n.is_bridged() {
                continue;
            }
            if !n.assignable(now, win) {
                continue;
            }
            let arc = Arc::new(n.clone());
            if n.state == NodeState::Healthy {
                healthy.push(arc);
            } else if cfg.selector.allow_degraded_fallback {
                backup.push(arc);
            }
        }
        let g = self.generation.fetch_add(1, Ordering::Relaxed) + 1;
        let snap = RouteSnapshot::build(g, healthy, backup);
        metrics::gauge(names::POOL_ASSIGNABLE, &[]).set(snap.nodes.len() as i64);
        self.snapshot.store(Arc::new(snap));
    }

    pub fn stats(&self) -> PoolStats {
        let mut s = PoolStats::default();
        let mut lat_sum = 0.0;
        let mut lat_n = 0usize;
        let now = chrono::Utc::now().timestamp();
        let win = self.cfg.read().pool.pre_expire_stop_alloc_secs;
        for e in self.nodes.iter() {
            let n = e.value();
            s.total += 1;
            match n.state {
                NodeState::Pending => s.pending += 1,
                NodeState::Healthy => s.healthy += 1,
                NodeState::Degraded => s.degraded += 1,
                NodeState::Dead => s.dead += 1,
                NodeState::Draining => s.draining += 1,
                NodeState::Removed => {}
            }
            if n.disabled {
                s.disabled += 1;
            }
            if n.assignable(now, win) {
                s.assignable += 1;
            }
            if let Some(l) = n.health.ewma_latency_ms {
                lat_sum += l;
                lat_n += 1;
            }
        }
        s.avg_latency_ms = if lat_n > 0 { Some(lat_sum / lat_n as f64) } else { None };
        s.active_conns = self.conns.total_active().max(0) as u64;
        s.total_conns = self.total_conns.load(Ordering::Relaxed);
        s.bytes_up = self.bytes_up.load(Ordering::Relaxed);
        s.bytes_down = self.bytes_down.load(Ordering::Relaxed);
        s
    }

    // -----------------------------------------------------------------------
    // 运行时配置热切换
    // -----------------------------------------------------------------------

    pub async fn set_probe_mode(&self, mode: iprelay_core::types::ProbeMode) {
        self.cfg.write().probe.mode = mode;
        let _ = self.store.set_setting("probe.mode", &mode.to_string()).await;
        tracing::info!(%mode, "探测模式已切换");
    }

    pub async fn set_strategy(&self, s: iprelay_core::types::Strategy) {
        self.cfg.write().selector.strategy = s;
        let _ = self
            .store
            .set_setting("selector.strategy", &format!("{s:?}").to_lowercase())
            .await;
    }

    pub fn update_probe_cfg(&self, f: impl FnOnce(&mut ProbeCfg)) {
        f(&mut self.cfg.write().probe);
    }

    /// 把脏节点批量刷盘
    pub async fn flush(&self) {
        let ids: Vec<String> = self.dirty.iter().map(|e| e.key().clone()).collect();
        if ids.is_empty() {
            return;
        }
        let batch: Vec<Node> = ids.iter().filter_map(|id| self.get(id)).collect();
        match self.store.save_runtime(&batch).await {
            Ok(_) => {
                for id in ids {
                    self.dirty.remove(&id);
                }
            }
            Err(e) => tracing::error!(error = %e, "刷盘失败"),
        }
    }
}

// ---------------------------------------------------------------------------
// 状态机
// ---------------------------------------------------------------------------

/// 依据健康度推进状态。DRAINING / 人工 disabled 不被此函数改写。
pub fn transition(n: &mut Node, cfg: &Config, now: i64) {
    if n.state == NodeState::Draining || n.state == NodeState::Removed {
        return;
    }
    let max_fails = cfg.selector.max_fails;
    let fail_timeout = cfg.selector.fail_timeout_secs;

    let before = n.state;
    n.state = if n.health.consecutive_fails >= max_fails {
        // 熔断：进入 DEAD 并设置复活时间
        n.health.dead_until = Some(now + fail_timeout);
        NodeState::Dead
    } else if n.health.consecutive_fails > 0 {
        // 有失败但未达熔断阈值 → 降级兜底
        NodeState::Degraded
    } else if n.health.total_success > 0 {
        // 评分过低同样降级（延迟极高 / 历史成功率差）
        if n.health.score < 30.0 {
            NodeState::Degraded
        } else {
            NodeState::Healthy
        }
    } else {
        NodeState::Pending
    };

    if before != n.state {
        n.updated_at = now;
        metrics::counter(
            names::NODE_STATE_CHANGE,
            &[("from", before.as_str()), ("to", n.state.as_str())],
        )
        .inc();
        tracing::debug!(id = %n.id, endpoint = %n.endpoint(), %before, to = %n.state, "节点状态迁移");
    }
}

// ---------------------------------------------------------------------------
// 查询过滤器
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, serde::Deserialize)]
pub struct NodeFilter {
    pub state: Option<String>,
    pub proto: Option<String>,
    pub country: Option<String>,
    pub vendor: Option<String>,
    pub tag: Option<String>,
    /// 模糊匹配 host / id
    pub q: Option<String>,
    #[serde(default = "default_limit")]
    pub limit: usize,
    #[serde(default)]
    pub offset: usize,
}

fn default_limit() -> usize {
    50
}

impl NodeFilter {
    pub fn matches(&self, n: &Node) -> bool {
        if n.state == NodeState::Removed {
            return false;
        }
        if let Some(s) = &self.state {
            if !s.is_empty() && !s.eq_ignore_ascii_case(n.state.as_str()) {
                return false;
            }
        }
        if let Some(p) = &self.proto {
            if !p.is_empty() && !p.eq_ignore_ascii_case(&n.proto.to_string()) {
                return false;
            }
        }
        if let Some(c) = &self.country {
            if !c.is_empty() && n.country.as_deref().unwrap_or("") != c {
                return false;
            }
        }
        if let Some(v) = &self.vendor {
            if !v.is_empty() && n.vendor.as_deref().unwrap_or("") != v {
                return false;
            }
        }
        if let Some(t) = &self.tag {
            if !t.is_empty() && !n.tags.iter().any(|x| x == t) {
                return false;
            }
        }
        if let Some(q) = &self.q {
            let q = q.trim().to_lowercase();
            if !q.is_empty()
                && !n.host.to_lowercase().contains(&q)
                && !n.id.contains(&q)
                && !n.username.as_deref().unwrap_or("").to_lowercase().contains(&q)
            {
                return false;
            }
        }
        true
    }
}

// ---------------------------------------------------------------------------
// ProbeTarget 桥接：让调度器能拿节点、回写结果
// ---------------------------------------------------------------------------

impl ProbeTarget for Pool {
    fn nodes_for_probe(&self) -> Vec<Node> {
        self.nodes
            .iter()
            .filter(|e| {
                let n = e.value();
                n.state != NodeState::Removed && n.state != NodeState::Draining && !n.disabled
            })
            .map(|e| e.value().clone())
            .collect()
    }

    fn apply_outcomes(&self, records: Vec<ProbeRecord>) {
        self.apply_probe(&records);
        // 落库探测明细（异步，不阻塞调度）
        let store = self.store.clone();
        let rows: Vec<_> = records
            .into_iter()
            .filter(|r| r.outcome.level != ProbeLevel::L0 || !r.outcome.ok) // L0 成功不落库，省空间
            .map(|r| (r.outcome, r.target))
            .collect();
        if rows.is_empty() {
            return;
        }
        tokio::spawn(async move {
            if let Err(e) = store.record_probes(&rows).await {
                tracing::warn!(error = %e, "探测明细落库失败");
            }
        });
    }

    fn probe_cfg(&self) -> ProbeCfg {
        self.cfg.read().probe.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iprelay_core::types::{make_node_id, Health, UpstreamProto};

    fn cfg() -> Config {
        Config::default()
    }

    fn node(id: &str) -> Node {
        Node {
            id: id.into(),
            host: "1.2.3.4".into(),
            port: 8080,
            username: None,
            password: None,
            proto: UpstreamProto::Http,
            country: None,
            vendor: None,
            tags: vec![],
            weight: 100,
            state: NodeState::Pending,
            created_at: 0,
            updated_at: 0,
            expire_at: i64::MAX,
            draining_since: None,
            disabled: false,
            raw_config: None,
            subscription_id: None,
            bridge_port: None,
            tls: false,
            skip_cert_verify: false,
            geo: None,
            health: Health::default(),
        }
    }

    #[test]
    fn pending_to_healthy_on_success() {
        let mut n = node("a");
        n.health.on_success(100.0, 10);
        transition(&mut n, &cfg(), 10);
        assert_eq!(n.state, NodeState::Healthy);
    }

    #[test]
    fn single_failure_degrades() {
        let mut n = node("a");
        n.health.on_success(100.0, 10);
        transition(&mut n, &cfg(), 10);
        n.health.on_failure("boom", 11);
        transition(&mut n, &cfg(), 11);
        assert_eq!(n.state, NodeState::Degraded);
    }

    #[test]
    fn consecutive_failures_trip_circuit_breaker() {
        let c = cfg();
        let mut n = node("a");
        for i in 0..c.selector.max_fails {
            n.health.on_failure("boom", 10 + i as i64);
            transition(&mut n, &c, 10 + i as i64);
        }
        assert_eq!(n.state, NodeState::Dead);
        assert!(n.health.dead_until.is_some());
        // 熔断期内不可分配
        assert!(!n.assignable(11, 0));
    }

    #[test]
    fn recovery_clears_dead_until() {
        let c = cfg();
        let mut n = node("a");
        for _ in 0..c.selector.max_fails {
            n.health.on_failure("boom", 10);
        }
        transition(&mut n, &c, 10);
        assert_eq!(n.state, NodeState::Dead);

        n.health.on_success(80.0, 100);
        transition(&mut n, &c, 100);
        assert_eq!(n.state, NodeState::Healthy);
        assert!(n.health.dead_until.is_none());
    }

    #[test]
    fn draining_state_is_never_overwritten() {
        let mut n = node("a");
        n.state = NodeState::Draining;
        n.health.on_success(50.0, 10);
        transition(&mut n, &cfg(), 10);
        assert_eq!(n.state, NodeState::Draining, "排空中的节点不得被状态机拉回");
    }

    #[test]
    fn pre_expire_window_stops_allocation() {
        let mut n = node("a");
        n.state = NodeState::Healthy;
        n.expire_at = 1000;
        // 距到期 400s，窗口 300s → 仍可分配
        assert!(n.assignable(600, 300));
        // 距到期 200s < 300s 窗口 → 停止分配
        assert!(!n.assignable(800, 300));
    }

    #[test]
    fn filter_matches_by_state_and_query() {
        let mut n = node("abc123");
        n.state = NodeState::Healthy;
        n.host = "10.0.0.7".into();

        let f = NodeFilter {
            state: Some("healthy".into()),
            ..Default::default()
        };
        assert!(f.matches(&n));

        let f = NodeFilter {
            state: Some("dead".into()),
            ..Default::default()
        };
        assert!(!f.matches(&n));

        let f = NodeFilter {
            q: Some("10.0.0".into()),
            ..Default::default()
        };
        assert!(f.matches(&n));
    }

    #[test]
    fn conn_tracker_counts_and_releases() {
        let t = ConnTracker::default();
        let id = "n1".to_string();
        assert_eq!(t.active(&id), 0);
        let g1 = t.acquire(&id);
        let g2 = t.acquire(&id);
        assert_eq!(t.active(&id), 2);
        assert_eq!(t.total_active(), 2);
        drop(g1);
        assert_eq!(t.active(&id), 1);
        drop(g2);
        assert_eq!(t.active(&id), 0);
        assert_eq!(t.total_active(), 0);
    }

    #[tokio::test]
    async fn import_preserves_health_on_reimport() {
        let dir = std::env::temp_dir().join(format!(
            "iprelay-pool-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::connect("", dir.to_str().unwrap(), "k").await.unwrap();
        let p = Pool::new(cfg(), store).await;

        let mut n = node(&make_node_id("1.2.3.4", 8080, None));
        let r = p.import(vec![n.clone()]).await.unwrap();
        assert_eq!(r.inserted, 1);

        // 模拟探测成功
        p.apply_probe(&[ProbeRecord {
            outcome: iprelay_core::types::ProbeOutcome {
                node_id: n.id.clone(),
                endpoint: n.endpoint(),
                level: ProbeLevel::L1,
                ok: true,
                latency_ms: Some(120),
                http_status: Some(204),
                exit_ip: None,
                error: None,
                at: 1,
            },
            target: "t".into(),
        }]);
        assert_eq!(p.get(&n.id).unwrap().state, NodeState::Healthy);
        assert_eq!(p.snapshot().nodes.len(), 1, "健康节点应进入路由快照");

        // 重复导入同一代理 → 更新且健康度不清零
        n.health = Health::default();
        let r2 = p.import(vec![n.clone()]).await.unwrap();
        assert_eq!((r2.inserted, r2.updated), (0, 1));
        let got = p.get(&n.id).unwrap();
        assert_eq!(got.state, NodeState::Healthy);
        assert_eq!(got.health.ewma_latency_ms, Some(120.0));
    }
}
