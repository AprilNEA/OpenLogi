//! The virtual gamepads that stand for mice: the controller a mouse's
//! gamepad-mapped buttons press
//! ([`Action::GamepadButton`](openlogi_core::binding::Action::GamepadButton)),
//! and the rumble games send back to it.
//!
//! Linux creates each through uinput, laid out as the `xpad` driver lays out
//! an Xbox controller so SDL, Steam and browsers map it without a database
//! entry, and reports the force feedback games upload to it as [`Rumble`].
//! macOS creates each as an `IOHIDUserDevice` with the agent's HID
//! virtual-device entitlement. macOS gamepad consumers send rumble only to
//! controllers they know by vendor and product ID, so it presents itself as
//! a wired DualShock 4 and reports the rumble hosts write to it as
//! [`Rumble`].
//! Windows cannot create a HID device without a driver; see
//! [`VIRTUAL_GAMEPAD_SUPPORTED`](openlogi_core::binding::VIRTUAL_GAMEPAD_SUPPORTED).
//!
//! A mouse's pad exists while its [`VirtualGamepad`] lives. Buttons go down
//! through [`press_gamepad_hold`] and up when the returned guard drops. A
//! report the device rejects removes that pad for the rest of the
//! installation: every guard still out then releases nothing.

#[cfg(target_os = "linux")]
#[expect(
    unsafe_code,
    reason = "polling the uinput descriptor next to a stop pipe is libc FFI"
)]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(test)]
mod tests;

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use openlogi_core::binding::GamepadButton;

use super::HoldOwners;

/// Rumble a game asked the virtual gamepad for.
///
/// The magnitudes are those of a dual-motor controller, as the Linux force
/// feedback API and the Gamepad API carry them: the heavy, low-frequency
/// motor and the light, high-frequency one, each `0..=u16::MAX`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rumble {
    /// The heavy motor's magnitude.
    pub strong: u16,
    /// The light motor's magnitude.
    pub weak: u16,
    /// How long it lasts, or `None` until the next [`Rumble`] replaces it.
    pub duration: Option<Duration>,
}

impl Rumble {
    /// Stop rumbling.
    pub const OFF: Self = Self {
        strong: 0,
        weak: 0,
        duration: None,
    };

    /// Whether this asks for no rumble at all.
    #[must_use]
    pub const fn is_off(self) -> bool {
        self.strong == 0 && self.weak == 0
    }
}

/// Where a gamepad reports rumble: called from the thread that reads the
/// device, once per change.
pub type RumbleSink = Box<dyn Fn(Rumble) + Send + 'static>;

/// The buttons the device reports down, one bit per
/// [`GamepadButton::index`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Buttons(u16);

impl Buttons {
    const fn bit(button: GamepadButton) -> u16 {
        1 << button.index()
    }

    fn set(&mut self, button: GamepadButton, down: bool) {
        if down {
            self.0 |= Self::bit(button);
        } else {
            self.0 &= !Self::bit(button);
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    const fn contains(self, button: GamepadButton) -> bool {
        self.0 & Self::bit(button) != 0
    }
}

/// Where button state goes: the platform device, or a recorder in tests.
trait Sink: Send {
    /// Report `buttons` as the whole state of the pad.
    fn send(&mut self, buttons: Buttons) -> Result<(), SendError>;
}

/// The device rejected a report.
#[derive(Debug)]
struct SendError(String);

impl fmt::Display for SendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// An installed pad and the installation it belongs to.
struct Installed {
    id: u64,
    /// The mouse the pad stands for.
    key: String,
    sink: Box<dyn Sink>,
    /// Who holds each button down: the one record of the pad's state. The
    /// device reports exactly the held buttons, since a report it rejects
    /// removes the pad with its record.
    owners: HoldOwners<GamepadButton>,
}

impl Installed {
    /// The buttons the device reports down.
    fn buttons(&self) -> Buttons {
        let mut buttons = Buttons::default();
        for &button in GamepadButton::ALL {
            buttons.set(button, self.owners.holds(button));
        }
        buttons
    }

    /// Report the held buttons after an edge. `false` when the device
    /// rejected the report, after which the pad must be removed.
    fn report(&mut self) -> bool {
        match self.sink.send(self.buttons()) {
            Ok(()) => true,
            Err(error) => {
                tracing::warn!(%error, key = %self.key, "virtual gamepad rejected a report — removing it");
                false
            }
        }
    }
}

/// The installed pads, one per mouse at most.
#[derive(Default)]
struct Pads(Vec<Installed>);

impl Pads {
    fn by_key(&mut self, key: &str) -> Option<&mut Installed> {
        self.0.iter_mut().find(|pad| pad.key == key)
    }

    fn only(&mut self) -> Option<&mut Installed> {
        match self.0.as_mut_slice() {
            [only] => Some(only),
            _ => None,
        }
    }

    fn by_id(&mut self, id: u64) -> Option<&mut Installed> {
        self.0.iter_mut().find(|pad| pad.id == id)
    }

    fn holds(&self, id: u64) -> bool {
        self.0.iter().any(|pad| pad.id == id)
    }

    fn remove(&mut self, id: u64) -> Option<Installed> {
        let index = self.0.iter().position(|pad| pad.id == id)?;
        Some(self.0.swap_remove(index))
    }
}

/// The process's pads.
static PADS: Mutex<Pads> = Mutex::new(Pads(Vec::new()));

/// The identity the next installation takes.
static NEXT_ID: AtomicU64 = AtomicU64::new(0);

fn lock_pads() -> MutexGuard<'static, Pads> {
    // Each pad records which buttons its device reports down; a panic
    // elsewhere leaves that record as consistent as the device.
    PADS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One mouse's virtual gamepad, present for as long as this value lives.
///
/// Dropping the value reports every button released and removes the device.
/// Keep it until every worker that can press its buttons has stopped.
#[derive(Debug)]
#[must_use = "dropping the value removes the virtual gamepad again"]
pub struct VirtualGamepad {
    /// The installation this value removes on drop.
    id: u64,
}

impl VirtualGamepad {
    /// Create the pad that stands for the mouse `key`. `on_rumble` hears
    /// every rumble change a game sends to it, on a thread of the device's
    /// own.
    ///
    /// Returns `None` when this platform has no virtual gamepad, when the
    /// process may not create one (no `/dev/uinput` access, or no HID
    /// virtual-device entitlement on macOS), or when `key` already has one.
    pub fn install(key: &str, on_rumble: RumbleSink) -> Option<Self> {
        let mut pads = lock_pads();
        if pads.by_key(key).is_some() {
            tracing::warn!(key, "this mouse already has a virtual gamepad");
            return None;
        }
        let sink = create(on_rumble)?;
        tracing::info!(key, "virtual gamepad installed");
        Some(Self::occupy(&mut pads, key, sink))
    }

    /// Add `sink` to `pads` as `key`'s new installation.
    fn occupy(pads: &mut Pads, key: &str, sink: Box<dyn Sink>) -> Self {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        pads.0.push(Installed {
            id,
            key: key.to_owned(),
            sink,
            owners: HoldOwners::default(),
        });
        Self { id }
    }

    /// Whether this installation's device is still present. It goes away
    /// for good once it rejects a report.
    #[must_use]
    pub fn is_active(&self) -> bool {
        lock_pads().holds(self.id)
    }
}

impl Drop for VirtualGamepad {
    fn drop(&mut self) {
        let mut pads = lock_pads();
        if let Some(mut installed) = pads.remove(self.id) {
            if installed.buttons() != Buttons::default() {
                // Release under the lock so no edge sees the pad gone while
                // a game still reads a button down.
                let _ = installed.sink.send(Buttons::default());
            }
            tracing::info!(key = %installed.key, "virtual gamepad removed");
        }
    }
}

/// One virtual gamepad button held down, released exactly once when
/// dropped.
///
/// Keep it with the physical press, like [`HeldMouseButton`](super::HeldMouseButton).
/// Overlapping holds of one button share its down edge: only the last owner
/// to drop releases it.
#[derive(Debug)]
#[must_use = "dropping the held gamepad button immediately releases it"]
pub struct HeldGamepadButton {
    button: GamepadButton,
    /// The installation that pressed it. A pad removed meanwhile, or
    /// replaced, is not this guard's to release.
    id: u64,
}

impl Drop for HeldGamepadButton {
    fn drop(&mut self) {
        let mut pads = lock_pads();
        let Some(installed) = pads.by_id(self.id) else {
            return;
        };
        if installed.owners.release(self.button) && !installed.report() {
            pads.remove(self.id);
        }
    }
}

/// Press `button` on the virtual gamepad of the mouse `key` and return its
/// release owner, or `None` when that mouse has no pad or it rejected the
/// press.
///
/// A press the OS input hook delivered names no mouse; it presses the only
/// pad, and nothing while several are installed.
///
/// Keep the returned [`HeldGamepadButton`] until the physical press ends.
#[must_use = "dropping the held gamepad button immediately releases it"]
pub fn press_gamepad_hold(key: Option<&str>, button: GamepadButton) -> Option<HeldGamepadButton> {
    let mut pads = lock_pads();
    let installed = match key {
        Some(key) => pads.by_key(key)?,
        None => pads.only()?,
    };
    let id = installed.id;
    if installed.owners.press(button) && !installed.report() {
        pads.remove(id);
        return None;
    }
    Some(HeldGamepadButton { button, id })
}

#[cfg(target_os = "linux")]
fn create(on_rumble: RumbleSink) -> Option<Box<dyn Sink>> {
    match linux::Pad::create(on_rumble) {
        Ok(pad) => Some(Box::new(pad)),
        Err(error) => {
            tracing::warn!(%error, "could not create the virtual gamepad through uinput");
            None
        }
    }
}

#[cfg(target_os = "macos")]
fn create(on_rumble: RumbleSink) -> Option<Box<dyn Sink>> {
    let pad = macos::Pad::create(on_rumble);
    if pad.is_none() {
        tracing::info!(
            "virtual gamepad unavailable (no com.apple.developer.hid.virtual.device \
             entitlement?); gamepad buttons do nothing"
        );
    }
    Some(Box::new(pad?))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn create(_on_rumble: RumbleSink) -> Option<Box<dyn Sink>> {
    tracing::debug!("this platform has no virtual gamepad");
    None
}
