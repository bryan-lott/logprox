use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use logprox::config::{
    BodyMatch, CaptureConfig, Config, ConfigHolder, DropConfig, DropResponse, DropRule, LoggingConfig, LoggingRule,
    MatchConditions, PathMatch, QueryMatch, ResponseLoggingConfig, ServerConfig,
};
use logprox::{get_config, get_config_docs, get_health_check, proxy_handler, reload_config};
use std::collections::HashMap;
use std::sync::Arc;
use tower::util::ServiceExt;

fn load_test_config() -> Config {
    Config::from_file("tests/test_config.yaml").unwrap()
}

fn create_test_app(config: Config) -> Router {
    let config = Arc::new(ConfigHolder::new(config));
    Router::new()
        .route("/health", axum::routing::get(get_health_check))
        .route("/config", axum::routing::get(get_config))
        .route("/config/docs", axum::routing::get(get_config_docs))
        .route("/config/reload", axum::routing::post(reload_config))
        .fallback(proxy_handler)
        .with_state(config)
}

/// A local stand-in for httpbin.org: the forwarding tests stay hermetic (no network, no flakes).
/// Endpoints mirror the httpbin ones the tests used. Returns the base URL, e.g. `http://127.0.0.1:41234`.
async fn spawn_upstream() -> String {
    use axum::extract::{Path, Request as UpReq};
    use axum::response::IntoResponse;
    use axum::routing::{any, get, post};
    use axum::Json;

    async fn echo(req: UpReq) -> Json<serde_json::Value> {
        let headers: serde_json::Map<String, serde_json::Value> = req
            .headers()
            .iter()
            .map(|(k, v)| (k.as_str().to_string(), v.to_str().unwrap_or_default().into()))
            .collect();
        let method = req.method().to_string();
        let path = req.uri().path().to_string();
        let query = req.uri().query().map(str::to_string);
        let body = axum::body::to_bytes(req.into_body(), usize::MAX).await.unwrap();
        let json = serde_json::from_slice::<serde_json::Value>(&body).unwrap_or(serde_json::Value::Null);
        Json(serde_json::json!({ "method": method, "path": path, "query": query, "headers": headers, "json": json }))
    }
    async fn status(Path(code): Path<u16>) -> impl IntoResponse {
        StatusCode::from_u16(code).unwrap()
    }
    async fn delay(Path(secs): Path<u64>) -> &'static str {
        tokio::time::sleep(std::time::Duration::from_secs(secs)).await;
        "done"
    }

    let app = Router::new()
        .route("/get", get(echo))
        .route("/post", post(echo))
        .route("/put", axum::routing::put(echo))
        .route("/delete", axum::routing::delete(echo))
        .route("/headers", any(echo))
        .route("/status/:code", any(status))
        .route("/delay/:secs", any(delay))
        .route("/bytes/:n", get(|Path(n): Path<usize>| async move { vec![b'x'; n] }))
        // Same bytes in 256-byte chunks, with no Content-Length header.
        .route(
            "/stream/:n",
            get(|Path(n): Path<usize>| async move {
                let chunks = (0..n)
                    .step_by(256)
                    .map(move |i| Ok::<_, std::io::Error>(axum::body::Bytes::from(vec![b'x'; (n - i).min(256)])));
                Body::from_stream(futures_util::stream::iter(chunks))
            }),
        )
        // Sends the headers and one chunk, then stalls before the rest of the body.
        .route(
            "/stall-body",
            get(|| async {
                let chunks = futures_util::stream::unfold(0, |n| async move {
                    if n > 0 {
                        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                    }
                    (n < 2).then(|| (Ok::<_, std::io::Error>(axum::body::Bytes::from("x")), n + 1))
                });
                Body::from_stream(chunks)
            }),
        )
        // Sends one chunk, then fails the body, which drops the connection mid-response.
        .route(
            "/broken-body",
            get(|| async {
                let chunks = futures_util::stream::unfold(0, |n| async move {
                    match n {
                        0 => Some((Ok(axum::body::Bytes::from("x")), 1)),
                        1 => {
                            // Let the headers and first chunk reach the proxy first.
                            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                            Some((Err(std::io::Error::other("upstream died")), 2))
                        }
                        _ => None,
                    }
                });
                Body::from_stream(chunks)
            }),
        )
        .route(
            "/redirect",
            get(|| async { (StatusCode::FOUND, [("location", "/get")], "moved") }),
        )
        .route(
            "/created",
            axum::routing::post(|| async { (StatusCode::CREATED, [("location", "/items/5")], "") }),
        )
        .route(
            "/redirect-absolute",
            get(|| async {
                (
                    StatusCode::MOVED_PERMANENTLY,
                    [("location", "https://example.com/new?a=1")],
                    "",
                )
            }),
        )
        // A normal header plus a hop-by-hop one, which the proxy must not pass back.
        .route(
            "/response-headers",
            get(|| async { ([("x-upstream", "kept"), ("proxy-authenticate", "Basic")], "ok") }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

/// The proxy blocks loopback upstreams by default (SSRF guard); the local upstream needs it allowed.
fn allow_loopback(mut config: Config) -> Config {
    config.upstream.allow_private_networks = true;
    config
}

#[tokio::test]
async fn test_health_check() {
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
    let app = Router::new()
        .route("/health", axum::routing::get(get_health_check))
        .with_state(config);

    let req = Request::builder()
        .method("GET")
        .uri("/health")
        .body(Body::empty())
        .unwrap();

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    assert_eq!(&body[..], b"OK");
}

#[tokio::test]
async fn test_get_config() {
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
    let app = Router::new()
        .route("/config", axum::routing::get(get_config))
        .with_state(config.clone());

    let req = Request::builder()
        .method("GET")
        .uri("/config")
        .body(Body::empty())
        .unwrap();

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers().get("content-type").unwrap(), "application/json");

    let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let config_json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(config_json["logging"]["default"], false);
    assert_eq!(config_json["drop"]["default"], false);
}

#[tokio::test]
async fn test_get_config_docs() {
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

    let app = Router::new()
        .route("/config/docs", axum::routing::get(get_config_docs))
        .with_state(config);

    let req = Request::builder()
        .method("GET")
        .uri("/config/docs")
        .body(Body::empty())
        .unwrap();

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers().get("content-type").unwrap(), "text/plain; charset=utf-8");

    let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let body_str = String::from_utf8(body.to_vec()).unwrap();

    assert!(body_str.contains("# LogProx Configuration Documentation"));
    assert!(body_str.contains("## Configuration Structure"));
    assert!(body_str.contains("## API Endpoints"));
    assert!(body_str.contains("GET /config/docs"));
}

#[tokio::test]
async fn test_proxy_handler_drop_request() {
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
            rules: vec![DropRule {
                name: "Test drop".to_string(),
                match_conditions: MatchConditions {
                    path: PathMatch {
                        patterns: vec!["/drop.*".to_string()],
                    },
                    methods: vec![],
                    query: QueryMatch::default(),
                    headers: HashMap::new(),
                    body: BodyMatch { patterns: vec![] },
                },
                response: DropResponse {
                    status_code: 403,
                    body: Some("Dropped".to_string()),
                },
            }],
        },
        response_logging: ResponseLoggingConfig {
            default: false,
            rules: vec![],
        },
        upstream: Default::default(),
    }));

    let app = Router::new().fallback(proxy_handler).with_state(config);

    let req = Request::builder()
        .method("GET")
        .uri("/drop/test")
        .body(Body::empty())
        .unwrap();

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    assert_eq!(&body[..], b"Dropped");
}

#[tokio::test]
async fn test_forward_get_request() {
    let upstream = spawn_upstream().await;
    let app = create_test_app(allow_loopback(load_test_config()));

    let req = Request::builder()
        .method("GET")
        .uri(format!("/{upstream}/get"))
        .body(Body::empty())
        .unwrap();

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["method"], "GET");
    assert_eq!(json["path"], "/get");
}

#[tokio::test]
async fn test_forward_post_request() {
    let upstream = spawn_upstream().await;
    let app = create_test_app(allow_loopback(load_test_config()));

    let test_body = r#"{"test": "data"}"#;
    let req = Request::builder()
        .method("POST")
        .uri(format!("/{upstream}/post"))
        .header("content-type", "application/json")
        .body(Body::from(test_body))
        .unwrap();

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["json"]["test"], "data");
}

#[tokio::test]
async fn test_forward_various_methods() {
    let upstream = spawn_upstream().await;
    let app = create_test_app(allow_loopback(load_test_config()));

    let methods = [("GET", "get"), ("PUT", "put"), ("DELETE", "delete")];
    for (method, path) in methods {
        let req = Request::builder()
            .method(method)
            .uri(format!("/{upstream}/{path}"))
            .body(Body::empty())
            .unwrap();

        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["method"], method);
    }
}

#[tokio::test]
async fn test_header_forwarding() {
    let upstream = spawn_upstream().await;
    let app = create_test_app(allow_loopback(load_test_config()));

    let req = Request::builder()
        .method("GET")
        .uri(format!("/{upstream}/headers"))
        .header("x-custom-header", "test-value")
        .body(Body::empty())
        .unwrap();

    let resp = app.oneshot(req).await.unwrap();
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["headers"]["x-custom-header"], "test-value");
}

#[tokio::test]
async fn test_forward_various_status_codes() {
    let upstream = spawn_upstream().await;
    let app = create_test_app(allow_loopback(load_test_config()));

    let status_tests = [200, 404, 500, 503];
    for status in status_tests {
        let req = Request::builder()
            .method("GET")
            .uri(format!("/{upstream}/status/{status}"))
            .body(Body::empty())
            .unwrap();

        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status().as_u16(), status);
    }
}

#[tokio::test]
async fn test_timeout_with_short_timeout() {
    let config = Config {
        server: ServerConfig {
            port: 3000,
            ..Default::default()
        },
        logging: LoggingConfig {
            default: false,
            rules: vec![LoggingRule {
                name: "Short timeout".into(),
                match_conditions: MatchConditions {
                    path: PathMatch {
                        patterns: vec!["/delay/.*".to_string()],
                    },
                    methods: vec![],
                    query: QueryMatch::default(),
                    headers: HashMap::new(),
                    body: BodyMatch { patterns: vec![] },
                },
                capture: CaptureConfig {
                    headers: vec![],
                    body: false,
                    method: true,
                    path: true,
                    query: false,
                    timing: true,
                },
                timeout: Some("1s".to_string()),
            }],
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
    };

    let upstream = spawn_upstream().await;
    let app = create_test_app(allow_loopback(config));

    let req = Request::builder()
        .method("GET")
        .uri(format!("/{upstream}/delay/5"))
        .body(Body::empty())
        .unwrap();

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::GATEWAY_TIMEOUT);

    let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["error"], "Upstream timeout");
}

#[tokio::test]
async fn test_timeout_with_no_timeout_rule() {
    let config = Config {
        server: ServerConfig {
            port: 3000,
            ..Default::default()
        },
        logging: LoggingConfig {
            default: false,
            rules: vec![LoggingRule {
                name: "No timeout".into(),
                match_conditions: MatchConditions {
                    path: PathMatch {
                        patterns: vec!["/delay/.*".to_string()],
                    },
                    methods: vec![],
                    query: QueryMatch::default(),
                    headers: HashMap::new(),
                    body: BodyMatch { patterns: vec![] },
                },
                capture: CaptureConfig {
                    headers: vec![],
                    body: false,
                    method: true,
                    path: true,
                    query: false,
                    timing: true,
                },
                timeout: None,
            }],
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
    };

    let upstream = spawn_upstream().await;
    let app = create_test_app(allow_loopback(config));

    let req = Request::builder()
        .method("GET")
        .uri(format!("/{upstream}/delay/1"))
        .body(Body::empty())
        .unwrap();

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn test_upstream_error_handling() {
    let config = Config {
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
    };

    let app = create_test_app(config);

    let req = Request::builder()
        .method("GET")
        .uri("/https://this-domain-does-not-exist-12345.com/")
        .body(Body::empty())
        .unwrap();

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
}

#[tokio::test]
async fn test_malformed_upstream_url() {
    let config = Config {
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
    };

    let app = create_test_app(config);

    let req = Request::builder()
        .method("GET")
        .uri("/not-a-valid-url")
        .body(Body::empty())
        .unwrap();

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn test_empty_upstream_url() {
    let config = Config {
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
    };

    let app = create_test_app(config);

    let req = Request::builder().method("GET").uri("/").body(Body::empty()).unwrap();

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

/// Status the proxy returns for `uri` under `config` (no body needed).
async fn proxied_status(config: Config, method: &str, uri: &str, body: Vec<u8>) -> StatusCode {
    let app = create_test_app(config);
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .body(Body::from(body))
        .unwrap();
    app.oneshot(req).await.unwrap().status()
}

fn base_config() -> Config {
    Config {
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
    }
}

#[tokio::test]
async fn test_response_headers_forwarded_but_hop_by_hop_stripped() {
    let upstream = spawn_upstream().await;
    let app = create_test_app(allow_loopback(base_config()));
    let req = Request::builder()
        .uri(format!("/{upstream}/response-headers"))
        .body(Body::empty())
        .unwrap();

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers().get("x-upstream").unwrap(), "kept");
    assert!(resp.headers().get("proxy-authenticate").is_none());
}

#[tokio::test]
async fn test_body_size_limit_is_10_mib() {
    let upstream = spawn_upstream().await;
    let uri = format!("/{upstream}/post");
    let limit = 10 * 1024 * 1024;
    // Well over any mis-computed smaller limit, still under 10 MiB: forwarded.
    assert_eq!(
        proxied_status(allow_loopback(base_config()), "POST", &uri, vec![b'x'; 2 * 1024 * 1024]).await,
        StatusCode::OK
    );
    assert_eq!(
        proxied_status(allow_loopback(base_config()), "POST", &uri, vec![b'x'; limit]).await,
        StatusCode::OK
    );
    assert_eq!(
        proxied_status(allow_loopback(base_config()), "POST", &uri, vec![b'x'; limit + 1]).await,
        StatusCode::PAYLOAD_TOO_LARGE
    );
}

#[tokio::test]
async fn test_ssrf_blocks_private_ipv4_literals_by_default() {
    // Default UpstreamConfig: private networks blocked. Nothing is listening on these; the
    // proxy must refuse before connecting.
    for host in [
        "127.0.0.1",
        "10.0.0.1",
        "192.168.1.1",
        "172.16.0.1",
        "169.254.169.254",
        "0.0.0.0",
    ] {
        let status = proxied_status(base_config(), "GET", &format!("/http://{host}:9/x"), vec![]).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{host} should be blocked");
    }
}

#[tokio::test]
async fn test_ssrf_blocks_private_ipv6_literals_by_default() {
    // `Url::host_str` keeps IPv6 brackets, so these must be checked as IPv6 addresses.
    for host in [
        "[::1]",
        "[::]",
        "[fc00::1]",
        "[fd12:3456::1]",
        "[fe80::1]",
        // IPv4-mapped and NAT64 forms of private IPv4 addresses.
        "[::ffff:127.0.0.1]",
        "[::ffff:169.254.169.254]",
        "[64:ff9b::a00:1]",
    ] {
        let status = proxied_status(base_config(), "GET", &format!("/http://{host}:9/x"), vec![]).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{host} should be blocked");
    }
}

#[tokio::test]
async fn test_ssrf_blocks_other_non_public_ipv4_literals_by_default() {
    for host in [
        "100.64.0.1",      // carrier-grade NAT
        "0.1.2.3",         // "this network"
        "192.0.0.8",       // IETF protocol assignments
        "198.18.0.1",      // benchmarking
        "224.0.0.1",       // multicast
        "240.0.0.1",       // reserved
        "255.255.255.255", // broadcast
    ] {
        let status = proxied_status(base_config(), "GET", &format!("/http://{host}:9/x"), vec![]).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{host} should be blocked");
    }
}

#[tokio::test]
async fn test_ssrf_blocks_hostnames_resolving_to_private_addresses() {
    // The upstream listens on 127.0.0.1; reaching it through a name must still be blocked.
    let upstream = spawn_upstream().await;
    let via_name = upstream.replace("127.0.0.1", "localhost");
    let status = proxied_status(base_config(), "GET", &format!("/{via_name}/get"), vec![]).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn test_ssrf_allows_private_hostnames_when_private_networks_allowed() {
    let upstream = spawn_upstream().await;
    let via_name = upstream.replace("127.0.0.1", "localhost");
    let status = proxied_status(
        allow_loopback(base_config()),
        "GET",
        &format!("/{via_name}/get"),
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn test_ssrf_allowlisted_hostname_may_resolve_to_private_address() {
    let upstream = spawn_upstream().await;
    let via_name = upstream.replace("127.0.0.1", "localhost");
    let mut config = base_config();
    config.upstream.allowed_hosts = vec!["localhost".to_string()];
    let status = proxied_status(config, "GET", &format!("/{via_name}/get"), vec![]).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn test_ssrf_allows_loopback_when_private_networks_allowed() {
    let upstream = spawn_upstream().await;
    let status = proxied_status(
        allow_loopback(base_config()),
        "GET",
        &format!("/{upstream}/get"),
        vec![],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn test_ssrf_rejects_disallowed_scheme() {
    let status = proxied_status(base_config(), "GET", "/ftp://example.com/file", vec![]).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn test_ssrf_allowlist_admits_only_listed_hosts() {
    let upstream = spawn_upstream().await;
    // The allowlist takes priority over the private-network block.
    let allowlisted = || {
        let mut config = base_config();
        config.upstream.allowed_hosts = vec!["127.0.0.1".to_string()];
        config
    };
    assert_eq!(
        proxied_status(allowlisted(), "GET", &format!("/{upstream}/get"), vec![]).await,
        StatusCode::OK
    );
    assert_eq!(
        proxied_status(allowlisted(), "GET", "/http://example.com/", vec![]).await,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn test_ssrf_denylist_blocks_listed_host() {
    let upstream = spawn_upstream().await;
    let denying = |host: &str| {
        let mut config = allow_loopback(base_config());
        config.upstream.denied_hosts = vec![host.to_string()];
        config
    };
    assert_eq!(
        proxied_status(denying("127.0.0.1"), "GET", &format!("/{upstream}/get"), vec![]).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        proxied_status(denying("10.9.9.9"), "GET", &format!("/{upstream}/get"), vec![]).await,
        StatusCode::OK
    );
}

#[tokio::test]
async fn test_redirects_are_returned_to_the_client_not_followed() {
    // Following redirects would skip the SSRF checks for the redirect target.
    let upstream = spawn_upstream().await;
    let app = create_test_app(allow_loopback(base_config()));
    let req = Request::builder()
        .uri(format!("/{upstream}/redirect"))
        .body(Body::empty())
        .unwrap();

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::FOUND);
    // Rewritten to proxy form, resolved against the upstream URL, so following it goes back
    // through the proxy (and its SSRF checks) rather than to the proxy's own root.
    assert_eq!(resp.headers().get("location").unwrap(), &format!("/{upstream}/get"));
}

#[tokio::test]
async fn test_absolute_redirect_location_is_rewritten_to_proxy_form() {
    let upstream = spawn_upstream().await;
    let app = create_test_app(allow_loopback(base_config()));
    let req = Request::builder()
        .uri(format!("/{upstream}/redirect-absolute"))
        .body(Body::empty())
        .unwrap();

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::MOVED_PERMANENTLY);
    assert_eq!(resp.headers().get("location").unwrap(), "/https://example.com/new?a=1");
}

#[tokio::test]
async fn test_client_host_header_is_replaced_by_upstream_host() {
    let upstream = spawn_upstream().await;
    let app = create_test_app(allow_loopback(base_config()));
    let req = Request::builder()
        .uri(format!("/{upstream}/headers"))
        .header("host", "internal.example")
        .body(Body::empty())
        .unwrap();

    let resp = app.oneshot(req).await.unwrap();
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["headers"]["host"], upstream.trim_start_matches("http://"));
}

#[tokio::test]
async fn test_upstream_response_larger_than_limit_is_rejected() {
    let upstream = spawn_upstream().await;
    let limited = || {
        let mut config = allow_loopback(base_config());
        config.upstream.max_response_bytes = 1024;
        config
    };
    assert_eq!(
        proxied_status(limited(), "GET", &format!("/{upstream}/bytes/1024"), vec![]).await,
        StatusCode::OK
    );
    assert_eq!(
        proxied_status(limited(), "GET", &format!("/{upstream}/bytes/1025"), vec![]).await,
        StatusCode::BAD_GATEWAY
    );
}

#[tokio::test]
async fn test_streamed_upstream_response_larger_than_limit_is_rejected() {
    let upstream = spawn_upstream().await;
    let limited = || {
        let mut config = allow_loopback(base_config());
        config.upstream.max_response_bytes = 1024;
        config
    };
    let app = create_test_app(limited());
    let req = Request::builder()
        .uri(format!("/{upstream}/stream/1024"))
        .body(Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    assert_eq!(body.len(), 1024);

    assert_eq!(
        proxied_status(limited(), "GET", &format!("/{upstream}/stream/1025"), vec![]).await,
        StatusCode::BAD_GATEWAY
    );
}

#[tokio::test]
async fn test_default_upstream_response_limit_is_100_mib() {
    assert_eq!(base_config().upstream.max_response_bytes, 100 * 1024 * 1024);
}

#[tokio::test]
async fn test_default_upstream_timeout_applies_without_a_rule_timeout() {
    let upstream = spawn_upstream().await;
    let mut config = allow_loopback(base_config());
    config.upstream.timeout = "1s".to_string();
    assert_eq!(
        proxied_status(config, "GET", &format!("/{upstream}/delay/3"), vec![]).await,
        StatusCode::GATEWAY_TIMEOUT
    );
}

#[tokio::test]
async fn test_rule_timeout_overrides_default_upstream_timeout() {
    let upstream = spawn_upstream().await;
    let mut config = allow_loopback(base_config());
    config.upstream.timeout = "1s".to_string();
    config.logging.rules = vec![LoggingRule {
        name: "Longer timeout".into(),
        match_conditions: MatchConditions {
            path: PathMatch {
                patterns: vec!["/delay/.*".to_string()],
            },
            methods: vec![],
            query: QueryMatch::default(),
            headers: HashMap::new(),
            body: BodyMatch { patterns: vec![] },
        },
        capture: CaptureConfig {
            headers: vec![],
            body: false,
            method: false,
            path: false,
            query: false,
            timing: false,
        },
        timeout: Some("5s".to_string()),
    }];
    assert_eq!(
        proxied_status(config, "GET", &format!("/{upstream}/delay/2"), vec![]).await,
        StatusCode::OK
    );
}

#[tokio::test]
async fn test_default_upstream_timeout_is_60s() {
    assert_eq!(base_config().upstream.timeout, "60s");
}

#[tokio::test]
async fn test_timeout_while_reading_upstream_body_is_a_gateway_timeout() {
    let upstream = spawn_upstream().await;
    let mut config = allow_loopback(base_config());
    config.upstream.timeout = "1s".to_string();
    assert_eq!(
        proxied_status(config, "GET", &format!("/{upstream}/stall-body"), vec![]).await,
        StatusCode::GATEWAY_TIMEOUT
    );
}

#[tokio::test]
async fn test_upstream_body_failure_is_a_bad_gateway() {
    let upstream = spawn_upstream().await;
    assert_eq!(
        proxied_status(
            allow_loopback(base_config()),
            "GET",
            &format!("/{upstream}/broken-body"),
            vec![]
        )
        .await,
        StatusCode::BAD_GATEWAY
    );
}

async fn echoed(uri: String, method: &str) -> serde_json::Value {
    let app = create_test_app(allow_loopback(base_config()));
    let req = Request::builder().method(method).uri(uri).body(Body::empty()).unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    serde_json::from_slice(&body).unwrap()
}

#[tokio::test]
async fn test_query_string_is_forwarded_upstream() {
    let upstream = spawn_upstream().await;
    let json = echoed(format!("/{upstream}/get?a=1&b=two"), "GET").await;
    assert_eq!(json["path"], "/get");
    assert_eq!(json["query"], "a=1&b=two");
}

#[tokio::test]
async fn test_query_string_is_forwarded_byte_for_byte() {
    // Percent-encoding, repeated keys, encoded separators and empty values must survive as-is.
    let upstream = spawn_upstream().await;
    let query = "q=a%20b&tag=x&tag=y&amp=%26%3D&empty=&flag";
    let json = echoed(format!("/{upstream}/get?{query}"), "GET").await;
    assert_eq!(json["query"], query);
}

#[tokio::test]
async fn test_query_string_is_forwarded_on_non_get_methods() {
    let upstream = spawn_upstream().await;
    let json = echoed(format!("/{upstream}/post?id=42"), "POST").await;
    assert_eq!(json["query"], "id=42");
}

#[tokio::test]
async fn test_no_query_string_means_none_is_sent() {
    let upstream = spawn_upstream().await;
    let json = echoed(format!("/{upstream}/get"), "GET").await;
    assert_eq!(json["query"], serde_json::Value::Null);
}

#[tokio::test]
async fn test_url_in_query_string_does_not_change_the_checked_host() {
    // Legit: a public-looking callback URL in the query is just data for the upstream.
    let upstream = spawn_upstream().await;
    let json = echoed(format!("/{upstream}/get?next=http://169.254.169.254/latest"), "GET").await;
    assert_eq!(json["query"], "next=http://169.254.169.254/latest");

    // Attack: a query can't smuggle a different authority past the check.
    for uri in [
        "/http://127.0.0.1:9/x?a=1",
        "/http://127.0.0.1:9?@example.com",
        "/http://localhost:9/?host=example.com",
    ] {
        assert_eq!(
            proxied_status(base_config(), "GET", uri, vec![]).await,
            StatusCode::FORBIDDEN,
            "{uri} should be blocked"
        );
    }
}

#[tokio::test]
async fn test_location_on_non_redirect_responses_is_left_alone() {
    // 201 Created's Location names the new resource for the API client; it isn't a redirect.
    let upstream = spawn_upstream().await;
    let app = create_test_app(allow_loopback(base_config()));
    let req = Request::builder()
        .method("POST")
        .uri(format!("/{upstream}/created"))
        .body(Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    assert_eq!(resp.headers().get("location").unwrap(), "/items/5");
}
