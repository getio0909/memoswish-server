use super::*;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// 读取一个带 Content-Length 的完整响应。
async fn response(stream: &mut tokio::net::TcpStream) -> String {
    let mut received = String::new();
    loop {
        let mut chunk = [0; 4096];
        let read = tokio::time::timeout(Duration::from_secs(10), stream.read(&mut chunk)).await.unwrap().unwrap();
        assert_ne!(read, 0, "connection closed after {received:?}");
        received.push_str(std::str::from_utf8(&chunk[..read]).unwrap());
        if let Some((head, body)) = received.split_once("\r\n\r\n") {
            let length = head.lines().find_map(|line| line.strip_prefix("content-length: ")).unwrap();
            if body.len() >= length.parse::<usize>().unwrap() {
                return received;
            }
        }
    }
}

/// 请求体晚于请求头到达时，未登录的请求仍收到 401，连接可继续使用。
#[tokio::test]
async fn rejected_posts_receive_their_response_on_a_reusable_connection() {
    let (app, _state, dir) = app(DeploymentMode::MultiTenant).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
    let body = r#"{"title":"Example"}"#;
    for _ in 0..2 {
        let head = format!(
            "POST /v1/decks HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            body.len()
        );
        stream.write_all(head.as_bytes()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        stream.write_all(body.as_bytes()).await.unwrap();
        assert!(response(&mut stream).await.starts_with("HTTP/1.1 401"));
    }
    server.abort();
    let _ = std::fs::remove_dir_all(dir);
}
