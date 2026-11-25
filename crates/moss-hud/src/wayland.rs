use crate::{display, metrics};
use calloop::{
    timer::{TimeoutAction, Timer},
    EventLoop, LoopSignal,
};
use calloop_wayland_source::WaylandSource;
use moss_ipc::PrivacyStatus;
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
    delegate_compositor, delegate_layer, delegate_output, delegate_registry, delegate_seat,
    delegate_shm,
    output::{OutputHandler, OutputState},
    reexports::client::{
        protocol::{wl_output, wl_seat, wl_shm, wl_surface},
        Connection, QueueHandle,
    },
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{Capability, SeatHandler, SeatState},
    shell::{
        wlr_layer::{
            Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
            LayerSurfaceConfigure,
        },
        WaylandSurface,
    },
    shm::{slot::SlotPool, Shm, ShmHandler},
};
use std::{error::Error, time::Duration};
use wayland_client::globals::registry_queue_init;

const BAR_HEIGHT: u32 = 28;
const REFRESH_INTERVAL: Duration = Duration::from_secs(1);

pub fn run() -> Result<(), Box<dyn Error>> {
    let connection = Connection::connect_to_env()?;
    let (globals, event_queue) = registry_queue_init(&connection)?;
    let queue_handle = event_queue.handle();
    let compositor = CompositorState::bind(&globals, &queue_handle)?;
    let layer_shell = LayerShell::bind(&globals, &queue_handle)
        .map_err(|_| "Wayland compositor does not advertise wlr-layer-shell")?;
    let shm = Shm::bind(&globals, &queue_handle)?;
    let surface = compositor.create_surface(&queue_handle);
    let layer = layer_shell.create_layer_surface(
        &queue_handle,
        surface,
        Layer::Top,
        Some("moss-hud"),
        None,
    );
    layer.set_anchor(Anchor::TOP | Anchor::LEFT | Anchor::RIGHT);
    layer.set_size(0, BAR_HEIGHT);
    layer.set_exclusive_zone(BAR_HEIGHT as i32);
    layer.set_keyboard_interactivity(KeyboardInteractivity::None);
    layer.commit();

    let mut event_loop: EventLoop<Hud> = EventLoop::try_new()?;
    let stop_handle = event_loop.get_signal();
    let pool = SlotPool::new(1280 * BAR_HEIGHT as usize * 4, &shm)?;
    let mut hud = Hud {
        registry_state: RegistryState::new(&globals),
        seat_state: SeatState::new(&globals, &queue_handle),
        output_state: OutputState::new(&globals, &queue_handle),
        shm,
        pool,
        layer,
        width: 1280,
        height: BAR_HEIGHT,
        configured: false,
        closed: false,
        stop_handle,
        status: crate::read_privacy_status_or_unknown(),
        cpu_sampler: metrics::CpuSampler::default(),
        metrics: metrics::SystemMetrics::unknown(),
    };
    let loop_handle = event_loop.handle();
    WaylandSource::new(connection, event_queue).insert(loop_handle.clone())?;
    loop_handle.insert_source(Timer::from_duration(REFRESH_INTERVAL), |_, _, hud| {
        hud.refresh();
        if hud.closed {
            hud.stop_handle.stop();
            TimeoutAction::Drop
        } else {
            TimeoutAction::ToDuration(REFRESH_INTERVAL)
        }
    })?;
    event_loop.run(None, &mut hud, |_| {})?;
    Ok(())
}

struct Hud {
    registry_state: RegistryState,
    seat_state: SeatState,
    output_state: OutputState,
    shm: Shm,
    pool: SlotPool,
    layer: LayerSurface,
    width: u32,
    height: u32,
    configured: bool,
    closed: bool,
    stop_handle: LoopSignal,
    status: PrivacyStatus,
    cpu_sampler: metrics::CpuSampler,
    metrics: metrics::SystemMetrics,
}

impl Hud {
    fn refresh(&mut self) {
        self.status = crate::read_privacy_status_or_unknown();
        self.metrics = metrics::read_system_metrics(&mut self.cpu_sampler);
        if self.configured {
            self.draw();
        }
    }

    fn draw(&mut self) {
        let width = self.width.max(1);
        let height = self.height.max(BAR_HEIGHT);
        let stride = (width * 4) as i32;
        let Ok((buffer, canvas)) = self.pool.create_buffer(
            width as i32,
            height as i32,
            stride,
            wl_shm::Format::Argb8888,
        ) else {
            return;
        };
        let text = display::format_status(&self.status, self.metrics);
        display::paint_status(canvas, width, height, &text);
        self.layer
            .wl_surface()
            .damage_buffer(0, 0, width as i32, height as i32);
        if buffer.attach_to(self.layer.wl_surface()).is_err() {
            return;
        }
        self.layer.commit();
    }
}

impl CompositorHandler for Hud {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: i32,
    ) {
    }
    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: wl_output::Transform,
    ) {
    }
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {}
    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
}

impl OutputHandler for Hud {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl LayerShellHandler for Hud {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface) {
        self.closed = true;
        self.stop_handle.stop();
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _: u32,
    ) {
        let (width, height) = configure.new_size;
        if width > 0 {
            self.width = width;
        }
        if height > 0 {
            self.height = height;
        }
        self.configured = true;
        self.draw();
    }
}

impl SeatHandler for Hud {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: wl_seat::WlSeat,
        _: Capability,
    ) {
    }
    fn remove_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: wl_seat::WlSeat,
        _: Capability,
    ) {
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl ShmHandler for Hud {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

delegate_compositor!(Hud);
delegate_layer!(Hud);
delegate_output!(Hud);
delegate_registry!(Hud);
delegate_seat!(Hud);
delegate_shm!(Hud);

impl ProvidesRegistryState for Hud {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}
