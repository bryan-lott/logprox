//! The request query string in log entries and in rule matching, end to end through the proxy.
//! Log lines are captured from `tracing` with a thread-local subscriber.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use logprox::config::{Config, ConfigHolder};
use logprox::{router, AdminAuth};
use std::sync::{Arc, Mutex};
use tower::util::ServiceExt;

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Captured {
    /// The JSON log entries of the given `type` ("request" or "response").
    fn entries(&self, kind: &str) -> Vec<serde_json::Value> {
        String::from_utf8(self.0.lock().unwrap().clone())
            .unwrap()
            .lines()
            .filter_map(|line| line.find('{').map(|i| &line[i..]))
            .filter_map(|json| serde_json::from_str::<serde_json::Value>(json).ok())
            .filter(|entry| entry["type"] == kind)
            .collect()
    }
}

/// A local upstream that answers 200 on every path and sleeps for `/slow`.
async fn spawn_upstream() -> String {
    let app = axum::Router::new()
        .route(
            "/slow",
            axum::routing::get(|| async {
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                "slow"
            }),
        )
        .fallback(|| async { "ok" });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

fn config(yaml_rules: &str) -> Config {
    let temp_dir = tempfile::tempdir().unwrap();
    let path = temp_dir.path().join("config.yaml");
    let yaml = format!("{yaml_rules}\nupstream:\n  allow_private_networks: true\n");
    std::fs::write(&path, yaml).unwrap();
    Config::from_file(path.to_str().unwrap()).unwrap()
}

/// Sends `uri` through the proxy and returns the status plus everything logged meanwhile.
async fn send(config: Config, uri: &str) -> (StatusCode, Captured) {
    let captured = Captured::default();
    let writer = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let app = router(Arc::new(ConfigHolder::new(config)), AdminAuth::default());
    let req = Request::builder().uri(uri).body(Body::empty()).unwrap();
    let status = app.oneshot(req).await.unwrap().status();
    (status, captured)
}

const LOG_PATH_AND_QUERY: &str = r#"
logging:
  default: false
  rules:
    - name: all
      match_conditions:
        path:
          patterns: [".*"]
      capture:
        path: true
        query: true
drop:
  default: false
  rules: []
response_logging:
  default: true
  rules: []
"#;

#[tokio::test]
async fn query_is_logged_on_request_and_response_entries() {
    let upstream = spawn_upstream().await;
    let (status, logs) = send(
        config(LOG_PATH_AND_QUERY),
        &format!("/{upstream}/search?q=a%20b&page=2"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let requests = logs.entries("request");
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert_eq!(requests[0]["path"], format!("/{upstream}/search"));
    assert_eq!(requests[0]["query"], "q=a%20b&page=2");

    let responses = logs.entries("response");
    assert_eq!(responses.len(), 1, "{responses:?}");
    assert_eq!(responses[0]["request_path"], format!("/{upstream}/search"));
    assert_eq!(responses[0]["request_query"], "q=a%20b&page=2");
}

#[tokio::test]
async fn no_query_means_no_query_field() {
    let upstream = spawn_upstream().await;
    let (_, logs) = send(config(LOG_PATH_AND_QUERY), &format!("/{upstream}/search")).await;
    let request = &logs.entries("request")[0];
    assert!(request.get("query").is_none(), "{request}");
    let response = &logs.entries("response")[0];
    assert!(response.get("request_query").is_none(), "{response}");
}

#[tokio::test]
async fn request_entries_log_the_query_only_when_captured() {
    let upstream = spawn_upstream().await;
    let yaml = LOG_PATH_AND_QUERY.replace("        query: true\n", "");
    let (_, logs) = send(config(&yaml), &format!("/{upstream}/search?q=x")).await;
    let request = &logs.entries("request")[0];
    assert_eq!(request["path"], format!("/{upstream}/search"));
    assert!(request.get("query").is_none(), "{request}");
    // Response entries identify the request by method, path and query regardless of capture.
    let response = &logs.entries("response")[0];
    assert_eq!(response["request_query"], "q=x", "{response}");
}

#[tokio::test]
async fn default_logging_logs_the_query() {
    let upstream = spawn_upstream().await;
    let yaml = "logging:\n  default: true\n  rules: []\ndrop:\n  default: false\n  rules: []\n";
    let (_, logs) = send(config(yaml), &format!("/{upstream}/x?k=v")).await;
    assert_eq!(logs.entries("request")[0]["query"], "k=v");
}

#[tokio::test]
async fn logging_rule_selected_by_query() {
    let upstream = spawn_upstream().await;
    let yaml = r#"
logging:
  default: false
  rules:
    - name: debug only
      match_conditions:
        query:
          patterns: ["(^|&)debug=1(&|$)"]
      capture:
        query: true
drop:
  default: false
  rules: []
"#;
    let (_, logs) = send(config(yaml), &format!("/{upstream}/x?debug=1")).await;
    assert_eq!(logs.entries("request").len(), 1);
    let (_, logs) = send(config(yaml), &format!("/{upstream}/x?debug=10")).await;
    assert_eq!(logs.entries("request").len(), 0);
    let (_, logs) = send(config(yaml), &format!("/{upstream}/x")).await;
    assert_eq!(logs.entries("request").len(), 0);
}

#[tokio::test]
async fn drop_rule_selected_by_query_and_its_log_has_the_query() {
    let upstream = spawn_upstream().await;
    let yaml = r#"
logging:
  default: false
  rules: []
drop:
  default: false
  rules:
    - name: no admin flag
      match_conditions:
        query:
          patterns: ["(^|&)admin="]
      response:
        status_code: 451
response_logging:
  default: true
  rules: []
"#;
    let (status, logs) = send(config(yaml), &format!("/{upstream}/x?admin=1")).await;
    assert_eq!(status, StatusCode::UNAVAILABLE_FOR_LEGAL_REASONS);
    assert_eq!(logs.entries("response")[0]["request_query"], "admin=1");

    let (status, _) = send(config(yaml), &format!("/{upstream}/x?notadmin=1")).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn rule_timeout_selected_by_query() {
    let upstream = spawn_upstream().await;
    let yaml = r#"
logging:
  default: false
  rules:
    - name: impatient
      match_conditions:
        query:
          patterns: ["fast=1"]
      capture: {}
      timeout: 500ms
drop:
  default: false
  rules: []
"#;
    let (status, _) = send(config(yaml), &format!("/{upstream}/slow?fast=1")).await;
    assert_eq!(status, StatusCode::GATEWAY_TIMEOUT);
    let (status, _) = send(config(yaml), &format!("/{upstream}/slow")).await;
    assert_eq!(status, StatusCode::OK);
}

// The log-capture harness above also pins the other captured fields, which no test inspected.

#[tokio::test]
async fn captured_headers_and_bodies_appear_in_log_entries() {
    let upstream = spawn_upstream().await;
    let yaml = r#"
logging:
  default: false
  rules:
    - name: headers
      match_conditions: {}
      capture:
        headers: ["x-trace", "x-absent"]
drop:
  default: false
  rules: []
response_logging:
  default: false
  rules:
    - name: bodies
      match_conditions: {}
      capture:
        body: true
        headers: ["content-type"]
"#;
    let captured = Captured::default();
    let writer = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let app = router(Arc::new(ConfigHolder::new(config(yaml))), AdminAuth::default());
    let req = Request::builder()
        .uri(format!("/{upstream}/x"))
        .header("x-trace", "abc")
        .body(Body::empty())
        .unwrap();
    assert_eq!(app.oneshot(req).await.unwrap().status(), StatusCode::OK);

    let request = &captured.entries("request")[0];
    assert_eq!(request["headers"], serde_json::json!({ "x-trace": "abc" }));
    let response = &captured.entries("response")[0];
    assert_eq!(response["body"], "ok");
    assert_eq!(response["headers"]["content-type"], "text/plain; charset=utf-8");
}

#[tokio::test]
async fn absent_captured_headers_leave_no_headers_field() {
    let upstream = spawn_upstream().await;
    let yaml = r#"
logging:
  default: false
  rules:
    - name: headers
      match_conditions: {}
      capture:
        headers: ["x-absent"]
drop:
  default: false
  rules: []
response_logging:
  default: false
  rules:
    - name: headers
      match_conditions: {}
      capture:
        headers: ["x-absent"]
"#;
    let (_, logs) = send(config(yaml), &format!("/{upstream}/x")).await;
    let request = &logs.entries("request")[0];
    assert!(request.get("headers").is_none(), "{request}");
    let response = &logs.entries("response")[0];
    assert!(response.get("headers").is_none(), "{response}");
}

#[tokio::test]
async fn default_response_logging_logs_the_body() {
    let upstream = spawn_upstream().await;
    let yaml = "logging:\n  default: false\n  rules: []\ndrop:\n  default: false\n  rules: []\nresponse_logging:\n  default: true\n  rules: []\n";
    let (_, logs) = send(config(yaml), &format!("/{upstream}/x")).await;
    assert_eq!(logs.entries("response")[0]["body"], "ok");
}
