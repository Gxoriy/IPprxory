//! 生命周期守护：24h TTL → 停止分配 → 排空 → 强制关闭 → 移除。
//!
//! 每 `lifecycle_tick_secs` 跑一轮，纯控制面操作，不阻塞数据面。

use crate::Pool;
use iprelay_core::metrics::{self, names};
use iprelay_core::types::NodeState;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

/// 一轮生命周期检查的结果（便于测试与观测）
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct TickReport {
    /// 进入 DRAINING（临期停止分配）
    pub entered_draining: usize,
    /// grace 期满被强制关闭连接的节点数
    pub force_closed: usize,
    /// 强制关闭时仍存活的连接总数
    pub force_closed_conns: i64,
    /// 从池中移除的节点数
    pub removed: usize,
    /// DEAD 超过保留期被清理的节点数
    pub gc_dead: usize,
}

impl Pool {
    /// 执行一轮生命周期检查。
    ///
    /// 时间线（`E` = expire_at，`W` = pre_expire_stop_alloc_secs，`G` = drain_grace_secs）：
    /// - `now >= E - W`：进入 DRAINING，快照里剔除（`Node::assignable` 已含此判断），存量连接继续；
    /// - `now >= E + G`：grace 期满 → 强制关闭并移除；
    /// - `now >= E` 且存量连接已归零 → 直接移除（不必等满 grace）。
    pub async fn lifecycle_tick(&self) -> TickReport {
        let cfg = self.config();
        let now = chrono::Utc::now().timestamp();
        let win = cfg.pool.pre_expire_stop_alloc_secs;
        let grace = cfg.pool.drain_grace_secs;
        let dead_keep = cfg.pool.dead_retention_secs;

        let mut rep = TickReport::default();
        let mut to_remove: Vec<String> = Vec::new();
        let mut changed = false;

        for mut e in self.nodes.iter_mut() {
            let n = e.value_mut();
            match n.state {
                NodeState::Removed => continue,
                NodeState::Dead => {
                    // DEAD 超过保留期直接清理，避免池子无限膨胀
                    if dead_keep > 0 && now - n.updated_at > dead_keep {
                        to_remove.push(n.id.clone());
                        rep.gc_dead += 1;
                    }
                    continue;
                }
                _ => {}
            }

            // ---- 阶段 1：临期 → DRAINING ----
            if n.state != NodeState::Draining && n.is_pre_expire(now, win) {
                n.state = NodeState::Draining;
                n.draining_since = Some(now);
                n.updated_at = now;
                rep.entered_draining += 1;
                changed = true;
                tracing::info!(
                    id = %n.id, endpoint = %n.endpoint(),
                    expire_in = n.expire_at - now,
                    "节点临期，停止分配新连接并开始排空"
                );
                metrics::counter(names::NODE_EXPIRED, &[("phase", "draining")]).inc();
            }

            if n.state != NodeState::Draining {
                continue;
            }

            // ---- 阶段 2：排空完成或 grace 超时 ----
            let live = self.conns.active(&n.id);
            if now >= n.expire_at && live <= 0 {
                // 存量已跑完，干净下线
                to_remove.push(n.id.clone());
                rep.removed += 1;
            } else if now >= n.expire_at + grace {
                // grace 期满仍有连接 → 强制关闭并计数上报
                if live > 0 {
                    rep.force_closed += 1;
                    rep.force_closed_conns += live;
                    self.forced_closed.fetch_add(live as u64, Ordering::Relaxed);
                    metrics::counter(names::FORCED_CLOSE, &[]).add(live as u64);
                    tracing::warn!(
                        id = %n.id, endpoint = %n.endpoint(), live,
                        "排空宽限期满，强制关闭存量连接"
                    );
                }
                to_remove.push(n.id.clone());
                rep.removed += 1;
            }
        }

        if !to_remove.is_empty() {
            if let Err(e) = self.delete(&to_remove).await {
                tracing::error!(error = %e, "移除过期节点失败");
            }
        } else if changed {
            self.rebuild_snapshot();
        }

        if rep != TickReport::default() {
            tracing::info!(?rep, "生命周期检查");
        }
        rep
    }
}

/// 启动后台守护：生命周期检查 + 定期刷盘 + GC + 指标同步
pub fn spawn(pool: Arc<Pool>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let cfg = pool.config();
        let tick = Duration::from_secs(cfg.pool.lifecycle_tick_secs.max(1));
        let flush = Duration::from_secs(cfg.storage.flush_interval_secs.max(1));

        let mut t_life = tokio::time::interval(tick);
        let mut t_flush = tokio::time::interval(flush);
        let mut t_gc = tokio::time::interval(Duration::from_secs(3600));
        t_life.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        t_flush.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                _ = t_life.tick() => {
                    pool.lifecycle_tick().await;
                    let s = pool.stats();
                    metrics::gauge(names::NODES, &[("state", "healthy")]).set(s.healthy as i64);
                    metrics::gauge(names::NODES, &[("state", "degraded")]).set(s.degraded as i64);
                    metrics::gauge(names::NODES, &[("state", "dead")]).set(s.dead as i64);
                    metrics::gauge(names::NODES, &[("state", "pending")]).set(s.pending as i64);
                    metrics::gauge(names::NODES, &[("state", "draining")]).set(s.draining as i64);
                    metrics::gauge(names::CONN_ACTIVE, &[]).set(s.active_conns as i64);
                }
                _ = t_flush.tick() => {
                    pool.flush().await;
                }
                _ = t_gc.tick() => {
                    let c = pool.config();
                    if let Err(e) = pool.store()
                        .gc(c.storage.probe_retention_secs, c.compliance.audit_retention_days)
                        .await
                    {
                        tracing::warn!(error = %e, "GC 失败");
                    }
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use iprelay_core::config::Config;
    use iprelay_core::types::{Health, Node, UpstreamProto};
    use iprelay_store::Store;

    async fn mkpool(cfg: Config) -> Arc<Pool> {
        static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "iprelay-life-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            n
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::connect("", dir.to_str().unwrap(), "k").await.unwrap();
        Pool::new(cfg, store).await
    }

    fn node(id: &str, expire_at: i64) -> Node {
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
            state: NodeState::Healthy,
            created_at: 0,
            updated_at: chrono::Utc::now().timestamp(),
            expire_at,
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

    #[tokio::test]
    async fn pre_expire_enters_draining_and_leaves_snapshot() {
        let mut cfg = Config::default();
        cfg.pool.pre_expire_stop_alloc_secs = 300;
        cfg.pool.drain_grace_secs = 60;
        let p = mkpool(cfg).await;

        let now = chrono::Utc::now().timestamp();
        // 100 秒后到期 → 已进入 300s 停止分配窗口
        let mut n = node("a", now + 100);
        n.health.on_success(50.0, now);
        p.import(vec![n.clone()]).await.unwrap();
        // 导入时 assignable 已因临期为 false
        assert_eq!(p.snapshot().nodes.len(), 0, "临期节点不应出现在路由快照");

        let rep = p.lifecycle_tick().await;
        assert_eq!(rep.entered_draining, 1);
        assert_eq!(p.get("a").unwrap().state, NodeState::Draining);
        assert!(p.get("a").unwrap().draining_since.is_some());
    }

    #[tokio::test]
    async fn expired_with_no_conns_is_removed_immediately() {
        let p = mkpool(Config::default()).await;
        let now = chrono::Utc::now().timestamp();
        p.import(vec![node("a", now - 10)]).await.unwrap();

        // 第一轮：进入 DRAINING 并立即判定无存量连接 → 移除
        let rep = p.lifecycle_tick().await;
        assert_eq!(rep.entered_draining, 1);
        assert_eq!(rep.removed, 1);
        assert!(p.get("a").is_none(), "已到期且无连接的节点应被移除");
    }

    #[tokio::test]
    async fn grace_period_holds_node_until_timeout_then_force_closes() {
        let mut cfg = Config::default();
        cfg.pool.drain_grace_secs = 60;
        let p = mkpool(cfg).await;
        let now = chrono::Utc::now().timestamp();

        // 刚过期
        p.import(vec![node("a", now - 1)]).await.unwrap();
        let _g = p.conns.acquire(&"a".to_string()); // 模拟一条存量连接

        let rep = p.lifecycle_tick().await;
        assert_eq!(rep.entered_draining, 1);
        assert_eq!(rep.removed, 0, "grace 期内应保留节点让存量连接跑完");
        assert_eq!(p.get("a").unwrap().state, NodeState::Draining);

        // 把到期时间推到 grace 之外，模拟宽限期满
        {
            let mut e = p.nodes.get_mut("a").unwrap();
            e.expire_at = now - 3600;
        }
        let rep2 = p.lifecycle_tick().await;
        assert_eq!(rep2.force_closed, 1);
        assert_eq!(rep2.force_closed_conns, 1);
        assert!(p.get("a").is_none());
        assert_eq!(p.forced_closed.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn renew_pulls_node_back_from_draining() {
        let p = mkpool(Config::default()).await;
        let now = chrono::Utc::now().timestamp();
        let mut n = node("a", now + 60);
        n.health.on_success(50.0, now);
        p.import(vec![n]).await.unwrap();
        p.lifecycle_tick().await;
        assert_eq!(p.get("a").unwrap().state, NodeState::Draining);

        assert!(p.renew("a", Some(86400)));
        let got = p.get("a").unwrap();
        assert_eq!(got.state, NodeState::Pending);
        assert!(got.draining_since.is_none());
        assert!(got.expire_at > now + 86000);
    }
}
