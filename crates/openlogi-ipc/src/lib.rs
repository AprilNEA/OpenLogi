//! This is a leaf crate — it depends on `openlogi-core` and nothing else
//! internal to the workspace — so the GUI (a pure IPC client) can pull in the
//! wire contract without linking `openlogi-hid`/`hidpp`/`async-hid`.

pub mod client;
mod ipc;
#[cfg(any(test, feature = "test-support"))]
pub mod testing;
pub mod transport;

pub use ipc::*;
