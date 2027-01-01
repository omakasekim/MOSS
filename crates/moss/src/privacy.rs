//! The sanitized privacy status: coarse, allowlisted states read from trusted files. Whatever
//! is missing, malformed, oversized, or writable by others counts as `unknown`.

use std::fs::OpenOptions;
use std::io::Read;
#[cfg(target_os = "linux")]
use std::os::unix::fs::MetadataExt;
use std::os::unix::fs::OpenOptionsExt;
#[cfg(not(target_os = "linux"))]
use std::os::unix::fs::PermissionsExt;

const PRIVACY_STATUS_MAX_BYTES: u64 = 512;

pub fn read_privacy_status() -> moss_ipc::PrivacyStatus {
    let path = std::env::var_os("MOSS_PRIVACY_STATUS_FILE")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| "/run/moss/privacy-status".into());
    let mut status = read_privacy_status_file(&path);
    for (env_name, field) in [
        ("MOSS_NETWORK_STATUS_FILE", "network"),
        ("MOSS_KILL_SWITCH_STATUS_FILE", "kill_switch"),
    ] {
        if let Some(provider_path) = std::env::var_os(env_name) {
            let provider = read_privacy_status_file(&std::path::PathBuf::from(provider_path));
            match field {
                "network" => status.network = provider.network,
                "kill_switch" => status.kill_switch = provider.kill_switch,
                _ => unreachable!("the provider field table is fixed"),
            }
        }
    }

    let providers = [
        ("MOSS_PROXY_STATUS_FILE", moss_ipc::StatusProvider::Proxy),
        ("MOSS_TOR_STATUS_FILE", moss_ipc::StatusProvider::Tor),
        ("MOSS_MESH_STATUS_FILE", moss_ipc::StatusProvider::Mesh),
        ("MOSS_RADIO_STATUS_FILE", moss_ipc::StatusProvider::Radio),
        (
            "MOSS_YGGDRASIL_STATUS_FILE",
            moss_ipc::StatusProvider::Yggdrasil,
        ),
        ("MOSS_CJDNS_STATUS_FILE", moss_ipc::StatusProvider::Cjdns),
        ("MOSS_BIRD2_STATUS_FILE", moss_ipc::StatusProvider::Bird2),
        (
            "MOSS_WIREGUARD_STATUS_FILE",
            moss_ipc::StatusProvider::Wireguard,
        ),
        (
            "MOSS_NETSUKUKU_STATUS_FILE",
            moss_ipc::StatusProvider::Netsukuku,
        ),
        ("MOSS_RNSD_STATUS_FILE", moss_ipc::StatusProvider::Rnsd),
        ("MOSS_RNODE_STATUS_FILE", moss_ipc::StatusProvider::Rnode),
    ];
    let mut mesh_states = Vec::new();
    let mut radio_states = Vec::new();
    for (env_name, expected_provider) in providers {
        let Some(path) = std::env::var_os(env_name) else {
            continue;
        };
        let state = read_provider_status_file(&std::path::PathBuf::from(path), expected_provider);
        match expected_provider.summary_field() {
            "proxy" => status.proxy = state.as_str().into(),
            "tor" => status.tor = state.as_str().into(),
            "mesh" => mesh_states.push(state),
            "radio" => radio_states.push(state),
            _ => unreachable!("all provider groups are fixed"),
        }
    }
    if !mesh_states.is_empty() {
        status.mesh = summarize_provider_states(&mesh_states).as_str().into();
    }
    if !radio_states.is_empty() {
        status.radio = summarize_provider_states(&radio_states).as_str().into();
    }
    status
}

fn read_privacy_status_file(path: &std::path::Path) -> moss_ipc::PrivacyStatus {
    read_trusted_status_file(path)
        .map(|bytes| parse_privacy_status_bytes(&bytes))
        .unwrap_or_default()
}

fn read_provider_status_file(
    path: &std::path::Path,
    expected_provider: moss_ipc::StatusProvider,
) -> moss_ipc::ProviderHealth {
    let Some(bytes) = read_trusted_status_file(path) else {
        return moss_ipc::ProviderHealth::Unknown;
    };
    match moss_ipc::parse_provider_status_feed(&bytes) {
        Ok(feed) if feed.provider == expected_provider => feed.status,
        _ => moss_ipc::ProviderHealth::Unknown,
    }
}

fn read_trusted_status_file(path: &std::path::Path) -> Option<Vec<u8>> {
    let mut options = OpenOptions::new();
    options
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let file = options.open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.file_type().is_file() || !trusted_privacy_status_file(&metadata) {
        return None;
    }
    let mut bytes = Vec::new();
    if file
        .take(PRIVACY_STATUS_MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .is_err()
        || bytes.len() as u64 > PRIVACY_STATUS_MAX_BYTES
    {
        return None;
    }
    Some(bytes)
}

fn parse_privacy_status_bytes(bytes: &[u8]) -> moss_ipc::PrivacyStatus {
    if bytes.len() as u64 > PRIVACY_STATUS_MAX_BYTES {
        return moss_ipc::PrivacyStatus::default();
    }
    if let Ok(feed) = moss_ipc::parse_privacy_status_feed(bytes) {
        return feed.status;
    }
    let Ok(text) = std::str::from_utf8(bytes) else {
        return moss_ipc::PrivacyStatus::default();
    };
    parse_privacy_status(text)
}

#[cfg(target_os = "linux")]
fn trusted_privacy_status_file(metadata: &std::fs::Metadata) -> bool {
    metadata.uid() == 0 && status_file_mode_is_safe(metadata.mode())
}

#[cfg(not(target_os = "linux"))]
fn trusted_privacy_status_file(metadata: &std::fs::Metadata) -> bool {
    status_file_mode_is_safe(metadata.permissions().mode())
}

fn status_file_mode_is_safe(mode: u32) -> bool {
    mode & 0o022 == 0
}

fn summarize_provider_states(states: &[moss_ipc::ProviderHealth]) -> moss_ipc::ProviderHealth {
    if states.contains(&moss_ipc::ProviderHealth::Up) {
        moss_ipc::ProviderHealth::Up
    } else if states.contains(&moss_ipc::ProviderHealth::Down) {
        moss_ipc::ProviderHealth::Down
    } else {
        moss_ipc::ProviderHealth::Unknown
    }
}

fn parse_privacy_status(text: &str) -> moss_ipc::PrivacyStatus {
    let mut status = moss_ipc::PrivacyStatus::default();
    let mut seen = std::collections::BTreeSet::new();
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if !seen.insert(key) {
            set_privacy_field(&mut status, key, "unknown");
            continue;
        }
        set_privacy_field(&mut status, key, value);
    }
    status
}

fn set_privacy_field(status: &mut moss_ipc::PrivacyStatus, key: &str, value: &str) {
    match key {
        "network" => {
            status.network = if matches!(value, "online" | "offline" | "unknown") {
                value
            } else {
                "unknown"
            }
            .into();
        }
        "proxy" => {
            status.proxy = if matches!(value, "up" | "down" | "unknown") {
                value
            } else {
                "unknown"
            }
            .into();
        }
        "tor" => {
            status.tor = if matches!(value, "up" | "down" | "unknown") {
                value
            } else {
                "unknown"
            }
            .into();
        }
        "mesh" => {
            status.mesh = if matches!(value, "up" | "down" | "unknown") {
                value
            } else {
                "unknown"
            }
            .into();
        }
        "radio" => {
            status.radio = if matches!(value, "up" | "down" | "unknown") {
                value
            } else {
                "unknown"
            }
            .into();
        }
        "kill_switch" => {
            status.kill_switch = if matches!(value, "on" | "off" | "unknown") {
                value
            } else {
                "unknown"
            }
            .into();
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;

    fn temp_status_path(suffix: &str) -> std::path::PathBuf {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "moss-status-{}-{nonce}-{suffix}",
            std::process::id()
        ))
    }

    #[test]
    fn privacy_status_parser_only_returns_allowlisted_coarse_values() {
        let status = parse_privacy_status(
            "network=online\nproxy=up\ntor=down\nmesh=up\nradio=down\nkill_switch=on\ndestination=secret.example\nssid=private-net\npeer_key=hidden\n",
        );
        assert_eq!(status.network, "online");
        assert_eq!(status.proxy, "up");
        assert_eq!(status.tor, "down");
        assert_eq!(status.mesh, "up");
        assert_eq!(status.radio, "down");
        assert_eq!(status.kill_switch, "on");
        let encoded = serde_json::to_string(&status).unwrap();
        assert!(!encoded.contains("destination"));
        assert!(!encoded.contains("secret.example"));
        assert!(!encoded.contains("ssid"));
        assert!(!encoded.contains("hidden"));
    }

    #[test]
    fn privacy_status_parser_defaults_bad_and_duplicate_values_to_unknown() {
        let status = parse_privacy_status(
            "network=online\nnetwork=offline\nproxy=connected\nkill_switch=on\nmalformed\n",
        );
        assert_eq!(status.network, "unknown");
        assert_eq!(status.proxy, "unknown");
        assert_eq!(status.kill_switch, "on");
    }

    #[test]
    fn canonical_privacy_feed_is_validated_and_legacy_key_value_stays_supported() {
        let feed = moss_ipc::PrivacyStatusFeed::new(moss_ipc::PrivacyStatus {
            network: "online".into(),
            proxy: "up".into(),
            tor: "down".into(),
            mesh: "unknown".into(),
            radio: "up".into(),
            kill_switch: "on".into(),
        });
        let bytes = moss_ipc::encode_privacy_status_feed(&feed).unwrap();
        assert_eq!(parse_privacy_status_bytes(&bytes), feed.status);
        assert_eq!(
            parse_privacy_status_bytes(b"network=offline\nproxy=down\n"),
            moss_ipc::PrivacyStatus {
                network: "offline".into(),
                proxy: "down".into(),
                ..Default::default()
            }
        );
    }

    #[test]
    fn privacy_status_byte_reader_rejects_invalid_utf8_and_oversized_input() {
        assert_eq!(
            parse_privacy_status_bytes(&[0xff, 0xfe]),
            moss_ipc::PrivacyStatus::default()
        );
        assert_eq!(
            parse_privacy_status_bytes(&vec![b'x'; PRIVACY_STATUS_MAX_BYTES as usize + 1]),
            moss_ipc::PrivacyStatus::default()
        );
    }

    #[test]
    fn privacy_status_file_reader_rejects_symlinks() {
        let target = temp_status_path("target");
        let link = temp_status_path("link");
        std::fs::write(&target, b"network=online\nproxy=up\nkill_switch=on\n").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert_eq!(
            read_privacy_status_file(&link),
            moss_ipc::PrivacyStatus::default()
        );
        std::fs::remove_file(link).unwrap();
        std::fs::remove_file(target).unwrap();
    }

    #[test]
    fn privacy_status_file_reader_rejects_unix_socket_files() {
        let path = temp_status_path("socket");
        let listener = UnixListener::bind(&path).unwrap();
        assert_eq!(
            read_privacy_status_file(&path),
            moss_ipc::PrivacyStatus::default()
        );
        drop(listener);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn provider_file_reader_validates_provider_identity_and_schema() {
        let path = temp_status_path("provider");
        let feed = moss_ipc::ProviderStatusFeed::new(
            moss_ipc::StatusProvider::Yggdrasil,
            moss_ipc::ProviderHealth::Up,
        );
        std::fs::write(&path, moss_ipc::encode_provider_status_feed(&feed).unwrap()).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let metadata = std::fs::metadata(&path).unwrap();
        let actual = read_provider_status_file(&path, moss_ipc::StatusProvider::Yggdrasil);
        let expected = if trusted_privacy_status_file(&metadata) {
            moss_ipc::ProviderHealth::Up
        } else {
            moss_ipc::ProviderHealth::Unknown
        };
        assert_eq!(actual, expected);
        assert_eq!(
            read_provider_status_file(&path, moss_ipc::StatusProvider::Cjdns),
            moss_ipc::ProviderHealth::Unknown
        );
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn mesh_and_radio_group_statuses_reduce_provider_health_without_metadata() {
        assert_eq!(
            summarize_provider_states(&[
                moss_ipc::ProviderHealth::Down,
                moss_ipc::ProviderHealth::Up,
            ]),
            moss_ipc::ProviderHealth::Up
        );
        assert_eq!(
            summarize_provider_states(&[
                moss_ipc::ProviderHealth::Down,
                moss_ipc::ProviderHealth::Unknown,
            ]),
            moss_ipc::ProviderHealth::Down
        );
        assert_eq!(
            summarize_provider_states(&[moss_ipc::ProviderHealth::Unknown]),
            moss_ipc::ProviderHealth::Unknown
        );
    }

    #[test]
    fn mode_policy_is_platform_agnostic_and_rejects_group_or_other_writes() {
        assert!(status_file_mode_is_safe(0o600));
        assert!(status_file_mode_is_safe(0o644));
        assert!(!status_file_mode_is_safe(0o664));
        assert!(!status_file_mode_is_safe(0o666));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_trust_policy_uses_actual_file_owner() {
        let path = temp_status_path("owner");
        std::fs::write(&path, b"network=online\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let metadata = std::fs::metadata(&path).unwrap();
        assert_eq!(trusted_privacy_status_file(&metadata), metadata.uid() == 0);
        std::fs::remove_file(path).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn privacy_status_file_reader_rejects_group_or_other_writable_files() {
        let path = temp_status_path("writable");
        std::fs::write(&path, b"network=online\nproxy=up\nkill_switch=on\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666)).unwrap();
        assert_eq!(
            read_privacy_status_file(&path),
            moss_ipc::PrivacyStatus::default()
        );
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn privacy_status_file_reader_obeys_trusted_file_policy() {
        let path = temp_status_path("regular");
        std::fs::write(&path, b"network=online\nproxy=up\nkill_switch=on\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let metadata = std::fs::metadata(&path).unwrap();
        let expected = if trusted_privacy_status_file(&metadata) {
            moss_ipc::PrivacyStatus {
                network: "online".into(),
                proxy: "up".into(),
                tor: "unknown".into(),
                mesh: "unknown".into(),
                radio: "unknown".into(),
                kill_switch: "on".into(),
            }
        } else {
            moss_ipc::PrivacyStatus::default()
        };
        assert_eq!(read_privacy_status_file(&path), expected);
        std::fs::remove_file(path).unwrap();
    }
}
