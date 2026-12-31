use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use openlogi_core::config::ConfigKey;
use openlogi_hid::{DeviceRoute, Dpi};

/// HID++ capture dispatch resolves against the device an event arrived on; the
/// OS hook cannot attribute an event to a device, so it dispatches against the
/// selection — the same behavior the runtime had when this was a single state.
#[derive(Debug, Clone, Default)]
pub struct DpiCycles {
    /// Config key of the GUI-selected device (the OS hook's dispatch target).
    pub selected: Option<ConfigKey>,
    /// One cycle state per online device, keyed by config key.
    pub by_key: HashMap<ConfigKey, DpiCycleState>,
}

impl DpiCycles {
    /// `None` is the OS hook path, which falls back to the selected device.
    pub fn state_for(&mut self, key: Option<&ConfigKey>) -> Option<&mut DpiCycleState> {
        let key = key.or(self.selected.as_ref())?;
        self.by_key.get_mut(key)
    }

    /// The config key, DPI and write target of a held DPI shift on `key`
    /// (same fallback as [`Self::state_for`]).
    #[must_use]
    pub fn target_for_shift(
        &self,
        key: Option<&ConfigKey>,
    ) -> Option<(&ConfigKey, Dpi, DeviceRoute)> {
        let key = key.or(self.selected.as_ref())?;
        let (key, state) = self.by_key.get_key_value(key)?;
        Some((key, state.lowest()?, state.target.clone()))
    }

    /// The DPI config or an action last set on `key`'s sensor, when known.
    #[must_use]
    pub fn current(&self, key: &ConfigKey) -> Option<Dpi> {
        self.by_key.get(key)?.current
    }

    /// The DPI `key`'s sensor counts at. Precision mode and a held DPI shift
    /// change it, but not [`Self::current`].
    #[must_use]
    pub(crate) fn sensor(&self, key: &ConfigKey) -> Option<Dpi> {
        let state = self.by_key.get(key)?;
        state.landed.or(state.current)
    }

    /// The mouse at `route` took a write of `dpi`.
    pub(crate) fn landed_at(&mut self, route: &DeviceRoute, dpi: Dpi) {
        for state in self.by_key.values_mut() {
            if state.target == *route {
                state.landed = Some(dpi);
            }
        }
    }

    /// `key`'s mouse was set back to its saved `dpi`; see
    /// [`DpiCycleState::reapplied`].
    pub fn reapplied(&mut self, key: &ConfigKey, dpi: Dpi) {
        if let Some(state) = self.by_key.get_mut(key) {
            state.reapplied(dpi);
        }
    }

    /// The mouse reconnected at its onboard DPI, so a DPI read or written before
    /// is stale.
    pub(crate) fn reconnected(&mut self, key: &ConfigKey) {
        if let Some(state) = self.by_key.get_mut(key) {
            state.landed = None;
            state.before_shift = DpiBeforeShift::default();
        }
    }

    /// The settings app writes by route, not by key.
    pub(crate) fn reapplied_at(&mut self, route: &DeviceRoute, dpi: Dpi) {
        for state in self.by_key.values_mut() {
            if state.target == *route {
                state.reapplied(dpi);
            }
        }
    }

    /// The rejected DPI is forgotten, so a DPI shift reads the mouse instead.
    pub(crate) fn rejected_at(&mut self, route: &DeviceRoute, dpi: Dpi) {
        for state in self.by_key.values_mut() {
            if state.target == *route && state.current == Some(dpi) {
                state.current = None;
            }
        }
    }

    /// Takes no mutable borrow, for dispatch that only needs the route, like the
    /// SmartShift toggle.
    #[must_use]
    pub fn target_for(&self, key: Option<&ConfigKey>) -> Option<DeviceRoute> {
        let key = key.or(self.selected.as_ref())?;
        self.by_key.get(key).map(|state| state.target.clone())
    }
}

/// Read from the mouse's sensor when config or an action never set a DPI. It is
/// kept until a restore is written: a hold that supersedes a pending restore
/// then reuses it, where a fresh reading would be the shifted DPI.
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

/// A preset cursor for one mouse. The index names the current preset, not the
/// next-to-fire; only cursor operations can change the presets or index.
#[derive(Debug, Clone)]
pub struct DpiCycleState {
    presets: Vec<Dpi>,
    index: usize,
    /// The online mouse whose DPI this cursor controls.
    pub target: DeviceRoute,
    /// `None` until config or an action sets the sensor DPI.
    pub current: Option<Dpi>,
    /// The DPI of the last write the mouse took since it connected.
    pub(crate) landed: Option<Dpi>,
    /// The configured DPI this state was built from.
    pub committed: Option<Dpi>,
    /// Goes with this state when the mouse goes offline, and
    /// [`DpiCycles::reconnected`] replaces it.
    pub(crate) before_shift: DpiBeforeShift,
}

impl DpiCycleState {
    /// Starts at the first preset with no known sensor reading.
    #[must_use]
    pub fn new(presets: Vec<Dpi>, target: DeviceRoute) -> Self {
        Self {
            presets,
            index: 0,
            target,
            current: None,
            landed: None,
            committed: None,
            before_shift: DpiBeforeShift::default(),
        }
    }

    pub(crate) fn published(
        presets: Vec<Dpi>,
        target: DeviceRoute,
        committed: Option<Dpi>,
        previous: Option<&Self>,
    ) -> Self {
        let unchanged = previous.filter(|state| state.committed == committed);
        let current = unchanged.map_or(committed, |state| state.current);
        let index = unchanged
            .filter(|state| state.presets == presets)
            .map_or_else(
                || {
                    current
                        .and_then(|dpi| nearest_preset(&presets, dpi))
                        .unwrap_or(0)
                },
                |state| state.index,
            );
        Self {
            presets,
            index,
            target,
            current,
            landed: previous.and_then(|state| state.landed),
            committed,
            before_shift: previous
                .map_or_else(Default::default, |state| state.before_shift.clone()),
        }
    }

    /// Whether this mouse has any presets to select.
    #[must_use]
    pub fn has_presets(&self) -> bool {
        !self.presets.is_empty()
    }

    /// The current preset's position, or `None` for an empty list.
    #[must_use]
    pub fn index(&self) -> Option<usize> {
        self.has_presets().then_some(self.index)
    }

    /// Advance to the next preset (wrapping last → first) and return the new
    /// DPI + the device target to write to. Returns `None` if `presets` is
    /// empty.
    pub fn cycle(&mut self) -> Option<(Dpi, DeviceRoute)> {
        if self.presets.is_empty() {
            return None;
        }
        self.index = (self.index + 1) % self.presets.len();
        Some(self.select())
    }

    /// Jump to preset `i`, clamping to the list length. Returns the DPI +
    /// target, or `None` if `presets` is empty.
    pub fn set(&mut self, i: usize) -> Option<(Dpi, DeviceRoute)> {
        if self.presets.is_empty() {
            return None;
        }
        self.index = i.min(self.presets.len() - 1);
        Some(self.select())
    }

    /// Steps one preset up, stopping at the last.
    pub fn step_up(&mut self) -> Option<(Dpi, DeviceRoute)> {
        let last = self.presets.len().checked_sub(1)?;
        self.index = (self.index + 1).min(last);
        Some(self.select())
    }

    /// Steps one preset down, stopping at the first.
    pub fn step_down(&mut self) -> Option<(Dpi, DeviceRoute)> {
        self.presets.len().checked_sub(1)?;
        self.index = self.index.saturating_sub(1);
        Some(self.select())
    }

    /// `reading` comes from a mouse OpenLogi never set: the index says nothing
    /// about where such a mouse is.
    pub fn step_up_from(&mut self, reading: Dpi) -> Option<(Dpi, DeviceRoute)> {
        let dpis = &self.presets;
        let above = (0..dpis.len())
            .filter(|&i| dpis[i] > reading)
            .min_by_key(|&i| dpis[i]);
        self.index = above.or_else(|| (0..dpis.len()).max_by_key(|&i| dpis[i]))?;
        Some(self.select())
    }

    /// Steps to the highest preset below `reading`, stopping at the lowest;
    /// see [`Self::step_up_from`].
    pub fn step_down_from(&mut self, reading: Dpi) -> Option<(Dpi, DeviceRoute)> {
        let dpis = &self.presets;
        let below = (0..dpis.len())
            .filter(|&i| dpis[i] < reading)
            .max_by_key(|&i| dpis[i]);
        self.index = below.or_else(|| (0..dpis.len()).min_by_key(|&i| dpis[i]))?;
        Some(self.select())
    }

    /// The lowest preset, which a held DPI shift drops to.
    #[must_use]
    pub fn lowest(&self) -> Option<Dpi> {
        self.presets.iter().copied().min()
    }

    fn select(&mut self) -> (Dpi, DeviceRoute) {
        let dpi = self.presets[self.index];
        self.current = Some(dpi);
        (dpi, self.target.clone())
    }

    /// The mouse was set back to its saved `dpi`, so a DPI shift returns
    /// there and the presets step on from it.
    pub fn reapplied(&mut self, dpi: Dpi) {
        self.current = Some(dpi);
        if let Some(index) = nearest_preset(&self.presets, dpi) {
            self.index = index;
        }
    }
}

fn nearest_preset(presets: &[Dpi], dpi: Dpi) -> Option<usize> {
    (0..presets.len()).min_by_key(|&i| presets[i].into_inner().abs_diff(dpi.into_inner()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cycles_with(key: &ConfigKey, slot: u8) -> DpiCycles {
        let mut cycles = DpiCycles::default();
        cycles.by_key.insert(
            key.clone(),
            DpiCycleState::new(
                vec![Dpi::new(800), Dpi::new(1600)],
                DeviceRoute::Bolt {
                    receiver_uid: "AA00".into(),
                    slot,
                },
            ),
        );
        cycles
    }

    #[test]
    fn a_reapplied_dpi_is_what_a_shift_returns_to() {
        let mut cycles = cycles_with(&ConfigKey::legacy_model("a"), 1);
        let state = cycles
            .state_for(Some(&ConfigKey::legacy_model("a")))
            .unwrap();
        state.set(0);
        state.reapplied(Dpi::new(1600));
        assert_eq!(state.current, Some(Dpi::new(1600)));
        assert_eq!(state.index, 1);
    }

    #[test]
    fn step_stops_at_both_ends_and_shift_drops_to_the_lowest_preset() {
        let mut cycles = cycles_with(&ConfigKey::legacy_model("a"), 1);
        let state = cycles
            .state_for(Some(&ConfigKey::legacy_model("a")))
            .unwrap();
        assert_eq!(state.step_down().unwrap().0, Dpi::new(800));
        assert_eq!(state.step_up().unwrap().0, Dpi::new(1600));
        assert_eq!(state.step_up().unwrap().0, Dpi::new(1600));
        assert_eq!(state.lowest(), Some(Dpi::new(800)));
        assert_eq!(state.set(usize::MAX).unwrap().0, Dpi::new(1600));
        assert_eq!(state.cycle().unwrap().0, Dpi::new(800));
    }

    /// A preset is not a reading: until config or an action sets the DPI, a
    /// shift has to ask the mouse what to return to.
    #[test]
    fn current_dpi_is_unknown_until_config_or_an_action_sets_it() {
        let mut cycles = cycles_with(&ConfigKey::legacy_model("a"), 1);
        assert_eq!(cycles.current(&ConfigKey::legacy_model("a")), None);
        let mouse = ConfigKey::legacy_model("a");
        let (key, low, _) = cycles.target_for_shift(Some(&mouse)).unwrap();
        assert_eq!((key.as_str(), low), ("a", Dpi::new(800)));
        cycles
            .state_for(Some(&ConfigKey::legacy_model("a")))
            .unwrap()
            .step_up();
        assert_eq!(
            cycles.current(&ConfigKey::legacy_model("a")),
            Some(Dpi::new(1600))
        );
    }

    /// With the G502's stock presets, the next one after a reading of 1600 is 3200,
    /// not the 800 after index 0.
    #[test]
    fn a_step_from_a_reading_goes_past_the_mouse_dpi() {
        let route = DeviceRoute::Bolt {
            receiver_uid: "AA00".into(),
            slot: 1,
        };
        let mut state = DpiCycleState::new(
            [400, 800, 1600, 3200, 6400].map(Dpi::new).to_vec(),
            route.clone(),
        );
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
            DpiCycleState::new(Vec::new(), route)
                .step_up_from(Dpi::new(800))
                .is_none()
        );
    }

    #[test]
    fn target_for_resolves_explicit_key_and_selection_fallback() {
        let mut cycles = cycles_with(&ConfigKey::legacy_model("a"), 1);
        assert!(
            cycles
                .target_for(Some(&ConfigKey::legacy_model("a")))
                .is_some()
        );
        assert!(
            cycles
                .target_for(Some(&ConfigKey::legacy_model("missing")))
                .is_none()
        );
        assert!(cycles.target_for(None).is_none());
        cycles.selected = Some(ConfigKey::legacy_model("a"));
        assert!(cycles.target_for(None).is_some());
        assert_eq!(
            cycles.target_for(None),
            cycles.state_for(None).map(|s| s.target.clone())
        );
    }
}
