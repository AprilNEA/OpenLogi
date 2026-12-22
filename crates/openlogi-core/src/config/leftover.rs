//! Folding the `unit:` entries a Bluetooth keyboard leaves behind.
//!
//! A classic-Bluetooth keyboard reports `XX 00 00 00` as its HID++ unit id, and
//! `XX` changes on every reconnect. Before its OS serial became the identity,
//! each reconnect could save a fresh `unit:` entry for the same keyboard. Those
//! entries are the leftovers folded here into the keyboard's `serial:` entry.

use std::collections::BTreeMap;

use super::settings::GamingKeyMode;
use super::{Config, DeviceConfig, LinkOverrides};
use crate::binding::KeypadPage;
use crate::device::unit_id_is_ephemeral;
use crate::device_order::{DeviceStableId, PhysicalDeviceKey};

/// A leftover the fold kept in place, with what it holds.
#[derive(Debug, Clone, PartialEq)]
pub struct Leftover {
    /// The `unit:` key the entry is saved under.
    pub key: String,
    /// The entry as it is saved, so a caller can show what it holds and tell
    /// whether it changed since it was listed.
    pub settings: DeviceConfig,
}

/// What [`Config::fold_leftovers`] did.
#[derive(Debug, Clone, PartialEq)]
pub enum LeftoverFold {
    /// No leftover of this keyboard is saved, or the route is not a direct one.
    NoLeftovers,
    /// Every leftover was removed; `keys` lists the removed entries.
    Absorbed {
        /// The removed entries.
        keys: Vec<String>,
    },
    /// Some leftovers were removed; the others hold settings that were left
    /// in place, because folding them would lose a value or the model is
    /// already saved under another `serial:` key.
    Ambiguous {
        /// The removed entries.
        absorbed: Vec<String>,
        /// The entries left in place, each with what it holds.
        kept: Vec<Leftover>,
    },
}

/// Which entry's settings win a conflict in [`Config::merge_leftovers`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeftoverWinner {
    /// The canonical entry's settings win every conflict. The settings of the
    /// leftovers that the canonical entry leaves unset are kept; see
    /// [`Config::merge_leftovers`].
    ThisKeyboard,
    /// This leftover's settings win every conflict. The settings of the canonical
    /// entry and of the other leftovers that it leaves unset are kept; see
    /// [`Config::merge_leftovers`].
    Leftover(String),
}

/// [`LeftoverWinner::Leftover`] named a key that is not a leftover of this keyboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotALeftover {
    /// The key that was asked to win.
    pub key: String,
}

impl Config {
    /// Fold the leftovers of the Bluetooth keyboard behind `stable` into
    /// `canonical`, its `serial:` entry.
    ///
    /// A leftover is a `unit:` entry whose unit id is ephemeral under its saved
    /// transports, whose saved transports are classic Bluetooth only, and which
    /// names the same model: the product id is in its saved `model_ids`, or it
    /// links the direct route.
    ///
    /// Leftovers holding no settings are always removed. Leftovers holding
    /// settings are removed only when none of them, nor the canonical entry,
    /// disagrees with another on a setting both hold (see `settings_conflict`).
    /// Removed entries are merged as [`Config::merge_leftovers`] merges them, so
    /// nothing of theirs is lost. Otherwise the settled leftovers are kept and
    /// reported, and only the bare ones are removed.
    ///
    /// While another `serial:` entry of the same model exists, the settled
    /// leftovers are kept and reported, whether or not their settings agree:
    /// another keyboard of that model already owns a `serial:` key, so which
    /// keyboard these settings belong to is not known.
    ///
    /// A `selected_device` naming a removed leftover moves to `canonical`, the
    /// keyboard online now; other references are re-pointed only when no other
    /// `serial:` entry of the model exists.
    ///
    /// The function cannot see the live snapshot, so the caller must not call
    /// it while two devices of the same model share the route. Folding is
    /// idempotent: a second call removes nothing and reports the same kept
    /// leftovers.
    pub fn fold_leftovers(
        &mut self,
        stable: &DeviceStableId,
        canonical: &PhysicalDeviceKey,
    ) -> LeftoverFold {
        let Some((route_key, product_id)) = direct_route(stable) else {
            return LeftoverFold::NoLeftovers;
        };
        let leftovers = self.leftovers(canonical, &route_key, product_id);
        if leftovers.is_empty() {
            return LeftoverFold::NoLeftovers;
        }
        let shared_model = self.other_serial_of_model(canonical, &route_key, product_id);
        let settled = self.settled(&leftovers);
        let bare: Vec<String> = leftovers
            .iter()
            .filter(|key| !settled.contains(key))
            .cloned()
            .collect();
        // Every leftover may go only when none disagrees with another on a setting;
        // otherwise only the bare ones, which hold nothing to lose, go.
        let all_go = !shared_model && !self.settings_clash(canonical, &settled, &route_key);
        // With nothing of its own to conflict with, the first settled leftover is
        // the base of the merge, so its flags and identity stand. They agree
        // with the other settled leftovers, since none clashes.
        let winner = if all_go && !self.holds_any_setting(canonical.as_str()) {
            settled.first().cloned()
        } else {
            None
        };
        let (removable, kept) = if all_go {
            (leftovers, Vec::new())
        } else {
            (bare, settled)
        };
        if !removable.is_empty() {
            self.merge_into(
                canonical,
                &route_key,
                product_id,
                &removable,
                winner.as_deref(),
            );
        }
        if kept.is_empty() {
            LeftoverFold::Absorbed { keys: removable }
        } else {
            LeftoverFold::Ambiguous {
                absorbed: removable,
                kept: self.report(&kept),
            }
        }
    }

    /// Merge the leftovers of the keyboard behind `stable` into `canonical`,
    /// with `winner` deciding every conflict.
    ///
    /// This is the explicit resolution for a case [`Config::fold_leftovers`]
    /// reports as ambiguous. Every leftover and the canonical entry are merged
    /// into one entry under the canonical key, which keeps the canonical
    /// identity and links. The result holds the settings of every entry:
    ///
    /// * A setting the winner holds keeps its value, including the winner's
    ///   effective value on this route and its `enabled` flag, so a loser's
    ///   `enabled = false` never disables a winner that is enabled.
    /// * A setting only the losers hold is added, where the winner leaves it
    ///   unset. For a per-link override on this route, the loser's effective
    ///   value on the route is what is added, to the device default.
    /// * Per-link overrides of the losers on other routes are not carried
    ///   over: an override on a route is what makes an entry win there.
    ///
    /// Returns the removed keys, or [`NotALeftover`] when the winner is not one
    /// of the leftovers, and then changes nothing. Another `serial:` entry of
    /// the same model does not block the merge; it only decides which removed
    /// references are re-pointed, as for [`Config::fold_leftovers`].
    pub fn merge_leftovers(
        &mut self,
        stable: &DeviceStableId,
        canonical: &PhysicalDeviceKey,
        winner: &LeftoverWinner,
    ) -> Result<Vec<String>, NotALeftover> {
        let Some((route_key, product_id)) = direct_route(stable) else {
            return Ok(Vec::new());
        };
        let leftovers = self.leftovers(canonical, &route_key, product_id);
        let winning = match winner {
            LeftoverWinner::Leftover(key) if !leftovers.contains(key) => {
                return Err(NotALeftover { key: key.clone() });
            }
            LeftoverWinner::Leftover(key) => Some(key.as_str()),
            LeftoverWinner::ThisKeyboard => None,
        };
        if leftovers.is_empty() {
            return Ok(Vec::new());
        }
        self.merge_into(canonical, &route_key, product_id, &leftovers, winning);
        Ok(leftovers)
    }

    /// The leftovers of the keyboard behind `stable` that hold settings, the ones
    /// [`Config::fold_leftovers`] keeps in place and [`Config::merge_leftovers`]
    /// asks the user to resolve. Empty for a route that is not a direct one.
    #[must_use]
    pub fn settled_leftovers(
        &self,
        stable: &DeviceStableId,
        canonical: &PhysicalDeviceKey,
    ) -> Vec<Leftover> {
        let Some((route_key, product_id)) = direct_route(stable) else {
            return Vec::new();
        };
        let leftovers = self.leftovers(canonical, &route_key, product_id);
        self.report(&self.settled(&leftovers))
    }

    /// The leftover that resolves a `serial:` read, when the canonical entry has
    /// no settings of its own.
    ///
    /// Returns the one leftover holding settings, if it is the only one. A second
    /// settled leftover, or another `serial:` entry of the same model, returns
    /// `None`: the answer would then be a guess.
    pub(super) fn lone_settled_leftover(
        &self,
        stable: &DeviceStableId,
        canonical: &PhysicalDeviceKey,
    ) -> Option<PhysicalDeviceKey> {
        let (route_key, product_id) = direct_route(stable)?;
        if !canonical.as_str().starts_with("serial:") || self.holds_any_setting(canonical.as_str())
        {
            return None;
        }
        if self.other_serial_of_model(canonical, &route_key, product_id) {
            return None;
        }
        let mut settled = self
            .leftovers(canonical, &route_key, product_id)
            .into_iter()
            .filter(|key| self.holds_any_setting(key));
        let (Some(only), None) = (settled.next(), settled.next()) else {
            return None;
        };
        PhysicalDeviceKey::parse(&only)
    }

    /// The leftover keys of the keyboard, excluding `canonical` itself.
    fn leftovers(
        &self,
        canonical: &PhysicalDeviceKey,
        route_key: &str,
        product_id: u16,
    ) -> Vec<String> {
        self.devices
            .iter()
            .filter(|(key, device)| {
                key.as_str() != canonical.as_str()
                    && is_leftover(key, device, route_key, product_id)
            })
            .map(|(key, _)| key.clone())
            .collect()
    }

    /// Whether a `serial:` entry other than `canonical` names the same model.
    fn other_serial_of_model(
        &self,
        canonical: &PhysicalDeviceKey,
        route_key: &str,
        product_id: u16,
    ) -> bool {
        self.devices.iter().any(|(key, device)| {
            key.as_str() != canonical.as_str()
                && key.starts_with("serial:")
                && names_model(device, route_key, product_id)
        })
    }

    fn holds_any_setting(&self, key: &str) -> bool {
        self.devices.get(key).is_some_and(holds_any_setting)
    }

    /// The entries of `leftovers` that hold settings, in order.
    fn settled(&self, leftovers: &[String]) -> Vec<String> {
        leftovers
            .iter()
            .filter(|key| self.holds_any_setting(key))
            .cloned()
            .collect()
    }

    /// Whether the canonical entry and any of `settled` disagree on a setting.
    fn settings_clash(
        &self,
        canonical: &PhysicalDeviceKey,
        settled: &[String],
        route_key: &str,
    ) -> bool {
        let members: Vec<&DeviceConfig> = self
            .devices
            .get(canonical.as_str())
            .filter(|device| holds_any_setting(device))
            .into_iter()
            .chain(settled.iter().filter_map(|key| self.devices.get(key)))
            .collect();
        members.iter().enumerate().any(|(index, a)| {
            members[index + 1..]
                .iter()
                .any(|b| settings_conflict(a, b, route_key))
        })
    }

    fn report(&self, keys: &[String]) -> Vec<Leftover> {
        keys.iter()
            .filter_map(|key| {
                Some(Leftover {
                    key: key.clone(),
                    settings: self.devices.get(key)?.clone(),
                })
            })
            .collect()
    }

    /// Merge `leftovers` (which includes `winner`, when there is one) and the
    /// canonical entry into one entry under the canonical key.
    fn merge_into(
        &mut self,
        canonical: &PhysicalDeviceKey,
        route_key: &str,
        product_id: u16,
        leftovers: &[String],
        winner: Option<&str>,
    ) {
        let canonical_key = canonical.as_str();
        let unambiguous = !self.other_serial_of_model(canonical, route_key, product_id);
        let own = self.devices.remove(canonical_key);
        let identity = own.as_ref().and_then(|device| device.identity.clone());
        let mut losers = Vec::new();
        let mut merged = match winner {
            Some(key) => {
                losers.extend(own);
                self.devices.remove(key).unwrap_or_default()
            }
            None => own.unwrap_or_default(),
        };
        for key in leftovers {
            if Some(key.as_str()) != winner
                && let Some(device) = self.devices.remove(key)
            {
                losers.push(device);
            }
        }
        merged.identity = identity.or_else(|| merged.identity.take());
        for loser in losers {
            merge_settings(&mut merged, loser, route_key);
        }
        merged.links.entry(route_key.to_string()).or_default();
        self.devices.insert(canonical_key.to_string(), merged);
        for key in leftovers {
            self.retire(key, canonical_key, unambiguous);
        }
    }

    /// Stop referring to the removed entry `old`. `selected_device` always moves
    /// to `new`, the keyboard online now; other references only when no other
    /// `serial:` entry of the model could be what they meant.
    fn retire(&mut self, old: &str, new: &str, unambiguous: bool) {
        if unambiguous {
            self.repoint_references(old, new);
        } else if self.selected_device.as_deref() == Some(old) {
            self.selected_device = Some(new.to_string());
        }
    }
}

/// The route key and product id of a direct device, or `None` for any other route.
fn direct_route(stable: &DeviceStableId) -> Option<(String, u16)> {
    let DeviceStableId::Direct { product_id, .. } = stable else {
        return None;
    };
    Some((stable.route_key(), *product_id))
}

/// Whether the entry saved under `key` is a leftover of the keyboard at this route.
fn is_leftover(key: &str, device: &DeviceConfig, route_key: &str, product_id: u16) -> bool {
    has_ephemeral_bluetooth_key(key, device) && names_model(device, route_key, product_id)
}

/// Move what `device` sets on `route_key` to its device defaults, when it is a
/// leftover about to lose that route to the keyboard's canonical entry.
///
/// The per-link overrides go away with the link, so without this an entry
/// holding nothing else would look bare and be removed. A leftover is reached
/// over classic Bluetooth only, so the defaults now say what the link said. An
/// entry with a lasting key keeps its defaults: its link is stale because
/// another device took the route.
pub(super) fn settle_route_overrides(key: &str, device: &mut DeviceConfig, route_key: &str) {
    if !has_ephemeral_bluetooth_key(key, device) {
        return;
    }
    device.dpi = device.effective_dpi(route_key);
    device.scroll_resolution = device.effective_scroll_resolution(route_key);
    device.lighting = device.effective_lighting(route_key).cloned();
    device.smartshift = device.effective_smartshift(route_key);
    device.invert_scroll = device.effective_invert_scroll(route_key);
}

/// Whether `key` spells a unit id that a classic-Bluetooth-only device reported
/// and that changes on every reconnect.
fn has_ephemeral_bluetooth_key(key: &str, device: &DeviceConfig) -> bool {
    let Some(unit) = unit_of(key) else {
        return false;
    };
    let Some(model) = device
        .identity
        .as_ref()
        .and_then(|identity| identity.model_info.as_ref())
    else {
        return false;
    };
    model.transports.is_classic_bluetooth_only() && unit_id_is_ephemeral(unit, model.transports)
}

/// Whether the entry names the model by its product id or by its direct route.
fn names_model(device: &DeviceConfig, route_key: &str, product_id: u16) -> bool {
    device.links.contains_key(route_key)
        || device
            .identity
            .as_ref()
            .and_then(|identity| identity.model_info.as_ref())
            .is_some_and(|model| model.model_ids.contains(&product_id))
}

/// Whether the entry holds a setting, including a per-link override, which
/// [`DeviceConfig::holds_settings`] does not count.
fn holds_any_setting(device: &DeviceConfig) -> bool {
    device.holds_settings() || device.links.values().any(|link| !link.overrides.is_empty())
}

/// The unit id a `unit:` key spells, or `None` for any other key.
fn unit_of(key: &str) -> Option<[u8; 4]> {
    let hex = key.strip_prefix("unit:")?;
    if hex.len() != 8 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(hex, 16).ok().map(u32::to_be_bytes)
}

/// Fold `other` into `base`, where `base` is the winner of any conflict.
///
/// `base` keeps every value it sets. `other` only fills what `base` leaves
/// unset, so a conflicting value of `other` is dropped. Every field is named
/// below, so a new `DeviceConfig` field does not compile until it has a rule.
fn merge_settings(base: &mut DeviceConfig, other: DeviceConfig, route_key: &str) {
    // The loser's effective values on this route, read before `other` is taken apart.
    let on_route_dpi = other.effective_dpi(route_key);
    let on_route_scroll = other.effective_scroll_resolution(route_key);
    let on_route_lighting = other.effective_lighting(route_key).cloned();
    let on_route_smartshift = other.effective_smartshift(route_key);
    let DeviceConfig {
        // The winner's flag stands: a loser's `false` never disables an enabled winner.
        enabled: _,
        custom_name,
        gesture_owner,
        // The caller keeps the canonical identity.
        identity: _,
        links,
        bindings,
        disabled_gestures,
        per_app_bindings,
        action_ring,
        dpi_presets,
        dpi,
        lighting,
        light,
        smartshift,
        camera_controls,
        camera_profiles,
        camera_profile,
        camera_stream_mode,
        thumbwheel_sensitivity,
        // Bare bools and enums: a difference is a conflict, so the winner's value stands.
        invert_scroll: _,
        scroll_resolution,
        smooth_wheel: _,
        momentum_scrolling,
        host_switch_targets,
        fn_lock,
        keep_os_layout,
        report_rate,
        pointer_speed,
        force_sensing,
        disabled_keys,
        onboard_memory,
        gshift_bindings,
        keypad_pages,
        g_key_owner: _,
        gaming_key_mode,
        g_key_profile_names,
    } = other;

    // Route-scoped values: the winner keeps its effective value on this route.
    // Where it has none, the loser's effective value fills the device default.
    if base.effective_dpi(route_key).is_none() {
        base.dpi = on_route_dpi;
    }
    if base.effective_scroll_resolution(route_key).is_none() {
        base.scroll_resolution = on_route_scroll;
    }
    if base.effective_lighting(route_key).is_none() {
        base.lighting = on_route_lighting;
    }
    if base.effective_smartshift(route_key).is_none() {
        base.smartshift = on_route_smartshift;
    }
    fill_option(&mut base.dpi, dpi);
    fill_option(&mut base.scroll_resolution, scroll_resolution);
    fill_option(&mut base.lighting, lighting);
    fill_option(&mut base.smartshift, smartshift);

    // Only the loser's link capabilities are carried; see `merge_leftovers`.
    for (key, link) in links {
        let entry = base.links.entry(key).or_default();
        fill_option(&mut entry.capabilities, link.capabilities);
    }

    fill_option(&mut base.custom_name, custom_name);
    fill_option(&mut base.gesture_owner, gesture_owner);
    fill_option(&mut base.light, light);
    fill_option(&mut base.camera_controls, camera_controls);
    fill_option(&mut base.camera_profile, camera_profile);
    fill_option(&mut base.camera_stream_mode, camera_stream_mode);
    fill_option(&mut base.thumbwheel_sensitivity, thumbwheel_sensitivity);
    fill_option(&mut base.momentum_scrolling, momentum_scrolling);
    fill_option(&mut base.fn_lock, fn_lock);
    fill_option(&mut base.keep_os_layout, keep_os_layout);
    fill_option(&mut base.report_rate, report_rate);
    fill_option(&mut base.pointer_speed, pointer_speed);
    fill_option(&mut base.force_sensing, force_sensing);
    fill_option(&mut base.disabled_keys, disabled_keys);
    fill_option(&mut base.onboard_memory, onboard_memory);

    if base.action_ring.is_default() {
        base.action_ring = action_ring;
    }
    if base.dpi_presets.is_empty() {
        base.dpi_presets = dpi_presets;
    }
    if base.host_switch_targets.is_empty() {
        base.host_switch_targets = host_switch_targets;
    }
    if base.keypad_pages == KeypadPage::default() {
        base.keypad_pages = keypad_pages;
    }
    if base.gaming_key_mode == GamingKeyMode::default() {
        base.gaming_key_mode = gaming_key_mode;
    }

    fill_map(&mut base.bindings, bindings);
    fill_map(&mut base.disabled_gestures, disabled_gestures);
    for (app, buttons) in per_app_bindings {
        fill_map(base.per_app_bindings.entry(app).or_default(), buttons);
    }
    fill_map(&mut base.camera_profiles, camera_profiles);
    fill_map(&mut base.gshift_bindings, gshift_bindings);
    fill_map(&mut base.g_key_profile_names, g_key_profile_names);
}

/// Take `theirs` only where `ours` is unset.
fn fill_option<T>(ours: &mut Option<T>, theirs: Option<T>) {
    if ours.is_none() {
        *ours = theirs;
    }
}

/// Add the entries of `theirs` whose key `ours` does not have.
fn fill_map<K: Ord, V>(ours: &mut BTreeMap<K, V>, theirs: BTreeMap<K, V>) {
    for (key, value) in theirs {
        ours.entry(key).or_insert(value);
    }
}

/// Whether `a` and `b` disagree on a setting that both of them hold, as seen
/// on `route_key`.
///
/// Every `DeviceConfig` field is destructured below without `..`, so a new
/// field does not compile until it is given a rule here. A bare bool
/// (`invert_scroll`, `smooth_wheel`, `g_key_owner`) conflicts when the two
/// values differ: its unset value is the default, so a difference cannot
/// tell a choice from no choice, and the user decides. `enabled` conflicts
/// the same way.
#[expect(
    clippy::too_many_lines,
    reason = "one exhaustive destructuring of DeviceConfig, so a new field fails to compile"
)]
fn settings_conflict(a: &DeviceConfig, b: &DeviceConfig, route_key: &str) -> bool {
    fn both_set<T: PartialEq>(a: Option<&T>, b: Option<&T>) -> bool {
        matches!((a, b), (Some(x), Some(y)) if x != y)
    }
    fn both_non_default<T: Default + PartialEq>(a: &T, b: &T) -> bool {
        let unset = T::default();
        *a != unset && *b != unset && a != b
    }
    fn shared_key_differs<K: Ord, V: PartialEq>(a: &BTreeMap<K, V>, b: &BTreeMap<K, V>) -> bool {
        a.iter()
            .any(|(key, value)| b.get(key).is_some_and(|other| other != value))
    }

    let DeviceConfig {
        enabled: a_enabled,
        custom_name: a_custom_name,
        gesture_owner: a_gesture_owner,
        identity: _,
        links: a_links,
        bindings: a_bindings,
        disabled_gestures: a_disabled_gestures,
        per_app_bindings: a_per_app_bindings,
        action_ring: a_action_ring,
        dpi_presets: a_dpi_presets,
        dpi: a_dpi,
        lighting: a_lighting,
        light: a_light,
        smartshift: a_smartshift,
        camera_controls: a_camera_controls,
        camera_profiles: a_camera_profiles,
        camera_profile: a_camera_profile,
        camera_stream_mode: a_camera_stream_mode,
        thumbwheel_sensitivity: a_thumbwheel_sensitivity,
        invert_scroll: a_invert_scroll,
        scroll_resolution: a_scroll_resolution,
        smooth_wheel: a_smooth_wheel,
        momentum_scrolling: a_momentum_scrolling,
        host_switch_targets: a_host_switch_targets,
        fn_lock: a_fn_lock,
        keep_os_layout: a_keep_os_layout,
        report_rate: a_report_rate,
        pointer_speed: a_pointer_speed,
        force_sensing: a_force_sensing,
        disabled_keys: a_disabled_keys,
        onboard_memory: a_onboard_memory,
        gshift_bindings: a_gshift_bindings,
        keypad_pages: a_keypad_pages,
        g_key_owner: a_g_key_owner,
        gaming_key_mode: a_gaming_key_mode,
        g_key_profile_names: a_g_key_profile_names,
    } = a;
    let DeviceConfig {
        enabled: b_enabled,
        custom_name: b_custom_name,
        gesture_owner: b_gesture_owner,
        identity: _,
        links: b_links,
        bindings: b_bindings,
        disabled_gestures: b_disabled_gestures,
        per_app_bindings: b_per_app_bindings,
        action_ring: b_action_ring,
        dpi_presets: b_dpi_presets,
        dpi: b_dpi,
        lighting: b_lighting,
        light: b_light,
        smartshift: b_smartshift,
        camera_controls: b_camera_controls,
        camera_profiles: b_camera_profiles,
        camera_profile: b_camera_profile,
        camera_stream_mode: b_camera_stream_mode,
        thumbwheel_sensitivity: b_thumbwheel_sensitivity,
        invert_scroll: b_invert_scroll,
        scroll_resolution: b_scroll_resolution,
        smooth_wheel: b_smooth_wheel,
        momentum_scrolling: b_momentum_scrolling,
        host_switch_targets: b_host_switch_targets,
        fn_lock: b_fn_lock,
        keep_os_layout: b_keep_os_layout,
        report_rate: b_report_rate,
        pointer_speed: b_pointer_speed,
        force_sensing: b_force_sensing,
        disabled_keys: b_disabled_keys,
        onboard_memory: b_onboard_memory,
        gshift_bindings: b_gshift_bindings,
        keypad_pages: b_keypad_pages,
        g_key_owner: b_g_key_owner,
        gaming_key_mode: b_gaming_key_mode,
        g_key_profile_names: b_g_key_profile_names,
    } = b;

    // The effective wheel inversion always has a value, so a difference on the
    // route is a conflict, including one that only a per-link override causes.
    let on_route = a.effective_invert_scroll(route_key) != b.effective_invert_scroll(route_key)
        || both_set(
            a.effective_dpi(route_key).as_ref(),
            b.effective_dpi(route_key).as_ref(),
        )
        || both_set(
            a.effective_scroll_resolution(route_key).as_ref(),
            b.effective_scroll_resolution(route_key).as_ref(),
        )
        || both_set(
            a.effective_lighting(route_key),
            b.effective_lighting(route_key),
        )
        || both_set(
            a.effective_smartshift(route_key).as_ref(),
            b.effective_smartshift(route_key).as_ref(),
        );
    let links_clash = a_links.iter().any(|(key, link)| {
        b_links.get(key).is_some_and(|other| {
            let LinkOverrides {
                dpi: x_dpi,
                invert_scroll: x_invert,
                scroll_resolution: x_scroll,
                lighting: x_lighting,
                smartshift: x_smartshift,
            } = &link.overrides;
            let LinkOverrides {
                dpi: y_dpi,
                invert_scroll: y_invert,
                scroll_resolution: y_scroll,
                lighting: y_lighting,
                smartshift: y_smartshift,
            } = &other.overrides;
            both_set(x_dpi.as_ref(), y_dpi.as_ref())
                || both_set(x_invert.as_ref(), y_invert.as_ref())
                || both_set(x_scroll.as_ref(), y_scroll.as_ref())
                || both_set(x_lighting.as_ref(), y_lighting.as_ref())
                || both_set(x_smartshift.as_ref(), y_smartshift.as_ref())
        })
    });

    a_enabled != b_enabled
        || on_route
        || links_clash
        || both_set(a_custom_name.as_ref(), b_custom_name.as_ref())
        || both_set(a_gesture_owner.as_ref(), b_gesture_owner.as_ref())
        || both_set(a_dpi.as_ref(), b_dpi.as_ref())
        || both_set(a_lighting.as_ref(), b_lighting.as_ref())
        || both_set(a_light.as_ref(), b_light.as_ref())
        || both_set(a_smartshift.as_ref(), b_smartshift.as_ref())
        || both_set(a_camera_controls.as_ref(), b_camera_controls.as_ref())
        || both_set(a_camera_profile.as_ref(), b_camera_profile.as_ref())
        || both_set(a_camera_stream_mode.as_ref(), b_camera_stream_mode.as_ref())
        || both_set(
            a_thumbwheel_sensitivity.as_ref(),
            b_thumbwheel_sensitivity.as_ref(),
        )
        || a_invert_scroll != b_invert_scroll
        || both_set(a_scroll_resolution.as_ref(), b_scroll_resolution.as_ref())
        || a_smooth_wheel != b_smooth_wheel
        || both_set(a_momentum_scrolling.as_ref(), b_momentum_scrolling.as_ref())
        || both_set(a_fn_lock.as_ref(), b_fn_lock.as_ref())
        || both_set(a_keep_os_layout.as_ref(), b_keep_os_layout.as_ref())
        || both_set(a_report_rate.as_ref(), b_report_rate.as_ref())
        || both_set(a_pointer_speed.as_ref(), b_pointer_speed.as_ref())
        || both_set(a_force_sensing.as_ref(), b_force_sensing.as_ref())
        || both_set(a_disabled_keys.as_ref(), b_disabled_keys.as_ref())
        || both_set(a_onboard_memory.as_ref(), b_onboard_memory.as_ref())
        || a_g_key_owner != b_g_key_owner
        || both_non_default(a_action_ring, b_action_ring)
        || both_non_default(a_dpi_presets, b_dpi_presets)
        || both_non_default(a_host_switch_targets, b_host_switch_targets)
        || both_non_default(a_gaming_key_mode, b_gaming_key_mode)
        || both_non_default(a_keypad_pages, b_keypad_pages)
        || shared_key_differs(a_bindings, b_bindings)
        || shared_key_differs(a_disabled_gestures, b_disabled_gestures)
        || a_per_app_bindings.iter().any(|(app, buttons)| {
            b_per_app_bindings
                .get(app)
                .is_some_and(|other| shared_key_differs(buttons, other))
        })
        || shared_key_differs(a_camera_profiles, b_camera_profiles)
        || shared_key_differs(a_gshift_bindings, b_gshift_bindings)
        || shared_key_differs(a_g_key_profile_names, b_g_key_profile_names)
}
