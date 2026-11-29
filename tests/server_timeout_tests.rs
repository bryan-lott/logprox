//! Slow-client protection: the listener's header read timeout and the handler's body read timeout.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use logprox::config::{Config, ConfigHolder};
use logprox::{router, AdminAuth};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tower::util::ServiceExt;

fn config(server_yaml: &str) -> Config {
    let temp_dir = tempfile::tempdir().unwrap();
    let path = temp_dir.path().join("config.yaml");
    let yaml = format!(
        "server:\n{server_yaml}logging:\n  default: false\n  rules: []\ndrop:\n  default: false\n  rules: []\nupstream:\n  allow_private_networks: true\n"
    );
    std::fs::write(&path, yaml).unwrap();
    Config::from_file(path.to_str().unwrap()).unwrap()
}

/// Serves the full app on a local port with `logprox::serve`; returns its address.
async fn start(config: Config) -> std::net::SocketAddr {
    let header_timeout = config.server.parse_header_read_timeout().unwrap();
    let app = router(Arc::new(ConfigHolder::new(config)), AdminAuth::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(logprox::serve(listener, app, header_timeout));
    addr
}

/// Writes `bytes`, then reads until the server closes the connection (or 5s pass).
async fn exchange(addr: std::net::SocketAddr, bytes: &[u8]) -> (String, Duration) {
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    stream.write_all(bytes).await.unwrap();
    let start = Instant::now();
    let mut response = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut response)).await;
    (String::from_utf8_lossy(&response).into_owned(), start.elapsed())
}

#[tokio::test]
async fn stalled_request_headers_are_cut_off() {
    let addr = start(config("  header_read_timeout: 300ms\n")).await;
    let (_, elapsed) = exchange(addr, b"GET /health HTTP/1.1\r\nhost: x\r\nx-slow: ").await;
    assert!(elapsed < Duration::from_secs(3), "connection held for {elapsed:?}");
}

#[tokio::test]
async fn connection_that_sends_nothing_is_cut_off() {
    let addr = start(config("  header_read_timeout: 300ms\n")).await;
    let (_, elapsed) = exchange(addr, b"").await;
    assert!(elapsed < Duration::from_secs(3), "connection held for {elapsed:?}");
}

#[tokio::test]
async fn prompt_requests_are_served() {
    let addr = start(config("  header_read_timeout: 300ms\n")).await;
    let (response, _) = exchange(addr, b"GET /health HTTP/1.1\r\nhost: x\r\nconnection: close\r\n\r\n").await;
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
}

#[tokio::test]
async fn stalled_request_body_gets_408_over_tcp() {
    let addr = start(config("  body_read_timeout: 300ms\n")).await;
    let (response, elapsed) = exchange(
        addr,
        b"POST /http://127.0.0.1:9/x HTTP/1.1\r\nhost: x\r\ncontent-length: 100\r\n\r\nonly-some",
    )
    .await;
    assert!(response.starts_with("HTTP/1.1 408"), "{response}");
    assert!(elapsed < Duration::from_secs(3), "took {elapsed:?}");
}

#[tokio::test]
async fn stalled_request_body_gets_408() {
    let app = router(
        Arc::new(ConfigHolder::new(config("  body_read_timeout: 200ms\n"))),
        AdminAuth::default(),
    );
    let stalls = futures_util::stream::unfold(0, |n| async move {
        if n > 0 {
            std::future::pending::<()>().await;
        }
        Some((Ok::<_, std::io::Error>(axum::body::Bytes::from("x")), n + 1))
    });
    let req = Request::builder()
        .method("POST")
        .uri("/http://127.0.0.1:9/x")
        .body(Body::from_stream(stalls))
        .unwrap();
    let resp = tokio::time::timeout(Duration::from_secs(3), app.oneshot(req))
        .await
        .expect("handler should give up on the body")
        .unwrap();
    assert_eq!(resp.status(), StatusCode::REQUEST_TIMEOUT);
}

#[tokio::test]
async fn slow_but_steady_body_within_the_timeout_is_accepted() {
    // Upstream that echoes the request body.
    let upstream = axum::Router::new().fallback(|body: String| async move { body });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });

    let app = router(
        Arc::new(ConfigHolder::new(config("  body_read_timeout: 2s\n"))),
        AdminAuth::default(),
    );
    let chunks = futures_util::stream::unfold(0, |n| async move {
        if n == 3 {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        Some((Ok::<_, std::io::Error>(axum::body::Bytes::from("ab")), n + 1))
    });
    let req = Request::builder()
        .method("POST")
        .uri(format!("/http://{upstream_addr}/echo"))
        .body(Body::from_stream(chunks))
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    assert_eq!(&body[..], b"ababab");
}

#[tokio::test]
async fn oversized_body_is_still_413_not_408() {
    let app = router(Arc::new(ConfigHolder::new(config(""))), AdminAuth::default());
    let req = Request::builder()
        .method("POST")
        .uri("/http://127.0.0.1:9/x")
        .body(Body::from(vec![b'x'; 10 * 1024 * 1024 + 1]))
        .unwrap();
    assert_eq!(app.oneshot(req).await.unwrap().status(), StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn idle_keep_alive_connection_is_cut_off_after_a_request() {
    let addr = start(config("  header_read_timeout: 300ms\n")).await;
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(b"GET /health HTTP/1.1\r\nhost: x\r\n\r\n")
        .await
        .unwrap();
    let mut first = [0u8; 12];
    stream.read_exact(&mut first).await.unwrap();
    assert_eq!(&first, b"HTTP/1.1 200");

    let start = Instant::now();
    let mut rest = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut rest)).await;
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "idle connection held for {:?}",
        start.elapsed()
    );
}
