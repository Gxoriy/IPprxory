//! 订阅同步编排（P0.5）。
//!
//! 把「拉取 → 解析 → 增量落库 → 清理下线节点 → 记录同步结果」封装成单一入口，
//! 供 CLI、管理 API、定时刷新器复用，避免各端逻辑分叉。
//!
//! 设计要点：
//! - **增量同步**：解析结果按节点 ID 与库内该订阅已有节点求差，仅删除「库里有、这次没有」的节点；
//!   仍存在的节点沿用旧的健康度 / 状态，避免每次刷新都重置探测成绩。
//! - **桥接端口**：订阅同步直接走 `store.upsert_nodes`，不经过 `pool.import` 的 `assign_ports`；
//!   桥接端口由 `Pool::reload_from_store`（同步后会触发）统一分配并落库，本模块无需在此处理。
//! - **失败可观测**：拉取 / 解析 / 落库任意一步失败都写回 `subscriptions.last_status/last_error`。

use crate::geo::enrich_nodes_geo;
use crate::{fetch::fetch_subscription_text, parse_any, ParsedNode};
use iprelay_core::types::{Health, Node, NodeState, Subscription};
use iprelay_store::Store;
use std::collections::{HashMap, HashSet};

/// 单次订阅同步结果
#[derive(Debug, Clone, Default)]
pub struct SyncReport {
    /// 解析出的节点总数（含跳过的）
    pub fetched: usize,
    /// 新增节点数
    pub inserted: usize,
    /// 更新节点数
    pub updated: usize,
    /// 落库失败数
    pub failed: usize,
    /// 本次被清理的下线节点数
    pub removed: usize,
    /// 解析跳过的 (节点名, 原因)
    pub skipped: Vec<(String, String)>,
    /// "ok" | "partial" | "error"
    pub status: String,
    /// 失败 / 部分成功时的说明
    pub error: Option<String>,
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// 拉取并同步一个订阅。
///
/// 调用前应已把 `sub` 落库（`upsert_subscription`），本函数只负责节点同步与结果回写。
pub async fn sync_subscription(
    store: &Store,
    sub: &Subscription,
    ttl: i64,
    timeout_ms: u64,
) -> SyncReport {
    let text = match fetch_subscription_text(&sub.url, &sub.user_agent, timeout_ms).await {
        Ok(t) => t,
        Err(e) => return fail(store, sub, e.to_string()).await,
    };
    sync_subscription_text(store, sub, &text, ttl).await
}

/// 用已准备好的订阅文本同步（CLI 的 `--file` 走这条，避免重复拉取）。
pub async fn sync_subscription_text(
    store: &Store,
    sub: &Subscription,
    text: &str,
    ttl: i64,
) -> SyncReport {
    let parsed = match parse_any(text) {
        Ok(p) => p,
        Err(e) => return fail(store, sub, format!("解析失败: {e}")).await,
    };

    let mut report = SyncReport {
        fetched: parsed.nodes.len(),
        skipped: parsed.skipped.clone(),
        ..Default::default()
    };

    // 旧节点档案：保留健康度 / 状态 / 创建时间，避免刷新重置探测成绩
    let existing = store
        .nodes_by_subscription(&sub.id)
        .await
        .unwrap_or_default();
    let old: HashMap<String, (Health, NodeState, i64)> = existing
        .iter()
        .map(|n| (n.id.clone(), (n.health.clone(), n.state, n.created_at)))
        .collect();

    let mut new_nodes: Vec<Node> = parsed
        .nodes
        .into_iter()
        .map(|n: ParsedNode| {
            let mut node = n.into_node(Some(sub.id.as_str()), ttl, None);
            if let Some((h, st, ca)) = old.get(&node.id) {
                node.health = h.clone();
                node.state = *st;
                node.created_at = *ca;
            }
            node
        })
        .collect();
    // 批量同步后回填地理信息（best-effort：任一节点定位失败仅记日志，不阻塞落库）
    enrich_nodes_geo(&mut new_nodes).await;
    let new_ids: HashSet<String> = new_nodes.iter().map(|n| n.id.clone()).collect();

    // 清理下线节点：库里有、这次解析没有的
    let removed: Vec<String> = existing
        .iter()
        .filter(|n| !new_ids.contains(&n.id))
        .map(|n| n.id.clone())
        .collect();
    if !removed.is_empty() {
        if let Ok(n) = store.delete_nodes(&removed).await {
            report.removed = n as usize;
        }
    }

    // 落库（批量 upsert）
    match store.upsert_nodes(&new_nodes).await {
        Ok(res) => {
            report.inserted = res.inserted;
            report.updated = res.updated;
            report.failed = res.failed;
        }
        Err(e) => return fail(store, sub, format!("落库失败: {e}")).await,
    }

    report.status = if report.skipped.is_empty() {
        "ok".to_string()
    } else {
        report.error = Some(format!("{} 个节点无法解析（已跳过）", report.skipped.len()));
        "partial".to_string()
    };

    let _ = store
        .update_sub_sync_result(
            &sub.id,
            Some(now()),
            &report.status,
            report.error.as_deref(),
            report.inserted + report.updated,
        )
        .await;

    report
}

async fn fail(store: &Store, sub: &Subscription, msg: String) -> SyncReport {
    let _ = store
        .update_sub_sync_result(&sub.id, Some(now()), "error", Some(&msg), 0)
        .await;
    SyncReport {
        status: "error".to_string(),
        error: Some(msg),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iprelay_core::types::Subscription;

    async fn tmp_store() -> iprelay_store::Store {
        let dir = std::env::temp_dir().join(format!("iprelay-subtest-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        iprelay_store::Store::connect("", dir.to_str().unwrap(), "test-key")
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn sync_text_persists_nodes_and_prunes() {
        let store = tmp_store().await;

        // 用项目内置样本（data/节点.yml，38 个代理）
        let manifest = std::env::var("CARGO_MANIFEST_DIR").unwrap();
        let yml = std::path::Path::new(&manifest).join("../../data/节点.yml");
        let text = std::fs::read_to_string(&yml).expect("读取 data/节点.yml 失败");

        let sub = Subscription {
            id: "sub-test".into(),
            name: "样本机场".into(),
            url: "https://example.com/sub?token=abcdefghijklmnop".into(),
            format: iprelay_core::types::SubFormat::Clash,
            user_agent: String::new(),
            interval_secs: 0,
            enabled: true,
            token_mask: Some("abcdef…mnop".into()),
            last_sync_at: None,
            last_status: "never".into(),
            last_error: None,
            node_count: 0,
            tags: vec![],
            created_at: 0,
            updated_at: 0,
        };
        store.upsert_subscription(&sub).await.unwrap();

        // 首次同步：全量落库
        let report = sync_subscription_text(&store, &sub, &text, 86_400).await;
        assert_ne!(report.status, "error", "同步不应失败：{:?}", report.error);
        assert!(report.inserted > 0, "应解析出节点");
        let nodes = store.nodes_by_subscription("sub-test").await.unwrap();
        assert_eq!(nodes.len(), report.inserted + report.updated);
        assert!(nodes.len() > 0);

        // 增量同步：用更小集合，应清理原下线节点
        let slim = "proxies:\n  - name: only-one\n    type: http\n    server: 1.2.3.4\n    port: 8080\n    tls: true\n";
        let report2 = sync_subscription_text(&store, &sub, slim, 86_400).await;
        assert_eq!(report2.removed, nodes.len(), "应清理原全部节点");
        let nodes2 = store.nodes_by_subscription("sub-test").await.unwrap();
        assert_eq!(nodes2.len(), 1, "仅剩 slim 中的 1 个节点");
    }
}
