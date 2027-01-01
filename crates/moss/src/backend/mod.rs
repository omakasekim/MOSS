use std::error::Error;

#[cfg(all(target_os = "linux", feature = "smithay-backend"))]
pub fn run_gui(config: &crate::config::Config) -> Result<(), Box<dyn Error>> {
    let chosen = match config.general.backend.as_str() {
        "auto" => suitable(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty())),
        chosen => chosen,
    };
    match chosen {
        "nested" | "winit" => nested::run(config),
        #[cfg(feature = "drm-backend")]
        "drm" => drm::run(config),
        #[cfg(not(feature = "drm-backend"))]
        "drm" => Err(
            "the DRM backend was not enabled at build time; rebuild with --features drm-backend"
                .into(),
        ),
        other => Err(format!("unknown GUI backend '{other}'; use auto, nested, or drm").into()),
    }
}

/// A window within another desktop, or the screens themselves where there is none.
#[cfg(all(target_os = "linux", feature = "smithay-backend"))]
fn suitable(is_set: impl Fn(&str) -> bool) -> &'static str {
    let desktop = ["WAYLAND_DISPLAY", "WAYLAND_SOCKET", "DISPLAY"];
    if desktop.into_iter().any(is_set) {
        "nested"
    } else {
        "drm"
    }
}

#[cfg(not(all(target_os = "linux", feature = "smithay-backend")))]
pub fn run_gui(_config: &crate::config::Config) -> Result<(), Box<dyn Error>> {
    Err("the Smithay GUI backend is not available for this target or build feature".into())
}

#[cfg(all(target_os = "linux", feature = "smithay-backend"))]
mod nested;

#[cfg(all(target_os = "linux", feature = "smithay-backend"))]
pub mod session;

#[cfg(all(target_os = "linux", feature = "drm-backend"))]
mod devices;

#[cfg(all(target_os = "linux", feature = "drm-backend"))]
mod drm;

#[cfg(all(target_os = "linux", feature = "drm-backend"))]
mod monitors;

#[cfg(all(test, target_os = "linux", feature = "smithay-backend"))]
mod tests {
    use super::*;

    #[test]
    fn the_backend_follows_from_where_it_is_started() {
        assert_eq!(suitable(|name| name == "DISPLAY"), "nested");
        assert_eq!(suitable(|name| name == "WAYLAND_DISPLAY"), "nested");
        assert_eq!(suitable(|_| false), "drm");
    }
}
