//! 独立测试进程从 SQLx 的 SSLRequest 走到 TLS ClientHello，无需宿主安装密码提供者。
#![cfg(feature = "postgres")]

use std::net::Ipv4Addr;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

#[tokio::test]
async fn postgres_verify_ca_negotiates_tls_in_a_fresh_process() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let url = format!("postgres://{}/test?sslmode=verify-ca", listener.local_addr().unwrap());
    let server = async {
        let (mut stream, _) = listener.accept().await.unwrap();
        assert_eq!(stream.read_u32().await.unwrap(), 8);
        assert_eq!(stream.read_u32().await.unwrap(), 80877103);
        stream.write_all(b"S").await.unwrap();
        assert_eq!(stream.read_u8().await.unwrap(), 22);
        stream.write_all(&[21, 3, 3, 0, 2, 2, 40]).await.unwrap();
    };
    let (connection, ()) = tokio::join!(memoswish_storage::postgres::PostgresRepository::open_runtime(&url, 1), server);
    assert!(connection.is_err());
}
