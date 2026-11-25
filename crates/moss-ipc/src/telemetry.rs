use crate::PrivacyStatus;
use serde::{Deserialize, Serialize};
use std::io;

pub const STATUS_FEED_SCHEMA_VERSION: u8 = 1;
pub const MAX_STATUS_FEED_BYTES: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StatusProvider {
    Proxy,
    Tor,
    Mesh,
    Radio,
    Yggdrasil,
    Cjdns,
    Bird2,
    Wireguard,
    Netsukuku,
    Rnsd,
    Rnode,
}

impl StatusProvider {
    pub fn summary_field(self) -> &'static str {
        match self {
            Self::Proxy => "proxy",
            Self::Tor => "tor",
            Self::Mesh
            | Self::Yggdrasil
            | Self::Cjdns
            | Self::Bird2
            | Self::Wireguard
            | Self::Netsukuku => "mesh",
            Self::Radio | Self::Rnsd | Self::Rnode => "radio",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderHealth {
    Up,
    Down,
    Unknown,
}

impl ProviderHealth {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Up => "up",
            Self::Down => "down",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderStatusFeed {
    pub schema_version: u8,
    pub provider: StatusProvider,
    pub status: ProviderHealth,
}

impl ProviderStatusFeed {
    pub fn new(provider: StatusProvider, status: ProviderHealth) -> Self {
        Self {
            schema_version: STATUS_FEED_SCHEMA_VERSION,
            provider,
            status,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PrivacyStatusFeed {
    pub schema_version: u8,
    pub status: PrivacyStatus,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPrivacyStatusFeed {
    schema_version: u8,
    status: RawPrivacyStatus,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPrivacyStatus {
    network: String,
    proxy: String,
    tor: String,
    mesh: String,
    radio: String,
    kill_switch: String,
}

impl<'de> Deserialize<'de> for PrivacyStatusFeed {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = RawPrivacyStatusFeed::deserialize(deserializer)?;
        Ok(Self {
            schema_version: raw.schema_version,
            status: PrivacyStatus {
                network: raw.status.network,
                proxy: raw.status.proxy,
                tor: raw.status.tor,
                mesh: raw.status.mesh,
                radio: raw.status.radio,
                kill_switch: raw.status.kill_switch,
            },
        })
    }
}

impl PrivacyStatusFeed {
    pub fn new(status: PrivacyStatus) -> Self {
        Self {
            schema_version: STATUS_FEED_SCHEMA_VERSION,
            status,
        }
    }
}

#[derive(Debug)]
pub enum StatusFeedError {
    TooLarge,
    InvalidJson(serde_json::Error),
    UnsupportedVersion(u8),
    InvalidStatus,
}

impl std::fmt::Display for StatusFeedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLarge => write!(f, "status feed exceeds {MAX_STATUS_FEED_BYTES} bytes"),
            Self::InvalidJson(error) => write!(f, "invalid status feed JSON: {error}"),
            Self::UnsupportedVersion(version) => {
                write!(f, "unsupported status feed schema version {version}")
            }
            Self::InvalidStatus => write!(f, "status feed contains a non-allowlisted state"),
        }
    }
}

impl std::error::Error for StatusFeedError {}

pub fn parse_provider_status_feed(bytes: &[u8]) -> Result<ProviderStatusFeed, StatusFeedError> {
    check_size(bytes)?;
    let feed: ProviderStatusFeed =
        serde_json::from_slice(bytes).map_err(StatusFeedError::InvalidJson)?;
    if feed.schema_version != STATUS_FEED_SCHEMA_VERSION {
        return Err(StatusFeedError::UnsupportedVersion(feed.schema_version));
    }
    Ok(feed)
}

pub fn encode_provider_status_feed(feed: &ProviderStatusFeed) -> Result<Vec<u8>, StatusFeedError> {
    if feed.schema_version != STATUS_FEED_SCHEMA_VERSION {
        return Err(StatusFeedError::UnsupportedVersion(feed.schema_version));
    }
    let mut bytes = serde_json::to_vec(feed).map_err(StatusFeedError::InvalidJson)?;
    bytes.push(b'\n');
    check_size(&bytes)?;
    Ok(bytes)
}

pub fn parse_privacy_status_feed(bytes: &[u8]) -> Result<PrivacyStatusFeed, StatusFeedError> {
    check_size(bytes)?;
    let feed: PrivacyStatusFeed =
        serde_json::from_slice(bytes).map_err(StatusFeedError::InvalidJson)?;
    if feed.schema_version != STATUS_FEED_SCHEMA_VERSION {
        return Err(StatusFeedError::UnsupportedVersion(feed.schema_version));
    }
    if !is_allowlisted_status(&feed.status) {
        return Err(StatusFeedError::InvalidStatus);
    }
    Ok(feed)
}

pub fn encode_privacy_status_feed(feed: &PrivacyStatusFeed) -> Result<Vec<u8>, StatusFeedError> {
    if feed.schema_version != STATUS_FEED_SCHEMA_VERSION {
        return Err(StatusFeedError::UnsupportedVersion(feed.schema_version));
    }
    if !is_allowlisted_status(&feed.status) {
        return Err(StatusFeedError::InvalidStatus);
    }
    let mut bytes = serde_json::to_vec(feed).map_err(StatusFeedError::InvalidJson)?;
    bytes.push(b'\n');
    check_size(&bytes)?;
    Ok(bytes)
}

pub fn write_provider_status_feed<W: io::Write>(
    writer: &mut W,
    feed: &ProviderStatusFeed,
) -> Result<(), WriteFeedError> {
    let bytes = encode_provider_status_feed(feed).map_err(WriteFeedError::Schema)?;
    writer.write_all(&bytes).map_err(WriteFeedError::Io)
}

pub fn write_privacy_status_feed<W: io::Write>(
    writer: &mut W,
    feed: &PrivacyStatusFeed,
) -> Result<(), WriteFeedError> {
    let bytes = encode_privacy_status_feed(feed).map_err(WriteFeedError::Schema)?;
    writer.write_all(&bytes).map_err(WriteFeedError::Io)
}

#[derive(Debug)]
pub enum WriteFeedError {
    Schema(StatusFeedError),
    Io(io::Error),
}

impl std::fmt::Display for WriteFeedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Schema(error) => error.fmt(f),
            Self::Io(error) => write!(f, "could not write status feed: {error}"),
        }
    }
}

impl std::error::Error for WriteFeedError {}

fn check_size(bytes: &[u8]) -> Result<(), StatusFeedError> {
    if bytes.len() > MAX_STATUS_FEED_BYTES {
        Err(StatusFeedError::TooLarge)
    } else {
        Ok(())
    }
}

fn is_allowlisted_status(status: &PrivacyStatus) -> bool {
    matches!(status.network.as_str(), "online" | "offline" | "unknown")
        && matches!(status.proxy.as_str(), "up" | "down" | "unknown")
        && matches!(status.tor.as_str(), "up" | "down" | "unknown")
        && matches!(status.mesh.as_str(), "up" | "down" | "unknown")
        && matches!(status.radio.as_str(), "up" | "down" | "unknown")
        && matches!(status.kill_switch.as_str(), "on" | "off" | "unknown")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_feeds_round_trip_for_every_supported_service() {
        let cases = [
            ("proxy", StatusProvider::Proxy),
            ("tor", StatusProvider::Tor),
            ("mesh", StatusProvider::Mesh),
            ("radio", StatusProvider::Radio),
            ("yggdrasil", StatusProvider::Yggdrasil),
            ("cjdns", StatusProvider::Cjdns),
            ("bird2", StatusProvider::Bird2),
            ("wireguard", StatusProvider::Wireguard),
            ("netsukuku", StatusProvider::Netsukuku),
            ("rnsd", StatusProvider::Rnsd),
            ("rnode", StatusProvider::Rnode),
        ];
        for (name, provider) in cases {
            let feed = ProviderStatusFeed::new(provider, ProviderHealth::Up);
            let encoded = encode_provider_status_feed(&feed).unwrap();
            assert!(std::str::from_utf8(&encoded).unwrap().ends_with('\n'));
            assert_eq!(parse_provider_status_feed(&encoded).unwrap(), feed);
            assert!(std::str::from_utf8(&encoded).unwrap().contains(name));
        }
    }

    #[test]
    fn privacy_feed_writer_uses_canonical_schema_and_reader_validates_values() {
        let feed = PrivacyStatusFeed::new(PrivacyStatus {
            network: "online".into(),
            proxy: "up".into(),
            tor: "down".into(),
            mesh: "unknown".into(),
            radio: "up".into(),
            kill_switch: "on".into(),
        });
        let mut encoded = Vec::new();
        write_privacy_status_feed(&mut encoded, &feed).unwrap();
        assert_eq!(parse_privacy_status_feed(&encoded).unwrap(), feed);
        assert!(parse_privacy_status_feed(
            br#"{"schema_version":1,"status":{"network":"online","proxy":"metadata","tor":"unknown","mesh":"unknown","radio":"unknown","kill_switch":"unknown"}}"#
        )
        .is_err());
        assert!(parse_privacy_status_feed(
            br#"{"schema_version":1,"status":{"network":"online"}}"#
        )
        .is_err());
    }

    #[test]
    fn provider_feed_rejects_unknown_fields_wrong_version_and_oversized_input() {
        assert!(parse_provider_status_feed(
            br#"{"schema_version":1,"provider":"tor","status":"up","server":"private"}"#
        )
        .is_err());
        assert!(matches!(
            parse_provider_status_feed(br#"{"schema_version":9,"provider":"tor","status":"up"}"#),
            Err(StatusFeedError::UnsupportedVersion(9))
        ));
        assert!(matches!(
            parse_provider_status_feed(&vec![b'x'; MAX_STATUS_FEED_BYTES + 1]),
            Err(StatusFeedError::TooLarge)
        ));
    }
}
