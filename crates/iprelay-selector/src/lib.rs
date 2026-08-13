//! iprelay-selector —— 路由快照 + 上游选择策略 + 熔断语义。
//!
//! 快照（[`RouteSnapshot`]）由控制面周期生成，数据面通过 `ArcSwap` 无锁读取。
//! 选择过程严格 **只读**，不加锁（除轮询计数器的原子自增）。
//!
//! 熔断语义对齐 gost 的 selector：`max_fails` / `fail_timeout` / `weight` / `backup`。

pub mod alias;

use alias::AliasTable;
use iprelay_core::directive::Directives;
use iprelay_core::{now_ts, Node, NodeId, Strategy};
use rand::Rng;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// 活跃连接数查询接口（leastconn 策略需要）
pub trait ConnCount: Send + Sync {
    fn active(&self, id: &NodeId) -> i64;
}

/// 无连接统计（leastconn 退化为 round）
pub struct NoConnCount;
impl ConnCount for NoConnCount {
    fn active(&self, _id: &NodeId) -> i64 {
        0
    }
}

/// 不可变路由快照。生成后只读，通过 Arc 共享。
#[derive(Debug, Default)]
pub struct RouteSnapshot {
    pub generation: u64,
    pub built_at: i64,
    /// 可分配节点（已过滤 disabled / 非 assignable / 临期 / 熔断中）
    pub nodes: Vec<Arc<Node>>,
    /// 兜底节点（DEGRADED），仅在主集合为空时使用
    pub backup: Vec<Arc<Node>>,

    index_by_id: HashMap<NodeId, usize>,
    index_by_ip: HashMap<String, Vec<usize>>,
    index_by_country: HashMap<String, Vec<usize>>,
    index_by_vendor: HashMap<String, Vec<usize>>,
    index_by_tag: HashMap<String, Vec<usize>>,
    alias: AliasTable,
    /// 按 EWMA 延迟升序的下标
    by_latency: Vec<usize>,
    /// 按评分降序的下标
    by_score: Vec<usize>,
}

impl RouteSnapshot {
    pub fn build(generation: u64, healthy: Vec<Arc<Node>>, backup: Vec<Arc<Node>>) -> RouteSnapshot {
        let mut index_by_id = HashMap::with_capacity(healthy.len());
        let mut index_by_ip: HashMap<String, Vec<usize>> = HashMap::new();
        let mut index_by_country: HashMap<String, Vec<usize>> = HashMap::new();
        let mut index_by_vendor: HashMap<String, Vec<usize>> = HashMap::new();
        let mut index_by_tag: HashMap<String, Vec<usize>> = HashMap::new();

        for (i, n) in healthy.iter().enumerate() {
            index_by_id.insert(n.id.clone(), i);
            index_by_ip.entry(n.host.clone()).or_default().push(i);
            if let Some(c) = &n.country {
                index_by_country
                    .entry(c.to_ascii_uppercase())
                    .or_default()
                    .push(i);
            }
            if let Some(v) = &n.vendor {
                index_by_vendor.entry(v.clone()).or_default().push(i);
            }
            for t in &n.tags {
                index_by_tag.entry(t.clone()).or_default().push(i);
            }
        }

        let weights: Vec<f64> = healthy.iter().map(|n| n.weight as f64).collect();
        let alias = AliasTable::build(&weights);

        let mut by_latency: Vec<usize> = (0..healthy.len()).collect();
        by_latency.sort_by(|&a, &b| {
            let la = healthy[a].health.ewma_latency_ms.unwrap_or(f64::MAX);
            let lb = healthy[b].health.ewma_latency_ms.unwrap_or(f64::MAX);
            la.partial_cmp(&lb).unwrap_or(std::cmp::Ordering::Equal)
        });

        let mut by_score: Vec<usize> = (0..healthy.len()).collect();
        by_score.sort_by(|&a, &b| {
            healthy[b]
                .health
                .score
                .partial_cmp(&healthy[a].health.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        RouteSnapshot {
            generation,
            built_at: now_ts(),
            nodes: healthy,
            backup,
            index_by_id,
            index_by_ip,
            index_by_country,
            index_by_vendor,
            index_by_tag,
            alias,
            by_latency,
            by_score,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty() && self.backup.is_empty()
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn get_by_id(&self, id: &str) -> Option<Arc<Node>> {
        self.index_by_id.get(id).map(|&i| self.nodes[i].clone())
    }

    /// 根据指令计算候选下标集合。返回 None 表示"全集"（避免不必要的 Vec 分配）。
    fn candidates(&self, d: &Directives) -> Option<Vec<usize>> {
        if !d.has_filter() {
            return None;
        }
        let mut sets: Vec<&Vec<usize>> = Vec::new();
        let empty: Vec<usize> = Vec::new();

        if let Some(ip) = &d.ip {
            sets.push(self.index_by_ip.get(ip).unwrap_or(&empty));
        }
        if let Some(c) = &d.country {
            sets.push(self.index_by_country.get(c).unwrap_or(&empty));
        }
        if let Some(v) = &d.vendor {
            sets.push(self.index_by_vendor.get(v).unwrap_or(&empty));
        }
        if let Some(p) = &d.pool {
            sets.push(self.index_by_tag.get(p).unwrap_or(&empty));
        }

        if sets.is_empty() {
            return None;
        }
        // 多条件取交集，从最小集合开始
        sets.sort_by_key(|s| s.len());
        let mut result: Vec<usize> = sets[0].clone();
        for s in &sets[1..] {
            let set: std::collections::HashSet<usize> = s.iter().copied().collect();
            result.retain(|i| set.contains(i));
        }
        Some(result)
    }
}

/// 单次选择的上下文
#[derive(Debug, Clone, Default)]
pub struct SelectCtx {
    pub strategy: Strategy,
    pub directives: Directives,
    /// hash / sticky 用的键（session id 或目标域名）
    pub hash_key: Option<String>,
    /// 本次请求已尝试失败、需排除的节点
    pub exclude: Vec<NodeId>,
    /// 是否允许在无健康节点时使用 backup(DEGRADED)
    pub allow_backup: bool,
}

/// 选择器（持有轮询游标）
#[derive(Debug, Default)]
pub struct Selector {
    cursor: AtomicU64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectError {
    /// 池为空
    EmptyPool,
    /// 过滤条件下无匹配
    NoMatch(String),
    /// 匹配到但全部被排除（重试耗尽）
    AllExcluded,
}

impl std::fmt::Display for SelectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SelectError::EmptyPool => write!(f, "代理池为空或无可用节点"),
            SelectError::NoMatch(s) => write!(f, "无匹配节点: {s}"),
            SelectError::AllExcluded => write!(f, "候选节点均已尝试失败"),
        }
    }
}

impl Selector {
    pub fn new() -> Self {
        Selector {
            cursor: AtomicU64::new(0),
        }
    }

    pub fn select(
        &self,
        snap: &RouteSnapshot,
        ctx: &SelectCtx,
        conns: &dyn ConnCount,
    ) -> Result<Arc<Node>, SelectError> {
        // 1) 精确指定节点 ID —— 最高优先级，绕过所有策略
        if let Some(id) = &ctx.directives.node {
            return match snap.get_by_id(id) {
                Some(n) if !ctx.exclude.contains(&n.id) => Ok(n),
                Some(_) => Err(SelectError::AllExcluded),
                None => Err(SelectError::NoMatch(format!("node_id={id} 不可用"))),
            };
        }

        if snap.nodes.is_empty() {
            if ctx.allow_backup && !snap.backup.is_empty() {
                return self.pick_from_backup(snap, ctx);
            }
            return Err(SelectError::EmptyPool);
        }

        // 2) 过滤候选
        let cand: Vec<usize> = match snap.candidates(&ctx.directives) {
            Some(v) => v,
            None => Vec::new(), // 空 = 全集标记
        };
        let use_all = !ctx.directives.has_filter();
        if !use_all && cand.is_empty() {
            return Err(SelectError::NoMatch(describe(&ctx.directives)));
        }

        // 3) 排除已失败节点
        let filtered: Vec<usize> = if ctx.exclude.is_empty() {
            cand
        } else {
            let pool: Vec<usize> = if use_all {
                (0..snap.nodes.len()).collect()
            } else {
                cand
            };
            pool.into_iter()
                .filter(|&i| !ctx.exclude.contains(&snap.nodes[i].id))
                .collect()
        };

        let full_set = use_all && ctx.exclude.is_empty();
        if !full_set && filtered.is_empty() {
            return Err(SelectError::AllExcluded);
        }

        // 4) 按策略挑选
        let idx = match ctx.strategy {
            Strategy::Round => {
                let c = self.cursor.fetch_add(1, Ordering::Relaxed) as usize;
                if full_set {
                    c % snap.nodes.len()
                } else {
                    filtered[c % filtered.len()]
                }
            }
            Strategy::Rand => {
                let mut rng = rand::thread_rng();
                if full_set {
                    rng.gen_range(0..snap.nodes.len())
                } else {
                    filtered[rng.gen_range(0..filtered.len())]
                }
            }
            Strategy::Weighted => {
                let mut rng = rand::thread_rng();
                if full_set {
                    snap.alias.sample(&mut rng).unwrap_or(0)
                } else {
                    weighted_pick(snap, &filtered, &mut rng)
                }
            }
            Strategy::Lowlat => {
                if full_set {
                    snap.by_latency[0]
                } else {
                    *filtered
                        .iter()
                        .min_by(|&&a, &&b| {
                            let la = snap.nodes[a].health.ewma_latency_ms.unwrap_or(f64::MAX);
                            let lb = snap.nodes[b].health.ewma_latency_ms.unwrap_or(f64::MAX);
                            la.partial_cmp(&lb).unwrap_or(std::cmp::Ordering::Equal)
                        })
                        .unwrap()
                }
            }
            Strategy::Best => {
                if full_set {
                    snap.by_score[0]
                } else {
                    *filtered
                        .iter()
                        .max_by(|&&a, &&b| {
                            snap.nodes[a]
                                .health
                                .score
                                .partial_cmp(&snap.nodes[b].health.score)
                                .unwrap_or(std::cmp::Ordering::Equal)
                        })
                        .unwrap()
                }
            }
            Strategy::Leastconn => {
                let iter: Vec<usize> = if full_set {
                    (0..snap.nodes.len()).collect()
                } else {
                    filtered.clone()
                };
                *iter
                    .iter()
                    .min_by_key(|&&i| conns.active(&snap.nodes[i].id))
                    .unwrap()
            }
            Strategy::Hash => {
                let key = ctx.hash_key.clone().unwrap_or_default();
                let h = fnv1a(key.as_bytes());
                if full_set {
                    (h % snap.nodes.len() as u64) as usize
                } else {
                    filtered[(h % filtered.len() as u64) as usize]
                }
            }
        };

        Ok(snap.nodes[idx].clone())
    }

    fn pick_from_backup(
        &self,
        snap: &RouteSnapshot,
        ctx: &SelectCtx,
    ) -> Result<Arc<Node>, SelectError> {
        let list: Vec<&Arc<Node>> = snap
            .backup
            .iter()
            .filter(|n| !ctx.exclude.contains(&n.id))
            .collect();
        if list.is_empty() {
            return Err(SelectError::EmptyPool);
        }
        let c = self.cursor.fetch_add(1, Ordering::Relaxed) as usize;
        Ok(list[c % list.len()].clone())
    }
}

fn weighted_pick<R: Rng>(snap: &RouteSnapshot, filtered: &[usize], rng: &mut R) -> usize {
    let total: f64 = filtered.iter().map(|&i| snap.nodes[i].weight as f64).sum();
    if total <= 0.0 {
        return filtered[rng.gen_range(0..filtered.len())];
    }
    let mut r = rng.gen::<f64>() * total;
    for &i in filtered {
        r -= snap.nodes[i].weight as f64;
        if r <= 0.0 {
            return i;
        }
    }
    *filtered.last().unwrap()
}

fn describe(d: &Directives) -> String {
    let mut parts = Vec::new();
    if let Some(x) = &d.ip {
        parts.push(format!("ip={x}"));
    }
    if let Some(x) = &d.country {
        parts.push(format!("country={x}"));
    }
    if let Some(x) = &d.vendor {
        parts.push(format!("vendor={x}"));
    }
    if let Some(x) = &d.pool {
        parts.push(format!("pool={x}"));
    }
    parts.join(",")
}

/// FNV-1a 64 位哈希（用于 sticky / hash 策略，稳定且无需额外依赖）
pub fn fnv1a(data: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in data {
        h ^= *b as u64;
        h = h.wrapping_mul(0x1000_0000_01b3);
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;
    use iprelay_core::{Health, NodeState, UpstreamProto};

    fn node(id: &str, host: &str, weight: u32, latency: Option<f64>, score: f64) -> Arc<Node> {
        let mut h = Health::default();
        h.ewma_latency_ms = latency;
        h.score = score;
        Arc::new(Node {
            id: id.into(),
            host: host.into(),
            port: 8080,
            username: None,
            password: None,
            proto: UpstreamProto::Http,
            country: Some("US".into()),
            vendor: Some("v1".into()),
            tags: vec!["hot".into()],
            weight,
            state: NodeState::Healthy,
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
            health: h,
        })
    }

    fn snap3() -> RouteSnapshot {
        RouteSnapshot::build(
            1,
            vec![
                node("a", "1.1.1.1", 100, Some(300.0), 60.0),
                node("b", "2.2.2.2", 100, Some(100.0), 90.0),
                node("c", "3.3.3.3", 100, Some(200.0), 70.0),
            ],
            vec![],
        )
    }

    #[test]
    fn round_robin_cycles() {
        let s = Selector::new();
        let snap = snap3();
        let ctx = SelectCtx {
            strategy: Strategy::Round,
            ..Default::default()
        };
        let ids: Vec<String> = (0..6)
            .map(|_| s.select(&snap, &ctx, &NoConnCount).unwrap().id.clone())
            .collect();
        assert_eq!(ids, vec!["a", "b", "c", "a", "b", "c"]);
    }

    #[test]
    fn lowlat_picks_fastest() {
        let s = Selector::new();
        let snap = snap3();
        let ctx = SelectCtx {
            strategy: Strategy::Lowlat,
            ..Default::default()
        };
        assert_eq!(s.select(&snap, &ctx, &NoConnCount).unwrap().id, "b");
    }

    #[test]
    fn best_picks_highest_score() {
        let s = Selector::new();
        let snap = snap3();
        let ctx = SelectCtx {
            strategy: Strategy::Best,
            ..Default::default()
        };
        assert_eq!(s.select(&snap, &ctx, &NoConnCount).unwrap().id, "b");
    }

    #[test]
    fn node_directive_pins_exact_node() {
        let s = Selector::new();
        let snap = snap3();
        let mut d = Directives::default();
        d.node = Some("c".into());
        let ctx = SelectCtx {
            strategy: Strategy::Round,
            directives: d,
            ..Default::default()
        };
        for _ in 0..5 {
            assert_eq!(s.select(&snap, &ctx, &NoConnCount).unwrap().id, "c");
        }
    }

    #[test]
    fn ip_directive_filters() {
        let s = Selector::new();
        let snap = snap3();
        let mut d = Directives::default();
        d.ip = Some("2.2.2.2".into());
        let ctx = SelectCtx {
            strategy: Strategy::Round,
            directives: d,
            ..Default::default()
        };
        assert_eq!(s.select(&snap, &ctx, &NoConnCount).unwrap().id, "b");
    }

    #[test]
    fn unmatched_filter_errors() {
        let s = Selector::new();
        let snap = snap3();
        let mut d = Directives::default();
        d.country = Some("JP".into());
        let ctx = SelectCtx {
            strategy: Strategy::Round,
            directives: d,
            ..Default::default()
        };
        assert!(matches!(
            s.select(&snap, &ctx, &NoConnCount),
            Err(SelectError::NoMatch(_))
        ));
    }

    #[test]
    fn exclude_supports_retry() {
        let s = Selector::new();
        let snap = snap3();
        let ctx = SelectCtx {
            strategy: Strategy::Round,
            exclude: vec!["a".into(), "b".into()],
            ..Default::default()
        };
        assert_eq!(s.select(&snap, &ctx, &NoConnCount).unwrap().id, "c");

        let ctx_all = SelectCtx {
            strategy: Strategy::Round,
            exclude: vec!["a".into(), "b".into(), "c".into()],
            ..Default::default()
        };
        assert!(matches!(
            s.select(&snap, &ctx_all, &NoConnCount),
            Err(SelectError::AllExcluded)
        ));
    }

    #[test]
    fn hash_is_stable_for_same_key() {
        let s = Selector::new();
        let snap = snap3();
        let ctx = SelectCtx {
            strategy: Strategy::Hash,
            hash_key: Some("session-42".into()),
            ..Default::default()
        };
        let first = s.select(&snap, &ctx, &NoConnCount).unwrap().id.clone();
        for _ in 0..20 {
            assert_eq!(s.select(&snap, &ctx, &NoConnCount).unwrap().id, first);
        }
    }

    #[test]
    fn leastconn_uses_conn_counts() {
        struct C;
        impl ConnCount for C {
            fn active(&self, id: &NodeId) -> i64 {
                match id.as_str() {
                    "a" => 10,
                    "b" => 3,
                    _ => 7,
                }
            }
        }
        let s = Selector::new();
        let snap = snap3();
        let ctx = SelectCtx {
            strategy: Strategy::Leastconn,
            ..Default::default()
        };
        assert_eq!(s.select(&snap, &ctx, &C).unwrap().id, "b");
    }

    #[test]
    fn empty_pool_falls_back_to_backup() {
        let s = Selector::new();
        let snap = RouteSnapshot::build(1, vec![], vec![node("z", "9.9.9.9", 100, None, 10.0)]);
        let ctx = SelectCtx {
            strategy: Strategy::Round,
            allow_backup: true,
            ..Default::default()
        };
        assert_eq!(s.select(&snap, &ctx, &NoConnCount).unwrap().id, "z");

        let ctx_no = SelectCtx {
            allow_backup: false,
            ..Default::default()
        };
        assert!(matches!(
            s.select(&snap, &ctx_no, &NoConnCount),
            Err(SelectError::EmptyPool)
        ));
    }

    #[test]
    fn weighted_respects_weights() {
        let snap = RouteSnapshot::build(
            1,
            vec![
                node("a", "1.1.1.1", 10, Some(100.0), 50.0),
                node("b", "2.2.2.2", 90, Some(100.0), 50.0),
            ],
            vec![],
        );
        let s = Selector::new();
        let ctx = SelectCtx {
            strategy: Strategy::Weighted,
            ..Default::default()
        };
        let mut b_count = 0;
        for _ in 0..20_000 {
            if s.select(&snap, &ctx, &NoConnCount).unwrap().id == "b" {
                b_count += 1;
            }
        }
        let ratio = b_count as f64 / 20_000.0;
        assert!((ratio - 0.9).abs() < 0.03, "ratio={ratio}");
    }
}
