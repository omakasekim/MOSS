use std::error::Error;

#[cfg(all(target_os = "linux", feature = "smithay-backend"))]
pub fn run_gui(config: &crate::config::Config) -> Result<(), Box<dyn Error>> {
    match config.general.backend.as_str() {
        "nested" | "winit" => nested::run(config),
        #[cfg(feature = "drm-backend")]
        "drm" => drm::run(config),
        #[cfg(not(feature = "drm-backend"))]
        "drm" => Err(
            "the DRM backend was not enabled at build time; rebuild with --features drm-backend"
                .into(),
        ),
        other => Err(format!("unknown GUI backend '{other}'; use nested or drm").into()),
    }
}

#[cfg(not(all(target_os = "linux", feature = "smithay-backend")))]
pub fn run_gui(_config: &crate::config::Config) -> Result<(), Box<dyn Error>> {
    Err("the Smithay GUI backend is not available for this target or build feature".into())
}

#[cfg(all(target_os = "linux", feature = "smithay-backend"))]
mod nested;

#[cfg(all(target_os = "linux", feature = "drm-backend"))]
pub mod drm;
