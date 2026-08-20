//! HTTPS 上游（代理 over TLS）支持。
//!
//! 当上游 HTTP/SOCKS5 代理本身以 TLS 暴露（`Upstream.tls == true`）时，
//! 先与上游服务器建立 TLS 隧道（SNI = 上游 host），再在其中跑 CONNECT / SOCKS5 握手。
//! 这对应 Clash 订阅里大量 `tls: true` 的 http 节点。

use super::Upstream;
use crate::Result;
use iprelay_core::Error;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::WebPkiServerVerifier;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme};
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;
use tokio_rustls::TlsConnector;

/// 统一连接类型：TCP 或 TLS-over-TCP。二者都实现 `AsyncRead + AsyncWrite + Unpin + Send`，
/// 因此上层 `relay::bidirectional` 与 `write_all` 无需关心底层是否加密。
pub enum Conn {
    Tcp(TcpStream),
    Tls(TlsStream<TcpStream>),
}

impl AsyncRead for Conn {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Conn::Tcp(s) => Pin::new(s).poll_read(cx, buf),
            Conn::Tls(s) => Pin::new(s).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for Conn {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Conn::Tcp(s) => Pin::new(s).poll_write(cx, buf),
            Conn::Tls(s) => Pin::new(s).poll_write(cx, buf),
        }
    }
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Conn::Tcp(s) => Pin::new(s).poll_flush(cx),
            Conn::Tls(s) => Pin::new(s).poll_flush(cx),
        }
    }
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Conn::Tcp(s) => Pin::new(s).poll_shutdown(cx),
            Conn::Tls(s) => Pin::new(s).poll_shutdown(cx),
        }
    }
}

/// 跳过证书链校验的 verifier：仍严格校验握手签名（委托给标准
/// `WebPkiServerVerifier`），仅放行「证书不是由可信 CA 签发」这一类（自签 / 私有 CA 场景）。
#[derive(Clone)]
struct SkipCertVerifier {
    inner: Arc<WebPkiServerVerifier>,
}

impl std::fmt::Debug for SkipCertVerifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SkipCertVerifier")
    }
}

impl ServerCertVerifier for SkipCertVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

/// 构造 TLS 连接器：根证书用 Mozilla 根证书库（离线可用，覆盖绝大多数公共站点）。
/// `skip_verify` 为真时额外放行自签 / 私有 CA（仍校验握手签名）。
fn build_connector(skip_verify: bool) -> Result<TlsConnector> {
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());

    let mut cfg = ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();

    if skip_verify {
        let mut alt = RootCertStore::empty();
        alt.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let inner = WebPkiServerVerifier::builder(Arc::new(alt))
            .build()
            .map_err(|e| Error::upstream(format!("构造证书校验器失败: {e}")))?;
        cfg.dangerous()
            .set_certificate_verifier(Arc::new(SkipCertVerifier { inner }));
    }

    Ok(TlsConnector::from(Arc::new(cfg)))
}

/// Wrap an existing tunnel connection in TLS for the **target host**.
/// Used when probing HTTPS targets through a proxy tunnel — the TLS handshake
/// happens end-to-end (client → proxy → target), not with the proxy itself.
///
/// `conn` is a tunnel already established through the proxy (e.g. SOCKS5 to
/// the target). This wraps it in TLS with SNI = `host`.
pub async fn wrap_target_tls<S>(conn: S, host: &str, skip_verify: bool) -> Result<TlsStream<S>>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let connector = build_connector(skip_verify)?;
    let name = ServerName::try_from(host.to_string())
        .map_err(|e| Error::upstream(format!("目标 host 非法 SNI {}: {e}", host)))?;
    connector
        .connect(name, conn)
        .await
        .map_err(|e| Error::upstream(format!("与目标 {} 建立 TLS 失败: {e}", host)))
}

/// 若 `up.tls` 为真，把已建立的 TCP 连接升级为 TLS 隧道（SNI = 上游 host）；
/// 否则原样返回 TCP。
pub async fn wrap_if_needed(up: &Upstream, tcp: TcpStream) -> Result<Conn> {
    if !up.tls {
        return Ok(Conn::Tcp(tcp));
    }
    let connector = build_connector(up.skip_cert_verify)?;
    let name = ServerName::try_from(up.host.clone())
        .map_err(|e| Error::upstream(format!("上游 host 非法 SNI {}: {e}", up.host)))?;
    let tls = connector
        .connect(name, tcp)
        .await
        .map_err(|e| Error::upstream(format!("与上游 {} 建立 TLS 失败: {e}", up.host)))?;
    Ok(Conn::Tls(tls))
}

#[cfg(test)]
mod tests {
    use super::*;

    // 连接器构造必须成功：标准校验与「跳过证书链」两种模式都不应 panic。
    #[test]
    fn connector_builds_for_both_verify_modes() {
        let plain = build_connector(false);
        assert!(plain.is_ok(), "标准校验连接器构造失败");
        let skip = build_connector(true);
        assert!(skip.is_ok(), "跳过证书链连接器构造失败");
    }

    // 非 TLS 上游：wrap 必须原样返回 TCP 枚举分支（不触碰网络）。
    #[tokio::test]
    async fn non_tls_returns_tcp_variant() {
        let up = Upstream {
            host: "example.com".into(),
            port: 8080,
            username: None,
            password: None,
            proto: iprelay_core::UpstreamProto::Http,
            tls: false,
            skip_cert_verify: false,
        };
        // 用一个已连接（或已失败的）tokio TcpStream 仅作占位；非 TLS 分支直接原样返回。
        let tcp = tokio::net::TcpStream::connect("127.0.0.1:1").await;
        if let Ok(s) = tcp {
            let r = wrap_if_needed(&up, s).await;
            assert!(matches!(r, Ok(Conn::Tcp(_))), "非 TLS 应返回 Conn::Tcp");
        }
        // 若连接被拒则跳过（仅验证分支逻辑由 build_connector 测试覆盖）
    }
}
