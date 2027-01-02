//! Keyboard Fn-lock read-back state.

use serde::{Deserialize, Serialize};

/// Crosses the agent↔GUI IPC, so field order is wire format — changes require
/// a `PROTOCOL_VERSION` bump (guarded by `openlogi-ipc/tests/wire_format.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FnLockState {
    /// `true` when a bare F-key sends F1–F12 and Fn+F-key the printed
    /// function; `false` when the printed function comes first.
    pub fn_lock: bool,
    /// The firmware default for this host, before any software or Fn+Esc
    /// change. `None` when the keyboard does not report one: the original
    /// `0x40a0` feature carries only the current state.
    pub default_fn_lock: Option<bool>,
}
