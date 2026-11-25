#[cfg(any(target_os = "linux", test))]
mod display;
#[cfg(any(target_os = "linux", test))]
mod metrics;
#[cfg(target_os = "linux")]
mod wayland;

use moss_ipc::{
    read_frame, socket_path, write_frame, PrivacyStatus, Query, Reply, Request, RequestFrame,
    ResponseFrame, PROTOCOL_VERSION,
};
use std::error::Error;
use std::io::BufReader;
use std::os::unix::net::UnixStream;
use std::time::Duration;

fn main() {
    if let Err(error) = run() {
        eprintln!("moss-hud: {error}");
        std::process::exit(2);
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args().skip(1);
    match (args.next().as_deref(), args.next()) {
        (Some("--privacy-status"), None) => print_privacy_status(),
        (Some("--help" | "-h"), None) => {
            println!("Usage: moss-hud [--privacy-status]\nRun the Wayland layer-shell status HUD, or print sanitized status for diagnostics.");
            Ok(())
        }
        (None, None) => run_hud(),
        _ => Err("usage: moss-hud [--privacy-status]".into()),
    }
}

#[cfg(target_os = "linux")]
fn run_hud() -> Result<(), Box<dyn Error>> {
    wayland::run()
}

#[cfg(not(target_os = "linux"))]
fn run_hud() -> Result<(), Box<dyn Error>> {
    Err("the layer-shell HUD requires Linux and a Wayland compositor".into())
}

fn print_privacy_status() -> Result<(), Box<dyn Error>> {
    let status = query_privacy_status()?;
    print_status(&status);
    Ok(())
}

fn query_privacy_status() -> Result<PrivacyStatus, Box<dyn Error>> {
    let path = socket_path();
    let mut stream = UnixStream::connect(&path)
        .map_err(|error| format!("cannot connect to {}: {error}", path.display()))?;
    stream.set_read_timeout(Some(Duration::from_millis(250)))?;
    stream.set_write_timeout(Some(Duration::from_millis(250)))?;
    write_frame(
        &mut stream,
        &RequestFrame::new(1, Request::Query(Query::GetPrivacyStatus)),
    )?;
    let mut reader = BufReader::new(stream);
    let response: ResponseFrame = read_frame(&mut reader)?.ok_or("compositor closed the socket")?;
    if response.version != PROTOCOL_VERSION || response.id != 1 {
        return Err("invalid MOSS IPC response".into());
    }
    match response.reply {
        Reply::Data(value) => {
            let status: PrivacyStatus = serde_json::from_value(value)?;
            Ok(sanitize_status(status))
        }
        Reply::Error { code, .. } => Err(format!("privacy status query failed ({code})").into()),
        _ => Err("unexpected MOSS IPC response".into()),
    }
}

fn sanitize_status(mut status: PrivacyStatus) -> PrivacyStatus {
    status.network = allowed(&status.network, &["online", "offline", "unknown"]).into();
    status.proxy = allowed(&status.proxy, &["up", "down", "unknown"]).into();
    status.tor = allowed(&status.tor, &["up", "down", "unknown"]).into();
    status.mesh = allowed(&status.mesh, &["up", "down", "unknown"]).into();
    status.radio = allowed(&status.radio, &["up", "down", "unknown"]).into();
    status.kill_switch = allowed(&status.kill_switch, &["on", "off", "unknown"]).into();
    status
}

fn print_status(status: &PrivacyStatus) {
    let status = sanitize_status(status.clone());
    println!(
        "network={} proxy={} tor={} mesh={} radio={} kill_switch={}",
        status.network, status.proxy, status.tor, status.mesh, status.radio, status.kill_switch
    );
}

#[cfg(target_os = "linux")]
fn read_privacy_status_or_unknown() -> PrivacyStatus {
    query_privacy_status().unwrap_or_default()
}

fn allowed<'a>(value: &'a str, choices: &[&str]) -> &'a str {
    if choices.contains(&value) {
        value
    } else {
        "unknown"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_display_downgrades_unrecognized_provider_values() {
        assert_eq!(allowed("up", &["up", "down", "unknown"]), "up");
        assert_eq!(
            allowed("server=example", &["up", "down", "unknown"]),
            "unknown"
        );
    }

    #[test]
    fn sanitizing_status_removes_unrecognized_values_before_rendering() {
        let status = sanitize_status(PrivacyStatus {
            network: "online".into(),
            proxy: "server.example".into(),
            tor: "up".into(),
            mesh: "peer-key".into(),
            radio: "down".into(),
            kill_switch: "enabled".into(),
        });
        assert_eq!(status.network, "online");
        assert_eq!(status.proxy, "unknown");
        assert_eq!(status.mesh, "unknown");
        assert!(
            !display::format_status(&status, metrics::SystemMetrics::unknown()).contains("EXAMPLE")
        );
        assert!(
            !display::format_status(&status, metrics::SystemMetrics::unknown()).contains("PEER")
        );
    }
}
