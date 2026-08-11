//! 探测调度器：时间轮 + 抖动 + 自适应降频 + 模式热切换。
//!
//! 调度器不直接依赖 `iprelay-pool`（避免循环依赖），而是通过 [`ProbeTarget`] trait
//! 反向拿节点、回写结果。

use crate::{ProbeRecord, Prober};
use iprelay_core::config::ProbeCfg;
use iprelay_core::types::{Node, NodeState, ProbeLevel, ProbeMode};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// 调度器与池之间的桥。全部同步方法，避免引入 async-trait。
pub trait ProbeTarget: Send + Sync + 'static {
    /// 当前需要参与探测的节点快照（已排除 REMOVED）
    fn nodes_for_probe(&self) -> Vec<Node>;
    /// 回写一批探测结果（由池负责更新健康度 / 状态机 / 落库）
    fn apply_outcomes(&self, records: Vec<ProbeRecord>);
    /// 读取当前探测配置（支持运行时热切换）
    fn probe_cfg(&self) -> ProbeCfg;
}

#[derive(Clone)]
pub struct SchedulerHandle {
    stop: Arc<AtomicBool>,
    /// 手动触发一轮全量探测
    kick: tokio::sync::mpsc::UnboundedSender<Vec<String>>,
}

impl SchedulerHandle {
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
    /// 立即探测指定节点（空 = 全部）。导入后立即测活走这里。
    pub fn kick(&self, ids: Vec<String>) {
        let _ = self.kick.send(ids);
    }
}

pub struct ProbeScheduler;

impl ProbeScheduler {
    /// 启动调度循环，返回句柄。
    pub fn spawn<T: ProbeTarget>(target: Arc<T>, prober: Prober) -> SchedulerHandle {
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Vec<String>>();
        let handle = SchedulerHandle {
            stop: stop.clone(),
            kick: tx,
        };

        tokio::spawn(async move {
            // (node_id, level) -> 下次到期时间戳
            let mut due: HashMap<(String, u8), i64> = HashMap::new();
            let mut last_full: i64 = 0;
            let mut ticker = tokio::time::interval(Duration::from_secs(1));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

            loop {
                tokio::select! {
                    _ = ticker.tick() => {}
                    Some(ids) = rx.recv() => {
                        // 手动触发：立刻对这批节点做一次 L1（有业务响应，比 L0 更可信）
                        let cfg = target.probe_cfg();
                        let nodes = target.nodes_for_probe();
                        let sel: Vec<Node> = if ids.is_empty() {
                            nodes
                        } else {
                            let set: std::collections::HashSet<_> = ids.into_iter().collect();
                            nodes.into_iter().filter(|n| set.contains(&n.id)).collect()
                        };
                        if !sel.is_empty() {
                            tracing::info!(count = sel.len(), "手动触发探测");
                            let recs = run_batch(&prober, &sel, ProbeLevel::L1, &cfg).await;
                            target.apply_outcomes(recs);
                        }
                        continue;
                    }
                }

                if stop.load(Ordering::Relaxed) {
                    tracing::info!("探测调度器退出");
                    break;
                }

                let cfg = target.probe_cfg();
                if !cfg.enabled {
                    continue;
                }
                let now = chrono::Utc::now().timestamp();
                let nodes = target.nodes_for_probe();
                if nodes.is_empty() {
                    continue;
                }

                match cfg.mode {
                    // ---------------- Full：按时全量 ----------------
                    ProbeMode::Full => {
                        if now - last_full < cfg.full_interval_secs as i64 {
                            continue;
                        }
                        last_full = now;
                        tracing::debug!(count = nodes.len(), "全量探测开始");
                        let recs = run_full(&prober, &nodes, &cfg).await;
                        target.apply_outcomes(recs);
                    }

                    // ---------------- Tiered：分级 + 被动 ----------------
                    ProbeMode::Tiered => {
                        let mut batch: Vec<(Node, ProbeLevel)> = Vec::new();
                        for n in &nodes {
                            // DEAD 节点只做低频复活探测（L0，成本最低）
                            if n.state == NodeState::Dead {
                                let k = (n.id.clone(), 9u8);
                                if is_due(&mut due, k, now, cfg.dead_recheck_secs) {
                                    batch.push((n.clone(), ProbeLevel::L0));
                                }
                                continue;
                            }
                            if n.disabled || n.state == NodeState::Removed {
                                continue;
                            }

                            // 自适应降频：连续成功越多，探测越稀疏（上限 4 倍）
                            let f = adaptive_factor(
                                n.health.consecutive_success,
                                cfg.adaptive_success_threshold,
                            );

                            // L2 > L1 > L0 择一执行，避免同节点一秒内多次探测
                            if is_due(
                                &mut due,
                                (n.id.clone(), 2),
                                now,
                                (cfg.l2_interval_secs as f64 * f) as u64,
                            ) {
                                batch.push((n.clone(), ProbeLevel::L2));
                            } else if is_due(
                                &mut due,
                                (n.id.clone(), 1),
                                now,
                                (cfg.l1_interval_secs as f64 * f) as u64,
                            ) {
                                batch.push((n.clone(), ProbeLevel::L1));
                            } else if is_due(
                                &mut due,
                                (n.id.clone(), 0),
                                now,
                                (cfg.l0_interval_secs as f64 * f) as u64,
                            ) {
                                batch.push((n.clone(), ProbeLevel::L0));
                            }
                        }

                        if batch.is_empty() {
                            continue;
                        }
                        tracing::debug!(count = batch.len(), "分级探测批次");
                        let futs = batch.into_iter().map(|(n, lv)| {
                            let p = prober.clone();
                            let c = cfg.clone();
                            async move { p.probe_level(&n, lv, &c).await }
                        });
                        let recs = futures::future::join_all(futs).await;
                        target.apply_outcomes(recs);
                    }
                }

                // 清理已消失节点的时间轮条目，避免内存泄漏
                if due.len() > nodes.len() * 4 + 1024 {
                    let alive: std::collections::HashSet<&str> =
                        nodes.iter().map(|n| n.id.as_str()).collect();
                    due.retain(|(id, _), _| alive.contains(id.as_str()));
                }
            }
        });

        handle
    }
}

async fn run_full(prober: &Prober, nodes: &[Node], cfg: &ProbeCfg) -> Vec<ProbeRecord> {
    let futs = nodes.iter().map(|n| {
        let p = prober.clone();
        let n = n.clone();
        let c = cfg.clone();
        async move { p.probe_full(&n, &c).await }
    });
    futures::future::join_all(futs).await
}

async fn run_batch(
    prober: &Prober,
    nodes: &[Node],
    level: ProbeLevel,
    cfg: &ProbeCfg,
) -> Vec<ProbeRecord> {
    let futs = nodes.iter().map(|n| {
        let p = prober.clone();
        let n = n.clone();
        let c = cfg.clone();
        async move { p.probe_level(&n, level, &c).await }
    });
    futures::future::join_all(futs).await
}

/// 到期判定 + 写回下次到期时间（带 ±20% 抖动，避免 5 万节点同秒惊群）
fn is_due(due: &mut HashMap<(String, u8), i64>, key: (String, u8), now: i64, interval: u64) -> bool {
    if interval == 0 {
        return false;
    }
    match due.get(&key) {
        Some(&t) if now < t => false,
        _ => {
            due.insert(key, now + jitter(interval));
            true
        }
    }
}

fn jitter(interval: u64) -> i64 {
    use rand::Rng;
    let base = interval as f64;
    let d = rand::thread_rng().gen_range(-0.2..0.2);
    ((base * (1.0 + d)).max(1.0)) as i64
}

/// 连续成功 N 次后逐步降频，最多 4 倍间隔
fn adaptive_factor(consecutive_success: u32, threshold: u32) -> f64 {
    if threshold == 0 || consecutive_success < threshold {
        return 1.0;
    }
    let steps = (consecutive_success / threshold.max(1)) as f64;
    (1.0 + steps).min(4.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn due_gate_blocks_until_interval_passes() {
        let mut due = HashMap::new();
        let k = ("n".to_string(), 0u8);
        assert!(is_due(&mut due, k.clone(), 1000, 60)); // 首次一定到期
        assert!(!is_due(&mut due, k.clone(), 1001, 60)); // 立即再问 → 未到期
        assert!(is_due(&mut due, k, 1000 + 100, 60)); // 超过最大抖动区间 → 到期
    }

    #[test]
    fn due_gate_zero_interval_never_fires() {
        let mut due = HashMap::new();
        assert!(!is_due(&mut due, ("n".into(), 0), 1, 0));
    }

    #[test]
    fn jitter_within_20_percent() {
        for _ in 0..200 {
            let j = jitter(100);
            assert!((80..=120).contains(&j), "jitter 越界: {j}");
        }
    }

    #[test]
    fn adaptive_slows_down_healthy_nodes() {
        assert_eq!(adaptive_factor(0, 10), 1.0);
        assert_eq!(adaptive_factor(9, 10), 1.0);
        assert_eq!(adaptive_factor(10, 10), 2.0);
        assert_eq!(adaptive_factor(30, 10), 4.0);
        assert_eq!(adaptive_factor(1000, 10), 4.0); // 封顶
    }
}
