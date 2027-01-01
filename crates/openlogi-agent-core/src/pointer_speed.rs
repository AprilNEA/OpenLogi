//! Pointer speed and precision mode of the mice whose speed OpenLogi sets.
//!
//! A mouse sets its speed in one of two ways, as in Logi Options+. HID++
//! `0x2205` scales its movement ([`Capabilities::pointer_scaling`]): the
//! "scaled" mice, such as the MX Ergo. Otherwise its sensor DPI sets the
//! speed (`0x2201` / `0x2202`, [`Capabilities::pointer`]): the "DPI" mice.
//! A mouse with both is a DPI mouse, as in Logi Options+.
//!
//! Precision mode follows Logi Options+. A press of a button bound to
//! [`Action::TogglePrecisionMode`] turns it on, and the mouse moves at its
//! slowest speed: [`PointerSpeed::MIN`], or the lowest DPI its sensor lists.
//! The next press turns it off, and the mouse returns to its saved speed or
//! DPI. When none is saved, it returns to its default: 1× for a scaled mouse,
//! the sensor's default DPI for a DPI mouse. Two other events end the mode:
//! a speed or DPI the settings app writes, and a config reload that changes
//! the mouse's saved speed or DPI or its button assignments. A DPI preset
//! press ends it on a DPI mouse too.
//!
//! The DPI LED shows the mode on a mouse with a `0x1300` LED of type DPI, as
//! in Logi Options+: every write that sets the precision speed lights it,
//! and every write that ends the precision speed darkens it. The other
//! writes leave the LED alone, so a mouse that never used precision mode
//! keeps the LED behavior of its firmware.
//!
//! The mode lives in the agent process only. It survives a reconnect,
//! because the reconnect reapply writes the precision speed while the mode is
//! on. When the mode ends, by a press or a reload, online or offline, the
//! mouse is owed its saved speed or its default. Every reconnect pass writes
//! it until one write of it lands, so a write lost to a sleeping mouse does
//! not leave it slow. The mode does not survive an agent restart: the new
//! agent writes the saved speed or DPI, and a mouse with none saved stays at
//! the precision speed until its button is pressed twice.
//!
//! Every pointer-speed write is numbered in one `WriteOrder`, and each
//! number is taken under the lock that reads or changes the mode. The newest
//! number therefore always carries the newest state, and an older write that
//! has not reached the mouse yet is skipped. For a DPI mouse, the DPI writes
//! of the settings app and of the DPI preset actions take numbers too.
//!
//! [`Capabilities::pointer_scaling`]: openlogi_core::device::Capabilities::pointer_scaling
//! [`Capabilities::pointer`]: openlogi_core::device::Capabilities::pointer
//! [`Action::TogglePrecisionMode`]: openlogi_core::binding::Action::TogglePrecisionMode

use openlogi_core::config::ConfigKey;
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, MutexGuard, PoisonError};

use openlogi_core::hid::{DeviceRoute, Dpi, PointerSpeed};
use openlogi_hid::DpiTarget;

use crate::hardware::{WriteOrder, WriteTicket};

/// The precision mode of every mouse whose speed OpenLogi sets, and the
/// order of its pointer-speed writes.
#[derive(Default)]
pub struct PointerSpeeds {
    order: WriteOrder,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// The target of a press that names no device.
    selected: Option<ConfigKey>,
    online: HashMap<ConfigKey, OnlineMouse>,
    /// Also holds mice that are offline.
    precision: HashSet<ConfigKey>,
    /// Mice that may still move at the precision speed: their precision mode ended,
    /// and no write of their own speed has landed since. A reconnect writes such a
    /// mouse even when nothing is saved. Each entry has a generation, so a write
    /// that lands late cannot clear a newer entry.
    restore: HashMap<ConfigKey, u64>,
    restore_generation: u64,
}

impl State {
    fn owe_restore(&mut self, key: &ConfigKey) -> Restore {
        self.restore_generation += 1;
        self.restore.insert(key.to_owned(), self.restore_generation);
        Restore {
            key: key.to_owned(),
            generation: self.restore_generation,
        }
    }

    fn pending_restore(&self, key: &ConfigKey) -> Option<Restore> {
        self.restore.get(key).map(|&generation| Restore {
            key: key.to_owned(),
            generation,
        })
    }
}

struct OnlineMouse {
    route: DeviceRoute,
    saved: SavedSpeed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SavedSpeed {
    Scaled(Option<PointerSpeed>),
    Dpi(Option<Dpi>),
}

impl SavedSpeed {
    const fn precision(self) -> SpeedTarget {
        match self {
            Self::Scaled(_) => SpeedTarget::Scaled(PointerSpeed::MIN),
            Self::Dpi(_) => SpeedTarget::Dpi(DpiTarget::Lowest),
        }
    }

    fn restored(self) -> SpeedTarget {
        match self {
            Self::Scaled(saved) => SpeedTarget::Scaled(saved.unwrap_or_default()),
            Self::Dpi(saved) => {
                SpeedTarget::Dpi(saved.map_or(DpiTarget::Default, DpiTarget::Value))
            }
        }
    }

    const fn value(self) -> Option<SpeedTarget> {
        match self {
            Self::Scaled(Some(speed)) => Some(SpeedTarget::Scaled(speed)),
            Self::Dpi(Some(dpi)) => Some(SpeedTarget::Dpi(DpiTarget::Value(dpi))),
            Self::Scaled(None) | Self::Dpi(None) => None,
        }
    }

    const fn same_kind(self, other: Self) -> bool {
        matches!(
            (self, other),
            (Self::Scaled(_), Self::Scaled(_)) | (Self::Dpi(_), Self::Dpi(_))
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SpeedTarget {
    Scaled(PointerSpeed),
    Dpi(DpiTarget),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PrecisionPress {
    Assigned,
    /// [`Action::CycleDpiPresets`](openlogi_core::binding::Action::CycleDpiPresets)
    /// on a scaled mouse, which has no DPI to cycle: its DPI button is its
    /// precision button.
    DpiButton,
}

pub(crate) struct SpeedMouse {
    pub(crate) key: ConfigKey,
    pub(crate) route: DeviceRoute,
    pub(crate) saved: SavedSpeed,
}

pub(crate) struct SpeedWrite {
    pub(crate) route: DeviceRoute,
    pub(crate) target: SpeedTarget,
    pub(crate) ticket: WriteTicket,
    pub(crate) precision: PrecisionChange,
}

pub(crate) struct SpeedPlace {
    pub(crate) route: DeviceRoute,
    pub(crate) ticket: WriteTicket,
    pub(crate) precision: PrecisionChange,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PrecisionChange {
    Unchanged,
    Begins,
    Ends(Restore),
}

impl PrecisionChange {
    pub(crate) fn led(&self) -> Option<bool> {
        match self {
            Self::Unchanged => None,
            Self::Begins => Some(true),
            Self::Ends(_) => Some(false),
        }
    }

    pub(crate) fn restore(&self) -> Option<&Restore> {
        match self {
            Self::Ends(restore) => Some(restore),
            Self::Unchanged | Self::Begins => None,
        }
    }

    /// Only a write that landed may settle the restore it carries.
    pub(crate) fn applied(self, speeds: &PointerSpeeds) {
        if let Self::Ends(restore) = self {
            speeds.restored(&restore);
        }
    }
}

impl SpeedPlace {
    pub(crate) fn aimed(self, target: SpeedTarget) -> SpeedWrite {
        let Self {
            route,
            ticket,
            precision,
        } = self;
        SpeedWrite {
            route,
            target,
            ticket,
            precision,
        }
    }
}

impl SpeedWrite {
    pub(crate) fn dpi(&self) -> Option<Dpi> {
        match self.target {
            SpeedTarget::Dpi(DpiTarget::Value(dpi)) => Some(dpi),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Restore {
    key: ConfigKey,
    generation: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ReloadChange {
    pub(crate) speed: bool,
    pub(crate) assignments: bool,
}

impl ReloadChange {
    /// As in Logi Options+.
    fn ends_precision(self) -> bool {
        self.speed || self.assignments
    }
}

impl PointerSpeeds {
    /// The precision mode of every mouse is kept, online or not, so a mouse that
    /// reconnects comes back in the mode it left in.
    pub(crate) fn publish(
        &self,
        selected: Option<&ConfigKey>,
        mice: impl IntoIterator<Item = SpeedMouse>,
    ) {
        let mut state = self.lock();
        state.selected = selected.cloned();
        state.online = mice
            .into_iter()
            .map(|mouse| {
                let SpeedMouse { key, route, saved } = mouse;
                (key, OnlineMouse { route, saved })
            })
            .collect();
    }

    /// The returned `bool` is whether the mode is now on. `None` when the device is
    /// not an online mouse that `press` acts on.
    pub(crate) fn toggle_precision(
        &self,
        key: Option<&ConfigKey>,
        press: PrecisionPress,
    ) -> Option<(bool, SpeedWrite)> {
        let mut state = self.lock();
        let key = key.or(state.selected.as_ref())?.to_owned();
        let mouse = state.online.get(&key)?;
        let (route, saved) = (mouse.route.clone(), mouse.saved);
        if press == PrecisionPress::DpiButton && !matches!(saved, SavedSpeed::Scaled(_)) {
            return None;
        }
        if state.precision.remove(&key) {
            // The mouse stays owed its speed until this write lands.
            let restore = state.owe_restore(&key);
            let write = self.write(route, saved.restored(), Some(restore));
            Some((false, write))
        } else {
            state.restore.remove(&key);
            state.precision.insert(key);
            Some((true, self.precision_write(route, saved)))
        }
    }

    /// The write is numbered like every other pointer-speed write, so a
    /// precision press or a settings-app write made while it waits for the
    /// mouse supersedes it. The volatile reapply therefore leaves out the DPI
    /// of a mouse this returns a write for.
    pub(crate) fn reapply(
        &self,
        key: &ConfigKey,
        route: &DeviceRoute,
        saved: SavedSpeed,
    ) -> Option<SpeedWrite> {
        let state = self.lock();
        if state.precision.contains(key) {
            return Some(self.precision_write(route.clone(), saved));
        }
        let Some(restore) = state.pending_restore(key) else {
            return saved
                .value()
                .map(|target| self.write(route.clone(), target, None));
        };
        Some(self.write(route.clone(), saved.restored(), Some(restore)))
    }

    /// Clears the pending restore unless a newer reload replaced it.
    fn restored(&self, restore: &Restore) {
        let mut state = self.lock();
        if state.restore.get(&restore.key) == Some(&restore.generation) {
            state.restore.remove(&restore.key);
        }
    }

    /// `saved` becomes the value precision mode returns to until the next reload.
    ///
    /// A mouse whose precision speed the write ends stays owed a restore
    /// until a write lands, as after a press: a newer write that supersedes
    /// this one then settles it and darkens the LED.
    pub(crate) fn app_write(&self, route: &DeviceRoute, saved: SavedSpeed) -> SpeedPlace {
        let mut state = self.lock();
        let keys: Vec<ConfigKey> = state
            .online
            .iter()
            .filter(|(_, mouse)| mouse.route == *route && mouse.saved.same_kind(saved))
            .map(|(key, _)| key.clone())
            .collect();
        let mut restore = None;
        for key in keys {
            let was_on = state.precision.remove(&key);
            if was_on || state.restore.contains_key(&key) {
                restore = Some(state.owe_restore(&key));
            }
            if let Some(mouse) = state.online.get_mut(&key) {
                mouse.saved = saved;
            }
        }
        self.place(route.clone(), restore)
    }

    /// `own` is the restore the shift's own write carries, from ending precision
    /// mode as it began; the restore takes it over, since its place skips that
    /// write if it still waits. `None` while precision mode is on or a newer end of
    /// it is owed: that write sets the DPI, and a later place would skip it.
    pub(crate) fn shift_restore(
        &self,
        key: &ConfigKey,
        route: &DeviceRoute,
        own: Option<&Restore>,
    ) -> Option<SpeedPlace> {
        let state = self.lock();
        let restore = state.pending_restore(key);
        if state.precision.contains(key) || restore.is_some() && restore.as_ref() != own {
            return None;
        }
        Some(self.place(route.clone(), restore))
    }

    /// Entering host mode again loads the stored profile's DPI, so the mouse is
    /// owed the write a reconnect owes.
    pub(crate) fn host_mode_write(&self, key: &ConfigKey) -> Option<SpeedWrite> {
        let (route, saved) = {
            let state = self.lock();
            let mouse = state.online.get(key)?;
            (mouse.route.clone(), mouse.saved)
        };
        self.reapply(key, &route, saved)
    }

    /// The write settles the restore the mouse is owed, as a write of its own speed
    /// does, but leaves its saved DPI as it is.
    pub(crate) fn preset_write(&self, route: &DeviceRoute, dpi: Dpi) -> SpeedWrite {
        self.preset_place(route)
            .aimed(SpeedTarget::Dpi(DpiTarget::Value(dpi)))
    }

    /// For a [`Self::preset_write`] whose DPI is picked only once the mouse has
    /// been read.
    pub(crate) fn preset_place(&self, route: &DeviceRoute) -> SpeedPlace {
        let mut state = self.lock();
        let key = state
            .online
            .iter()
            .find(|(_, mouse)| mouse.route == *route && matches!(mouse.saved, SavedSpeed::Dpi(_)))
            .map(|(key, _)| key.clone());
        let restore = key.and_then(|key| {
            if state.precision.remove(&key) {
                Some(state.owe_restore(&key))
            } else {
                state.pending_restore(&key)
            }
        });
        self.place(route.clone(), restore)
    }

    /// An online DPI mouse whose DPI alone changed gets a write only when it is
    /// owed a restore: a reload never wrote a changed DPI before precision mode,
    /// and still does not.
    pub(crate) fn reload(
        &self,
        change: impl Fn(&ConfigKey) -> ReloadChange,
        mice: impl IntoIterator<Item = SpeedMouse>,
    ) -> Vec<SpeedWrite> {
        let mut state = self.lock();
        let mut ended: HashSet<ConfigKey> = state
            .precision
            .extract_if(|key| change(key).ends_precision())
            .collect();
        // The writes are numbered while the lock is held, as every write is.
        let writes = mice
            .into_iter()
            .filter_map(|SpeedMouse { key, route, saved }| {
                let (target, restore) = if ended.remove(&key) {
                    (saved.restored(), Some(state.owe_restore(&key)))
                } else if change(&key).speed {
                    // A pending restore rides on this write: the default
                    // when the value was removed, since the mouse may still
                    // be slow.
                    match (state.pending_restore(&key), saved) {
                        (Some(restore), saved) => (saved.restored(), Some(restore)),
                        (None, SavedSpeed::Scaled(speed)) => (SpeedTarget::Scaled(speed?), None),
                        (None, SavedSpeed::Dpi(_)) => return None,
                    }
                } else {
                    return None;
                };
                Some(self.write(route, target, restore))
            })
            .collect();
        // What is left of `ended` is offline: its reconnect owes the write.
        for key in ended {
            state.owe_restore(&key);
        }
        writes
    }

    #[cfg(test)]
    pub(crate) fn restore_pending(&self, key: &ConfigKey) -> bool {
        self.lock().restore.contains_key(key)
    }

    #[cfg(test)]
    pub(crate) fn precision(&self, key: &ConfigKey) -> bool {
        self.lock().precision.contains(key)
    }

    fn write(
        &self,
        route: DeviceRoute,
        target: SpeedTarget,
        restore: Option<Restore>,
    ) -> SpeedWrite {
        self.place(route, restore).aimed(target)
    }

    /// Settling a restore ends precision mode, so the LED goes dark.
    fn place(&self, route: DeviceRoute, restore: Option<Restore>) -> SpeedPlace {
        let ticket = self.order.request(&route);
        SpeedPlace {
            route,
            ticket,
            precision: restore.map_or(PrecisionChange::Unchanged, PrecisionChange::Ends),
        }
    }

    fn precision_write(&self, route: DeviceRoute, saved: SavedSpeed) -> SpeedWrite {
        let ticket = self.order.request(&route);
        SpeedWrite {
            route,
            target: saved.precision(),
            ticket,
            precision: PrecisionChange::Begins,
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // A few maps that every method rewrites whole entries of: a panic
        // mid-update leaves at worst one mouse in the wrong mode, which the
        // next press fixes.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests;
