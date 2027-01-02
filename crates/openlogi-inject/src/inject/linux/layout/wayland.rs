//! The layout of a Wayland session: the compositor's keymap
//! (`wl_keyboard.keymap`), and the active layout in it from KDE's
//! `org.kde.keyboard` service. Other desktops tell only the focused client
//! which layout is active, so there the keymap's first layout counts.

use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::fs::FileExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use wayland_client::backend::WaylandError;
use wayland_client::protocol::wl_callback::{self, WlCallback};
use wayland_client::protocol::wl_keyboard::{self, KeymapFormat, WlKeyboard};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::{self, WlSeat};
use wayland_client::{Connection, Dispatch, DispatchError, EventQueue, QueueHandle, WEnum};
use xkbcommon::xkb;
use zbus::blocking::{Connection as DbusConn, connection::Builder as DbusBuilder};

use super::super::is_kde;
use super::{ActiveKeymap, SERVER_TIMEOUT, TimedOut};

/// The first version already has every event read here.
const SEAT_VERSION: u32 = 1;

/// Far above any real keymap.
const MAX_KEYMAP_SIZE: u32 = 4 << 20;

/// Apart from the session bus the actions share, whose calls have no time limit.
static KEYBOARD_BUS: LazyLock<Option<DbusConn>> = LazyLock::new(|| {
    DbusBuilder::session()
        .and_then(|bus| bus.method_timeout(SERVER_TIMEOUT).build())
        .map_err(|e| tracing::warn!("no session bus to read the active layout from: {e}"))
        .ok()
});

/// `None` as well when the session has no Wayland compositor.
pub(super) fn active_keymap() -> Result<Option<ActiveKeymap>, TimedOut> {
    Ok(text_keymap()?.map(|(keymap, _)| keymap))
}

/// Text cannot use the shortcut reader's first-group fallback as an observation.
pub(super) fn text_keymap() -> Result<Option<(ActiveKeymap, bool)>, TimedOut> {
    let connection = match Connection::connect_to_env() {
        Ok(connection) => connection,
        Err(e) => {
            tracing::debug!("no Wayland compositor to read a keymap from: {e}");
            return Ok(None);
        }
    };
    let keymap = match compositor_keymap(&connection, SERVER_TIMEOUT) {
        Ok(Some(keymap)) => keymap,
        Ok(None) => return Ok(None),
        Err(e) if e.kind() == io::ErrorKind::TimedOut => return Err(TimedOut),
        Err(e) => {
            tracing::debug!("reading the Wayland keymap failed: {e}");
            return Ok(None);
        }
    };
    let observed = match keymap.num_layouts() {
        0 | 1 => Some(0),
        count => active_layout()?.filter(|&index| index < count),
    };
    Ok(Some((
        ActiveKeymap {
            keymap,
            layout: observed.unwrap_or(0),
        },
        observed.is_some(),
    )))
}

/// KDE's active layout as an index into the keymap; `None` elsewhere.
fn active_layout() -> Result<Option<xkb::LayoutIndex>, TimedOut> {
    if !is_kde() {
        return Ok(None);
    }
    let Some(bus) = KEYBOARD_BUS.as_ref() else {
        return Ok(None);
    };
    let layout = bus
        .call_method(
            Some("org.kde.keyboard"),
            "/Layouts",
            Some("org.kde.KeyboardLayouts"),
            "getLayout",
            &(),
        )
        .and_then(|reply| reply.body().deserialize());
    match layout {
        Ok(index) => Ok(Some(index)),
        Err(zbus::Error::InputOutput(e)) if e.kind() == io::ErrorKind::TimedOut => Err(TimedOut),
        Err(e) => {
            tracing::debug!("active keyboard layout unavailable: {e}");
            Ok(None)
        }
    }
}

/// The keymap the compositor hands every client's keyboard. The event follows
/// `get_keyboard` whether or not the client has a surface or the focus.
fn compositor_keymap(
    connection: &Connection,
    timeout: Duration,
) -> io::Result<Option<xkb::Keymap>> {
    let deadline = Instant::now() + timeout;
    let mut queue = connection.new_event_queue();
    connection.display().get_registry(&queue.handle(), ());

    let mut fetch = KeymapFetch::default();
    // The globals, then the seat's capabilities, then its keyboard's keymap.
    for _ in 0..3 {
        roundtrip(connection, &mut queue, &mut fetch, deadline)?;
    }
    let KeymapFetch::Ready(KeymapText { fd, size }) = fetch else {
        return Ok(None);
    };
    Ok(read_keymap(fd, size).and_then(parse_keymap))
}

/// [`EventQueue::roundtrip`] with a deadline.
pub(in crate::inject::linux) fn roundtrip<State>(
    connection: &Connection,
    queue: &mut EventQueue<State>,
    fetch: &mut State,
    deadline: Instant,
) -> io::Result<()>
where
    State: Dispatch<WlCallback, Arc<AtomicBool>> + 'static,
{
    let done = Arc::new(AtomicBool::new(false));
    connection
        .display()
        .sync(&queue.handle(), Arc::clone(&done));
    loop {
        queue.dispatch_pending(fetch).map_err(dispatch_error)?;
        if done.load(Ordering::Relaxed) {
            return Ok(());
        }
        queue.flush().map_err(wayland_error)?;
        // `None` means that events arrived in the meantime.
        let Some(events) = queue.prepare_read() else {
            continue;
        };
        let left = deadline.saturating_duration_since(Instant::now());
        let left = Timespec::try_from(left).map_err(io::Error::other)?;
        let socket = events.connection_fd();
        match poll(&mut [PollFd::new(&socket, PollFlags::IN)], Some(&left)) {
            Ok(0) => return Err(io::ErrorKind::TimedOut.into()),
            Ok(_) => match events.read().map_err(wayland_error) {
                Err(e) if e.kind() != io::ErrorKind::WouldBlock => return Err(e),
                _ => {}
            },
            Err(rustix::io::Errno::INTR) => {}
            Err(e) => return Err(e.into()),
        }
    }
}

fn dispatch_error(error: DispatchError) -> io::Error {
    match error {
        DispatchError::Backend(e) => wayland_error(e),
        e @ DispatchError::BadMessage { .. } => io::Error::other(e),
    }
}

fn wayland_error(error: WaylandError) -> io::Error {
    match error {
        WaylandError::Io(e) => e,
        e @ WaylandError::Protocol(_) => io::Error::other(e),
    }
}

/// Compositors may give every client the same open file, so this reads by
/// position and leaves the shared file offset alone.
fn read_keymap(fd: OwnedFd, size: u32) -> Option<String> {
    if size > MAX_KEYMAP_SIZE {
        tracing::debug!(size, "the compositor's keymap is too large to be one");
        return None;
    }
    let mut text = vec![0; usize::try_from(size).ok()?];
    std::fs::File::from(fd).read_exact_at(&mut text, 0).ok()?;
    // The text is NUL-terminated, and `size` counts the terminator.
    let end = text.iter().position(|&byte| byte == 0);
    text.truncate(end.unwrap_or(text.len()));
    String::from_utf8(text).ok()
}

fn parse_keymap(text: String) -> Option<xkb::Keymap> {
    xkb::Keymap::new_from_string(
        &xkb::Context::new(xkb::CONTEXT_NO_FLAGS),
        text,
        xkb::KEYMAP_FORMAT_TEXT_V1,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
}

#[derive(Debug)]
struct KeymapText {
    fd: OwnedFd,
    size: u32,
}

/// How far the compositor has come in handing over its keymap. Each step is a
/// request answered by the next event. Only [`KeymapFetch::advance`] changes it.
#[derive(Debug, Default)]
enum KeymapFetch {
    #[default]
    AwaitingSeat,
    AwaitingKeyboard,
    AwaitingKeymap,
    Ready(KeymapText),
}

#[derive(Debug)]
enum FetchEvent {
    Seat,
    Keyboard,
    Keymap(KeymapText),
}

impl KeymapFetch {
    /// Whether `event` was the awaited one; any other leaves the state alone. A
    /// layout edited during the fetch replaces the keymap.
    fn advance(&mut self, event: FetchEvent) -> bool {
        let next = match (&*self, event) {
            // Every seat is bound until one has a keyboard.
            (Self::AwaitingSeat | Self::AwaitingKeyboard, FetchEvent::Seat) => {
                Self::AwaitingKeyboard
            }
            (Self::AwaitingKeyboard, FetchEvent::Keyboard) => Self::AwaitingKeymap,
            (Self::AwaitingKeymap | Self::Ready(_), FetchEvent::Keymap(text)) => Self::Ready(text),
            _ => return false,
        };
        *self = next;
        true
    }
}

impl Dispatch<WlRegistry, ()> for KeymapFetch {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name, interface, ..
        } = event
            && interface == "wl_seat"
            && state.advance(FetchEvent::Seat)
        {
            registry.bind::<WlSeat, _, _>(name, SEAT_VERSION, queue, ());
        }
    }
}

impl Dispatch<WlCallback, Arc<AtomicBool>> for KeymapFetch {
    fn event(
        _: &mut Self,
        _: &WlCallback,
        event: wl_callback::Event,
        done: &Arc<AtomicBool>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            done.store(true, Ordering::Relaxed);
        }
    }
}

impl Dispatch<WlSeat, ()> for KeymapFetch {
    fn event(
        state: &mut Self,
        seat: &WlSeat,
        event: wl_seat::Event,
        (): &(),
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        // Asking a seat without a keyboard for one is a protocol error.
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(capabilities),
        } = event
            && capabilities.contains(wl_seat::Capability::Keyboard)
            && state.advance(FetchEvent::Keyboard)
        {
            seat.get_keyboard(queue, ());
        }
    }
}

impl Dispatch<WlKeyboard, ()> for KeymapFetch {
    fn event(
        state: &mut Self,
        _: &WlKeyboard,
        event: wl_keyboard::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_keyboard::Event::Keymap {
            format: WEnum::Value(KeymapFormat::XkbV1),
            fd,
            size,
        } = event
        {
            state.advance(FetchEvent::Keymap(KeymapText { fd, size }));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::ErrorKind;
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    use wayland_client::Connection;

    use super::{
        FetchEvent, KeymapFetch, KeymapText, MAX_KEYMAP_SIZE, compositor_keymap, read_keymap,
    };

    fn keymap(size: u32) -> FetchEvent {
        let file = std::fs::File::open("/dev/null").expect("/dev/null must open");
        FetchEvent::Keymap(KeymapText {
            fd: file.into(),
            size,
        })
    }

    #[test]
    fn a_fetch_ends_with_the_latest_keymap() {
        let mut fetch = KeymapFetch::default();
        for event in [
            FetchEvent::Seat,
            FetchEvent::Seat,
            FetchEvent::Keyboard,
            keymap(1),
            keymap(2),
        ] {
            assert!(fetch.advance(event));
        }
        assert!(matches!(
            fetch,
            KeymapFetch::Ready(KeymapText { size: 2, .. })
        ));
    }

    #[test]
    fn a_silent_compositor_times_out() {
        let (client, _server) = UnixStream::pair().expect("a socket pair must open");
        let connection = Connection::from_socket(client).expect("the client must start");
        let error = compositor_keymap(&connection, Duration::from_millis(1))
            .err()
            .expect("nobody answers");
        assert_eq!(error.kind(), ErrorKind::TimedOut);
    }

    #[test]
    fn a_compositor_that_hangs_up_is_not_a_timeout() {
        let (client, server) = UnixStream::pair().expect("a socket pair must open");
        let connection = Connection::from_socket(client).expect("the client must start");
        drop(server);
        let error = compositor_keymap(&connection, Duration::from_secs(30))
            .err()
            .expect("the socket is closed");
        assert_ne!(error.kind(), ErrorKind::TimedOut);
    }

    #[test]
    fn an_oversized_keymap_is_not_read() {
        let zeros = || std::fs::File::open("/dev/zero").expect("/dev/zero must open");
        assert_eq!(read_keymap(zeros().into(), 8).as_deref(), Some(""));
        assert_eq!(read_keymap(zeros().into(), MAX_KEYMAP_SIZE + 1), None);
    }

    #[test]
    fn a_step_out_of_order_changes_nothing() {
        let mut fetch = KeymapFetch::default();
        assert!(!fetch.advance(FetchEvent::Keyboard), "no seat yet");
        assert!(!fetch.advance(keymap(1)), "no seat yet");
        assert!(matches!(fetch, KeymapFetch::AwaitingSeat));

        assert!(fetch.advance(FetchEvent::Seat));
        assert!(!fetch.advance(keymap(1)), "no keyboard yet");
        assert!(matches!(fetch, KeymapFetch::AwaitingKeyboard));

        assert!(fetch.advance(FetchEvent::Keyboard));
        assert!(!fetch.advance(FetchEvent::Seat), "one keyboard is enough");
        assert!(
            !fetch.advance(FetchEvent::Keyboard),
            "one keyboard is enough"
        );
        assert!(matches!(fetch, KeymapFetch::AwaitingKeymap));
    }
}
