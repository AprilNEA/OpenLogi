//! One invocation-scoped snapshot from the compositor, without a keyboard surface.

use std::time::{Duration, Instant};

use wayland_client::protocol::{wl_callback, wl_registry};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols_plasma::keystate::client::org_kde_kwin_keystate::{
    Event, Key, OrgKdeKwinKeystate, State,
};

use super::wayland::timed_roundtrip;
use crate::KeyModifiers;

pub(crate) fn held_modifiers() -> Option<KeyModifiers> {
    query(&Connection::connect_to_env().ok()?)
}

fn query(conn: &Connection) -> Option<KeyModifiers> {
    let mut queue = conn.new_event_queue();
    let _registry = conn.display().get_registry(&queue.handle(), ());
    let deadline = Instant::now() + Duration::from_millis(150);
    let mut snapshot = Snapshot::default();
    let mut sync = |s: &mut Snapshot| {
        timed_roundtrip(conn, &mut queue, s, deadline, |s| &mut s.sync_done).then_some(())
    };
    sync(&mut snapshot)?;
    snapshot.keys.as_ref()?.fetchStates();
    sync(&mut snapshot)?;
    snapshot.modifiers()
}

#[derive(Default)]
struct Snapshot {
    keys: Option<OrgKdeKwinKeystate>,
    sync_done: bool,
    shift: Option<bool>,
    control: Option<bool>,
    alt: Option<bool>,
    meta: Option<bool>,
}

impl Snapshot {
    fn update(&mut self, key: u32, state: u32) {
        let field = match Key::try_from(key) {
            Ok(Key::Shift) => &mut self.shift,
            Ok(Key::Control) => &mut self.control,
            Ok(Key::Alt) => &mut self.alt,
            Ok(Key::Meta) => &mut self.meta,
            _ => return,
        };
        *field = State::try_from(state).ok().map(|s| s == State::Pressed);
    }

    fn modifiers(&self) -> Option<KeyModifiers> {
        Some(KeyModifiers {
            shift: self.shift?,
            control: self.control?,
            option: self.alt?,
            command: self.meta?,
        })
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for Snapshot {
    fn event(
        snapshot: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        // Earlier versions report lock keys only.
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == OrgKdeKwinKeystate::interface().name
            && version >= 5
        {
            snapshot.keys = Some(registry.bind(name, 5, qh, ()));
        }
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for Snapshot {
    fn event(
        snapshot: &mut Self,
        _: &wl_callback::WlCallback,
        event: wl_callback::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            snapshot.sync_done = true;
        }
    }
}

impl Dispatch<OrgKdeKwinKeystate, ()> for Snapshot {
    fn event(
        snapshot: &mut Self,
        _: &OrgKdeKwinKeystate,
        event: Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let Event::StateChanged { key, state } = event {
            snapshot.update(key, state);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unresponsive_compositor_falls_back() {
        let (client, _server) = std::os::unix::net::UnixStream::pair().unwrap();
        let conn = Connection::from_socket(client).unwrap();
        assert_eq!(query(&conn), None);
    }

    #[test]
    fn snapshot_requires_all_four_keys_and_only_counts_pressed() {
        let mut snapshot = Snapshot::default();
        for (key, state) in [
            (Key::Shift, State::Pressed),
            (Key::Control, State::Latched),
            (Key::Alt, State::Locked),
            (Key::Altgr, State::Pressed),
        ] {
            snapshot.update(key as u32, state as u32);
        }
        assert_eq!(snapshot.modifiers(), None);
        snapshot.update(Key::Meta as u32, State::Unlocked as u32);
        assert_eq!(
            snapshot.modifiers(),
            Some(KeyModifiers {
                shift: true,
                ..KeyModifiers::default()
            })
        );
        for key in [Key::Control, Key::Alt, Key::Meta] {
            snapshot.update(key as u32, State::Pressed as u32);
        }
        snapshot.update(Key::Shift as u32, State::Unlocked as u32);
        assert_eq!(
            snapshot.modifiers(),
            Some(KeyModifiers {
                shift: false,
                control: true,
                option: true,
                command: true
            })
        );
        snapshot.update(Key::Alt as u32, u32::MAX);
        assert_eq!(snapshot.modifiers(), None);
    }
}
