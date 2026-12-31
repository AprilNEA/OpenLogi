//! A private Unicode keymap, as used by wtype, needs neither the physical
//! keyboard's layout nor its modifier state and never changes the clipboard.

use std::fs::File;
use std::io::{self, Write};
use std::os::fd::AsFd;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Instant;

use rustix::fs::{MemfdFlags, memfd_create};
use wayland_client::protocol::{
    wl_callback::{self, WlCallback},
    wl_keyboard::KeymapFormat,
    wl_registry::{self, WlRegistry},
    wl_seat::{self, WlSeat},
};
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1,
    zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
};

use super::super::layout::{SERVER_TIMEOUT, wayland::roundtrip};

#[derive(Default)]
struct Session {
    manager: Option<ZwpVirtualKeyboardManagerV1>,
    seats: Vec<WlSeat>,
    keyboard_seat: Option<WlSeat>,
}

/// False only when the protocol is absent, before any text was sent.
pub(super) fn type_text(text: &str) -> io::Result<bool> {
    let connection = Connection::connect_to_env().map_err(io::Error::other)?;
    let mut queue = connection.new_event_queue();
    let qh = queue.handle();
    connection.display().get_registry(&qh, ());
    let mut session = Session::default();
    let deadline = Instant::now() + SERVER_TIMEOUT;
    roundtrip(&connection, &mut queue, &mut session, deadline)?;
    roundtrip(&connection, &mut queue, &mut session, deadline)?;
    let Some(manager) = session.manager.clone() else {
        return Ok(false);
    };
    let seat = session
        .keyboard_seat
        .as_ref()
        .ok_or_else(|| io::Error::other("Wayland has no keyboard seat"))?;
    let keyboard = manager.create_virtual_keyboard(seat, &qh, ());
    let result = (|| {
        for ch in text.chars() {
            let map = keymap(ch);
            let mut file = File::from(memfd_create("openlogi-text", MemfdFlags::CLOEXEC)?);
            file.write_all(map.as_bytes())?;
            file.write_all(&[0])?;
            let len = u32::try_from(map.len() + 1).map_err(io::Error::other)?;
            keyboard.keymap(KeymapFormat::XkbV1.into(), file.as_fd(), len);
            keyboard.modifiers(0, 0, 0, 0);
            roundtrip(
                &connection,
                &mut queue,
                &mut session,
                Instant::now() + SERVER_TIMEOUT,
            )?;
            let code = match ch {
                '\n' | '\r' => 28,
                '\t' => 15,
                _ => 30,
            };
            keyboard.key(0, code, 1);
            keyboard.key(0, code, 0);
            roundtrip(
                &connection,
                &mut queue,
                &mut session,
                Instant::now() + SERVER_TIMEOUT,
            )?;
        }
        Ok(true)
    })();
    // Destroying this keyboard cannot release keys owned by the uinput device.
    keyboard.destroy();
    connection.flush().map_err(io::Error::other)?;
    result
}

fn keymap(ch: char) -> String {
    let sym = match ch {
        '\n' | '\r' => "Return".to_owned(),
        '\t' => "Tab".to_owned(),
        _ => format!("U{:04X}", u32::from(ch)),
    };
    format!(
        "xkb_keymap {{
        xkb_keycodes {{ minimum = 8; maximum = 255; <TEXT> = 38; <RTRN> = 36; <TAB> = 23; }};
        xkb_types {{ type \"ONE_LEVEL\" {{ modifiers = None; map[None] = Level1; }}; }};
        xkb_compatibility {{ }};
        xkb_symbols {{ key <TEXT> {{ type=\"ONE_LEVEL\", [ {sym} ] }};
            key <RTRN> {{ [ Return ] }}; key <TAB> {{ [ Tab ] }}; }};
    }};"
    )
}

impl Dispatch<WlRegistry, ()> for Session {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "zwp_virtual_keyboard_manager_v1" => {
                    state.manager = Some(registry.bind(name, 1, qh, ()));
                }
                "wl_seat" => state
                    .seats
                    .push(registry.bind(name, version.min(5), qh, ())),
                _ => {}
            }
        }
    }
}

impl Dispatch<WlSeat, ()> for Session {
    fn event(
        state: &mut Self,
        seat: &WlSeat,
        event: wl_seat::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities { capabilities } = event
            && let wayland_client::WEnum::Value(caps) = capabilities
            && caps.contains(wl_seat::Capability::Keyboard)
            && state.keyboard_seat.is_none()
        {
            state.keyboard_seat = Some(seat.clone());
        }
    }
}

impl Dispatch<WlCallback, Arc<AtomicBool>> for Session {
    fn event(
        _: &mut Self,
        _: &WlCallback,
        _: wl_callback::Event,
        done: &Arc<AtomicBool>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        done.store(true, Ordering::Relaxed);
    }
}

wayland_client::delegate_noop!(Session: ignore ZwpVirtualKeyboardManagerV1);
wayland_client::delegate_noop!(Session: ignore ZwpVirtualKeyboardV1);

#[cfg(test)]
mod tests {
    use super::*;
    use xkbcommon::xkb;

    #[test]
    fn private_keymap_and_cleared_modifiers_type_unicode() {
        for (ch, expected) in [
            ('a', 0x61),
            ('é', 0xe9),
            ('中', 0x4e2d),
            ('😀', 0x1f600),
            ('\n', 0xd),
            ('\t', 9),
        ] {
            let map = xkb::Keymap::new_from_string(
                &xkb::Context::new(0),
                keymap(ch),
                xkb::KEYMAP_FORMAT_TEXT_V1,
                0,
            )
            .unwrap();
            let mut state = xkb::State::new(&map);
            // The protocol explicitly clears depressed/latched modifiers.
            // A one-level map alone does not suppress xkbcommon's Caps transform.
            state.update_mask(0, 0, 0, 0, 0, 0);
            assert_eq!(state.key_get_utf32(xkb::Keycode::new(38)), expected);
        }
    }
}
