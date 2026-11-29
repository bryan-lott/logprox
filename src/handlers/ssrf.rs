//! Upstream SSRF guard: decides which upstream targets the proxy may reach.

use crate::config::UpstreamConfig;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// True for addresses that are not on the public internet: loopback, private, link-local,
/// carrier-grade NAT, multicast, reserved and similar ranges. IPv4 addresses embedded in IPv6
/// (IPv4-mapped, IPv4-compatible, NAT64) are judged by their IPv4 part.
pub fn is_non_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_non_public_ipv4(v4),
        IpAddr::V6(v6) => is_non_public_ipv6(v6),
    }
}

fn is_non_public_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    ip.is_loopback()                        // 127.0.0.0/8
        || ip.is_private()                  // 10/8, 172.16/12, 192.168/16
        || ip.is_link_local()               // 169.254/16 (cloud metadata)
        || a == 0                           // 0.0.0.0/8 "this network"
        || (a == 100 && (b & 0xc0) == 64)   // 100.64/10 carrier-grade NAT
        || (a == 192 && b == 0 && c == 0)   // 192.0.0.0/24 IETF protocol assignments
        || (a == 198 && (b & 0xfe) == 18)   // 198.18/15 benchmarking
        || (a == 192 && b == 88 && c == 99) // 192.88.99/24 6to4 relay anycast
        || (a == 192 && b == 0 && c == 2)   // 192.0.2/24 documentation
        || (a == 198 && b == 51 && c == 100) // 198.51.100/24 documentation
        || (a == 203 && b == 0 && c == 113) // 203.0.113/24 documentation
        || a >= 224 // 224/4 multicast, 240/4 reserved, broadcast
}

fn is_non_public_ipv6(ip: Ipv6Addr) -> bool {
    let s = ip.segments();
    let v4 = |hi: u16, lo: u16| Ipv4Addr::new((hi >> 8) as u8, hi as u8, (lo >> 8) as u8, lo as u8);
    // ::/96 (IPv4-compatible, includes :: and ::1) and ::ffff:0:0/96 (IPv4-mapped)
    if s[..5] == [0; 5] && (s[5] == 0 || s[5] == 0xffff) {
        return is_non_public_ipv4(v4(s[6], s[7]));
    }
    // ::ffff:0:0:0/96 IPv4-translated
    if s[..4] == [0; 4] && s[4] == 0xffff && s[5] == 0 {
        return is_non_public_ipv4(v4(s[6], s[7]));
    }
    // 64:ff9b::/96 NAT64
    if s[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
        return is_non_public_ipv4(v4(s[6], s[7]));
    }
    // 2002::/16 6to4: the IPv4 address is in bits 16..48
    if s[0] == 0x2002 {
        return is_non_public_ipv4(v4(s[1], s[2]));
    }
    (s[0] == 0x64 && s[1] == 0xff9b && s[2] == 1) // 64:ff9b:1::/48 local-use NAT64
        || (s[0] == 0x2001 && s[1] == 0)          // 2001::/32 Teredo
        || (s[0] == 0x2001 && s[1] == 0x0db8)     // 2001:db8::/32 documentation
        || (s[0] & 0xfe00) == 0xfc00        // fc00::/7 unique-local
        || (s[0] & 0xff80) == 0xfe80 // fe80::/10 link-local, fec0::/10 site-local
        || (s[0] & 0xff00) == 0xff00 // ff00::/8 multicast
}

/// Returns Err with a reason string if the upstream URL should be blocked.
///
/// Only the URL is checked here. Hostnames are checked after DNS resolution by
/// [`PublicOnlyResolver`], which also covers DNS rebinding.
pub fn validate_upstream_ssrf(url_str: &str, cfg: &UpstreamConfig) -> Result<(), &'static str> {
    let url = url_str.parse::<reqwest::Url>().map_err(|_| "invalid URL")?;

    if !cfg.allowed_schemes.iter().any(|s| s.eq_ignore_ascii_case(url.scheme())) {
        return Err("scheme not allowed");
    }

    let host = match url.host().ok_or("no host")? {
        url::Host::Ipv4(v4) => HostKey::ip(IpAddr::V4(v4)),
        url::Host::Ipv6(v6) => HostKey::ip(IpAddr::V6(v6)),
        url::Host::Domain(name) => HostKey::name(name),
    };

    // Denylist first, so a host on both lists is denied. An entry that can't be parsed (config
    // built in code; from_file rejects them) denies everything rather than nothing.
    for entry in &cfg.denied_hosts {
        match HostKey::parse(entry) {
            None => return Err("invalid denied_hosts entry"),
            Some(denied) if denied == host => return Err("host explicitly denied"),
            Some(_) => {}
        }
    }

    // Allowlist: if set, host must be in it, and it lifts the private-address check.
    if !cfg.allowed_hosts.is_empty() {
        return if cfg
            .allowed_hosts
            .iter()
            .any(|h| HostKey::parse(h).as_ref() == Some(&host))
        {
            Ok(())
        } else {
            Err("host not in allowlist")
        };
    }

    if let HostKey::Ip(ip) = host {
        if !cfg.allow_private_networks && is_non_public_ip(ip) {
            return Err("private/loopback address blocked");
        }
    }

    Ok(())
}

/// True if `entry` is usable in `allowed_hosts`/`denied_hosts`: a bare host name or IP address,
/// with no port, path, userinfo or scheme.
pub fn is_valid_host_entry(entry: &str) -> bool {
    HostKey::parse(entry).is_some()
}

/// A host in comparable form, so allow/deny entries match every spelling of the same host:
/// IPs by value (IPv4-mapped IPv6 as IPv4, brackets optional, numeric IPv4 forms), names as
/// URL hosts are normalised (IDNA, lowercase) and without a trailing dot.
#[derive(Debug, PartialEq, Eq)]
enum HostKey {
    Ip(IpAddr),
    Name(String),
}

impl HostKey {
    fn ip(ip: IpAddr) -> Self {
        match ip {
            IpAddr::V6(v6) => HostKey::Ip(v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4)),
            v4 => HostKey::Ip(v4),
        }
    }

    fn name(name: &str) -> Self {
        HostKey::Name(name.trim_end_matches('.').to_ascii_lowercase())
    }

    /// Parses an allow/deny list entry with the same host parser URLs go through; `None` if it
    /// isn't a bare host (has a port, path, userinfo or scheme, or doesn't parse).
    fn parse(entry: &str) -> Option<Self> {
        let entry = entry.trim();
        let unbracketed = entry
            .strip_prefix('[')
            .and_then(|e| e.strip_suffix(']'))
            .unwrap_or(entry);
        if let Ok(ip) = unbracketed.parse::<IpAddr>() {
            return Some(HostKey::ip(ip));
        }
        let not_a_bare_host = |c: char| matches!(c, ':' | '/' | '\\' | '?' | '#' | '@') || c.is_whitespace();
        if entry.is_empty() || entry.contains(not_a_bare_host) {
            return None;
        }
        let url = reqwest::Url::parse(&format!("http://{entry}/")).ok()?;
        Some(match url.host()? {
            url::Host::Ipv4(v4) => HostKey::ip(IpAddr::V4(v4)),
            url::Host::Ipv6(v6) => HostKey::ip(IpAddr::V6(v6)),
            url::Host::Domain(name) => HostKey::name(name),
        })
    }
}

/// Whether hostnames must resolve to public addresses for this config. An allowlist is an
/// explicit operator decision about which hosts are reachable, so it lifts the restriction,
/// as it already does for literal IPs in [`validate_upstream_ssrf`].
pub fn requires_public_resolution(cfg: &UpstreamConfig) -> bool {
    !cfg.allow_private_networks && cfg.allowed_hosts.is_empty()
}

/// Error returned by [`PublicOnlyResolver`] when a name resolves only to non-public addresses.
#[derive(Debug)]
pub struct NonPublicAddressError;

impl std::fmt::Display for NonPublicAddressError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("host resolves only to non-public addresses")
    }
}

impl std::error::Error for NonPublicAddressError {}

/// DNS resolver that drops non-public addresses, so the connection can only go to a public
/// address no matter what the name resolves to at connect time.
#[derive(Debug, Default)]
pub struct PublicOnlyResolver;

impl reqwest::dns::Resolve for PublicOnlyResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            let public: Vec<std::net::SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
                .await?
                .filter(|addr| !is_non_public_ip(addr.ip()))
                .collect();
            if public.is_empty() {
                return Err(Box::new(NonPublicAddressError) as Box<dyn std::error::Error + Send + Sync>);
            }
            Ok(Box::new(public.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

/// True if `err` (or anything in its source chain) is a [`NonPublicAddressError`].
pub fn is_blocked_by_resolver(err: &(dyn std::error::Error + 'static)) -> bool {
    let mut current = Some(err);
    while let Some(e) = current {
        if e.is::<NonPublicAddressError>() {
            return true;
        }
        current = e.source();
    }
    false
}
