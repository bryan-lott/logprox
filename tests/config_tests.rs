use axum::http::{Method, Uri};
use logprox::config::*;

fn create_test_request(method: Method, path: &str, headers: Vec<(&str, &str)>) -> axum::extract::Request {
    let mut req_builder = axum::http::Request::builder()
        .method(method)
        .uri(Uri::try_from(path).unwrap());

    for (key, value) in headers {
        req_builder = req_builder.header(key, value);
    }

    req_builder.body(axum::body::Body::empty()).unwrap()
}

#[test]
fn test_config_yaml() {
    let config = Config::from_file("config.yaml").unwrap();

    // Verify server config
    assert_eq!(config.server.port, 3000);

    // Verify logging rules
    assert!(!config.logging.default);
    assert_eq!(config.logging.rules.len(), 3);

    // Verify drop rules
    assert!(!config.drop.default);
    assert_eq!(config.drop.rules.len(), 3);

    // Check first drop rule - deprecated API
    let deprecated_rule = &config.drop.rules[0];
    assert_eq!(deprecated_rule.name, "Drop deprecated API calls");
    assert_eq!(
        deprecated_rule.match_conditions.path.patterns,
        vec!["/api/v1/deprecated.*"]
    );
    assert_eq!(deprecated_rule.response.status_code, 410);
    assert_eq!(
        deprecated_rule.response.body,
        Some("This API endpoint has been deprecated and is no longer supported.".to_string())
    );

    // Check second drop rule - unauthorized
    let unauthorized_rule = &config.drop.rules[1];
    assert_eq!(unauthorized_rule.name, "Drop unauthorized requests");
    assert_eq!(
        unauthorized_rule.match_conditions.headers.get("authorization").unwrap(),
        ".*"
    );
    assert_eq!(unauthorized_rule.match_conditions.path.patterns, vec!["/admin.*"]);
    assert_eq!(unauthorized_rule.response.status_code, 403);
    assert_eq!(unauthorized_rule.response.body, Some("Access denied.".to_string()));

    // Check first rule - API requests
    let api_rule = &config.logging.rules[0];
    assert_eq!(api_rule.name, "Log API requests with timeout");
    assert_eq!(api_rule.match_conditions.methods, vec!["POST", "PUT"]);
    assert_eq!(
        api_rule.match_conditions.headers.get("content-type").unwrap(),
        "application/json.*"
    );
    assert!(api_rule.capture.headers.contains(&"content-type".to_string()));
    assert!(api_rule.capture.headers.contains(&"user-agent".to_string()));
    assert!(api_rule.capture.body);
    assert!(api_rule.capture.method);
    assert!(api_rule.capture.path);
    assert!(api_rule.capture.timing);
    assert_eq!(api_rule.timeout, Some("30s".to_string()));
    assert_eq!(api_rule.parse_timeout(), Some(std::time::Duration::from_secs(30)));

    // Check second rule - Health checks
    let health_rule = &config.logging.rules[1];
    assert_eq!(health_rule.name, "Log health checks");
    assert_eq!(health_rule.match_conditions.path.patterns, vec!["^/health$"]);
    assert!(health_rule.match_conditions.methods.is_empty());
    assert!(health_rule.match_conditions.headers.is_empty());
    assert!(health_rule.capture.timing);
    assert!(health_rule.capture.method);
    assert!(!health_rule.capture.body);
    assert!(!health_rule.capture.path);
    assert!(health_rule.capture.headers.is_empty());
    assert!(health_rule.timeout.is_none());
}

#[test]
fn test_should_log_request() {
    let config = Config::from_file("config.yaml").unwrap();

    // Test matching rule 1 "Log API requests with timeout":
    // path must match "httpbin.org.*", method POST/PUT, content-type "application/json.*"
    let api_req = create_test_request(
        Method::POST,
        "/https://httpbin.org/anything",
        vec![("content-type", "application/json")],
    );
    let api_capture = config.should_log_request(&api_req, "").unwrap();
    assert!(api_capture.body);
    assert!(api_capture.method);

    // Test matching health check
    let health_req = create_test_request(Method::GET, "/health", vec![]);
    assert!(config.should_log_request(&health_req, "").is_some());

    // Test matching local test rule (matches .* path)
    let other_req = create_test_request(Method::GET, "/no-match", vec![]);
    assert!(config.should_log_request(&other_req, "").is_some());
}

#[test]
fn test_should_drop_request() {
    let config = Config::from_file("config.yaml").unwrap();

    // Test matching deprecated API
    let deprecated_req = create_test_request(Method::GET, "/api/v1/deprecated/old", vec![]);
    let drop_resp = config.should_drop_request(&deprecated_req, "").unwrap();
    assert_eq!(drop_resp.status_code, 410);
    assert!(drop_resp.body.is_some());

    // Test matching unauthorized admin
    let admin_req = create_test_request(Method::GET, "/admin/dashboard", vec![("authorization", "Bearer token")]);
    let drop_resp = config.should_drop_request(&admin_req, "").unwrap();
    assert_eq!(drop_resp.status_code, 403);

    // Test non-matching request
    let normal_req = create_test_request(Method::GET, "/api/v2/normal", vec![]);
    assert!(config.should_drop_request(&normal_req, "").is_none());
}

#[test]
fn test_matches_rule_method() {
    let config = Config::from_file("config.yaml").unwrap();

    // Test method match
    let post_req = create_test_request(Method::POST, "/test", vec![]);
    let conditions = MatchConditions {
        path: PathMatch { patterns: vec![] },
        methods: vec!["POST".to_string()],
        query: QueryMatch::default(),
        headers: std::collections::HashMap::new(),
        body: BodyMatch { patterns: vec![] },
    };
    assert!(config.matches_rule(&post_req, &conditions, ""));

    // Test method no match
    let get_req = create_test_request(Method::GET, "/test", vec![]);
    assert!(!config.matches_rule(&get_req, &conditions, ""));
}

#[test]
fn test_matches_rule_path() {
    let config = Config::from_file("config.yaml").unwrap();

    // Test path regex match
    let req = create_test_request(Method::GET, "/health", vec![]);
    let conditions = MatchConditions {
        path: PathMatch {
            patterns: vec!["^/health$".to_string()],
        },
        methods: vec![],
        query: QueryMatch::default(),
        headers: std::collections::HashMap::new(),
        body: BodyMatch { patterns: vec![] },
    };
    assert!(config.matches_rule(&req, &conditions, ""));

    // Test path no match
    let req2 = create_test_request(Method::GET, "/nothealth", vec![]);
    assert!(!config.matches_rule(&req2, &conditions, ""));
}

#[test]
fn test_matches_rule_headers() {
    let config = Config::from_file("config.yaml").unwrap();

    // Test header match
    let req = create_test_request(Method::GET, "/test", vec![("content-type", "application/json")]);
    let mut headers = std::collections::HashMap::new();
    headers.insert("content-type".to_string(), "application/json.*".to_string());
    let conditions = MatchConditions {
        path: PathMatch { patterns: vec![] },
        methods: vec![],
        query: QueryMatch::default(),
        headers,
        body: BodyMatch { patterns: vec![] },
    };
    assert!(config.matches_rule(&req, &conditions, ""));

    // Test header no match
    let req2 = create_test_request(Method::GET, "/test", vec![("content-type", "text/plain")]);
    assert!(!config.matches_rule(&req2, &conditions, ""));

    // Test missing header
    let req3 = create_test_request(Method::GET, "/test", vec![]);
    assert!(!config.matches_rule(&req3, &conditions, ""));
}

#[test]
fn test_matches_rule_combined_conditions() {
    let config = Config::from_file("config.yaml").unwrap();

    // Test all conditions match
    let req = create_test_request(
        Method::POST,
        "/anything/test",
        vec![("content-type", "application/json")],
    );
    let mut headers = std::collections::HashMap::new();
    headers.insert("content-type".to_string(), "application/json.*".to_string());
    let conditions = MatchConditions {
        path: PathMatch {
            patterns: vec!["/anything.*".to_string()],
        },
        methods: vec!["POST".to_string()],
        query: QueryMatch::default(),
        headers,
        body: BodyMatch { patterns: vec![] },
    };
    assert!(config.matches_rule(&req, &conditions, ""));

    // Test one condition fails
    let req2 = create_test_request(
        Method::GET,
        "/anything/test",
        vec![("content-type", "application/json")],
    );
    assert!(!config.matches_rule(&req2, &conditions, ""));
}

#[test]
fn test_matches_rule_body() {
    let config = Config::from_file("config.yaml").unwrap();

    // Test body regex match
    let req = create_test_request(Method::POST, "/test", vec![]);
    let conditions = MatchConditions {
        path: PathMatch { patterns: vec![] },
        methods: vec![],
        query: QueryMatch::default(),
        headers: std::collections::HashMap::new(),
        body: BodyMatch {
            patterns: vec![r#""amount":\s*\d+"#.to_string()],
        },
    };
    let body_with_amount = r#"{"amount": 123, "user": "test"}"#;
    assert!(config.matches_rule(&req, &conditions, body_with_amount));

    // Test body no match
    let body_without_amount = r#"{"user": "test", "status": "ok"}"#;
    assert!(!config.matches_rule(&req, &conditions, body_without_amount));

    // Test multiple patterns (any match)
    let conditions_multi = MatchConditions {
        path: PathMatch { patterns: vec![] },
        methods: vec![],
        query: QueryMatch::default(),
        headers: std::collections::HashMap::new(),
        body: BodyMatch {
            patterns: vec![r#"admin"#.to_string(), r#"secret"#.to_string()],
        },
    };
    assert!(config.matches_rule(&req, &conditions_multi, "user admin access"));
    assert!(config.matches_rule(&req, &conditions_multi, "contains secret data"));
    assert!(!config.matches_rule(&req, &conditions_multi, "normal user data"));
}

#[test]
fn test_should_drop_request_default() {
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
            default: true,
            rules: vec![],
        },
        response_logging: ResponseLoggingConfig {
            default: false,
            rules: vec![],
        },
        upstream: Default::default(),
    };

    let req = create_test_request(Method::GET, "/any", vec![]);
    let drop_resp = config.should_drop_request(&req, "").unwrap();
    assert_eq!(drop_resp.status_code, 403);
    assert!(drop_resp.body.is_some());
}

#[test]
fn test_config_from_file_invalid() {
    let result = Config::from_file("nonexistent.yaml");
    assert!(result.is_err());
}

#[test]
fn test_config_holder() {
    let initial_config = Config {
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
    let holder = ConfigHolder::new(initial_config);

    {
        let config = holder.get();
        assert!(!config.logging.default);
    }

    let reload_result = holder.reload();
    assert!(reload_result.is_ok());
}

#[test]
fn test_env_substitution() {
    std::env::set_var("TEST_SECRET", "replaced_value");
    let result = Config::substitute_env_in_string("prefix ${TEST_SECRET} suffix");
    assert_eq!(result, "prefix replaced_value suffix");

    let result2 = Config::substitute_env_in_string("no ${MISSING_VAR} here");
    assert_eq!(result2, "no ${MISSING_VAR} here");

    std::env::remove_var("TEST_SECRET");
}

#[test]
fn test_config_reload_uses_env_var() {
    let temp_dir = tempfile::tempdir().unwrap();
    let config_path = temp_dir.path().join("test_config.yaml");
    std::fs::write(
        &config_path,
        r#"
server:
  port: 3000
logging:
  default: true
  rules: []
drop:
  default: false
  rules: []
response_logging:
  default: false
  rules: []
"#,
    )
    .unwrap();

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

    let holder = ConfigHolder::new(config);

    std::env::set_var("CONFIG_FILE", config_path.to_str().unwrap());

    let reload_result = holder.reload();
    if reload_result.is_err() {
        eprintln!("Reload error: {:?}", reload_result.as_ref().err());
    }
    assert!(reload_result.is_ok());

    let reloaded = holder.get();
    assert!(reloaded.logging.default);

    std::env::remove_var("CONFIG_FILE");
}

#[test]
fn test_config_without_config_file_field() {
    let temp_dir = tempfile::tempdir().unwrap();
    let config_path = temp_dir.path().join("test_config.yaml");
    std::fs::write(
        &config_path,
        r#"
server:
  port: 3000
logging:
  default: false
  rules: []
drop:
  default: false
  rules: []
response_logging:
  default: false
  rules: []
"#,
    )
    .unwrap();

    let config = Config::from_file(config_path.to_str().unwrap()).unwrap();
    assert_eq!(config.server.port, 3000);
}

#[test]
fn test_logging_rule_timeout_parsing() {
    let temp_dir = tempfile::tempdir().unwrap();
    let config_path = temp_dir.path().join("test_config.yaml");
    std::fs::write(
        &config_path,
        r#"
server:
  port: 3000
logging:
  default: false
  rules:
    - name: "30s timeout"
      match_conditions:
        path:
          patterns: [".*"]
      capture:
        method: true
      timeout: 30s
    - name: "5000ms timeout"
      match_conditions:
        path:
          patterns: [".*"]
      capture:
        method: true
      timeout: 5000ms
    - name: "No timeout"
      match_conditions:
        path:
          patterns: [".*"]
      capture:
        method: true
drop:
  default: false
  rules: []
response_logging:
  default: false
  rules: []
"#,
    )
    .unwrap();

    let config = Config::from_file(config_path.to_str().unwrap()).unwrap();

    eprintln!("Rule 0 timeout: {:?}", config.logging.rules[0].timeout);
    eprintln!("Rule 1 timeout: {:?}", config.logging.rules[1].timeout);
    eprintln!("Rule 2 timeout: {:?}", config.logging.rules[2].timeout);

    assert_eq!(
        config.logging.rules[0].parse_timeout().unwrap(),
        std::time::Duration::from_secs(30)
    );
    assert_eq!(
        config.logging.rules[1].parse_timeout().unwrap(),
        std::time::Duration::from_millis(5000)
    );
    assert!(config.logging.rules[2].parse_timeout().is_none());
}

#[test]
fn test_logging_rule_timeout_invalid_format() {
    let temp_dir = tempfile::tempdir().unwrap();
    let config_path = temp_dir.path().join("test_config.yaml");
    std::fs::write(
        &config_path,
        r#"
server:
  port: 3000
logging:
  default: false
  rules:
    - name: "Invalid timeout"
      match_conditions:
        path:
          patterns: [".*"]
      capture:
        method: true
      timeout: "30"
drop:
  default: false
  rules: []
response_logging:
  default: false
  rules: []
"#,
    )
    .unwrap();

    // A timeout the proxy can't parse used to be ignored silently; now it fails the load.
    let err = Config::from_file(config_path.to_str().unwrap()).unwrap_err();
    assert!(
        err.to_string()
            .contains("Invalid timeout '30' in logging rule 'Invalid timeout'"),
        "{err}"
    );
}

#[test]
fn test_should_log_response() {
    let config = Config::from_file("config.yaml").unwrap();

    let headers = axum::http::HeaderMap::new();
    assert!(config.should_log_response(200, &headers, "").is_none());

    let config_with_default = Config {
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
            default: true,
            rules: vec![],
        },
        upstream: Default::default(),
    };
    assert!(config_with_default.should_log_response(200, &headers, "").is_some());
}

#[test]
fn test_matches_response_rule_status_code() {
    let config = Config::from_file("config.yaml").unwrap();

    let headers = axum::http::HeaderMap::new();
    let conditions = ResponseMatchConditions {
        status_codes: vec![200, 201],
        headers: std::collections::HashMap::new(),
        body: BodyMatch { patterns: vec![] },
    };

    assert!(config.matches_response_rule(200, &headers, "", &conditions));
    assert!(!config.matches_response_rule(404, &headers, "", &conditions));
}

#[test]
fn test_matches_response_rule_headers() {
    let config = Config::from_file("config.yaml").unwrap();

    let mut headers = axum::http::HeaderMap::new();
    headers.insert("content-type", "application/json".parse().unwrap());

    let mut conditions_headers = std::collections::HashMap::new();
    conditions_headers.insert("content-type".to_string(), "application/json.*".to_string());

    let conditions = ResponseMatchConditions {
        status_codes: vec![],
        headers: conditions_headers,
        body: BodyMatch { patterns: vec![] },
    };

    assert!(config.matches_response_rule(200, &headers, "", &conditions));

    let mut wrong_headers = axum::http::HeaderMap::new();
    wrong_headers.insert("content-type", "text/plain".parse().unwrap());
    assert!(!config.matches_response_rule(200, &wrong_headers, "", &conditions));
}

#[test]
fn test_matches_response_rule_body() {
    let config = Config::from_file("config.yaml").unwrap();

    let headers = axum::http::HeaderMap::new();
    let conditions = ResponseMatchConditions {
        status_codes: vec![],
        headers: std::collections::HashMap::new(),
        body: BodyMatch {
            patterns: vec![r#"success"#.to_string()],
        },
    };

    assert!(config.matches_response_rule(200, &headers, "operation successful", &conditions));
    assert!(!config.matches_response_rule(200, &headers, "error occurred", &conditions));
}

#[test]
fn test_invalid_upstream_timeout_is_rejected_at_load() {
    let temp_dir = tempfile::tempdir().unwrap();
    let config_path = temp_dir.path().join("test_config.yaml");
    std::fs::write(
        &config_path,
        "logging:\n  default: false\n  rules: []\ndrop:\n  default: false\n  rules: []\nupstream:\n  timeout: \"soon\"\n",
    )
    .unwrap();

    let err = Config::from_file(config_path.to_str().unwrap()).unwrap_err();
    assert!(err.to_string().contains("upstream.timeout"), "{err}");
}

#[test]
fn test_shipped_catch_all_rule_does_not_log_bodies() {
    let config = Config::from_file("config.yaml").unwrap();
    let catch_all = config
        .logging
        .rules
        .iter()
        .find(|r| r.match_conditions.path.patterns == vec![".*"])
        .expect("config.yaml has a catch-all logging rule");
    assert!(
        !catch_all.capture.body,
        "a catch-all rule that logs bodies writes every request's credentials and personal data to the log"
    );
}

fn load_yaml(yaml: &str) -> Result<Config, Box<dyn std::error::Error>> {
    let temp_dir = tempfile::tempdir().unwrap();
    let config_path = temp_dir.path().join("test_config.yaml");
    std::fs::write(&config_path, yaml).unwrap();
    Config::from_file(config_path.to_str().unwrap())
}

fn query_conditions(patterns: &[&str]) -> MatchConditions {
    MatchConditions {
        query: QueryMatch {
            patterns: patterns.iter().map(|p| p.to_string()).collect(),
        },
        ..Default::default()
    }
}

#[test]
fn test_matches_rule_query() {
    let config = Config::from_file("config.yaml").unwrap();
    let conditions = query_conditions(&["(^|&)q=rust(&|$)"]);

    let req = create_test_request(Method::GET, "/search?q=rust&page=2", vec![]);
    assert!(config.matches_rule(&req, &conditions, ""));
    let req = create_test_request(Method::GET, "/search?page=2&q=rust", vec![]);
    assert!(config.matches_rule(&req, &conditions, ""));
    let req = create_test_request(Method::GET, "/search?q=go", vec![]);
    assert!(!config.matches_rule(&req, &conditions, ""));
    // No query string: patterns see "", so this one can't match.
    let req = create_test_request(Method::GET, "/search", vec![]);
    assert!(!config.matches_rule(&req, &conditions, ""));
    // The query isn't part of the path, so `q=rust` in the path doesn't count.
    let req = create_test_request(Method::GET, "/q=rust", vec![]);
    assert!(!config.matches_rule(&req, &conditions, ""));
}

#[test]
fn test_matches_rule_query_patterns_are_ored_and_raw() {
    let config = Config::from_file("config.yaml").unwrap();
    // Matched against the raw (still percent-encoded) query.
    let conditions = query_conditions(&["debug=1", "name=a%20b"]);
    let req = create_test_request(Method::GET, "/x?debug=1", vec![]);
    assert!(config.matches_rule(&req, &conditions, ""));
    let req = create_test_request(Method::GET, "/x?name=a%20b", vec![]);
    assert!(config.matches_rule(&req, &conditions, ""));
    let req = create_test_request(Method::GET, "/x?name=a b".replace(' ', "+").as_str(), vec![]);
    assert!(!config.matches_rule(&req, &conditions, ""));
}

#[test]
fn test_empty_query_patterns_match_any_query() {
    let config = Config::from_file("config.yaml").unwrap();
    let conditions = query_conditions(&[]);
    for uri in ["/x", "/x?a=1", "/x?"] {
        let req = create_test_request(Method::GET, uri, vec![]);
        assert!(config.matches_rule(&req, &conditions, ""), "{uri}");
    }
    // `^$` selects requests without a query string.
    let conditions = query_conditions(&["^$"]);
    let req = create_test_request(Method::GET, "/x", vec![]);
    assert!(config.matches_rule(&req, &conditions, ""));
    let req = create_test_request(Method::GET, "/x?a=1", vec![]);
    assert!(!config.matches_rule(&req, &conditions, ""));
}

#[test]
fn test_query_condition_is_anded_with_path_and_method() {
    let config = Config::from_file("config.yaml").unwrap();
    let conditions = MatchConditions {
        path: PathMatch {
            patterns: vec!["^/api/".to_string()],
        },
        methods: vec!["GET".to_string()],
        ..query_conditions(&["token="])
    };
    let req = create_test_request(Method::GET, "/api/users?token=abc", vec![]);
    assert!(config.matches_rule(&req, &conditions, ""));
    let req = create_test_request(Method::GET, "/other?token=abc", vec![]);
    assert!(!config.matches_rule(&req, &conditions, ""));
    let req = create_test_request(Method::POST, "/api/users?token=abc", vec![]);
    assert!(!config.matches_rule(&req, &conditions, ""));
    let req = create_test_request(Method::GET, "/api/users?id=1", vec![]);
    assert!(!config.matches_rule(&req, &conditions, ""));
}

#[test]
fn test_query_rules_load_from_yaml_for_logging_and_drop() {
    let config = load_yaml(
        r#"
logging:
  default: false
  rules:
    - name: "Debug requests"
      match_conditions:
        query:
          patterns: ["debug=true"]
      capture:
        path: true
        query: true
drop:
  default: false
  rules:
    - name: "No internal flag"
      match_conditions:
        query:
          patterns: ["(^|&)internal="]
      response:
        status_code: 451
"#,
    )
    .unwrap();

    let req = create_test_request(Method::GET, "/a?debug=true", vec![]);
    let capture = config.should_log_request(&req, "").expect("query rule should match");
    assert!(capture.query);
    let req = create_test_request(Method::GET, "/a?debug=false", vec![]);
    assert!(config.should_log_request(&req, "").is_none());

    let req = create_test_request(Method::GET, "/a?x=1&internal=1", vec![]);
    assert_eq!(config.should_drop_request(&req, "").unwrap().status_code, 451);
    let req = create_test_request(Method::GET, "/a?notinternal=1", vec![]);
    assert!(config.should_drop_request(&req, "").is_none());
}

#[test]
fn test_invalid_query_pattern_is_rejected_at_load() {
    for section in ["logging", "drop"] {
        let rule_tail = if section == "logging" {
            "      capture: {}\n"
        } else {
            "      response:\n        status_code: 403\n"
        };
        let other = if section == "logging" { "drop" } else { "logging" };
        let yaml = format!(
            "{section}:\n  default: false\n  rules:\n    - name: bad\n      match_conditions:\n        query:\n          patterns: [\"(unclosed\"]\n{rule_tail}{other}:\n  default: false\n  rules: []\n"
        );
        let err = load_yaml(&yaml).unwrap_err();
        assert!(
            err.to_string().contains("Invalid query pattern '(unclosed'"),
            "{section}: {err}"
        );
    }
}

#[test]
fn test_default_logging_captures_the_query() {
    let config = load_yaml("logging:\n  default: true\n  rules: []\ndrop:\n  default: false\n  rules: []\n").unwrap();
    let req = create_test_request(Method::GET, "/a?b=c", vec![]);
    assert!(config.should_log_request(&req, "").unwrap().query);
}

const EMPTY_RULES: &str = "logging:\n  default: false\n  rules: []\ndrop:\n  default: false\n  rules: []\n";

fn rule_with_timeout(timeout: &str) -> String {
    format!(
        "logging:\n  default: false\n  rules:\n    - name: slow\n      match_conditions: {{}}\n      capture: {{}}\n      timeout: \"{timeout}\"\ndrop:\n  default: false\n  rules: []\n"
    )
}

#[test]
fn test_rule_timeouts_are_validated_at_load() {
    for bad in ["2m", "soon", "", "-1s", "0s", "0ms"] {
        let err = load_yaml(&rule_with_timeout(bad)).unwrap_err();
        assert!(err.to_string().contains("in logging rule 'slow'"), "{bad}: {err}");
    }
    for good in ["1s", "500ms", " 30s "] {
        assert!(load_yaml(&rule_with_timeout(good)).is_ok(), "{good}");
    }
}

#[test]
fn test_zero_upstream_timeout_is_rejected_at_load() {
    for zero in ["0s", "0ms"] {
        let err = load_yaml(&format!("{EMPTY_RULES}upstream:\n  timeout: {zero}\n")).unwrap_err();
        assert!(err.to_string().contains("upstream.timeout"), "{zero}: {err}");
    }
}

#[test]
fn test_server_read_timeouts_default_and_validate() {
    let config = load_yaml(EMPTY_RULES).unwrap();
    assert_eq!(config.server.port, 3000);
    assert_eq!(
        config.server.parse_header_read_timeout(),
        Some(std::time::Duration::from_secs(10))
    );
    assert_eq!(
        config.server.parse_body_read_timeout(),
        Some(std::time::Duration::from_secs(30))
    );

    let config = load_yaml(&format!(
        "server:\n  header_read_timeout: 2s\n  body_read_timeout: 750ms\n{EMPTY_RULES}"
    ))
    .unwrap();
    assert_eq!(
        config.server.parse_header_read_timeout(),
        Some(std::time::Duration::from_secs(2))
    );
    assert_eq!(
        config.server.parse_body_read_timeout(),
        Some(std::time::Duration::from_millis(750))
    );

    for (field, value) in [
        ("header_read_timeout", "soon"),
        ("header_read_timeout", "0s"),
        ("body_read_timeout", "1m"),
        ("body_read_timeout", "0ms"),
    ] {
        let err = load_yaml(&format!("server:\n  {field}: {value}\n{EMPTY_RULES}")).unwrap_err();
        assert!(
            err.to_string().contains(&format!("server.{field}")),
            "{field}={value}: {err}"
        );
    }
}

#[test]
fn test_host_list_entries_with_ports_paths_or_junk_are_rejected_at_load() {
    for list in ["allowed_hosts", "denied_hosts"] {
        for bad in [
            "169.254.169.254:80",
            "[::1]:8080",
            "example.com:443",
            "example.com/path",
            "user@example.com",
            "http://example.com",
            "",
            "exa mple.com",
        ] {
            let yaml = format!("{EMPTY_RULES}upstream:\n  {list}: [\"{bad}\"]\n");
            let err = load_yaml(&yaml).unwrap_err();
            assert!(
                err.to_string().contains(&format!("upstream.{list}")),
                "{list} {bad:?}: {err}"
            );
        }
        for good in [
            "example.com",
            "Example.COM.",
            "169.254.169.254",
            "::1",
            "[::1]",
            "bücher.de",
            "2852039166",
        ] {
            let yaml = format!("{EMPTY_RULES}upstream:\n  {list}: [\"{good}\"]\n");
            assert!(load_yaml(&yaml).is_ok(), "{list} {good:?}");
        }
    }
}

fn drop_config(path_patterns: &[&str], query_patterns: &[&str]) -> Config {
    let list = |p: &[&str]| p.iter().map(|s| format!("{s:?}")).collect::<Vec<_>>().join(", ");
    load_yaml(&format!(
        "logging:\n  default: false\n  rules:\n    - name: log\n      match_conditions:\n        path:\n          patterns: [{}]\n        query:\n          patterns: [{}]\n      capture: {{}}\ndrop:\n  default: false\n  rules:\n    - name: deny\n      match_conditions:\n        path:\n          patterns: [{}]\n        query:\n          patterns: [{}]\n      response:\n        status_code: 403\n",
        list(path_patterns),
        list(query_patterns),
        list(path_patterns),
        list(query_patterns)
    ))
    .unwrap()
}

fn dropped(config: &Config, uri: &str) -> bool {
    config
        .should_drop_request(&create_test_request(Method::GET, uri, vec![]), "")
        .is_some()
}

#[test]
fn test_drop_rules_match_decoded_lowercased_query() {
    let config = drop_config(&[], &["(^|&)admin="]);
    for uri in [
        "/x?admin=1",
        "/x?a=1&admin=1",
        "/x?%61dmin=1",
        "/x?ADMIN=1",
        "/x?Admin%3D1",
        "/x?b=2&%41DMIN=1",
    ] {
        assert!(dropped(&config, uri), "{uri} should be dropped");
    }
    for uri in ["/x?notadmin=1", "/x?administrator=1", "/x", "/x?q=%2561dmin%3D"] {
        assert!(!dropped(&config, uri), "{uri} should pass");
    }
}

#[test]
fn test_drop_rules_match_decoded_lowercased_path() {
    let config = drop_config(&["/admin(/|$)"], &[]);
    for uri in ["/admin", "/ADMIN/x", "/%61dmin", "/%41dmin/", "/x/Admin%2Fy"] {
        assert!(dropped(&config, uri), "{uri} should be dropped");
    }
    for uri in ["/administrator", "/x/admins"] {
        assert!(!dropped(&config, uri), "{uri} should pass");
    }
}

#[test]
fn test_drop_rules_still_match_the_raw_text() {
    // Patterns written against the raw form keep working: uppercase and encoded patterns.
    let config = drop_config(&["^/API/"], &["name=a%20b"]);
    assert!(dropped(&config, "/API/v1?name=a%20b"));
    assert!(!dropped(&config, "/api/v1?name=a%20b"), "raw pattern is case-sensitive");
}

#[test]
fn test_drop_rule_conditions_may_each_match_in_either_form() {
    let config = drop_config(&["^/API/"], &["(^|&)admin="]);
    assert!(dropped(&config, "/API/v1?%61dmin=1"), "raw path + decoded query");
}

#[test]
fn test_invalid_percent_escapes_do_not_break_drop_matching() {
    let config = drop_config(&[], &["admin"]);
    assert!(dropped(&config, "/x?%zz&ADMIN"));
    assert!(dropped(&config, "/x?%ff%61dmin"));
}

#[test]
fn test_logging_rules_match_the_raw_text_only() {
    let config = drop_config(&[], &["(^|&)admin="]);
    let req = create_test_request(Method::GET, "/x?%61dmin=1", vec![]);
    assert!(config.should_log_request(&req, "").is_none());
    let req = create_test_request(Method::GET, "/x?admin=1", vec![]);
    assert!(config.should_log_request(&req, "").is_some());
}
