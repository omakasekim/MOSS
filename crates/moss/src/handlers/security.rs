//! Which clients may use the protocols that reach beyond their own windows.
//!
//! A sandbox such as Flatpak connects its programs through a security context. Those do not
//! get to draw over everything, lock the screen, or read and fake keys.

use crate::handlers::wayland::WaylandState;
use smithay::{
    delegate_security_context,
    reexports::wayland_server::{
        backend::{ClientData, ClientId, DisconnectReason},
        Client,
    },
    wayland::{
        compositor::CompositorClientState,
        security_context::{
            SecurityContext, SecurityContextHandler, SecurityContextListenerSource,
        },
    },
};
use std::{os::unix::net::UnixStream, sync::Arc};

#[derive(Default)]
pub struct ClientState {
    pub compositor_state: CompositorClientState,
    /// Set for programs in a sandbox.
    pub sandboxed: bool,
}

impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
}

pub fn is_trusted(client: &Client) -> bool {
    client
        .get_data::<ClientState>()
        .is_some_and(|data| !data.sandboxed)
}

impl WaylandState {
    pub fn insert_client(&mut self, stream: UnixStream, sandboxed: bool) -> Option<Client> {
        let data = Arc::new(ClientState {
            sandboxed,
            ..ClientState::default()
        });
        match self.display_handle.insert_client(stream, data) {
            Ok(client) => Some(client),
            Err(error) => {
                eprintln!("moss: failed to register Wayland client: {error}");
                None
            }
        }
    }
}

impl SecurityContextHandler for WaylandState {
    fn context_created(
        &mut self,
        source: SecurityContextListenerSource,
        _context: SecurityContext,
    ) {
        let inserted = self.loop_handle.insert_source(source, |stream, _, state| {
            state.insert_client(stream, true);
        });
        if let Err(error) = inserted {
            eprintln!("moss: could not open a socket for a sandbox: {error}");
        }
    }
}

delegate_security_context!(WaylandState);
