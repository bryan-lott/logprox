# LogProx Configuration Documentation

## Overview
LogProx uses a YAML configuration file to define logging, request dropping, and response logging rules. The configuration supports environment variable substitution using `${VAR_NAME}` syntax.

Environment variables:
- `CONFIG_FILE` — path to the config file (default: `config.yaml`)
- `PORT` — server port (default: `3000`)

## Configuration Structure

### Server Configuration
```yaml
server:
  port: 3000  # overridden by PORT env var
```

### Logging Configuration
```yaml
logging:
  default: false  # log all requests if no rules match

  rules:
    - name: "Log API calls"
      match_conditions:
        path:
          patterns: ["httpbin.org.*"]  # regex, at least one must match
        query:
          patterns: ["(^|&)debug=1(&|$)"]  # regex on the raw query string, at least one must match
        methods: ["POST", "PUT"]       # method must be in list (if specified)
        headers:
          "content-type": "application/json.*"  # all headers must match (regex)
        body:
          patterns: [".*"]             # regex, at least one must match
      capture:
        headers: ["content-type"]      # which request headers to log
        body: true
        method: true
        path: true
        query: true                    # log the query string (when the request has one)
        timing: true
      timeout: 30s                     # upstream timeout for matching requests (default: upstream.timeout)
```

### Drop Configuration
```yaml
drop:
  default: false  # drop all requests if no rules match

  rules:
    - name: "Block deprecated endpoint"
      match_conditions:
        path:
          patterns: ["/api/v1/deprecated.*"]
      response:
        status_code: 410
        body: "Gone. Use /api/v2."  # supports ${ENV_VAR} substitution
```

### Response Logging Configuration
```yaml
response_logging:
  default: false  # log all responses if no rules match

  rules:
    - name: "Log errors"
      match_conditions:
        status_codes: [400, 401, 403, 404, 500, 502, 503]
        headers:
          "content-type": "application/json.*"
        body:
          patterns: ["error.*"]
      capture:
        headers: ["content-type", "x-request-id"]
        body: true
        status_code: true
        timing: true
```

### Upstream Configuration (SSRF protection)
```yaml
upstream:
  allow_private_networks: false  # block loopback, private, link-local, CGNAT, etc. (default: false)
  allowed_schemes: ["http", "https"]  # default
  allowed_hosts: []     # if non-empty, only these hosts are permitted (exact match)
  denied_hosts: []      # always blocked regardless of other settings
  max_response_bytes: 104857600  # larger upstream responses get a 502 (default: 100 MiB)
  timeout: 60s          # upstream timeout when no matching rule sets one (default: 60s)
```

With `allow_private_networks: false` and no `allowed_hosts`, IP literals (IPv4 and IPv6,
including IPv4-mapped forms) are checked before connecting, and hostnames are checked after
DNS resolution, so a name pointing at an internal address (or rebinding to one) is refused with
403. In that mode `HTTP_PROXY`/`HTTPS_PROXY`/`ALL_PROXY` are ignored, because an egress proxy
would resolve hostnames itself. Upstream redirects are not followed: they are returned to the
client with `Location` rewritten to proxy form (`/<absolute upstream URL>`), so following one goes
back through the proxy and its checks.

`allowed_hosts` and `denied_hosts` entries match every spelling of the same host: IPs by value
(`::1` and `[::1]` are the same; an IPv4 entry also matches its IPv4-mapped IPv6 form), names
case-insensitively and ignoring a trailing dot. Hostnames are not matched against their resolved
IPs.

## Rule Matching Logic

- **Methods**: request method must appear in list (case-insensitive). Empty list = any method.
- **Path patterns**: regex. At least one must match. Empty list = any path. The path never
  includes the query string.
- **Query patterns**: regex, matched against the raw query string without the `?` (still
  percent-encoded; `""` when there is none, so `^$` selects requests without one). At least one
  must match. Empty list = any query. Drop rules and logging rules (including which rule's
  `timeout` applies) both match on it.
- **Headers**: all specified headers must match their regex pattern.
- **Body patterns**: regex. At least one must match. Empty list = any body.
- **Rule evaluation**: first matching rule wins.

## Log Entries

Request entries hold the fields selected by `capture`; `query` appears when `capture.query` is
true and the request has a query string (`logging.default: true` captures it). Response entries
always carry `request_method` and `request_path`, plus `request_query` when the request had one.

## API Endpoints
- `GET /health` — health check, returns `200 OK`
- `GET /config` — current configuration as JSON (admin)
- `GET /config/docs` — this documentation
- `POST /config/reload` — reload configuration from file (admin)

Admin endpoints are disabled unless `LOGPROX_ADMIN_TOKEN` is set, in which case they require
`Authorization: Bearer <token>`.
