//! A private Xvfb display for the X11 tests. Nothing here reads `DISPLAY`, so a
//! test can never touch the developer's own session.
#![expect(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::missing_panics_doc,
    clippy::must_use_candidate,
    clippy::undocumented_unsafe_blocks,
    reason = "isolated test display harness; failures panic rather than touching the developer session"
)]

use std::io::{BufRead as _, BufReader};
use std::process::{Child, Command, Stdio};

use x11rb::connection::Connection as _;
use x11rb::protocol::xproto::Window;
use x11rb::rust_connection::RustConnection;

/// One isolated Xvfb server, killed and reaped on drop.
pub struct XServer {
    child: Child,
    display: String,
}

impl XServer {
    pub fn display(&self) -> &str {
        &self.display
    }

    pub fn start() -> Self {
        // Own the child before reading its display number, so a failed read
        // still stops the server.
        let mut server = Self {
            child: Command::new("Xvfb")
                .args([
                    "-displayfd",
                    "1",
                    "-screen",
                    "0",
                    "640x480x24",
                    "-nolisten",
                    "tcp",
                ])
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .expect("start Xvfb"),
            display: String::new(),
        };
        let mut number = String::new();
        BufReader::new(server.child.stdout.take().unwrap())
            .read_line(&mut number)
            .unwrap();
        server.display = format!(":{}", number.trim());
        server
    }

    /// Open a new client connection, returned with its screen's root window.
    #[cfg_attr(not(test), expect(dead_code, reason = "X11 integration tests only"))]
    pub(crate) fn connect(&self) -> (RustConnection, Window) {
        let (conn, screen) = RustConnection::connect(Some(&self.display)).unwrap();
        let root = conn.setup().roots[screen].root;
        (conn, root)
    }
}

impl Drop for XServer {
    fn drop(&mut self) {
        self.child.kill().expect("stop private Xvfb server");
        self.child.wait().expect("reap private Xvfb server");
    }
}

/// Owns one private Xvfb display and restores the caller's X11 env on drop.
pub struct IsolatedX11Display {
    _server: XServer,
    saved_display: Option<std::ffi::OsString>,
    saved_session_type: Option<std::ffi::OsString>,
    saved_wayland: Option<std::ffi::OsString>,
}

impl IsolatedX11Display {
    pub fn start() -> Self {
        let server = XServer::start();
        let saved_display = std::env::var_os("DISPLAY");
        let saved_session_type = std::env::var_os("XDG_SESSION_TYPE");
        let saved_wayland = std::env::var_os("WAYLAND_DISPLAY");
        // SAFETY: integration tests run serially and restore before other tests
        // read session env.
        unsafe {
            std::env::set_var("DISPLAY", server.display());
            std::env::set_var("XDG_SESSION_TYPE", "x11");
            std::env::remove_var("WAYLAND_DISPLAY");
        }
        Self {
            _server: server,
            saved_display,
            saved_session_type,
            saved_wayland,
        }
    }
}

impl Drop for IsolatedX11Display {
    fn drop(&mut self) {
        unsafe {
            match &self.saved_display {
                Some(value) => std::env::set_var("DISPLAY", value),
                None => std::env::remove_var("DISPLAY"),
            }
            match &self.saved_session_type {
                Some(value) => std::env::set_var("XDG_SESSION_TYPE", value),
                None => std::env::remove_var("XDG_SESSION_TYPE"),
            }
            match &self.saved_wayland {
                Some(value) => std::env::set_var("WAYLAND_DISPLAY", value),
                None => std::env::remove_var("WAYLAND_DISPLAY"),
            }
        }
    }
}
