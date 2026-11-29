//! Own test binary: it sets process-wide proxy variables, which reqwest reads when a client is
//! first built, so no other test may share the process.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use logprox::config::{Config, ConfigHolder, DropConfig, LoggingConfig, ResponseLoggingConfig, ServerConfig};
use logprox::{router, AdminAuth};
use std::sync::Arc;
use tower::util::ServiceExt;

#[tokio::test]
async fn env_proxy_variables_do_not_bypass_the_resolver_check() {
    // A stand-in "egress proxy" that answers every request. If the proxy client handed the
    // request to it, the hostname would never be resolved and checked by the proxy itself.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = listener.local_addr().unwrap();
    let app = axum::Router::new().fallback(|| async { "via env proxy" });
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    for var in [
        "HTTP_PROXY",
        "http_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
    ] {
        std::env::set_var(var, format!("http://{proxy_addr}"));
    }
    std::env::remove_var("NO_PROXY");
    std::env::remove_var("no_proxy");

    let config = Arc::new(ConfigHolder::new(Config {
        server: ServerConfig {
            port: 3000,
            ..Default::default()
        },
        logging: LoggingConfig {
            default: false,
            rules: vec![],
        },
        drop: DropConfig {
            default: false,
            rules: vec![],
        },
        response_logging: ResponseLoggingConfig {
            default: false,
            rules: vec![],
        },
        upstream: Default::default(),
    }));
    let req = Request::builder()
        .uri("/http://localhost:9/secret")
        .body(Body::empty())
        .unwrap();
    let resp = router(config, AdminAuth::default()).oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}
