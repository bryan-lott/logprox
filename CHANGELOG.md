# Changelog

## [Unreleased]

### Security
- SSRF: IPv6 literal upstreams (`http://[::1]/`, IPv4-mapped `[::ffff:127.0.0.1]`, NAT64) are now
  checked; previously the bracketed host never matched the private-address check.
- SSRF: hostnames are checked after DNS resolution, so `localhost` or a name resolving (or
  rebinding) to a private address is refused with 403. An `allowed_hosts` entry still permits it.
- SSRF: upstream redirects are returned to the client instead of being followed, so a public
  server can no longer redirect the proxy to an internal address. On 3xx responses `Location` is
  rewritten to proxy form (`/<absolute upstream URL>`) so a client that follows it comes back
  through the proxy; other responses' `Location` (e.g. `201 Created`) is passed through.
- SSRF: with the default policy, `HTTP_PROXY`/`HTTPS_PROXY`/`ALL_PROXY` are ignored (an egress
  proxy would resolve hostnames itself and skip the check). **Breaking** for deployments that
  relied on an env proxy with the default policy.
- `allowed_hosts`/`denied_hosts` match every spelling of a host (`::1` = `[::1]`, IPv4-mapped
  IPv6, numeric IPv4, IDNA, case, trailing dot); previously `denied_hosts: ["::1"]` matched
  nothing. **Breaking:** entries with a port, path, userinfo or scheme (which never matched, so a
  denied `169.254.169.254:80` denied nothing) now fail the config load.
- **Breaking:** `denied_hosts` is checked before `allowed_hosts`, so a host on both is denied
  (previously the allowlist won).
- Drop rules match path and query patterns against the raw text and a percent-decoded,
  lowercased form, so `/%61dmin` and `/ADMIN` hit a `/admin` rule.
- Slow clients: the server closes connections that don't send their headers within
  `server.header_read_timeout` (default `10s`), and answers 408 when the body takes longer than
  `server.body_read_timeout` (default `30s`). Previously a stalled client held its connection open
  indefinitely.
- SSRF: more non-public ranges are blocked: IPv4 0/8, 100.64/10 (CGNAT), 192.0.0/24, 192.88.99/24,
  198.18/15, documentation ranges, multicast, reserved and broadcast; IPv6 multicast, site-local,
  Teredo, documentation, local-use NAT64, and 6to4/IPv4-translated forms of non-public IPv4.
- Upstream responses are capped at `upstream.max_response_bytes` (default 100 MiB, 502 beyond it)
  and the exchange has a default timeout, `upstream.timeout` (default `60s`), used when no
  matching logging rule sets one. Previously responses were buffered without limit or timeout.
- **Breaking:** `/config` and `/config/reload` are disabled unless `LOGPROX_ADMIN_TOKEN` is set;
  then they require `Authorization: Bearer <token>`.
- The client's `Host` header is no longer forwarded; the upstream gets the host from its URL
  (custom `Host` values for virtual hosting are no longer passed through).
- Rule timeouts no longer mean "unlimited" when absent: `upstream.timeout` applies instead.
  **Breaking:** a rule `timeout` that doesn't parse (`"30"`, `2m`) used to be ignored silently and
  now fails the config load, as does a zero timeout anywhere. There's no "no timeout" setting.
- A timeout while reading the upstream response body is now 504 (was 502).
- The shipped `config.yaml` catch-all rule no longer logs request bodies.

### Fixed
- The request's query string is now forwarded to the upstream (it was silently dropped:
  `/https://api.example.com/search?q=x` reached the upstream as `/search`).

### Added
- `match_conditions.query.patterns`: logging and drop rules can match the raw query string
  (regex, OR within the list, ANDed with the other conditions; validated at load).
- `capture.query`: request log entries include `query` when the request has one
  (`logging.default: true` captures it). Response log entries include `request_query`.
- **Breaking for library users:** `MatchConditions` and `CaptureConfig` have a new field each
  (`MatchConditions` now implements `Default`), `UpstreamConfig` gained `max_response_bytes` and
  `timeout`, `ServerConfig` gained `header_read_timeout` and `body_read_timeout` (and its
  `Default` port is now 3000, matching the YAML default), and the `*_parts` matching methods take
  `query: Option<&str>` after `path`.
- `logprox::serve(listener, router, header_read_timeout)` serves the router with the
  header read timeout; the binary uses it.

### Changed
- `url` upgraded to 2.5.9 (RUSTSEC-2026-0592); `chrono` (unmaintained, RUSTSEC-2026-0543) removed.
  Log timestamps now have millisecond precision (`2026-11-29T00:08:05.123+00:00`).
- New `logprox::router(config, AdminAuth)` builds the full router; the binary uses it.
- An invalid `upstream.timeout` is rejected at config load.
- Correction to 0.3.0: "Error responses never echo back the upstream URL" was wrong. A failed
  upstream request returns reqwest's error text, which names the URL the client asked for.

### Known limitations
- `denied_hosts` compares names, not resolved addresses: a denied IP is reachable through a
  hostname that points at it. See `config_docs.md`.

## [0.3.0] - 2026-04-16

### Added
- **SSRF protection** — new `upstream:` config section (`UpstreamConfig`) with scheme allowlist,
  host allowlist/denylist, and private/loopback IP blocking (enabled by default).
- **Response logging** — responses are now logged when `response_logging` rules match.
  Previously the response logging config was parsed but never acted on.
- **Body size cap** — requests larger than 10 MB return 413 instead of risking OOM.
- **Regex pre-warming** — all patterns compiled at startup so first request pays no cost.
- **Pattern validation** — invalid regex in config is caught at load time, not at runtime.

### Changed
- Drop rules now evaluate **before** URL extraction, so they apply to any request path
  (including malformed ones), not just valid upstream URLs.
- `parking_lot::RwLock` replaces `std::sync::RwLock` — eliminates lock poisoning.
- `reqwest` upgraded 0.11 → 0.12, eliminating duplicate `hyper`/`http` in the dep tree.
- `serde_yaml` replaced with `serde_norway` (maintained fork of the deprecated 0.9 crate).
- `once_cell::sync::Lazy` replaced with `std::sync::LazyLock` (stable since Rust 1.80).
- Hop-by-hop headers filtered from both request and response (previously only request).
- Error responses never echo back the upstream URL (prevents information leakage).

### Removed
- Unused dependencies: `arc-swap`, `lru`, `object-pool`, `futures-core`, `tokio-stream`,
  `smallvec`, `bytes`, `http-body-util`, `pprof`, `iai`, `urlencoding`, `tokio-test`.

### Fixed
- MSRV declared as `rust-version = "1.80"` in `Cargo.toml`.

---

## [0.2.0] - Initial public release

Full request logging, request dropping, and response logging with regex-based rules.
