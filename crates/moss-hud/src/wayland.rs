//! The bars on the screens, one for each.

use crate::{
    clock,
    display::{self, Content, HEIGHT},
    metrics::{self, CpuSampler, SystemMetrics},
    workspaces::{self, Workspace},
};
use calloop::{
    generic::Generic,
    timer::{TimeoutAction, Timer},
    EventLoop, Interest, LoopHandle, Mode, PostAction,
};
use calloop_wayland_source::WaylandSource;
use moss_ipc::{write_frame, EventKind, PrivacyStatus, Query, Request, RequestFrame};
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
    delegate_compositor, delegate_layer, delegate_output, delegate_registry, delegate_shm,
    output::{OutputHandler, OutputState},
    reexports::client::{
        protocol::{wl_output, wl_shm, wl_surface},
        Connection, QueueHandle,
    },
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    shell::{
        wlr_layer::{
            Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
            LayerSurfaceConfigure,
        },
        WaylandSurface,
    },
    shm::{slot::SlotPool, Shm, ShmHandler},
};
use std::{
    error::Error,
    io::{ErrorKind, Read},
    os::unix::net::UnixStream,
    time::Duration,
};
use wayland_client::globals::registry_queue_init;

const REFRESH_INTERVAL: Duration = Duration::from_secs(1);

pub fn run() -> Result<(), Box<dyn Error>> {
    let connection = Connection::connect_to_env()?;
    let (globals, event_queue) = registry_queue_init(&connection)?;
    let queue_handle = event_queue.handle();
    let layer_shell = LayerShell::bind(&globals, &queue_handle)
        .map_err(|_| "Wayland compositor does not advertise wlr-layer-shell")?;
    let shm = Shm::bind(&globals, &queue_handle)?;
    let pool = SlotPool::new(1280 * HEIGHT * 4, &shm)?;

    let mut event_loop: EventLoop<Hud> = EventLoop::try_new()?;
    let mut hud = Hud {
        registry_state: RegistryState::new(&globals),
        compositor: CompositorState::bind(&globals, &queue_handle)?,
        // It tells of each screen, which then gets its bar.
        output_state: OutputState::new(&globals, &queue_handle),
        layer_shell,
        shm,
        pool,
        bars: Vec::new(),
        status: PrivacyStatus::default(),
        workspaces: Vec::new(),
        cpu_sampler: CpuSampler::default(),
        metrics: SystemMetrics::unknown(),
        clock: String::new(),
    };
    hud.refresh();
    let loop_handle = event_loop.handle();
    WaylandSource::new(connection, event_queue).insert(loop_handle.clone())?;
    loop_handle.insert_source(Timer::from_duration(REFRESH_INTERVAL), |_, _, hud| {
        hud.refresh();
        TimeoutAction::ToDuration(REFRESH_INTERVAL)
    })?;
    if let Err(error) = follow_events(&loop_handle) {
        // The workspaces are then up to a second behind.
        eprintln!("moss-hud: could not subscribe to events: {error}");
    }
    event_loop.run(None, &mut hud, |_| {})?;
    Ok(())
}

/// Has the compositor say when something happens to the workspaces.
fn follow_events(handle: &LoopHandle<'_, Hud>) -> Result<(), Box<dyn Error>> {
    let mut stream = crate::connect()?;
    let events = vec![
        EventKind::WorkspaceChanged,
        EventKind::WindowFocused,
        EventKind::WindowOpened,
        EventKind::WindowClosed,
        EventKind::WindowUrgent,
        EventKind::OutputsChanged,
    ];
    write_frame(
        &mut stream,
        &RequestFrame::new(1, Request::Subscribe { events }),
    )?;
    stream.set_nonblocking(true)?;
    let source = Generic::new(stream, Interest::READ, Mode::Level);
    handle
        .insert_source(source, |_, stream, hud| {
            // What they say does not matter: the workspaces are asked for anyway.
            let still_there = drain(stream)?;
            hud.refresh_workspaces();
            Ok(match still_there {
                true => PostAction::Continue,
                false => PostAction::Remove,
            })
        })
        .map_err(|error| error.error)?;
    Ok(())
}

/// Reads what has arrived. Returns whether more can follow.
fn drain(mut stream: &UnixStream) -> std::io::Result<bool> {
    let mut buffer = [0; 4096];
    loop {
        match stream.read(&mut buffer) {
            Ok(0) => return Ok(false),
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::WouldBlock => return Ok(true),
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(_) => return Ok(false),
        }
    }
}

/// The bar on one screen.
struct Bar {
    output: wl_output::WlOutput,
    layer: LayerSurface,
    /// Without the scale. Unknown until the compositor has said how much room there is.
    size: Option<(u32, u32)>,
    scale: i32,
    /// What it says at the moment.
    shown: Option<Content>,
}

struct Hud {
    registry_state: RegistryState,
    compositor: CompositorState,
    output_state: OutputState,
    layer_shell: LayerShell,
    shm: Shm,
    pool: SlotPool,
    bars: Vec<Bar>,
    status: PrivacyStatus,
    workspaces: Vec<Workspace>,
    cpu_sampler: CpuSampler,
    metrics: SystemMetrics,
    clock: String,
}

impl Hud {
    fn refresh(&mut self) {
        self.status = crate::query_privacy_status().unwrap_or_default();
        self.metrics = metrics::read_system_metrics(&mut self.cpu_sampler);
        self.clock = clock::now();
        self.refresh_workspaces();
    }

    fn refresh_workspaces(&mut self) {
        let answer = crate::query(Query::GetWorkspaces);
        self.workspaces = answer.map_or_else(|_| Vec::new(), |answer| workspaces::parse(&answer));
        for index in 0..self.bars.len() {
            self.draw(index);
        }
    }

    /// Draws a bar, if it has something new to say.
    fn draw(&mut self, index: usize) {
        let bar = &mut self.bars[index];
        let Some((width, height)) = bar.size else {
            return;
        };
        let info = self.output_state.info(&bar.output);
        let content = display::content(
            info.and_then(|info| info.name).as_deref(),
            &self.workspaces,
            &self.status,
            self.metrics,
            &self.clock,
        );
        if bar.shown.as_ref() == Some(&content) {
            return;
        }
        let scale = bar.scale.max(1);
        let side = |length: u32| (length.min(1 << 16) as i32).saturating_mul(scale);
        let (width, height) = (side(width), side(height));
        let buffer = self
            .pool
            .create_buffer(width, height, width * 4, wl_shm::Format::Argb8888);
        let (buffer, canvas) = match buffer {
            Ok(buffer) => buffer,
            Err(error) => {
                eprintln!("moss-hud: there is no memory for the bar: {error}");
                return;
            }
        };
        display::paint(
            canvas,
            width as usize,
            height as usize,
            scale as usize,
            &content,
        );
        let surface = bar.layer.wl_surface();
        surface.set_buffer_scale(scale);
        surface.damage_buffer(0, 0, width, height);
        if let Err(error) = buffer.attach_to(surface) {
            eprintln!("moss-hud: could not show the bar: {error}");
            return;
        }
        bar.layer.commit();
        bar.shown = Some(content);
    }

    fn redraw(&mut self, index: usize) {
        self.bars[index].shown = None;
        self.draw(index);
    }
}

impl CompositorHandler for Hud {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        scale: i32,
    ) {
        let mut bars = self.bars.iter();
        if let Some(index) = bars.position(|bar| bar.layer.wl_surface() == surface) {
            self.bars[index].scale = scale;
            self.redraw(index);
        }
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

    fn new_output(
        &mut self,
        _: &Connection,
        queue_handle: &QueueHandle<Self>,
        output: wl_output::WlOutput,
    ) {
        let surface = self.compositor.create_surface(queue_handle);
        let layer = self.layer_shell.create_layer_surface(
            queue_handle,
            surface,
            Layer::Top,
            Some("moss-hud"),
            Some(&output),
        );
        layer.set_anchor(Anchor::TOP | Anchor::LEFT | Anchor::RIGHT);
        layer.set_size(0, HEIGHT as u32);
        layer.set_exclusive_zone(HEIGHT as i32);
        layer.set_keyboard_interactivity(KeyboardInteractivity::None);
        layer.commit();
        self.bars.push(Bar {
            output,
            layer,
            size: None,
            scale: 1,
            shown: None,
        });
    }

    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}

    fn output_destroyed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        output: wl_output::WlOutput,
    ) {
        self.bars.retain(|bar| bar.output != output);
    }
}

impl LayerShellHandler for Hud {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface) {
        self.bars.retain(|bar| bar.layer != *layer);
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _: u32,
    ) {
        let Some(index) = self.bars.iter().position(|bar| bar.layer == *layer) else {
            return;
        };
        // 0 leaves the choice to the program.
        let choose = |given: u32, own: u32| if given == 0 { own } else { given };
        let (width, height) = configure.new_size;
        self.bars[index].size = Some((choose(width, 1280), choose(height, HEIGHT as u32)));
        self.redraw(index);
    }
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
delegate_shm!(Hud);

impl ProvidesRegistryState for Hud {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState];
}
