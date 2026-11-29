use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode};
use logprox::config::{Config, ConfigHolder, DropConfig, LoggingConfig, ResponseLoggingConfig, ServerConfig};
use logprox::{router, AdminAuth};
use std::net::SocketAddr;
use std::sync::Arc;
use tower::util::ServiceExt;

fn config() -> Arc<ConfigHolder> {
    Arc::new(ConfigHolder::new(Config {
        server: ServerConfig { port: 3000 },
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
    }))
}

const REMOTE: &str = "203.0.113.5:40000";
const LOOPBACK_V4: &str = "127.0.0.1:40000";
const LOOPBACK_V6: &str = "[::1]:40000";

async fn status(admin: AdminAuth, method: &str, uri: &str, peer: Option<&str>, bearer: Option<&str>) -> StatusCode {
    let mut req = Request::builder().method(method).uri(uri);
    if let Some(token) = bearer {
        req = req.header("authorization", format!("Bearer {token}"));
    }
    let mut req = req.body(Body::empty()).unwrap();
    if let Some(peer) = peer {
        req.extensions_mut()
            .insert(ConnectInfo(peer.parse::<SocketAddr>().unwrap()));
    }
    router(config(), admin).oneshot(req).await.unwrap().status()
}

fn no_token() -> AdminAuth {
    AdminAuth { token: None }
}

fn with_token() -> AdminAuth {
    AdminAuth {
        token: Some("s3cret-admin-token".to_string()),
    }
}

#[tokio::test]
async fn without_token_admin_endpoints_are_disabled_for_every_client() {
    // A peer-address check can't tell a local reverse proxy (or this proxy calling itself
    // when private upstreams are allowed) from a local admin, so no token means no access.
    for peer in [Some(REMOTE), Some(LOOPBACK_V4), Some(LOOPBACK_V6), None] {
        assert_eq!(
            status(no_token(), "GET", "/config", peer, None).await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            status(no_token(), "POST", "/config/reload", peer, None).await,
            StatusCode::FORBIDDEN
        );
    }
}

#[tokio::test]
async fn with_token_a_correct_bearer_token_is_required() {
    for peer in [REMOTE, LOOPBACK_V4] {
        assert_eq!(
            status(with_token(), "GET", "/config", Some(peer), None).await,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            status(with_token(), "GET", "/config", Some(peer), Some("wrong-token")).await,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            status(with_token(), "GET", "/config", Some(peer), Some("s3cret-admin-tokenX")).await,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            status(with_token(), "GET", "/config", Some(peer), Some("s3cret-admin-toke")).await,
            StatusCode::UNAUTHORIZED
        );
        // Same length, one byte different.
        assert_eq!(
            status(with_token(), "GET", "/config", Some(peer), Some("s3cret-admin-tokeX")).await,
            StatusCode::UNAUTHORIZED
        );
        // Same length, two bytes whose differences cancel under XOR ('s'^'r' == 'n'^'o').
        assert_eq!(
            status(with_token(), "GET", "/config", Some(peer), Some("r3cret-admin-tokeo")).await,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            status(with_token(), "GET", "/config", Some(peer), Some("s3cret-admin-token")).await,
            StatusCode::OK
        );
    }
}

#[tokio::test]
async fn with_token_the_bearer_scheme_is_case_insensitive() {
    for scheme in ["bearer", "BEARER"] {
        let mut req = Request::builder()
            .uri("/config")
            .header("authorization", format!("{scheme} s3cret-admin-token"))
            .body(Body::empty())
            .unwrap();
        req.extensions_mut()
            .insert(ConnectInfo(REMOTE.parse::<SocketAddr>().unwrap()));
        let resp = router(config(), with_token()).oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "{scheme}");
    }
}

#[tokio::test]
async fn with_token_other_auth_schemes_are_rejected() {
    let mut req = Request::builder()
        .uri("/config")
        .header("authorization", "Basic s3cret-admin-token")
        .body(Body::empty())
        .unwrap();
    req.extensions_mut()
        .insert(ConnectInfo(REMOTE.parse::<SocketAddr>().unwrap()));
    let resp = router(config(), with_token()).oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn health_and_docs_stay_open_to_remote_clients() {
    assert_eq!(
        status(with_token(), "GET", "/health", Some(REMOTE), None).await,
        StatusCode::OK
    );
    assert_eq!(
        status(no_token(), "GET", "/config/docs", Some(REMOTE), None).await,
        StatusCode::OK
    );
}

#[test]
fn admin_token_comes_from_env_and_empty_means_none() {
    // One test owns this variable, so parallel tests can't race on it.
    std::env::set_var("LOGPROX_ADMIN_TOKEN", "from-env");
    assert_eq!(AdminAuth::from_env().token.as_deref(), Some("from-env"));
    std::env::set_var("LOGPROX_ADMIN_TOKEN", "");
    assert_eq!(AdminAuth::from_env().token, None);
    std::env::remove_var("LOGPROX_ADMIN_TOKEN");
    assert_eq!(AdminAuth::from_env().token, None);
}

#[tokio::test]
async fn admin_path_and_method_variants_never_reach_the_config_handler() {
    for (method, uri) in [
        ("GET", "/config/"),
        ("GET", "//config"),
        ("GET", "/CONFIG"),
        ("GET", "/config?x=1"),
        ("HEAD", "/config"),
        ("PUT", "/config"),
        ("GET", "/config/reload"),
        ("PUT", "/config/reload"),
    ] {
        let st = status(with_token(), method, uri, Some(REMOTE), None).await;
        assert_ne!(st, StatusCode::OK, "{method} {uri} without a token");
    }
}
