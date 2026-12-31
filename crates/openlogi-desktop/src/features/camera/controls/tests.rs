use std::collections::VecDeque;
use std::sync::Mutex;

use gpui::{
    Entity, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, TestAppContext,
    VisualTestContext, point, size,
};
use gpui_kit::component::Root;
use openlogi_camera::{AutoState, Camera, CameraState, ControlError};
use openlogi_core::config::Config;

use super::*;
use crate::services::assets::AssetResolver;
use crate::services::i18n::LOCALE_LOCK;
use crate::state::Sources;

const UID: &str = "0x1123000046d0893";
const KEY: &str = "camera:046d:0893";
/// The registry confirms its pan and tilt are digital.
const STREAMCAM: u16 = 0x0893;
/// The registry does not list it as panning digitally.
const UNCONFIRMED: u16 = 0x085e;

/// An empty queue reads as an unplugged camera.
#[derive(Default)]
struct FakeUvc {
    reads: Mutex<VecDeque<CameraState>>,
    reject: Mutex<bool>,
    calls: Mutex<Vec<String>>,
}

impl FakeUvc {
    fn queue(&self, state: CameraState) {
        self.reads.lock().unwrap().push_back(state);
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

impl Uvc for FakeUvc {
    fn read_camera_state(&self, uid: &CameraId) -> Result<CameraState, ControlError> {
        self.calls.lock().unwrap().push(format!("read {uid}"));
        self.reads
            .lock()
            .unwrap()
            .pop_front()
            .ok_or(ControlError::NotFound)
    }

    fn apply_settings(
        &self,
        _uid: &CameraId,
        autos: &[(AutoToggle, bool)],
        values: &[(CameraControl, i32)],
    ) -> Result<(), ControlError> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("apply {autos:?} {values:?}"));
        if *self.reject.lock().unwrap() {
            return Err(ControlError::Unsupported);
        }
        Ok(())
    }

    fn set_control(
        &self,
        _uid: &CameraId,
        control: CameraControl,
        value: i32,
    ) -> Result<(), ControlError> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("set {control:?} {value}"));
        Ok(())
    }
}

fn range(min: i32, max: i32, current: i32) -> ControlRange {
    ControlRange::new(min..=max, i32::midpoint(min, max), current, None)
}

fn brio(brightness: i32, exposure: i32, exposure_auto: bool) -> CameraState {
    CameraState {
        controls: vec![
            (CameraControl::Brightness, range(0, 255, brightness)),
            (CameraControl::Exposure, range(3, 2047, exposure)),
        ],
        autos: vec![(
            AutoToggle::Exposure,
            AutoState {
                current: exposure_auto,
                default: true,
            },
        )],
    }
}

fn panel(
    cx: &mut TestAppContext,
    uvc: Arc<FakeUvc>,
) -> (Entity<CameraControlsPanel>, &mut VisualTestContext) {
    panel_for(cx, uvc, STREAMCAM)
}

fn panel_for(
    cx: &mut TestAppContext,
    uvc: Arc<FakeUvc>,
    product_id: u16,
) -> (Entity<CameraControlsPanel>, &mut VisualTestContext) {
    cx.update(gpui_kit::init);
    cx.update(|cx| {
        let camera = Camera {
            name: "Logitech BRIO".to_string(),
            unique_id: UID.parse().unwrap(),
            serial_number: None,
            vendor_id: 0x046d,
            product_id,
            max_resolution: None,
            max_fps: None,
        };
        let resolver = AssetResolver::new();
        let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let state = cx.new(|_| {
            let mut state = AppState::new(Sources {
                cameras: std::slice::from_ref(&camera),
                ..Sources::in_memory(Config::default(), &resolver, commands)
            });
            let _ = state.select_device(0);
            state
        });
        AppState::set_global(state, cx);
    });
    let view = cx.new(|cx| CameraControlsPanel::with_uvc(uvc, cx));
    (view, cx.add_empty_window())
}

fn draw(view: &Entity<CameraControlsPanel>, cx: &mut VisualTestContext) {
    cx.draw(point(px(0.), px(0.)), size(px(480.), px(800.)), |_, _| {
        view.clone().into_any_element()
    });
}

fn shown(view: &Entity<CameraControlsPanel>, cx: &mut VisualTestContext) -> Vec<(String, i32)> {
    view.read_with(cx, |panel, cx| {
        panel
            .sliders
            .iter()
            .map(|s| (format!("{:?}", s.control), s.value(cx)))
            .chain(
                panel
                    .autos
                    .iter()
                    .map(|a| (format!("{:?}Auto", a.toggle), i32::from(a.on))),
            )
            .collect()
    })
}

fn save(cx: &mut VisualTestContext, f: impl FnOnce(&mut AppState)) {
    cx.update(|_, cx| AppState::update(cx, |state, _| f(state)));
}

#[gpui::test]
fn the_read_runs_off_render_and_seeds_the_rows_from_the_published_state(cx: &mut TestAppContext) {
    let uvc = Arc::new(FakeUvc::default());
    uvc.queue(brio(140, 300, false));
    let (view, cx) = panel(cx, uvc.clone());

    draw(&view, cx);
    assert!(uvc.calls().is_empty(), "render must not touch the camera");
    assert!(shown(&view, cx).is_empty());

    cx.run_until_parked();
    assert_eq!(uvc.calls(), [format!("read {UID}")]);
    assert_eq!(
        shown(&view, cx),
        [
            ("Brightness".into(), 140),
            ("Exposure".into(), 300),
            ("ExposureAuto".into(), 0)
        ]
    );

    draw(&view, cx);
    cx.run_until_parked();
    assert_eq!(uvc.calls().len(), 1, "a built panel does not re-read");
}

#[gpui::test]
fn saved_settings_are_reapplied_and_an_armed_auto_keeps_its_value(cx: &mut TestAppContext) {
    let uvc = Arc::new(FakeUvc::default());
    uvc.queue(brio(140, 300, false));
    let (view, cx) = panel(cx, uvc.clone());
    save(cx, |state| {
        let _ = state.commit_camera_control(
            &ConfigKey::legacy_model(KEY),
            CameraControl::Brightness,
            90,
        );
        let _ = state.commit_camera_control(
            &ConfigKey::legacy_model(KEY),
            CameraControl::Exposure,
            500,
        );
        let _ = state.commit_camera_auto(&ConfigKey::legacy_model(KEY), AutoToggle::Exposure, true);
    });

    draw(&view, cx);
    cx.run_until_parked();
    // Saved auto-on takes exposure over, so its saved value is not written.
    assert_eq!(
        uvc.calls(),
        [
            format!("read {UID}"),
            "apply [(Exposure, true)] [(Brightness, 90)]".to_string()
        ]
    );
    assert_eq!(
        shown(&view, cx),
        [
            ("Brightness".into(), 90),
            ("Exposure".into(), 500),
            ("ExposureAuto".into(), 1)
        ]
    );

    view.update(cx, |panel, cx| panel.toggle_auto(0, cx));
    assert_eq!(
        uvc.calls().last().map(String::as_str),
        Some("apply [(Exposure, false)] [(Exposure, 500)]")
    );
    assert_eq!(shown(&view, cx)[2], ("ExposureAuto".into(), 0));
}

#[gpui::test]
fn a_rejected_batch_rereads_the_device_and_drops_the_active_profile(cx: &mut TestAppContext) {
    let uvc = Arc::new(FakeUvc::default());
    uvc.queue(brio(140, 300, false));
    uvc.queue(brio(120, 300, false));
    *uvc.reject.lock().unwrap() = true;
    let (view, cx) = panel(cx, uvc.clone());
    save(cx, |state| {
        let _ = state.commit_camera_control(
            &ConfigKey::legacy_model(KEY),
            CameraControl::Brightness,
            90,
        );
        let _ = state
            .commit_camera_active_profile(&ConfigKey::legacy_model(KEY), Some("streaming".into()));
    });

    draw(&view, cx);
    cx.run_until_parked();
    assert_eq!(
        uvc.calls(),
        [
            format!("read {UID}"),
            "apply [] [(Brightness, 90)]".to_string(),
            format!("read {UID}")
        ]
    );
    assert_eq!(shown(&view, cx)[0], ("Brightness".into(), 120));
    cx.update(|_, cx| {
        assert_eq!(
            AppState::global(cx)
                .read(cx)
                .camera_active_profile(&ConfigKey::legacy_model(KEY)),
            None
        );
    });
}

#[gpui::test]
fn an_unknown_state_after_a_rejected_batch_builds_nothing_and_retries(cx: &mut TestAppContext) {
    let uvc = Arc::new(FakeUvc::default());
    uvc.queue(brio(140, 300, false));
    *uvc.reject.lock().unwrap() = true;
    let (view, cx) = panel(cx, uvc.clone());
    save(cx, |state| {
        let _ = state.commit_camera_control(
            &ConfigKey::legacy_model(KEY),
            CameraControl::Brightness,
            90,
        );
    });

    draw(&view, cx);
    cx.run_until_parked();
    assert_eq!(uvc.calls().len(), 3, "read, rejected apply, failed re-read");
    assert!(
        shown(&view, cx).is_empty(),
        "never the stale pre-write state"
    );

    // Renders inside the retry window do not hammer the camera.
    draw(&view, cx);
    cx.run_until_parked();
    assert_eq!(uvc.calls().len(), 3);

    *uvc.reject.lock().unwrap() = false;
    uvc.queue(brio(140, 300, false));
    cx.executor().advance_clock(RETRY_INTERVAL);
    cx.run_until_parked();
    draw(&view, cx);
    cx.run_until_parked();
    assert_eq!(
        uvc.calls()[3..],
        [
            format!("read {UID}"),
            "apply [] [(Brightness, 90)]".to_string()
        ]
    );
    assert_eq!(shown(&view, cx)[0], ("Brightness".into(), 90));
}

#[gpui::test]
fn a_failed_write_rebuilds_from_a_fresh_background_read(cx: &mut TestAppContext) {
    let uvc = Arc::new(FakeUvc::default());
    uvc.queue(brio(140, 300, true));
    let (view, cx) = panel(cx, uvc.clone());
    draw(&view, cx);
    cx.run_until_parked();

    *uvc.reject.lock().unwrap() = true;
    uvc.queue(brio(140, 300, false));
    view.update(cx, |panel, cx| panel.toggle_auto(0, cx));
    view.read_with(cx, |panel, _| {
        assert!(panel.key.is_none(), "stale rows are dropped");
    });

    draw(&view, cx);
    cx.run_until_parked();
    assert_eq!(shown(&view, cx)[2], ("ExposureAuto".into(), 0));
}

#[gpui::test]
fn pan_and_tilt_are_locked_while_zoom_is_at_its_minimum(cx: &mut TestAppContext) {
    // The panel renders its localized rows.
    let _locale = LOCALE_LOCK.lock().unwrap();
    let uvc = Arc::new(FakeUvc::default());
    uvc.queue(CameraState {
        controls: vec![
            (CameraControl::Zoom, range(100, 400, 100)),
            (CameraControl::Pan, range(-36000, 36000, 0)),
            (CameraControl::Tilt, range(-36000, 36000, 0)),
            (CameraControl::Focus, range(0, 255, 0)),
        ],
        autos: vec![],
    });
    let (view, cx) = panel(cx, uvc);
    draw(&view, cx);
    cx.run_until_parked();

    let locked = |view: &Entity<CameraControlsPanel>, cx: &mut VisualTestContext| {
        view.read_with(cx, |panel, cx| {
            [
                CameraControl::Zoom,
                CameraControl::Pan,
                CameraControl::Tilt,
                CameraControl::Focus,
            ]
            .map(|control| panel.pan_tilt_locked(control, cx))
        })
    };
    assert_eq!(locked(&view, cx), [false, true, true, false]);

    cx.update(|window, cx| {
        view.update(cx, |panel, cx| panel.sliders[0].seat(200, window, cx));
    });
    assert_eq!(locked(&view, cx), [false; 4]);
}

fn streamcam_lens() -> CameraState {
    CameraState {
        controls: vec![
            (CameraControl::Zoom, range(100, 400, 100)),
            (CameraControl::Pan, range(-36000, 36000, 0)),
            (CameraControl::Tilt, range(-36000, 36000, 0)),
            (CameraControl::Focus, range(0, 255, 0)),
        ],
        autos: vec![],
    }
}

/// Holds the panel too: its render loads and keeps the rows.
struct LensTab {
    lens: Entity<CameraPanelPart>,
    panel: Entity<CameraControlsPanel>,
}

impl Render for LensTab {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .size_full()
            .child(self.lens.clone())
            .child(self.panel.clone())
    }
}

/// Callers hold `LOCALE_LOCK`: the rows lay out in the current locale, and a
/// parallel test switching it between a press and its release moves them.
fn lens_window(
    cx: &mut TestAppContext,
    uvc: Arc<FakeUvc>,
) -> (Entity<CameraControlsPanel>, &mut VisualTestContext) {
    lens_window_for(cx, uvc, STREAMCAM)
}

fn lens_window_for(
    cx: &mut TestAppContext,
    uvc: Arc<FakeUvc>,
    product_id: u16,
) -> (Entity<CameraControlsPanel>, &mut VisualTestContext) {
    let (panel, _) = panel_for(cx, uvc, product_id);
    let (_, visual) = cx.add_window_view(|window, cx| {
        let lens = cx.new(|cx| CameraPanelPart::lens(panel.clone(), cx));
        let tab = cx.new(|_| LensTab {
            lens,
            panel: panel.clone(),
        });
        Root::new(tab, window, cx)
    });
    redraw(visual);
    (panel, visual)
}

fn redraw(visual: &mut VisualTestContext) {
    visual.update(|window, cx| window.draw(cx).clear(cx));
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
}

fn click_slider(visual: &mut VisualTestContext, ix: usize, fraction: f32) {
    let selector: &'static str = Box::leak(format!("camera-control-slider-{ix}").into_boxed_str());
    let track = visual
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("`{selector}` is drawn"));
    let at = point(
        track.origin.x + track.size.width * fraction,
        track.center().y,
    );
    visual.simulate_click(at, Modifiers::none());
    redraw(visual);
}

fn double_click_row(visual: &mut VisualTestContext, ix: usize) {
    let selector: &'static str = Box::leak(format!("camera-control-row-{ix}").into_boxed_str());
    let row = visual
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("`{selector}` is drawn"));
    let at = point(row.origin.x + px(24.), row.center().y);
    for click_count in 1..=2 {
        visual.simulate_event(MouseDownEvent {
            button: MouseButton::Left,
            position: at,
            modifiers: Modifiers::none(),
            click_count,
            first_mouse: false,
        });
        visual.simulate_event(MouseUpEvent {
            button: MouseButton::Left,
            position: at,
            modifiers: Modifiers::none(),
            click_count,
        });
    }
    redraw(visual);
}

fn value_of(
    view: &Entity<CameraControlsPanel>,
    visual: &mut VisualTestContext,
    control: CameraControl,
) -> i32 {
    view.read_with(visual, |panel, cx| {
        panel
            .sliders
            .iter()
            .find(|s| s.control == control)
            .map(|s| s.value(cx))
            .expect("the camera has the control")
    })
}

#[gpui::test]
fn exact_value_dialog_has_save_and_cancel_buttons(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    cx.update(|cx| cx.set_reduce_motion(true));
    let uvc = Arc::new(FakeUvc::default());
    uvc.queue(streamcam_lens());
    let (view, visual) = lens_window(cx, uvc.clone());

    let value = visual.debug_bounds("camera-control-value-0").unwrap();
    visual.simulate_click(value.center(), Modifiers::none());
    redraw(visual);
    let cancel = visual
        .debug_bounds("dialog-cancel")
        .expect("Cancel is visible");
    assert!(
        visual.debug_bounds("dialog-save").is_some(),
        "Save is visible"
    );
    visual.simulate_click(cancel.center(), Modifiers::none());
    redraw(visual);
    assert_eq!(value_of(&view, visual, CameraControl::Zoom), 100);
    assert_eq!(uvc.calls(), [format!("read {UID}")]);

    visual.simulate_click(value.center(), Modifiers::none());
    redraw(visual);
    let save = visual.debug_bounds("dialog-save").expect("Save is visible");
    visual.simulate_click(save.center(), Modifiers::none());
    redraw(visual);
    assert_eq!(uvc.calls().last().map(String::as_str), Some("set Zoom 100"));
    assert!(visual.debug_bounds("dialog-save").is_none());
}

#[gpui::test]
fn exact_value_dialog_accepts_reversed_driver_bounds_and_rejects_outside_values(
    cx: &mut TestAppContext,
) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    cx.update(|cx| cx.set_reduce_motion(true));
    let uvc = Arc::new(FakeUvc::default());
    let mut state = streamcam_lens();
    state.controls[0].1 = range(400, 100, 151);
    uvc.queue(state);
    let (view, visual) = lens_window(cx, uvc.clone());

    let value = visual.debug_bounds("camera-control-value-0").unwrap();
    visual.simulate_click(value.center(), Modifiers::none());
    redraw(visual);
    visual.simulate_keystrokes("end backspace backspace backspace");
    visual.simulate_input("99");
    let save = visual.debug_bounds("dialog-save").unwrap();
    visual.simulate_click(save.center(), Modifiers::none());
    redraw(visual);
    assert!(visual.debug_bounds("dialog-save").is_some());
    assert_eq!(value_of(&view, visual, CameraControl::Zoom), 151);
    assert_eq!(uvc.calls(), [format!("read {UID}")]);

    visual.simulate_keystrokes("end backspace backspace");
    visual.simulate_input("237");
    visual.simulate_click(save.center(), Modifiers::none());
    redraw(visual);
    assert!(visual.debug_bounds("dialog-save").is_none());
    assert_eq!(value_of(&view, visual, CameraControl::Zoom), 237);
    visual.update(|_, cx| {
        assert_eq!(
            AppState::try_read(cx)
                .unwrap()
                .camera_control(&ConfigKey::legacy_model(KEY), CameraControl::Zoom),
            Some(237)
        );
    });
}

#[gpui::test]
fn builtin_presets_preserve_percentages_for_normal_and_reversed_bounds(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    for reversed in [false, true] {
        let uvc = Arc::new(FakeUvc::default());
        let controls = [
            (CameraControl::Brightness, -13, 244),
            (CameraControl::Contrast, 11, 168),
            (CameraControl::Saturation, -87, 12),
            (CameraControl::Sharpness, 7, 34),
        ];
        uvc.queue(CameraState {
            controls: controls
                .into_iter()
                .map(|(control, low, high)| {
                    let (start, end) = if reversed { (high, low) } else { (low, high) };
                    (control, range(start, end, low))
                })
                .collect(),
            autos: vec![],
        });
        let (view, visual) = panel(cx, uvc);
        draw(&view, visual);
        visual.run_until_parked();
        for (profile, expected) in [
            ("streaming", [116, 102, -26, 23]),
            ("video_call", [128, 93, -33, 20]),
        ] {
            visual.update(|window, cx| {
                view.update(cx, |panel, cx| panel.apply_profile(profile, window, cx));
            });
            visual.update(|_, cx| {
                let state = AppState::try_read(cx).unwrap();
                for ((control, _, _), expected) in controls.into_iter().zip(expected) {
                    assert_eq!(
                        state.camera_control(&ConfigKey::legacy_model(KEY), control),
                        Some(expected),
                        "{profile}: {control:?}, reversed={reversed}"
                    );
                }
            });
        }
    }
}

#[gpui::test]
fn minimum_zoom_blocks_pan_tilt_input(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    let uvc = Arc::new(FakeUvc::default());
    uvc.queue(streamcam_lens());
    let (view, visual) = lens_window(cx, uvc.clone());
    let pan_writes = |uvc: &FakeUvc| {
        uvc.calls()
            .into_iter()
            .filter(|call| call.contains("Pan"))
            .collect::<Vec<_>>()
    };
    let (zoom, pan, focus) = (0, 1, 3);

    click_slider(visual, pan, 0.9);
    assert_eq!(value_of(&view, visual, CameraControl::Pan), 0);
    double_click_row(visual, pan);
    assert_eq!(value_of(&view, visual, CameraControl::Pan), 0);
    assert_eq!(
        pan_writes(&uvc),
        Vec::<String>::new(),
        "a locked row writes nothing"
    );

    click_slider(visual, focus, 0.9);
    assert!(
        value_of(&view, visual, CameraControl::Focus) > 0,
        "focus is not locked"
    );

    click_slider(visual, zoom, 0.9);
    assert!(value_of(&view, visual, CameraControl::Zoom) > 100);
    click_slider(visual, pan, 0.9);
    assert!(
        value_of(&view, visual, CameraControl::Pan) > 0,
        "zoomed in, the same click pans"
    );
    assert!(
        !pan_writes(&uvc).is_empty(),
        "and the pan reaches the camera"
    );
}

#[gpui::test]
fn minimum_zoom_explains_pan_tilt_lock(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    let uvc = Arc::new(FakeUvc::default());
    uvc.queue(streamcam_lens());
    let (_view, visual) = lens_window(cx, uvc);

    assert!(
        visual.debug_bounds("camera-pan-tilt-hint").is_some(),
        "the lock is explained at minimum zoom"
    );
    click_slider(visual, 0, 0.9);
    assert!(
        visual.debug_bounds("camera-pan-tilt-hint").is_none(),
        "the note goes with the lock"
    );
}

#[gpui::test]
fn an_unconfirmed_camera_pans_at_minimum_zoom(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    let uvc = Arc::new(FakeUvc::default());
    uvc.queue(streamcam_lens());
    let (view, visual) = lens_window_for(cx, uvc.clone(), UNCONFIRMED);
    let pan = 1;

    assert!(
        visual.debug_bounds("camera-pan-tilt-hint").is_none(),
        "nothing is locked, so nothing is explained"
    );
    click_slider(visual, pan, 0.9);
    assert_eq!(
        value_of(&view, visual, CameraControl::Zoom),
        100,
        "zoom is still at its minimum"
    );
    assert!(value_of(&view, visual, CameraControl::Pan) > 0);
    assert!(
        uvc.calls().iter().any(|call| call.contains("Pan")),
        "the pan reaches the camera"
    );
}

#[test]
fn a_canceled_load_does_not_write_its_saved_settings() {
    use std::sync::atomic::AtomicBool;

    let uvc = Arc::new(FakeUvc::default());
    uvc.queue(brio(100, 500, false));
    let hw = Hardware::new(uvc.clone());
    let saved = Saved {
        autos: Vec::new(),
        values: vec![(CameraControl::Brightness, 200)],
    };

    let loaded = hardware::load(&hw, &UID.parse().unwrap(), &saved, &AtomicBool::new(true));

    assert!(loaded.state.is_none());
    assert_eq!(uvc.calls(), vec![format!("read {UID}")]);
}

#[test]
fn every_control_reads_in_the_group_it_affects() {
    use super::ControlGroup;

    for control in [
        CameraControl::Zoom,
        CameraControl::Pan,
        CameraControl::Tilt,
        CameraControl::Focus,
    ] {
        assert!(
            ControlGroup::of(control) == ControlGroup::Lens,
            "{control:?}"
        );
    }
    for control in [
        CameraControl::Exposure,
        CameraControl::PowerLineFrequency,
        CameraControl::LowLightCompensation,
        CameraControl::Gain,
        CameraControl::BacklightCompensation,
    ] {
        assert!(
            ControlGroup::of(control) == ControlGroup::Exposure,
            "{control:?}"
        );
    }
}
