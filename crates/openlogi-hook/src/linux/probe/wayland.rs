//! A Wayland client sees the cursor only over its own surfaces. On a compositor
//! with the wlroots layer shell and xdg-output (KDE Plasma, sway, Hyprland, niri,
//! river, …) this backend keeps a sensor on every armed edge: a transparent strip
//! that tells where the cursor is while it is on one, and when it left them all.
//!
//! - A sensor has to take input to see the cursor, so clicks and scrolling on its
//!   pixels reach no window while the edge is armed.
//! - No client can place the cursor or read the held keys.
//!
//! Reading the cursor takes in what the compositor has sent, without waiting for
//! more. Flow's pointer thread reads after mouse motion, once the compositor has
//! told that the cursor arrived on a sensor or left it.

mod sensors;

use std::mem;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::sync::Arc;
use std::time::{Duration, Instant};

use openlogi_core::config::FlowEdge;
use tracing::{debug, warn};
use wayland_client::backend::ObjectId;
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_callback::{self, WlCallback};
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_output::WlOutput;
use wayland_client::protocol::wl_pointer::{self, WlPointer};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::{self, WlSeat};
use wayland_client::protocol::wl_shm::{self, WlShm};
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{
    Connection, Dispatch, DispatchError, EventQueue, Proxy, QueueHandle, WEnum, delegate_noop,
};
use wayland_protocols::xdg::xdg_output::zv1::client::zxdg_output_manager_v1::ZxdgOutputManagerV1;
use wayland_protocols::xdg::xdg_output::zv1::client::zxdg_output_v1::{self, ZxdgOutputV1};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::{self, ZwlrLayerShellV1};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::{
    self, Anchor, ZwlrLayerSurfaceV1,
};

use crate::linux::wayland::{read_events, roundtrip};
use crate::{
    DesktopPoint, DisplayBounds, EdgeSegment, PointerProbe, PointerState, Sighting, WarpError,
};

use sensors::{Margins, Sensor, Tracker};

/// For each round trip.
const INIT_TIMEOUT: Duration = Duration::from_secs(5);

/// Before a lost connection is opened again.
const RETRY_DELAY: Duration = Duration::from_secs(5);

/// What compositors show for the sensors in their layer listings.
const NAMESPACE: &str = "openlogi-flow-edge";

const BYTES_PER_PIXEL: i32 = 4;

struct Output {
    /// Its name in the registry.
    global: u32,
    wl: WlOutput,
    xdg: ZxdgOutputV1,
    position: Option<(f64, f64)>,
    size: Option<(f64, f64)>,
}

impl Output {
    /// `None` until xdg-output has reported both, and for a disabled display,
    /// whose size is zero.
    fn bounds(&self) -> Option<DisplayBounds> {
        let (x, y) = self.position?;
        let (width, height) = self.size?;
        (width > 0.0 && height > 0.0).then_some(DisplayBounds {
            x,
            y,
            width,
            height,
        })
    }
}

/// The pixels of a sensor: a file of zero bytes, which are fully transparent.
struct Mapped {
    _fd: OwnedFd,
    pool: WlShmPool,
    buffer: WlBuffer,
}

struct Surface {
    sensor: Sensor,
    wl: WlSurface,
    layer: ZwlrLayerSurfaceV1,
    /// `None` until the compositor has sized it.
    mapped: Option<Mapped>,
}

/// `connect` binds the globals before any sensor is built, so they are `None` only
/// until then. Only `break_off` sets `retry_at`, and while it is set every call
/// reads nothing else.
#[derive(Default)]
struct State {
    globals: Vec<(u32, String, u32)>,
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    shell: Option<ZwlrLayerShellV1>,
    outputs_manager: Option<ZxdgOutputManagerV1>,
    seat: Option<WlSeat>,
    pointer: Option<WlPointer>,
    outputs: Vec<Output>,
    armed: Vec<EdgeSegment>,
    /// What the sensors were planned for. Their `output` is an index into it.
    layout: Vec<(WlOutput, DisplayBounds)>,
    sensors: Vec<Surface>,
    cursor: Tracker,
    sync_done: bool,
    /// The compositor closed a sensor, so the next call builds them all again.
    stale: bool,
    /// The connection is lost until then.
    retry_at: Option<Instant>,
}

impl State {
    fn add_output(
        &mut self,
        registry: &WlRegistry,
        global: u32,
        version: u32,
        qh: &QueueHandle<Self>,
    ) {
        // `connect` binds the displays that exist by then once it has the manager.
        let Some(manager) = self.outputs_manager.clone() else {
            return;
        };
        if self.outputs.iter().any(|output| output.global == global) {
            return;
        }
        let version = version.min(WlOutput::interface().version);
        let wl = registry.bind::<WlOutput, _, _>(global, version, qh, ());
        let xdg = manager.get_xdg_output(&wl, qh, wl.id());
        self.outputs.push(Output {
            global,
            wl,
            xdg,
            position: None,
            size: None,
        });
    }

    fn remove_output(&mut self, global: u32) {
        if let Some(index) = self
            .outputs
            .iter()
            .position(|output| output.global == global)
        {
            let output = self.outputs.remove(index);
            output.xdg.destroy();
            output.wl.release();
        }
    }

    fn laid_out(&self) -> Vec<(WlOutput, DisplayBounds)> {
        self.outputs
            .iter()
            .filter_map(|output| output.bounds().map(|bounds| (output.wl.clone(), bounds)))
            .collect()
    }

    /// Returns whether it replaced the sensors.
    fn replan(&mut self, layout: Vec<(WlOutput, DisplayBounds)>, qh: &QueueHandle<Self>) -> bool {
        let rebuild = self.stale;
        self.stale = false;
        let displays: Vec<DisplayBounds> = layout.iter().map(|(_, bounds)| *bounds).collect();
        let planned: Vec<DisplayBounds> = self.layout.iter().map(|(_, bounds)| *bounds).collect();
        let plan = sensors::plan(&self.armed, &displays);
        if !rebuild
            && sensors::covers(
                &planned,
                self.sensors.iter().map(|surface| surface.sensor),
                &displays,
                &plan,
            )
        {
            return false;
        }
        self.layout = layout;
        for surface in self.sensors.drain(..) {
            self.cursor.forgot(surface.sensor);
            surface.layer.destroy();
            surface.wl.destroy();
            if let Some(mapped) = surface.mapped {
                mapped.buffer.destroy();
                mapped.pool.destroy();
            }
        }
        for sensor in plan {
            self.create_sensor(sensor, qh);
        }
        true
    }

    /// A closed sensor must not answer for the cursor until it is built again.
    fn closed(&mut self, layer: &ZwlrLayerSurfaceV1) {
        if let Some(surface) = self.sensors.iter().find(|surface| surface.layer == *layer) {
            self.stale = true;
            self.cursor.forgot(surface.sensor);
        }
    }

    /// Returns whether the sensors can be planned now. While the connection is
    /// lost they cannot, and connecting again plans what was asked for last.
    fn arm(&mut self, edges: &[EdgeSegment]) -> bool {
        self.armed = edges.to_vec();
        self.retry_at.is_none()
    }

    fn create_sensor(&mut self, sensor: Sensor, qh: &QueueHandle<Self>) {
        // All are `Some`: `connect` bound the globals, and the sensor was planned
        // from this layout.
        let (Some((output, display)), Some(compositor), Some(shell)) = (
            self.layout.get(sensor.output),
            self.compositor.clone(),
            self.shell.clone(),
        ) else {
            return;
        };
        let surface = compositor.create_surface(qh, ());
        let layer = shell.get_layer_surface(
            &surface,
            Some(output),
            zwlr_layer_shell_v1::Layer::Overlay,
            NAMESPACE.into(),
            qh,
            (),
        );
        // Zero stretches the strip along the side. Across it is one pixel, and two
        // where it also reaches past the display (see `sensors::margins`).
        let (anchor, across, along) = match sensor.side {
            FlowEdge::Top => (Anchor::Top | Anchor::Left | Anchor::Right, 1, 0),
            FlowEdge::Bottom => (Anchor::Bottom | Anchor::Left | Anchor::Right, 2, 0),
            FlowEdge::Left => (Anchor::Left | Anchor::Top | Anchor::Bottom, 0, 1),
            FlowEdge::Right => (Anchor::Right | Anchor::Top | Anchor::Bottom, 0, 2),
        };
        let Margins {
            top,
            right,
            bottom,
            left,
        } = sensors::margins(sensor, display);
        layer.set_anchor(anchor);
        layer.set_size(along, across);
        layer.set_margin(top, right, bottom, left);
        layer.set_exclusive_zone(-1);
        surface.commit();

        self.sensors.push(Surface {
            sensor,
            wl: surface,
            layer,
            mapped: None,
        });
    }

    fn configure(
        &mut self,
        layer: &ZwlrLayerSurfaceV1,
        serial: u32,
        width: u32,
        height: u32,
        qh: &QueueHandle<Self>,
    ) {
        let (Some(surface), Some(shm)) = (
            self.sensors
                .iter_mut()
                .find(|surface| surface.layer == *layer),
            &self.shm,
        ) else {
            return;
        };
        if surface.mapped.is_none()
            && let Some(mapped) = map_sensor(shm, width, height, qh)
        {
            surface.wl.attach(Some(&mapped.buffer), 0, 0);
            surface.mapped = Some(mapped);
        }
        surface.layer.ack_configure(serial);
        surface.wl.commit();
    }

    /// `None` for a sensor built before the last plan: the compositor can still
    /// tell of it after it was destroyed.
    fn sensor_of(&self, surface: &WlSurface) -> Option<Sensor> {
        self.sensors
            .iter()
            .find(|candidate| candidate.wl == *surface)
            .map(|candidate| candidate.sensor)
    }
}

impl Dispatch<WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => {
                state.globals.push((name, interface.clone(), version));
                if interface == WlOutput::interface().name {
                    state.add_output(registry, name, version, qh);
                }
            }
            wl_registry::Event::GlobalRemove { name } => state.remove_output(name),
            _ => {}
        }
    }
}

impl Dispatch<WlCallback, ()> for State {
    fn event(
        state: &mut Self,
        _: &WlCallback,
        event: wl_callback::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            state.sync_done = true;
        }
    }
}

impl Dispatch<ZxdgOutputV1, ObjectId> for State {
    fn event(
        state: &mut Self,
        _: &ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        owner: &ObjectId,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(output) = state
            .outputs
            .iter_mut()
            .find(|output| output.wl.id() == *owner)
        else {
            return;
        };
        match event {
            zxdg_output_v1::Event::LogicalPosition { x, y } => {
                output.position = Some((f64::from(x), f64::from(y)));
            }
            zxdg_output_v1::Event::LogicalSize { width, height } => {
                output.size = Some((f64::from(width), f64::from(height)));
            }
            _ => {}
        }
    }
}

impl Dispatch<WlSeat, ()> for State {
    fn event(
        state: &mut Self,
        seat: &WlSeat,
        event: wl_seat::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(capabilities),
        } = event
        {
            // The seat loses its pointer with its last mouse, as when Flow hands
            // that one to a peer. The old object stays silent after that.
            if !capabilities.contains(wl_seat::Capability::Pointer) {
                if let Some(pointer) = state.pointer.take() {
                    pointer.release();
                }
                state.cursor.reset();
            } else if state.pointer.is_none() {
                state.pointer = Some(seat.get_pointer(qh, ()));
            }
        }
    }
}

impl Dispatch<WlPointer, ()> for State {
    fn event(
        state: &mut Self,
        _: &WlPointer,
        event: wl_pointer::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter {
                surface,
                surface_x,
                surface_y,
                ..
            } => {
                let Some(sensor) = state.sensor_of(&surface) else {
                    return;
                };
                let (_, display) = state.layout[sensor.output];
                state
                    .cursor
                    .entered(sensor, display, along(sensor, surface_x, surface_y));
            }
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => {
                let Some(sensor) = state.cursor.sensor() else {
                    return;
                };
                state.cursor.moved(along(sensor, surface_x, surface_y));
            }
            wl_pointer::Event::Leave { surface, .. } => {
                if let Some(sensor) = state.sensor_of(&surface) {
                    state.cursor.left(sensor);
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrLayerSurfaceV1, ()> for State {
    fn event(
        state: &mut Self,
        layer: &ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_layer_surface_v1::Event::Configure {
                serial,
                width,
                height,
            } => state.configure(layer, serial, width, height, qh),
            zwlr_layer_surface_v1::Event::Closed => state.closed(layer),
            _ => {}
        }
    }
}

delegate_noop!(State: ignore WlCompositor);
delegate_noop!(State: ignore WlShm);
delegate_noop!(State: ignore WlShmPool);
delegate_noop!(State: ignore WlBuffer);
delegate_noop!(State: ignore WlSurface);
delegate_noop!(State: ignore WlOutput);
delegate_noop!(State: ZxdgOutputManagerV1);
delegate_noop!(State: ZwlrLayerShellV1);

fn along(sensor: Sensor, x: f64, y: f64) -> f64 {
    match sensor.side {
        FlowEdge::Top | FlowEdge::Bottom => x,
        FlowEdge::Left | FlowEdge::Right => y,
    }
}

/// `None` when the compositor does not offer the interface.
fn bind<I, D>(
    registry: &WlRegistry,
    globals: &[(u32, String, u32)],
    qh: &QueueHandle<D>,
) -> Option<I>
where
    I: Proxy + 'static,
    D: Dispatch<I, ()> + 'static,
{
    let interface = I::interface();
    let Some(&(name, _, version)) = globals.iter().find(|(_, name, _)| name == interface.name)
    else {
        debug!(
            "Flow pointer probe is unavailable: the compositor offers no {}",
            interface.name
        );
        return None;
    };
    Some(registry.bind::<I, _, D>(name, version.min(interface.version).max(1), qh, ()))
}

fn zeroed_file(size: i32) -> std::io::Result<OwnedFd> {
    // SAFETY: `memfd_create` reads the NUL-terminated name it is given and
    // returns a new descriptor or -1. It keeps no pointer.
    let fd = unsafe { libc::memfd_create(c"openlogi-flow-edge".as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `fd` is a fresh descriptor that nothing else owns.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: `fd` is an open descriptor of the regular file we own.
    if unsafe { libc::ftruncate(fd.as_raw_fd(), i64::from(size)) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(fd)
}

fn map_sensor(shm: &WlShm, width: u32, height: u32, qh: &QueueHandle<State>) -> Option<Mapped> {
    let width = i32::try_from(width).ok()?;
    let height = i32::try_from(height).ok()?;
    let stride = width.checked_mul(BYTES_PER_PIXEL)?;
    let size = stride.checked_mul(height)?;
    let fd = zeroed_file(size)
        .map_err(|error| debug!(%error, "A Flow edge sensor has no shared memory"))
        .ok()?;
    let pool = shm.create_pool(fd.as_fd(), size, qh, ());
    let buffer = pool.create_buffer(0, width, height, stride, wl_shm::Format::Argb8888, qh, ());
    Some(Mapped {
        _fd: fd,
        pool,
        buffer,
    })
}

pub(super) struct Probe {
    wake: Arc<dyn Fn() + Send + Sync>,
    conn: Connection,
    queue: EventQueue<State>,
    state: State,
}

impl Probe {
    /// `None` when the compositor does not answer, or lacks the layer shell or
    /// xdg-output, as GNOME does.
    pub(super) fn connect(wake: Arc<dyn Fn() + Send + Sync>) -> Option<Self> {
        let conn = Connection::connect_to_env()
            .map_err(|error| debug!(%error, "Flow pointer probe cannot reach Wayland"))
            .ok()?;
        let queue = conn.new_event_queue();
        let mut probe = Self {
            wake,
            conn,
            queue,
            state: State::default(),
        };
        let qh = probe.queue.handle();
        let registry = probe.conn.display().get_registry(&qh, ());
        if !probe.sync() {
            debug!("Flow pointer probe: the compositor did not answer");
            return None;
        }

        let globals = mem::take(&mut probe.state.globals);
        probe.state.compositor = Some(bind::<WlCompositor, _>(&registry, &globals, &qh)?);
        probe.state.shm = Some(bind::<WlShm, _>(&registry, &globals, &qh)?);
        probe.state.shell = Some(bind::<ZwlrLayerShellV1, _>(&registry, &globals, &qh)?);
        probe.state.seat = Some(bind(&registry, &globals, &qh)?);
        probe.state.outputs_manager =
            Some(bind::<ZxdgOutputManagerV1, _>(&registry, &globals, &qh)?);
        let displays: Vec<_> = globals
            .iter()
            .filter(|(_, name, _)| name == WlOutput::interface().name)
            .map(|&(name, _, version)| (name, version))
            .collect();
        for (name, version) in displays {
            probe.state.add_output(&registry, name, version, &qh);
        }
        // The displays' geometry and the seat's capabilities.
        if !probe.sync() {
            debug!("Flow pointer probe: the compositor stopped answering");
            return None;
        }
        Some(probe)
    }

    fn replan(&mut self, layout: Vec<(WlOutput, DisplayBounds)>) {
        let qh = self.queue.handle();
        if self.state.replan(layout, &qh) {
            self.sync_or_break_off();
        }
    }

    /// Also sends what its events asked for: a sensor shows only once its pixels
    /// are sent, and the next query may be the one for a cursor already there.
    fn sync(&mut self) -> bool {
        self.state.sync_done = false;
        roundtrip(
            &self.conn,
            &mut self.queue,
            &mut self.state,
            Instant::now() + INIT_TIMEOUT,
            |state| state.sync_done,
        ) && self.queue.flush().is_ok()
    }

    fn sync_or_break_off(&mut self) -> bool {
        let answered = self.sync();
        if !answered {
            self.break_off("the compositor stopped answering");
        }
        answered
    }

    /// A display plugged in since the last call is bound in the first round trip
    /// and tells where it is in the second.
    fn sync_displays(&mut self) -> bool {
        self.sync_or_break_off()
            && (self
                .state
                .outputs
                .iter()
                .all(|output| output.size.is_some())
                || self.sync_or_break_off())
    }

    /// Takes in what the compositor has sent, without waiting for more, and sends
    /// what that asks for.
    fn receive(&mut self) -> Result<(), DispatchError> {
        self.queue.dispatch_pending(&mut self.state)?;
        if let Some(guard) = self.queue.prepare_read() {
            read_events(guard)?;
            self.queue.dispatch_pending(&mut self.state)?;
        }
        Ok(self.queue.flush()?)
    }

    fn drain(&mut self) {
        if let Some(retry_at) = self.state.retry_at {
            if retry_at <= Instant::now() {
                self.connect_again();
            }
            return;
        }
        if let Err(error) = self.receive() {
            self.break_off(error);
        } else if self.state.stale {
            self.replan(self.state.laid_out());
        }
    }

    fn break_off(&mut self, error: impl std::fmt::Display) {
        warn!(
            %error,
            "Flow lost its Wayland connection; edge handoff is off until it answers again"
        );
        self.state.cursor.reset();
        self.state.retry_at = Some(Instant::now() + RETRY_DELAY);
    }

    /// The armed edges outlive the connection, and the next call builds their
    /// sensors on the new one.
    fn connect_again(&mut self) {
        let armed = mem::take(&mut self.state.armed);
        if let Some(mut probe) = Self::connect(Arc::clone(&self.wake)) {
            probe.state.armed = armed;
            probe.state.stale = true;
            *self = probe;
        } else {
            self.state.armed = armed;
            self.state.retry_at = Some(Instant::now() + RETRY_DELAY);
        }
    }
}

impl PointerProbe for Probe {
    fn displays(&mut self) -> Vec<DisplayBounds> {
        self.drain();
        if self.state.retry_at.is_none() && self.sync_displays() {
            self.replan(self.state.laid_out());
        }
        if self.state.retry_at.is_some() {
            return Vec::new();
        }
        self.state
            .layout
            .iter()
            .map(|(_, bounds)| *bounds)
            .collect()
    }

    fn arm(&mut self, edges: &[EdgeSegment]) {
        self.drain();
        if self.state.arm(edges) {
            self.replan(self.state.laid_out());
        }
    }

    fn observe(&mut self) -> Option<Sighting> {
        self.drain();
        if self.state.retry_at.is_some() {
            return None;
        }
        // A new sensor or mouse makes the compositor tell which sensor the cursor
        // is on, so after its next answer a cursor still lost is on none.
        if self.state.cursor.is_lost() && self.state.pointer.is_some() {
            if !self.sync_or_break_off() {
                return None;
            }
            if self.state.cursor.searched() {
                return Some(Sighting::OffEdges);
            }
        }
        if self.state.cursor.take_departure() {
            if self.state.cursor.sensor().is_some() {
                // It is back already, which is the next thing to tell.
                (self.wake)();
            }
            return Some(Sighting::OffEdges);
        }
        Some(Sighting::At(PointerState {
            position: self.state.cursor.position()?,
            modifiers: None,
        }))
    }

    fn warp(&mut self, _: DesktopPoint) -> Result<(), WarpError> {
        Err(WarpError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use openlogi_core::config::FlowEdge;

    use super::State;
    use crate::EdgeSegment;

    const LEFT: EdgeSegment = EdgeSegment::new(FlowEdge::Left, 0.0, 0.0, 100.0);
    const BOTTOM: EdgeSegment = EdgeSegment::new(FlowEdge::Bottom, 100.0, 0.0, 100.0);

    /// A peer that pairs while the compositor is not answering gets its edge:
    /// the request replaces the older one instead of being dropped.
    #[test]
    fn edge_changes_during_reconnect_are_restored() {
        let mut state = State::default();
        assert!(state.arm(&[LEFT]), "the compositor answers");

        state.retry_at = Some(Instant::now());
        assert!(!state.arm(&[BOTTOM]), "nothing can be planned now");
        assert_eq!(
            state.armed,
            [BOTTOM],
            "a new connection arms what was asked for last"
        );
    }
}
