use logprox::timefmt::rfc3339_utc;
use std::time::{Duration, UNIX_EPOCH};

fn at(secs: u64, millis: u64) -> String {
    rfc3339_utc(UNIX_EPOCH + Duration::from_secs(secs) + Duration::from_millis(millis))
}

#[test]
fn formats_known_instants() {
    // Expected values from `date -u -d @<secs> +%Y-%m-%dT%H:%M:%S`.
    assert_eq!(at(0, 0), "1970-01-01T00:00:00.000+00:00");
    assert_eq!(at(59, 999), "1970-01-01T00:00:59.999+00:00");
    assert_eq!(at(86_399, 1), "1970-01-01T23:59:59.001+00:00");
    assert_eq!(at(951_782_400, 0), "2000-02-29T00:00:00.000+00:00"); // leap day, 400-year rule
    assert_eq!(at(951_868_800, 0), "2000-03-01T00:00:00.000+00:00");
    assert_eq!(at(1_709_251_199, 0), "2024-02-29T23:59:59.000+00:00");
    assert_eq!(at(1_735_689_599, 0), "2024-12-31T23:59:59.000+00:00");
    assert_eq!(at(1_735_689_600, 0), "2025-01-01T00:00:00.000+00:00");
    assert_eq!(at(1_795_912_085, 123), "2026-11-29T00:28:05.123+00:00");
    assert_eq!(at(4_107_542_400, 0), "2100-03-01T00:00:00.000+00:00"); // 2100 is not a leap year
    assert_eq!(at(4_107_456_000, 0), "2100-02-28T00:00:00.000+00:00");
}

#[test]
fn sub_millisecond_part_is_truncated() {
    let t = UNIX_EPOCH + Duration::from_secs(1) + Duration::from_nanos(999_999);
    assert_eq!(rfc3339_utc(t), "1970-01-01T00:00:01.000+00:00");
}

#[test]
fn times_before_epoch_clamp_to_epoch() {
    assert_eq!(
        rfc3339_utc(UNIX_EPOCH - Duration::from_secs(10)),
        "1970-01-01T00:00:00.000+00:00"
    );
}
