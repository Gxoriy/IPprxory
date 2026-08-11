//! iprelay —— 自研 IP 代理中转站统一入口。
//!
//! ```text
//! iprelay run                        # 一体化：南向 HTTP + SOCKS5 + 管理 API + Web UI
//! iprelay run --mode data            # 只跑数据面（南向代理）
//! iprelay run --mode control         # 只跑管理面（API + Web UI + 探测调度）
//! iprelay check -f proxies.txt -u github.com   # 【验收标准第一条】离线批量验活
//! iprelay gen-config -o iprelay.toml # 导出一份带注释的默认配置
//! ```

use clap::{Parser, Subcommand, ValueEnum};
use iprelay_core::config::Config;
use iprelay_core::parse;
use iprelay_core::types::UpstreamProto;
use iprelay_dataplane::DataPlane;
use iprelay_pool::Pool;
use iprelay_probe::{ProbeScheduler, Prober};
use iprelay_store::Store;
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(
    name = "iprelay",
    version,
    about = "自研 IP 代理中转站：南向 HTTP/SOCKS5 → 北向 HTTP/SOCKS5 混转 + 池化调度"
)]
struct Cli {
    /// 配置文件路径（默认依次查找 ./iprelay.toml、./config/iprelay.toml）
    #[arg(short, long, global = true)]
    config: Option<PathBuf>,

    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// 启动服务
    Run(RunArgs),
    /// 批量验活：粘一批 `ip 端口 用户 密码` + 一个测试网址，逐条回报是否可用
    Check(CheckArgs),
    /// 机场订阅：解析 Clash/SS/V2Ray 订阅并导入为节点
    Sync(SyncArgs),
    /// 导出默认配置
    GenConfig {
        #[arg(short, long, default_value = "iprelay.toml")]
        out: PathBuf,
    },
}

#[derive(clap::Args, Debug, Default)]
struct RunArgs {
    /// 运行模式
    #[arg(long, value_enum, default_value_t = Mode::All)]
    mode: Mode,
    /// Web UI 静态资源目录（存在才托管）
    #[arg(long, default_value = "./web")]
    web: String,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum, Default)]
enum Mode {
    /// 一体化（默认）
    #[default]
    All,
    /// 仅数据面
    Data,
    /// 仅管理面
    Control,
}

#[derive(clap::Args, Debug)]
struct CheckArgs {
    /// 代理清单文件（每行一条，支持 ip:port:user:pass / ip port user pass / http://user:pass@ip:port 等）
    #[arg(short, long)]
    file: Option<PathBuf>,
    /// 直接内联传入清单（与 --file 二选一；多行用 \n 分隔）
    #[arg(short = 't', long)]
    text: Option<String>,
    /// 测试网址，例如 github.com / https://github.com
    #[arg(short, long, default_value = "https://github.com")]
    url: String,
    /// 未显式标注协议时的默认上游协议
    #[arg(long, value_enum, default_value = "http")]
    proto: ProtoArg,
    /// 并发
    #[arg(long, default_value_t = 100)]
    concurrency: usize,
    /// 单条超时（毫秒）
    #[arg(long, default_value_t = 10_000)]
    timeout_ms: u64,
    /// 以 JSON 输出（便于脚本消费）
    #[arg(long)]
    json: bool,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
enum ProtoArg {
    Http,
    Socks5,
}

impl From<ProtoArg> for UpstreamProto {
    fn from(p: ProtoArg) -> Self {
        match p {
            ProtoArg::Http => UpstreamProto::Http,
            ProtoArg::Socks5 => UpstreamProto::Socks5,
        }
    }
}

#[derive(clap::Args, Debug)]
struct SyncArgs {
    /// 本地订阅文件（Clash YAML / base64 / URI 列表）
    #[arg(short, long)]
    file: Option<PathBuf>,
    /// 远程订阅链接（http/https，含 token 也行）
    #[arg(short = 'u', long)]
    url: Option<String>,
    /// 已有订阅 ID（用于增量重新同步，保留订阅元信息）
    #[arg(long)]
    sub_id: Option<String>,
    /// 订阅名称（--url 模式下用于落库记录；--file 模式可选）
    #[arg(long, default_value = "手动导入")]
    name: String,
    /// 仅解析并打印，不落库
    #[arg(long)]
    dry_run: bool,
    /// 节点过期 TTL（秒），默认 86400
    #[arg(long, default_value_t = 86_400)]
    ttl: i64,
    /// 拉取远程订阅的超时（毫秒）
    #[arg(long, default_value_t = 30_000)]
    timeout_ms: u64,
    /// 拉取远程订阅使用的 User-Agent
    #[arg(long)]
    user_agent: Option<String>,
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    rt.block_on(async move {
        match cli.cmd.unwrap_or(Cmd::Run(RunArgs {
            mode: Mode::All,
            web: "./web".into(),
        })) {
            Cmd::Run(a) => run(cli.config, a).await,
            Cmd::Check(a) => check(cli.config, a).await,
            Cmd::Sync(a) => sync(cli.config, a).await,
            Cmd::GenConfig { out } => gen_config(out),
        }
    })
}

// ---------------------------------------------------------------------------
// 配置
// ---------------------------------------------------------------------------

fn load_config(explicit: Option<PathBuf>) -> anyhow::Result<Config> {
    let path = explicit.or_else(|| {
        ["./iprelay.toml", "./config/iprelay.toml"]
            .iter()
            .map(PathBuf::from)
            .find(|p| p.exists())
    });
    if let Some(p) = &path {
        tracing::debug!(path = %p.display(), "使用配置文件");
    }
    Ok(Config::load(path.as_deref())?)
}

fn gen_config(out: PathBuf) -> anyhow::Result<()> {
    let cfg = Config::default();
    let text = toml_with_header(&cfg)?;
    std::fs::write(&out, text)?;
    println!("已写出默认配置: {}", out.display());
    println!("提示：生产环境务必修改 [security].master_key 与 [auth].admin_token");
    Ok(())
}

fn toml_with_header(cfg: &Config) -> anyhow::Result<String> {
    let body = toml::to_string_pretty(cfg)?;
    Ok(format!(
        "# iprelay 配置（环境变量 IPRELAY_* 可覆盖，优先级最高）\n\
         # storage.database_url 留空 = 使用 SQLite（零依赖）；\n\
         #   生产切 PostgreSQL 只需改成 postgres://user:pass@host:5432/iprelay\n\
         # probe.mode: \"full\" = 按时全量 | \"tiered\" = 分级 + 被动（默认，省流量）\n\n{body}"
    ))
}

// ---------------------------------------------------------------------------
// run
// ---------------------------------------------------------------------------

async fn run(cfg_path: Option<PathBuf>, args: RunArgs) -> anyhow::Result<()> {
    let cfg = load_config(cfg_path)?;
    let _guards = iprelay_core::logging::init(&cfg.log);

    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        mode = ?args.mode,
        "iprelay 启动中"
    );

    // 存储
    let store = Store::connect(
        &cfg.storage.database_url,
        &cfg.storage.data_dir,
        &cfg.security.master_key,
    )
    .await?;

    // 节点池（从库里恢复上次的节点档案）
    let pool = Pool::new(cfg.clone(), store).await;
    tracing::info!(nodes = pool.len(), "节点池已就绪");

    // 生命周期守护（TTL 临期 → DRAINING → 宽限强断 → REMOVED / 定期落盘 / GC）
    let _life = iprelay_pool::lifecycle::spawn(pool.clone());

    // 数据面
    let dp = DataPlane::new(pool.clone()).await;

    // 探测调度器（仅管理面/一体化启动，避免多副本重复探测）
    let prober = Prober::new(cfg.probe.concurrency, cfg.probe.timeout_ms);
    let sched = if matches!(args.mode, Mode::All | Mode::Control) && cfg.probe.enabled {
        let h = ProbeScheduler::spawn(pool.clone(), prober.clone());
        tracing::info!(mode = ?cfg.probe.mode, "探测调度器已启动");
        Some(h)
    } else {
        None
    };

    let mut tasks: Vec<tokio::task::JoinHandle<()>> = Vec::new();

    // 订阅定时刷新器（独立于管理面，只要节点池在就运行）
    tasks.push(iprelay_api::start_subscription_scheduler(pool.clone(), 60));

    // --- 南向监听 ---
    if matches!(args.mode, Mode::All | Mode::Data) {
        let d1 = dp.clone();
        let addr = cfg.server.http_listen.clone();
        tasks.push(tokio::spawn(async move {
            if let Err(e) = iprelay_dataplane::serve_http(d1, &addr).await {
                tracing::error!(error = %e, %addr, "HTTP 监听退出");
            }
        }));

        let d2 = dp.clone();
        let addr = cfg.server.socks5_listen.clone();
        tasks.push(tokio::spawn(async move {
            if let Err(e) = iprelay_dataplane::serve_socks5(d2, &addr).await {
                tracing::error!(error = %e, %addr, "SOCKS5 监听退出");
            }
        }));
    }

    // --- 管理面 ---
    if matches!(args.mode, Mode::All | Mode::Control) {
        let state = iprelay_api::AppState {
            pool: pool.clone(),
            dp: dp.clone(),
            prober: prober.clone(),
            sched: sched.clone(),
            started_at: chrono::Utc::now().timestamp(),
        };
        let app = iprelay_api::router(state, Some(&args.web));
        let addr = cfg.server.admin_listen.clone();
        let listener = tokio::net::TcpListener::bind(&addr).await?;
        tracing::info!(%addr, "管理 API / Web UI 已监听");
        tasks.push(tokio::spawn(async move {
            if let Err(e) = axum::serve(listener, app).await {
                tracing::error!(error = %e, "管理 API 退出");
            }
        }));
    }

    // --- 周期落库：把内存中的健康/状态/流量刷入数据库，避免重启或 reload_from_store 丢失 ---
    {
        let pool = pool.clone();
        let flush_secs = cfg.storage.flush_interval_secs.max(1);
        tasks.push(tokio::spawn(async move {
            let mut ticker = tokio::time::interval(std::time::Duration::from_secs(flush_secs));
            loop {
                ticker.tick().await;
                pool.flush().await;
            }
        }));
    }

    banner(&cfg, args.mode);

    // --- 优雅退出 ---
    shutdown_signal().await;
    tracing::info!("收到退出信号，开始收尾");
    if let Some(h) = &sched {
        h.stop();
    }
    pool.stop_bridges().await;
    pool.flush().await;
    for t in tasks {
        t.abort();
    }
    tracing::info!("已退出");
    Ok(())
}

fn banner(cfg: &Config, mode: Mode) {
    println!("\n  iprelay v{} [{:?}]", env!("CARGO_PKG_VERSION"), mode);
    if matches!(mode, Mode::All | Mode::Data) {
        println!("  南向 HTTP  代理  : {}", cfg.server.http_listen);
        println!("  南向 SOCKS5 代理 : {}", cfg.server.socks5_listen);
    }
    if matches!(mode, Mode::All | Mode::Control) {
        println!("  管理 API / Web UI: http://{}", cfg.server.admin_listen);
    }
    println!(
        "  存储             : {}",
        if cfg.storage.database_url.trim().is_empty() {
            format!("sqlite {}/iprelay.db", cfg.storage.data_dir)
        } else {
            "外部数据库（见配置）".into()
        }
    );
    println!("  探测模式         : {:?}\n", cfg.probe.mode);
}

async fn shutdown_signal() {
    let ctrl_c = async {
        tokio::signal::ctrl_c().await.ok();
    };
    #[cfg(unix)]
    let term = async {
        use tokio::signal::unix::{signal, SignalKind};
        if let Ok(mut s) = signal(SignalKind::terminate()) {
            s.recv().await;
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {}
        _ = term => {}
    }
}

// ---------------------------------------------------------------------------
// check —— 验收标准第一条的命令行版
// ---------------------------------------------------------------------------

async fn check(cfg_path: Option<PathBuf>, args: CheckArgs) -> anyhow::Result<()> {
    let cfg = load_config(cfg_path).unwrap_or_default();

    let text = match (&args.file, &args.text) {
        (Some(f), _) => std::fs::read_to_string(f)?,
        (None, Some(t)) => t.replace("\\n", "\n"),
        (None, None) => {
            use std::io::Read;
            let mut s = String::new();
            std::io::stdin().read_to_string(&mut s)?;
            s
        }
    };

    let url = iprelay_api::normalize_url(&args.url)
        .ok_or_else(|| anyhow::anyhow!("测试网址不合法: {}", args.url))?;

    let (proxies, report) = parse::parse_batch(&text);
    if proxies.is_empty() {
        anyhow::bail!(
            "没有解析出任何代理（共 {} 行，失败 {}）",
            report.total_lines,
            report.failed
        );
    }
    let nodes: Vec<_> = proxies
        .into_iter()
        .map(|p| p.into_node(args.proto.into(), cfg.pool.default_ttl_secs))
        .collect();

    eprintln!(
        "解析 {} 行 → 有效 {} 条，开始访问 {} …",
        report.total_lines,
        nodes.len(),
        url
    );

    let prober = Prober::new(args.concurrency, args.timeout_ms);
    let started = std::time::Instant::now();
    let records = prober.probe_url_batch(&nodes, &url).await;

    let mut usable = 0usize;
    let mut rows = Vec::new();
    for (n, r) in nodes.iter().zip(records.iter()) {
        if r.outcome.ok {
            usable += 1;
        }
        rows.push(serde_json::json!({
            "endpoint": format!("{}:{}", n.host, n.port),
            "username": n.username,
            "proto": n.proto.to_string(),
            "ok": r.outcome.ok,
            "latency_ms": r.outcome.latency_ms,
            "http_status": r.outcome.http_status,
            "exit_ip": r.outcome.exit_ip,
            "error": r.outcome.error,
        }));
    }

    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "url": url,
                "total": nodes.len(),
                "usable": usable,
                "unusable": nodes.len() - usable,
                "elapsed_ms": started.elapsed().as_millis() as u64,
                "items": rows,
            }))?
        );
        return Ok(());
    }

    println!();
    println!(
        "{:<24} {:<14} {:<7} {:<6} {:<9} {:<16} {}",
        "代理", "用户", "协议", "可用", "延迟ms", "出口IP", "错误"
    );
    println!("{}", "-".repeat(110));
    for (n, r) in nodes.iter().zip(records.iter()) {
        println!(
            "{:<24} {:<14} {:<7} {:<6} {:<9} {:<16} {}",
            format!("{}:{}", n.host, n.port),
            n.username.as_deref().unwrap_or("-"),
            n.proto.to_string(),
            if r.outcome.ok { "可用" } else { "不可用" },
            r.outcome
                .latency_ms
                .map(|v| v.to_string())
                .unwrap_or_else(|| "-".into()),
            r.outcome.exit_ip.as_deref().unwrap_or("-"),
            r.outcome.error.as_deref().unwrap_or("")
        );
    }
    println!("{}", "-".repeat(110));
    println!(
        "合计 {} 条：可用 {}，不可用 {}，耗时 {:.1}s",
        nodes.len(),
        usable,
        nodes.len() - usable,
        started.elapsed().as_secs_f64()
    );
    if report.failed > 0 {
        println!("另有 {} 行无法解析：", report.failed);
        for l in report.results.iter().filter(|l| !l.ok).take(10) {
            println!("  第 {} 行: {} —— {}", l.line_no, l.raw, l.error.as_deref().unwrap_or(""));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// sync —— 机场订阅解析 + 导入（P0）
// ---------------------------------------------------------------------------

async fn sync(cfg_path: Option<PathBuf>, args: SyncArgs) -> anyhow::Result<()> {
    use iprelay_subscription::parse_any;

    // 获取订阅文本：--file 直接读；--url 仅在 dry-run 时预拉取（实际同步由 sync_subscription 拉取）
    let text = match (&args.file, &args.url) {
        (Some(f), _) => std::fs::read_to_string(f)?,
        (None, Some(u)) if args.dry_run => {
            let client = reqwest_client(args.timeout_ms, args.user_agent.as_deref());
            eprintln!("拉取订阅 {} …", u);
            client.get(u).send().await?.text().await?
        }
        (None, Some(_)) => String::new(), // 实际同步由 sync_subscription 负责拉取
        (None, None) => {
            anyhow::bail!("必须指定 --file 或 --url 之一");
        }
    };

    // dry-run：仅解析预览，不入任何库
    if args.dry_run {
        let parsed = parse_any(&text)?;
        if parsed.nodes.is_empty() {
            anyhow::bail!(
                "没有解析出任何节点（文本 {} 字符，跳过 {} 条）",
                text.len(),
                parsed.skipped.len()
            );
        }
        let mut direct = 0usize;
        let mut bridged = 0usize;
        let mut unsupported = 0usize;
        for n in &parsed.nodes {
            match n.placement() {
                iprelay_subscription::Placement::Direct => direct += 1,
                iprelay_subscription::Placement::Bridged => bridged += 1,
                iprelay_subscription::Placement::Unsupported => unsupported += 1,
            }
        }
        println!(
            "解析完成：共 {} 条节点 | 直连(可转发) {direct} | 需桥接(vless/trojan/hysteria2) {bridged} | 暂不支持 {unsupported}",
            parsed.nodes.len()
        );
        if !parsed.skipped.is_empty() {
            println!("跳过 {} 条无法识别的节点", parsed.skipped.len());
            for (raw, why) in parsed.skipped.iter().take(10) {
                println!("  · {why}: {raw}");
            }
        }
        println!("\n[dry-run] 预览前 8 个节点：");
        for n in parsed.nodes.iter().take(8) {
            println!(
                "  - {:<28} {}:{:<6} proto={:<7} tls={} country={}",
                n.name,
                n.host,
                n.port,
                format!("{:?}", n.kind),
                n.tls,
                n.country.as_deref().unwrap_or("-")
            );
        }
        println!("[dry-run] 未落库。");
        return Ok(());
    }

    let cfg = load_config(cfg_path)?;
    let store = Store::connect(
        &cfg.storage.database_url,
        &cfg.storage.data_dir,
        &cfg.security.master_key,
    )
    .await?;

    // 订阅元信息先落库（sync_subscription 会回写同步结果）
    let sub_id = args
        .sub_id
        .clone()
        .unwrap_or_else(|| format!("sub-{}", short_id(args.url.as_deref().unwrap_or(&text))));
    let now = chrono::Utc::now().timestamp();
    let sub = iprelay_core::types::Subscription {
        id: sub_id.clone(),
        name: args.name.clone(),
        url: args.url.clone().unwrap_or_else(|| {
            args.file
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default()
        }),
        format: iprelay_core::types::SubFormat::Auto,
        user_agent: args.user_agent.clone().unwrap_or_default(),
        interval_secs: 0,
        enabled: true,
        token_mask: args.url.as_ref().and_then(|u| extract_token_mask(u)),
        last_sync_at: None,
        last_status: "never".into(),
        last_error: None,
        node_count: 0,
        tags: vec![],
        created_at: now,
        updated_at: now,
    };
    store.upsert_subscription(&sub).await?;

    // 走统一的同步编排（拉取→解析→增量落库→清理下线节点→保留健康度）
    let report = match (&args.file, &args.url) {
        (Some(_), _) => {
            iprelay_subscription::sync_subscription_text(&store, &sub, &text, args.ttl).await
        }
        (None, Some(_)) => {
            iprelay_subscription::sync_subscription(&store, &sub, args.ttl, args.timeout_ms).await
        }
        (None, None) => unreachable!(),
    };

    println!(
        "\n同步完成：状态 {} | 新增 {} / 更新 {} / 移除 {} / 失败 {}",
        report.status, report.inserted, report.updated, report.removed, report.failed
    );
    if !report.skipped.is_empty() {
        println!("跳过 {} 条无法识别的节点：", report.skipped.len());
        for (raw, why) in report.skipped.iter().take(10) {
            println!("  · {why}: {raw}");
        }
    }
    if report.status == "error" {
        if let Some(e) = &report.error {
            println!("错误：{e}");
        }
    }
    Ok(())
}

/// 构造一个轻量 reqwest 客户端（仅 sync --url 时用）
fn reqwest_client(timeout_ms: u64, ua: Option<&str>) -> reqwest::Client {
    let mut b = reqwest::Client::builder()
        .timeout(std::time::Duration::from_millis(timeout_ms))
        .danger_accept_invalid_certs(true);
    if let Some(ua) = ua {
        b = b.user_agent(ua);
    }
    b.build().unwrap_or_else(|_| reqwest::Client::new())
}

/// 从订阅 URL 里抽取 token 查询参数做掩码（仅展示前 6 后 4）
fn extract_token_mask(url: &str) -> Option<String> {
    let q = url.split('?').nth(1)?;
    for kv in q.split('&') {
        let (k, v) = kv.split_once('=')?;
        if k.eq_ignore_ascii_case("token") && v.len() >= 10 {
            return Some(format!("{}…{}", &v[..6], &v[v.len() - 4..]));
        }
    }
    None
}

/// 取文本 sha256 前 12 字符作默认订阅 ID
fn short_id(text: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(text.as_bytes());
    hex::encode(&h.finalize()[..6])
}
