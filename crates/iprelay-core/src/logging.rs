//! tracing 初始化：控制台 + 按日轮转文件，可选 JSON 结构化。

use crate::config::LogCfg;
use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{fmt, EnvFilter};

/// 返回 guard，必须在 main 中持有到进程结束，否则日志会丢。
pub fn init(cfg: &LogCfg) -> Vec<WorkerGuard> {
    let mut guards = Vec::new();

    let filter = EnvFilter::try_from_env("IPRELAY_LOG")
        .or_else(|_| EnvFilter::try_new(&cfg.level))
        .unwrap_or_else(|_| EnvFilter::new("info"));

    let registry = tracing_subscriber::registry().with(filter);

    // 尝试创建文件 appender；失败时降级到 stdout-only（不 panic）
    let file_writer_opt = {
        let _ = std::fs::create_dir_all(&cfg.dir);
        let test_path = std::path::Path::new(&cfg.dir).join(".iprelay_write_test");
        match std::fs::write(&test_path, b"") {
            Ok(_) => {
                let _ = std::fs::remove_file(&test_path);
                let file_appender = tracing_appender::rolling::daily(&cfg.dir, "iprelay.log");
                let (w, g) = tracing_appender::non_blocking(file_appender);
                guards.push(g);
                Some(w)
            }
            Err(e) => {
                eprintln!("警告: 日志文件目录 {} 不可写({})，降级到 stdout-only", cfg.dir, e);
                None
            }
        }
    };

    if cfg.json {
        let file_layer = file_writer_opt.map(|w| {
            fmt::layer().json().with_current_span(true).with_writer(w)
        });
        if cfg.stdout {
            let stdout_layer = fmt::layer().with_target(true).with_writer(std::io::stdout);
            registry.with(file_layer).with(stdout_layer).init();
        } else {
            registry.with(file_layer).init();
        }
    } else {
        let file_layer = file_writer_opt.map(|w| {
            fmt::layer().with_ansi(false).with_writer(w)
        });
        if cfg.stdout {
            let stdout_layer = fmt::layer().with_target(false).with_writer(std::io::stdout);
            registry.with(file_layer).with(stdout_layer).init();
        } else {
            registry.with(file_layer).init();
        }
    }

    guards
}
