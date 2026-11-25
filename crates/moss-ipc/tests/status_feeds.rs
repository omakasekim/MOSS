use moss_ipc::{
    encode_provider_status_feed, parse_privacy_status_feed, parse_provider_status_feed,
    write_privacy_status_feed, PrivacyStatus, PrivacyStatusFeed, ProviderHealth,
    ProviderStatusFeed, StatusProvider,
};

const PROVIDER_FIXTURES: &str = include_str!("fixtures/provider_status.jsonl");
const PRIVACY_FIXTURE: &[u8] = include_bytes!("fixtures/privacy_status.json");

#[test]
fn provider_service_fixtures_validate_schema_identity_and_canonical_encoding() {
    let expected = [
        (StatusProvider::Proxy, ProviderHealth::Up),
        (StatusProvider::Tor, ProviderHealth::Up),
        (StatusProvider::Mesh, ProviderHealth::Unknown),
        (StatusProvider::Radio, ProviderHealth::Down),
        (StatusProvider::Yggdrasil, ProviderHealth::Up),
        (StatusProvider::Cjdns, ProviderHealth::Down),
        (StatusProvider::Bird2, ProviderHealth::Up),
        (StatusProvider::Wireguard, ProviderHealth::Up),
        (StatusProvider::Netsukuku, ProviderHealth::Unknown),
        (StatusProvider::Rnsd, ProviderHealth::Up),
        (StatusProvider::Rnode, ProviderHealth::Down),
    ];
    let fixtures = PROVIDER_FIXTURES.lines().collect::<Vec<_>>();
    assert_eq!(fixtures.len(), expected.len());
    for (line, (provider, health)) in fixtures.into_iter().zip(expected) {
        let feed = parse_provider_status_feed(line.as_bytes()).unwrap();
        assert_eq!(feed, ProviderStatusFeed::new(provider, health));
        assert_eq!(
            encode_provider_status_feed(&feed).unwrap(),
            format!("{line}\n").as_bytes()
        );
    }
}

#[test]
fn privacy_fixture_parses_and_writer_round_trips_exact_sanitized_schema() {
    let fixture = parse_privacy_status_feed(PRIVACY_FIXTURE).unwrap();
    assert_eq!(fixture.status.network, "online");
    assert_eq!(fixture.status.proxy, "up");
    assert_eq!(fixture.status.tor, "down");
    assert_eq!(fixture.status.kill_switch, "on");
    let mut written = Vec::new();
    write_privacy_status_feed(&mut written, &fixture).unwrap();
    assert_eq!(parse_privacy_status_feed(&written).unwrap(), fixture);
}

#[test]
fn malformed_or_private_schema_variants_are_rejected() {
    assert!(parse_provider_status_feed(
        br#"{"schema_version":1,"provider":"tor","provider":"proxy","status":"up"}"#
    )
    .is_err());
    assert!(parse_provider_status_feed(
        br#"{"schema_version":1,"provider":"tor","status":"up","endpoint":"secret.invalid"}"#
    )
    .is_err());
    assert!(parse_privacy_status_feed(
        br#"{"schema_version":1,"status":{"network":"online","proxy":"up","tor":"up","mesh":"up","radio":"up","kill_switch":"on","ssid":"private"}}"#
    )
    .is_err());
    assert!(parse_privacy_status_feed(
        br#"{"schema_version":1,"status":{"network":"online","proxy":"up","proxy":"down","tor":"up","mesh":"up","radio":"up","kill_switch":"on"}}"#
    )
    .is_err());
    let invalid = PrivacyStatusFeed::new(PrivacyStatus {
        proxy: "https://endpoint.invalid".into(),
        ..PrivacyStatus::default()
    });
    let mut output = Vec::new();
    assert!(write_privacy_status_feed(&mut output, &invalid).is_err());
    assert!(output.is_empty());
}
