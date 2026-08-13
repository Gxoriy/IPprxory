//! iprelay-store —— 持久化层。
//!
//! ## 设计取舍
//!
//! 计划书原定 PostgreSQL。实施时改为 **sqlx `Any` 驱动**：
//! - 默认 `sqlite://{data_dir}/iprelay.db?mode=rwc` —— 零外部依赖，`cargo run` 即跑通，
//!   避免验收被"装库 / 配密码"这类环境问题阻塞；
//! - 生产切 PostgreSQL 只需把 `storage.database_url` 改成 `postgres://...`，
//!   **业务代码一行不改**（SQL 全部写成两库通用方言，占位符由 [`Sql::q`] 自动适配）。
//!
//! ## 安全
//! 节点密码 / 凭据密码 **一律 AES-256-GCM 加密后落盘**，读出时解密进内存。

use iprelay_core::crypto::Cipher;
use iprelay_core::types::{Credential, ExportToken, Health, Node, NodeId, NodeState, ProbeOutcome, Subscription, UpstreamProto};
use sqlx::any::{AnyPoolOptions, AnyRow};
use sqlx::{AnyPool, Row};
use std::str::FromStr;

pub type Result<T> = std::result::Result<T, StoreError>;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("数据库错误: {0}")]
    Db(#[from] sqlx::Error),
    #[error("序列化错误: {0}")]
    Json(#[from] serde_json::Error),
    #[error("{0}")]
    Other(String),
}

impl From<iprelay_core::Error> for StoreError {
    fn from(e: iprelay_core::Error) -> Self {
        StoreError::Other(e.to_string())
    }
}

// ---------------------------------------------------------------------------
// 占位符适配：SQL 一律写 `?`，Postgres 时改写为 $1..$n
// ---------------------------------------------------------------------------

/// SQL 方言适配器
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    Sqlite,
    Postgres,
}

impl Dialect {
    fn from_url(url: &str) -> Self {
        if url.starts_with("postgres://") || url.starts_with("postgresql://") {
            Dialect::Postgres
        } else {
            Dialect::Sqlite
        }
    }

    /// 把统一写法的 `?` 占位符改写成目标库方言
    pub fn q(&self, sql: &str) -> String {
        match self {
            Dialect::Sqlite => sql.to_string(),
            Dialect::Postgres => {
                let mut out = String::with_capacity(sql.len() + 16);
                let mut n = 0;
                let mut in_str = false;
                for c in sql.chars() {
                    match c {
                        '\'' => {
                            in_str = !in_str;
                            out.push(c);
                        }
                        '?' if !in_str => {
                            n += 1;
                            out.push('$');
                            out.push_str(&n.to_string());
                        }
                        _ => out.push(c),
                    }
                }
                out
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 建表（两库通用方言：全部 TEXT / BIGINT，布尔用 0/1）
// ---------------------------------------------------------------------------

const MIGRATIONS: &[(&str, &str)] = &[
    (
        "0001_nodes",
        r#"
CREATE TABLE IF NOT EXISTS nodes (
    id              TEXT PRIMARY KEY,
    host            TEXT NOT NULL,
    port            BIGINT NOT NULL,
    username        TEXT,
    password_enc    TEXT,
    proto           TEXT NOT NULL,
    country         TEXT,
    vendor          TEXT,
    tags            TEXT NOT NULL,
    weight          BIGINT NOT NULL,
    state           TEXT NOT NULL,
    created_at      BIGINT NOT NULL,
    updated_at      BIGINT NOT NULL,
    expire_at       BIGINT NOT NULL,
    draining_since  BIGINT,
    disabled        BIGINT NOT NULL,
    health          TEXT NOT NULL
)"#,
    ),
    (
        "0002_nodes_idx",
        "CREATE INDEX IF NOT EXISTS idx_nodes_state ON nodes(state)",
    ),
    (
        "0003_nodes_idx_expire",
        "CREATE INDEX IF NOT EXISTS idx_nodes_expire ON nodes(expire_at)",
    ),
    (
        "0004_credentials",
        r#"
CREATE TABLE IF NOT EXISTS credentials (
    id                TEXT PRIMARY KEY,
    username          TEXT NOT NULL UNIQUE,
    password_enc      TEXT NOT NULL,
    enabled           BIGINT NOT NULL,
    remark            TEXT NOT NULL,
    authorization_no  TEXT NOT NULL,
    allowed_domains   TEXT NOT NULL,
    max_conns         BIGINT NOT NULL,
    pool_tags         TEXT NOT NULL,
    created_at        BIGINT NOT NULL
)"#,
    ),
    (
        "0005_settings",
        r#"
CREATE TABLE IF NOT EXISTS settings (
    k           TEXT PRIMARY KEY,
    v           TEXT NOT NULL,
    updated_at  BIGINT NOT NULL
)"#,
    ),
    (
        "0006_probe_results",
        r#"
CREATE TABLE IF NOT EXISTS probe_results (
    id          TEXT PRIMARY KEY,
    node_id     TEXT NOT NULL,
    endpoint    TEXT NOT NULL,
    level       TEXT NOT NULL,
    target      TEXT NOT NULL,
    ok          BIGINT NOT NULL,
    latency_ms  BIGINT,
    http_status BIGINT,
    exit_ip     TEXT,
    error       TEXT,
    at          BIGINT NOT NULL
)"#,
    ),
    (
        "0007_probe_idx",
        "CREATE INDEX IF NOT EXISTS idx_probe_at ON probe_results(at)",
    ),
    (
        "0008_audit",
        r#"
CREATE TABLE IF NOT EXISTS audit_log (
    id      TEXT PRIMARY KEY,
    at      BIGINT NOT NULL,
    actor   TEXT NOT NULL,
    action  TEXT NOT NULL,
    target  TEXT NOT NULL,
    detail  TEXT NOT NULL
)"#,
    ),
    (
        "0009_audit_idx",
        "CREATE INDEX IF NOT EXISTS idx_audit_at ON audit_log(at)",
    ),
    // --- 机场订阅支持 (P0) ---
    (
        "0010_nodes_sub_cols",
        r#"
ALTER TABLE nodes ADD COLUMN raw_config TEXT;
ALTER TABLE nodes ADD COLUMN subscription_id TEXT;
ALTER TABLE nodes ADD COLUMN bridge_port BIGINT"#,
    ),
    (
        "0011_nodes_idx_sub",
        "CREATE INDEX IF NOT EXISTS idx_nodes_sub ON nodes(subscription_id)",
    ),
    (
        "0012_subscriptions",
        r#"
CREATE TABLE IF NOT EXISTS subscriptions (
    id              TEXT PRIMARY KEY,
    name            TEXT NOT NULL,
    url             TEXT NOT NULL,
    format          TEXT NOT NULL,
    user_agent      TEXT,
    interval_secs   BIGINT NOT NULL,
    enabled         BIGINT NOT NULL,
    token_mask      TEXT,
    last_sync_at    BIGINT,
    last_status     TEXT,
    last_error      TEXT,
    node_count      BIGINT NOT NULL,
    tags            TEXT NOT NULL,
    created_at      BIGINT NOT NULL,
    updated_at      BIGINT NOT NULL
)"#,
    ),
    (
        "0013_subscriptions_idx",
        "CREATE INDEX IF NOT EXISTS idx_sub_enabled ON subscriptions(enabled)",
    ),
    (
        "0014_export_tokens",
        r#"
CREATE TABLE IF NOT EXISTS export_tokens (
    token           TEXT PRIMARY KEY,
    cred_id         TEXT NOT NULL,
    remark          TEXT NOT NULL,
    enabled         BIGINT NOT NULL,
    hits            BIGINT NOT NULL,
    last_hit_at     BIGINT,
    created_at      BIGINT NOT NULL
)"#,
    ),
    (
        "0015_export_tokens_idx",
        "CREATE INDEX IF NOT EXISTS idx_export_enabled ON export_tokens(enabled)",
    ),
    (
        "0016_nodes_tls",
        "ALTER TABLE nodes ADD COLUMN tls INTEGER NOT NULL DEFAULT 0",
    ),
    (
        "0017_nodes_skip_verify",
        "ALTER TABLE nodes ADD COLUMN skip_cert_verify INTEGER NOT NULL DEFAULT 0",
    ),
    // --- P3 导出订阅链接 ---
    (
        "0018_export_token_mode",
        r#"
ALTER TABLE export_tokens ADD COLUMN mode TEXT NOT NULL DEFAULT 'entry';
ALTER TABLE export_tokens ADD COLUMN sub_id TEXT;
ALTER TABLE export_tokens ADD COLUMN format TEXT NOT NULL DEFAULT 'clash'"#,
    ),
    // --- 地理定位信息（Melissa IP 定位回填）---
        (
        "0019_nodes_geo",
        "ALTER TABLE nodes ADD COLUMN geo TEXT",
    ),
];

// ---------------------------------------------------------------------------
// Store
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct Store {
    pool: AnyPool,
    dialect: Dialect,
    cipher: Cipher,
}

/// 批量导入结果（对齐验收标准：返回 新增/更新/失败 计数）
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct BatchResult {
    pub inserted: usize,
    pub updated: usize,
    pub failed: usize,
    /// 解析失败明细：(原始行, 原因)
    #[serde(default)]
    pub errors: Vec<(String, String)>,
    /// 本次落库涉及的节点 ID（供导入后立即探测使用）
    #[serde(default)]
    pub ids: Vec<NodeId>,
}

impl Store {
    /// `database_url` 为空时自动使用 `sqlite://{data_dir}/iprelay.db?mode=rwc`
    pub async fn connect(database_url: &str, data_dir: &str, master_key: &str) -> Result<Self> {
        sqlx::any::install_default_drivers();

        let url = if database_url.trim().is_empty() {
            std::fs::create_dir_all(data_dir).ok();
            let p = std::path::Path::new(data_dir).join("iprelay.db");
            // 注意：Windows 盘符（C:/...）与 `sqlite://` 的 authority 段冲突，
            // 必须用单冒号形式 `sqlite:C:/path/x.db`，否则报 code 14 unable to open database file
            format!("sqlite:{}?mode=rwc", p.to_string_lossy().replace('\\', "/"))
        } else {
            database_url.to_string()
        };
        let dialect = Dialect::from_url(&url);
        tracing::info!(url = %redact_dsn(&url), ?dialect, "连接数据库");

        let pool = AnyPoolOptions::new()
            .max_connections(if dialect == Dialect::Sqlite { 1 } else { 16 })
            .acquire_timeout(std::time::Duration::from_secs(10))
            .connect(&url)
            .await?;

        if dialect == Dialect::Sqlite {
            // WAL + NORMAL：单机写入吞吐足够，且避免 "database is locked"
            let _ = sqlx::query("PRAGMA journal_mode=WAL").execute(&pool).await;
            let _ = sqlx::query("PRAGMA synchronous=NORMAL").execute(&pool).await;
            let _ = sqlx::query("PRAGMA busy_timeout=5000").execute(&pool).await;
        }

        let s = Store {
            pool,
            dialect,
            cipher: Cipher::from_master_key(master_key),
        };
        s.migrate().await?;
        Ok(s)
    }

    pub fn dialect(&self) -> Dialect {
        self.dialect
    }

    async fn migrate(&self) -> Result<()> {
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS schema_migrations (name TEXT PRIMARY KEY, at BIGINT NOT NULL)",
        )
        .execute(&self.pool)
        .await?;

        let done: Vec<String> = sqlx::query("SELECT name FROM schema_migrations")
            .fetch_all(&self.pool)
            .await?
            .into_iter()
            .map(|r| r.get::<String, _>("name"))
            .collect();

        for (name, sql) in MIGRATIONS {
            if done.iter().any(|d| d == name) {
                continue;
            }
            sqlx::query(sql).execute(&self.pool).await.map_err(|e| {
                StoreError::Other(format!("迁移 {name} 失败: {e}"))
            })?;
            sqlx::query(&self.dialect.q("INSERT INTO schema_migrations(name, at) VALUES (?, ?)"))
                .bind(*name)
                .bind(now())
                .execute(&self.pool)
                .await?;
            tracing::info!(migration = name, "已应用迁移");
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // 节点
    // -----------------------------------------------------------------------

    /// 批量 upsert：同 ID 视为"更新"，新 ID 视为"新增"。
    /// 更新时**保留**已有的 health / created_at / state（避免重复导入把健康度清零），
    /// 仅刷新连接信息、权重、标签与 expire_at。
    pub async fn upsert_nodes(&self, nodes: &[Node]) -> Result<BatchResult> {
        let mut res = BatchResult::default();
        if nodes.is_empty() {
            return Ok(res);
        }

        let existing = self.existing_ids(nodes.iter().map(|n| n.id.as_str())).await?;

        let sql = self.dialect.q(
            r#"INSERT INTO nodes
(id, host, port, username, password_enc, proto, country, vendor, tags, weight,
 state, created_at, updated_at, expire_at, draining_since, disabled, health,
 raw_config, subscription_id, bridge_port, tls, skip_cert_verify, geo)
VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)
ON CONFLICT (id) DO UPDATE SET
 host = excluded.host,
 port = excluded.port,
 username = excluded.username,
 password_enc = excluded.password_enc,
 proto = excluded.proto,
 country = COALESCE(excluded.country, nodes.country),
 vendor = COALESCE(excluded.vendor, nodes.vendor),
 tags = excluded.tags,
 weight = excluded.weight,
 updated_at = excluded.updated_at,
 expire_at = excluded.expire_at,
 disabled = excluded.disabled,
 raw_config = excluded.raw_config,
 subscription_id = excluded.subscription_id,
 bridge_port = excluded.bridge_port,
 tls = excluded.tls,
 skip_cert_verify = excluded.skip_cert_verify,
 geo = COALESCE(excluded.geo, nodes.geo)"#,
        );

        let mut tx = self.pool.begin().await?;
        for n in nodes {
            let pw = match &n.password {
                Some(p) => Some(self.cipher.encrypt(p)?),
                None => None,
            };
            let raw_json = match &n.raw_config {
                Some(v) => Some(serde_json::to_string(v)?),
                None => None,
            };
            let r = sqlx::query(&sql)
                .bind(&n.id)
                .bind(&n.host)
                .bind(n.port as i64)
                .bind(n.username.clone())
                .bind(pw)
                .bind(n.proto.to_string())
                .bind(n.country.clone())
                .bind(n.vendor.clone())
                .bind(serde_json::to_string(&n.tags)?)
                .bind(n.weight as i64)
                .bind(n.state.as_str())
                .bind(n.created_at)
                .bind(n.updated_at)
                .bind(n.expire_at)
                .bind(n.draining_since)
                .bind(n.disabled as i64)
                .bind(serde_json::to_string(&n.health)?)
                .bind(raw_json)
                .bind(n.subscription_id.clone())
                .bind(n.bridge_port.map(|p| p as i64))
                .bind(n.tls as i64)
                .bind(n.skip_cert_verify as i64)
                .bind(n.geo.as_ref().map(|g| serde_json::to_string(g).unwrap_or_default()))
                .execute(&mut *tx)
                .await;

            match r {
                Ok(_) => {
                    if existing.contains(&n.id) {
                        res.updated += 1;
                    } else {
                        res.inserted += 1;
                    }
                    res.ids.push(n.id.clone());
                }
                Err(e) => {
                    res.failed += 1;
                    res.errors.push((n.endpoint(), e.to_string()));
                }
            }
        }
        tx.commit().await?;
        Ok(res)
    }

    async fn existing_ids<'a>(
        &self,
        ids: impl Iterator<Item = &'a str>,
    ) -> Result<std::collections::HashSet<String>> {
        let ids: Vec<&str> = ids.collect();
        let mut out = std::collections::HashSet::new();
        // 分批 IN 查询，避免超出参数上限
        for chunk in ids.chunks(400) {
            let ph = std::iter::repeat("?").take(chunk.len()).collect::<Vec<_>>().join(",");
            let sql = self.dialect.q(&format!("SELECT id FROM nodes WHERE id IN ({ph})"));
            let mut q = sqlx::query(&sql);
            for c in chunk {
                q = q.bind(*c);
            }
            for row in q.fetch_all(&self.pool).await? {
                out.insert(row.get::<String, _>("id"));
            }
        }
        Ok(out)
    }

    /// 载入全部未被逻辑删除的节点（启动时热身用）
    pub async fn load_nodes(&self) -> Result<Vec<Node>> {
        let rows = sqlx::query("SELECT * FROM nodes WHERE state <> 'REMOVED'")
            .fetch_all(&self.pool)
            .await?;
        Ok(rows.into_iter().filter_map(|r| self.row_to_node(&r).ok()).collect())
    }

    pub async fn get_node(&self, id: &str) -> Result<Option<Node>> {
        let row = sqlx::query(&self.dialect.q("SELECT * FROM nodes WHERE id = ?"))
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        match row {
            Some(r) => Ok(Some(self.row_to_node(&r)?)),
            None => Ok(None),
        }
    }

    /// 持久化运行时变更（状态 / 健康度 / 排空时间）
    pub async fn save_runtime(&self, nodes: &[Node]) -> Result<()> {
        if nodes.is_empty() {
            return Ok(());
        }
        let sql = self.dialect.q(
            "UPDATE nodes SET state = ?, health = ?, updated_at = ?, draining_since = ?, disabled = ?, expire_at = ? WHERE id = ?",
        );
        let mut tx = self.pool.begin().await?;
        for n in nodes {
            sqlx::query(&sql)
                .bind(n.state.as_str())
                .bind(serde_json::to_string(&n.health)?)
                .bind(n.updated_at)
                .bind(n.draining_since)
                .bind(n.disabled as i64)
                .bind(n.expire_at)
                .bind(&n.id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn delete_nodes(&self, ids: &[String]) -> Result<u64> {
        let mut total = 0u64;
        for chunk in ids.chunks(400) {
            let ph = std::iter::repeat("?").take(chunk.len()).collect::<Vec<_>>().join(",");
            let sql = self.dialect.q(&format!("DELETE FROM nodes WHERE id IN ({ph})"));
            let mut q = sqlx::query(&sql);
            for c in chunk {
                q = q.bind(c.as_str());
            }
            total += q.execute(&self.pool).await?.rows_affected();
        }
        Ok(total)
    }

    pub async fn clear_nodes(&self) -> Result<u64> {
        Ok(sqlx::query("DELETE FROM nodes").execute(&self.pool).await?.rows_affected())
    }

    fn row_to_node(&self, r: &AnyRow) -> Result<Node> {
        let pw_enc: Option<String> = r.try_get("password_enc").unwrap_or(None);
        let password = pw_enc.map(|e| self.cipher.decrypt_lenient(&e));
        let tags: Vec<String> =
            serde_json::from_str(&r.get::<String, _>("tags")).unwrap_or_default();
        let health: Health =
            serde_json::from_str(&r.get::<String, _>("health")).unwrap_or_default();
        let state = match r.get::<String, _>("state").as_str() {
            "PENDING" => NodeState::Pending,
            "HEALTHY" => NodeState::Healthy,
            "DEGRADED" => NodeState::Degraded,
            "DEAD" => NodeState::Dead,
            "DRAINING" => NodeState::Draining,
            _ => NodeState::Removed,
        };
        let raw_config: Option<serde_json::Value> = r
            .try_get::<Option<String>, _>("raw_config")
            .unwrap_or(None)
            .and_then(|s| serde_json::from_str(&s).ok());
        let subscription_id: Option<String> = r.try_get("subscription_id").unwrap_or(None);
        let bridge_port: Option<u16> = r
            .try_get::<Option<i64>, _>("bridge_port")
            .unwrap_or(None)
            .map(|v| v as u16);
        let tls = r.try_get::<i64, _>("tls").unwrap_or(0) != 0;
        let skip_cert_verify = r.try_get::<i64, _>("skip_cert_verify").unwrap_or(0) != 0;
        let geo: Option<serde_json::Value> = r
            .try_get::<Option<String>, _>("geo")
            .unwrap_or(None)
            .and_then(|s| serde_json::from_str(&s).ok());
        Ok(Node {
            id: r.get::<String, _>("id"),
            host: r.get::<String, _>("host"),
            port: r.get::<i64, _>("port") as u16,
            username: r.try_get("username").unwrap_or(None),
            password,
            proto: UpstreamProto::from_str(&r.get::<String, _>("proto"))
                .unwrap_or(UpstreamProto::Http),
            country: r.try_get("country").unwrap_or(None),
            vendor: r.try_get("vendor").unwrap_or(None),
            tags,
            weight: r.get::<i64, _>("weight") as u32,
            state,
            created_at: r.get::<i64, _>("created_at"),
            updated_at: r.get::<i64, _>("updated_at"),
            expire_at: r.get::<i64, _>("expire_at"),
            draining_since: r.try_get("draining_since").unwrap_or(None),
            disabled: r.get::<i64, _>("disabled") != 0,
            health,
            raw_config,
            subscription_id,
            bridge_port,
            tls,
            skip_cert_verify,
            geo,
        })
    }

    // -----------------------------------------------------------------------
    // 凭据
    // -----------------------------------------------------------------------

    pub async fn upsert_credential(&self, c: &Credential) -> Result<()> {
        let sql = self.dialect.q(
            r#"INSERT INTO credentials
(id, username, password_enc, enabled, remark, authorization_no, allowed_domains, max_conns, pool_tags, created_at)
VALUES (?,?,?,?,?,?,?,?,?,?)
ON CONFLICT (username) DO UPDATE SET
 password_enc = excluded.password_enc,
 enabled = excluded.enabled,
 remark = excluded.remark,
 authorization_no = excluded.authorization_no,
 allowed_domains = excluded.allowed_domains,
 max_conns = excluded.max_conns,
 pool_tags = excluded.pool_tags"#,
        );
        sqlx::query(&sql)
            .bind(&c.id)
            .bind(&c.username)
            .bind(self.cipher.encrypt(&c.password)?)
            .bind(c.enabled as i64)
            .bind(&c.remark)
            .bind(&c.authorization_no)
            .bind(serde_json::to_string(&c.allowed_domains)?)
            .bind(c.max_conns as i64)
            .bind(serde_json::to_string(&c.pool_tags)?)
            .bind(c.created_at)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn load_credentials(&self) -> Result<Vec<Credential>> {
        let rows = sqlx::query("SELECT * FROM credentials").fetch_all(&self.pool).await?;
        Ok(rows
            .into_iter()
            .map(|r| Credential {
                id: r.get::<String, _>("id"),
                username: r.get::<String, _>("username"),
                password: self.cipher.decrypt_lenient(&r.get::<String, _>("password_enc")),
                enabled: r.get::<i64, _>("enabled") != 0,
                remark: r.get::<String, _>("remark"),
                authorization_no: r.get::<String, _>("authorization_no"),
                allowed_domains: serde_json::from_str(&r.get::<String, _>("allowed_domains"))
                    .unwrap_or_default(),
                max_conns: r.get::<i64, _>("max_conns") as u32,
                pool_tags: serde_json::from_str(&r.get::<String, _>("pool_tags"))
                    .unwrap_or_default(),
                created_at: r.get::<i64, _>("created_at"),
            })
            .collect())
    }

    pub async fn delete_credential(&self, id: &str) -> Result<u64> {
        Ok(sqlx::query(&self.dialect.q("DELETE FROM credentials WHERE id = ?"))
            .bind(id)
            .execute(&self.pool)
            .await?
            .rows_affected())
    }

    // -----------------------------------------------------------------------
    // 设置（探测策略等运行时可切换项）
    // -----------------------------------------------------------------------

    pub async fn set_setting(&self, k: &str, v: &str) -> Result<()> {
        let sql = self.dialect.q(
            "INSERT INTO settings(k, v, updated_at) VALUES (?,?,?) \
             ON CONFLICT (k) DO UPDATE SET v = excluded.v, updated_at = excluded.updated_at",
        );
        sqlx::query(&sql).bind(k).bind(v).bind(now()).execute(&self.pool).await?;
        Ok(())
    }

    pub async fn get_setting(&self, k: &str) -> Result<Option<String>> {
        Ok(sqlx::query(&self.dialect.q("SELECT v FROM settings WHERE k = ?"))
            .bind(k)
            .fetch_optional(&self.pool)
            .await?
            .map(|r| r.get::<String, _>("v")))
    }

    // -----------------------------------------------------------------------
    // 探测结果 / 审计
    // -----------------------------------------------------------------------

    pub async fn record_probes(&self, outcomes: &[(ProbeOutcome, String)]) -> Result<()> {
        if outcomes.is_empty() {
            return Ok(());
        }
        let sql = self.dialect.q(
            "INSERT INTO probe_results(id,node_id,endpoint,level,target,ok,latency_ms,http_status,exit_ip,error,at) \
             VALUES (?,?,?,?,?,?,?,?,?,?,?)",
        );
        let mut tx = self.pool.begin().await?;
        for (o, target) in outcomes {
            sqlx::query(&sql)
                .bind(format!("{}-{}-{}", o.node_id, o.at, rand_suffix()))
                .bind(&o.node_id)
                .bind(&o.endpoint)
                .bind(format!("{:?}", o.level))
                .bind(target)
                .bind(o.ok as i64)
                .bind(o.latency_ms.map(|v| v as i64))
                .bind(o.http_status.map(|v| v as i64))
                .bind(o.exit_ip.clone())
                .bind(o.error.clone())
                .bind(o.at)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn recent_probes(&self, node_id: &str, limit: i64) -> Result<Vec<serde_json::Value>> {
        let sql = self
            .dialect
            .q("SELECT * FROM probe_results WHERE node_id = ? ORDER BY at DESC LIMIT ?");
        let rows = sqlx::query(&sql).bind(node_id).bind(limit).fetch_all(&self.pool).await?;
        Ok(rows
            .into_iter()
            .map(|r| {
                serde_json::json!({
                    "level": r.get::<String, _>("level"),
                    "target": r.get::<String, _>("target"),
                    "ok": r.get::<i64, _>("ok") != 0,
                    "latency_ms": r.try_get::<Option<i64>, _>("latency_ms").unwrap_or(None),
                    "http_status": r.try_get::<Option<i64>, _>("http_status").unwrap_or(None),
                    "exit_ip": r.try_get::<Option<String>, _>("exit_ip").unwrap_or(None),
                    "error": r.try_get::<Option<String>, _>("error").unwrap_or(None),
                    "at": r.get::<i64, _>("at"),
                })
            })
            .collect())
    }

    pub async fn audit(&self, actor: &str, action: &str, target: &str, detail: &str) -> Result<()> {
        let sql = self
            .dialect
            .q("INSERT INTO audit_log(id, at, actor, action, target, detail) VALUES (?,?,?,?,?,?)");
        let t = now();
        sqlx::query(&sql)
            .bind(format!("{t}-{}", rand_suffix()))
            .bind(t)
            .bind(actor)
            .bind(action)
            .bind(target)
            .bind(detail)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// 清理过期探测记录与审计
    pub async fn gc(&self, probe_retention_secs: i64, audit_retention_days: u32) -> Result<()> {
        let t = now();
        sqlx::query(&self.dialect.q("DELETE FROM probe_results WHERE at < ?"))
            .bind(t - probe_retention_secs)
            .execute(&self.pool)
            .await?;
        sqlx::query(&self.dialect.q("DELETE FROM audit_log WHERE at < ?"))
            .bind(t - audit_retention_days as i64 * 86400)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    // -----------------------------------------------------------------------
    // 机场订阅
    // -----------------------------------------------------------------------

    pub async fn upsert_subscription(&self, s: &Subscription) -> Result<()> {
        let sql = self.dialect.q(
            r#"INSERT INTO subscriptions
(id, name, url, format, user_agent, interval_secs, enabled, token_mask,
 last_sync_at, last_status, last_error, node_count, tags, created_at, updated_at)
VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)
ON CONFLICT (id) DO UPDATE SET
 name = excluded.name,
 url = excluded.url,
 format = excluded.format,
 user_agent = excluded.user_agent,
 interval_secs = excluded.interval_secs,
 enabled = excluded.enabled,
 token_mask = excluded.token_mask,
 last_sync_at = excluded.last_sync_at,
 last_status = excluded.last_status,
 last_error = excluded.last_error,
 node_count = excluded.node_count,
 tags = excluded.tags,
 updated_at = excluded.updated_at"#,
        );
        sqlx::query(&sql)
            .bind(&s.id)
            .bind(&s.name)
            .bind(&s.url)
            .bind(s.format.as_str())
            .bind(s.user_agent.clone())
            .bind(s.interval_secs as i64)
            .bind(s.enabled as i64)
            .bind(s.token_mask.clone())
            .bind(s.last_sync_at)
            .bind(s.last_status.clone())
            .bind(s.last_error.clone())
            .bind(s.node_count as i64)
            .bind(serde_json::to_string(&s.tags)?)
            .bind(s.created_at)
            .bind(s.updated_at)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn load_subscriptions(&self) -> Result<Vec<Subscription>> {
        let rows = sqlx::query("SELECT * FROM subscriptions ORDER BY created_at DESC")
            .fetch_all(&self.pool)
            .await?;
        Ok(rows.into_iter().filter_map(|r| self.row_to_sub(&r).ok()).collect())
    }

    pub async fn get_subscription(&self, id: &str) -> Result<Option<Subscription>> {
        let row = sqlx::query(&self.dialect.q("SELECT * FROM subscriptions WHERE id = ?"))
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        match row {
            Some(r) => Ok(Some(self.row_to_sub(&r)?)),
            None => Ok(None),
        }
    }

    /// 更新订阅同步结果（成功 / 失败都写）
    pub async fn update_sub_sync_result(
        &self,
        id: &str,
        last_sync_at: Option<i64>,
        status: &str,
        error: Option<&str>,
        node_count: usize,
    ) -> Result<()> {
        let sql = self.dialect.q(
            "UPDATE subscriptions SET last_sync_at = ?, last_status = ?, last_error = ?, node_count = ?, updated_at = ? WHERE id = ?",
        );
        sqlx::query(&sql)
            .bind(last_sync_at)
            .bind(status)
            .bind(error)
            .bind(node_count as i64)
            .bind(now())
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn delete_subscription(&self, id: &str) -> Result<u64> {
        // 先清该订阅下的节点
        let _ = self.prune_subscription_nodes(id).await;
        Ok(sqlx::query(&self.dialect.q("DELETE FROM subscriptions WHERE id = ?"))
            .bind(id)
            .execute(&self.pool)
            .await?
            .rows_affected())
    }

    /// 删除某个订阅名下、但不在 `keep` 集合内的节点（增量同步后清理已下线节点）
    pub async fn prune_subscription_nodes(&self, sub_id: &str) -> Result<u64> {
        let sql = self.dialect.q(
            "DELETE FROM nodes WHERE subscription_id = ? AND state <> 'REMOVED'",
        );
        Ok(sqlx::query(&sql)
            .bind(sub_id)
            .execute(&self.pool)
            .await?
            .rows_affected())
    }

    pub async fn nodes_by_subscription(&self, sub_id: &str) -> Result<Vec<Node>> {
        let rows = sqlx::query(&self.dialect.q(
            "SELECT * FROM nodes WHERE subscription_id = ? AND state <> 'REMOVED'",
        ))
        .bind(sub_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().filter_map(|r| self.row_to_node(&r).ok()).collect())
    }

    fn row_to_sub(&self, r: &AnyRow) -> Result<Subscription> {
        let enabled = r.get::<i64, _>("enabled") != 0;
        let last_sync_at: Option<i64> = r.try_get("last_sync_at").unwrap_or(None);
        let tags: Vec<String> =
            serde_json::from_str(&r.get::<String, _>("tags")).unwrap_or_default();
        let format = match r.get::<String, _>("format").as_str() {
            "uri" => iprelay_core::types::SubFormat::Uri,
            "base64" => iprelay_core::types::SubFormat::Base64,
            "auto" => iprelay_core::types::SubFormat::Auto,
            _ => iprelay_core::types::SubFormat::Clash,
        };
        Ok(Subscription {
            id: r.get::<String, _>("id"),
            name: r.get::<String, _>("name"),
            url: r.get::<String, _>("url"),
            format,
            user_agent: r.try_get("user_agent").unwrap_or_default(),
            interval_secs: r.get::<i64, _>("interval_secs"),
            enabled,
            token_mask: r.try_get("token_mask").unwrap_or(None),
            last_sync_at,
            last_status: r.try_get("last_status").unwrap_or_default(),
            last_error: r.try_get("last_error").unwrap_or(None),
            node_count: r.get::<i64, _>("node_count"),
            tags,
            created_at: r.get::<i64, _>("created_at"),
            updated_at: r.get::<i64, _>("updated_at"),
        })
    }

    // -----------------------------------------------------------------------
    // 导出订阅令牌（P3 导出用，这里先落地存储）
    // -----------------------------------------------------------------------

    pub async fn create_export_token(&self, t: &ExportToken) -> Result<()> {
        let sql = self.dialect.q(
            r#"INSERT INTO export_tokens
(token, cred_id, mode, sub_id, format, remark, enabled, hits, last_hit_at, created_at)
VALUES (?,?,?,?,?,?,?,?,?,?)
ON CONFLICT (token) DO UPDATE SET
 cred_id = excluded.cred_id,
 mode = excluded.mode,
 sub_id = excluded.sub_id,
 format = excluded.format,
 remark = excluded.remark,
 enabled = excluded.enabled"#,
        );
        sqlx::query(&sql)
            .bind(&t.token)
            .bind(&t.cred_id)
            .bind(t.mode.to_string())
            .bind(&t.sub_id)
            .bind(&t.format)
            .bind(&t.remark)
            .bind(t.enabled as i64)
            .bind(t.hits)
            .bind(t.last_hit_at)
            .bind(t.created_at)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// 更新导出令牌（不触碰 created_at / hits / last_hit_at）
    pub async fn update_export_token(&self, t: &ExportToken) -> Result<u64> {
        let sql = self.dialect.q(
            r#"UPDATE export_tokens SET
 cred_id = ?,
 mode = ?,
 sub_id = ?,
 format = ?,
 remark = ?,
 enabled = ?
 WHERE token = ?"#,
        );
        let n = sqlx::query(&sql)
            .bind(&t.cred_id)
            .bind(t.mode.to_string())
            .bind(&t.sub_id)
            .bind(&t.format)
            .bind(&t.remark)
            .bind(t.enabled as i64)
            .bind(&t.token)
            .execute(&self.pool)
            .await?
            .rows_affected();
        Ok(n)
    }

    pub async fn resolve_export_token(&self, token: &str) -> Result<Option<ExportToken>> {
        let row = sqlx::query(&self.dialect.q("SELECT * FROM export_tokens WHERE token = ?"))
            .bind(token)
            .fetch_optional(&self.pool)
            .await?;
        match row {
            Some(r) => Ok(Some(self.row_to_token(&r)?)),
            None => Ok(None),
        }
    }

    pub async fn list_export_tokens(&self) -> Result<Vec<ExportToken>> {
        let rows = sqlx::query("SELECT * FROM export_tokens ORDER BY created_at DESC")
            .fetch_all(&self.pool)
            .await?;
        Ok(rows.into_iter().filter_map(|r| self.row_to_token(&r).ok()).collect())
    }

    /// 命中计数 +1（用于导出订阅访问控制）
    pub async fn bump_export_token(&self, token: &str) -> Result<()> {
        let sql = self.dialect.q(
            "UPDATE export_tokens SET hits = hits + 1, last_hit_at = ? WHERE token = ?",
        );
        sqlx::query(&sql)
            .bind(now())
            .bind(token)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn revoke_export_token(&self, token: &str) -> Result<u64> {
        Ok(sqlx::query(&self.dialect.q("DELETE FROM export_tokens WHERE token = ?"))
            .bind(token)
            .execute(&self.pool)
            .await?
            .rows_affected())
    }

    fn row_to_token(&self, r: &AnyRow) -> Result<ExportToken> {
        let mode = match r.get::<String, _>("mode").as_str() {
            "upstream" => iprelay_core::types::ExportMode::Upstream,
            _ => iprelay_core::types::ExportMode::Entry,
        };
        Ok(ExportToken {
            token: r.get::<String, _>("token"),
            cred_id: r.get::<String, _>("cred_id"),
            mode,
            sub_id: r.try_get("sub_id").unwrap_or(None),
            format: r
                .try_get::<String, _>("format")
                .unwrap_or_else(|_| "clash".into()),
            remark: r.get::<String, _>("remark"),
            enabled: r.get::<i64, _>("enabled") != 0,
            hits: r.get::<i64, _>("hits"),
            last_hit_at: r.try_get("last_hit_at").unwrap_or(None),
            created_at: r.get::<i64, _>("created_at"),
        })
    }
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// 进程内唯一后缀。
///
/// 必须包含**进程 pid + 启动纳秒**，否则跨进程重启后会与历史 ID 冲突
/// （曾因纯自增计数器导致测试临时目录被复用、断言失败）。
fn rand_suffix() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};
    static C: AtomicU64 = AtomicU64::new(0);
    static SEED: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let seed = *SEED.get_or_init(|| {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        nanos ^ ((std::process::id() as u64) << 32)
    });
    format!("{:x}{:x}", seed, C.fetch_add(1, Ordering::Relaxed))
}

fn redact_dsn(url: &str) -> String {
    match (url.find("://"), url.find('@')) {
        (Some(a), Some(b)) if b > a => format!("{}://***@{}", &url[..a], &url[b + 1..]),
        _ => url.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iprelay_core::types::make_node_id;

    fn mknode(host: &str, port: u16, user: &str) -> Node {
        Node {
            id: make_node_id(host, port, Some(user)),
            host: host.into(),
            port,
            username: Some(user.into()),
            password: Some("s3cr3t".into()),
            proto: UpstreamProto::Http,
            country: None,
            vendor: None,
            tags: vec!["t1".into()],
            weight: 100,
            state: NodeState::Pending,
            created_at: 1,
            updated_at: 1,
            expire_at: 86401,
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

    async fn tmp_store() -> Store {
        let dir = std::env::temp_dir().join(format!("iprelay-test-{}", rand_suffix()));
        std::fs::create_dir_all(&dir).unwrap();
        Store::connect("", dir.to_str().unwrap(), "test-master-key").await.unwrap()
    }

    #[test]
    fn pg_placeholder_rewrite() {
        let d = Dialect::Postgres;
        assert_eq!(d.q("SELECT * FROM t WHERE a=? AND b=?"), "SELECT * FROM t WHERE a=$1 AND b=$2");
        // 字符串内的 ? 不改写
        assert_eq!(d.q("SELECT '?' , ?"), "SELECT '?' , $1");
        assert_eq!(Dialect::Sqlite.q("a=?"), "a=?");
    }

    #[tokio::test]
    async fn upsert_counts_insert_then_update() {
        let s = tmp_store().await;
        let n1 = mknode("1.2.3.4", 8080, "u1");
        let r = s.upsert_nodes(&[n1.clone()]).await.unwrap();
        assert_eq!((r.inserted, r.updated, r.failed), (1, 0, 0));

        // 同一 (host,port,user) → 同 ID → 应计为更新
        let r2 = s.upsert_nodes(&[n1.clone()]).await.unwrap();
        assert_eq!((r2.inserted, r2.updated, r2.failed), (0, 1, 0));

        let loaded = s.load_nodes().await.unwrap();
        assert_eq!(loaded.len(), 1);
        // 密码加密落盘、读出解密还原
        assert_eq!(loaded[0].password.as_deref(), Some("s3cr3t"));
        assert_eq!(loaded[0].tags, vec!["t1".to_string()]);
    }

    #[tokio::test]
    async fn password_is_encrypted_at_rest() {
        let s = tmp_store().await;
        s.upsert_nodes(&[mknode("5.6.7.8", 1080, "bob")]).await.unwrap();
        let raw: String = sqlx::query("SELECT password_enc FROM nodes")
            .fetch_one(&s.pool)
            .await
            .unwrap()
            .get("password_enc");
        assert!(raw.starts_with("v1:"), "落盘应为密文: {raw}");
        assert!(!raw.contains("s3cr3t"));
    }

    #[tokio::test]
    async fn runtime_state_roundtrip() {
        let s = tmp_store().await;
        let mut n = mknode("9.9.9.9", 3128, "c");
        s.upsert_nodes(&[n.clone()]).await.unwrap();
        n.state = NodeState::Healthy;
        n.health.on_success(120.0, 100);
        s.save_runtime(&[n.clone()]).await.unwrap();
        let got = s.get_node(&n.id).await.unwrap().unwrap();
        assert_eq!(got.state, NodeState::Healthy);
        assert_eq!(got.health.ewma_latency_ms, Some(120.0));
    }

    #[tokio::test]
    async fn settings_and_credentials() {
        let s = tmp_store().await;
        s.set_setting("probe.mode", "full").await.unwrap();
        assert_eq!(s.get_setting("probe.mode").await.unwrap().as_deref(), Some("full"));
        s.set_setting("probe.mode", "tiered").await.unwrap();
        assert_eq!(s.get_setting("probe.mode").await.unwrap().as_deref(), Some("tiered"));

        let c = Credential {
            id: "c1".into(),
            username: "spider".into(),
            password: "pw".into(),
            enabled: true,
            remark: "爬虫A".into(),
            authorization_no: "AUTH-001".into(),
            allowed_domains: vec!["github.com".into()],
            max_conns: 100,
            pool_tags: vec![],
            created_at: 1,
        };
        s.upsert_credential(&c).await.unwrap();
        let list = s.load_credentials().await.unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].password, "pw");
        assert_eq!(list[0].allowed_domains, vec!["github.com".to_string()]);
    }
}
