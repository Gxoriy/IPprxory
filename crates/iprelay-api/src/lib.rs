//! iprelay-api —— 管理面 REST API（axum）+ 静态 Web UI 托管。
//!
//! 全部接口挂在 `/api` 前缀下；`/metrics`、`/healthz`、`/readyz` 走裸路径（对齐 Prometheus 约定）。
//!
//! ## 验收核心接口
//! - `POST /api/probe/check` —— **粘贴一批 `ip 端口 用户 密码` + 填一个测试网址 → 逐条返回是否可用**。
//!   可选 `import=true` 顺带入库。这是用户口述验收标准的直接实现。
//! - `POST /api/probe/url`   —— 对**池内已有**节点按需 URL 探测。
//! - `POST /api/config/probe-mode` —— 「按时全量 / 分级+被动」运行时热切换。

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use iprelay_core::config::Config;
use iprelay_core::crypto::mask;
use iprelay_core::parse;
use iprelay_core::types::{Credential, ExportMode, ExportToken, Node, ProbeMode, Strategy};
use iprelay_dataplane::DataPlane;
use iprelay_pool::{NodeFilter, Pool};
use iprelay_probe::{ProbeRecord, Prober, SchedulerHandle};
use iprelay_subscription::export::{build_entry_nodes, ExportFormat};
use iprelay_subscription::geo::enrich_nodes_geo;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::Arc;

#[derive(Clone)]
pub struct AppState {
    pub pool: Arc<Pool>,
    pub dp: Arc<DataPlane>,
    pub prober: Prober,
    pub sched: Option<SchedulerHandle>,
    pub started_at: i64,
}

// ---------------------------------------------------------------------------
// 错误包装
// ---------------------------------------------------------------------------

pub struct ApiError(StatusCode, String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "ok": false, "error": self.1 }))).into_response()
    }
}

impl From<String> for ApiError {
    fn from(s: String) -> Self {
        ApiError(StatusCode::INTERNAL_SERVER_ERROR, s)
    }
}

fn bad(msg: impl Into<String>) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, msg.into())
}

type ApiResult<T> = Result<T, ApiError>;

// ---------------------------------------------------------------------------
// 路由
// ---------------------------------------------------------------------------

pub fn router(state: AppState, web_dir: Option<&str>) -> Router {
    let api = Router::new()
        // 概览
        .route("/overview", get(overview))
        .route("/pool/stats", get(pool_stats))
        // 节点
        .route("/nodes", get(list_nodes))
        .route("/nodes/{id}", get(node_detail).delete(delete_node))
        .route("/nodes/{id}/probes", get(node_probes))
        .route("/nodes/{id}/disable", post(disable_node))
        .route("/nodes/{id}/renew", post(renew_node))
        .route("/nodes/{id}/test", post(test_node))
        .route("/nodes/batch", post(import_nodes))
        .route("/nodes/preview", post(preview_nodes))
        .route("/nodes/delete", post(delete_many))
        .route("/nodes/clear", post(clear_nodes))
        // 凭据
        .route("/credentials", get(list_creds).post(upsert_cred))
        .route("/credentials/{id}", delete(delete_cred))
        // 机场订阅（P0.5）
        .route("/subscriptions", get(list_subs).post(create_sub))
        .route("/subscriptions/{id}", get(get_sub).put(update_sub).delete(delete_sub))
        .route("/subscriptions/{id}/nodes", get(sub_nodes))
        .route("/subscriptions/{id}/sync", post(sync_sub))
        .route("/subscriptions/sync-all", post(sync_all_subs))
        // 导出订阅令牌（P3）
        .route("/exports", get(list_exports).post(create_export))
        .route("/exports/{token}", delete(delete_export).put(update_export))
        // 配置
        .route("/config", get(get_config))
        .route("/config/probe-mode", post(set_probe_mode))
        .route("/config/strategy", post(set_strategy))
        .route("/config/probe", post(set_probe_cfg))
        // 探测
        .route("/probe/check", post(probe_check))
        .route("/probe/url", post(probe_url))
        .route("/probe/kick", post(probe_kick))
        // 端到端可用性诊断（南向代理 → 机场节点 → 外网）
        .route("/diagnose/e2e", get(e2e_diagnose))
        .with_state(state.clone());

    let mut app = Router::new()
        .nest("/api", api)
        .route("/healthz", get(|| async { "ok" }))
        .route("/readyz", get(readyz))
        .route("/metrics", get(metrics_text))
        // 对外订阅分发（凭 token 本身鉴权，不走管理 Token）
        .route("/s/{token}", get(export_subscription))
        .with_state(state.clone())
        .layer(
            tower_http::cors::CorsLayer::new()
                .allow_origin(tower_http::cors::Any)
                .allow_methods(tower_http::cors::Any)
                .allow_headers(tower_http::cors::Any),
        );

    if let Some(dir) = web_dir {
        if std::path::Path::new(dir).exists() {
            let index = format!("{dir}/index.html");
            app = app.fallback_service(
                tower_http::services::ServeDir::new(dir)
                    .not_found_service(tower_http::services::ServeFile::new(index)),
            );
            tracing::info!(dir, "已托管 Web UI 静态资源");
        } else {
            tracing::warn!(dir, "Web UI 目录不存在，跳过静态托管（先执行 npm run build）");
        }
    }
    app
}

fn check_token(state: &AppState, h: &HeaderMap) -> Result<(), ApiError> {
    let want = state.pool.config().auth.admin_token;
    if want.is_empty() {
        return Ok(());
    }
    let got = h
        .get("x-admin-token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if got == want {
        Ok(())
    } else {
        Err(ApiError(StatusCode::UNAUTHORIZED, "管理 Token 无效".into()))
    }
}

// ---------------------------------------------------------------------------
// 概览 / 健康
// ---------------------------------------------------------------------------

async fn overview(State(s): State<AppState>) -> Json<serde_json::Value> {
    let cfg = s.pool.config();
    let stats = s.pool.stats();
    Json(json!({
        "ok": true,
        "stats": stats,
        "probe_mode": cfg.probe.mode.to_string(),
        "probe_enabled": cfg.probe.enabled,
        "strategy": format!("{:?}", cfg.selector.strategy).to_lowercase(),
        "snapshot_generation": s.pool.snapshot().generation,
        "listen": {
            "http": cfg.server.http_listen,
            "socks5": cfg.server.socks5_listen,
            "admin": cfg.server.admin_listen,
        },
        "ttl_secs": cfg.pool.default_ttl_secs,
        "forced_closed": s.pool.forced_closed.load(std::sync::atomic::Ordering::Relaxed),
        "uptime_secs": chrono::Utc::now().timestamp() - s.started_at,
    }))
}

async fn pool_stats(State(s): State<AppState>) -> Json<serde_json::Value> {
    Json(json!({ "ok": true, "stats": s.pool.stats() }))
}

async fn readyz(State(s): State<AppState>) -> Response {
    let st = s.pool.stats();
    if st.assignable > 0 {
        (StatusCode::OK, "ready").into_response()
    } else {
        (StatusCode::SERVICE_UNAVAILABLE, "无可用节点").into_response()
    }
}

async fn metrics_text() -> impl IntoResponse {
    (
        [("content-type", "text/plain; version=0.0.4")],
        iprelay_core::metrics::render(),
    )
}

// ---------------------------------------------------------------------------
// 节点
// ---------------------------------------------------------------------------

/// 出参脱敏：密码永不明文返回，只给掩码 + 一个可直接粘贴的 `proxy_url`
fn view(n: &Node) -> serde_json::Value {
    let mut v = serde_json::to_value(n).unwrap_or(json!({}));
    if let Some(o) = v.as_object_mut() {
        o.insert(
            "password".into(),
            json!(n.password.as_deref().map(mask).unwrap_or_default()),
        );
        o.insert("proxy_url".into(), json!(masked_url(n)));
    }
    v
}

fn masked_url(n: &Node) -> String {
    let scheme = match n.proto {
        iprelay_core::types::UpstreamProto::Http => "http",
        iprelay_core::types::UpstreamProto::Socks5 => "socks5h",
        iprelay_core::types::UpstreamProto::Direct => "direct",
    };
    match &n.username {
        Some(u) => format!("{scheme}://{u}:***@{}:{}", n.host, n.port),
        None => format!("{scheme}://{}:{}", n.host, n.port),
    }
}

async fn list_nodes(
    State(s): State<AppState>,
    Query(f): Query<NodeFilter>,
) -> Json<serde_json::Value> {
    let (list, total) = s.pool.query(&f);
    Json(json!({
        "ok": true,
        "total": total,
        "limit": f.limit,
        "offset": f.offset,
        "items": list.iter().map(view).collect::<Vec<_>>(),
    }))
}

async fn node_detail(
    State(s): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let n = s.pool.get(&id).ok_or_else(|| bad("节点不存在"))?;
    Ok(Json(json!({ "ok": true, "node": view(&n) })))
}

async fn node_probes(
    State(s): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let rows = s
        .pool
        .store()
        .recent_probes(&id, 50)
        .await
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({ "ok": true, "items": rows })))
}

/// 单节点测试请求：可选自定义测试网址
#[derive(Deserialize)]
pub struct TestNodeReq {
    /// 自定义测试网址（默认取配置 `probe.full_targets[0]`，再回退 `https://httpbin.org/ip`）
    pub url: Option<String>,
}

/// 单击测试单个节点：用该节点的出站代理访问目标网址，返回可达性 / 延迟 / 出口 IP。
async fn test_node(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<TestNodeReq>,
) -> ApiResult<Json<serde_json::Value>> {
    let node = s.pool.get(&id).ok_or_else(|| bad("节点不存在"))?;
    let cfg = s.pool.config();
    let url = match req.url {
        Some(u) => normalize_url(&u).ok_or_else(|| bad("测试网址不合法"))?,
        None => cfg
            .probe
            .full_targets
            .first()
            .cloned()
            .unwrap_or_else(|| "http://1.1.1.1/cdn-cgi/trace".to_string()),
    };
    let record = s.prober.probe_url(&node, &url).await;
    let o = &record.outcome;
    Ok(Json(json!({
        "ok": true,
        "node_id": node.id,
        "reachable": o.ok,
        "latency_ms": o.latency_ms,
        "http_status": o.http_status,
        "exit_ip": o.exit_ip,
        "error": o.error,
        "target": record.target,
    })))
}

#[derive(Deserialize)]
pub struct ImportReq {
    /// 多行文本，每行一个代理。支持空格 / 冒号 / 逗号 / Tab / URL 式
    pub text: String,
    /// 默认协议（行内未指定时使用）
    pub proto: Option<String>,
    /// 自定义 TTL（秒），默认取配置的 24h
    pub ttl_secs: Option<i64>,
    pub country: Option<String>,
    pub vendor: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    /// 导入后立即测活（默认 true）
    #[serde(default = "yes")]
    pub probe_now: bool,
}

fn yes() -> bool {
    true
}

fn parse_nodes(cfg: &Config, req: &ImportReq) -> (Vec<Node>, parse::ParseReport) {
    let (parsed, report) = parse::parse_batch(&req.text);
    let default_proto = req
        .proto
        .as_deref()
        .and_then(|p| p.parse().ok())
        .unwrap_or(cfg.pool.default_proto);
    let ttl = req.ttl_secs.unwrap_or(cfg.pool.default_ttl_secs);

    let nodes = parsed
        .into_iter()
        .map(|p| {
            let mut n = p.into_node(default_proto, ttl);
            if n.country.is_none() {
                n.country = req.country.clone();
            }
            if n.vendor.is_none() {
                n.vendor = req.vendor.clone();
            }
            for t in &req.tags {
                if !t.is_empty() && !n.tags.contains(t) {
                    n.tags.push(t.clone());
                }
            }
            n
        })
        .collect();
    (nodes, report)
}

/// 只解析不入库 —— 前端「导入预览」用
async fn preview_nodes(
    State(s): State<AppState>,
    Json(req): Json<ImportReq>,
) -> Json<serde_json::Value> {
    let cfg = s.pool.config();
    let (nodes, report) = parse_nodes(&cfg, &req);
    Json(json!({
        "ok": true,
        "report": report,
        "preview": nodes.iter().take(200).map(view).collect::<Vec<_>>(),
    }))
}

async fn import_nodes(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ImportReq>,
) -> ApiResult<Json<serde_json::Value>> {
    check_token(&s, &headers)?;
    let cfg = s.pool.config();
    let (mut nodes, report) = parse_nodes(&cfg, &req);
    if nodes.is_empty() {
        return Ok(Json(json!({
            "ok": true, "inserted": 0, "updated": 0,
            "failed": report.failed, "report": report,
        })));
    }
    // 批量导入后回填地理信息（best-effort：定位失败不影响入库）
    enrich_nodes_geo(&mut nodes).await;
    let ids: Vec<String> = nodes.iter().map(|n| n.id.clone()).collect();
    let res = s.pool.import(nodes).await?;

    let _ = s
        .pool
        .store()
        .audit("api", "import_nodes", "nodes", &format!("{res:?}"))
        .await;

    if req.probe_now && cfg.probe.probe_on_import {
        if let Some(h) = &s.sched {
            h.kick(ids);
        }
    }
    Ok(Json(json!({
        "ok": true,
        "inserted": res.inserted,
        "updated": res.updated,
        "failed": res.failed + report.failed,
        "report": report,
    })))
}

#[derive(Deserialize)]
pub struct IdsReq {
    pub ids: Vec<String>,
}

async fn delete_many(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<IdsReq>,
) -> ApiResult<Json<serde_json::Value>> {
    check_token(&s, &headers)?;
    let n = s.pool.delete(&req.ids).await?;
    Ok(Json(json!({ "ok": true, "deleted": n })))
}

async fn delete_node(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    check_token(&s, &headers)?;
    let n = s.pool.delete(&[id]).await?;
    Ok(Json(json!({ "ok": true, "deleted": n })))
}

async fn clear_nodes(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> ApiResult<Json<serde_json::Value>> {
    check_token(&s, &headers)?;
    let n = s.pool.clear().await?;
    Ok(Json(json!({ "ok": true, "deleted": n })))
}

#[derive(Deserialize)]
pub struct DisableReq {
    pub disabled: bool,
}

async fn disable_node(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<DisableReq>,
) -> ApiResult<Json<serde_json::Value>> {
    check_token(&s, &headers)?;
    if s.pool.set_disabled(&id, req.disabled) {
        Ok(Json(json!({ "ok": true })))
    } else {
        Err(bad("节点不存在"))
    }
}

#[derive(Deserialize)]
pub struct RenewReq {
    pub secs: Option<i64>,
}

async fn renew_node(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<RenewReq>,
) -> ApiResult<Json<serde_json::Value>> {
    check_token(&s, &headers)?;
    if s.pool.renew(&id, req.secs) {
        Ok(Json(json!({ "ok": true, "node": view(&s.pool.get(&id).unwrap()) })))
    } else {
        Err(bad("节点不存在"))
    }
}

// ---------------------------------------------------------------------------
// 机场订阅（P0.5）
// ---------------------------------------------------------------------------

/// 订阅同步拉取超时（毫秒）
const SYNC_TIMEOUT_MS: u64 = 20_000;

#[derive(Deserialize, Default)]
pub struct SubUpsert {
    pub id: Option<String>,
    pub name: String,
    pub url: String,
    pub format: Option<String>,
    #[serde(default)]
    pub user_agent: String,
    pub interval_secs: Option<i64>,
    /// 缺省视为 true（导入即启用并参与定时刷新，对齐 Clash 行为）
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub tags: Vec<String>,
}

fn now_secs() -> i64 {
    chrono::Utc::now().timestamp()
}

/// 从 url 中抽取 token 查询参数做掩码（仅展示前 6 后 4），避免回显明文
fn mask_token_in_url(url: &str) -> Option<String> {
    let q = url.split('?').nth(1)?;
    for kv in q.split('&') {
        let (k, v) = kv.split_once('=')?;
        if k.eq_ignore_ascii_case("token") && v.len() >= 10 {
            return Some(format!("{}…{}", &v[..6], &v[v.len() - 4..]));
        }
    }
    None
}

fn sub_to_value(sub: &iprelay_core::types::Subscription) -> serde_json::Value {
    let mut v = serde_json::to_value(sub).unwrap_or(serde_json::Value::Null);
    // url 可能含 token，回显时一并掩码，避免明文泄露
    if let Some(obj) = v.as_object_mut() {
        if let Some(url) = obj.get("url").and_then(|u| u.as_str()) {
            obj.insert("url_masked".into(), serde_json::Value::String(mask_sub_url(url)));
        }
    }
    v
}

/// 把 url 里 `token=真实值` 的真实值替换为掩码（其余字符不变）
fn mask_sub_url(url: &str) -> String {
    match url.split_once("token=") {
        None => url.to_string(),
        Some((head, tail)) => {
            let (tok, rest) = match tail.split_once('&') {
                Some((t, r)) => (t, format!("&{r}")),
                None => (tail, String::new()),
            };
            if tok.len() >= 10 {
                format!("{head}token={}…{}{}", &tok[..6], &tok[tok.len() - 4..], rest)
            } else {
                url.to_string()
            }
        }
    }
}

async fn list_subs(State(s): State<AppState>) -> ApiResult<Json<serde_json::Value>> {
    let subs = s
        .pool
        .store()
        .load_subscriptions()
        .await
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({
        "ok": true,
        "total": subs.len(),
        "items": subs.iter().map(sub_to_value).collect::<Vec<_>>(),
    })))
}

async fn get_sub(
    State(s): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let sub = s
        .pool
        .store()
        .get_subscription(&id)
        .await
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| bad("订阅不存在"))?;
    Ok(Json(json!({ "ok": true, "subscription": sub_to_value(&sub) })))
}

async fn create_sub(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<SubUpsert>,
) -> ApiResult<Json<serde_json::Value>> {
    check_token(&s, &headers)?;
    if req.url.trim().is_empty() {
        return Err(bad("订阅 url 不能为空"));
    }
    let format = match req.format.as_deref() {
        Some(f) => f.parse::<iprelay_core::types::SubFormat>().map_err(|e| bad(e.to_string()))?,
        None => iprelay_core::types::SubFormat::Auto,
    };
    let now = now_secs();
    let id = req
        .id
        .clone()
        .filter(|i| !i.is_empty())
        .unwrap_or_else(|| format!("sub-{}", uuid::Uuid::new_v4()));
    let sub = iprelay_core::types::Subscription {
        id: id.clone(),
        name: req.name.trim().to_string(),
        url: req.url.trim().to_string(),
        format,
        user_agent: req.user_agent.clone(),
        interval_secs: req.interval_secs.unwrap_or(3600),
        enabled: req.enabled.unwrap_or(true),
        token_mask: mask_token_in_url(&req.url),
        last_sync_at: None,
        last_status: "never".into(),
        last_error: None,
        node_count: 0,
        tags: req.tags.clone(),
        created_at: now,
        updated_at: now,
    };
    s.pool
        .store()
        .upsert_subscription(&sub)
        .await
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    // 导入即同步（P0 修复）：落库后立即后台拉取一次，使节点立即入库，
    // 无需用户手动点「同步」。失败只记日志，不阻塞创建响应。
    let sync_pool = s.pool.clone();
    let sync_sub = sub.clone();
    let sync_ttl = s.pool.config().pool.default_ttl_secs;
    tokio::spawn(async move {
        let report = iprelay_subscription::sync_subscription(
            sync_pool.store(),
            &sync_sub,
            sync_ttl,
            SYNC_TIMEOUT_MS,
        )
        .await;
        match report.status.as_str() {
            "error" => tracing::warn!(
                id = %sync_sub.id,
                error = report.error.as_deref().unwrap_or(""),
                "订阅创建后自动同步失败"
            ),
            _ => {
                tracing::info!(
                    id = %sync_sub.id,
                    inserted = report.inserted,
                    updated = report.updated,
                    removed = report.removed,
                    "订阅创建后自动同步完成"
                );
                sync_pool.reload_from_store().await;
            }
        }
    });

    Ok(Json(json!({ "ok": true, "subscription": sub_to_value(&sub) })))
}

async fn update_sub(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<SubUpsert>,
) -> ApiResult<Json<serde_json::Value>> {
    check_token(&s, &headers)?;
    let mut sub = s
        .pool
        .store()
        .get_subscription(&id)
        .await
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| bad("订阅不存在"))?;
    if !req.name.trim().is_empty() {
        sub.name = req.name.trim().to_string();
    }
    if !req.url.trim().is_empty() {
        sub.url = req.url.trim().to_string();
        sub.token_mask = mask_token_in_url(&req.url);
    }
    if let Some(f) = req.format.as_deref() {
        sub.format = f.parse::<iprelay_core::types::SubFormat>().map_err(|e| bad(e.to_string()))?;
    }
    if req.interval_secs.is_some() {
        sub.interval_secs = req.interval_secs.unwrap();
    }
    sub.user_agent = req.user_agent.clone();
    if req.enabled.is_some() {
        sub.enabled = req.enabled.unwrap();
    }
    sub.tags = req.tags.clone();
    sub.updated_at = now_secs();
    s.pool
        .store()
        .upsert_subscription(&sub)
        .await
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({ "ok": true, "subscription": sub_to_value(&sub) })))
}

async fn delete_sub(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    check_token(&s, &headers)?;
    let n = s
        .pool
        .store()
        .delete_subscription(&id)
        .await
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({ "ok": true, "deleted": n })))
}

async fn sub_nodes(
    State(s): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let nodes = s
        .pool
        .store()
        .nodes_by_subscription(&id)
        .await
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({
        "ok": true,
        "total": nodes.len(),
        "items": nodes.iter().map(view).collect::<Vec<_>>(),
    })))
}

async fn sync_sub(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    check_token(&s, &headers)?;
    let sub = s
        .pool
        .store()
        .get_subscription(&id)
        .await
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| bad("订阅不存在"))?;
    let ttl = s.pool.config().pool.default_ttl_secs;
    let report = iprelay_subscription::sync_subscription(s.pool.store(), &sub, ttl, SYNC_TIMEOUT_MS).await;
    // 同步后刷新内存节点池，使新节点立即参与转发
    s.pool.reload_from_store().await;
    Ok(Json(json!({
        "ok": report.status != "error",
        "report": {
            "status": report.status,
            "fetched": report.fetched,
            "inserted": report.inserted,
            "updated": report.updated,
            "failed": report.failed,
            "removed": report.removed,
            "skipped": report.skipped,
            "error": report.error,
        }
    })))
}

async fn sync_all_subs(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> ApiResult<Json<serde_json::Value>> {
    check_token(&s, &headers)?;
    let subs = s
        .pool
        .store()
        .load_subscriptions()
        .await
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let ttl = s.pool.config().pool.default_ttl_secs;
    let mut results: Vec<serde_json::Value> = Vec::new();
    for sub in subs {
        if !sub.enabled {
            continue;
        }
        let report =
            iprelay_subscription::sync_subscription(s.pool.store(), &sub, ttl, SYNC_TIMEOUT_MS).await;
        results.push(json!({
            "id": sub.id,
            "name": sub.name,
            "status": report.status,
            "inserted": report.inserted,
            "updated": report.updated,
            "removed": report.removed,
            "error": report.error,
        }));
    }
    s.pool.reload_from_store().await;
    Ok(Json(json!({ "ok": true, "results": results })))
}

// ---------------------------------------------------------------------------
// 凭据
// ---------------------------------------------------------------------------

async fn list_creds(State(s): State<AppState>) -> ApiResult<Json<serde_json::Value>> {
    let list = s
        .pool
        .store()
        .load_credentials()
        .await
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let items: Vec<_> = list
        .iter()
        .map(|c| {
            json!({
                "id": c.id, "username": c.username, "password": mask(&c.password),
                "enabled": c.enabled, "remark": c.remark,
                "authorization_no": c.authorization_no,
                "allowed_domains": c.allowed_domains,
                "max_conns": c.max_conns, "pool_tags": c.pool_tags,
                "created_at": c.created_at,
            })
        })
        .collect();
    Ok(Json(json!({ "ok": true, "items": items })))
}

#[derive(Deserialize)]
pub struct CredReq {
    pub username: String,
    pub password: String,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub remark: String,
    #[serde(default)]
    pub authorization_no: String,
    #[serde(default)]
    pub allowed_domains: Vec<String>,
    #[serde(default)]
    pub max_conns: u32,
    #[serde(default)]
    pub pool_tags: Vec<String>,
}

async fn upsert_cred(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<CredReq>,
) -> ApiResult<Json<serde_json::Value>> {
    check_token(&s, &headers)?;
    if req.username.trim().is_empty() || req.password.is_empty() {
        return Err(bad("用户名与密码不能为空"));
    }
    // 合规：授权编号是"已获取许可"的技术证据，强烈建议填写
    let c = Credential {
        id: uuid::Uuid::new_v4().to_string(),
        username: req.username.trim().to_string(),
        password: req.password,
        enabled: req.enabled,
        remark: req.remark,
        authorization_no: req.authorization_no,
        allowed_domains: req.allowed_domains,
        max_conns: req.max_conns,
        pool_tags: req.pool_tags,
        created_at: chrono::Utc::now().timestamp(),
    };
    s.pool
        .store()
        .upsert_credential(&c)
        .await
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    s.dp.reload_credentials().await;
    Ok(Json(json!({ "ok": true, "id": c.id })))
}

async fn delete_cred(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    check_token(&s, &headers)?;
    let n = s
        .pool
        .store()
        .delete_credential(&id)
        .await
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    s.dp.reload_credentials().await;
    Ok(Json(json!({ "ok": true, "deleted": n })))
}

// ---------------------------------------------------------------------------
// 配置
// ---------------------------------------------------------------------------

async fn get_config(State(s): State<AppState>) -> Json<serde_json::Value> {
    let mut cfg = s.pool.config();
    // 脱敏
    cfg.security.master_key = mask(&cfg.security.master_key);
    cfg.auth.admin_token = if cfg.auth.admin_token.is_empty() {
        String::new()
    } else {
        mask(&cfg.auth.admin_token)
    };
    Json(json!({ "ok": true, "config": cfg }))
}

#[derive(Deserialize)]
pub struct ModeReq {
    pub mode: String,
}

async fn set_probe_mode(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ModeReq>,
) -> ApiResult<Json<serde_json::Value>> {
    check_token(&s, &headers)?;
    let m: ProbeMode = req.mode.parse().map_err(|e: iprelay_core::Error| bad(e.to_string()))?;
    s.pool.set_probe_mode(m).await;
    let _ = s
        .pool
        .store()
        .audit("api", "set_probe_mode", "probe", &req.mode)
        .await;
    Ok(Json(json!({ "ok": true, "mode": m.to_string() })))
}

#[derive(Deserialize)]
pub struct StrategyReq {
    pub strategy: String,
}

async fn set_strategy(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<StrategyReq>,
) -> ApiResult<Json<serde_json::Value>> {
    check_token(&s, &headers)?;
    let st: Strategy = req
        .strategy
        .parse()
        .map_err(|e: iprelay_core::Error| bad(e.to_string()))?;
    s.pool.set_strategy(st).await;
    Ok(Json(json!({ "ok": true, "strategy": format!("{st:?}").to_lowercase() })))
}

#[derive(Deserialize)]
pub struct ProbeCfgReq {
    pub enabled: Option<bool>,
    pub full_interval_secs: Option<u64>,
    pub l0_interval_secs: Option<u64>,
    pub l1_interval_secs: Option<u64>,
    pub l2_interval_secs: Option<u64>,
    pub timeout_ms: Option<u64>,
    pub concurrency: Option<usize>,
    pub passive_enabled: Option<bool>,
    pub full_targets: Option<Vec<String>>,
}

async fn set_probe_cfg(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ProbeCfgReq>,
) -> ApiResult<Json<serde_json::Value>> {
    check_token(&s, &headers)?;
    s.pool.update_probe_cfg(|p| {
        if let Some(v) = req.enabled {
            p.enabled = v;
        }
        if let Some(v) = req.full_interval_secs {
            p.full_interval_secs = v.max(5);
        }
        if let Some(v) = req.l0_interval_secs {
            p.l0_interval_secs = v;
        }
        if let Some(v) = req.l1_interval_secs {
            p.l1_interval_secs = v;
        }
        if let Some(v) = req.l2_interval_secs {
            p.l2_interval_secs = v;
        }
        if let Some(v) = req.timeout_ms {
            p.timeout_ms = v.clamp(500, 60_000);
        }
        if let Some(v) = req.concurrency {
            p.concurrency = v.clamp(1, 20_000);
        }
        if let Some(v) = req.passive_enabled {
            p.passive_enabled = v;
        }
        if let Some(v) = req.full_targets {
            if !v.is_empty() {
                p.full_targets = v;
            }
        }
    });
    Ok(Json(json!({ "ok": true, "probe": s.pool.config().probe })))
}

// ---------------------------------------------------------------------------
// 探测（验收核心）
// ---------------------------------------------------------------------------

#[derive(Serialize)]
pub struct CheckItem {
    pub endpoint: String,
    pub username: Option<String>,
    pub proto: String,
    pub ok: bool,
    pub latency_ms: Option<u64>,
    pub http_status: Option<u16>,
    pub exit_ip: Option<String>,
    pub error: Option<String>,
}

fn to_item(n: &Node, r: &ProbeRecord) -> CheckItem {
    CheckItem {
        endpoint: n.endpoint(),
        username: n.username.clone(),
        proto: n.proto.to_string(),
        ok: r.outcome.ok,
        latency_ms: r.outcome.latency_ms,
        http_status: r.outcome.http_status,
        exit_ip: r.outcome.exit_ip.clone(),
        error: r.outcome.error.clone(),
    }
}

#[derive(Deserialize)]
pub struct CheckReq {
    /// 多行代理文本：`ip 端口 用户 密码` / `ip:port:user:pass` / `user:pass@ip:port` 等
    pub text: String,
    /// 测试网址，如 `https://github.com`
    pub url: String,
    pub proto: Option<String>,
    /// 校验通过后是否顺带入库（默认 false，纯检测不污染池）
    #[serde(default)]
    pub import: bool,
    /// 仅把**可用**的导入（`import=true` 时生效，默认 true）
    #[serde(default = "yes")]
    pub import_only_ok: bool,
    /// 单次超时（毫秒）
    pub timeout_ms: Option<u64>,
    /// 并发度
    pub concurrency: Option<usize>,
}

/// **验收标准第一条**：粘贴一批代理 + 一个测试网址 → 逐条返回是否可用。
async fn probe_check(
    State(s): State<AppState>,
    Json(req): Json<CheckReq>,
) -> ApiResult<Json<serde_json::Value>> {
    let url = normalize_url(&req.url).ok_or_else(|| bad("测试网址不合法"))?;
    let cfg = s.pool.config();
    let imp = ImportReq {
        text: req.text,
        proto: req.proto,
        ttl_secs: None,
        country: None,
        vendor: None,
        tags: vec![],
        probe_now: false,
    };
    let (nodes, report) = parse_nodes(&cfg, &imp);
    if nodes.is_empty() {
        return Err(bad(format!(
            "没有解析出任何代理（共 {} 行，失败 {} 行）",
            report.total_lines, report.failed
        )));
    }

    let prober = Prober::new(
        req.concurrency.unwrap_or(64).clamp(1, 2000),
        req.timeout_ms.unwrap_or(cfg.probe.timeout_ms),
    );
    let started = std::time::Instant::now();
    let records = prober.probe_url_batch(&nodes, &url).await;

    let items: Vec<CheckItem> = nodes
        .iter()
        .zip(records.iter())
        .map(|(n, r)| to_item(n, r))
        .collect();
    let ok_count = items.iter().filter(|i| i.ok).count();

    // 可选入库
    let mut imported = json!(null);
    if req.import {
        let keep: Vec<Node> = nodes
            .iter()
            .zip(records.iter())
            .filter(|(_, r)| !req.import_only_ok || r.outcome.ok)
            .map(|(n, _)| n.clone())
            .collect();
        if !keep.is_empty() {
            let res = s.pool.import(keep).await?;
            // 把刚测出来的结果直接写进健康度，省一轮探测
            s.pool.apply_probe(&records);
            // 立即落库：健康/状态/延迟持久化，避免被 reload_from_store 或重启覆盖
            let _ = s.pool.flush().await;
            imported = json!({ "inserted": res.inserted, "updated": res.updated });
        }
    }

    Ok(Json(json!({
        "ok": true,
        "url": url,
        "total": items.len(),
        "usable": ok_count,
        "unusable": items.len() - ok_count,
        "elapsed_ms": started.elapsed().as_millis() as u64,
        "parse_report": report,
        "imported": imported,
        "items": items,
    })))
}

#[derive(Deserialize)]
pub struct ProbeUrlReq {
    pub url: String,
    /// 指定节点；为空表示全池
    #[serde(default)]
    pub ids: Vec<String>,
    /// 只测当前可分配的节点
    #[serde(default)]
    pub only_assignable: bool,
    /// 把结果写入健康度（默认 true）
    #[serde(default = "yes")]
    pub apply: bool,
    pub timeout_ms: Option<u64>,
    pub concurrency: Option<usize>,
    /// 最多测多少个（防手滑全池 5 万个一起打）
    pub limit: Option<usize>,
}

/// 对**池内已有节点**按需 URL 探测（L3）
async fn probe_url(
    State(s): State<AppState>,
    Json(req): Json<ProbeUrlReq>,
) -> ApiResult<Json<serde_json::Value>> {
    let url = normalize_url(&req.url).ok_or_else(|| bad("测试网址不合法"))?;
    let cfg = s.pool.config();
    let now = chrono::Utc::now().timestamp();
    let win = cfg.pool.pre_expire_stop_alloc_secs;

    let mut nodes: Vec<Node> = if req.ids.is_empty() {
        s.pool.all()
    } else {
        req.ids.iter().filter_map(|id| s.pool.get(id)).collect()
    };
    if req.only_assignable {
        nodes.retain(|n| n.assignable(now, win));
    }
    nodes.truncate(req.limit.unwrap_or(500).clamp(1, 5000));
    if nodes.is_empty() {
        return Err(bad("没有匹配的节点"));
    }

    let prober = Prober::new(
        req.concurrency.unwrap_or(cfg.probe.concurrency.min(200)).clamp(1, 2000),
        req.timeout_ms.unwrap_or(cfg.probe.timeout_ms),
    );
    let started = std::time::Instant::now();
    let records = prober.probe_url_batch(&nodes, &url).await;
    if req.apply {
        s.pool.apply_probe(&records);
        // 立即落库：否则健康/状态/延迟只存内存，订阅同步 reload_from_store 或重启后会回退为 Pending
        let _ = s.pool.flush().await;
    }
    let items: Vec<CheckItem> = nodes
        .iter()
        .zip(records.iter())
        .map(|(n, r)| to_item(n, r))
        .collect();
    let ok_count = items.iter().filter(|i| i.ok).count();

    Ok(Json(json!({
        "ok": true,
        "url": url,
        "total": items.len(),
        "usable": ok_count,
        "unusable": items.len() - ok_count,
        "elapsed_ms": started.elapsed().as_millis() as u64,
        "applied": req.apply,
        "items": items,
    })))
}

async fn probe_kick(
    State(s): State<AppState>,
    Json(req): Json<IdsReq>,
) -> Json<serde_json::Value> {
    if let Some(h) = &s.sched {
        h.kick(req.ids.clone());
    }
    Json(json!({ "ok": true, "kicked": if req.ids.is_empty() { s.pool.len() } else { req.ids.len() } }))
}

/// 补全 scheme：用户填 `github.com` 时自动变成 `https://github.com`
pub fn normalize_url(raw: &str) -> Option<String> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    let with_scheme = if t.starts_with("http://") || t.starts_with("https://") {
        t.to_string()
    } else {
        format!("https://{t}")
    };
    // 粗校验：必须有 host
    let rest = with_scheme.split("://").nth(1)?;
    let host = rest.split('/').next()?;
    if host.is_empty() || host.contains(' ') {
        return None;
    }
    Some(with_scheme)
}

// ---------------------------------------------------------------------------
// 订阅定时刷新器（P0.5）
// ---------------------------------------------------------------------------

/// 启动订阅定时刷新后台任务。
///
/// 每 `check_secs` 秒扫描一次：对「已启用 + 设置了 interval_secs + 距上次同步已超时」的
/// 订阅执行增量同步，并刷新内存节点池。返回 JoinHandle 供退出时 abort。
pub fn start_subscription_scheduler(pool: Arc<Pool>, check_secs: u64) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(check_secs.max(15)));
        loop {
            tick.tick().await;
            let subs = match pool.store().load_subscriptions().await {
                Ok(s) => s,
                Err(e) => {
                    tracing::warn!(error = %e, "订阅定时刷新：载入订阅列表失败");
                    continue;
                }
            };
            let ttl = pool.config().pool.default_ttl_secs;
            let now = now_secs();
            for sub in subs {
                if !sub.enabled || sub.interval_secs <= 0 {
                    continue;
                }
                let due = match sub.last_sync_at {
                    Some(t) => now - t >= sub.interval_secs,
                    None => true,
                };
                if !due {
                    continue;
                }
                tracing::info!(id = %sub.id, name = %sub.name, "订阅定时刷新：开始同步");
                let report =
                    iprelay_subscription::sync_subscription(pool.store(), &sub, ttl, SYNC_TIMEOUT_MS)
                        .await;
                match report.status.as_str() {
                    "error" => tracing::warn!(
                        id = %sub.id,
                        error = report.error.as_deref().unwrap_or(""),
                        "订阅定时刷新：同步失败"
                    ),
                    _ => tracing::info!(
                        id = %sub.id,
                        inserted = report.inserted,
                        updated = report.updated,
                        removed = report.removed,
                        "订阅定时刷新：完成"
                    ),
                }
                // 同步完成后刷新内存池，使节点立即参与转发
                pool.reload_from_store().await;
            }
        }
    })
}

// ---------------------------------------------------------------------------
// 导出订阅（P3）
//
// 两种模式（用户明确要求「两者皆支持」）：
// - entry    ：把中转站南向入口（public_host + 凭据）导出为节点，外部 App 经 iprelay 出网；
// - upstream ：把上游机场节点原样重发，外部 App 直连机场（可按 sub_id 过滤）。
//
// 管理接口挂 /api/exports（需要管理 Token）；对外分发走裸路径 GET /s/{token}。
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub struct ExportTokenReq {
    /// 留空则自动生成随机 token
    #[serde(default)]
    pub token: String,
    pub cred_id: String,
    /// entry / upstream，默认 entry
    #[serde(default)]
    pub mode: String,
    /// upstream 模式下限定的订阅 id（留空 = 全部上游节点）
    #[serde(default)]
    pub sub_id: Option<String>,
    /// clash / ss / v2ray，默认 clash
    #[serde(default)]
    pub format: String,
    #[serde(default)]
    pub remark: String,
    #[serde(default = "yes")]
    pub enabled: bool,
}

#[derive(Deserialize)]
pub struct ExportQuery {
    /// 覆盖令牌上配置的默认格式
    #[serde(default)]
    pub format: Option<String>,
}

fn token_mask(t: &str) -> String {
    if t.len() >= 10 {
        format!("{}…{}", &t[..6], &t[t.len() - 4..])
    } else {
        "*".repeat(t.len())
    }
}

fn export_token_view(t: &ExportToken, base: &str) -> serde_json::Value {
    json!({
        "token": t.token,
        "token_mask": token_mask(&t.token),
        "url": format!("{base}/s/{}?format={}", t.token, t.format),
        "cred_id": t.cred_id,
        "mode": t.mode.to_string(),
        "sub_id": t.sub_id,
        "format": t.format,
        "remark": t.remark,
        "enabled": t.enabled,
        "hits": t.hits,
        "last_hit_at": t.last_hit_at,
        "created_at": t.created_at,
    })
}

/// 拼出对外可访问的基础地址：优先 public_host，其次请求 Host 头
fn export_base(cfg: &Config, headers: &HeaderMap) -> String {
    let host = if !cfg.server.public_host.trim().is_empty() {
        cfg.server.public_host.trim().to_string()
    } else {
        headers
            .get("host")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("127.0.0.1")
            .to_string()
    };
    if host.starts_with("http://") || host.starts_with("https://") {
        host.trim_end_matches('/').to_string()
    } else {
        format!("http://{host}")
    }
}

/// entry 模式下导出节点使用的主机名（不带协议、不带端口）
fn entry_host(cfg: &Config, headers: &HeaderMap) -> String {
    let raw = if !cfg.server.public_host.trim().is_empty() {
        cfg.server.public_host.trim().to_string()
    } else {
        headers
            .get("host")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("127.0.0.1")
            .to_string()
    };
    let raw = raw
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .trim_end_matches('/')
        .to_string();
    // 去掉管理端口（IPv6 字面量不处理端口切分）
    if raw.starts_with('[') {
        return raw;
    }
    match raw.rsplit_once(':') {
        Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) => h.to_string(),
        _ => raw,
    }
}

async fn list_exports(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> ApiResult<Json<serde_json::Value>> {
    check_token(&s, &headers)?;
    let base = export_base(&s.pool.config(), &headers);
    let items = s
        .pool
        .store()
        .list_export_tokens()
        .await
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({
        "ok": true,
        "total": items.len(),
        "items": items.iter().map(|t| export_token_view(t, &base)).collect::<Vec<_>>(),
    })))
}

async fn create_export(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ExportTokenReq>,
) -> ApiResult<Json<serde_json::Value>> {
    check_token(&s, &headers)?;
    let mode: ExportMode = if req.mode.trim().is_empty() {
        ExportMode::Entry
    } else {
        req.mode.parse().map_err(|e: iprelay_core::Error| bad(e.to_string()))?
    };
    if req.cred_id.trim().is_empty() {
        return Err(bad("cred_id 不能为空（导出链接需绑定一个凭据用于计量与吊销）"));
    }
    // 校验凭据存在
    let creds = s
        .pool
        .store()
        .load_credentials()
        .await
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if !creds.iter().any(|c| c.id == req.cred_id) {
        return Err(bad("cred_id 对应的凭据不存在"));
    }
    if mode == ExportMode::Upstream {
        if let Some(sid) = req.sub_id.as_deref().filter(|x| !x.trim().is_empty()) {
            let exists = s
                .pool
                .store()
                .get_subscription(sid)
                .await
                .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            if exists.is_none() {
                return Err(bad("sub_id 对应的订阅不存在"));
            }
        }
    }
    let fmt = if req.format.trim().is_empty() {
        "clash".to_string()
    } else {
        ExportFormat::parse(&req.format).as_str().to_string()
    };
    let token = if req.token.trim().is_empty() {
        uuid::Uuid::new_v4().simple().to_string()
    } else {
        req.token.trim().to_string()
    };
    let t = ExportToken {
        token,
        cred_id: req.cred_id.trim().to_string(),
        mode,
        sub_id: req.sub_id.filter(|x| !x.trim().is_empty()),
        format: fmt,
        remark: req.remark,
        enabled: req.enabled,
        hits: 0,
        last_hit_at: None,
        created_at: chrono::Utc::now().timestamp(),
    };
    s.pool
        .store()
        .create_export_token(&t)
        .await
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let base = export_base(&s.pool.config(), &headers);
    Ok(Json(json!({ "ok": true, "item": export_token_view(&t, &base) })))
}

async fn delete_export(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(token): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    check_token(&s, &headers)?;
    let n = s
        .pool
        .store()
        .revoke_export_token(&token)
        .await
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({ "ok": true, "deleted": n })))
}

async fn update_export(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(token): Path<String>,
    Json(req): Json<ExportTokenReq>,
) -> ApiResult<Json<serde_json::Value>> {
    check_token(&s, &headers)?;
    let store = s.pool.store();
    let old = match store
        .resolve_export_token(&token)
        .await
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        Some(t) => t,
        None => return Err(ApiError(StatusCode::NOT_FOUND, "导出链接不存在".into())),
    };
    let mode: ExportMode = if req.mode.trim().is_empty() {
        old.mode
    } else {
        req.mode.parse().map_err(|e: iprelay_core::Error| bad(e.to_string()))?
    };
    if req.cred_id.trim().is_empty() {
        return Err(bad("cred_id 不能为空"));
    }
    let creds = store
        .load_credentials()
        .await
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if !creds.iter().any(|c| c.id == req.cred_id) {
        return Err(bad("cred_id 对应的凭据不存在"));
    }
    if mode == ExportMode::Upstream {
        if let Some(sid) = req.sub_id.as_deref().filter(|x| !x.trim().is_empty()) {
            let exists = store
                .get_subscription(sid)
                .await
                .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            if exists.is_none() {
                return Err(bad("sub_id 对应的订阅不存在"));
            }
        }
    }
    let fmt = if req.format.trim().is_empty() {
        old.format.clone()
    } else {
        ExportFormat::parse(&req.format).as_str().to_string()
    };
    let t = ExportToken {
        token: token.clone(),
        cred_id: req.cred_id.trim().to_string(),
        mode,
        sub_id: req.sub_id.filter(|x| !x.trim().is_empty()),
        format: fmt,
        remark: req.remark,
        enabled: req.enabled,
        hits: old.hits,
        last_hit_at: old.last_hit_at,
        created_at: old.created_at,
    };
    let n = store
        .update_export_token(&t)
        .await
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let base = export_base(&s.pool.config(), &headers);
    Ok(Json(json!({ "ok": true, "updated": n, "item": export_token_view(&t, &base) })))
}

/// 对外分发端点：`GET /s/{token}?format=clash|ss|v2ray`
///
/// 外部 App（Clash / v2rayN / SS 客户端）直接订阅这个地址。
async fn export_subscription(
    State(s): State<AppState>,
    Path(token): Path<String>,
    Query(q): Query<ExportQuery>,
    headers: HeaderMap,
) -> Response {
    let store = s.pool.store();
    let t = match store.resolve_export_token(&token).await {
        Ok(Some(t)) if t.enabled => t,
        Ok(Some(_)) => {
            return (StatusCode::FORBIDDEN, "订阅链接已停用").into_response();
        }
        Ok(None) => return (StatusCode::NOT_FOUND, "订阅链接不存在").into_response(),
        Err(e) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response();
        }
    };

    let fmt = ExportFormat::parse(q.format.as_deref().unwrap_or(&t.format));
    let cfg = s.pool.config();

    let nodes: Vec<Node> = match t.mode {
        ExportMode::Entry => {
            let creds = match store.load_credentials().await {
                Ok(c) => c,
                Err(e) => {
                    return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()
                }
            };
            let cred = match creds.into_iter().find(|c| c.id == t.cred_id && c.enabled) {
                Some(c) => c,
                None => {
                    return (StatusCode::FORBIDDEN, "绑定的凭据不存在或已停用").into_response()
                }
            };
            build_entry_nodes(
                &cred,
                &entry_host(&cfg, &headers),
                &cfg.server.http_listen,
                &cfg.server.socks5_listen,
            )
        }
        ExportMode::Upstream => {
            let mut list = match t.sub_id.as_deref() {
                Some(sid) => match store.nodes_by_subscription(sid).await {
                    Ok(v) => v,
                    Err(e) => {
                        return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()
                    }
                },
                None => s.pool.all(),
            };
            list.retain(|n| !n.disabled && n.state != iprelay_core::types::NodeState::Removed);
            list
        }
    };

    if nodes.is_empty() {
        return (StatusCode::NOT_FOUND, "没有可导出的节点").into_response();
    }

    let body = iprelay_subscription::export::export_nodes(&nodes, fmt);
    // 命中计数（失败不影响分发）
    if let Err(e) = store.bump_export_token(&t.token).await {
        tracing::warn!(error = %e, "导出订阅命中计数写入失败");
    }
    tracing::info!(
        token = %token_mask(&t.token),
        mode = %t.mode,
        format = fmt.as_str(),
        nodes = nodes.len(),
        "导出订阅已分发"
    );

    let mut resp_headers = HeaderMap::new();
    resp_headers.insert(
        axum::http::header::CONTENT_TYPE,
        fmt.content_type().parse().unwrap(),
    );
    // Clash / v2rayN 会读取该头决定自动更新周期（分钟）
    if let Ok(v) = "24".parse() {
        resp_headers.insert("profile-update-interval", v);
    }
    if let Ok(v) = format!("attachment; filename=iprelay-{}.txt", fmt.as_str()).parse() {
        resp_headers.insert(axum::http::header::CONTENT_DISPOSITION, v);
    }
    (StatusCode::OK, resp_headers, body).into_response()
}

// ---------------------------------------------------------------------------
// 端到端可用性诊断（南向代理 → 机场节点 → 外网）
//
// 这是「创建南向凭证(订阅) → 节点池放在机场上使用并可通」的验收抓手：
// 从服务端以**真实客户端身份**连南向 SOCKS5 代理（1088），访问**字面量 IP** 目标，
// 彻底规避 Clash fake-ip / 本地 DNS 污染（与 probe 走自研 SOCKS5 隧道同理）。
// 返回可达性 / HTTP 状态 / 延迟 / 出口 IP，前端概览页据此可视化「可通」。
// ---------------------------------------------------------------------------

/// 从 Cloudflare trace 响应体抽取出口 IP（形如 `ip=1.2.3.4`）。
fn parse_trace_ip(body: &str) -> Option<String> {
    body.lines()
        .find_map(|l| l.trim().strip_prefix("ip=").map(|v| v.trim().to_string()))
}

async fn e2e_diagnose(State(s): State<AppState>) -> ApiResult<Json<serde_json::Value>> {
    let socks = s.dp.pool.config().server.socks5_listen.clone();
    // 0.0.0.0 / [::] 监听需改连本机回环
    let proxy_addr = socks
        .replace("0.0.0.0", "127.0.0.1")
        .replace("[::]", "127.0.0.1");
    let proxy = format!("socks5://{proxy_addr}");
    // 字面量 IP 目标，避免本地 DNS 解析被 Clash fake-ip 劫持
    let target = "http://1.1.1.1/cdn-cgi/trace";

    let client = reqwest::Client::builder()
        .proxy(
            reqwest::Proxy::all(&proxy)
                .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, format!("代理配置错误: {e}")))?,
        )
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, format!("HTTP 客户端构建失败: {e}")))?;

    let start = std::time::Instant::now();
    let res = client.get(target).send().await;
    let latency_ms = start.elapsed().as_millis() as u64;

    match res {
        Ok(r) => {
            let status = r.status().as_u16();
            let body = r.text().await.unwrap_or_default();
            let exit_ip = parse_trace_ip(&body);
            let reachable = (200..400).contains(&status);
            Ok(Json(json!({
                "ok": true,
                "reachable": reachable,
                "http_status": status,
                "latency_ms": latency_ms,
                "exit_ip": exit_ip,
                "target": target,
                "proxy": proxy,
            })))
        }
        Err(e) => Ok(Json(json!({
            "ok": true,
            "reachable": false,
            "http_status": null,
            "latency_ms": latency_ms,
            "exit_ip": null,
            "target": target,
            "proxy": proxy,
            "error": e.to_string(),
        }))),
    }
}

#[cfg(test)]
mod e2e_tests {
    use super::parse_trace_ip;

    #[test]
    fn parse_trace_ip_extracts_client_ip() {
        let body = "fl=...\nip=203.0.113.45\nh=...\n";
        assert_eq!(parse_trace_ip(body).as_deref(), Some("203.0.113.45"));
    }

    #[test]
    fn parse_trace_ip_returns_none_when_absent() {
        assert_eq!(parse_trace_ip("fl=...\nh=example.com\n"), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_base_prefers_public_host() {
        let mut cfg = Config::default();
        cfg.server.public_host = "proxy.example.com".into();
        let h = HeaderMap::new();
        assert_eq!(export_base(&cfg, &h), "http://proxy.example.com");
        assert_eq!(entry_host(&cfg, &h), "proxy.example.com");
    }

    #[test]
    fn entry_host_strips_admin_port() {
        let cfg = Config::default();
        let mut h = HeaderMap::new();
        h.insert("host", "10.0.0.5:8000".parse().unwrap());
        assert_eq!(entry_host(&cfg, &h), "10.0.0.5");
        assert_eq!(export_base(&cfg, &h), "http://10.0.0.5:8000");
    }

    #[test]
    fn token_mask_hides_middle() {
        let m = token_mask("abcdefghijklmnop");
        assert!(!m.contains("ghijkl"));
        assert!(m.starts_with("abcdef"));
    }

    #[test]
    fn normalize_url_adds_https() {
        assert_eq!(normalize_url("github.com").as_deref(), Some("https://github.com"));
        assert_eq!(
            normalize_url("  https://github.com/foo ").as_deref(),
            Some("https://github.com/foo")
        );
        assert_eq!(
            normalize_url("http://example.com").as_deref(),
            Some("http://example.com")
        );
    }

    #[test]
    fn normalize_url_rejects_garbage() {
        assert!(normalize_url("").is_none());
        assert!(normalize_url("   ").is_none());
        assert!(normalize_url("https://").is_none());
        assert!(normalize_url("a b c").is_none());
    }

    #[test]
    fn node_view_masks_password() {
        let n = Node {
            id: "x".into(),
            host: "1.2.3.4".into(),
            port: 8080,
            username: Some("user".into()),
            password: Some("supersecret".into()),
            proto: iprelay_core::types::UpstreamProto::Http,
            country: None,
            vendor: None,
            tags: vec![],
            weight: 100,
            state: iprelay_core::types::NodeState::Healthy,
            created_at: 0,
            updated_at: 0,
            expire_at: 0,
            draining_since: None,
            disabled: false,
            raw_config: None,
            subscription_id: None,
            bridge_port: None,
            tls: false,
            skip_cert_verify: false,
            geo: None,
            health: Default::default(),
        };
        let v = view(&n);
        let pw = v.get("password").unwrap().as_str().unwrap();
        assert_ne!(pw, "supersecret", "密码不得明文返回");
        assert!(v.get("proxy_url").unwrap().as_str().unwrap().contains("***"));
    }

    // -----------------------------------------------------------------------
    // 订阅 CRUD（P0.5）纯逻辑测试：URL 掩码 / 序列化脱敏 / 默认值契约
    // -----------------------------------------------------------------------

    #[test]
    fn mask_sub_url_masks_long_token_and_keeps_rest() {
        let url = "https://yuyun.mhlnf.cn/yuyunsvip?token=abcdefghijklmnop&foo=1";
        let masked = mask_sub_url(url);
        assert!(masked.contains("token=abcdef…mnop"), "应只掩码 token 中段，实际: {masked}");
        assert!(masked.contains("foo=1"), "其余查询参数应原样保留，实际: {masked}");
        assert!(!masked.contains("abcdefghijklmnop"), "完整 token 不得回显");
    }

    #[test]
    fn mask_sub_url_no_token_unchanged() {
        assert_eq!(
            mask_sub_url("https://yuyun.mhlnf.cn/yuyunsvip?utm=xx"),
            "https://yuyun.mhlnf.cn/yuyunsvip?utm=xx"
        );
    }

    #[test]
    fn mask_sub_url_short_token_unchanged() {
        // 短 token（<10 字符）不掩码，避免误伤其它同名参数
        assert_eq!(
            mask_sub_url("https://x.com/y?token=abc"),
            "https://x.com/y?token=abc"
        );
    }

    #[test]
    fn mask_token_in_url_extracts_query_token() {
        let url = "https://yuyun.mhlnf.cn/yuyunsvip?token=abcdefghijklmnop&other=1";
        let masked = mask_token_in_url(url);
        assert_eq!(masked.as_deref(), Some("abcdef…mnop"));
    }

    #[test]
    fn mask_token_in_url_none_without_query() {
        assert_eq!(mask_token_in_url("https://yuyun.mhlnf.cn/yuyunsvip"), None);
        assert_eq!(mask_token_in_url("https://x.com/y?foo=bar"), None);
    }

    #[test]
    fn sub_to_value_adds_masked_url_and_keeps_raw() {
        let sub = iprelay_core::types::Subscription {
            id: "sub-1".into(),
            name: "yuyun".into(),
            url: "https://yuyun.mhlnf.cn/yuyunsvip?token=abcdefghijklmnop".into(),
            format: iprelay_core::types::SubFormat::Auto,
            user_agent: String::new(),
            interval_secs: 3600,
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
        let v = sub_to_value(&sub);
        let masked = v.get("url_masked").and_then(|x| x.as_str()).expect("应有 url_masked");
        assert!(masked.contains("…"), "url_masked 应被掩码");
        assert!(!masked.contains("abcdefghijklmnop"), "url_masked 不得含完整 token");
        let raw = v.get("url").and_then(|x| x.as_str()).expect("应保留原 url 字段");
        assert!(raw.contains("abcdefghijklmnop"), "原 url 字段仍含完整 token（前端按需解密）");
    }

    #[test]
    fn sub_upsert_enabled_defaults_to_none() {
        // 契约：create_sub 依赖 `enabled.unwrap_or(true)`；update_sub 仅当 enabled=Some 才改。
        // 因此反序列化缺省必须为 None，而非 false（否则新建订阅会被误关）。
        let j = serde_json::json!({ "name": "x", "url": "https://example.com/sub" });
        let u: SubUpsert = serde_json::from_value(j).unwrap();
        assert_eq!(u.enabled, None, "缺省 enabled 必须为 None（由 handler 决定默认 true）");
        assert_eq!(u.interval_secs, None);
        assert_eq!(u.user_agent, "");
    }

    #[test]
    fn sub_upsert_explicit_disabled_is_some_false() {
        let j = serde_json::json!({ "name": "x", "url": "https://example.com/sub", "enabled": false });
        let u: SubUpsert = serde_json::from_value(j).unwrap();
        assert_eq!(u.enabled, Some(false), "显式 false 必须保留为 Some(false)");
    }
}
