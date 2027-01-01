//! What the compositor does for Wayland clients, protocol by protocol.

#[cfg(all(target_os = "linux", feature = "smithay-backend"))]
mod layers;
#[cfg(all(target_os = "linux", feature = "smithay-backend"))]
pub mod lock;
#[cfg(all(target_os = "linux", feature = "smithay-backend"))]
mod popups;
#[cfg(all(target_os = "linux", feature = "smithay-backend"))]
mod seat;
#[cfg(all(target_os = "linux", feature = "smithay-backend"))]
mod security;
#[cfg(all(target_os = "linux", feature = "smithay-backend"))]
mod shell;
#[cfg(all(target_os = "linux", feature = "smithay-backend"))]
pub mod wayland;

#[cfg(all(test, target_os = "linux", feature = "smithay-backend"))]
mod tests;
