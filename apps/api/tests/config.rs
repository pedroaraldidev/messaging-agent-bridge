use messaging_agent_bridge::infra::config::{Config, Mode};

#[test]
fn parses_modes_from_outside_the_crate() {
    assert_eq!(Config::parse(None).unwrap().mode, Mode::Http);
    assert_eq!(Config::parse(Some("worker")).unwrap().mode, Mode::Worker);
    assert_eq!(Config::parse(Some("cli")).unwrap().mode, Mode::Cli);
    assert!(Config::parse(Some("gui")).is_err());
}

#[test]
fn send_interval_accepts_zero_and_rejects_garbage() {
    use messaging_agent_bridge::infra::config::parse_seconds;
    assert_eq!(parse_seconds("SEND_INTERVAL_SECS", "0").unwrap(), 0);
    assert_eq!(parse_seconds("SEND_INTERVAL_SECS", " 30 ").unwrap(), 30);
    assert!(parse_seconds("SEND_INTERVAL_SECS", "-1").is_err());
    assert!(parse_seconds("SEND_INTERVAL_SECS", "abc").is_err());
    assert!(parse_seconds("SEND_INTERVAL_SECS", "999999").is_err());
}

#[test]
fn default_send_interval_is_20_to_40_seconds() {
    let config = Config::parse(None).unwrap();
    assert_eq!(config.send_pacing.min.as_secs(), 20);
    assert_eq!(config.send_pacing.jitter.as_secs(), 20);
}
