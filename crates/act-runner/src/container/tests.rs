//! Unit tests for container configuration and health-check parsing.

use super::options::parse_health_duration;

#[test]
fn parses_go_style_health_durations() {
    assert_eq!(
        parse_health_duration("5s", "--health-interval").unwrap(),
        5_000_000_000
    );
    assert_eq!(
        parse_health_duration("1m30s", "--health-interval").unwrap(),
        90_000_000_000
    );
    assert_eq!(
        parse_health_duration("500ms", "--health-timeout").unwrap(),
        500_000_000
    );
    assert_eq!(
        parse_health_duration("2", "--health-interval").unwrap(),
        2_000_000_000
    );
    assert!(parse_health_duration("bogus", "--health-interval").is_err());
}
