//! Per-device capture plans: what each online device's HID++ capture session
//! should divert, plus the device's own binding maps for dispatch.
//!
//! The orchestrator rebuilds the shared plan list from config + inventory for
//! *every* online device (not just the GUI's selection), and the capture
//! watcher diffs it into running sessions. Keeping the binding maps inside the
//! plan is what makes dispatch per-device: an input is resolved against the
//! plan of the session it arrived on, never against a global selected-device
//! map.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use openlogi_core::binding::{
    Action, Binding, ButtonId, GamingLayout, GestureDirection, default_binding,
};
use openlogi_core::bindings::{button_bindings_for, hidpp_gesture_maps_for, oshook_gestures_for};
use openlogi_core::config::{Config, MomentumScrolling, OnboardMemory, ThumbwheelSensitivity};
use openlogi_core::device_order::PhysicalDeviceKey;
use openlogi_hid::DeviceRoute;
use openlogi_hid::reprog_controls::DPI_MODE_SHIFT_CIDS;
use openlogi_hid::session::gesture::{
    CaptureSpec, DIVERTABLE_STANDARD_BUTTONS, GESTURE_SOURCE_BUTTONS, HostMode, OnboardTarget,
    SlotRoute,
};
use tokio::sync::watch;

use crate::runtime::PointerSelection;

/// Hardware identity of one HID++ capture session.
///
/// Equality is the rearm contract: changing any field requires restoring the
/// old firmware diversion before a replacement session may start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureTarget {
    /// Physical identity used to serialize firmware ownership even when the
    /// config entry carrying this device's settings is adopted or renamed.
    pub physical_key: PhysicalDeviceKey,
    /// HID++ route the session opens.
    pub route: DeviceRoute,
    /// Exact controls and reporting modes the session owns in firmware.
    pub spec: CaptureSpec,
    /// Orchestrator generation bumped after reconnect or system wake, forcing
    /// a rearm even when route and diversion still compare equal.
    pub rearm_generation: u64,
}

/// Action resolution and stateful dispatch configuration for captured input.
///
/// This may be hot-replaced while [`CaptureTarget`] stays armed. The manager
/// cancels input lifecycles admitted under the previous value before using the
/// replacement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchPlan {
    /// Current config namespace for actions from this physical device. Unlike
    /// [`CaptureTarget::physical_key`], this may change when settings are
    /// adopted and therefore hot-refreshes without touching firmware.
    pub config_key: String,
    /// Per-button immediate or threshold bindings for this device (per-app effective).
    pub bindings: BTreeMap<ButtonId, Binding>,
    /// Per-direction map for each HID++ gesture source (the dedicated gesture
    /// button, the MX Master 4 haptic panel) in gesture mode on this device,
    /// keyed by the button its captured swipes dispatch as; empty when none
    /// gestures.
    pub gesture_bindings: BTreeMap<ButtonId, BTreeMap<GestureDirection, Action>>,
    /// Back/Forward gesture maps resolved from device-owned HID++ raw XY.
    /// On Windows and Linux the OS hook remains a passive fallback; these maps also
    /// remain available while an old diversion is draining.
    pub side_gesture_bindings: BTreeMap<ButtonId, BTreeMap<GestureDirection, Action>>,
    /// This device's effective thumb-wheel sensitivity (device override or the
    /// app-wide default).
    pub thumbwheel_sensitivity: ThumbwheelSensitivity,
    /// Whether this device's wheel scrolls inverted, so the scrolling the
    /// agent posts for it — a wheel-hold button's horizontal scroll, and the
    /// diverted smooth wheel, whose native invert bit has no effect — follows
    /// it as Logi Options+ does. Read from the
    /// inversion source the main wheel uses on the device's current link,
    /// which [`plan_for_device`] cannot see: the orchestrator fills it in,
    /// as it does `pointer`.
    pub invert_wheel: bool,
    /// This device's effective momentum-scrolling settings (device override
    /// or the app-wide default), carried with each report of its diverted
    /// main wheel.
    pub momentum: MomentumScrolling,
    /// Pointer context used to select these mouse bindings; absent for the
    /// explicitly focused policy and keyboard input.
    pub(crate) pointer: Option<PointerSelection>,
    /// Bindings used while G-Shift is held.
    pub shift_bindings: BTreeMap<ButtonId, Binding>,
}

/// One device's independently versioned hardware target and dispatch plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceCapturePlan {
    /// Hardware state whose changes require a capture-session restart.
    pub target: CaptureTarget,
    /// Hot-replaceable action resolution for input from that target.
    pub dispatch: DispatchPlan,
}

impl DeviceCapturePlan {
    #[must_use]
    pub fn with_onboard(mut self, config: &Config, layout: Option<&GamingLayout>) -> Self {
        let key = &self.dispatch.config_key;
        let shift = config.uses_gshift(key);
        // Spy reports carry no motion, so gesture buttons stay with the OS hook.
        let gestures = config.stored_bindings(key);
        let keeps_gestures =
            |button: ButtonId| matches!(gestures.get(&button), Some(Binding::Gesture(_)));
        let may_capture = |button: ButtonId| {
            config.app_settings.capture_mouse_events || !button.is_os_hook_button()
        };
        self.target.spec.onboard = match config.effective_onboard_memory(key, layout) {
            None => None,
            Some(OnboardMemory::Profile(index)) => Some(OnboardTarget::Profile(index)),
            Some(OnboardMemory::Off) => {
                let diverted = &self.target.spec.divert_buttons;
                // Without a layout, host mode only hands DPI and report rate
                // to the host.
                let slots = layout.map_or_else(Vec::new, |layout| {
                    layout
                        .buttons()
                        .map(|button| {
                            let captured = layout.needs_host_mode(button)
                                || (shift
                                    && may_capture(button)
                                    && !keeps_gestures(button)
                                    && layout.remappable().any(|b| b == button))
                                || diverted.iter().any(|&(_, b)| b == button);
                            let route = if captured {
                                SlotRoute::Captured
                            } else {
                                SlotRoute::Native
                            };
                            (button, route)
                        })
                        .collect()
                });
                Some(OnboardTarget::Host(HostMode {
                    slots,
                    report_rate: config.report_rate(key),
                }))
            }
        };
        self
    }

    /// Hand the `0x1b04` controls in `owned` to another session on the same
    /// device: they leave every divert set of this plan, and the dispatch map
    /// keeps resolving them so a press the other session forwards still finds
    /// its action.
    pub(crate) fn release_controls(&mut self, owned: &BTreeMap<u16, ButtonId>) {
        let spec = &mut self.target.spec;
        let before = spec.divert_buttons.len()
            + spec.divert_gesture_buttons.len()
            + spec.divert_gesture_sources.len()
            + spec.divert_wheel_buttons.len();
        spec.divert_buttons
            .retain(|(cid, _)| !owned.contains_key(cid));
        spec.divert_gesture_buttons
            .retain(|(cid, _)| !owned.contains_key(cid));
        spec.divert_gesture_sources
            .retain(|cid| !owned.contains_key(cid));
        spec.divert_wheel_buttons
            .retain(|(cid, _)| !owned.contains_key(cid));
        let released = before
            - spec.divert_buttons.len()
            - spec.divert_gesture_buttons.len()
            - spec.divert_gesture_sources.len()
            - spec.divert_wheel_buttons.len();
        if released > 0 {
            tracing::debug!(
                released,
                route = %self.target.route,
                "controls left to the keyboard session"
            );
        }
    }
}

/// Armed capture plans plus the latest route of every online physical device.
///
/// Plans omit a disabled device so capture leaves it native. Its route stays
/// here so a pending restore can follow the mouse onto another receiver.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CapturePublication {
    plans: Vec<DeviceCapturePlan>,
    routes: BTreeMap<PhysicalDeviceKey, DeviceRoute>,
}

impl CapturePublication {
    /// Plans to arm and the routes restoration may follow.
    #[must_use]
    pub(crate) fn new(
        plans: Vec<DeviceCapturePlan>,
        routes: BTreeMap<PhysicalDeviceKey, DeviceRoute>,
    ) -> Self {
        Self { plans, routes }
    }

    /// A publication whose routes are the routes of `plans`.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn from_plans(plans: Vec<DeviceCapturePlan>) -> Self {
        let mut routes = BTreeMap::new();
        for plan in &plans {
            routes
                .entry(plan.target.physical_key.clone())
                .or_insert_with(|| plan.target.route.clone());
        }
        Self { plans, routes }
    }

    /// Capture sessions the watcher may arm.
    #[must_use]
    pub(crate) fn plans(&self) -> &[DeviceCapturePlan] {
        &self.plans
    }

    /// Latest route of `key`, including when that device is not being captured.
    #[must_use]
    pub(crate) fn restore_route(&self, key: &PhysicalDeviceKey) -> Option<&DeviceRoute> {
        self.routes.get(key)
    }

    /// Whether a plan here hands the main wheel at `route` to its capture
    /// session, which then owns that wheel's reporting mode.
    #[must_use]
    pub(crate) fn diverts_main_wheel(&self, route: &DeviceRoute) -> bool {
        self.plans
            .iter()
            .any(|plan| plan.target.route == *route && plan.target.spec.divert_main_wheel.is_some())
    }
}

/// Read-only, lossless, coalescing view of the latest capture publication.
pub type SharedCapturePlans = watch::Receiver<Arc<CapturePublication>>;

/// Middle/Back/Forward gesture maps eligible for device-specific HID++ capture.
///
/// macOS gives these controls exclusively to HID++ because Bluetooth-direct
/// CGEvents may carry no sender identity. Windows and Linux request the same
/// raw-XY capture opportunistically while retaining their native hook map as
/// fallback. Raw XY also keeps the cursor still during the hold, which the hook
/// cannot: it passes motion through.
#[must_use]
pub(crate) fn hidpp_side_gesture_maps_for(
    config: &Config,
    config_key: &str,
    app: Option<&str>,
) -> BTreeMap<ButtonId, BTreeMap<GestureDirection, Action>> {
    if !cfg!(any(
        target_os = "macos",
        target_os = "windows",
        target_os = "linux"
    )) || !config.app_settings.capture_mouse_events
    {
        return BTreeMap::new();
    }
    oshook_gestures_for(config, Some(config_key), app)
        .into_iter()
        .filter(|(button, _)| {
            matches!(
                button,
                ButtonId::MiddleClick | ButtonId::Back | ButtonId::Forward
            )
        })
        .collect()
}

/// Buttons that `config_key` binds unlike the `focused` application while
/// the pointer selects the bindings of `hovered`.
///
/// A per-app override replaces a whole button
/// ([`Config::effective_bindings`]). Every action that another button
/// resolves to, whether tap, hold, or swipe, is therefore the one that the
/// focused application gets.
#[must_use]
pub(crate) fn buttons_unlike_focus(
    config: &Config,
    config_key: Option<&str>,
    hovered: Option<&str>,
    focused: Option<&str>,
) -> BTreeSet<ButtonId> {
    let Some(key) = config_key.filter(|_| hovered != focused) else {
        return BTreeSet::new();
    };
    let here = config.effective_bindings(key, hovered);
    let there = config.effective_bindings(key, focused);
    here.keys()
        .chain(there.keys())
        .filter(|button| here.get(button) != there.get(button))
        .copied()
        .collect()
}

/// `config_key`'s G-Shift layer as bindings.
pub(crate) fn shift_bindings_for(config: &Config, config_key: &str) -> BTreeMap<ButtonId, Binding> {
    config
        .gshift_overrides(config_key)
        .into_iter()
        .flatten()
        .map(|(button, action)| (*button, Binding::Single(action.clone())))
        .collect()
}

/// Whether the thumb wheel is diverted: its sensitivity or a binding of it
/// differs from the native wheel's.
fn captures_thumbwheel(
    bindings: &BTreeMap<ButtonId, Binding>,
    sensitivity: ThumbwheelSensitivity,
) -> bool {
    sensitivity != ThumbwheelSensitivity::DEFAULT
        || [
            ButtonId::Thumbwheel,
            ButtonId::ThumbwheelScrollUp,
            ButtonId::ThumbwheelScrollDown,
        ]
        .iter()
        .any(|button| {
            bindings
                .get(button)
                .is_some_and(|binding| binding.click_action() != default_binding(*button))
        })
}

/// `config_key`'s bindings under each of its profiles: the global one and
/// every per-app profile, as the device runs them with that profile's
/// application in front.
fn profile_bindings(
    config: &Config,
    config_key: &str,
    layout: Option<&GamingLayout>,
) -> Vec<BTreeMap<ButtonId, Binding>> {
    std::iter::once(None)
        .chain(config.app_profiles(config_key).map(Some))
        .map(|app| button_bindings_for(config, Some(config_key), app, layout))
        .collect()
}

/// Whether a capture of `button` can stand in for its native report, so the
/// plan diverts it in every context once any profile needs it diverted.
/// Switching applications then never re-arms the session.
///
/// The OS-hook buttons hold their own click down for as long as the control
/// is ([`ButtonId::is_native_click`]), and a gesture source has no host-visible
/// report to lose. A wheel tilt is left out: its firmware repeats horizontal
/// scroll while held, which one dispatched binding cannot reproduce, so it
/// stays native wherever the current context binds it natively.
fn diverts_across_profiles(button: ButtonId) -> bool {
    button.is_os_hook_button()
        || GESTURE_SOURCE_BUTTONS
            .iter()
            .any(|&(_, source)| source == button)
}

/// Whether `binding` on `button` runs only through a plain HID++ divert.
fn needs_plain_divert(button: ButtonId, binding: &Binding) -> bool {
    // Both decide on release whether the click runs, which only the shared
    // button runtime can do.
    if matches!(binding, Binding::LongPress(_) | Binding::WheelHold(_)) {
        return true;
    }
    let action = binding.click_action();
    // Gesture sources have no host-visible firmware action, so any single
    // binding needs the divert. `None` leaves them native.
    if GESTURE_SOURCE_BUTTONS.map(|(_, b)| b).contains(&button) {
        action != Action::None
    } else {
        action != default_binding(button)
    }
}

/// The device a capture plan is built for.
pub struct PlanDevice<'a> {
    /// The physical device the plan's capture session belongs to.
    pub physical_key: PhysicalDeviceKey,
    /// The key of the device's settings in the config.
    pub config_key: &'a str,
    /// The route the plan captures on.
    pub route: DeviceRoute,
    /// The device's G-series layout, which names the stock functions of its
    /// G buttons. `None` for a device without one.
    pub layout: Option<&'a GamingLayout>,
}

/// Build one device's plan from the config (per-app effective for `app`).
///
/// Dispatch follows `app`. The plain diverts of the OS-hook buttons and the
/// HID++ gesture sources, and the thumb wheel's capture, follow every profile
/// of the device instead, so moving between applications keeps the capture
/// session armed as it is.
#[must_use]
pub fn plan_for_device(
    config: &Config,
    PlanDevice {
        physical_key,
        config_key,
        route,
        layout,
    }: PlanDevice<'_>,
    app: Option<&str>,
    rearm_generation: u64,
    os_mouse_hook_available: bool,
) -> DeviceCapturePlan {
    let bindings = button_bindings_for(config, Some(config_key), app, layout);
    let profiles = profile_bindings(config, config_key, layout);
    let contexts = || std::iter::once(&bindings).chain(&profiles);
    // Gesture-mode OS-hook controls normally stay native so the hook sees the
    // press. Back/Forward may additionally request device-owned HID++ raw XY:
    // macOS uses it exclusively, while Windows and Linux keep the hook as
    // fallback.
    let oshook = oshook_gestures_for(config, Some(config_key), app);
    let side_gesture_bindings = hidpp_side_gesture_maps_for(config, config_key, app);
    // One direction map per HID++ source in gesture mode — several may
    // gesture at once, each armed with its own raw-XY divert (the capture
    // target below derives the CIDs to divert from this map's keys).
    let gesture_bindings = hidpp_gesture_maps_for(config, Some(config_key), app);
    let mut divert_gesture_buttons = Vec::new();
    if os_mouse_hook_available {
        divert_gesture_buttons.extend(
            DIVERTABLE_STANDARD_BUTTONS
                .into_iter()
                .filter(|(_, button)| side_gesture_bindings.contains_key(button)),
        );
    }
    if gesture_bindings.contains_key(&ButtonId::DpiToggle) {
        divert_gesture_buttons.extend(
            DPI_MODE_SHIFT_CIDS
                .into_iter()
                .map(|cid| (cid, ButtonId::DpiToggle)),
        );
    }
    // Wheel-hold turns the main wheel into a virtual thumb wheel, which works
    // only while the agent can post scroll events. Without the mouse hook
    // (on macOS, without Accessibility) Back/Forward are plain-diverted below
    // like a long press instead: the click still runs, and the wheel stays
    // native. Arming then diverts raw wheel only where a control offers it.
    let divert_wheel_buttons: Vec<(u16, ButtonId)> =
        if os_mouse_hook_available && config.app_settings.capture_mouse_events {
            DIVERTABLE_STANDARD_BUTTONS
                .into_iter()
                .filter(|(_, button)| button.supports_wheel_hold())
                .filter(|(_, button)| bindings.get(button).is_some_and(Binding::is_wheel_hold))
                .collect()
        } else {
            Vec::new()
        };
    // The HID++ gesture sources never reach the OS hook, so a non-default
    // single binding on one is deliverable only via a plain HID++ divert — but
    // only while the source is NOT in gesture mode (the raw-XY gesture divert
    // owns a gesturing source's CID).
    let plain_sources = GESTURE_SOURCE_BUTTONS
        .into_iter()
        .filter(|(_, button)| !gesture_bindings.contains_key(button));
    let divert_buttons: Vec<(u16, ButtonId)> = DIVERTABLE_STANDARD_BUTTONS
        .into_iter()
        .chain(plain_sources)
        // These controls are owned by the OS-hook path. The capture opt-out
        // must leave them native even when they carry a non-default binding;
        // HID++-only controls remain independently remappable.
        .filter(|(_, button)| {
            config.app_settings.capture_mouse_events || !button.is_os_hook_button()
        })
        .filter(|(_, button)| !oshook.contains_key(button))
        .filter(|entry| !divert_wheel_buttons.contains(entry))
        .filter(|&(_, button)| {
            let needs = |bindings: &BTreeMap<ButtonId, Binding>| {
                bindings
                    .get(&button)
                    .is_some_and(|binding| needs_plain_divert(button, binding))
            };
            if diverts_across_profiles(button) {
                contexts().any(needs)
            } else {
                needs(&bindings)
            }
        })
        .collect();
    let thumbwheel_sensitivity = config.thumbwheel_sensitivity(config_key);
    DeviceCapturePlan {
        target: CaptureTarget {
            physical_key,
            route,
            spec: CaptureSpec {
                capture_thumbwheel: contexts()
                    .any(|bindings| captures_thumbwheel(bindings, thumbwheel_sensitivity)),
                divert_gesture_sources: GESTURE_SOURCE_BUTTONS
                    .into_iter()
                    .filter(|(_, button)| gesture_bindings.contains_key(button))
                    .map(|(cid, _)| cid)
                    .collect(),
                divert_gesture_buttons,
                divert_buttons,
                divert_wheel_buttons,
                // Needs the device's wheel capabilities and the settings of
                // its current link, so the orchestrator fills it in.
                divert_main_wheel: None,
                onboard: None,
                // Needs to know which sessions the device gets, so the
                // orchestrator fills it in.
                release_leaks: false,
            },
            rearm_generation,
        },
        dispatch: DispatchPlan {
            config_key: config_key.to_owned(),
            bindings,
            gesture_bindings,
            side_gesture_bindings,
            thumbwheel_sensitivity,
            invert_wheel: false,
            momentum: config.momentum_scrolling(config_key),
            pointer: None,
            shift_bindings: shift_bindings_for(config, config_key),
        },
    }
}

#[cfg(test)]
mod tests {
    use openlogi_core::binding::{Binding, LongPressBinding, WheelHoldBinding};
    use openlogi_core::hid::{ProfileIndex, ReportRate};
    use openlogi_hid::reprog_controls::{
        GESTURE_BUTTON_CID, HAPTIC_PANEL_CID, MULTIPLATFORM_GESTURE_BUTTON_CID,
    };

    use super::*;

    fn route() -> DeviceRoute {
        DeviceRoute::Bolt {
            receiver_uid: "cafe".into(),
            slot: 2,
        }
    }

    /// Only a plan that hands its main wheel to capture marks that wheel as
    /// owned, and only for its own route.
    #[test]
    fn a_publication_diverts_only_the_wheel_its_plan_hands_to_capture() {
        let other = DeviceRoute::Bolt {
            receiver_uid: "cafe".into(),
            slot: 3,
        };
        let mut plan = plan_for_device(&Config::default(), "mouse", route(), None, 0, true);
        plan.target.spec.divert_main_wheel =
            Some(openlogi_hid::session::gesture::MainWheelDivert::default());
        let diverting = CapturePublication::from_plans(vec![plan.clone()]);
        assert!(diverting.diverts_main_wheel(&route()));
        assert!(
            !diverting.diverts_main_wheel(&other),
            "another device's wheel stays native"
        );
        plan.target.spec.divert_main_wheel = None;
        assert!(!CapturePublication::from_plans(vec![plan]).diverts_main_wheel(&route()));
        assert!(!CapturePublication::default().diverts_main_wheel(&route()));
    }

    /// A device's dispatch carries its own momentum-scrolling settings, and
    /// a device without them the app-wide default.
    #[test]
    fn the_dispatch_carries_the_devices_momentum_settings() {
        let mut config = Config::default();
        config.app_settings.momentum_scrolling.enabled = true;
        let own = MomentumScrolling {
            glide_ms: 800,
            ..MomentumScrolling::default()
        };
        config.set_device_momentum_scrolling("mouse", Some(own));
        let momentum = |key| {
            plan_for_device(&config, key, route(), None, 0, true)
                .dispatch
                .momentum
        };
        assert_eq!(momentum("mouse"), own);
        assert_eq!(momentum("other"), config.app_settings.momentum_scrolling);
    }

    fn plan_for_device(
        config: &Config,
        config_key: &str,
        route: DeviceRoute,
        app: Option<&str>,
        rearm_generation: u64,
        os_mouse_hook_available: bool,
    ) -> DeviceCapturePlan {
        super::plan_for_device(
            config,
            super::PlanDevice {
                physical_key: PhysicalDeviceKey::parse("receiver:cafe:slot:2")
                    .expect("fixture should be a physical key"),
                config_key,
                route,
                layout: None,
            },
            app,
            rearm_generation,
            os_mouse_hook_available,
        )
    }

    /// The plan the orchestrator builds for a G502 LIGHTSPEED: its bindings
    /// and its onboard target see the same layout.
    fn g502_plan(config: &Config) -> DeviceCapturePlan {
        let layout = &openlogi_core::binding::G502_LIGHTSPEED;
        super::plan_for_device(
            config,
            super::PlanDevice {
                physical_key: PhysicalDeviceKey::parse("receiver:cafe:slot:2")
                    .expect("fixture should be a physical key"),
                config_key: "g502",
                route: route(),
                layout: Some(layout),
            },
            None,
            0,
            true,
        )
        .with_onboard(config, Some(layout))
    }

    /// Whether `plan` diverts `button` at all. The plan filters the divert
    /// list per button, so every CID a button maps to is in or out together;
    /// which CIDs those are is the device layer's table, not this crate's
    /// concern.
    fn diverts(plan: &DeviceCapturePlan, button: ButtonId) -> bool {
        plan.target
            .spec
            .divert_buttons
            .iter()
            .any(|&(_, diverted)| diverted == button)
    }

    fn host_slots(plan: &DeviceCapturePlan) -> Option<Vec<(ButtonId, SlotRoute)>> {
        match &plan.target.spec.onboard {
            Some(OnboardTarget::Host(host)) => Some(host.slots.clone()),
            _ => None,
        }
    }

    #[test]
    fn g502_stays_onboard_until_a_host_only_button_is_rebound() {
        let mut cfg = Config::default();
        let plan = g502_plan(&cfg);
        assert_eq!(plan.target.spec.onboard, None);

        cfg.set_binding("g502", ButtonId::G9, Binding::Single(Action::Copy));
        let plan = g502_plan(&cfg);
        let slots = host_slots(&plan).expect("host mode");
        let captured: Vec<_> = slots
            .iter()
            .filter(|(_, route)| *route == SlotRoute::Captured)
            .map(|(b, _)| *b)
            .collect();
        assert_eq!(
            captured,
            [
                ButtonId::G6,
                ButtonId::G7,
                ButtonId::G8,
                ButtonId::G9,
                ButtonId::WheelTiltRight,
                ButtonId::WheelTiltLeft,
            ],
            "unbound standard buttons keep their native report"
        );

        cfg.set_binding("g502", ButtonId::Back, Binding::Single(Action::Copy));
        let plan = g502_plan(&cfg);
        assert!(
            host_slots(&plan)
                .unwrap()
                .contains(&(ButtonId::Back, SlotRoute::Captured))
        );
    }

    #[test]
    fn an_untouched_g_button_keeps_its_stock_action_in_host_mode() {
        let mut cfg = Config::default();
        cfg.set_binding("g502", ButtonId::G9, Binding::Single(Action::Copy));
        let plan = g502_plan(&cfg);
        let slots = host_slots(&plan).expect("rebinding G9 enters host mode");
        assert!(slots.contains(&(ButtonId::G7, SlotRoute::Captured)));
        let action = |button| {
            plan.dispatch
                .bindings
                .get(&button)
                .map(Binding::click_action)
        };
        assert_eq!(action(ButtonId::G6), Some(Action::DpiShift));
        assert_eq!(action(ButtonId::G7), Some(Action::PreviousDpiPreset));
        assert_eq!(action(ButtonId::G8), Some(Action::NextDpiPreset));
        assert_eq!(action(ButtonId::G9), Some(Action::Copy));
    }

    #[test]
    fn gshift_captures_every_remappable_button() {
        let mut cfg = Config::default();
        cfg.set_binding("g502", ButtonId::Forward, Binding::Single(Action::GShift));
        let plan = g502_plan(&cfg);
        let slots = host_slots(&plan).expect("host mode");
        assert!(slots.contains(&(ButtonId::MiddleClick, SlotRoute::Captured)));
        assert!(slots.contains(&(ButtonId::Back, SlotRoute::Captured)));
        assert!(slots.contains(&(ButtonId::LeftClick, SlotRoute::Native)));

        cfg.set_gesture_mode("g502", ButtonId::Back, true);
        let plan = g502_plan(&cfg);
        assert!(
            host_slots(&plan)
                .unwrap()
                .contains(&(ButtonId::Back, SlotRoute::Native)),
            "a gesture button keeps its native report for the OS hook"
        );
    }

    #[test]
    fn mouse_capture_opt_out_keeps_standard_buttons_native_under_gshift() {
        let mut cfg = Config::default();
        cfg.app_settings.capture_mouse_events = false;
        cfg.set_binding("g502", ButtonId::G7, Binding::Single(Action::GShift));
        let plan = g502_plan(&cfg);
        let slots = host_slots(&plan).expect("host mode");
        for button in [ButtonId::MiddleClick, ButtonId::Back, ButtonId::Forward] {
            assert!(
                slots.contains(&(button, SlotRoute::Native)),
                "{button:?} stays native"
            );
        }
        assert!(slots.contains(&(ButtonId::G9, SlotRoute::Captured)));
    }

    #[test]
    fn a_chosen_profile_wins_over_host_bindings() {
        let mut cfg = Config::default();
        cfg.set_binding("g502", ButtonId::G9, Binding::Single(Action::Copy));
        cfg.set_onboard_memory(
            "g502",
            Some(OnboardMemory::Profile(ProfileIndex::new(5).unwrap())),
        );
        let plan = g502_plan(&cfg);
        assert_eq!(
            plan.target.spec.onboard,
            Some(OnboardTarget::Profile(ProfileIndex::new(5).unwrap()))
        );
    }

    /// A mouse nobody has dumped still takes OpenLogi control, for its DPI and
    /// report rate, but no button is captured.
    #[test]
    fn openlogi_control_without_a_layout_captures_no_buttons() {
        let mut cfg = Config::default();
        cfg.set_binding("g403", ButtonId::Back, Binding::Single(Action::Copy));
        cfg.set_onboard_memory("g403", Some(OnboardMemory::Off));
        cfg.set_report_rate("g403", ReportRate::new(500));
        let plan = plan_for_device(&cfg, "g403", route(), None, 0, true).with_onboard(&cfg, None);
        assert_eq!(
            plan.target.spec.onboard,
            Some(OnboardTarget::Host(HostMode {
                slots: Vec::new(),
                report_rate: Some(ReportRate::new(500)),
            }))
        );
    }

    #[test]
    fn both_hidpp_sources_gesture_when_both_are_in_gesture_mode() {
        // On MX Master 4 the dedicated button and the haptic panel can gesture
        // at the same time: the plan arms a raw-XY divert for each and keeps
        // both out of the plain-divert list.
        let mut cfg = Config::default();
        cfg.set_gesture_mode("2b042", ButtonId::GestureButton, true);
        cfg.set_gesture_mode("2b042", ButtonId::HapticPanel, true);

        let plan = plan_for_device(&cfg, "2b042", route(), None, 0, true);
        assert!(
            plan.dispatch
                .gesture_bindings
                .contains_key(&ButtonId::GestureButton)
                && plan
                    .dispatch
                    .gesture_bindings
                    .contains_key(&ButtonId::HapticPanel),
            "both sources need their own dispatch map, got: {:?}",
            plan.dispatch.gesture_bindings.keys().collect::<Vec<_>>()
        );
        assert!(
            !plan
                .target
                .spec
                .divert_buttons
                .iter()
                .any(|&(cid, _)| cid == GESTURE_BUTTON_CID || cid == HAPTIC_PANEL_CID),
            "a raw-XY-diverted source must never also be plain-diverted"
        );
    }

    #[test]
    fn bound_wheel_tilt_is_diverted_but_an_untouched_one_stays_native() {
        // The main wheel's tilt scrolls horizontally in firmware, so the
        // default binding must leave it native — diverting an untouched tilt
        // would silently kill horizontal scrolling. Binding one side to a real
        // action is what arms its `0x1b04` divert.
        let mut cfg = Config::default();
        cfg.set_binding(
            "2b01a",
            ButtonId::WheelTiltLeft,
            Binding::Single(Action::PrevTab),
        );

        let plan = plan_for_device(&cfg, "2b01a", route(), None, 0, true);
        assert!(
            plan.target
                .spec
                .divert_buttons
                .contains(&(0x005b, ButtonId::WheelTiltLeft)),
            "a bound tilt must be diverted, or the binding can never fire: {:?}",
            plan.target.spec.divert_buttons
        );
        assert!(
            !plan
                .target
                .spec
                .divert_buttons
                .iter()
                .any(|&(_, button)| button == ButtonId::WheelTiltRight),
            "the untouched right tilt must keep its native horizontal scroll"
        );
    }

    #[test]
    fn long_press_is_diverted_even_when_its_short_action_matches_the_native_default() {
        let mut cfg = Config::default();
        cfg.set_binding(
            "2b01a",
            ButtonId::Back,
            Binding::LongPress(LongPressBinding::new(
                default_binding(ButtonId::Back),
                Action::MissionControl,
            )),
        );

        let plan = plan_for_device(&cfg, "2b01a", route(), None, 0, true);
        assert!(
            plan.target
                .spec
                .divert_buttons
                .iter()
                .any(|&(_, button)| button == ButtonId::Back),
            "the runtime needs both edges even when the short action is native"
        );
    }

    fn wheel_diverts(plan: &DeviceCapturePlan, button: ButtonId) -> bool {
        plan.target
            .spec
            .divert_wheel_buttons
            .iter()
            .any(|&(_, diverted)| diverted == button)
    }

    fn wheel_hold_config(capture_mouse_events: bool) -> Config {
        let mut cfg = Config::default();
        cfg.app_settings.capture_mouse_events = capture_mouse_events;
        cfg.set_binding(
            "2b01a",
            ButtonId::Back,
            Binding::WheelHold(WheelHoldBinding::horizontal_scroll(default_binding(
                ButtonId::Back,
            ))),
        );
        cfg.set_binding(
            "2b01a",
            ButtonId::Forward,
            Binding::WheelHold(WheelHoldBinding::horizontal_scroll(Action::Copy)),
        );
        cfg
    }

    #[test]
    fn wheel_hold_thumb_buttons_divert_raw_wheel_while_scrolls_can_be_posted() {
        let plan = plan_for_device(&wheel_hold_config(true), "2b01a", route(), None, 0, true);
        for button in [ButtonId::Back, ButtonId::Forward] {
            assert!(wheel_diverts(&plan, button), "{button}");
            assert!(!diverts(&plan, button), "{button} has one owner");
        }
        let expected: Vec<_> = DIVERTABLE_STANDARD_BUTTONS
            .into_iter()
            .filter(|(_, button)| matches!(button, ButtonId::Back | ButtonId::Forward))
            .collect();
        assert_eq!(plan.target.spec.divert_wheel_buttons, expected);
    }

    #[test]
    fn wheel_hold_without_the_mouse_hook_is_plain_diverted_for_its_click() {
        let plan = plan_for_device(&wheel_hold_config(true), "2b01a", route(), None, 0, false);
        assert!(plan.target.spec.divert_wheel_buttons.is_empty());
        for button in [ButtonId::Back, ButtonId::Forward] {
            assert!(diverts(&plan, button), "{button} still clicks on release");
        }
    }

    #[test]
    fn mouse_capture_opt_out_keeps_wheel_hold_thumb_buttons_native() {
        let plan = plan_for_device(&wheel_hold_config(false), "2b01a", route(), None, 0, true);
        for button in [ButtonId::Back, ButtonId::Forward] {
            assert!(
                !wheel_diverts(&plan, button) && !diverts(&plan, button),
                "{button}"
            );
        }
    }

    #[test]
    fn wheel_hold_on_another_button_never_diverts_raw_wheel() {
        let mut cfg = Config::default();
        cfg.set_binding(
            "2b01a",
            ButtonId::MiddleClick,
            Binding::WheelHold(WheelHoldBinding::horizontal_scroll(Action::Copy)),
        );
        let plan = plan_for_device(&cfg, "2b01a", route(), None, 0, true);
        assert!(plan.target.spec.divert_wheel_buttons.is_empty());
        assert!(diverts(&plan, ButtonId::MiddleClick));
    }

    #[test]
    fn releasing_a_control_releases_its_wheel_hold_diversion() {
        let mut plan = plan_for_device(&wheel_hold_config(true), "2b01a", route(), None, 0, true);
        let owned: BTreeMap<u16, ButtonId> = plan
            .target
            .spec
            .divert_wheel_buttons
            .iter()
            .copied()
            .filter(|&(_, button)| button == ButtonId::Back)
            .collect();
        plan.release_controls(&owned);
        assert!(!wheel_diverts(&plan, ButtonId::Back));
        assert!(wheel_diverts(&plan, ButtonId::Forward));
    }

    #[test]
    fn thumb_button_capture_distinguishes_native_and_browser_actions() {
        for (button, native, browser) in [
            (ButtonId::Back, Action::MouseBack, Action::BrowserBack),
            (
                ButtonId::Forward,
                Action::MouseForward,
                Action::BrowserForward,
            ),
        ] {
            for (stored, expected_action, diverted) in [
                (None, native.clone(), false),
                (Some(native.clone()), native, false),
                (Some(browser.clone()), browser, true),
            ] {
                let mut cfg = Config::default();
                if let Some(action) = stored {
                    cfg.set_binding("2b023", button, Binding::Single(action));
                }

                let plan = plan_for_device(&cfg, "2b023", route(), None, 0, true);
                assert_eq!(
                    plan.dispatch.bindings.get(&button),
                    Some(&Binding::Single(expected_action)),
                    "{button:?} must resolve unset bindings to native clicks"
                );
                for side in [ButtonId::Back, ButtonId::Forward] {
                    assert_eq!(
                        diverts(&plan, side),
                        diverted && side == button,
                        "only an explicitly browser-bound {button:?} should be diverted"
                    );
                }
            }
        }
    }

    #[test]
    fn thumb_button_capture_follows_per_app_overrides_and_inheritance() {
        for (button, native, browser) in [
            (ButtonId::Back, Action::MouseBack, Action::BrowserBack),
            (
                ButtonId::Forward,
                Action::MouseForward,
                Action::BrowserForward,
            ),
        ] {
            for (global, overridden) in [
                (native.clone(), browser.clone()),
                (browser.clone(), native.clone()),
            ] {
                let mut cfg = Config::default();
                cfg.set_binding("2b023", button, Binding::Single(global.clone()));
                cfg.set_per_app_binding(
                    "2b023",
                    "com.apple.Safari",
                    button,
                    Some(overridden.clone()),
                );

                for (app, expected_action) in [
                    (None, &global),
                    (Some("com.apple.Safari"), &overridden),
                    (Some("com.example.Other"), &global),
                ] {
                    let plan = plan_for_device(&cfg, "2b023", route(), app, 0, true);
                    assert_eq!(
                        plan.dispatch.bindings.get(&button),
                        Some(&Binding::Single(expected_action.clone())),
                        "{button:?} dispatch must resolve the profile for {app:?}"
                    );
                    assert!(
                        diverts(&plan, button),
                        "{button:?} stays diverted for {app:?} while a profile binds it otherwise"
                    );
                }

                cfg.set_per_app_binding("2b023", "com.apple.Safari", button, None);
                let inherited =
                    plan_for_device(&cfg, "2b023", route(), Some("com.apple.Safari"), 0, true);
                assert_eq!(
                    inherited.dispatch.bindings.get(&button),
                    Some(&Binding::Single(global.clone()))
                );
                assert_eq!(
                    diverts(&inherited, button),
                    global == browser,
                    "clearing {button:?}'s app override must restore global capture"
                );
            }
        }
    }

    /// An MX Master 4 whose Forward is native globally while two
    /// applications bind it their own way.
    fn per_app_forward_config() -> Config {
        let mut cfg = Config::default();
        cfg.set_per_app_binding(
            "2b042",
            "exe:editor.exe",
            ButtonId::Forward,
            Some(Action::CustomShortcut(
                "Backspace".parse().expect("valid shortcut"),
            )),
        );
        cfg.set_per_app_binding(
            "2b042",
            "exe:chat.exe",
            ButtonId::Forward,
            Some(Action::MouseBack),
        );
        cfg.set_per_app_binding(
            "2b042",
            "exe:editor.exe",
            ButtonId::ThumbwheelScrollDown,
            Some(Action::Copy),
        );
        cfg
    }

    #[test]
    fn switching_applications_keeps_the_capture_target() {
        let cfg = per_app_forward_config();
        let target = |app| plan_for_device(&cfg, "2b042", route(), app, 0, true).target;
        let global = target(None);
        assert!(diverts(
            &plan_for_device(&cfg, "2b042", route(), None, 0, true),
            ButtonId::Forward
        ));
        assert!(global.spec.capture_thumbwheel);
        for app in [
            Some("exe:editor.exe"),
            Some("exe:chat.exe"),
            Some("com.example.Other"),
        ] {
            assert_eq!(target(app), global, "{app:?} must not re-arm capture");
        }
    }

    #[test]
    fn a_native_binding_in_a_diverted_context_dispatches_its_own_click() {
        let cfg = per_app_forward_config();
        for app in [None, Some("com.example.Other")] {
            let plan = plan_for_device(&cfg, "2b042", route(), app, 0, true);
            assert!(diverts(&plan, ButtonId::Forward));
            let binding = plan
                .dispatch
                .bindings
                .get(&ButtonId::Forward)
                .expect("Forward resolves a binding");
            assert_eq!(binding, &Binding::Single(Action::MouseForward));
            assert!(
                ButtonId::Forward.is_native_click(&binding.click_action()),
                "the runtime holds the native Forward button for the press"
            );
        }
        let chat = plan_for_device(&cfg, "2b042", route(), Some("exe:chat.exe"), 0, true);
        assert_eq!(
            chat.dispatch.bindings.get(&ButtonId::Forward),
            Some(&Binding::Single(Action::MouseBack))
        );
        assert!(
            !ButtonId::Forward.is_native_click(&Action::MouseBack),
            "another button's click is an ordinary action"
        );
    }

    #[test]
    fn a_device_without_app_profiles_diverts_only_what_its_bindings_need() {
        let diverted = |cfg: &Config| {
            let plan = plan_for_device(cfg, "2b042", route(), Some("com.example.Other"), 0, true);
            let buttons: BTreeSet<ButtonId> = plan
                .target
                .spec
                .divert_buttons
                .iter()
                .map(|&(_, button)| button)
                .collect();
            (buttons, plan.target.spec.capture_thumbwheel)
        };
        let mut cfg = Config::default();
        // Another device's application profile is not this device's.
        cfg.set_per_app_binding(
            "other",
            "com.example.Other",
            ButtonId::Back,
            Some(Action::Copy),
        );
        assert_eq!(
            diverted(&cfg),
            (BTreeSet::from([ButtonId::HapticPanel]), false),
            "only the panel's Actions Ring needs a divert by default"
        );
        cfg.set_binding("2b042", ButtonId::Forward, Binding::Single(Action::Copy));
        assert_eq!(
            diverted(&cfg),
            (
                BTreeSet::from([ButtonId::Forward, ButtonId::HapticPanel]),
                false
            )
        );
    }

    #[test]
    fn a_tilt_follows_the_current_context_alone() {
        let mut cfg = Config::default();
        cfg.set_per_app_binding(
            "2b042",
            "com.example.Editor",
            ButtonId::WheelTiltLeft,
            Some(Action::Copy),
        );
        let tilts = |app| {
            diverts(
                &plan_for_device(&cfg, "2b042", route(), app, 0, true),
                ButtonId::WheelTiltLeft,
            )
        };
        assert!(tilts(Some("com.example.Editor")));
        assert!(
            !tilts(Some("com.example.Other")),
            "a native tilt repeats its scroll, which a divert cannot reproduce"
        );
    }

    #[test]
    fn haptic_panel_gestures_when_promoted() {
        // The MX Master 4 haptic panel is a HID++ gesture source: promoting it
        // into gesture mode must arm the raw-XY gesture divert, exactly like
        // the dedicated gesture button.
        let mut cfg = Config::default();
        cfg.set_gesture_mode("2b042", ButtonId::HapticPanel, true);

        let plan = plan_for_device(&cfg, "2b042", route(), None, 0, true);
        assert!(
            plan.dispatch
                .gesture_bindings
                .contains_key(&ButtonId::HapticPanel),
            "a gesture-mode panel must arm the HID++ gesture divert"
        );
        assert!(
            !plan
                .target
                .spec
                .divert_buttons
                .iter()
                .any(|&(cid, _)| cid == HAPTIC_PANEL_CID),
            "a gesture-mode source is delivered via raw-XY divert, never a plain one"
        );
    }

    #[test]
    fn single_bound_haptic_panel_is_plain_diverted_when_not_in_gesture_mode() {
        // While only the dedicated button gestures (the default), a single
        // action bound to the panel is deliverable only via a plain HID++
        // divert dispatching ButtonId::HapticPanel.
        let mut cfg = Config::default();
        cfg.set_binding(
            "2b042",
            ButtonId::HapticPanel,
            Binding::Single(Action::Copy),
        );

        let plan = plan_for_device(&cfg, "2b042", route(), None, 0, true);
        assert!(
            plan.target
                .spec
                .divert_buttons
                .contains(&(HAPTIC_PANEL_CID, ButtonId::HapticPanel)),
            "a single-bound panel must be plain-diverted, or the binding can never fire"
        );
    }

    #[test]
    fn haptic_panel_default_is_diverted_for_actions_ring() {
        // Default binding is ShowActionsRing — the panel has no native OS path
        // and must be HID++-diverted so the ring can open.
        let plan = plan_for_device(&Config::default(), "2b042", route(), None, 0, true);

        assert!(
            plan.target
                .spec
                .divert_buttons
                .contains(&(HAPTIC_PANEL_CID, ButtonId::HapticPanel)),
            "the panel's default Actions Ring binding must be HID++-diverted"
        );
    }

    #[test]
    fn explicit_none_haptic_panel_stays_native() {
        // Action::None means leave firmware haptics alone — do not divert.
        let mut cfg = Config::default();
        cfg.set_binding(
            "2b042",
            ButtonId::HapticPanel,
            Binding::Single(Action::None),
        );

        let plan = plan_for_device(&cfg, "2b042", route(), None, 0, true);
        assert!(
            !plan
                .target
                .spec
                .divert_buttons
                .iter()
                .any(|&(cid, _)| cid == HAPTIC_PANEL_CID),
            "an explicitly unbound panel must keep its native behavior"
        );
    }

    #[test]
    fn gestures_off_single_bound_gesture_button_is_plain_diverted() {
        // The dedicated gesture button (CID 0x00c3) never reaches the OS hook,
        // so with gestures off a non-default single binding on it is only
        // deliverable via a plain HID++ divert.
        let mut cfg = Config::default();
        cfg.set_binding(
            "2b042",
            ButtonId::GestureButton,
            Binding::Single(Action::CycleDpiPresets),
        );

        let plan = plan_for_device(&cfg, "2b042", route(), None, 0, true);
        assert!(
            plan.dispatch.gesture_bindings.is_empty(),
            "gestures are off — no raw-XY gesture divert"
        );
        assert!(
            plan.target
                .spec
                .divert_buttons
                .contains(&(GESTURE_BUTTON_CID, ButtonId::GestureButton)),
            "a single-bound gesture button must be plain-diverted, or the binding can never fire"
        );
    }

    #[test]
    fn gesture_mode_button_is_never_plain_diverted() {
        // While the gesture button is in gesture mode, the raw-XY gesture
        // divert owns CID 0x00c3 — a plain divert on top would strip raw-XY.
        // (Its default Click projects to a non-default single action, so only
        // the gesture-mode rule keeps it out of the plain list.)
        let mut cfg = Config::default();
        cfg.set_gesture_mode("2b042", ButtonId::GestureButton, true);

        let plan = plan_for_device(&cfg, "2b042", route(), None, 0, true);
        assert!(
            !plan.dispatch.gesture_bindings.is_empty(),
            "the gesture button owns the gesture role"
        );
        assert!(
            !plan
                .target
                .spec
                .divert_buttons
                .iter()
                .any(|&(cid, _)| cid == GESTURE_BUTTON_CID
                    || cid == MULTIPLATFORM_GESTURE_BUTTON_CID),
            "the gesture owner is delivered via raw-XY divert, never a plain one"
        );
        assert!(
            plan.target
                .spec
                .divert_gesture_sources
                .contains(&MULTIPLATFORM_GESTURE_BUTTON_CID),
            "the M720's gesture CID must be armed for gestures"
        );
    }

    #[test]
    fn gestures_off_gesture_button_is_diverted_for_its_single_action() {
        // Turning gestures off leaves `Single(MissionControl)`. The firmware
        // gives the gesture button no host action, so that must be diverted.
        let mut cfg = Config::default();
        cfg.set_gesture_mode("2b042", ButtonId::GestureButton, false);

        let plan = plan_for_device(&cfg, "2b042", route(), None, 0, true);
        assert!(
            plan.target
                .spec
                .divert_buttons
                .contains(&(GESTURE_BUTTON_CID, ButtonId::GestureButton)),
            "a gestures-off Mission Control binding must reach the agent"
        );
        // The M720 Triathlon's thumb button reports the multiplatform CID;
        // without it in the plan the binding never reached the agent there.
        assert!(
            plan.target
                .spec
                .divert_buttons
                .contains(&(MULTIPLATFORM_GESTURE_BUTTON_CID, ButtonId::GestureButton)),
            "the multiplatform gesture CID must be diverted too"
        );
    }

    #[test]
    fn gesture_button_bound_to_none_stays_native() {
        let mut cfg = Config::default();
        cfg.set_binding(
            "2b042",
            ButtonId::GestureButton,
            Binding::Single(Action::None),
        );

        let plan = plan_for_device(&cfg, "2b042", route(), None, 0, true);
        assert!(
            !plan
                .target
                .spec
                .divert_buttons
                .iter()
                .any(|&(cid, _)| cid == GESTURE_BUTTON_CID),
            "an explicitly unbound gesture button must not be captured"
        );
    }

    #[test]
    fn supported_desktops_request_side_gesture_hidpp_raw_xy_capture() {
        let mut cfg = Config::default();
        cfg.set_gesture_mode("2b042", ButtonId::Back, true);
        cfg.set_gesture_mode("2b042", ButtonId::Forward, true);
        cfg.set_gesture_mode("2b042", ButtonId::MiddleClick, true);

        let plan = plan_for_device(&cfg, "2b042", route(), None, 0, true);
        if cfg!(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux"
        )) {
            assert_eq!(
                plan.dispatch
                    .side_gesture_bindings
                    .keys()
                    .copied()
                    .collect::<Vec<_>>(),
                vec![ButtonId::MiddleClick, ButtonId::Back, ButtonId::Forward],
                "the senderless middle and side buttons use device-owned gesture dispatch"
            );
            let expected: Vec<_> = DIVERTABLE_STANDARD_BUTTONS
                .into_iter()
                .filter(|(_, button)| {
                    matches!(
                        button,
                        ButtonId::MiddleClick | ButtonId::Back | ButtonId::Forward
                    )
                })
                .collect();
            assert_eq!(
                plan.target.spec.divert_gesture_buttons, expected,
                "every known Middle/Back/Forward CID must be requested as a HID++ raw-XY gesture source"
            );
            assert!(
                !plan
                    .target
                    .spec
                    .divert_buttons
                    .iter()
                    .any(|&(_, button)| matches!(
                        button,
                        ButtonId::MiddleClick | ButtonId::Back | ButtonId::Forward
                    )),
                "a gesture hold must not also be a plain divert"
            );
        } else {
            assert!(plan.dispatch.side_gesture_bindings.is_empty());
            assert!(plan.target.spec.divert_gesture_buttons.is_empty());
        }
    }

    #[test]
    fn dpi_gesture_requests_every_modeshift_cid_without_the_os_hook() {
        let mut cfg = Config::default();
        cfg.set_gesture_mode("2b042", ButtonId::DpiToggle, true);

        let plan = plan_for_device(&cfg, "2b042", route(), None, 0, false);
        assert!(
            plan.dispatch
                .gesture_bindings
                .contains_key(&ButtonId::DpiToggle)
        );
        assert_eq!(
            plan.target.spec.divert_gesture_buttons,
            DPI_MODE_SHIFT_CIDS
                .into_iter()
                .map(|cid| (cid, ButtonId::DpiToggle))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn dpi_gesture_capture_follows_the_app_override() {
        let mut cfg = Config::default();
        cfg.set_gesture_mode("2b042", ButtonId::DpiToggle, true);
        for action in [Action::Paste, Action::None] {
            cfg.set_per_app_binding(
                "2b042",
                "com.example.Editor",
                ButtonId::DpiToggle,
                Some(action.clone()),
            );
            for app in [None, Some("com.example.Editor"), Some("com.example.Other")] {
                let overridden = app == Some("com.example.Editor");
                let plan = plan_for_device(&cfg, "2b042", route(), app, 0, false);
                assert_eq!(
                    plan.dispatch
                        .gesture_bindings
                        .contains_key(&ButtonId::DpiToggle),
                    !overridden
                );
                assert_eq!(
                    plan.target
                        .spec
                        .divert_gesture_buttons
                        .iter()
                        .any(|&(_, button)| button == ButtonId::DpiToggle),
                    !overridden
                );
                if overridden {
                    assert_eq!(
                        plan.dispatch.bindings.get(&ButtonId::DpiToggle),
                        Some(&Binding::Single(action.clone()))
                    );
                }
            }
        }
        cfg.set_per_app_binding("2b042", "com.example.Editor", ButtonId::DpiToggle, None);
        let restored =
            plan_for_device(&cfg, "2b042", route(), Some("com.example.Editor"), 0, false);
        assert!(
            restored
                .dispatch
                .gesture_bindings
                .contains_key(&ButtonId::DpiToggle)
        );
        assert_eq!(
            restored.target.spec.divert_gesture_buttons.len(),
            DPI_MODE_SHIFT_CIDS.len()
        );
    }

    #[test]
    fn mouse_capture_opt_out_keeps_side_gesture_buttons_native() {
        let mut cfg = Config::default();
        cfg.app_settings.capture_mouse_events = false;
        cfg.set_gesture_mode("2b042", ButtonId::Forward, true);

        let plan = plan_for_device(&cfg, "2b042", route(), None, 0, true);
        assert!(plan.dispatch.side_gesture_bindings.is_empty());
        assert!(plan.target.spec.divert_gesture_buttons.is_empty());
        assert!(
            !plan
                .target
                .spec
                .divert_buttons
                .iter()
                .any(|&(_, button)| button == ButtonId::Forward),
            "capture opt-out must leave Forward entirely native"
        );
    }

    #[test]
    fn mouse_capture_opt_out_keeps_single_os_hook_buttons_native() {
        let mut cfg = Config::default();
        cfg.app_settings.capture_mouse_events = false;
        cfg.set_binding("2b042", ButtonId::Forward, Binding::Single(Action::Copy));
        cfg.set_binding(
            "2b042",
            ButtonId::MiddleClick,
            Binding::Single(Action::Paste),
        );
        cfg.set_gesture_mode("2b042", ButtonId::GestureButton, false);
        cfg.set_binding(
            "2b042",
            ButtonId::GestureButton,
            Binding::Single(Action::Undo),
        );

        let plan = plan_for_device(&cfg, "2b042", route(), None, 0, true);
        assert!(
            !plan
                .target
                .spec
                .divert_buttons
                .iter()
                .any(|&(_, button)| button.is_os_hook_button()),
            "capture opt-out must leave all OS-hook buttons native"
        );
        assert!(
            plan.target
                .spec
                .divert_buttons
                .iter()
                .any(|&(_, button)| button == ButtonId::GestureButton),
            "HID++-only controls must remain remappable without the OS hook"
        );
    }

    #[test]
    fn unavailable_mouse_hook_keeps_side_gesture_buttons_native() {
        let mut cfg = Config::default();
        cfg.set_gesture_mode("2b042", ButtonId::Forward, true);

        let plan = plan_for_device(&cfg, "2b042", route(), None, 0, false);
        assert!(plan.target.spec.divert_gesture_buttons.is_empty());
        if cfg!(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux"
        )) {
            assert!(
                plan.dispatch
                    .side_gesture_bindings
                    .contains_key(&ButtonId::Forward),
                "a draining session must retain its dispatch map until disarm completes"
            );
        } else {
            assert!(plan.dispatch.side_gesture_bindings.is_empty());
        }
    }
}
