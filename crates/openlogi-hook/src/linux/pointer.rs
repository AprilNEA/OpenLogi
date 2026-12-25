//! Native X11 pointer queries. XWayland is deliberately not a Wayland backend.
//!
//! Keeps one persistent X11 connection and its interned atoms across queries so
//! pointer tracking does not reconnect sockets or re-intern atoms on every
//! poll, and pipelines `query_pointer` / property / `query_tree` requests to
//! minimize X11 round trips.

use std::sync::{Mutex, PoisonError};

use x11rb::connection::Connection as _;
use x11rb::errors::ReplyError;
use x11rb::protocol::xproto::{Atom, AtomEnum, ConnectionExt as _, Window};
use x11rb::rust_connection::RustConnection;

use super::foreground::{SessionKind, detect_session_kind, x11::window_app_id};
use crate::{ForegroundApp, PointerContext, PointerTarget};

pub(crate) fn pointer_context_supported() -> bool {
    detect_session_kind() == SessionKind::X11
}

#[derive(Clone, Copy)]
struct Atoms {
    client_list_stacking: Atom,
    window_type_desktop: Atom,
    window_type: Atom,
    wm_pid: Atom,
    active_window: Atom,
}

impl Atoms {
    /// Pipeline all five EWMH atom lookups in a single X11 round trip.
    fn intern(conn: &RustConnection) -> Option<Self> {
        let client_list_stacking = conn.intern_atom(false, b"_NET_CLIENT_LIST_STACKING").ok()?;
        let window_type_desktop = conn
            .intern_atom(false, b"_NET_WM_WINDOW_TYPE_DESKTOP")
            .ok()?;
        let window_type = conn.intern_atom(false, b"_NET_WM_WINDOW_TYPE").ok()?;
        let wm_pid = conn.intern_atom(false, b"_NET_WM_PID").ok()?;
        let active_window = conn.intern_atom(false, b"_NET_ACTIVE_WINDOW").ok()?;
        Some(Self {
            client_list_stacking: client_list_stacking.reply().ok()?.atom,
            window_type_desktop: window_type_desktop.reply().ok()?.atom,
            window_type: window_type.reply().ok()?.atom,
            wm_pid: wm_pid.reply().ok()?.atom,
            active_window: active_window.reply().ok()?.atom,
        })
    }
}

struct X11Session {
    conn: RustConnection,
    root: Window,
    atoms: Atoms,
}

impl X11Session {
    fn connect() -> Option<Self> {
        let (conn, screen) = RustConnection::connect(None).ok()?;
        let root = conn.setup().roots[screen].root;
        let atoms = Atoms::intern(&conn)?;
        Some(Self { conn, root, atoms })
    }
}

/// Persistent X11 connection reused across pointer-context and focus queries.
static SESSION: Mutex<Option<X11Session>> = Mutex::new(None);

/// Distinguish a broken X11 transport (needs reconnect) from a missing
/// property or transient `BadWindow` error on a live connection.
enum QueryError {
    Connection,
}

fn with_session<T>(f: impl Fn(&X11Session) -> Result<T, QueryError>) -> Option<T> {
    let mut guard = SESSION.lock().unwrap_or_else(PoisonError::into_inner);
    if guard.is_none() {
        *guard = X11Session::connect();
    }
    if let Some(session) = guard.as_ref() {
        match f(session) {
            Ok(value) => return Some(value),
            Err(QueryError::Connection) => *guard = None,
        }
    }
    *guard = X11Session::connect();
    let session = guard.as_ref()?;
    match f(session) {
        Ok(value) => Some(value),
        Err(QueryError::Connection) => {
            *guard = None;
            None
        }
    }
}

fn reply_or_connection_error<T>(result: Result<T, ReplyError>) -> Result<Option<T>, QueryError> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(ReplyError::ConnectionError(_)) => Err(QueryError::Connection),
        Err(ReplyError::X11Error(_)) => Ok(None),
    }
}

fn target_from_pid(window: Window, pid_values: Option<Vec<u32>>) -> Option<PointerTarget> {
    let pid = *pid_values?.first()?;
    let process_id = i32::try_from(pid).ok().filter(|pid| *pid > 0)?;
    Some(PointerTarget::Window {
        process_id,
        window_id: u64::from(window),
    })
}

pub(crate) fn pointer_context() -> Option<PointerContext> {
    with_session(|session| context_on_session(&session.conn, session.root, session.atoms))?
}

/// Resolve the topmost client window in `clients` (ordered bottom-to-top, as
/// `_NET_CLIENT_LIST_STACKING` returns) whose ancestor directly under `root` is
/// `pointer_child`. Uses wavefront-pipelined `query_tree` batches so reparented
/// windows resolve in O(frame depth) X11 round trips instead of O(windows × depth),
/// while never accepting a lower match before higher clients finish walking.
fn find_client_under_root_child(
    conn: &RustConnection,
    root: Window,
    pointer_child: Window,
    clients: Vec<Window>,
) -> Result<Option<Window>, QueryError> {
    resolve_client_under_root_child(root, pointer_child, clients, |pending| {
        let mut cookies = Vec::with_capacity(pending.len());
        for &(idx, ancestor) in pending {
            let cookie = conn
                .query_tree(ancestor)
                .map_err(|_| QueryError::Connection)?;
            cookies.push((idx, cookie));
        }
        let mut parents = Vec::with_capacity(cookies.len());
        for (idx, cookie) in cookies {
            let parent = reply_or_connection_error(cookie.reply())?.map(|tree| tree.parent);
            parents.push((idx, parent));
        }
        Ok(parents)
    })
}

fn resolve_client_under_root_child(
    root: Window,
    pointer_child: Window,
    clients: Vec<Window>,
    mut query_parents: impl FnMut(
        &[(usize, Window)],
    ) -> Result<Vec<(usize, Option<Window>)>, QueryError>,
) -> Result<Option<Window>, QueryError> {
    let clients_rev: Vec<Window> = clients.into_iter().rev().collect();
    let mut ancestors = clients_rev.clone();
    // Lowest index in `clients_rev` (highest in stacking order) confirmed to
    // reach `pointer_child` under `root`. No window at or below `best_match`
    // can beat it, so subsequent waves only walk strictly higher indices.
    let mut best_match: Option<usize> = None;

    for _ in 0..32 {
        let search_limit = best_match.unwrap_or(ancestors.len());
        for (idx, ancestor) in ancestors[..search_limit].iter_mut().enumerate() {
            if *ancestor == pointer_child {
                best_match = Some(idx);
                *ancestor = x11rb::NONE;
                break;
            }
        }

        let limit = best_match.unwrap_or(ancestors.len());
        let pending: Vec<(usize, Window)> = ancestors[..limit]
            .iter()
            .enumerate()
            .filter_map(|(idx, &ancestor)| (ancestor != x11rb::NONE).then_some((idx, ancestor)))
            .collect();
        if pending.is_empty() {
            return Ok(best_match.map(|idx| clients_rev[idx]));
        }

        for (idx, parent) in query_parents(&pending)? {
            match parent {
                Some(parent) if parent != root && parent != x11rb::NONE => {
                    ancestors[idx] = parent;
                }
                _ => ancestors[idx] = x11rb::NONE,
            }
        }
    }

    Ok(best_match.map(|idx| clients_rev[idx]))
}

fn context_on_session(
    conn: &RustConnection,
    root: Window,
    atoms: Atoms,
) -> Result<Option<PointerContext>, QueryError> {
    // Pipeline `query_pointer` and `_NET_CLIENT_LIST_STACKING` into one RTT.
    let pointer_cookie = conn
        .query_pointer(root)
        .map_err(|_| QueryError::Connection)?;
    let clients_cookie = conn
        .get_property(
            false,
            root,
            atoms.client_list_stacking,
            AtomEnum::WINDOW,
            0,
            u32::MAX,
        )
        .map_err(|_| QueryError::Connection)?;

    let Some(pointer) = reply_or_connection_error(pointer_cookie.reply())? else {
        return Ok(None);
    };
    if !pointer.same_screen {
        return Ok(None);
    }
    if pointer.child == x11rb::NONE {
        return Ok(Some(PointerContext {
            app: None,
            target: PointerTarget::Desktop,
        }));
    }

    // QueryPointer identifies the actual top root child, including shaped
    // windows and unmanaged popups. Never geometrically search through an
    // unknown child to an application or desktop behind it.
    let Some(clients_reply) = reply_or_connection_error(clients_cookie.reply())? else {
        return Ok(None);
    };
    let Some(clients) = clients_reply.value32().map(Iterator::collect::<Vec<u32>>) else {
        return Ok(None);
    };
    let Some(client) = find_client_under_root_child(conn, root, pointer.child, clients)? else {
        return Ok(None);
    };

    // Pipeline `_NET_WM_WINDOW_TYPE` and `_NET_WM_PID` for the matched client.
    let types_cookie = conn
        .get_property(
            false,
            client,
            atoms.window_type,
            AtomEnum::ATOM,
            0,
            u32::MAX,
        )
        .map_err(|_| QueryError::Connection)?;
    let pid_cookie = conn
        .get_property(false, client, atoms.wm_pid, AtomEnum::CARDINAL, 0, u32::MAX)
        .map_err(|_| QueryError::Connection)?;

    let types = reply_or_connection_error(types_cookie.reply())?
        .and_then(|reply| reply.value32().map(Iterator::collect::<Vec<u32>>))
        .unwrap_or_default();
    if types.contains(&atoms.window_type_desktop) {
        return Ok(Some(PointerContext {
            app: None,
            target: PointerTarget::Desktop,
        }));
    }
    let pid_values = reply_or_connection_error(pid_cookie.reply())?
        .and_then(|reply| reply.value32().map(Iterator::collect::<Vec<u32>>));
    let Some(app_id) = window_app_id(conn, client) else {
        return Ok(None);
    };
    let Some(target) = target_from_pid(client, pid_values) else {
        return Ok(None);
    };
    Ok(Some(PointerContext {
        app: Some(ForegroundApp::unnamed(app_id)),
        target,
    }))
}

#[cfg(test)]
fn context_on_connection(conn: &RustConnection, root: Window) -> Option<PointerContext> {
    let atoms = Atoms::intern(conn)?;
    context_on_session(conn, root, atoms).ok()?
}

pub(crate) fn pointer_target_is_focused(expected: PointerTarget) -> bool {
    with_session(|session| focused_target_on_session(&session.conn, session.root, session.atoms))
        .flatten()
        == Some(expected)
}

fn focused_target_on_session(
    conn: &RustConnection,
    root: Window,
    atoms: Atoms,
) -> Result<Option<PointerTarget>, QueryError> {
    let active_cookie = conn
        .get_property(
            false,
            root,
            atoms.active_window,
            AtomEnum::WINDOW,
            0,
            u32::MAX,
        )
        .map_err(|_| QueryError::Connection)?;
    let Some(window) =
        reply_or_connection_error(active_cookie.reply())?.and_then(|reply| reply.value32()?.next())
    else {
        return Ok(None);
    };
    if window == x11rb::NONE {
        return Ok(None);
    }
    let pid_cookie = conn
        .get_property(false, window, atoms.wm_pid, AtomEnum::CARDINAL, 0, u32::MAX)
        .map_err(|_| QueryError::Connection)?;
    let pid_values = reply_or_connection_error(pid_cookie.reply())?
        .and_then(|reply| reply.value32().map(Iterator::collect::<Vec<u32>>));
    Ok(target_from_pid(window, pid_values))
}

#[cfg(test)]
fn focused_target(conn: &RustConnection, root: Window) -> Option<PointerTarget> {
    let atoms = Atoms::intern(conn)?;
    focused_target_on_session(conn, root, atoms).ok()?
}

#[cfg(test)]
fn atom(conn: &RustConnection, name: &[u8]) -> Option<Atom> {
    Some(conn.intern_atom(false, name).ok()?.reply().ok()?.atom)
}

#[cfg(test)]
mod tests {
    use x11rb::protocol::xproto::{CreateWindowAux, PropMode, WindowClass};
    use x11rb::wrapper::ConnectionExt as _;

    use super::*;
    use crate::linux::xvfb::XServer;

    #[test]
    fn x11_stacking_beats_ancestor_depth() {
        const ROOT: Window = 1;
        const FRAME: Window = 10;
        const WRAPPER: Window = 11;
        const TOP: Window = 12;
        const LOWER: Window = 13;
        const OTHER_FRAME: Window = 20;
        const OTHER_WRAPPER: Window = 21;
        const BOTTOM: Window = 22;
        const UNRELATED_TOP: Window = 23;

        let parent_of = |window: Window| match window {
            TOP => Some(WRAPPER),
            WRAPPER | LOWER => Some(FRAME),
            BOTTOM => Some(OTHER_WRAPPER),
            OTHER_WRAPPER | UNRELATED_TOP => Some(OTHER_FRAME),
            FRAME | OTHER_FRAME => Some(ROOT),
            _ => None,
        };

        // Shared frame: `top -> wrapper -> frame`, `lower -> frame`. Even though
        // `lower` reaches `frame` in wave 1 and `top` needs wave 2, stacking order
        // must choose `top`, and `bottom` below `lower` must be pruned after wave 1.
        let mut waves: Vec<Vec<Window>> = Vec::new();
        let winner =
            resolve_client_under_root_child(ROOT, FRAME, vec![BOTTOM, LOWER, TOP], |pending| {
                waves.push(pending.iter().map(|&(_, window)| window).collect());
                Ok(pending
                    .iter()
                    .map(|&(idx, window)| (idx, parent_of(window)))
                    .collect())
            })
            .ok()
            .flatten();
        assert_eq!(winner, Some(TOP));
        assert_eq!(
            waves,
            vec![vec![TOP, LOWER, BOTTOM], vec![WRAPPER]],
            "wave 2 must walk only clients stacked above the confirmed lower match"
        );

        // When the higher client does not belong to `frame`, the confirmed lower
        // match wins once the higher client reaches `root`.
        let fallback =
            resolve_client_under_root_child(ROOT, FRAME, vec![LOWER, UNRELATED_TOP], |pending| {
                Ok(pending
                    .iter()
                    .map(|&(idx, window)| (idx, parent_of(window)))
                    .collect())
            })
            .ok()
            .flatten();
        assert_eq!(fallback, Some(LOWER));
    }

    #[test]
    #[ignore = "requires Xvfb; starts its own isolated X server, never uses DISPLAY"]
    fn x11_pointer_distinguishes_client_desktop_obstacle_and_focus() {
        let server = XServer::start();
        let (conn, root) = server.connect();
        conn.warp_pointer(x11rb::NONE, root, 0, 0, 0, 0, 15, 17)
            .unwrap()
            .check()
            .unwrap();
        assert_eq!(
            context_on_connection(&conn, root).unwrap(),
            PointerContext {
                app: None,
                target: PointerTarget::Desktop
            }
        );
        assert_eq!(context_on_connection(&conn, x11rb::NONE), None);

        let frame = conn.generate_id().unwrap();
        let client = conn.generate_id().unwrap();
        for (id, parent, y) in [(frame, root, 5), (client, frame, 25)] {
            conn.create_window(
                x11rb::COPY_DEPTH_FROM_PARENT,
                id,
                parent,
                5,
                y,
                200,
                140,
                0,
                WindowClass::INPUT_OUTPUT,
                x11rb::COPY_FROM_PARENT,
                &CreateWindowAux::new(),
            )
            .unwrap()
            .check()
            .unwrap();
            conn.map_window(id).unwrap().check().unwrap();
        }
        // An unregistered frame is an obstacle, not desktop behind it.
        assert_eq!(context_on_connection(&conn, root), None);
        let client_list = atom(&conn, b"_NET_CLIENT_LIST_STACKING").unwrap();
        conn.change_property32(
            PropMode::REPLACE,
            root,
            client_list,
            AtomEnum::WINDOW,
            &[client],
        )
        .unwrap()
        .check()
        .unwrap();
        conn.change_property8(
            PropMode::REPLACE,
            client,
            AtomEnum::WM_CLASS,
            AtomEnum::STRING,
            b"instance\0ProfileClass\0",
        )
        .unwrap()
        .check()
        .unwrap();
        let pid = atom(&conn, b"_NET_WM_PID").unwrap();
        // Missing owner metadata still does not mean desktop.
        assert_eq!(context_on_connection(&conn, root), None);
        conn.change_property32(PropMode::REPLACE, client, pid, AtomEnum::CARDINAL, &[731])
            .unwrap()
            .check()
            .unwrap();
        let expected = PointerTarget::Window {
            process_id: 731,
            window_id: u64::from(client),
        };
        // Pointer is on the frame titlebar, outside the client content.
        assert_eq!(
            context_on_connection(&conn, root).unwrap(),
            PointerContext {
                app: Some(ForegroundApp::unnamed("ProfileClass".into())),
                target: expected,
            }
        );

        let window_type = atom(&conn, b"_NET_WM_WINDOW_TYPE").unwrap();
        let desktop_type = atom(&conn, b"_NET_WM_WINDOW_TYPE_DESKTOP").unwrap();
        conn.change_property32(
            PropMode::REPLACE,
            client,
            window_type,
            AtomEnum::ATOM,
            &[desktop_type],
        )
        .unwrap()
        .check()
        .unwrap();
        assert_eq!(
            context_on_connection(&conn, root).unwrap(),
            PointerContext {
                app: None,
                target: PointerTarget::Desktop
            }
        );

        verify_focus_and_popup(&conn, root, client, expected);
    }

    fn verify_focus_and_popup(
        conn: &RustConnection,
        root: Window,
        client: Window,
        expected: PointerTarget,
    ) {
        let other = conn.generate_id().unwrap();
        conn.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            other,
            root,
            300,
            200,
            80,
            60,
            0,
            WindowClass::INPUT_OUTPUT,
            x11rb::COPY_FROM_PARENT,
            &CreateWindowAux::new(),
        )
        .unwrap()
        .check()
        .unwrap();
        let pid = atom(conn, b"_NET_WM_PID").unwrap();
        conn.change_property32(PropMode::REPLACE, other, pid, AtomEnum::CARDINAL, &[731])
            .unwrap()
            .check()
            .unwrap();
        let active = atom(conn, b"_NET_ACTIVE_WINDOW").unwrap();
        conn.change_property32(PropMode::REPLACE, root, active, AtomEnum::WINDOW, &[other])
            .unwrap()
            .check()
            .unwrap();
        assert_eq!(
            focused_target(conn, root),
            Some(PointerTarget::Window {
                process_id: 731,
                window_id: u64::from(other)
            })
        );
        assert_ne!(focused_target(conn, root), Some(expected));
        conn.change_property32(PropMode::REPLACE, root, active, AtomEnum::WINDOW, &[client])
            .unwrap()
            .check()
            .unwrap();
        assert_eq!(focused_target(conn, root), Some(expected));

        // An unmanaged popup covers the desktop client: never look through it.
        conn.configure_window(
            other,
            &x11rb::protocol::xproto::ConfigureWindowAux::new().x(0).y(0),
        )
        .unwrap()
        .check()
        .unwrap();
        conn.map_window(other).unwrap().check().unwrap();
        assert_eq!(context_on_connection(conn, root), None);
    }
}
