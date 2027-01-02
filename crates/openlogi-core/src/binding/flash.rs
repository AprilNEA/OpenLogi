//! Button bindings a mouse keeps in its onboard flash.
//!
//! A mouse such as the Logitech G700 stores what each of its buttons does in
//! every onboard profile: press mouse buttons, a key chord or a consumer
//! usage, run a firmware function, nothing, or a macro. Those bindings work
//! with no OpenLogi running, so an action the mouse can express is written
//! there ([`FlashBinding::of_action`]). Any other action gets a mouse button
//! of [`AGENT_BUTTONS`] that nothing else on the profile presses: the mouse
//! reports it, and the agent's OS hook catches it on that mouse and runs the
//! action ([`plan_flash_bindings`]).
//!
//! This module is the one owner of both decisions. The device layer converts
//! [`FlashBinding`] to and from the profile's bytes and nothing more; the
//! agent asks [`flash_intents`] what the configuration wants of each slot and
//! the planner where it goes; the settings app asks [`FlashBinding::of_action`]
//! whether an action is stored on the mouse.

use std::collections::{BTreeMap, BTreeSet};

use nutype::nutype;
use openlogi_device_registry::UsbId;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::action::Action;
use super::button::ButtonId;
use super::gaming::{GamingLayout, Slot};
use super::key_combo::{KeyCombo, KeyboardUsage, ModifierHost};
use super::value::Binding;
use crate::config::{Config, ConfigKey};

/// The last mouse button a HID report carries: the report's button field is
/// 16 bits wide, so buttons are [`MouseButtonNumber`]s `1..=16`.
pub const REPORT_BUTTONS_MAX: u8 = 16;

/// A mouse button as the HID report numbers it, from 1 (the primary button)
/// to [`REPORT_BUTTONS_MAX`], the last a 16-bit button field carries.
#[nutype(
    const_fn,
    validate(with = validate_button_number, error = MouseButtonNumberError),
    derive(
        Clone,
        Copy,
        Debug,
        Display,
        PartialEq,
        Eq,
        PartialOrd,
        Ord,
        Hash,
        TryFrom,
        Into,
        Serialize,
        Deserialize
    ),
)]
pub struct MouseButtonNumber(u8);

/// A mouse button number outside `1..=REPORT_BUTTONS_MAX`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
#[error("mouse button {0} is not between 1 and {REPORT_BUTTONS_MAX}")]
pub struct MouseButtonNumberError(pub u8);

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "nutype custom validators receive a reference to the wrapped value"
)]
const fn validate_button_number(value: &u8) -> Result<(), MouseButtonNumberError> {
    if matches!(value, 1..=REPORT_BUTTONS_MAX) {
        Ok(())
    } else {
        Err(MouseButtonNumberError(*value))
    }
}

impl MouseButtonNumber {
    /// The number, `1..=REPORT_BUTTONS_MAX`.
    #[must_use]
    pub const fn get(self) -> u8 {
        self.into_inner()
    }

    /// The bit of this button in a 16-bit button mask.
    #[must_use]
    pub const fn mask(self) -> u16 {
        1 << (self.into_inner() - 1)
    }

    /// Every button a 16-bit mask presses, ascending.
    pub fn in_mask(mask: u16) -> impl Iterator<Item = Self> {
        (1..=REPORT_BUTTONS_MAX)
            .filter(move |n| mask & (1 << (n - 1)) != 0)
            .filter_map(|n| Self::try_new(n).ok())
    }
}

/// The mouse buttons the agent gives a flash slot whose action the mouse
/// cannot run: past the eight buttons operating systems name (left, right,
/// middle, back, forward and the three after), so no application treats
/// them as anything, yet inside the report's sixteen. Taken from the top
/// down, as tools that set the extra buttons by hand tend to start from 9.
pub const AGENT_BUTTONS: std::ops::RangeInclusive<u8> = 9..=REPORT_BUTTONS_MAX;

/// Whether `button` is one [`AGENT_BUTTONS`] holds.
#[must_use]
pub fn is_agent_button(button: MouseButtonNumber) -> bool {
    AGENT_BUTTONS.contains(&button.get())
}

/// A mouse button [`AGENT_BUTTONS`] holds: one the OS hook reports by number
/// ([`ButtonId::Numbered`]). Buttons 1 to 8 have named [`ButtonId`]s, so
/// none of them is one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AgentButton(MouseButtonNumber);

impl AgentButton {
    /// `button`, when [`AGENT_BUTTONS`] holds it.
    #[must_use]
    pub fn new(button: MouseButtonNumber) -> Option<Self> {
        is_agent_button(button).then_some(Self(button))
    }

    /// Button `number`, when [`AGENT_BUTTONS`] holds it.
    #[must_use]
    pub fn from_number(number: u8) -> Option<Self> {
        Self::new(MouseButtonNumber::try_new(number).ok()?)
    }

    /// The button's number in the HID report.
    #[must_use]
    pub const fn number(self) -> MouseButtonNumber {
        self.0
    }
}

impl std::fmt::Display for AgentButton {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

/// Whether OS input from the device `usb` comes from a mouse whose
/// onboard flash holds its bindings, so the hook leaves its buttons as the
/// flash makes them and catches only the [`AGENT_BUTTONS`] the agent gave
/// its slots. Which ids those are is the device registry's decision.
#[must_use]
pub const fn is_flash_bindings_input(usb: UsbId) -> bool {
    openlogi_device_registry::g700::is_g700_input(usb)
}

/// A firmware function a flash binding can run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FlashFunction {
    /// Scroll left, as the wheel tilts.
    WheelLeft,
    /// Scroll right, as the wheel tilts.
    WheelRight,
    /// Show the battery level on the DPI LEDs.
    BatteryLevel,
    /// Next DPI mode, stopping at the last.
    ResolutionUp,
    /// Next DPI mode, wrapping around.
    ResolutionCycleUp,
    /// Previous DPI mode, stopping at the first.
    ResolutionDown,
    /// Previous DPI mode, wrapping around.
    ResolutionCycleDown,
    /// Next profile, stopping at the last.
    ProfileUp,
    /// Next profile, wrapping around.
    ProfileCycleUp,
    /// Previous profile, stopping at the first.
    ProfileDown,
    /// Previous profile, wrapping around.
    ProfileCycleDown,
    /// A function code nothing names, kept as read.
    Other(u16),
}

/// What one button of a flash profile does on its own, without OpenLogi.
///
/// Mirrors the device's binding codec closely enough to round-trip every
/// binding it reads: a binding this crate cannot name is [`Self::Raw`] and
/// goes back to the mouse as it came.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FlashBinding {
    /// Press these mouse buttons: button `n` is bit `n - 1`.
    MouseButtons(u16),
    /// Press a key, a HID keyboard usage, with the HID modifier byte held.
    Key {
        /// The HID keyboard modifier byte.
        modifiers: u8,
        /// The HID keyboard usage (page `0x07`).
        usage: u8,
    },
    /// Press a HID consumer-control usage (page `0x0C`).
    Consumer(u16),
    /// Run a firmware function.
    Function(FlashFunction),
    /// Do nothing.
    Disabled,
    /// Run the macro stored at this address of onboard memory.
    Macro {
        /// The memory page.
        page: u8,
        /// The offset within the page, in 16-bit words.
        word_offset: u8,
    },
    /// Bytes nothing names, kept as read.
    Raw([u8; 3]),
}

/// The consumer usages of the media actions.
const MEDIA_USAGES: [(Action, u16); 6] = [
    (Action::PlayPause, 0x00cd),
    (Action::NextTrack, 0x00b5),
    (Action::PrevTrack, 0x00b6),
    (Action::VolumeUp, 0x00e9),
    (Action::VolumeDown, 0x00ea),
    (Action::MuteVolume, 0x00e2),
];

/// The firmware functions that are actions.
const FUNCTION_ACTIONS: [(Action, FlashFunction); 9] = [
    (Action::HorizontalScrollLeft, FlashFunction::WheelLeft),
    (Action::HorizontalScrollRight, FlashFunction::WheelRight),
    (Action::ShowBatteryLevel, FlashFunction::BatteryLevel),
    (Action::NextDpiPreset, FlashFunction::ResolutionUp),
    (Action::CycleDpiPresets, FlashFunction::ResolutionCycleUp),
    (Action::PreviousDpiPreset, FlashFunction::ResolutionDown),
    (Action::NextOnboardProfile, FlashFunction::ProfileUp),
    (Action::CycleOnboardProfiles, FlashFunction::ProfileCycleUp),
    (Action::PreviousOnboardProfile, FlashFunction::ProfileDown),
];

/// The actions of mouse buttons 1 to 9. A press of one past them is an
/// [`Action::MouseButton`].
const BUTTON_ACTIONS: [Action; 9] = [
    Action::LeftClick,
    Action::RightClick,
    Action::MiddleClick,
    Action::MouseBack,
    Action::MouseForward,
    Action::MouseButton6,
    Action::MouseButton7,
    Action::MouseButton8,
    Action::MouseButton9,
];

impl FlashBinding {
    /// The binding that makes the mouse itself run `action`, written for
    /// `host`'s modifier keys; `None` when the mouse cannot run it and the
    /// agent must ([`SlotIntent::Agent`]).
    ///
    /// Of the keyboard actions only a recorded chord
    /// ([`Action::CustomShortcut`]) is stored: the named editing and browser
    /// shortcuts are a different chord per host, which the agent presses
    /// right where the mouse would press one chord everywhere.
    #[must_use]
    pub fn of_action(action: &Action, host: ModifierHost) -> Option<Self> {
        if let Some(index) = BUTTON_ACTIONS.iter().position(|a| a == action) {
            return Some(Self::MouseButtons(1 << index));
        }
        if let Some((_, usage)) = MEDIA_USAGES.iter().find(|(a, _)| a == action) {
            return Some(Self::Consumer(*usage));
        }
        if let Some((_, function)) = FUNCTION_ACTIONS.iter().find(|(a, _)| a == action) {
            return Some(Self::Function(*function));
        }
        match action {
            Action::MouseButton(number) => Some(Self::MouseButtons(number.mask())),
            Action::CustomShortcut(combo) => Some(Self::Key {
                modifiers: combo.hid_modifiers(host),
                usage: combo.key().code(),
            }),
            Action::None => Some(Self::Disabled),
            _ => None,
        }
    }

    /// The action this binding runs, as `host` reads its modifier keys;
    /// `None` for one no action stands for: several buttons at once, a key
    /// a shortcut cannot hold, a consumer usage or function without an
    /// action, a macro, or bytes nothing names. [`Self::of_action`] of the
    /// answer writes this binding back, up to the spelling of a chord's
    /// primary modifier (see [`KeyCombo::from_hid`]).
    #[must_use]
    pub fn action(&self, host: ModifierHost) -> Option<Action> {
        match *self {
            Self::MouseButtons(mask) => {
                let mut pressed = MouseButtonNumber::in_mask(mask);
                let (Some(button), None) = (pressed.next(), pressed.next()) else {
                    return None;
                };
                Some(
                    BUTTON_ACTIONS
                        .get(usize::from(button.get() - 1))
                        .cloned()
                        .unwrap_or(Action::MouseButton(button)),
                )
            }
            Self::Key { modifiers, usage } => KeyboardUsage::try_from(usage)
                .ok()
                .map(|key| Action::CustomShortcut(KeyCombo::from_hid(modifiers, key, host))),
            Self::Consumer(usage) => MEDIA_USAGES
                .iter()
                .find(|(_, u)| *u == usage)
                .map(|(action, _)| action.clone()),
            Self::Function(function) => FUNCTION_ACTIONS
                .iter()
                .find(|(_, f)| *f == function)
                .map(|(action, _)| action.clone()),
            Self::Disabled => Some(Action::None),
            Self::Macro { .. } | Self::Raw(_) => None,
        }
    }

    /// The single mouse button this binding presses, if it presses exactly
    /// one.
    #[must_use]
    pub fn single_button(&self) -> Option<MouseButtonNumber> {
        let Self::MouseButtons(mask) = *self else {
            return None;
        };
        let mut pressed = MouseButtonNumber::in_mask(mask);
        match (pressed.next(), pressed.next()) {
            (Some(button), None) => Some(button),
            _ => None,
        }
    }

    /// The mouse buttons this binding presses.
    pub fn buttons(&self) -> impl Iterator<Item = MouseButtonNumber> + use<> {
        let mask = match *self {
            Self::MouseButtons(mask) => mask,
            _ => 0,
        };
        MouseButtonNumber::in_mask(mask)
    }
}

/// The firmware functions only a mouse's flash runs. The host has nothing to
/// run for them, so only a flash-bindings mouse is offered them, and a slot
/// bound to one stays on the mouse even where an app profile overrides it.
pub const MOUSE_ONLY_FUNCTIONS: [Action; 4] = [
    Action::ShowBatteryLevel,
    Action::NextOnboardProfile,
    Action::PreviousOnboardProfile,
    Action::CycleOnboardProfiles,
];

/// Whether the agent runs `action` against the device it selects rather
/// than the one pressed: the DPI, pointer-speed and wheel-mode actions, the
/// G-Shift layer, the keypad pages and the Easy-Switch channels. A flash
/// mouse is never the device the agent selects — it reports no HID++ 2.0
/// identity — so on its slots such an action would act on another device;
/// it runs only where the flash runs it itself ([`FlashBinding::of_action`]).
#[must_use]
pub fn acts_on_selected_device(action: &Action) -> bool {
    matches!(
        action,
        Action::NextDpiPreset
            | Action::PreviousDpiPreset
            | Action::CycleDpiPresets
            | Action::SetDpiPreset(_)
            | Action::DpiShift
            | Action::TogglePrecisionMode
            | Action::ToggleSmartShift
            | Action::GShift
            | Action::NextKeypadPage
            | Action::PreviousKeypadPage
            | Action::EasySwitchChannel1
            | Action::EasySwitchChannel2
            | Action::EasySwitchChannel3
    )
}

/// `binding` as the agent runs it for a flash slot: an action that would act
/// on the selected device ([`acts_on_selected_device`]) does nothing.
#[must_use]
pub fn flash_hook_binding(binding: Binding) -> Binding {
    binding.map_actions(|action| {
        if acts_on_selected_device(&action) {
            Action::None
        } else {
            action
        }
    })
}

/// Whether the host can run `action` for a flash slot: neither a
/// [`MOUSE_ONLY_FUNCTIONS`] function nor a press of a numbered mouse button,
/// which only the flash makes, nor an action on the selected device.
fn host_runs(action: &Action) -> bool {
    !(MOUSE_ONLY_FUNCTIONS.contains(action)
        || matches!(action, Action::MouseButton(_))
        || acts_on_selected_device(action))
}

/// Whether a host's OS input hook sees the [`AGENT_BUTTONS`], so the agent
/// can run what a slot routed to one asks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AgentButtonHook {
    /// It sees them: evdev on Linux reports `BTN_` codes up to button 16,
    /// a macOS event tap numbers every other-mouse button.
    Sees,
    /// It does not: the Windows low-level mouse hook reports the two X
    /// buttons and nothing past them.
    Blind,
}

impl AgentButtonHook {
    /// The hook this build runs.
    pub const CURRENT: Self = if cfg!(target_os = "windows") {
        Self::Blind
    } else {
        Self::Sees
    };
}

/// What [`flash_intents`] needs to know of the host: how it reads modifier
/// keys, and whether its hook sees the agent buttons.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FlashHost {
    /// How chords are written for the host.
    pub modifiers: ModifierHost,
    /// Whether its hook sees the agent buttons.
    pub hook: AgentButtonHook,
}

impl FlashHost {
    /// The host this build runs on.
    pub const CURRENT: Self = Self {
        modifiers: ModifierHost::CURRENT,
        hook: AgentButtonHook::CURRENT,
    };
}

/// Why a slot whose action only the agent can run is not given to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RefusedSlot {
    /// The slot is a primary button. Handed to the agent it would press an
    /// agent button, and the mouse would have no left or right click while
    /// no agent runs, so it plays its layout default instead.
    PrimaryButton,
    /// This host's hook cannot see agent buttons ([`AgentButtonHook::Blind`]),
    /// so nothing would run the action; the slot keeps what the mouse holds.
    HookBlind,
    /// The action acts on the device the agent selects, never the flash
    /// mouse ([`acts_on_selected_device`]); the slot keeps what the mouse
    /// holds.
    DeviceAction,
}

/// What the configuration wants of one flash slot.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SlotIntent {
    /// Nothing: the slot keeps whatever the mouse holds, macro or not.
    Keep,
    /// The mouse runs the slot's action itself.
    Native(FlashBinding),
    /// The agent runs it: the slot presses one of the [`AGENT_BUTTONS`].
    Agent,
    /// The agent would run it but may not ([`RefusedSlot`]).
    Refused(RefusedSlot),
}

/// The slots the agent may never take: without it the mouse must still
/// click.
const PRIMARY_SLOTS: [ButtonId; 2] = [ButtonId::LeftClick, ButtonId::RightClick];

/// What `config` wants of each slot of `layout` on the device `key`, in slot
/// order, for `host`: chords written for its modifier keys, and no slot
/// handed to an agent its hook cannot see ([`RefusedSlot::HookBlind`]).
///
/// A slot with no stored binding is left as the mouse holds it. A stored
/// single action the mouse can run goes to the flash, unless an app profile
/// overrides the slot and the host can run the action too — the slot must
/// then press an agent button, so the agent can run either per app. Any
/// other binding (an action only the host runs, a long press, a gesture) is
/// the agent's. An app override of a slot with no stored binding, or of one
/// bound to a function only the mouse runs, has nothing to run in the
/// other apps and is not applied. A primary button is never handed to the
/// agent ([`RefusedSlot::PrimaryButton`]), and nor is an action on the
/// selected device the flash cannot run ([`RefusedSlot::DeviceAction`]).
#[must_use]
pub fn flash_intents(
    config: &Config,
    key: &ConfigKey,
    layout: &GamingLayout,
    flash_host: FlashHost,
) -> Vec<SlotIntent> {
    let host = flash_host.modifiers;
    let device = config.devices.get(key);
    let app_overridden = |button: ButtonId| {
        device.is_some_and(|device| {
            device
                .per_app_bindings
                .values()
                .any(|bindings| bindings.contains_key(&button))
        })
    };
    let agent_for = |button: ButtonId, action: Option<&Action>| {
        if PRIMARY_SLOTS.contains(&button) {
            SlotIntent::Refused(RefusedSlot::PrimaryButton)
        } else if action.is_some_and(acts_on_selected_device) {
            SlotIntent::Refused(RefusedSlot::DeviceAction)
        } else if flash_host.hook == AgentButtonHook::Blind {
            SlotIntent::Refused(RefusedSlot::HookBlind)
        } else {
            SlotIntent::Agent
        }
    };
    layout
        .slots
        .iter()
        .map(
            |&Slot { button, .. }| match device.and_then(|device| device.bindings.get(&button)) {
                None => SlotIntent::Keep,
                Some(Binding::Single(action)) => match FlashBinding::of_action(action, host) {
                    Some(native) if app_overridden(button) && host_runs(action) => {
                        // A primary button the agent may not take keeps its
                        // native action everywhere rather than losing it.
                        match agent_for(button, None) {
                            SlotIntent::Refused(RefusedSlot::PrimaryButton) => {
                                SlotIntent::Native(native)
                            }
                            intent => intent,
                        }
                    }
                    Some(native) => SlotIntent::Native(native),
                    None => agent_for(button, Some(action)),
                },
                Some(_) => agent_for(button, None),
            },
        )
        .collect()
}

/// Where a profile's bindings go: what [`plan_flash_bindings`] decided.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct FlashPlan {
    /// Every slot's binding as the profile should hold it, in slot order.
    pub bindings: Vec<FlashBinding>,
    /// The agent button each agent-run slot presses, and the slot's button.
    pub routed: BTreeMap<MouseButtonNumber, ButtonId>,
    /// Agent-run slots no free agent button was left for. They keep what
    /// the mouse holds.
    pub unrouted: Vec<ButtonId>,
}

/// Whether a sync may change a profile's bindings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FlashSync {
    /// The profile's configuration is what the agent last brought it to:
    /// the flash stays as it is, whatever another tool made of it, and the
    /// plan reads which agent buttons it holds for the agent-run slots. Only
    /// a slot still owed a button ([`ProfileRequest::unrouted`]) changes.
    #[default]
    Observe,
    /// The profile's configuration changed since: the plan lays out what it
    /// asks, to be written where it differs from the flash.
    Write,
}

/// What one onboard profile of a flash mouse is asked to hold, with what the
/// agent knows of it: the request [`plan_flash_bindings`] lays out.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct ProfileRequest {
    /// What the profile's configuration wants of each slot, in slot order.
    pub intents: Vec<SlotIntent>,
    /// The agent buttons the agent itself gave the profile's slots when it
    /// last wrote them, and each slot's button: the only presses of an
    /// [`AGENT_BUTTONS`] button the agent may take back. A profile another
    /// tool made can press those buttons on purpose.
    pub owned: BTreeMap<MouseButtonNumber, ButtonId>,
    /// The agent-run slots no agent button was free for when the agent last
    /// wrote the profile. The mouse's other profiles may have given one up
    /// since, so an observed profile is offered one again.
    pub unrouted: Vec<ButtonId>,
    /// Whether the plan may change the profile.
    pub sync: FlashSync,
}

impl ProfileRequest {
    /// Lay out `intents`, with nothing owned.
    #[must_use]
    pub fn write(intents: Vec<SlotIntent>) -> Self {
        Self {
            intents,
            owned: BTreeMap::new(),
            unrouted: Vec::new(),
            sync: FlashSync::Write,
        }
    }
}

/// Lay out the bindings of one profile of a mouse with `layout`, which
/// holds `current` now, so that it does what `request` asks.
///
/// Observed ([`FlashSync::Observe`]), the profile keeps `current`, and an
/// agent-run slot is routed to the agent button it already presses, if any;
/// a slot of [`ProfileRequest::unrouted`] takes a free one as if written.
///
/// Written ([`FlashSync::Write`]), a slot the agent runs presses an
/// [`AGENT_BUTTONS`] button nothing else presses: no other slot of the
/// profile, and none of `reserved`, the buttons the mouse's other profiles
/// press, so the hook never takes a button some profile means natively and
/// each agent button names one slot of one profile. A button of
/// [`ProfileRequest::owned`] stays this profile's even where a copy of it
/// presses it too. A slot that already presses a free agent button keeps it,
/// so a write moves no assignment that need not move; the rest take the
/// highest free one. One left without keeps what it presses, and no slot is
/// routed to a button it presses. A slot the configuration no longer names that still
/// presses the agent button the agent gave it goes back to `layout`'s
/// default: kept, it would press a button the hook no longer catches.
/// Slots past the shorter of `current` and the intents are left as they
/// are.
#[must_use]
pub fn plan_flash_bindings(
    layout: &GamingLayout,
    current: &[FlashBinding],
    reserved: &BTreeSet<MouseButtonNumber>,
    request: &ProfileRequest,
) -> FlashPlan {
    let intents = &request.intents;
    let reserved: BTreeSet<MouseButtonNumber> = reserved
        .iter()
        .filter(|button| !request.owned.contains_key(button))
        .copied()
        .collect();
    if request.sync == FlashSync::Observe {
        return observed_plan(layout, current, reserved, request);
    }
    let mut bindings = current.to_vec();
    for (slot, (binding, intent)) in bindings.iter_mut().zip(intents).enumerate() {
        let default = layout.flash_defaults.get(slot);
        match intent {
            SlotIntent::Native(native) => *binding = *native,
            SlotIntent::Refused(RefusedSlot::PrimaryButton) => {
                if let Some(default) = default {
                    *binding = *default;
                }
            }
            SlotIntent::Keep => {
                let released = binding.single_button().is_some_and(|button| {
                    request.owned.get(&button) == layout.slots.get(slot).map(|slot| &slot.button)
                });
                if released && let Some(default) = default {
                    *binding = *default;
                }
            }
            SlotIntent::Agent
            | SlotIntent::Refused(RefusedSlot::HookBlind | RefusedSlot::DeviceAction) => {}
        }
    }
    let agent_slots: Vec<usize> = intents
        .iter()
        .take(current.len())
        .enumerate()
        .filter_map(|(slot, intent)| (*intent == SlotIntent::Agent).then_some(slot))
        .collect();
    let mut pressed = reserved;
    pressed.extend(
        bindings
            .iter()
            .enumerate()
            .filter(|(slot, _)| !agent_slots.contains(slot))
            .flat_map(|(_, binding)| binding.buttons()),
    );
    let routes = route_agent_slots(current, &agent_slots, &pressed);
    for (button, &slot) in &routes.routed {
        bindings[slot] = FlashBinding::MouseButtons(button.mask());
    }
    FlashPlan {
        bindings,
        routed: routes
            .routed
            .into_iter()
            .filter_map(|(button, slot)| Some((button, layout.slots.get(slot)?.button)))
            .collect(),
        unrouted: slot_buttons(layout, &routes.unrouted),
    }
}

/// Where [`route_agent_slots`] sent each slot.
struct AgentRoutes {
    /// The agent button a slot presses, and the slot.
    routed: BTreeMap<MouseButtonNumber, usize>,
    /// The slots no button was free for.
    unrouted: BTreeSet<usize>,
}

/// Gives each of `slots` an agent button nothing else presses: none of
/// `pressed`, and no other of `slots`, those left without included. Such a
/// slot keeps its binding in `current`, so a button it presses is withdrawn
/// from the slot that was given it, until no two share one.
fn route_agent_slots(
    current: &[FlashBinding],
    slots: &[usize],
    pressed: &BTreeSet<MouseButtonNumber>,
) -> AgentRoutes {
    let mut unrouted = BTreeSet::new();
    loop {
        let mut taken = pressed.clone();
        taken.extend(
            unrouted
                .iter()
                .flat_map(|&slot: &usize| current[slot].buttons()),
        );
        let mut routed = BTreeMap::new();
        let mut waiting = Vec::new();
        for &slot in slots.iter().filter(|slot| !unrouted.contains(*slot)) {
            match current[slot].single_button() {
                Some(button) if is_agent_button(button) && taken.insert(button) => {
                    routed.insert(button, slot);
                }
                _ => waiting.push(slot),
            }
        }
        let settled = unrouted.len();
        for slot in waiting {
            let free = AGENT_BUTTONS
                .rev()
                .filter_map(|n| MouseButtonNumber::try_new(n).ok())
                .find(|button| !taken.contains(button));
            if let Some(button) = free {
                taken.insert(button);
                routed.insert(button, slot);
            } else {
                unrouted.insert(slot);
            }
        }
        if unrouted.len() == settled {
            return AgentRoutes { routed, unrouted };
        }
    }
}

/// The buttons of `slots` of `layout`, in slot order.
fn slot_buttons(layout: &GamingLayout, slots: &BTreeSet<usize>) -> Vec<ButtonId> {
    slots
        .iter()
        .filter_map(|&slot| Some(layout.slots.get(slot)?.button))
        .collect()
}

/// The plan that leaves `current` as it is, but for the slots `request` is
/// still owed a button for: each agent-run slot that presses one agent
/// button, and no other slot presses it, is routed there.
fn observed_plan(
    layout: &GamingLayout,
    current: &[FlashBinding],
    reserved: BTreeSet<MouseButtonNumber>,
    request: &ProfileRequest,
) -> FlashPlan {
    let agent_slots = |owed: bool| {
        current
            .iter()
            .zip(&request.intents)
            .zip(layout.slots)
            .enumerate()
            .filter(move |(_, ((_, intent), slot))| {
                **intent == SlotIntent::Agent && request.unrouted.contains(&slot.button) == owed
            })
            .map(|(slot, _)| slot)
    };
    let owed: Vec<usize> = agent_slots(true).collect();
    let mut pressed = reserved;
    pressed.extend(
        current
            .iter()
            .enumerate()
            .filter(|(slot, _)| !owed.contains(slot))
            .flat_map(|(_, binding)| binding.buttons()),
    );
    let owed_routes = route_agent_slots(current, &owed, &pressed);
    let mut bindings = current.to_vec();
    for (button, &slot) in &owed_routes.routed {
        bindings[slot] = FlashBinding::MouseButtons(button.mask());
    }
    let press_count = |button: MouseButtonNumber| {
        bindings
            .iter()
            .filter(|binding| binding.buttons().any(|b| b == button))
            .count()
    };
    let held = agent_slots(false).filter_map(|slot| {
        let button = bindings[slot].single_button()?;
        (is_agent_button(button) && press_count(button) == 1).then_some((button, slot))
    });
    let routed = held
        .chain(owed_routes.routed)
        .map(|(button, slot)| (button, layout.slots[slot].button))
        .collect();
    FlashPlan {
        routed,
        unrouted: slot_buttons(layout, &owed_routes.unrouted),
        bindings,
    }
}

/// Where a write of a mouse's flash bindings stands.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum FlashWrite {
    /// Nothing is queued or running.
    #[default]
    Idle,
    /// A change waits for the write to start.
    Pending,
    /// The mouse is being written; a profile page rewrite takes seconds.
    Writing,
    /// The last write failed, and why.
    Failed(String),
}

/// The flash bindings of one mouse as the agent last read or wrote them.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct FlashBindingsState {
    /// The directory index of the profile the mouse plays, whose bindings
    /// these are; `None` before the first read, or while the mouse plays its
    /// factory profile, which has no page to hold bindings.
    pub profile: Option<u8>,
    /// The played profile's bindings, in slot order.
    pub slots: Vec<FlashBinding>,
    /// The agent button each agent-run slot presses, and the slot's button.
    pub routed: BTreeMap<MouseButtonNumber, ButtonId>,
    /// Agent-run slots no free agent button was left for.
    pub unrouted: Vec<ButtonId>,
    /// Where the write of a configuration change stands.
    pub write: FlashWrite,
    /// The memory page of the played profile: what its OpenLogi
    /// configuration is stored under
    /// ([`Config::flash_profile_config`](crate::config::Config::flash_profile_config)).
    /// `None` exactly when [`Self::profile`] is.
    pub page: Option<u8>,
}

impl FlashBindingsState {
    /// What slot `button` of `layout` holds, if it was read.
    #[must_use]
    pub fn slot(&self, layout: &GamingLayout, button: ButtonId) -> Option<&FlashBinding> {
        self.slots.get(usize::from(layout.slot_of(button)?))
    }

    /// Whether the agent runs `button`'s action: the slot presses an agent
    /// button the hook catches.
    #[must_use]
    pub fn routed_to_agent(&self, button: ButtonId) -> bool {
        self.routed.values().any(|&b| b == button)
    }
}

#[cfg(test)]
mod tests;
