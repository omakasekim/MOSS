//! Wayland protocol handler modules are added alongside the Smithay display
//! state. The initial compositor skeleton will cover xdg-shell, shm, seat,
//! output, and wlr-layer-shell.

#[cfg(all(target_os = "linux", feature = "smithay-backend"))]
pub mod wayland;
