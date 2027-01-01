//! What the keyboard capture sessions take over and what a keypad's keys do
//! and show on its current page.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Instant;

use openlogi_core::app::AppContext;
use openlogi_core::binding::{
    ActionRingIcon, Binding, ButtonId, GridKey, GridSlot, KeypadPage, ModeKey, Rotary,
};
use openlogi_core::bindings::{bindings_on_page, button_bindings_for};
use openlogi_core::color::Rgb;
use openlogi_core::config::{
    Config, ConfigKey, GKeyOwner, GamingKeyMode, KeyFaceStyle, PictureRevisions,
};
use openlogi_hid::reprog_controls::ControlId;
use openlogi_hid::{DeviceRoute, GamingWanted, is_reserved_keyboard_control, key_display_for};
use tracing::{debug, info, warn};

use crate::live_keys::{LiveAction, LiveGlyph, LiveValue, Paging};
use crate::runtime::PageTurn;
use crate::watchers::key_display::{KeyDisplaySpec, KeyFace, KeyPicture, StyledFace};
use crate::watchers::keyboard::KeyboardSpec;

use super::{AgentDevice, Orchestrator};

impl Orchestrator {
    /// At most one spec per route, each with its own capture session, so an MX Keys
    /// and an MX Creative Keypad — or two keyboards on one receiver — capture at
    /// once. An unbound key must never be diverted, except in a G-key cluster the
    /// user handed to OpenLogi.
    ///
    /// A keyboard that binds keys only for some apps still holds its session while
    /// another app is in front, with an empty capture set. The session then diverts
    /// and hands back keys in place as the app in front changes, instead of being
    /// armed from scratch on every focus change (#2140).
    ///
    /// The bound keys *are* the capture set: no fixed key table sits in between, so
    /// a keyboard OpenLogi has never seen is remappable the day it ships.
    ///
    /// A stale receiver slot for the same model (#1581) carries no bindings, so it
    /// publishes no spec and never shadows the keyboard that is actually typing.
    /// One that shares its key with the live slot does publish a spec, marked
    /// offline, and the manager backs off arming it. Beyond that a spec
    /// deliberately does NOT require the keyboard to be online: an idle keyboard
    /// sleeps within minutes and probe timeouts can flap it offline, and tearing
    /// its capture session down on every nap would hand the diverted keys back to
    /// the firmware (dead bindings) until the re-arm races through. The session
    /// instead stays up across sleeps — its channel is to the always-present
    /// receiver — and re-arms diversion on the device's `0x1d4b` reconnection
    /// broadcast. A system resume does restart the session, because the machine
    /// can sleep through that broadcast.
    ///
    /// Two inventory entries can share a route — a direct route names a VID/PID, so
    /// two identical wired devices are indistinguishable there.
    pub(super) fn keyboard_specs_for(&self) -> Vec<KeyboardSpec> {
        let candidates = self
            .devices
            .iter()
            .filter(|d| d.kind.is_keyboard_family())
            .filter(|d| self.config.device(&d.config_key).enabled)
            .filter_map(|dev| {
                let gaming = gaming_wanted(&self.config, dev);
                if !gaming.take_g_row && !binds_keys_in_some_profile(&self.config, &dev.config_key)
                {
                    return None;
                }
                let route = dev.route.clone()?;
                let stored = self.foreground_key_bindings(&dev.config_key);
                let divert = keyboard_divert_set(&stored);
                let bindings = self.current_page_of(&dev.config_key, &stored);
                Some((
                    KeyboardCandidate {
                        dev,
                        bindings,
                        divert,
                        gaming,
                    },
                    route,
                ))
            });
        let rank = |candidate: &KeyboardCandidate<'_>| {
            (
                candidate.divert.captures_nothing() && !candidate.gaming.take_g_row,
                !candidate.dev.online,
            )
        };
        let mut chosen: Vec<(KeyboardCandidate<'_>, DeviceRoute)> = Vec::new();
        for (candidate, route) in candidates {
            match chosen.iter_mut().find(|(_, taken)| *taken == route) {
                Some(entry) if rank(&candidate) < rank(&entry.0) => {
                    *entry = (candidate, route);
                }
                Some(_) => {}
                None => chosen.push((candidate, route)),
            }
        }
        let mut specs = Vec::with_capacity(chosen.len());
        for (chosen, route) in chosen {
            for &cid in &chosen.divert.reserved {
                warn!(
                    cid = format_args!("{cid:#06x}"),
                    key = %chosen.dev.config_key,
                    "binding names a control OpenLogi never diverts as a key — left native"
                );
            }
            specs.push(KeyboardSpec {
                config_key: chosen.dev.config_key.clone(),
                resumes: self.reapply.resumes,
                route,
                online: chosen.dev.online,
                wanted: chosen.divert.wanted,
                grid: chosen.divert.grid,
                gaming: chosen.gaming,
                gaming_mode: self.config.device(&chosen.dev.config_key).gaming_key_mode,
                rotary: chosen.divert.rotary,
                rotary_sensitivity: self.config.thumbwheel_sensitivity(&chosen.dev.config_key),
                bindings: chosen.bindings,
            });
        }
        specs
    }

    fn foreground_key_bindings(&self, config_key: &ConfigKey) -> BTreeMap<ButtonId, Binding> {
        button_bindings_for(
            &self.config,
            Some(config_key),
            self.current_app.as_ref().map(AppContext::Foreground),
            None,
        )
    }

    fn current_page_of(
        &self,
        config_key: &ConfigKey,
        stored: &BTreeMap<ButtonId, Binding>,
    ) -> BTreeMap<ButtonId, Binding> {
        bindings_on_page(stored, self.keypad_page(config_key))
    }

    pub(super) fn keypad_page(&self, config_key: &ConfigKey) -> KeypadPage {
        self.keypad_pages
            .get(config_key)
            .copied()
            .filter(|page| *page <= self.config.device(config_key).keypad_pages)
            .unwrap_or(KeypadPage::FIRST)
    }

    /// Move `device_key`'s keypad one page in `turn`'s direction, wrapping
    /// within its configured pages, and republish what its keys dispatch and
    /// show. A device with a single page (or no key) has nothing to turn.
    ///
    /// While one of the keypad's live keys is active, the page keys adjust it
    /// instead: the answer is the action to run then.
    pub fn turn_keypad_page(
        &mut self,
        device_key: Option<&ConfigKey>,
        turn: PageTurn,
    ) -> Option<LiveAction> {
        let Some(key) = device_key else {
            debug!("keypad page turn without a device — ignored");
            return None;
        };
        let live_keys = self.config.device(key).live_keys.clone();
        let now = Instant::now();
        // A key whose time is up loses its frame here, not only on the next
        // watcher tick, and no longer takes the paging keys.
        if self.live.expire(now) {
            self.publish_device_runtime();
        }
        if let Paging::Adjust(action) = self.live.paging(
            key,
            turn == PageTurn::Next,
            |slot| live_keys.get(slot).cloned(),
            now,
        ) {
            return action;
        }
        self.turn_page(key, turn);
        None
    }

    fn turn_page(&mut self, key: &ConfigKey, turn: PageTurn) {
        let last = self.config.device(key).keypad_pages;
        if last == KeypadPage::FIRST {
            debug!(%key, "keypad page turn on a single-page device — ignored");
            return;
        }
        let current = self.keypad_page(key);
        let next = match turn {
            PageTurn::Previous => current.previous_within(last),
            PageTurn::Next => current.next_within(last),
        };
        info!(%key, page = %next, of = %last, "keypad page turned");
        self.keypad_pages.insert(key.to_owned(), next);
        self.publish_device_runtime();
        self.live_changed.notify_one();
    }

    /// Only a device whose panel the registry describes qualifies; no kind
    /// gate stands in for that identity fact.
    pub(super) fn key_display_specs_for(&self) -> Vec<KeyDisplaySpec> {
        self.devices
            .iter()
            .filter(|dev| dev.online && self.config.device(&dev.config_key).enabled)
            .filter_map(|dev| {
                let route = dev.route.clone()?;
                let display = key_display_for(&route)?;
                let bindings = self.current_page_of(
                    &dev.config_key,
                    &self.foreground_key_bindings(&dev.config_key),
                );
                let page = self.keypad_page(&dev.config_key);
                let faces = GridKey::ALL
                    .into_iter()
                    .map(|key| {
                        let slot = ButtonId::Grid(GridSlot { page, key });
                        let style = self.config.key_face_in_front(
                            &dev.config_key,
                            slot,
                            self.current_app.as_ref(),
                        );
                        let live = self.config.device(&dev.config_key).live_keys.get(&slot);
                        let face = if let Some(live) = live {
                            let id = (dev.config_key.clone(), slot);
                            live_face(
                                style,
                                self.live.value(&id),
                                self.live_value_owner(&live.source),
                                self.live.is_active(&id),
                            )
                        } else {
                            key_face(
                                bindings.get(&ButtonId::grid(key)),
                                style,
                                &self.picture_revisions,
                            )
                        };
                        (key, face)
                    })
                    .collect();
                let generation = self.reapply.panel_generation(&route);
                Some(KeyDisplaySpec {
                    route,
                    display,
                    generation,
                    faces,
                })
            })
            .collect()
    }
}

/// `divert` is what the app in front binds, and may be empty.
struct KeyboardCandidate<'a> {
    dev: &'a AgentDevice,
    bindings: BTreeMap<ButtonId, Binding>,
    divert: KeyboardDivertSet,
    gaming: GamingWanted,
}

/// The session refuses the `reserved` controls and only ever observes the
/// `grid` keys.
#[derive(Debug, Default, PartialEq, Eq)]
struct KeyboardDivertSet {
    wanted: BTreeSet<ControlId>,
    reserved: Vec<u16>,
    grid: BTreeSet<GridKey>,
    /// A dialpad's rotary controls with a stored direction binding.
    rotary: BTreeSet<Rotary>,
}

impl KeyboardDivertSet {
    fn captures_nothing(&self) -> bool {
        self.wanted.is_empty() && self.grid.is_empty() && self.rotary.is_empty()
    }
}

/// The capture set and a keypad key's face both decide "does this key do
/// anything" here.
fn is_bound_key(binding: &Binding) -> bool {
    binding.key_action().is_some()
}

/// A key the user styled ([`KeyFaceStyle`]) draws that style instead, with
/// the action's icon only when the style asks for it.
fn key_face(
    binding: Option<&Binding>,
    style: Option<&KeyFaceStyle>,
    pictures: &PictureRevisions,
) -> KeyFace {
    let icon = binding
        .and_then(Binding::key_action)
        .map(|action| ActionRingIcon::for_action(&action));
    let Some(style) = style.filter(|style| !style.is_default()) else {
        return icon.map_or(KeyFace::Blank, KeyFace::Icon);
    };
    KeyFace::Styled(Arc::new(StyledFace {
        icon: icon.filter(|_| style.icon),
        label: style.trimmed_label().map(str::to_owned),
        background: style.background.unwrap_or(Rgb::new(0, 0, 0)),
        foreground: style.color.unwrap_or(Rgb::WHITE),
        icon_color: style.icon_color.or(style.color).unwrap_or(Rgb::WHITE),
        gradient: style.gradient,
        image: style
            .image
            .as_deref()
            .map(|path| KeyPicture::of(path, pictures)),
        symbol: style.drawn_symbol(),
        battery: None,
        caption: None,
        progress: None,
        highlight: false,
    }))
}

/// A live key's face: its value over the user's colours, and a frame while it
/// is the active key. What the value is of stands above it, as the user's
/// symbol or the value's own glyph — which the style can hide like an action's
/// icon — and under it, as the user's label or `owner`. A percentage also has
/// a bar, unless a battery already shows it.
fn live_face(
    style: Option<&KeyFaceStyle>,
    value: Option<&LiveValue>,
    owner: Option<String>,
    active: bool,
) -> KeyFace {
    let glyph = value
        .and_then(|value| value.glyph.as_ref())
        .filter(|_| style.is_none_or(|style| style.icon));
    let (battery, symbol) = match (style.and_then(KeyFaceStyle::drawn_symbol), glyph) {
        (Some(chosen), _) => (None, Some(chosen)),
        (None, Some(LiveGlyph::Battery(battery))) => (Some(*battery), None),
        (None, Some(LiveGlyph::Symbol(symbol))) => (None, Some(symbol.clone())),
        (None, None) => (None, None),
    };
    let accent = Rgb::new(0x6d, 0x5d, 0xfc);
    KeyFace::Styled(Arc::new(StyledFace {
        icon: None,
        label: Some(value.map_or_else(|| "…".to_owned(), |value| value.label.clone())),
        background: style
            .and_then(|style| style.background)
            .unwrap_or(Rgb::new(0x18, 0x1a, 0x22)),
        foreground: style.and_then(|style| style.color).unwrap_or(Rgb::WHITE),
        icon_color: style
            .and_then(|style| style.icon_color.or(style.color))
            .unwrap_or(accent),
        gradient: style.and_then(|style| style.gradient),
        image: None,
        symbol,
        battery,
        caption: style
            .and_then(KeyFaceStyle::trimmed_label)
            .map(|label| label.split_whitespace().collect::<Vec<_>>().join(" "))
            .or(owner),
        progress: value
            .and_then(|value| value.progress)
            .filter(|_| battery.is_none()),
        highlight: active,
    }))
}

/// A control is diverted whenever it is stored at all, even as
/// [`openlogi_core::binding::Action::None`] (which means
/// "suppress this key," not "leave native"):
/// `button_bindings_for` seeds no default for a [`ButtonId::Control`], so
/// presence here is always an explicit user choice (#1747). A keypad grid key
/// is only observed — the session never diverts it, so it cannot suppress the
/// key — and joins the set only when it carries a real action
/// ([`is_bound_key`]).
fn keyboard_divert_set(bindings: &BTreeMap<ButtonId, Binding>) -> KeyboardDivertSet {
    let mut set = KeyboardDivertSet::default();
    for (button, binding) in bindings {
        // A grid key's identity is its position, and the session observes it
        // without writing anything. Bound on any page, the physical key joins
        // the observed set, so a page turn — which only changes what a press
        // dispatches — never changes the capture identity and never restarts
        // the session.
        if let Some(slot) = button.grid_slot() {
            if is_bound_key(binding) {
                set.grid.insert(slot.key);
            }
            continue;
        }
        // A dialpad rotation direction diverts its whole roller; presence is
        // an explicit choice, as for a control (no default is seeded).
        if let Some(rotary) = Rotary::of(*button) {
            set.rotary.insert(rotary);
            continue;
        }
        let Some(cid) = button.cid().map(openlogi_core::binding::Cid::raw) else {
            continue;
        };
        if is_reserved_keyboard_control(cid) {
            set.reserved.push(cid);
        } else {
            set.wanted.insert(ControlId(cid));
        }
    }
    set
}

/// Bound or not, every G-key is OpenLogi's once the user hands G1–G5 over, so
/// the takeover is an explicit per-device choice.
fn gaming_wanted(config: &Config, dev: &AgentDevice) -> GamingWanted {
    let Some(capabilities) = dev.capabilities.as_ref().filter(|c| c.g_keys) else {
        return GamingWanted::default();
    };
    if config.device(&dev.config_key).g_key_owner != GKeyOwner::OpenLogi {
        return GamingWanted::default();
    }
    let nine_buttons = config.device(&dev.config_key).gaming_key_mode == GamingKeyMode::NineButtons;
    let mode_keys = ModeKey::ALL
        .into_iter()
        .filter(|key| match key.profile() {
            Some(_) => capabilities.m_keys,
            None => capabilities.macro_record && nine_buttons,
        })
        .collect();
    GamingWanted {
        take_g_row: true,
        mode_keys,
    }
}

/// The device-wide profile is read with the defaults the session dispatches, so
/// a keypad with more than one page captures its paging keys even with nothing
/// else bound. A per-app override replaces the whole button with a single
/// action, so its presence captures the key exactly as the same device-wide
/// binding does.
fn binds_keys_in_some_profile(config: &Config, config_key: &ConfigKey) -> bool {
    let device_wide = button_bindings_for(config, Some(config_key), None, None);
    !keyboard_divert_set(&device_wide).captures_nothing()
        || config
            .device(config_key)
            .per_app_bindings
            .keys()
            .filter_map(|app| config.device(config_key).per_app_overrides(app))
            .any(|overrides| {
                let overrides = overrides
                    .iter()
                    .map(|(button, action)| (*button, Binding::Single(action.clone())))
                    .collect();
                !keyboard_divert_set(&overrides).captures_nothing()
            })
}
