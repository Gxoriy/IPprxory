//! iprelay-core —— 共享类型、配置、解析、加密、指标。
//!
//! 该 crate 不依赖 tokio，保持纯数据 + 纯函数，方便单元测试。

pub mod config;
pub mod crypto;
pub mod directive;
pub mod error;
pub mod logging;
pub mod metrics;
pub mod parse;
pub mod types;

pub use error::{Error, Result};
pub use types::*;

/// 当前 UTC 秒级时间戳。
pub fn now_ts() -> i64 {
    chrono::Utc::now().timestamp()
}

/// 当前 UTC 毫秒级时间戳。
pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}
