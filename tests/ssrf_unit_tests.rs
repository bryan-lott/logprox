use logprox::config::UpstreamConfig;
use logprox::handlers::ssrf::{is_non_public_ip, validate_upstream_ssrf, NonPublicAddressError};
use std::net::IpAddr;

fn ip(s: &str) -> IpAddr {
    s.parse().unwrap()
}

#[test]
fn non_public_ranges_are_blocked() {
    for s in [
        "127.0.0.1",
        "10.0.0.1",
        "172.16.0.1",
        "192.168.0.1",
        "169.254.169.254",
        "0.0.0.0",
        "0.255.255.255",
        "100.64.0.0",
        "100.127.255.255",
        "192.0.0.0",
        "192.0.0.255",
        "198.18.0.0",
        "198.19.255.255",
        "224.0.0.0",
        "240.0.0.1",
        "255.255.255.255",
        "::",
        "::1",
        "::ffff:10.0.0.1",
        "::10.0.0.1",
        "64:ff9b::7f00:1",
        "fc00::",
        "fdff:ffff::1",
        "fe80::1",
        "febf::1",
        "fec0::1",
        "ff02::1",
        "192.88.99.1",      // 6to4 relay anycast
        "192.0.2.1",        // documentation
        "198.51.100.1",     // documentation
        "203.0.113.1",      // documentation
        "2001:db8::1",      // documentation
        "2001::1",          // Teredo
        "2002:7f00:1::1",   // 6to4 wrapping 127.0.0.1
        "2002:a9fe:a9fe::", // 6to4 wrapping 169.254.169.254
        "::ffff:0:7f00:1",  // IPv4-translated 127.0.0.1
        "64:ff9b:1::1",     // local-use NAT64
    ] {
        assert!(is_non_public_ip(ip(s)), "{s} should be non-public");
    }
}

#[test]
fn public_addresses_next_to_blocked_ranges_are_allowed() {
    for s in [
        "8.8.8.8",
        "1.0.0.0",
        "100.63.255.255",
        "100.128.0.0",
        "192.0.1.0",
        "192.1.0.0",
        "193.0.0.1",
        "198.17.255.255",
        "198.20.0.0",
        "199.18.0.1",
        "223.255.255.255",
        "2001:4860:4860::8888",
        "::ffff:8.8.8.8",
        "::8.8.8.8",
        "64:ff9b::808:808",
        "64:ff9a::7f00:1",
        "0:0:0:0:1:ffff:7f00:1",
        "fbff::1",
        "fe00::1",
        "fe7f::1",
        "2002:808:808::1",  // 6to4 wrapping 8.8.8.8
        "::ffff:0:808:808", // IPv4-translated 8.8.8.8
        "2001:200::1",
        "192.88.98.1",
        "203.0.114.1",
        "9.9.100.9",        // third octet of 198.51.100/24 alone doesn't make it private
        "::ffff:192.0.1.1", // embedded third octet matters (192.0.0/24 is blocked)
        "2400:cb00:1::1",   // third segment of 64:ff9b:1::/48 alone isn't NAT64
        "2400:db8::1",      // second segment of 2001:db8::/32 alone isn't documentation
    ] {
        assert!(!is_non_public_ip(ip(s)), "{s} should be public");
    }
}

fn private_allowed() -> UpstreamConfig {
    UpstreamConfig {
        allow_private_networks: true,
        ..Default::default()
    }
}

#[test]
fn denied_hosts_match_every_spelling_of_the_same_host() {
    let denying = |entry: &str| UpstreamConfig {
        denied_hosts: vec![entry.to_string()],
        ..private_allowed()
    };
    for (entry, url) in [
        ("::1", "http://[::1]:9/"),
        ("[::1]", "http://[0:0::1]:9/"),
        ("169.254.169.254", "http://[::ffff:169.254.169.254]/"),
        ("169.254.169.254", "http://0xa9fea9fe/"),
        ("metadata.google.internal", "http://metadata.google.internal./"),
        ("metadata.google.internal", "http://METADATA.Google.internal/"),
        ("Metadata.Google.Internal.", "http://metadata.google.internal/"),
        // Entries are normalised the way URL hosts are: IDNA and the numeric IPv4 forms.
        ("bücher.de", "http://xn--bcher-kva.de/"),
        ("xn--bcher-kva.de", "http://bücher.de/"),
        ("2852039166", "http://169.254.169.254/"),
        ("0xa9.254.169.254", "http://169.254.169.254/"),
        ("169.254.169.254", "http://2852039166/"),
    ] {
        assert_eq!(
            validate_upstream_ssrf(url, &denying(entry)),
            Err("host explicitly denied"),
            "{entry} should deny {url}"
        );
    }
    assert_eq!(
        validate_upstream_ssrf(
            "http://metadata.google.internal.evil/",
            &denying("metadata.google.internal")
        ),
        Ok(())
    );
    assert_eq!(validate_upstream_ssrf("http://[::2]/", &denying("::1")), Ok(()));
}

#[test]
fn allowed_hosts_match_every_spelling_of_the_same_host() {
    let allowing = |entry: &str| UpstreamConfig {
        allowed_hosts: vec![entry.to_string()],
        ..Default::default()
    };
    for (entry, url) in [
        ("::1", "http://[::1]:9/"),
        ("[::1]", "http://[::1]:9/"),
        ("api.example.com", "https://api.example.com./x"),
        ("API.example.com.", "https://api.example.com/x"),
        ("10.0.0.1", "http://[::ffff:10.0.0.1]/"),
    ] {
        assert_eq!(
            validate_upstream_ssrf(url, &allowing(entry)),
            Ok(()),
            "{entry} should allow {url}"
        );
    }
    assert_eq!(
        validate_upstream_ssrf("https://api.example.com.evil/", &allowing("api.example.com")),
        Err("host not in allowlist")
    );
    assert_eq!(
        validate_upstream_ssrf("http://[::2]/", &allowing("::1")),
        Err("host not in allowlist")
    );
}

#[test]
fn resolver_error_explains_the_block() {
    assert_eq!(
        NonPublicAddressError.to_string(),
        "host resolves only to non-public addresses"
    );
}

#[test]
fn denied_hosts_win_over_allowed_hosts() {
    let cfg = UpstreamConfig {
        allowed_hosts: vec!["api.example.com".into(), "other.example.com".into()],
        denied_hosts: vec!["api.example.com".into()],
        ..Default::default()
    };
    assert_eq!(
        validate_upstream_ssrf("https://api.example.com/", &cfg),
        Err("host explicitly denied")
    );
    assert_eq!(validate_upstream_ssrf("https://other.example.com/", &cfg), Ok(()));
}

#[test]
fn unusable_list_entries_fail_closed() {
    // from_file rejects these; a config built in code must not fail open either.
    let denying = UpstreamConfig {
        denied_hosts: vec!["169.254.169.254:80".into()],
        ..private_allowed()
    };
    assert_eq!(
        validate_upstream_ssrf("http://169.254.169.254/", &denying),
        Err("invalid denied_hosts entry")
    );
    assert_eq!(
        validate_upstream_ssrf("http://example.com/", &denying),
        Err("invalid denied_hosts entry")
    );

    let allowing = UpstreamConfig {
        allowed_hosts: vec!["example.com:443".into()],
        ..Default::default()
    };
    assert_eq!(
        validate_upstream_ssrf("https://example.com/", &allowing),
        Err("host not in allowlist")
    );
}
