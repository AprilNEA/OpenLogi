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

use openlogi_core::app::{AppContext, AppId};
use openlogi_core::binding::{
    Action, Binding, ButtonId, GamingLayout, GestureDirection, default_binding,
};
use openlogi_core::bindings::{button_bindings_for, hidpp_gesture_maps_for, oshook_gestures_for};
use openlogi_core::config::{
    Config, ConfigKey, MomentumScrolling, OnboardMemory, ThumbwheelSensitivity,
};
use openlogi_core::device_order::PhysicalDeviceKey;
use openlogi_hid::DeviceRoute;
use openlogi_hid::reprog_controls::{ControlId, DPI_MODE_SHIFT_CIDS};
use openlogi_hid::session::gesture::{
    CaptureRole, CaptureSpec, CapturedControl, DIVERTABLE_STANDARD_BUTTONS, GESTURE_SOURCE_BUTTONS,
    HostMode, OnboardTarget, SlotRoute,
};
use tokio::sync::watch;

use crate::runtime::PointerSelection;

/// Equality is the rearm contract: changing any field requires restoring the
/// old firmware diversion before a replacement session may start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureTarget {
    /// Keeps config adoption independent of the hardware slot. Identity can
    /// improve after probing, so the manager also reserves every writable route.
    pub physical_key: PhysicalDeviceKey,
    /// HID++ route the session opens.
    pub route: DeviceRoute,
    /// Exact controls and reporting modes the session owns in firmware.
    pub spec: CaptureSpec,
    /// Bumped after reconnect or system wake, forcing a rearm even when route and
    /// diversion still compare equal.
    pub rearm_generation: u64,
}

/// This may be hot-replaced while [`CaptureTarget`] stays armed. The manager
/// cancels input lifecycles admitted under the previous value before using the
/// replacement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchPlan {
    /// Unlike [`CaptureTarget::physical_key`], this may change when settings are
    /// adopted and therefore hot-refreshes without touching firmware.
    pub config_key: ConfigKey,
    /// Per-button immediate or threshold bindings for this device (per-app effective).
    pub bindings: BTreeMap<ButtonId, Binding>,
    /// Per-direction map for each HID++ gesture source (the dedicated gesture
    /// button, the MX Master 4 haptic panel) in gesture mode on this device,
    /// keyed by the button its captured swipes dispatch as; empty when none
    /// gestures.
    pub gesture_bindings: BTreeMap<ButtonId, BTreeMap<GestureDirection, Action>>,
    /// On Windows and Linux the OS hook remains a passive fallback; these maps also
    /// remain available while an old diversion is draining.
    pub side_gesture_bindings: BTreeMap<ButtonId, BTreeMap<GestureDirection, Action>>,
    /// This device's effective thumb-wheel sensitivity (device override or the
    /// app-wide default).
    pub thumbwheel_sensitivity: ThumbwheelSensitivity,
    /// Applies to the scrolling the agent posts, because the native invert bit has
    /// no effect on it. The inversion source depends on the device's current link,
    /// which [`plan_for_device`] cannot see: the orchestrator fills it in, as it
    /// does `pointer`.
    pub invert_wheel: bool,
    /// This device's effective momentum-scrolling settings (device override
    /// or the app-wide default), carried with each report of its diverted
    /// main wheel.
    pub momentum: MomentumScrolling,
    /// Absent for the explicitly focused policy and keyboard input.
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
        let shift = config.device(key).uses_gshift();
        // Spy reports carry no motion, so gesture buttons stay with the OS hook.
        let gestures = &config.device(key).bindings;
        let keeps_gestures =
            |button: ButtonId| matches!(gestures.get(&button), Some(Binding::Gesture(_)));
        let may_capture = |button: ButtonId| {
            config.app_settings.capture_mouse_events || !button.is_os_hook_button()
        };
        self.target.spec.onboard = match config.device(key).effective_onboard_memory(layout) {
            None => None,
            Some(OnboardMemory::Profile(index)) => Some(OnboardTarget::Profile(index)),
            Some(OnboardMemory::Off) => {
                let diverted = &self.target.spec.controls;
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
                                || diverted.iter().any(|control| {
                                    control.role == CaptureRole::Press && control.button == button
                                });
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
                    report_rate: config.device(key).report_rate,
                }))
            }
        };
        self
    }

    /// The dispatch map keeps resolving the released controls, so a press the other
    /// session forwards still finds its action.
    pub(crate) fn release_controls(&mut self, owned: &BTreeSet<ControlId>) {
        let spec = &mut self.target.spec;
        let before = spec.controls.len();
        spec.controls
            .retain(|control| !owned.contains(&control.cid));
        let released = before - spec.controls.len();
        if released > 0 {
            tracing::debug!(
                released,
                route = %self.target.route,
                "controls left to the keyboard session"
            );
        }
    }
}

/// Plans omit a disabled device so capture leaves it native. Its route stays
/// here so a pending restore can follow the mouse onto another receiver.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CapturePublication {
    plans: Vec<DeviceCapturePlan>,
    routes: BTreeMap<PhysicalDeviceKey, DeviceRoute>,
}

impl CapturePublication {
    #[must_use]
    pub(crate) fn new(
        plans: Vec<DeviceCapturePlan>,
        routes: BTreeMap<PhysicalDeviceKey, DeviceRoute>,
    ) -> Self {
        Self { plans, routes }
    }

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

    #[must_use]
    pub(crate) fn plans(&self) -> &[DeviceCapturePlan] {
        &self.plans
    }

    #[must_use]
    pub(crate) fn restore_route(&self, key: &PhysicalDeviceKey) -> Option<&DeviceRoute> {
        self.routes.get(key)
    }

    /// The capture session then owns that wheel's reporting mode.
    #[must_use]
    pub(crate) fn diverts_main_wheel(&self, route: &DeviceRoute) -> bool {
        self.plans
            .iter()
            .any(|plan| plan.target.route == *route && plan.target.spec.divert_main_wheel.is_some())
    }
}

/// Read-only, lossless, coalescing view of the latest capture publication.
pub type SharedCapturePlans = watch::Receiver<Arc<CapturePublication>>;

/// macOS gives these controls exclusively to HID++ because Bluetooth-direct
/// CGEvents may carry no sender identity. Windows and Linux request the same
/// raw-XY capture opportunistically while retaining their native hook map as
/// fallback. Raw XY also keeps the cursor still during the hold, which the hook
/// cannot: it passes motion through.
#[must_use]
pub(crate) fn hidpp_side_gesture_maps_for(
    config: &Config,
    config_key: &ConfigKey,
    app: Option<&AppId>,
) -> BTreeMap<ButtonId, BTreeMap<GestureDirection, Action>> {
    if !cfg!(any(
        target_os = "macos",
        target_os = "windows",
        target_os = "linux"
    )) || !config.app_settings.capture_mouse_events
    {
        return BTreeMap::new();
    }
    oshook_gestures_for(config, Some(config_key), app.map(AppContext::Foreground))
        .into_iter()
        .filter(|(button, _)| {
            matches!(
                button,
                ButtonId::MiddleClick | ButtonId::Back | ButtonId::Forward
            )
        })
        .map(|(button, mut directions)| {
            directions
                .entry(GestureDirection::Click)
                .or_insert_with(|| default_binding(button));
            (button, directions)
        })
        .collect()
}

/// A per-app override replaces a whole button
/// ([`Config::effective_bindings`]). Every action that another button
/// resolves to, whether tap, hold, or swipe, is therefore the one that the
/// focused application gets.
#[must_use]
pub(crate) fn buttons_unlike_focus(
    config: &Config,
    config_key: Option<&ConfigKey>,
    hovered: Option<&AppId>,
    focused: Option<&AppId>,
) -> BTreeSet<ButtonId> {
    let Some(key) = config_key.filter(|_| hovered != focused) else {
        return BTreeSet::new();
    };
    let here = config.effective_bindings(key, hovered.map(AppContext::Foreground));
    let there = config.effective_bindings(key, focused.map(AppContext::Foreground));
    here.keys()
        .chain(there.keys())
        .filter(|button| here.get(button) != there.get(button))
        .copied()
        .collect()
}

pub(crate) fn shift_bindings_for(
    config: &Config,
    config_key: &ConfigKey,
) -> BTreeMap<ButtonId, Binding> {
    config
        .device(config_key)
        .gshift_overrides()
        .into_iter()
        .flatten()
        .map(|(button, action)| (*button, Binding::Single(action.clone())))
        .collect()
}

/// The device a capture plan is built for.
pub struct PlanDevice<'a> {
    /// The physical device the plan's capture session belongs to.
    pub physical_key: PhysicalDeviceKey,
    /// The key of the device's settings in the config.
    pub config_key: &'a ConfigKey,
    /// The route the plan captures on.
    pub route: DeviceRoute,
    /// The device's G-series layout, which names the stock functions of its
    /// G buttons. `None` for a device without one.
    pub layout: Option<&'a GamingLayout>,
}

/// The Back/Forward controls bound to a drag hold, to divert with raw XY. A
/// drag hold streams its motion as a trackpad gesture, which only macOS
/// plays, and only while the agent can post events. Elsewhere the binding is
/// click-only: the control is plain-diverted, so its click still runs on
/// release and no drag can swallow it.
fn drag_hold_buttons(
    config: &Config,
    bindings: &BTreeMap<ButtonId, Binding>,
    os_mouse_hook_available: bool,
) -> Vec<(u16, ButtonId)> {
    if !cfg!(target_os = "macos")
        || !os_mouse_hook_available
        || !config.app_settings.capture_mouse_events
    {
        return Vec::new();
    }
    DIVERTABLE_STANDARD_BUTTONS
        .into_iter()
        .filter(|(_, button)| button.supports_drag_hold())
        .filter(|(_, button)| bindings.get(button).is_some_and(Binding::is_drag_hold))
        .collect()
}

/// Build one device's plan from the config (per-app effective for `app`).
#[must_use]
#[expect(
    clippy::too_many_lines,
    reason = "Capture and dispatch must resolve the same effective button bindings in one plan"
)]
pub fn plan_for_device(
    config: &Config,
    PlanDevice {
        physical_key,
        config_key,
        route,
        layout,
    }: PlanDevice<'_>,
    app: Option<&AppId>,
    rearm_generation: u64,
    os_mouse_hook_available: bool,
) -> DeviceCapturePlan {
    let context = app.map(AppContext::Foreground);
    let bindings = button_bindings_for(config, Some(config_key), context, layout);
    // Gesture-mode OS-hook controls normally stay native so the hook sees the
    // press. Back/Forward may additionally request device-owned HID++ raw XY:
    // macOS uses it exclusively, while Windows and Linux keep the hook as
    // fallback.
    let oshook = oshook_gestures_for(config, Some(config_key), context);
    let side_gesture_bindings = hidpp_side_gesture_maps_for(config, config_key, app);
    let gesture_bindings = hidpp_gesture_maps_for(config, Some(config_key), context);
    let drag_hold_buttons = drag_hold_buttons(config, &bindings, os_mouse_hook_available);
    let mut divert_gesture_buttons = drag_hold_buttons.clone();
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
        .filter(|entry| !divert_wheel_buttons.contains(entry) && !drag_hold_buttons.contains(entry))
        .filter(|(_, button)| {
            bindings.get(button).is_some_and(|binding| {
                // These decide on release whether the click runs, which only
                // the shared button runtime can do.
                if binding.decides_on_release() {
                    return true;
                }
                let action = binding.click_action();
                // Gesture sources have no host-visible firmware action, so any
                // single binding needs the divert. `None` leaves them native.
                if GESTURE_SOURCE_BUTTONS.map(|(_, b)| b).contains(button) {
                    action != Action::None
                } else {
                    action != default_binding(*button)
                }
            })
        })
        .collect();
    let thumbwheel_bindings_nondefault = [
        ButtonId::Thumbwheel,
        ButtonId::ThumbwheelScrollUp,
        ButtonId::ThumbwheelScrollDown,
    ]
    .iter()
    .any(|button| {
        bindings
            .get(button)
            .is_some_and(|binding| binding.click_action() != default_binding(*button))
    });
    let thumbwheel_sensitivity = config.thumbwheel_sensitivity(config_key);
    DeviceCapturePlan {
        target: CaptureTarget {
            physical_key,
            route,
            spec: CaptureSpec {
                capture_thumbwheel: thumbwheel_sensitivity != ThumbwheelSensitivity::DEFAULT
                    || thumbwheel_bindings_nondefault,
                controls: [
                    (
                        CaptureRole::Source,
                        GESTURE_SOURCE_BUTTONS
                            .into_iter()
                            .filter(|(_, button)| gesture_bindings.contains_key(button))
                            .collect(),
                    ),
                    (CaptureRole::Gesture, divert_gesture_buttons),
                    (CaptureRole::Press, divert_buttons),
                    (CaptureRole::WheelHold, divert_wheel_buttons),
                ]
                .into_iter()
                .flat_map(|(role, controls)| {
                    controls
                        .into_iter()
                        .map(move |(cid, button)| CapturedControl {
                            cid: ControlId(cid),
                            button,
                            role,
                        })
                })
                .collect(),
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
    use openlogi_core::binding::{
        Binding, DragHoldBinding, HeldDrag, LongPressBinding, WheelHoldBinding,
    };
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

    #[test]
    fn a_publication_diverts_only_the_wheel_its_plan_hands_to_capture() {
        let other = DeviceRoute::Bolt {
            receiver_uid: "cafe".into(),
            slot: 3,
        };
        let mut plan = plan_for_device(
            &Config::default(),
            &ConfigKey::legacy_model("mouse"),
            route(),
            None,
            0,
            true,
        );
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

    #[test]
    fn the_dispatch_carries_the_devices_momentum_settings() {
        let mut config = Config::default();
        config.app_settings.momentum_scrolling.enabled = true;
        let own = MomentumScrolling {
            glide_ms: 800,
            ..MomentumScrolling::default()
        };
        config.set_device_momentum_scrolling(&ConfigKey::legacy_model("mouse"), own);
        let momentum = |key: &ConfigKey| {
            plan_for_device(&config, key, route(), None, 0, true)
                .dispatch
                .momentum
        };
        assert_eq!(momentum(&ConfigKey::legacy_model("mouse")), own);
        assert_eq!(
            momentum(&ConfigKey::legacy_model("other")),
            config.app_settings.momentum_scrolling
        );
    }

    fn plan_for_device(
        config: &Config,
        config_key: &ConfigKey,
        route: DeviceRoute,
        app: Option<&str>,
        rearm_generation: u64,
        os_mouse_hook_available: bool,
    ) -> DeviceCapturePlan {
        let app = app.map(AppId::from);
        super::plan_for_device(
            config,
            super::PlanDevice {
                physical_key: PhysicalDeviceKey::parse("receiver:cafe:slot:2")
                    .expect("fixture should be a physical key"),
                config_key,
                route,
                layout: None,
            },
            app.as_ref(),
            rearm_generation,
            os_mouse_hook_available,
        )
    }

    fn g502_plan(config: &Config) -> DeviceCapturePlan {
        let layout = &openlogi_core::binding::G502_LIGHTSPEED;
        super::plan_for_device(
            config,
            super::PlanDevice {
                physical_key: PhysicalDeviceKey::parse("receiver:cafe:slot:2")
                    .expect("fixture should be a physical key"),
                config_key: &ConfigKey::legacy_model("g502"),
                route: route(),
                layout: Some(layout),
            },
            None,
            0,
            true,
        )
        .with_onboard(config, Some(layout))
    }

    fn requested(plan: &DeviceCapturePlan, role: CaptureRole) -> Vec<(u16, ButtonId)> {
        plan.target
            .spec
            .controls
            .iter()
            .filter(|control| control.role == role)
            .map(|control| (control.cid.0, control.button))
            .collect()
    }

    /// Whether `plan` diverts `button` at all. The plan filters the divert
    /// list per button, so every CID a button maps to is in or out together;
    /// which CIDs those are is the device layer's table, not this crate's
    /// concern.
    fn diverts(plan: &DeviceCapturePlan, button: ButtonId) -> bool {
        requested(plan, CaptureRole::Press)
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

        cfg.edit_device(&ConfigKey::legacy_model("g502"), |device| {
            device
                .bindings
                .insert(ButtonId::G9, Binding::Single(Action::Copy));
        });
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

        cfg.edit_device(&ConfigKey::legacy_model("g502"), |device| {
            device
                .bindings
                .insert(ButtonId::Back, Binding::Single(Action::Copy));
        });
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
        cfg.edit_device(&ConfigKey::legacy_model("g502"), |device| {
            device
                .bindings
                .insert(ButtonId::G9, Binding::Single(Action::Copy));
        });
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
        cfg.edit_device(&ConfigKey::legacy_model("g502"), |device| {
            device
                .bindings
                .insert(ButtonId::Forward, Binding::Single(Action::GShift));
        });
        let plan = g502_plan(&cfg);
        let slots = host_slots(&plan).expect("host mode");
        assert!(slots.contains(&(ButtonId::MiddleClick, SlotRoute::Captured)));
        assert!(slots.contains(&(ButtonId::Back, SlotRoute::Captured)));
        assert!(slots.contains(&(ButtonId::LeftClick, SlotRoute::Native)));

        cfg.edit_device(&ConfigKey::legacy_model("g502"), |device| {
            device.set_gesture_mode(ButtonId::Back, true);
        });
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
        cfg.edit_device(&ConfigKey::legacy_model("g502"), |device| {
            device
                .bindings
                .insert(ButtonId::G7, Binding::Single(Action::GShift));
        });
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
        cfg.edit_device(&ConfigKey::legacy_model("g502"), |device| {
            device
                .bindings
                .insert(ButtonId::G9, Binding::Single(Action::Copy));
        });
        cfg.edit_device(&ConfigKey::legacy_model("g502"), |device| {
            device.onboard_memory = Some(OnboardMemory::Profile(ProfileIndex::new(5).unwrap()));
        });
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
        cfg.edit_device(&ConfigKey::legacy_model("g403"), |device| {
            device
                .bindings
                .insert(ButtonId::Back, Binding::Single(Action::Copy));
        });
        cfg.edit_device(&ConfigKey::legacy_model("g403"), |device| {
            device.onboard_memory = Some(OnboardMemory::Off);
        });
        cfg.edit_device(&ConfigKey::legacy_model("g403"), |device| {
            device.report_rate = Some(ReportRate::new(500));
        });
        let plan = plan_for_device(
            &cfg,
            &ConfigKey::legacy_model("g403"),
            route(),
            None,
            0,
            true,
        )
        .with_onboard(&cfg, None);
        assert_eq!(
            plan.target.spec.onboard,
            Some(OnboardTarget::Host(HostMode {
                slots: Vec::new(),
                report_rate: Some(ReportRate::new(500)),
            }))
        );
    }

    #[test]
    fn app_only_haptic_panel_gesture_requests_raw_motion_and_restores_global_ring() {
        let mut cfg = Config::default();
        cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
            device.bindings.insert(
                ButtonId::HapticPanel,
                Binding::Single(Action::ShowActionsRing),
            );
        });
        cfg.enable_per_app_gestures(
            &ConfigKey::legacy_model("2b042"),
            &"com.mitchellh.ghostty".into(),
            ButtonId::HapticPanel,
        );
        cfg.set_per_app_gesture_direction(
            &ConfigKey::legacy_model("2b042"),
            &"com.mitchellh.ghostty".into(),
            ButtonId::HapticPanel,
            GestureDirection::Up,
            Action::Paste,
        );
        for app in [
            None,
            Some("com.mitchellh.ghostty"),
            Some("com.example.Other"),
        ] {
            let active = app == Some("com.mitchellh.ghostty");
            let plan = plan_for_device(
                &cfg,
                &ConfigKey::legacy_model("2b042"),
                route(),
                app,
                0,
                false,
            );
            assert_eq!(
                plan.dispatch
                    .gesture_bindings
                    .contains_key(&ButtonId::HapticPanel),
                active
            );
            assert_eq!(
                requested(&plan, CaptureRole::Source)
                    .contains(&(HAPTIC_PANEL_CID, ButtonId::HapticPanel)),
                active
            );
            assert_eq!(diverts(&plan, ButtonId::HapticPanel), !active);
        }
    }

    #[test]
    fn app_single_action_stops_a_global_haptic_panel_gesture_only_in_that_app() {
        let mut cfg = Config::default();
        cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
            device.bindings.insert(
                ButtonId::HapticPanel,
                Binding::Single(Action::ShowActionsRing),
            );
        });
        cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
            device.set_gesture_mode(ButtonId::HapticPanel, true);
        });
        cfg.disable_per_app_gestures(
            &ConfigKey::legacy_model("2b042"),
            &"com.mitchellh.ghostty".into(),
            ButtonId::HapticPanel,
        );
        for app in [
            None,
            Some("com.mitchellh.ghostty"),
            Some("com.example.Other"),
        ] {
            let gesturing = app != Some("com.mitchellh.ghostty");
            let plan = plan_for_device(
                &cfg,
                &ConfigKey::legacy_model("2b042"),
                route(),
                app,
                0,
                false,
            );
            assert_eq!(
                plan.dispatch
                    .gesture_bindings
                    .contains_key(&ButtonId::HapticPanel),
                gesturing,
                "{app:?}"
            );
            assert_eq!(
                requested(&plan, CaptureRole::Source)
                    .contains(&(HAPTIC_PANEL_CID, ButtonId::HapticPanel)),
                gesturing,
                "{app:?}"
            );
        }
    }

    #[test]
    fn both_hidpp_sources_gesture_when_both_are_in_gesture_mode() {
        // On MX Master 4 the dedicated button and the haptic panel can gesture
        // at the same time: the plan arms a raw-XY divert for each and keeps
        // both out of the plain-divert list.
        let mut cfg = Config::default();
        cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
            device.set_gesture_mode(ButtonId::GestureButton, true);
        });
        cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
            device.set_gesture_mode(ButtonId::HapticPanel, true);
        });

        let plan = plan_for_device(
            &cfg,
            &ConfigKey::legacy_model("2b042"),
            route(),
            None,
            0,
            true,
        );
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
            !requested(&plan, CaptureRole::Press)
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
        cfg.edit_device(&ConfigKey::legacy_model("2b01a"), |device| {
            device
                .bindings
                .insert(ButtonId::WheelTiltLeft, Binding::Single(Action::PrevTab));
        });

        let plan = plan_for_device(
            &cfg,
            &ConfigKey::legacy_model("2b01a"),
            route(),
            None,
            0,
            true,
        );
        assert!(
            requested(&plan, CaptureRole::Press).contains(&(0x005b, ButtonId::WheelTiltLeft)),
            "a bound tilt must be diverted, or the binding can never fire: {:?}",
            plan.target.spec.controls
        );
        assert!(
            !requested(&plan, CaptureRole::Press)
                .iter()
                .any(|&(_, button)| button == ButtonId::WheelTiltRight),
            "the untouched right tilt must keep its native horizontal scroll"
        );
    }

    #[test]
    fn long_press_is_diverted_even_when_its_short_action_matches_the_native_default() {
        let mut cfg = Config::default();
        cfg.edit_device(&ConfigKey::legacy_model("2b01a"), |device| {
            device.bindings.insert(
                ButtonId::Back,
                Binding::LongPress(LongPressBinding::new(
                    default_binding(ButtonId::Back),
                    Action::MissionControl,
                )),
            );
        });

        let plan = plan_for_device(
            &cfg,
            &ConfigKey::legacy_model("2b01a"),
            route(),
            None,
            0,
            true,
        );
        assert!(
            requested(&plan, CaptureRole::Press)
                .iter()
                .any(|&(_, button)| button == ButtonId::Back),
            "the runtime needs both edges even when the short action is native"
        );
    }

    #[test]
    fn an_app_long_press_is_diverted_only_while_that_app_is_in_front() {
        let mut cfg = Config::default();
        cfg.devices
            .entry(ConfigKey::legacy_model("2b01a"))
            .or_default()
            .per_app_bindings
            .insert(
                "com.example.Editor".into(),
                BTreeMap::from([(
                    ButtonId::Back,
                    Binding::LongPress(LongPressBinding::new(
                        default_binding(ButtonId::Back),
                        Action::MissionControl,
                    )),
                )]),
            );
        for (app, diverted) in [(Some("com.example.Editor"), true), (None, false)] {
            let plan = plan_for_device(
                &cfg,
                &ConfigKey::legacy_model("2b01a"),
                route(),
                app,
                0,
                true,
            );
            assert_eq!(diverts(&plan, ButtonId::Back), diverted, "{app:?}");
        }
    }

    fn wheel_diverts(plan: &DeviceCapturePlan, button: ButtonId) -> bool {
        requested(plan, CaptureRole::WheelHold)
            .iter()
            .any(|&(_, diverted)| diverted == button)
    }

    fn wheel_hold_config(capture_mouse_events: bool) -> Config {
        let mut cfg = Config::default();
        cfg.app_settings.capture_mouse_events = capture_mouse_events;
        cfg.edit_device(&ConfigKey::legacy_model("2b01a"), |device| {
            device.bindings.insert(
                ButtonId::Back,
                Binding::WheelHold(WheelHoldBinding::horizontal_scroll(default_binding(
                    ButtonId::Back,
                ))),
            );
        });
        cfg.edit_device(&ConfigKey::legacy_model("2b01a"), |device| {
            device.bindings.insert(
                ButtonId::Forward,
                Binding::WheelHold(WheelHoldBinding::horizontal_scroll(Action::Copy)),
            );
        });
        cfg
    }

    #[test]
    fn wheel_hold_thumb_buttons_divert_raw_wheel_while_scrolls_can_be_posted() {
        let plan = plan_for_device(
            &wheel_hold_config(true),
            &ConfigKey::legacy_model("2b01a"),
            route(),
            None,
            0,
            true,
        );
        for button in [ButtonId::Back, ButtonId::Forward] {
            assert!(wheel_diverts(&plan, button), "{button}");
            assert!(!diverts(&plan, button), "{button} has one owner");
        }
        let expected: Vec<_> = DIVERTABLE_STANDARD_BUTTONS
            .into_iter()
            .filter(|(_, button)| matches!(button, ButtonId::Back | ButtonId::Forward))
            .collect();
        assert_eq!(requested(&plan, CaptureRole::WheelHold), expected);
    }

    #[test]
    fn wheel_hold_without_the_mouse_hook_is_plain_diverted_for_its_click() {
        let plan = plan_for_device(
            &wheel_hold_config(true),
            &ConfigKey::legacy_model("2b01a"),
            route(),
            None,
            0,
            false,
        );
        assert!(requested(&plan, CaptureRole::WheelHold).is_empty());
        for button in [ButtonId::Back, ButtonId::Forward] {
            assert!(diverts(&plan, button), "{button} still clicks on release");
        }
    }

    #[test]
    fn mouse_capture_opt_out_keeps_wheel_hold_thumb_buttons_native() {
        let plan = plan_for_device(
            &wheel_hold_config(false),
            &ConfigKey::legacy_model("2b01a"),
            route(),
            None,
            0,
            true,
        );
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
        cfg.edit_device(&ConfigKey::legacy_model("2b01a"), |device| {
            device.bindings.insert(
                ButtonId::MiddleClick,
                Binding::WheelHold(WheelHoldBinding::horizontal_scroll(Action::Copy)),
            );
        });
        let plan = plan_for_device(
            &cfg,
            &ConfigKey::legacy_model("2b01a"),
            route(),
            None,
            0,
            true,
        );
        assert!(requested(&plan, CaptureRole::WheelHold).is_empty());
        assert!(diverts(&plan, ButtonId::MiddleClick));
    }

    fn drag_hold_config(capture_mouse_events: bool) -> Config {
        let mut cfg = Config::default();
        cfg.app_settings.capture_mouse_events = capture_mouse_events;
        cfg.edit_device(&ConfigKey::legacy_model("2b01a"), |device| {
            device.bindings.insert(
                ButtonId::Back,
                Binding::DragHold(DragHoldBinding::new(
                    Action::Paste,
                    HeldDrag::ThreeFingerSwipe,
                )),
            );
        });
        cfg.edit_device(&ConfigKey::legacy_model("2b01a"), |device| {
            device.bindings.insert(
                ButtonId::Forward,
                Binding::DragHold(DragHoldBinding::new(Action::Copy, HeldDrag::TwoFingerSwipe)),
            );
        });
        cfg
    }

    fn raw_xy_diverts(plan: &DeviceCapturePlan, button: ButtonId) -> bool {
        requested(plan, CaptureRole::Gesture)
            .iter()
            .any(|&(_, diverted)| diverted == button)
    }

    #[test]
    fn drag_hold_platform_fallback() {
        // macOS plays the swipe from raw XY; every other platform keeps the
        // binding click-only through a plain divert, hook or not.
        let plan = plan_for_device(
            &drag_hold_config(true),
            &ConfigKey::legacy_model("2b01a"),
            route(),
            None,
            0,
            true,
        );
        let plays_swipes = cfg!(target_os = "macos");
        for button in [ButtonId::Back, ButtonId::Forward] {
            assert_eq!(raw_xy_diverts(&plan, button), plays_swipes, "{button}");
            assert_eq!(diverts(&plan, button), !plays_swipes, "{button}");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn drag_hold_thumb_buttons_divert_raw_xy_while_gestures_can_be_posted() {
        let plan = plan_for_device(
            &drag_hold_config(true),
            &ConfigKey::legacy_model("2b01a"),
            route(),
            None,
            0,
            true,
        );
        for button in [ButtonId::Back, ButtonId::Forward] {
            assert!(raw_xy_diverts(&plan, button), "{button}");
            assert!(!diverts(&plan, button), "{button} has one owner");
            assert!(!wheel_diverts(&plan, button), "{button}");
        }
    }

    #[test]
    fn drag_hold_without_the_mouse_hook_is_plain_diverted_for_its_click() {
        let plan = plan_for_device(
            &drag_hold_config(true),
            &ConfigKey::legacy_model("2b01a"),
            route(),
            None,
            0,
            false,
        );
        for button in [ButtonId::Back, ButtonId::Forward] {
            assert!(!raw_xy_diverts(&plan, button), "{button}");
            assert!(diverts(&plan, button), "{button} still clicks on release");
        }
    }

    #[test]
    fn mouse_capture_opt_out_keeps_drag_hold_thumb_buttons_native() {
        let plan = plan_for_device(
            &drag_hold_config(false),
            &ConfigKey::legacy_model("2b01a"),
            route(),
            None,
            0,
            true,
        );
        for button in [ButtonId::Back, ButtonId::Forward] {
            assert!(
                !raw_xy_diverts(&plan, button) && !diverts(&plan, button),
                "{button}"
            );
        }
    }

    #[test]
    fn releasing_a_control_releases_its_wheel_hold_diversion() {
        let mut plan = plan_for_device(
            &wheel_hold_config(true),
            &ConfigKey::legacy_model("2b01a"),
            route(),
            None,
            0,
            true,
        );
        let owned: BTreeSet<ControlId> = requested(&plan, CaptureRole::WheelHold)
            .iter()
            .copied()
            .filter(|&(_, button)| button == ButtonId::Back)
            .map(|(cid, _)| ControlId(cid))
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
                    cfg.edit_device(&ConfigKey::legacy_model("2b023"), |device| {
                        device.bindings.insert(button, Binding::Single(action));
                    });
                }

                let plan = plan_for_device(
                    &cfg,
                    &ConfigKey::legacy_model("2b023"),
                    route(),
                    None,
                    0,
                    true,
                );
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
            for (global, overridden, global_diverted) in [
                (native.clone(), browser.clone(), false),
                (browser, native, true),
            ] {
                let mut cfg = Config::default();
                cfg.edit_device(&ConfigKey::legacy_model("2b023"), |device| {
                    device
                        .bindings
                        .insert(button, Binding::Single(global.clone()));
                });
                cfg.edit_device(&ConfigKey::legacy_model("2b023"), |device| {
                    device.set_per_app_binding(
                        &"com.apple.Safari".into(),
                        button,
                        Some(overridden.clone()),
                    );
                });

                for (app, expected_action, diverted) in [
                    (None, &global, global_diverted),
                    (Some("com.apple.Safari"), &overridden, !global_diverted),
                    (Some("com.example.Other"), &global, global_diverted),
                ] {
                    let plan = plan_for_device(
                        &cfg,
                        &ConfigKey::legacy_model("2b023"),
                        route(),
                        app,
                        0,
                        true,
                    );
                    assert_eq!(
                        plan.dispatch.bindings.get(&button),
                        Some(&Binding::Single(expected_action.clone())),
                        "{button:?} dispatch must resolve the profile for {app:?}"
                    );
                    assert_eq!(
                        diverts(&plan, button),
                        diverted,
                        "{button:?} capture must follow its effective binding for {app:?}"
                    );
                }

                cfg.edit_device(&ConfigKey::legacy_model("2b023"), |device| {
                    device.set_per_app_binding(&"com.apple.Safari".into(), button, None);
                });
                let inherited = plan_for_device(
                    &cfg,
                    &ConfigKey::legacy_model("2b023"),
                    route(),
                    Some("com.apple.Safari"),
                    0,
                    true,
                );
                assert_eq!(
                    inherited.dispatch.bindings.get(&button),
                    Some(&Binding::Single(global))
                );
                assert_eq!(
                    diverts(&inherited, button),
                    global_diverted,
                    "clearing {button:?}'s app override must restore global capture"
                );
            }
        }
    }

    #[test]
    fn haptic_panel_gestures_when_promoted() {
        // The MX Master 4 haptic panel is a HID++ gesture source: promoting it
        // into gesture mode must arm the raw-XY gesture divert, exactly like
        // the dedicated gesture button.
        let mut cfg = Config::default();
        cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
            device.set_gesture_mode(ButtonId::HapticPanel, true);
        });

        let plan = plan_for_device(
            &cfg,
            &ConfigKey::legacy_model("2b042"),
            route(),
            None,
            0,
            true,
        );
        assert!(
            plan.dispatch
                .gesture_bindings
                .contains_key(&ButtonId::HapticPanel),
            "a gesture-mode panel must arm the HID++ gesture divert"
        );
        assert!(
            !requested(&plan, CaptureRole::Press)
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
        cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
            device
                .bindings
                .insert(ButtonId::HapticPanel, Binding::Single(Action::Copy));
        });

        let plan = plan_for_device(
            &cfg,
            &ConfigKey::legacy_model("2b042"),
            route(),
            None,
            0,
            true,
        );
        assert!(
            requested(&plan, CaptureRole::Press)
                .contains(&(HAPTIC_PANEL_CID, ButtonId::HapticPanel)),
            "a single-bound panel must be plain-diverted, or the binding can never fire"
        );
    }

    #[test]
    fn haptic_panel_default_is_diverted_for_actions_ring() {
        // Default binding is ShowActionsRing — the panel has no native OS path
        // and must be HID++-diverted so the ring can open.
        let plan = plan_for_device(
            &Config::default(),
            &ConfigKey::legacy_model("2b042"),
            route(),
            None,
            0,
            true,
        );

        assert!(
            requested(&plan, CaptureRole::Press)
                .contains(&(HAPTIC_PANEL_CID, ButtonId::HapticPanel)),
            "the panel's default Actions Ring binding must be HID++-diverted"
        );
    }

    #[test]
    fn explicit_none_haptic_panel_stays_native() {
        // Action::None means leave firmware haptics alone — do not divert.
        let mut cfg = Config::default();
        cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
            device
                .bindings
                .insert(ButtonId::HapticPanel, Binding::Single(Action::None));
        });

        let plan = plan_for_device(
            &cfg,
            &ConfigKey::legacy_model("2b042"),
            route(),
            None,
            0,
            true,
        );
        assert!(
            !requested(&plan, CaptureRole::Press)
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
        cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
            device.bindings.insert(
                ButtonId::GestureButton,
                Binding::Single(Action::CycleDpiPresets),
            );
        });

        let plan = plan_for_device(
            &cfg,
            &ConfigKey::legacy_model("2b042"),
            route(),
            None,
            0,
            true,
        );
        assert!(
            plan.dispatch.gesture_bindings.is_empty(),
            "gestures are off — no raw-XY gesture divert"
        );
        assert!(
            requested(&plan, CaptureRole::Press)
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
        cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
            device.set_gesture_mode(ButtonId::GestureButton, true);
        });

        let plan = plan_for_device(
            &cfg,
            &ConfigKey::legacy_model("2b042"),
            route(),
            None,
            0,
            true,
        );
        assert!(
            !plan.dispatch.gesture_bindings.is_empty(),
            "the gesture button owns the gesture role"
        );
        assert!(
            !requested(&plan, CaptureRole::Press)
                .iter()
                .any(|&(cid, _)| cid == GESTURE_BUTTON_CID
                    || cid == MULTIPLATFORM_GESTURE_BUTTON_CID),
            "the gesture owner is delivered via raw-XY divert, never a plain one"
        );
        assert!(
            requested(&plan, CaptureRole::Source)
                .contains(&(MULTIPLATFORM_GESTURE_BUTTON_CID, ButtonId::GestureButton)),
            "the M720's gesture CID must be armed for gestures"
        );
    }

    #[test]
    fn gestures_off_gesture_button_is_diverted_for_its_single_action() {
        // Turning gestures off leaves `Single(MissionControl)`. The firmware
        // gives the gesture button no host action, so that must be diverted.
        let mut cfg = Config::default();
        cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
            device.set_gesture_mode(ButtonId::GestureButton, false);
        });

        let plan = plan_for_device(
            &cfg,
            &ConfigKey::legacy_model("2b042"),
            route(),
            None,
            0,
            true,
        );
        assert!(
            requested(&plan, CaptureRole::Press)
                .contains(&(GESTURE_BUTTON_CID, ButtonId::GestureButton)),
            "a gestures-off Mission Control binding must reach the agent"
        );
        // The M720 Triathlon's thumb button reports the multiplatform CID;
        // without it in the plan the binding never reached the agent there.
        assert!(
            requested(&plan, CaptureRole::Press)
                .contains(&(MULTIPLATFORM_GESTURE_BUTTON_CID, ButtonId::GestureButton)),
            "the multiplatform gesture CID must be diverted too"
        );
    }

    #[test]
    fn gesture_button_bound_to_none_stays_native() {
        let mut cfg = Config::default();
        cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
            device
                .bindings
                .insert(ButtonId::GestureButton, Binding::Single(Action::None));
        });

        let plan = plan_for_device(
            &cfg,
            &ConfigKey::legacy_model("2b042"),
            route(),
            None,
            0,
            true,
        );
        assert!(
            !requested(&plan, CaptureRole::Press)
                .iter()
                .any(|&(cid, _)| cid == GESTURE_BUTTON_CID),
            "an explicitly unbound gesture button must not be captured"
        );
    }

    #[test]
    fn sparse_side_gestures_keep_the_native_click() {
        let mut cfg = Config::default();
        cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
            device.bindings.insert(
                ButtonId::Back,
                Binding::Gesture(BTreeMap::from([(GestureDirection::Up, Action::NextTab)])),
            );
        });
        let maps = hidpp_side_gesture_maps_for(&cfg, &ConfigKey::legacy_model("2b042"), None);
        assert_eq!(
            maps[&ButtonId::Back][&GestureDirection::Click],
            Action::MouseBack
        );
        assert_eq!(
            maps[&ButtonId::Back][&GestureDirection::Up],
            Action::NextTab
        );
        assert!(!maps[&ButtonId::Back].contains_key(&GestureDirection::Down));
    }

    #[test]
    fn supported_desktops_request_side_gesture_hidpp_raw_xy_capture() {
        let mut cfg = Config::default();
        cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
            device.set_gesture_mode(ButtonId::Back, true);
        });
        cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
            device.set_gesture_mode(ButtonId::Forward, true);
        });
        cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
            device.set_gesture_mode(ButtonId::MiddleClick, true);
        });

        let plan = plan_for_device(
            &cfg,
            &ConfigKey::legacy_model("2b042"),
            route(),
            None,
            0,
            true,
        );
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
                requested(&plan, CaptureRole::Gesture),
                expected,
                "every known Middle/Back/Forward CID must be requested as a HID++ raw-XY gesture source"
            );
            assert!(
                !requested(&plan, CaptureRole::Press)
                    .iter()
                    .any(|&(_, button)| matches!(
                        button,
                        ButtonId::MiddleClick | ButtonId::Back | ButtonId::Forward
                    )),
                "a gesture hold must not also be a plain divert"
            );
        } else {
            assert!(plan.dispatch.side_gesture_bindings.is_empty());
            assert!(requested(&plan, CaptureRole::Gesture).is_empty());
        }
    }

    #[test]
    fn dpi_gesture_requests_every_modeshift_cid_without_the_os_hook() {
        let mut cfg = Config::default();
        cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
            device.set_gesture_mode(ButtonId::DpiToggle, true);
        });

        let plan = plan_for_device(
            &cfg,
            &ConfigKey::legacy_model("2b042"),
            route(),
            None,
            0,
            false,
        );
        assert!(
            plan.dispatch
                .gesture_bindings
                .contains_key(&ButtonId::DpiToggle)
        );
        assert_eq!(
            requested(&plan, CaptureRole::Gesture),
            DPI_MODE_SHIFT_CIDS
                .into_iter()
                .map(|cid| (cid, ButtonId::DpiToggle))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn dpi_gesture_capture_follows_the_app_override() {
        let mut cfg = Config::default();
        cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
            device.set_gesture_mode(ButtonId::DpiToggle, true);
        });
        for action in [Action::Paste, Action::None] {
            cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
                device.set_per_app_binding(
                    &"com.example.Editor".into(),
                    ButtonId::DpiToggle,
                    Some(action.clone()),
                );
            });
            for app in [None, Some("com.example.Editor"), Some("com.example.Other")] {
                let overridden = app == Some("com.example.Editor");
                let plan = plan_for_device(
                    &cfg,
                    &ConfigKey::legacy_model("2b042"),
                    route(),
                    app,
                    0,
                    false,
                );
                assert_eq!(
                    plan.dispatch
                        .gesture_bindings
                        .contains_key(&ButtonId::DpiToggle),
                    !overridden
                );
                assert_eq!(
                    requested(&plan, CaptureRole::Gesture)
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
        cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
            device.set_per_app_binding(&"com.example.Editor".into(), ButtonId::DpiToggle, None);
        });
        let restored = plan_for_device(
            &cfg,
            &ConfigKey::legacy_model("2b042"),
            route(),
            Some("com.example.Editor"),
            0,
            false,
        );
        assert!(
            restored
                .dispatch
                .gesture_bindings
                .contains_key(&ButtonId::DpiToggle)
        );
        assert_eq!(
            requested(&restored, CaptureRole::Gesture).len(),
            DPI_MODE_SHIFT_CIDS.len()
        );
    }

    #[test]
    fn mouse_capture_opt_out_keeps_side_gesture_buttons_native() {
        let mut cfg = Config::default();
        cfg.app_settings.capture_mouse_events = false;
        cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
            device.set_gesture_mode(ButtonId::Forward, true);
        });

        let plan = plan_for_device(
            &cfg,
            &ConfigKey::legacy_model("2b042"),
            route(),
            None,
            0,
            true,
        );
        assert!(plan.dispatch.side_gesture_bindings.is_empty());
        assert!(requested(&plan, CaptureRole::Gesture).is_empty());
        assert!(
            !requested(&plan, CaptureRole::Press)
                .iter()
                .any(|&(_, button)| button == ButtonId::Forward),
            "capture opt-out must leave Forward entirely native"
        );
    }

    #[test]
    fn mouse_capture_opt_out_keeps_single_os_hook_buttons_native() {
        let mut cfg = Config::default();
        cfg.app_settings.capture_mouse_events = false;
        cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
            device
                .bindings
                .insert(ButtonId::Forward, Binding::Single(Action::Copy));
        });
        cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
            device
                .bindings
                .insert(ButtonId::MiddleClick, Binding::Single(Action::Paste));
        });
        cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
            device.set_gesture_mode(ButtonId::GestureButton, false);
        });
        cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
            device
                .bindings
                .insert(ButtonId::GestureButton, Binding::Single(Action::Undo));
        });

        let plan = plan_for_device(
            &cfg,
            &ConfigKey::legacy_model("2b042"),
            route(),
            None,
            0,
            true,
        );
        assert!(
            !requested(&plan, CaptureRole::Press)
                .iter()
                .any(|&(_, button)| button.is_os_hook_button()),
            "capture opt-out must leave all OS-hook buttons native"
        );
        assert!(
            requested(&plan, CaptureRole::Press)
                .iter()
                .any(|&(_, button)| button == ButtonId::GestureButton),
            "HID++-only controls must remain remappable without the OS hook"
        );
    }

    #[test]
    fn unavailable_mouse_hook_keeps_side_gesture_buttons_native() {
        let mut cfg = Config::default();
        cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
            device.set_gesture_mode(ButtonId::Forward, true);
        });

        let plan = plan_for_device(
            &cfg,
            &ConfigKey::legacy_model("2b042"),
            route(),
            None,
            0,
            false,
        );
        assert!(requested(&plan, CaptureRole::Gesture).is_empty());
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
