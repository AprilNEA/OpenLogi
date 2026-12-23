//! Headset inactive time — how many minutes of silence the headset waits
//! before it auto-sleeps. Pure data, no I/O.
//!
//! The Centurion driver reads and writes the setting
//! (`openlogi_device::write::centurion`), and the GUI slider takes its range
//! from the bound here.

/// The longest inactive time a headset accepts, in minutes. The Centurion
/// driver refuses a write above this ceiling before any device I/O, and the
/// GUI slider never offers one; `0` — never sleep — is valid.
pub const INACTIVE_TIME_MAX_MINUTES: u8 = 90;
