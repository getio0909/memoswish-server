//! 离线治理只打开已有本机安装；数据库地址不能把管理入口转到远端。
use crate::open_runtime;
use memoswish_core::{CoreResult, repo::Repository};
use std::sync::Arc;

#[cfg(feature = "postgres")]
use {
    memoswish_core::CoreError,
    sqlx::postgres::PgConnectOptions,
    std::net::{IpAddr, SocketAddr},
};

#[cfg(all(feature = "postgres", unix))]
mod relay;

pub struct LocalRepository {
    repo: Arc<dyn Repository>,
    #[cfg(all(feature = "postgres", unix))]
    _relay: Option<relay::LoopbackRelay>,
}

impl LocalRepository {
    pub fn repository(&self) -> &dyn Repository {
        self.repo.as_ref()
    }
}

pub async fn open_local(url: &str) -> CoreResult<LocalRepository> {
    #[cfg(feature = "postgres")]
    if crate::DatabaseKind::from_url(url)? == crate::DatabaseKind::Postgres {
        let options = postgres_options(url)?;
        let addresses = local_tcp_addresses(&options).await?;
        #[cfg(unix)]
        let (options, relay) = if let Some(addresses) = addresses {
            let relay = relay::LoopbackRelay::start(addresses, options.get_port())?;
            (options.socket(relay.directory()), Some(relay))
        } else {
            (options, None)
        };
        #[cfg(not(unix))]
        if addresses.is_some() {
            return Err(CoreError::Unsupported("moderation requires a numeric loopback host on this platform".into()));
        }
        let repo = crate::postgres::PostgresRepository::connect_mode(options, 1, false).await?;
        return Ok(LocalRepository {
            repo: Arc::new(repo),
            #[cfg(unix)]
            _relay: relay,
        });
    }
    Ok(LocalRepository {
        repo: open_runtime(url, 1).await?,
        #[cfg(all(feature = "postgres", unix))]
        _relay: None,
    })
}

#[cfg(feature = "postgres")]
fn postgres_options(url: &str) -> CoreResult<PgConnectOptions> {
    url.parse().map_err(|_| CoreError::invalid("invalid PostgreSQL URL"))
}

#[cfg(feature = "postgres")]
fn nonlocal() -> CoreError {
    CoreError::Forbidden("moderation requires a local PostgreSQL socket or loopback address".into())
}

#[cfg(feature = "postgres")]
fn require_loopback(addresses: &[SocketAddr]) -> CoreResult<()> {
    if addresses.is_empty() || addresses.iter().any(|address| !address.ip().is_loopback()) {
        return Err(nonlocal());
    }
    Ok(())
}

#[cfg(feature = "postgres")]
async fn local_tcp_addresses(options: &PgConnectOptions) -> CoreResult<Option<Vec<SocketAddr>>> {
    let host = options.get_host();
    // 套接字优先级、hostaddr 覆盖和 IPv6 括号处理与 SQLx 0.8 一致。
    if options.get_socket().is_some() || host.starts_with('/') {
        return Ok(None);
    }
    let host = host.trim_matches(['[', ']']);
    if let Ok(ip) = host.parse::<IpAddr>() {
        require_loopback(&[SocketAddr::new(ip, options.get_port())])?;
        return Ok(None);
    }
    let addresses: Vec<_> =
        tokio::net::lookup_host((host, options.get_port())).await.map_err(|_| nonlocal())?.collect();
    require_loopback(&addresses)?;
    Ok(Some(addresses))
}

#[cfg(all(test, feature = "postgres"))]
mod tests {
    use super::*;
    use sqlx::postgres::PgSslMode;
    use std::net::{Ipv4Addr, Ipv6Addr};

    #[tokio::test]
    async fn community_moderation_preserves_local_postgres_host_and_ssl_mode() {
        for (mode, expected) in [
            ("disable", PgSslMode::Disable),
            ("allow", PgSslMode::Allow),
            ("prefer", PgSslMode::Prefer),
            ("require", PgSslMode::Require),
            ("verify-ca", PgSslMode::VerifyCa),
            ("verify-full", PgSslMode::VerifyFull),
        ] {
            let options = postgres_options(&format!("postgres://localhost/db?sslmode={mode}")).unwrap();
            let addresses = local_tcp_addresses(&options).await.unwrap().unwrap();
            assert!(!addresses.is_empty());
            assert!(addresses.iter().all(|address| address.ip().is_loopback()));
            assert_eq!(options.get_host(), "localhost");
            assert_eq!(std::mem::discriminant(&options.get_ssl_mode()), std::mem::discriminant(&expected));
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn community_moderation_postgres_relays_localhost_to_ipv6_only() {
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::{TcpListener, UnixStream},
        };
        let listener = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let options = postgres_options(&format!("postgres://localhost:{port}/db?sslmode=verify-full")).unwrap();
        let addresses = local_tcp_addresses(&options).await.unwrap().unwrap();
        let relay = relay::LoopbackRelay::start(addresses, port).unwrap();
        let mut local = UnixStream::connect(relay.directory().join(format!(".s.PGSQL.{port}"))).await.unwrap();
        let (mut upstream, peer) = listener.accept().await.unwrap();
        assert_eq!(peer.ip(), IpAddr::V6(Ipv6Addr::LOCALHOST));
        local.write_all(b"client").await.unwrap();
        let mut received = [0; 6];
        upstream.read_exact(&mut received).await.unwrap();
        assert_eq!(&received, b"client");
        upstream.write_all(b"server").await.unwrap();
        local.read_exact(&mut received).await.unwrap();
        assert_eq!(&received, b"server");
    }

    #[tokio::test]
    async fn community_moderation_postgres_accepts_direct_ipv6_and_unix_sockets() {
        let ipv6 = Ipv6Addr::LOCALHOST;
        let options = postgres_options(&format!("postgres://[{ipv6}]/db")).unwrap();
        assert!(local_tcp_addresses(&options).await.unwrap().is_none());
        assert_eq!(options.get_host(), format!("[{ipv6}]"));
        let options = postgres_options("postgres://%2Fvar%2Frun%2Fpostgresql/db").unwrap();
        assert!(options.get_socket().is_some());
        assert!(local_tcp_addresses(&options).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn community_moderation_postgres_rejects_non_loopback_targets_and_mixed_results() {
        let remote = Ipv4Addr::UNSPECIFIED;
        for url in [
            format!("postgres://{remote}/db"),
            format!("postgres://localhost/db?host={remote}"),
            format!("postgres://localhost/db?hostaddr={remote}"),
        ] {
            let options = postgres_options(&url).unwrap();
            assert!(matches!(local_tcp_addresses(&options).await, Err(CoreError::Forbidden(_))));
        }
        let port = 5432;
        let local = SocketAddr::from((Ipv6Addr::LOCALHOST, port));
        assert!(require_loopback(&[local, SocketAddr::from((remote, port))]).is_err());
        assert!(require_loopback(&[]).is_err());
    }
}
