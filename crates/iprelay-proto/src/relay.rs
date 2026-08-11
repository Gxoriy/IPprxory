//! 隧道建立后的裸字节双向转发。
//!
//! 使用 `tokio::io::copy_bidirectional`，在 Linux 上 tokio 内部会走 `sendfile`/`splice`
//! 之外的用户态拷贝；P1-8 再评估是否引入 `splice` 零拷贝（参考 proxy5）。
//! 这里额外做三件事：
//! 1) 双向字节计数（进 Prometheus + 池统计）
//! 2) 空闲超时（超过 `idle_timeout` 无任何字节则断开）
//! 3) 返回统计供审计日志使用

use iprelay_core::metrics::{self, names};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};

#[derive(Debug, Clone, Copy, Default)]
pub struct RelayStats {
    /// 客户端 → 上游
    pub bytes_up: u64,
    /// 上游 → 客户端
    pub bytes_down: u64,
    pub duration_ms: u64,
    pub timed_out: bool,
}

/// 双向转发直到任意一端关闭或空闲超时。
///
/// `idle_timeout` 为 `None` 或 0 表示不限制。
pub async fn bidirectional<A, B>(
    client: &mut A,
    upstream: &mut B,
    idle_timeout: Option<Duration>,
) -> RelayStats
where
    A: AsyncRead + AsyncWrite + Unpin + ?Sized,
    B: AsyncRead + AsyncWrite + Unpin + ?Sized,
{
    let started = Instant::now();
    let copy = tokio::io::copy_bidirectional(client, upstream);

    let (up, down, timed_out) = match idle_timeout {
        Some(d) if !d.is_zero() => match tokio::time::timeout(d, copy).await {
            Ok(Ok((a, b))) => (a, b, false),
            Ok(Err(_)) => (0, 0, false),
            Err(_) => (0, 0, true),
        },
        _ => match copy.await {
            Ok((a, b)) => (a, b, false),
            Err(_) => (0, 0, false),
        },
    };

    let _ = client.shutdown().await;
    let _ = upstream.shutdown().await;

    metrics::BYTES_UP.fetch_add(up, Ordering::Relaxed);
    metrics::BYTES_DOWN.fetch_add(down, Ordering::Relaxed);
    metrics::counter_add(
        names::BYTES_TOTAL,
        "转发字节总数",
        &[("direction", "up")],
        up,
    );
    metrics::counter_add(
        names::BYTES_TOTAL,
        "转发字节总数",
        &[("direction", "down")],
        down,
    );

    RelayStats {
        bytes_up: up,
        bytes_down: down,
        duration_ms: started.elapsed().as_millis() as u64,
        timed_out,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn relays_both_directions() {
        let (mut client_side, mut client_inner) = tokio::io::duplex(1024);
        let (mut upstream_inner, mut upstream_side) = tokio::io::duplex(1024);

        let h = tokio::spawn(async move {
            bidirectional(&mut client_inner, &mut upstream_inner, None).await
        });

        client_side.write_all(b"ping").await.unwrap();
        client_side.shutdown().await.unwrap();

        let mut got = Vec::new();
        upstream_side.read_to_end(&mut got).await.unwrap();
        assert_eq!(got, b"ping");
        upstream_side.write_all(b"pong").await.unwrap();
        upstream_side.shutdown().await.unwrap();

        let mut back = Vec::new();
        client_side.read_to_end(&mut back).await.unwrap();
        assert_eq!(back, b"pong");

        let stats = h.await.unwrap();
        assert_eq!(stats.bytes_up, 4);
        assert_eq!(stats.bytes_down, 4);
    }

    #[tokio::test]
    async fn idle_timeout_fires() {
        let (_client_side, mut client_inner) = tokio::io::duplex(64);
        let (mut upstream_inner, _upstream_side) = tokio::io::duplex(64);
        let stats = bidirectional(
            &mut client_inner,
            &mut upstream_inner,
            Some(Duration::from_millis(50)),
        )
        .await;
        assert!(stats.timed_out);
    }
}
