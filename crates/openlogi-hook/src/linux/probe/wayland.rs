//! Flow's pointer and display queries on a Wayland session whose compositor
//! offers the wlroots layer shell and xdg-output (niri, Sway, Hyprland, river,
//! …).
//!
//! Wayland has no cursor position a client can read: it sees the pointer only
//! over surfaces it owns. The probe keeps a transparent strip, a sensor, on
//! every armed display edge, reports the cursor while it is on one
//! and nothing elsewhere, and reports leaving them all through
//! [`Probe::take_departure`]. No client places the cursor there, so
//! [`Probe::warp`] always refuses, and the held modifier keys cannot be read.
//! A sensor is an input surface, which seeing the cursor there needs: clicks
//! and scrolling on its pixels reach no window while the edge is armed.
//!
//! One thread owns the connection, and every query first drains what the
//! compositor has sent, without waiting. The Flow pointer thread asks right
//! after mouse motion, by which time the compositor has delivered the pointer
//! arriving on or leaving a sensor. The display layout comes from xdg-output,
//! in the compositor's logical coordinates: the space of [`DisplayBounds`].

mod sensors;

use std::mem;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::time::{Duration, Instant};

use tracing::{debug, warn};
use wayland_client::backend::{ObjectId, WaylandError};
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_callback::{self, WlCallback};
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_output::WlOutput;
use wayland_client::protocol::wl_pointer::{self, WlPointer};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::{self, WlSeat};
use wayland_client::protocol::wl_shm::{self, WlShm};
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::protocol::wl_surface::{self, WlSurface};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::xdg::xdg_output::zv1::client::zxdg_output_manager_v1::ZxdgOutputManagerV1;
use wayland_protocols::xdg::xdg_output::zv1::client::zxdg_output_v1::{self, ZxdgOutputV1};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::{self, ZwlrLayerShellV1};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::{
    self, Anchor, ZwlrLayerSurfaceV1,
};

use crate::linux::wayland::roundtrip;
use crate::{
    DesktopPoint, DisplayBounds, EdgeSide, ExposedEdge, KeyModifiers, PointerState, WarpError,
};

use sensors::{Margins, Sensor, Tracker};

/// How long the compositor gets to answer each of the probe's round trips.
const INIT_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a probe whose connection timed out waits before it connects again.
const RETRY_DELAY: Duration = Duration::from_secs(5);

/// The layer-shell namespace of the sensors, as compositors' layer listings
/// show them.
const NAMESPACE: &str = "openlogi-flow-edge";

/// Bytes of one ARGB pixel of a sensor.
const BYTES_PER_PIXEL: i32 = 4;

/// One active display and what xdg-output has reported of it so far.
struct Output {
    /// Registry name of the display's `wl_output` global.
    global: u32,
    wl: WlOutput,
    xdg: ZxdgOutputV1,
    position: Option<(f64, f64)>,
    size: Option<(f64, f64)>,
}

impl Output {
    /// The display's bounds once xdg-output has reported both. A disabled
    /// display reports a size of zero and has none.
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

/// The shared memory behind a mapped sensor: a file of zero bytes, so that the
/// sensor is fully transparent.
struct Mapped {
    _fd: OwnedFd,
    pool: WlShmPool,
    buffer: WlBuffer,
}

/// The protocol objects of one sensor. They all carry the sensor's index in
/// [`State::sensors`] as their data.
struct Surface {
    sensor: Sensor,
    wl: WlSurface,
    layer: ZwlrLayerSurfaceV1,
    /// `None` until the compositor has configured the sensor.
    mapped: Option<Mapped>,
}

/// Dispatch state: the bound globals, the displays, the sensors and the
/// cursor's whereabouts among them.
///
/// The globals and the layout are bound by `connect` before any sensor is
/// built. `broken` is set by `break_off` alone, and once it is set a query
/// reads `retry_at` alone, then returns.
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
    armed: Vec<ExposedEdge>,
    /// The displays the sensors were planned for, in the order the sensors'
    /// `output` indices refer to.
    layout: Vec<(WlOutput, DisplayBounds)>,
    /// The displays the sensors were planned for.
    planned: Vec<DisplayBounds>,
    sensors: Vec<Surface>,
    cursor: Tracker,
    sync_done: bool,
    broken: bool,
    /// Set when the compositor closed a sensor; the next query rebuilds them.
    stale: bool,
    /// Set with `broken`: when the probe next tries to connect again.
    retry_at: Option<Instant>,
}

impl State {
    /// Bind a `wl_output` global and ask xdg-output for its logical geometry.
    fn add_output(
        &mut self,
        registry: &WlRegistry,
        global: u32,
        version: u32,
        qh: &QueueHandle<Self>,
    ) {
        // Initialization binds the other globals first and the displays after.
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

    /// Forget a display whose `wl_output` global went away.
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

    /// The displays xdg-output has laid out, in `outputs` order.
    fn laid_out(&self) -> Vec<(WlOutput, DisplayBounds)> {
        self.outputs
            .iter()
            .filter_map(|output| output.bounds().map(|bounds| (output.wl.clone(), bounds)))
            .collect()
    }

    /// Bring the sensors in line with the armed edges and the layout. Returns
    /// whether it built any.
    fn replan(&mut self, layout: Vec<(WlOutput, DisplayBounds)>, qh: &QueueHandle<Self>) -> bool {
        let rebuild = self.stale;
        self.stale = false;
        let displays: Vec<DisplayBounds> = layout.iter().map(|(_, bounds)| *bounds).collect();
        let plan = sensors::plan(&self.armed, &displays);
        if !rebuild
            && sensors::covers(
                &self.planned,
                self.sensors.iter().map(|surface| surface.sensor),
                &displays,
                &plan,
            )
        {
            return false;
        }
        self.layout = layout;
        self.planned = displays;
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

    /// The compositor closed a sensor. The next query rebuilds the sensors;
    /// meanwhile the closed one must not answer for the cursor.
    fn closed(&mut self, index: usize) {
        self.stale = true;
        if let Some(surface) = self.sensors.get(index) {
            self.cursor.forgot(surface.sensor);
        }
    }

    /// Note the edges to keep sensors on. `true` while the compositor answers,
    /// so they can be planned now; `false` while it does not, in which case
    /// connecting again plans whatever was asked for last.
    fn arm(&mut self, edges: &[ExposedEdge]) -> bool {
        self.armed = edges.to_vec();
        !self.broken
    }

    fn create_sensor(&mut self, sensor: Sensor, qh: &QueueHandle<Self>) {
        // Bound by `connect` and planned from this very layout: every arm
        // is `Some`.
        let (Some((output, display)), Some(compositor), Some(shell)) = (
            self.layout.get(sensor.output),
            self.compositor.clone(),
            self.shell.clone(),
        ) else {
            return;
        };
        let index = self.sensors.len();
        let surface = compositor.create_surface(qh, index);
        let layer = shell.get_layer_surface(
            &surface,
            Some(output),
            zwlr_layer_shell_v1::Layer::Overlay,
            NAMESPACE.into(),
            qh,
            index,
        );
        // One pixel across, stretched along the display's side between the
        // margins. On the bottom and right sides two: the second lies one
        // pixel past the side, where a compositor parks a cursor pushed
        // against the side of a display at a fractional scale.
        let (anchor, across, along) = match sensor.side {
            EdgeSide::Top => (Anchor::Top | Anchor::Left | Anchor::Right, 1, 0),
            EdgeSide::Bottom => (Anchor::Bottom | Anchor::Left | Anchor::Right, 2, 0),
            EdgeSide::Left => (Anchor::Left | Anchor::Top | Anchor::Bottom, 0, 1),
            EdgeSide::Right => (Anchor::Right | Anchor::Top | Anchor::Bottom, 0, 2),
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

    /// Map the sensor once the compositor has sized it.
    fn configure(
        &mut self,
        index: usize,
        serial: u32,
        width: u32,
        height: u32,
        qh: &QueueHandle<Self>,
    ) {
        let mapped = if self
            .sensors
            .get(index)
            .is_some_and(|surface| surface.mapped.is_none())
        {
            self.shm
                .as_ref()
                .and_then(|shm| map_sensor(shm, width, height, qh))
        } else {
            None
        };
        let Some(surface) = self.sensors.get_mut(index) else {
            return;
        };
        if let Some(mapped) = mapped {
            surface.wl.attach(Some(&mapped.buffer), 0, 0);
            surface.mapped = Some(mapped);
        }
        surface.layer.ack_configure(serial);
        surface.wl.commit();
    }

    /// The sensor behind a surface, if it is one.
    fn sensor_of(&self, surface: &WlSurface) -> Option<Sensor> {
        surface
            .data::<usize>()
            .and_then(|index| self.sensors.get(*index))
            .map(|surface| surface.sensor)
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
            && capabilities.contains(wl_seat::Capability::Pointer)
            && state.pointer.is_none()
        {
            state.pointer = Some(seat.get_pointer(qh, ()));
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

impl Dispatch<ZwlrLayerSurfaceV1, usize> for State {
    fn event(
        state: &mut Self,
        _: &ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        index: &usize,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_layer_surface_v1::Event::Configure {
                serial,
                width,
                height,
            } => state.configure(*index, serial, width, height, qh),
            zwlr_layer_surface_v1::Event::Closed => state.closed(*index),
            _ => {}
        }
    }
}

delegate_noop!(State: ignore WlCompositor);
delegate_noop!(State: ignore WlShm);
delegate_noop!(State: ignore WlShmPool);
delegate_noop!(State: ignore WlBuffer);
impl Dispatch<WlSurface, usize> for State {
    fn event(
        _: &mut Self,
        _: &WlSurface,
        _: wl_surface::Event,
        _: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
delegate_noop!(State: ignore WlOutput);
delegate_noop!(State: ZxdgOutputManagerV1);
delegate_noop!(State: ZwlrLayerShellV1);

/// The cursor's coordinate along the edge of `sensor`, from its surface-local
/// coordinates.
fn along(sensor: Sensor, x: f64, y: f64) -> f64 {
    match sensor.side {
        EdgeSide::Top | EdgeSide::Bottom => x,
        EdgeSide::Left | EdgeSide::Right => y,
    }
}

/// Bind the global of type `I` at the newest version both sides speak. `None`
/// when the compositor does not offer it.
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

/// An anonymous file of `size` zero bytes, for the pixels of a sensor.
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

/// The transparent pixels for a sensor of the size the compositor configured.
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

/// The Wayland probe: one connection, owned by the probe thread.
pub(crate) struct Probe {
    conn: Connection,
    queue: EventQueue<State>,
    state: State,
}

impl Probe {
    /// Bind the session's Wayland connection. `None` when there is none, when
    /// it does not answer, or when the compositor offers no layer shell,
    /// xdg-output or pointer.
    #[must_use]
    pub(crate) fn connect() -> Option<Self> {
        let conn = Connection::connect_to_env()
            .map_err(|error| debug!(%error, "Flow pointer probe cannot reach Wayland"))
            .ok()?;
        let queue = conn.new_event_queue();
        let mut probe = Self {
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
        if probe.state.pointer.is_none() {
            debug!("Flow pointer probe: the seat has no pointer");
            return None;
        }
        Some(probe)
    }

    /// Where the cursor is while it is on a sensor, and nothing elsewhere.
    pub(crate) fn state(&mut self) -> Option<PointerState> {
        self.drain();
        Some(PointerState {
            position: self.state.cursor.position()?,
            modifiers: KeyModifiers::default(),
        })
    }

    /// The bounds of the displays xdg-output has laid out.
    pub(crate) fn displays(&mut self) -> Vec<DisplayBounds> {
        self.drain();
        if self.state.broken {
            return Vec::new();
        }
        let laid_out = self.state.laid_out();
        let bounds: Vec<DisplayBounds> = laid_out.iter().map(|(_, bounds)| *bounds).collect();
        if bounds
            .iter()
            .ne(self.state.layout.iter().map(|(_, bounds)| bounds))
        {
            self.replan(laid_out);
        }
        bounds
    }

    /// Keep a sensor on every one of these edges. Asked for while the
    /// compositor is not answering, they are kept for when it answers again.
    pub(crate) fn set_armed_edges(&mut self, edges: &[ExposedEdge]) {
        self.drain();
        if self.state.arm(edges) {
            self.replan(self.state.laid_out());
        }
    }

    /// Take the notice that the cursor left every sensor since the last call.
    pub(crate) fn take_departure(&mut self) -> bool {
        self.drain();
        self.state.cursor.take_departure()
    }

    /// A Wayland client cannot place the cursor.
    #[expect(clippy::unused_self, reason = "every probe answers the same queries")]
    pub(crate) fn warp(&mut self, _: DesktopPoint) -> Result<(), WarpError> {
        Err(WarpError::Immovable)
    }

    /// Apply `layout` to the sensors, and give the compositor time to size
    /// the sensors built.
    fn replan(&mut self, layout: Vec<(WlOutput, DisplayBounds)>) {
        let qh = self.queue.handle();
        if self.state.replan(layout, &qh) && !self.state.sensors.is_empty() && !self.sync() {
            self.break_off("the compositor stopped answering");
        }
    }

    /// Wait for the compositor to answer everything sent so far.
    fn sync(&mut self) -> bool {
        self.state.sync_done = false;
        roundtrip(
            &self.conn,
            &mut self.queue,
            &mut self.state,
            Instant::now() + INIT_TIMEOUT,
            |state| state.sync_done,
        )
    }

    /// Handle what the compositor has sent, without waiting for more.
    fn drain(&mut self) {
        if self.state.broken {
            if self.state.retry_at.is_some_and(|at| at <= Instant::now()) {
                self.connect_again();
            }
            return;
        }
        if let Err(error) = self.queue.flush() {
            self.break_off(error);
            return;
        }
        if let Err(error) = self.queue.dispatch_pending(&mut self.state) {
            self.break_off(error);
            return;
        }
        if let Some(guard) = self.queue.prepare_read() {
            match guard.read() {
                // The socket is non-blocking: nothing to read is no failure.
                // The next query looks again.
                Err(error) => {
                    let nothing_to_read = matches!(
                        &error,
                        WaylandError::Io(io) if io.kind() == std::io::ErrorKind::WouldBlock
                    );
                    if !nothing_to_read {
                        self.break_off(error);
                    }
                }
                Ok(_) => {
                    if let Err(error) = self.queue.dispatch_pending(&mut self.state) {
                        self.break_off(error);
                    }
                }
            }
        }
        if self.state.stale && !self.state.broken {
            self.replan(self.state.laid_out());
        }
    }

    /// Give up on the connection until the next `RETRY_DELAY` has passed.
    fn break_off(&mut self, error: impl std::fmt::Display) {
        if !self.state.broken {
            warn!(
                %error,
                "Flow lost its Wayland connection; edge handoff is off until it answers again"
            );
        }
        self.state.broken = true;
        self.state.cursor.reset();
        self.state.retry_at = Some(Instant::now() + RETRY_DELAY);
    }

    /// Connect again after the compositor stopped answering. The armed edges
    /// survive, and the first query rebuilds their sensors. Until the
    /// compositor answers, the next query waits another `RETRY_DELAY`.
    fn connect_again(&mut self) {
        let armed = mem::take(&mut self.state.armed);
        if let Some(mut probe) = Self::connect() {
            probe.state.armed = armed;
            probe.state.stale = true;
            *self = probe;
        } else {
            self.state.armed = armed;
            self.state.retry_at = Some(Instant::now() + RETRY_DELAY);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::State;
    use crate::{EdgeSide, ExposedEdge};

    const LEFT: ExposedEdge = ExposedEdge {
        side: EdgeSide::Left,
        coordinate: 0.0,
        start: 0.0,
        end: 100.0,
    };

    const BOTTOM: ExposedEdge = ExposedEdge {
        side: EdgeSide::Bottom,
        coordinate: 100.0,
        start: 0.0,
        end: 100.0,
    };

    /// A peer that pairs while the compositor is not answering gets its edge:
    /// the request replaces the older one instead of being dropped.
    #[test]
    fn edge_changes_during_reconnect_are_restored() {
        let mut state = State::default();
        assert!(state.arm(&[LEFT]), "the compositor answers");

        state.broken = true;
        assert!(!state.arm(&[BOTTOM]), "nothing can be planned now");
        assert_eq!(
            state.armed,
            [BOTTOM],
            "a new connection arms what was asked for last"
        );
    }
}
