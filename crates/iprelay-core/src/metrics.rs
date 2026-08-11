//! 极简 Prometheus 指标注册表（自研，零外部依赖）。
//!
//! 之所以不用 `metrics` + `metrics-exporter-prometheus`：
//! 1) 版本耦合脆弱；2) 我们只需要 counter/gauge 两种类型；
//! 3) 需要完全掌控指标命名（对齐 moproxy 命名风格）。

use parking_lot::RwLock;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetricKind {
    Counter,
    Gauge,
}

#[derive(Debug)]
struct Series {
    kind: MetricKind,
    help: &'static str,
    /// labels(已排序序列化) -> 值
    values: RwLock<BTreeMap<String, Arc<AtomicI64>>>,
}

#[derive(Debug, Default)]
pub struct Registry {
    series: RwLock<BTreeMap<&'static str, Arc<Series>>>,
}

static REGISTRY: OnceLock<Registry> = OnceLock::new();

pub fn registry() -> &'static Registry {
    REGISTRY.get_or_init(Registry::default)
}

impl Registry {
    fn entry(&self, name: &'static str, kind: MetricKind, help: &'static str) -> Arc<Series> {
        if let Some(s) = self.series.read().get(name) {
            return s.clone();
        }
        let mut w = self.series.write();
        w.entry(name)
            .or_insert_with(|| {
                Arc::new(Series {
                    kind,
                    help,
                    values: RwLock::new(BTreeMap::new()),
                })
            })
            .clone()
    }

    fn cell(&self, name: &'static str, kind: MetricKind, help: &'static str, labels: &[(&str, &str)]) -> Arc<AtomicI64> {
        let s = self.entry(name, kind, help);
        let key = encode_labels(labels);
        if let Some(v) = s.values.read().get(&key) {
            return v.clone();
        }
        let mut w = s.values.write();
        w.entry(key).or_insert_with(|| Arc::new(AtomicI64::new(0))).clone()
    }

    /// 输出 Prometheus 文本格式
    pub fn render(&self) -> String {
        let mut out = String::with_capacity(4096);
        let series = self.series.read();
        for (name, s) in series.iter() {
            let _ = writeln!(out, "# HELP {name} {}", s.help);
            let _ = writeln!(
                out,
                "# TYPE {name} {}",
                match s.kind {
                    MetricKind::Counter => "counter",
                    MetricKind::Gauge => "gauge",
                }
            );
            for (labels, v) in s.values.read().iter() {
                let val = v.load(Ordering::Relaxed);
                if labels.is_empty() {
                    let _ = writeln!(out, "{name} {val}");
                } else {
                    let _ = writeln!(out, "{name}{{{labels}}} {val}");
                }
            }
        }
        out
    }
}

fn encode_labels(labels: &[(&str, &str)]) -> String {
    if labels.is_empty() {
        return String::new();
    }
    let mut pairs: Vec<(&str, &str)> = labels.to_vec();
    pairs.sort_by_key(|(k, _)| *k);
    pairs
        .iter()
        .map(|(k, v)| format!("{k}=\"{}\"", escape(v)))
        .collect::<Vec<_>>()
        .join(",")
}

fn escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n")
}

// --------------------------- 便捷 API ---------------------------

pub fn counter_add(name: &'static str, help: &'static str, labels: &[(&str, &str)], delta: u64) {
    registry()
        .cell(name, MetricKind::Counter, help, labels)
        .fetch_add(delta as i64, Ordering::Relaxed);
}

pub fn counter_inc(name: &'static str, help: &'static str, labels: &[(&str, &str)]) {
    counter_add(name, help, labels, 1);
}

pub fn gauge_set(name: &'static str, help: &'static str, labels: &[(&str, &str)], value: i64) {
    registry()
        .cell(name, MetricKind::Gauge, help, labels)
        .store(value, Ordering::Relaxed);
}

pub fn gauge_add(name: &'static str, help: &'static str, labels: &[(&str, &str)], delta: i64) {
    registry()
        .cell(name, MetricKind::Gauge, help, labels)
        .fetch_add(delta, Ordering::Relaxed);
}

pub fn render() -> String {
    registry().render()
}

// --------------------------- 句柄式 API ---------------------------
// 调用点更短：`metrics::counter(names::X, &[("k","v")]).inc()`

pub struct CounterHandle(Arc<AtomicI64>);

impl CounterHandle {
    pub fn inc(&self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
    pub fn add(&self, delta: u64) {
        self.0.fetch_add(delta as i64, Ordering::Relaxed);
    }
}

pub struct GaugeHandle(Arc<AtomicI64>);

impl GaugeHandle {
    pub fn set(&self, v: i64) {
        self.0.store(v, Ordering::Relaxed);
    }
    pub fn add(&self, delta: i64) {
        self.0.fetch_add(delta, Ordering::Relaxed);
    }
    pub fn get(&self) -> i64 {
        self.0.load(Ordering::Relaxed)
    }
}

pub fn counter(name: &'static str, labels: &[(&str, &str)]) -> CounterHandle {
    CounterHandle(registry().cell(name, MetricKind::Counter, "", labels))
}

pub fn gauge(name: &'static str, labels: &[(&str, &str)]) -> GaugeHandle {
    GaugeHandle(registry().cell(name, MetricKind::Gauge, "", labels))
}

// --------------------------- 指标名常量 ---------------------------

pub mod names {
    pub const CONN_TOTAL: &str = "iprelay_connections_total";
    pub const CONN_ACTIVE: &str = "iprelay_active_connections";
    pub const BYTES_TOTAL: &str = "iprelay_bytes_total";
    pub const UPSTREAM_DIAL: &str = "iprelay_upstream_dial_total";
    pub const PROBE_TOTAL: &str = "iprelay_probe_total";
    pub const PROBE_BYTES: &str = "iprelay_probe_bytes_total";
    pub const PROBE_LATENCY_SUM: &str = "iprelay_probe_latency_ms_sum";
    pub const NODES: &str = "iprelay_nodes";
    pub const NODES_IMPORTED: &str = "iprelay_nodes_imported_total";
    pub const NODE_STATE_CHANGE: &str = "iprelay_node_state_change_total";
    pub const POOL_ASSIGNABLE: &str = "iprelay_pool_assignable";
    pub const NODE_EXPIRED: &str = "iprelay_node_expired_total";
    pub const FORCED_CLOSE: &str = "iprelay_forced_close_total";
    pub const SNAPSHOT_GEN: &str = "iprelay_snapshot_generation";
    pub const SELECT_FAIL: &str = "iprelay_select_failure_total";
    pub const COMPLIANCE_BLOCK: &str = "iprelay_compliance_block_total";
}

/// 简易活跃连接 RAII 计数器
pub struct ActiveConnGuard {
    inbound: &'static str,
}

impl ActiveConnGuard {
    pub fn new(inbound: &'static str) -> Self {
        gauge_add(
            names::CONN_ACTIVE,
            "当前活跃连接数",
            &[("inbound", inbound)],
            1,
        );
        ActiveConnGuard { inbound }
    }
}

impl Drop for ActiveConnGuard {
    fn drop(&mut self) {
        gauge_add(
            names::CONN_ACTIVE,
            "当前活跃连接数",
            &[("inbound", self.inbound)],
            -1,
        );
    }
}

/// 全局字节计数（用于池统计快速读取）
pub static BYTES_UP: AtomicU64 = AtomicU64::new(0);
pub static BYTES_DOWN: AtomicU64 = AtomicU64::new(0);
pub static CONNS_TOTAL: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_contains_metrics() {
        counter_inc("iprelay_test_counter", "测试计数", &[("a", "1")]);
        counter_inc("iprelay_test_counter", "测试计数", &[("a", "1")]);
        gauge_set("iprelay_test_gauge", "测试量", &[], 42);
        let out = render();
        assert!(out.contains("iprelay_test_counter{a=\"1\"} 2"));
        assert!(out.contains("iprelay_test_gauge 42"));
        assert!(out.contains("# TYPE iprelay_test_counter counter"));
    }

    #[test]
    fn labels_sorted_and_escaped() {
        assert_eq!(encode_labels(&[("b", "2"), ("a", "1")]), "a=\"1\",b=\"2\"");
        assert_eq!(encode_labels(&[("k", "a\"b")]), "k=\"a\\\"b\"");
    }
}
