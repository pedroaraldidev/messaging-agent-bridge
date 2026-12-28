use messaging_agent_bridge::infra::config::{Config, Mode};

#[test]
fn parses_modes_from_outside_the_crate() {
    assert_eq!(Config::parse(None).unwrap().mode, Mode::Http);
    assert_eq!(Config::parse(Some("worker")).unwrap().mode, Mode::Worker);
    assert_eq!(Config::parse(Some("cli")).unwrap().mode, Mode::Cli);
    assert!(Config::parse(Some("gui")).is_err());
}
