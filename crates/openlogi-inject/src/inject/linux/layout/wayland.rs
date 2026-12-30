//! The layout of a Wayland session: the compositor's keymap
//! (`wl_keyboard.keymap`), and the active layout in it from KDE's
//! `org.kde.keyboard` service. Other desktops tell only the focused client
//! which layout is active, so there the keymap's first layout counts.

use std::os::fd::OwnedFd;
use std::os::unix::fs::FileExt;

use wayland_client::protocol::wl_keyboard::{self, KeymapFormat, WlKeyboard};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::{self, WlSeat};
use wayland_client::{Connection, Dispatch, QueueHandle, WEnum};
use xkbcommon::xkb;

use super::super::{SESSION_BUS, is_kde};
use super::ActiveKeymap;

/// The first `wl_seat` version whose keyboard can be released.
const SEAT_VERSION: u32 = 5;

/// `None` as well when the session has no Wayland compositor.
pub(super) fn active_keymap() -> Option<ActiveKeymap> {
    let keymap = compositor_keymap()?;
    let layout = active_layout()
        .filter(|&index| index < keymap.num_layouts())
        .unwrap_or(0);
    Some(ActiveKeymap { keymap, layout })
}

/// KDE's active layout as an index into the keymap; `None` elsewhere.
fn active_layout() -> Option<xkb::LayoutIndex> {
    if !is_kde() {
        return None;
    }
    SESSION_BUS
        .as_ref()?
        .call_method(
            Some("org.kde.keyboard"),
            "/Layouts",
            Some("org.kde.KeyboardLayouts"),
            "getLayout",
            &(),
        )
        .map_err(|e| tracing::debug!("active keyboard layout unavailable: {e}"))
        .ok()?
        .body()
        .deserialize()
        .ok()
}

/// The keymap the compositor hands every client's keyboard. The event follows
/// `get_keyboard` whether or not the client has a surface or the focus.
fn compositor_keymap() -> Option<xkb::Keymap> {
    let connection = Connection::connect_to_env()
        .map_err(|e| tracing::debug!("no Wayland compositor to read a keymap from: {e}"))
        .ok()?;
    let mut queue = connection.new_event_queue();
    connection.display().get_registry(&queue.handle(), ());

    let mut fetch = KeymapFetch::default();
    // The globals, then the seat's capabilities, then its keyboard's keymap.
    for _ in 0..3 {
        queue
            .roundtrip(&mut fetch)
            .map_err(|e| tracing::debug!("reading the Wayland keymap failed: {e}"))
            .ok()?;
    }
    let (fd, size) = fetch.keymap?;
    parse_keymap(read_keymap(fd, size)?)
}

/// Compositors may give every client the same open file, so this reads by
/// position and leaves the shared file offset alone.
fn read_keymap(fd: OwnedFd, size: u32) -> Option<String> {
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

#[derive(Default)]
struct KeymapFetch {
    seat: Option<WlSeat>,
    keyboard: Option<WlKeyboard>,
    keymap: Option<(OwnedFd, u32)>,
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
            name,
            interface,
            version,
        } = event
            && interface == "wl_seat"
            && state.seat.is_none()
        {
            state.seat = Some(registry.bind(name, version.min(SEAT_VERSION), queue, ()));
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
            && state.keyboard.is_none()
        {
            state.keyboard = Some(seat.get_keyboard(queue, ()));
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
            state.keymap = Some((fd, size));
        }
    }
}
