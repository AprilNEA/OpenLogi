//! DPI-cycle state shared with background action dispatch.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use openlogi_hid::{DeviceRoute, Dpi, DpiCapabilities};

/// Per-device DPI-cycle states plus the GUI's current selection.
///
/// HID++ capture dispatch resolves against the device an event arrived on; the
/// OS hook cannot attribute an event to a device, so it dispatches against the
/// selection — the same behavior the runtime had when this was a single state.
#[derive(Debug, Clone, Default)]
pub struct DpiCycles {
    /// Config key of the GUI-selected device (the OS hook's dispatch target).
    pub selected: Option<String>,
    /// One cycle state per online device, keyed by config key.
    pub by_key: HashMap<String, DpiCycleState>,
    /// The order of the wheel-mode changes made to each device, which outlives
    /// the rebuilds of `by_key`.
    pub smartshift_order: SmartShiftOrder,
}

impl DpiCycles {
    /// The state for `key`, falling back to the selected device when `key` is
    /// `None` (the OS hook path).
    pub fn state_for(&mut self, key: Option<&str>) -> Option<&mut DpiCycleState> {
        let key = key.or(self.selected.as_deref())?;
        self.by_key.get_mut(key)
    }

    /// The config key, DPI and write target of a held DPI shift on `key`
    /// (same fallback as [`Self::state_for`]).
    #[must_use]
    pub fn target_for_shift(&self, key: Option<&str>) -> Option<(&str, Dpi, DeviceRoute)> {
        let key = key.or(self.selected.as_deref())?;
        let (key, state) = self.by_key.get_key_value(key)?;
        Some((key, state.lowest()?, state.target.clone()?))
    }

    /// The DPI config or an action last set on `key`'s sensor, when known.
    #[must_use]
    pub fn current(&self, key: &str) -> Option<Dpi> {
        self.by_key.get(key)?.current
    }

    /// `key`'s mouse was set back to its saved `dpi`; see
    /// [`DpiCycleState::reapplied`].
    pub fn reapplied(&mut self, key: &str, dpi: Dpi) {
        if let Some(state) = self.by_key.get_mut(key) {
            state.reapplied(dpi);
        }
    }

    /// `key`'s mouse reconnected at its onboard DPI, so a reading taken
    /// before is stale.
    pub(crate) fn reconnected(&mut self, key: &str) {
        if let Some(state) = self.by_key.get_mut(key) {
            state.before_shift = DpiBeforeShift::default();
        }
    }

    /// [`Self::reapplied`] for every mouse at `route`: the settings app
    /// writes by route, not by key.
    pub(crate) fn reapplied_at(&mut self, route: &DeviceRoute, dpi: Dpi) {
        for state in self.by_key.values_mut() {
            if state.target.as_ref() == Some(route) {
                state.reapplied(dpi);
            }
        }
    }

    /// The mouse at `route` rejected `dpi`. Each mouse there still holding
    /// it forgets it, so a DPI shift reads the mouse instead.
    pub(crate) fn rejected_at(&mut self, route: &DeviceRoute, dpi: Dpi) {
        for state in self.by_key.values_mut() {
            if state.target.as_ref() == Some(route) && state.current == Some(state.normalize(dpi)) {
                state.current = None;
            }
        }
    }

    /// The mouse the SmartShift toggle acts on for `key` (same fallback as
    /// [`Self::state_for`]) — only an online device OpenLogi manages has one —
    /// as published now: the toggle saves what it wrote under this identity,
    /// not under whichever device holds the route when it settles.
    #[must_use]
    pub fn toggle_target_for(&self, key: Option<&str>) -> Option<ToggleTarget> {
        let key = key.or(self.selected.as_deref())?;
        let (key, state) = self.by_key.get_key_value(key)?;
        Some(ToggleTarget {
            key: key.clone(),
            route: state.target.clone()?,
            unit: state.unit,
        })
    }
}

/// The order of the SmartShift changes made to each device: a toggle and a
/// choice from the menu, the CLI or the settings app (#2738).
///
/// Two things are ordered here, at the boundaries that serialize them:
///
/// - The wheel's writes, by a stamp each one takes while it holds the
///   device's transport turn. A change with the later stamp is what the wheel
///   holds, whatever order their tasks continue in afterwards.
/// - The saves of `config.toml`, by a lock per device that a save of a
///   choice holds from reading the file to saving it, and the save of a
///   toggle holds from checking the stamps to saving. A choice therefore
///   either finishes before the toggle checks, and is seen, or starts after
///   the toggle saved, and reads what it saved.
#[derive(Debug, Clone, Default)]
pub struct SmartShiftOrder(Arc<Mutex<OrderState>>);

#[derive(Debug, Default)]
struct OrderState {
    clock: u64,
    /// The stamp of the last choice made to the device at each route.
    chosen: HashMap<DeviceRoute, u64>,
    /// The toggles of the device at each route that wrote the wheel and have
    /// not finished saving it.
    toggling: HashMap<DeviceRoute, u32>,
    /// The save lock of the device at each route.
    saves: HashMap<DeviceRoute, Arc<tokio::sync::Mutex<()>>>,
}

impl SmartShiftOrder {
    fn state(&self) -> std::sync::MutexGuard<'_, OrderState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The wheel of the device at `route` was set by a choice, which is
    /// newer than every toggle stamped before.
    pub fn chosen(&self, route: &DeviceRoute) {
        // One acquisition, so a later stamp is never published before an
        // earlier one overwrites it.
        let mut state = self.state();
        state.clock += 1;
        let stamp = state.clock;
        state.chosen.insert(route.clone(), stamp);
    }

    /// A toggle wrote the wheel of the device at `route`: its stamp, later
    /// than every one before it. Taken while the transport turn of the write
    /// is held. The toggle is pending until [`Self::toggle_settled`].
    #[must_use]
    pub fn toggled(&self, route: &DeviceRoute) -> u64 {
        let mut state = self.state();
        state.clock += 1;
        *state.toggling.entry(route.clone()).or_default() += 1;
        state.clock
    }

    /// A toggle of the device at `route` finished saving, or never will.
    pub fn toggle_settled(&self, route: &DeviceRoute) {
        let mut state = self.state();
        if let Some(pending) = state.toggling.get_mut(route) {
            *pending -= 1;
            if *pending == 0 {
                state.toggling.remove(route);
            }
        }
    }

    /// Whether a toggle of the device at `route` wrote the wheel and has not
    /// finished saving it.
    #[must_use]
    pub fn toggle_pending(&self, route: &DeviceRoute) -> bool {
        self.state().toggling.contains_key(route)
    }

    /// Whether a choice was made to the device at `route` after `stamp`.
    #[must_use]
    pub fn chosen_since(&self, route: &DeviceRoute, stamp: u64) -> bool {
        self.state()
            .chosen
            .get(route)
            .is_some_and(|chosen| *chosen > stamp)
    }

    /// Hold the save lock of the device at `route`.
    pub async fn lock_saves(&self, route: &DeviceRoute) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = Arc::clone(self.state().saves.entry(route.clone()).or_default());
        lock.lock_owned().await
    }
}

/// The mouse a SmartShift toggle was dispatched to, as the agent knew it
/// then.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToggleTarget {
    /// Its config key.
    pub key: String,
    /// Where the toggle is written.
    pub route: DeviceRoute,
    /// Its `0x0003` unit ID, all zero when it never probed one.
    pub unit: [u8; 4],
}

/// The DPI a mouse had before a held DPI shift, read from its sensor when
/// config or an action never set one.
///
/// It is kept until a restore is written. A hold that supersedes a pending
/// restore then reuses it, where a fresh reading would be the shifted DPI.
#[derive(Debug, Clone, Default)]
pub(crate) struct DpiBeforeShift(Arc<Mutex<Option<Dpi>>>);

impl DpiBeforeShift {
    pub(crate) fn get(&self) -> Option<Dpi> {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn set(&self, dpi: Dpi) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(dpi);
    }

    pub(crate) fn clear(&self) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}

/// Shared state consumed by the OS hook thread and the DPI panel UI to
/// implement DPI preset cycling and direct preset selection actions.
///
/// `index` is the position of the *current* DPI (i.e. the one last set on the
/// device), not the next-to-fire. `cycle` advances and returns the new value.
#[derive(Debug, Clone, Default)]
pub struct DpiCycleState {
    pub presets: Vec<Dpi>,
    pub index: usize,
    pub target: Option<DeviceRoute>,
    /// The `0x0003` unit ID of the device at `target`, all zero when it never
    /// probed one.
    pub unit: [u8; 4],
    pub capabilities: Option<DpiCapabilities>,
    /// The sensor DPI last set through config or an action, when known.
    pub current: Option<Dpi>,
    /// The configured DPI this state was built from.
    pub committed: Option<Dpi>,
    /// The DPI the mouse had before a held DPI shift. It goes with this
    /// state when the mouse goes offline, and [`DpiCycles::reconnected`]
    /// replaces it.
    pub(crate) before_shift: DpiBeforeShift,
}

impl DpiCycleState {
    /// Advance to the next preset (wrapping last → first) and return the new
    /// DPI + the device target to write to. Returns `None` if `presets` is
    /// empty.
    pub fn cycle(&mut self) -> Option<(Dpi, Option<DeviceRoute>)> {
        if self.presets.is_empty() {
            return None;
        }
        self.index = (self.index + 1) % self.presets.len();
        Some(self.select())
    }

    /// Jump to preset `i`, clamping to the list length. Returns the DPI +
    /// target, or `None` if `presets` is empty.
    pub fn set(&mut self, i: usize) -> Option<(Dpi, Option<DeviceRoute>)> {
        if self.presets.is_empty() {
            return None;
        }
        self.index = i.min(self.presets.len() - 1);
        Some(self.select())
    }

    /// Steps one preset up, stopping at the last.
    pub fn step_up(&mut self) -> Option<(Dpi, Option<DeviceRoute>)> {
        let last = self.presets.len().checked_sub(1)?;
        self.index = (self.index + 1).min(last);
        Some(self.select())
    }

    /// Steps one preset down, stopping at the first.
    pub fn step_down(&mut self) -> Option<(Dpi, Option<DeviceRoute>)> {
        self.presets.len().checked_sub(1)?;
        self.index = self.index.saturating_sub(1);
        Some(self.select())
    }

    /// Steps to the lowest preset above `reading`, the DPI read from a
    /// mouse OpenLogi never set, stopping at the highest. The index says
    /// nothing about where such a mouse is.
    pub fn step_up_from(&mut self, reading: Dpi) -> Option<(Dpi, Option<DeviceRoute>)> {
        let reading = self.normalize(reading);
        let dpis = self.normalized_presets();
        let above = (0..dpis.len())
            .filter(|&i| dpis[i] > reading)
            .min_by_key(|&i| dpis[i]);
        self.index = above.or_else(|| (0..dpis.len()).max_by_key(|&i| dpis[i]))?;
        Some(self.select())
    }

    /// Steps to the highest preset below `reading`, stopping at the lowest;
    /// see [`Self::step_up_from`].
    pub fn step_down_from(&mut self, reading: Dpi) -> Option<(Dpi, Option<DeviceRoute>)> {
        let reading = self.normalize(reading);
        let dpis = self.normalized_presets();
        let below = (0..dpis.len())
            .filter(|&i| dpis[i] < reading)
            .max_by_key(|&i| dpis[i]);
        self.index = below.or_else(|| (0..dpis.len()).min_by_key(|&i| dpis[i]))?;
        Some(self.select())
    }

    fn normalized_presets(&self) -> Vec<Dpi> {
        self.presets
            .iter()
            .map(|&dpi| self.normalize(dpi))
            .collect()
    }

    /// The lowest preset, which a held DPI shift drops to.
    #[must_use]
    pub fn lowest(&self) -> Option<Dpi> {
        let low = self.presets.iter().copied().min()?;
        Some(self.normalize(low))
    }

    fn select(&mut self) -> (Dpi, Option<DeviceRoute>) {
        let dpi = self.normalize(self.presets[self.index]);
        self.current = Some(dpi);
        (dpi, self.target.clone())
    }

    /// The mouse was set back to its saved `dpi`, so a DPI shift returns
    /// there and the presets step on from it.
    pub fn reapplied(&mut self, dpi: Dpi) {
        let dpi = self.normalize(dpi);
        self.current = Some(dpi);
        if let Some(index) = nearest_preset(&self.presets, dpi) {
            self.index = index;
        }
    }

    fn normalize(&self, dpi: Dpi) -> Dpi {
        self.capabilities
            .as_ref()
            .map_or(dpi, |caps| caps.nearest(dpi))
    }
}

/// The position of the preset closest to `dpi`.
pub(crate) fn nearest_preset(presets: &[Dpi], dpi: Dpi) -> Option<usize> {
    (0..presets.len()).min_by_key(|&i| presets[i].into_inner().abs_diff(dpi.into_inner()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cycles_with(key: &str, slot: u8) -> DpiCycles {
        let mut cycles = DpiCycles::default();
        cycles.by_key.insert(
            key.to_string(),
            DpiCycleState {
                presets: vec![Dpi::new(800), Dpi::new(1600)],
                index: 0,
                target: Some(DeviceRoute::Bolt {
                    receiver_uid: "AA00".to_string(),
                    slot,
                }),
                capabilities: None,
                ..DpiCycleState::default()
            },
        );
        cycles
    }

    #[test]
    fn a_reapplied_dpi_is_what_a_shift_returns_to() {
        let mut cycles = cycles_with("a", 1);
        let state = cycles.state_for(Some("a")).unwrap();
        state.set(0);
        state.reapplied(Dpi::new(1600));
        assert_eq!(state.current, Some(Dpi::new(1600)));
        assert_eq!(state.index, 1);
    }

    #[test]
    fn step_stops_at_both_ends_and_shift_drops_to_the_lowest_preset() {
        let mut cycles = cycles_with("a", 1);
        let state = cycles.state_for(Some("a")).unwrap();
        assert_eq!(state.step_down().unwrap().0, Dpi::new(800));
        assert_eq!(state.step_up().unwrap().0, Dpi::new(1600));
        assert_eq!(state.step_up().unwrap().0, Dpi::new(1600));
        assert_eq!(state.lowest(), Some(Dpi::new(800)));
    }

    /// A preset is not a reading: until config or an action sets the DPI, a
    /// shift has to ask the mouse what to return to.
    #[test]
    fn current_dpi_is_unknown_until_config_or_an_action_sets_it() {
        let mut cycles = cycles_with("a", 1);
        assert_eq!(cycles.current("a"), None);
        let (key, low, _) = cycles.target_for_shift(Some("a")).unwrap();
        assert_eq!((key, low), ("a", Dpi::new(800)));
        cycles.state_for(Some("a")).unwrap().step_up();
        assert_eq!(cycles.current("a"), Some(Dpi::new(1600)));
    }

    /// A mouse OpenLogi never set steps from the DPI it reads: at 1600 with
    /// the G502's stock presets the next one is 3200, not the 800 after
    /// index 0. A reading between presets steps to the nearest one past it.
    #[test]
    fn a_step_from_a_reading_goes_past_the_mouse_dpi() {
        let mut state = DpiCycleState {
            presets: [400, 800, 1600, 3200, 6400].map(Dpi::new).to_vec(),
            ..DpiCycleState::default()
        };
        let up = |state: &mut DpiCycleState, reading| state.step_up_from(Dpi::new(reading));
        let down = |state: &mut DpiCycleState, reading| state.step_down_from(Dpi::new(reading));
        assert_eq!(up(&mut state, 1600).unwrap().0, Dpi::new(3200));
        assert_eq!(state.index, 3);
        assert_eq!(state.current, Some(Dpi::new(3200)));
        assert_eq!(down(&mut state, 1600).unwrap().0, Dpi::new(800));
        assert_eq!(up(&mut state, 1200).unwrap().0, Dpi::new(1600));
        assert_eq!(down(&mut state, 1200).unwrap().0, Dpi::new(800));
        assert_eq!(
            up(&mut state, 6400).unwrap().0,
            Dpi::new(6400),
            "stops at the top"
        );
        assert_eq!(
            down(&mut state, 100).unwrap().0,
            Dpi::new(400),
            "stops at the bottom"
        );
        assert!(
            DpiCycleState::default()
                .step_up_from(Dpi::new(800))
                .is_none()
        );
    }

    #[test]
    fn toggle_target_for_resolves_explicit_key_and_selection_fallback() {
        let mut cycles = cycles_with("a", 1);
        cycles.by_key.get_mut("a").unwrap().unit = [1, 2, 3, 4];
        let target = cycles.toggle_target_for(Some("a")).unwrap();
        assert_eq!((target.key.as_str(), target.unit), ("a", [1, 2, 3, 4]));
        assert!(cycles.toggle_target_for(Some("missing")).is_none());
        // No key and no selection → nothing to target.
        assert!(cycles.toggle_target_for(None).is_none());
        // The OS-hook path (no key) follows the selection.
        cycles.selected = Some("a".to_string());
        assert_eq!(cycles.toggle_target_for(None), Some(target));
        assert_eq!(
            cycles.toggle_target_for(None).map(|t| t.route),
            cycles.state_for(None).and_then(|s| s.target.clone())
        );
    }
}
