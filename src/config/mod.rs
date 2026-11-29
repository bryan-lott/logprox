use parking_lot::{RwLock, RwLockReadGuard};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::LazyLock;

pub mod request;
pub mod response;

pub use request::*;
pub use response::*;

// ---------------------------------------------------------------------------
// Global regex cache — compiled once, reused across all requests and threads.
// parking_lot::RwLock: many concurrent readers, rare writes (only on first
// encounter of a new pattern after a config reload).
// ---------------------------------------------------------------------------
static REGEX_CACHE: LazyLock<RwLock<HashMap<String, Arc<regex::Regex>>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

/// Returns a cached compiled regex for `pattern`, compiling and caching it on
/// first call. Returns `None` for invalid patterns (same behaviour as before:
/// silently non-matching rather than panicking).
fn get_cached_regex(pattern: &str) -> Option<Arc<regex::Regex>> {
    // Fast path: pattern already compiled.
    {
        let cache = REGEX_CACHE.read();
        if let Some(re) = cache.get(pattern) {
            return Some(Arc::clone(re));
        }
    }
    // Slow path: compile and insert.
    let re = Arc::new(regex::Regex::new(pattern).ok()?);
    REGEX_CACHE.write().insert(pattern.to_string(), Arc::clone(&re));
    Some(re)
}

// ---------------------------------------------------------------------------
// Config structs
// ---------------------------------------------------------------------------

/// Settings for the proxy's own listener. The read timeouts bound how long a client may take to
/// send its request, so a stalled or very slow client can't hold a connection open indefinitely.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ServerConfig {
    #[serde(default = "default_port")]
    pub port: u16,
    /// Longest a client may take to send the request line and headers ("10s", "500ms").
    /// Read once at startup. Default: "10s".
    #[serde(default = "default_header_read_timeout")]
    pub header_read_timeout: String,
    /// Longest a client may take to send the request body; 408 beyond it. Default: "30s".
    #[serde(default = "default_body_read_timeout")]
    pub body_read_timeout: String,
}

fn default_port() -> u16 {
    3000
}

fn default_header_read_timeout() -> String {
    "10s".to_string()
}

fn default_body_read_timeout() -> String {
    "30s".to_string()
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            port: default_port(),
            header_read_timeout: default_header_read_timeout(),
            body_read_timeout: default_body_read_timeout(),
        }
    }
}

impl ServerConfig {
    /// Parses [`header_read_timeout`](ServerConfig::header_read_timeout).
    pub fn parse_header_read_timeout(&self) -> Option<std::time::Duration> {
        request::parse_duration_str(&self.header_read_timeout)
    }

    /// Parses [`body_read_timeout`](ServerConfig::body_read_timeout).
    pub fn parse_body_read_timeout(&self) -> Option<std::time::Duration> {
        request::parse_duration_str(&self.body_read_timeout)
    }
}

/// Controls which upstream targets the proxy is allowed to reach.
/// Default: http/https only, non-public addresses blocked (secure default).
/// Set `allow_private_networks: true` when proxying to internal services.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct UpstreamConfig {
    /// Permit requests to private/loopback/link-local IP ranges.
    /// Default: false. Enable when proxying to internal services.
    #[serde(default)]
    pub allow_private_networks: bool,
    /// URL schemes allowed. Default: ["http", "https"].
    #[serde(default = "default_allowed_schemes")]
    pub allowed_schemes: Vec<String>,
    /// If non-empty, only these hostnames/IPs are permitted. Bare hosts only (no port, path or
    /// scheme); matched after normalisation (IDNA, numeric IPv4, case, trailing dot).
    #[serde(default)]
    pub allowed_hosts: Vec<String>,
    /// Hostnames/IPs always blocked, checked before `allowed_hosts`. Matched by name, not by the
    /// addresses a name resolves to.
    #[serde(default)]
    pub denied_hosts: Vec<String>,
    /// Largest upstream response body the proxy will buffer, in bytes. Larger responses get a
    /// 502. Default: 100 MiB.
    #[serde(default = "default_max_response_bytes")]
    pub max_response_bytes: usize,
    /// Timeout for the whole upstream exchange, including reading the response body, used when
    /// no matching logging rule sets its own `timeout`. Same format as rule timeouts
    /// ("30s", "500ms"). Default: "60s".
    #[serde(default = "default_upstream_timeout")]
    pub timeout: String,
}

fn default_max_response_bytes() -> usize {
    100 * 1024 * 1024
}

fn default_upstream_timeout() -> String {
    "60s".to_string()
}

fn default_allowed_schemes() -> Vec<String> {
    vec!["http".to_string(), "https".to_string()]
}

impl UpstreamConfig {
    /// Parses [`timeout`](UpstreamConfig::timeout); `None` if the format is unrecognised.
    pub fn parse_timeout(&self) -> Option<std::time::Duration> {
        request::parse_duration_str(&self.timeout)
    }
}

impl Default for UpstreamConfig {
    fn default() -> Self {
        Self {
            allow_private_networks: false,
            allowed_schemes: default_allowed_schemes(),
            allowed_hosts: vec![],
            denied_hosts: vec![],
            max_response_bytes: default_max_response_bytes(),
            timeout: default_upstream_timeout(),
        }
    }
}

/// Top-level configuration loaded from a YAML file.
///
/// Load with [`Config::from_file`], then wrap in [`ConfigHolder`] to serve traffic.
/// All sections except `logging` and `drop` are optional and default to safe values.
#[derive(Debug, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub server: ServerConfig,
    pub logging: LoggingConfig,
    pub drop: DropConfig,
    #[serde(default)]
    pub response_logging: ResponseLoggingConfig,
    /// Upstream access controls (SSRF protection).
    #[serde(default)]
    pub upstream: UpstreamConfig,
}

/// Thread-safe wrapper around [`Config`] that supports hot reload.
///
/// Uses a `parking_lot::RwLock` internally — many concurrent readers, rare writes
/// (only during [`reload`](ConfigHolder::reload)). Pass as `Arc<ConfigHolder>` axum state.
#[derive(Debug)]
pub struct ConfigHolder {
    config: RwLock<Config>,
}

impl ConfigHolder {
    /// Creates a new `ConfigHolder`, pre-warming the regex cache for all patterns.
    pub fn new(config: Config) -> Self {
        // Pre-warm the global regex cache for all patterns in this config so
        // that the first live request does not pay compilation cost.
        prewarm_regex_cache(&config);
        Self {
            config: RwLock::new(config),
        }
    }

    pub fn reload(&self) -> Result<(), Box<dyn std::error::Error>> {
        let config_file = std::env::var("CONFIG_FILE").unwrap_or_else(|_| "config.yaml".to_string());
        let new_config = Config::from_file(&config_file)?;
        let mut config = self.config.write();
        *config = new_config;
        Ok(())
    }

    pub fn get(&self) -> RwLockReadGuard<'_, Config> {
        self.config.read()
    }
}

/// Percent-decodes `text` once (invalid escapes stay as they are, invalid UTF-8 becomes U+FFFD)
/// and lowercases it.
fn normalize_for_matching(text: &str) -> String {
    percent_encoding::percent_decode_str(text)
        .decode_utf8_lossy()
        .to_lowercase()
}

/// Pre-warm the global regex cache with every pattern in the config.
/// Invalid patterns are silently skipped (they will never match).
fn prewarm_regex_cache(config: &Config) {
    let all_patterns = config
        .logging
        .rules
        .iter()
        .flat_map(|r| {
            r.match_conditions
                .path
                .patterns
                .iter()
                .chain(r.match_conditions.query.patterns.iter())
                .chain(r.match_conditions.body.patterns.iter())
                .chain(r.match_conditions.headers.values())
        })
        .chain(config.drop.rules.iter().flat_map(|r| {
            r.match_conditions
                .path
                .patterns
                .iter()
                .chain(r.match_conditions.query.patterns.iter())
                .chain(r.match_conditions.body.patterns.iter())
                .chain(r.match_conditions.headers.values())
        }))
        .chain(config.response_logging.rules.iter().flat_map(|r| {
            r.match_conditions
                .body
                .patterns
                .iter()
                .chain(r.match_conditions.headers.values())
        }));

    let mut cache = REGEX_CACHE.write();
    for pattern in all_patterns {
        if !cache.contains_key(pattern) {
            if let Ok(re) = regex::Regex::new(pattern) {
                cache.insert(pattern.clone(), Arc::new(re));
            }
        }
    }
}

impl Config {
    pub fn from_file(path: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let f = std::fs::File::open(path)?;
        let mut config: Config = serde_norway::from_reader(f)?;
        config.substitute_env_vars();
        // Validate all patterns at startup to surface bad regex before serving traffic.
        config.validate_patterns()?;
        config.validate_settings()?;
        // Pre-warm cache so first request pays no compilation cost.
        prewarm_regex_cache(&config);
        Ok(config)
    }

    /// Rejects timeouts and host-list entries the proxy couldn't honour, so a typo fails the
    /// load instead of being silently ignored.
    fn validate_settings(&self) -> Result<(), Box<dyn std::error::Error>> {
        let positive = |d: Option<std::time::Duration>| d.is_some_and(|d| !d.is_zero());
        let expected = "expected e.g. \"30s\" or \"500ms\", greater than zero";
        for (field, value, parsed) in [
            (
                "upstream.timeout",
                &self.upstream.timeout,
                self.upstream.parse_timeout(),
            ),
            (
                "server.header_read_timeout",
                &self.server.header_read_timeout,
                self.server.parse_header_read_timeout(),
            ),
            (
                "server.body_read_timeout",
                &self.server.body_read_timeout,
                self.server.parse_body_read_timeout(),
            ),
        ] {
            if !positive(parsed) {
                return Err(format!("Invalid {field} '{value}': {expected}").into());
            }
        }
        for rule in &self.logging.rules {
            if let Some(timeout) = &rule.timeout {
                if !positive(rule.parse_timeout()) {
                    return Err(format!(
                        "Invalid timeout '{timeout}' in logging rule '{}': {expected}",
                        rule.name
                    )
                    .into());
                }
            }
        }
        for (list, entries) in [
            ("upstream.allowed_hosts", &self.upstream.allowed_hosts),
            ("upstream.denied_hosts", &self.upstream.denied_hosts),
        ] {
            if let Some(bad) = entries.iter().find(|e| !crate::handlers::ssrf::is_valid_host_entry(e)) {
                return Err(format!(
                    "Invalid {list} entry '{bad}': expected a host name or IP address without port, path or scheme"
                )
                .into());
            }
        }
        Ok(())
    }

    fn validate_patterns(&self) -> Result<(), Box<dyn std::error::Error>> {
        for rule in &self.logging.rules {
            for p in &rule.match_conditions.path.patterns {
                regex::Regex::new(p).map_err(|e| format!("Invalid path pattern '{}': {}", p, e))?;
            }
            for p in &rule.match_conditions.query.patterns {
                regex::Regex::new(p).map_err(|e| format!("Invalid query pattern '{}': {}", p, e))?;
            }
            for p in &rule.match_conditions.body.patterns {
                regex::Regex::new(p).map_err(|e| format!("Invalid body pattern '{}': {}", p, e))?;
            }
            for p in rule.match_conditions.headers.values() {
                regex::Regex::new(p).map_err(|e| format!("Invalid header pattern '{}': {}", p, e))?;
            }
        }
        for rule in &self.drop.rules {
            for p in &rule.match_conditions.path.patterns {
                regex::Regex::new(p).map_err(|e| format!("Invalid path pattern '{}': {}", p, e))?;
            }
            for p in &rule.match_conditions.query.patterns {
                regex::Regex::new(p).map_err(|e| format!("Invalid query pattern '{}': {}", p, e))?;
            }
            for p in &rule.match_conditions.body.patterns {
                regex::Regex::new(p).map_err(|e| format!("Invalid body pattern '{}': {}", p, e))?;
            }
            for p in rule.match_conditions.headers.values() {
                regex::Regex::new(p).map_err(|e| format!("Invalid header pattern '{}': {}", p, e))?;
            }
        }
        for rule in &self.response_logging.rules {
            for p in &rule.match_conditions.body.patterns {
                regex::Regex::new(p).map_err(|e| format!("Invalid body pattern '{}': {}", p, e))?;
            }
            for p in rule.match_conditions.headers.values() {
                regex::Regex::new(p).map_err(|e| format!("Invalid header pattern '{}': {}", p, e))?;
            }
        }
        Ok(())
    }

    /// Match `text` against `pattern` using the global compiled-regex cache.
    fn match_pattern(pattern: &str, text: &str) -> bool {
        get_cached_regex(pattern).map(|re| re.is_match(text)).unwrap_or(false)
    }

    fn substitute_env_vars(&mut self) {
        for rule in &mut self.drop.rules {
            if let Some(ref mut body) = rule.response.body {
                *body = Self::substitute_env_in_string(body);
            }
        }
    }

    pub fn substitute_env_in_string(s: &str) -> String {
        let re = regex::Regex::new(r"\$\{([^}]+)\}").unwrap();
        re.replace_all(s, |caps: &regex::Captures| {
            let var_name = &caps[1];
            std::env::var(var_name).unwrap_or_else(|_| format!("${{{}}}", var_name))
        })
        .to_string()
    }

    // -----------------------------------------------------------------------
    // Public matching methods — Request-based (used by tests and direct callers)
    // -----------------------------------------------------------------------

    pub fn should_log_request(&self, req: &axum::extract::Request, body_content: &str) -> Option<&CaptureConfig> {
        self.should_log_request_parts(
            req.method().as_str(),
            req.uri().path(),
            req.uri().query(),
            req.headers(),
            body_content,
        )
    }

    pub fn should_drop_request(&self, req: &axum::extract::Request, body_content: &str) -> Option<DropResponse> {
        self.should_drop_request_parts(
            req.method().as_str(),
            req.uri().path(),
            req.uri().query(),
            req.headers(),
            body_content,
        )
    }

    pub fn matches_rule(&self, req: &axum::extract::Request, conditions: &MatchConditions, body_content: &str) -> bool {
        self.matches_conditions_parts(
            req.method().as_str(),
            req.uri().path(),
            req.uri().query(),
            req.headers(),
            body_content,
            conditions,
        )
    }

    // -----------------------------------------------------------------------
    // Part-based variants — used by proxy_handler after the body is consumed
    // -----------------------------------------------------------------------

    pub fn should_log_request_parts(
        &self,
        method: &str,
        path: &str,
        query: Option<&str>,
        headers: &axum::http::HeaderMap,
        body_content: &str,
    ) -> Option<&CaptureConfig> {
        for rule in &self.logging.rules {
            if self.matches_conditions_parts(method, path, query, headers, body_content, &rule.match_conditions) {
                return Some(&rule.capture);
            }
        }
        if self.logging.default {
            static DEFAULT_CAPTURE: CaptureConfig = CaptureConfig {
                headers: vec![],
                body: true,
                method: true,
                path: true,
                query: true,
                timing: true,
            };
            Some(&DEFAULT_CAPTURE)
        } else {
            None
        }
    }

    pub fn should_drop_request_parts(
        &self,
        method: &str,
        path: &str,
        query: Option<&str>,
        headers: &axum::http::HeaderMap,
        body_content: &str,
    ) -> Option<DropResponse> {
        // Drop rules guard against accidental access, so they also match a percent-decoded,
        // lowercased form of the path and query: `/%61dmin` and `/ADMIN` hit a `/admin` rule.
        let path_normalized = normalize_for_matching(path);
        let query_raw = query.unwrap_or("");
        let query_normalized = normalize_for_matching(query_raw);
        for rule in &self.drop.rules {
            if Self::matches_conditions(
                method,
                &[path, &path_normalized],
                &[query_raw, &query_normalized],
                headers,
                body_content,
                &rule.match_conditions,
            ) {
                return Some(rule.response.clone());
            }
        }
        if self.drop.default {
            Some(DropResponse {
                status_code: 403,
                body: Some("Request dropped by default".to_string()),
            })
        } else {
            None
        }
    }

    pub fn matches_rule_parts(
        &self,
        method: &str,
        path: &str,
        query: Option<&str>,
        headers: &axum::http::HeaderMap,
        body_content: &str,
        conditions: &MatchConditions,
    ) -> bool {
        self.matches_conditions_parts(method, path, query, headers, body_content, conditions)
    }

    fn matches_conditions_parts(
        &self,
        method: &str,
        path: &str,
        query: Option<&str>,
        headers: &axum::http::HeaderMap,
        body_content: &str,
        conditions: &MatchConditions,
    ) -> bool {
        Self::matches_conditions(
            method,
            &[path],
            &[query.unwrap_or("")],
            headers,
            body_content,
            conditions,
        )
    }

    /// Matches `conditions`; the path and query conditions each pass if any pattern matches any
    /// of the given forms of the path (or query, `""` when absent).
    fn matches_conditions(
        method: &str,
        paths: &[&str],
        queries: &[&str],
        headers: &axum::http::HeaderMap,
        body_content: &str,
        conditions: &MatchConditions,
    ) -> bool {
        let any_match = |patterns: &[String], forms: &[&str]| {
            patterns
                .iter()
                .any(|p| forms.iter().any(|text| Self::match_pattern(p, text)))
        };

        // Method check
        if !conditions.methods.is_empty() && !conditions.methods.iter().any(|m| m.eq_ignore_ascii_case(method)) {
            return false;
        }

        // Path check
        if !conditions.path.patterns.is_empty() && !any_match(&conditions.path.patterns, paths) {
            return false;
        }

        // Query check (raw query string; "" when the request has none)
        if !conditions.query.patterns.is_empty() && !any_match(&conditions.query.patterns, queries) {
            return false;
        }

        // Header check (all specified headers must match)
        for (header_name, pattern) in &conditions.headers {
            if let Some(value) = headers.get(header_name) {
                if let Ok(s) = value.to_str() {
                    if !Self::match_pattern(pattern, s) {
                        return false;
                    }
                }
            } else {
                return false;
            }
        }

        // Body check
        conditions.body.patterns.is_empty()
            || conditions
                .body
                .patterns
                .iter()
                .any(|p| Self::match_pattern(p, body_content))
    }

    pub fn should_log_response(
        &self,
        status_code: u16,
        headers: &axum::http::HeaderMap,
        body_content: &str,
    ) -> Option<&ResponseCaptureConfig> {
        for rule in &self.response_logging.rules {
            if self.matches_response_rule(status_code, headers, body_content, &rule.match_conditions) {
                return Some(&rule.capture);
            }
        }
        if self.response_logging.default {
            static DEFAULT_RESPONSE_CAPTURE: ResponseCaptureConfig = ResponseCaptureConfig {
                headers: vec![],
                body: true,
                status_code: true,
                timing: true,
            };
            Some(&DEFAULT_RESPONSE_CAPTURE)
        } else {
            None
        }
    }

    pub fn matches_response_rule(
        &self,
        status_code: u16,
        headers: &axum::http::HeaderMap,
        body_content: &str,
        conditions: &ResponseMatchConditions,
    ) -> bool {
        if !conditions.status_codes.is_empty() && !conditions.status_codes.contains(&status_code) {
            return false;
        }

        for (header_name, pattern) in &conditions.headers {
            if let Some(value) = headers.get(header_name) {
                if let Ok(s) = value.to_str() {
                    if !Self::match_pattern(pattern, s) {
                        return false;
                    }
                }
            } else {
                return false;
            }
        }

        conditions.body.patterns.is_empty()
            || conditions
                .body
                .patterns
                .iter()
                .any(|p| Self::match_pattern(p, body_content))
    }
}
