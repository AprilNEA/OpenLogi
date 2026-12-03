//! Scrolling card on the Pointer tab: vertical wheel controls and, on devices
//! with a horizontal thumb wheel, thumb-wheel inversion and sensitivity.

use gpui::{
    Context, InteractiveElement as _, IntoElement, ParentElement, Render, SharedString, Styled,
    Subscription, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_kit::component::button::{Button, ButtonGroup, ButtonVariants as _};
use gpui_kit::component::slider::Slider;
use gpui_kit::component::{Disableable as _, Selectable as _, Sizable as _, h_flex, v_flex};
use openlogi_core::config::{ScrollResolution, ThumbwheelSensitivity};

use crate::features::pointer::momentum::confirm_turning_off_with_smooth_wheel;
use crate::state::{AppState, DeviceRecord, StateEvent, StateEvents};
use crate::ui::commit_slider::{CommitSlider, SliderRange};
use crate::ui::components::{Toggle, toggle_row};
use crate::ui::slider_row::SliderRow;
use crate::ui::theme::{self, Palette, SelectableStyle as _, Typography as _};

/// What the vertical-wheel controls show for the selected device — `Default`
/// is the no-device (or unreadable-state) blank.
#[derive(Default)]
struct ScrollingFacts {
    /// The persisted vertical inversion setting. Independent of
    /// `inversion_supported` — a configured inversion on a link without
    /// support still renders, checked and disabled — so these are two named
    /// fields, not a sum type.
    inverted: bool,
    /// Whether the current link reports HID++ inversion support — native or
    /// software (see `inversion_is_software`).
    inversion_supported: bool,
    /// Whether `inversion_supported` is true only because OpenLogi reverses
    /// the wheel itself as it captures it (the device's own firmware has no
    /// invert bit). Meaningless when `inversion_supported` is false.
    inversion_is_software: bool,
    resolution: Option<ScrollResolution>,
    hires: HiresWheel,
}

/// What the thumb-wheel controls show for the selected device when supported.
#[derive(Clone, Copy)]
struct ThumbwheelFacts {
    inverted: bool,
    native_inversion: bool,
    sensitivity: ThumbwheelSensitivity,
    general_sensitivity: ThumbwheelSensitivity,
    has_override: bool,
}

/// Where the device offers hi-res wheel control.
#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum HiresWheel {
    /// On the current link.
    Here,
    /// Only on another of its links.
    Elsewhere,
    /// Nowhere.
    #[default]
    Nowhere,
}

/// Scrolling card body: vertical inversion, resolution, smooth wheel, and — on
/// thumb-wheel-capable devices — horizontal inversion and sensitivity.
pub struct ScrollingPanel {
    thumbwheel_sensitivity: CommitSlider<ThumbwheelSensitivity>,
    #[expect(dead_code, reason = "held to keep the AppState subscription alive")]
    state_obs: Subscription,
}

impl ScrollingPanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let thumbwheel_sensitivity = CommitSlider::new(
            SliderRange::new(ThumbwheelSensitivity::MIN, ThumbwheelSensitivity::MAX),
            ThumbwheelSensitivity::DEFAULT,
            cx,
            |_, sensitivity, cx| {
                AppState::apply(cx, |state| {
                    state
                        .current_record()
                        .map(DeviceRecord::device_key)
                        .map_or_else(StateEvents::none, |key| {
                            state.commit_device_thumbwheel_sensitivity(&key, sensitivity)
                        })
                });
            },
        );
        let state_obs = AppState::repaint_on(cx, |event| {
            matches!(
                event,
                StateEvent::SettingsChanged | StateEvent::DeviceConfigChanged(_)
            )
        });
        Self {
            thumbwheel_sensitivity,
            state_obs,
        }
    }

    fn render_thumbwheel_section(
        &mut self,
        thumb: ThumbwheelFacts,
        pal: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        self.thumbwheel_sensitivity
            .sync(thumb.sensitivity, window, cx);
        let display = self.thumbwheel_sensitivity.shown(thumb.sensitivity);
        let thumb_inversion_desc = if thumb.native_inversion {
            tr!("pointer.horizontal_scroll_direction_description")
        } else {
            tr!("pointer.horizontal_scroll_direction_software_description")
        };
        let general_value = thumb.general_sensitivity.to_string();
        let scope_line = if thumb.has_override {
            h_flex()
                .debug_selector(|| "thumbwheel-sensitivity-scope".into())
                .gap_2()
                .items_center()
                .justify_between()
                .child(div().text_caption().text_color(pal.text_muted).child(tr!(
                    "pointer.thumbwheel_sensitivity_custom",
                    value => general_value
                )))
                .child(
                    div()
                        .debug_selector(|| "thumbwheel-sensitivity-use-general".into())
                        .child(
                            Button::new("thumbwheel-sensitivity-use-general")
                                .ghost()
                                .small()
                                .label(tr!("pointer.thumbwheel_sensitivity_use_general"))
                                .on_click(|_, _, cx| {
                                    AppState::apply(cx, |state| {
                                        let general = state.app_settings().thumbwheel_sensitivity;
                                        state
                                            .current_record()
                                            .map(DeviceRecord::device_key)
                                            .map_or_else(StateEvents::none, |key| {
                                                state.commit_device_thumbwheel_sensitivity(
                                                    &key, general,
                                                )
                                            })
                                    });
                                }),
                        ),
                )
                .into_any_element()
        } else {
            div()
                .debug_selector(|| "thumbwheel-sensitivity-scope".into())
                .text_caption()
                .text_color(pal.text_muted)
                .child(tr!(
                    "pointer.thumbwheel_sensitivity_follows_general",
                    value => general_value
                ))
                .into_any_element()
        };

        v_flex()
            .gap_4()
            .child(group_heading(tr!("pointer.thumb_wheel"), pal))
            .child(toggle_row(
                "invert-thumbwheel-row",
                pal,
                tr!("pointer.invert_horizontal_scroll"),
                thumb_inversion_desc,
                Toggle::new("invert-thumbwheel-toggle")
                    .selected(thumb.inverted)
                    .accessibility_label(tr!("pointer.invert_horizontal_scroll"))
                    .on_change(|inverted, _window, cx| {
                        AppState::apply(cx, |state| state.commit_invert_thumbwheel(*inverted));
                    }),
            ))
            .child(
                SliderRow::new(
                    tr!("pointer.thumb_wheel_sensitivity"),
                    Slider::new(self.thumbwheel_sensitivity.slider()).horizontal(),
                )
                .value(
                    display.to_string(),
                    [ThumbwheelSensitivity::MAX.to_string()],
                )
                .when(display == ThumbwheelSensitivity::DEFAULT, |row| {
                    row.marker(tr!("common.default"))
                })
                .description(tr!("pointer.thumbwheel_sensitivity_description"))
                .hint(scope_line),
            )
    }
}

impl Render for ScrollingPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = theme::palette(cx);
        let (facts, smooth_wheel, thumb) = AppState::try_read(cx).map_or_else(
            || (ScrollingFacts::default(), false, None),
            |state| {
                let facts = ScrollingFacts {
                    inverted: state.current_invert_scroll(),
                    inversion_supported: state.current_scroll_inversion_available(),
                    inversion_is_software: state.current_scroll_inversion_is_software(),
                    resolution: state.current_scroll_resolution(),
                    hires: if state.current_hires_wheel_supported() {
                        HiresWheel::Here
                    } else if state.hires_wheel_supported_on_another_link() {
                        HiresWheel::Elsewhere
                    } else {
                        HiresWheel::Nowhere
                    },
                };
                let smooth_wheel = state.current_smooth_wheel();
                let thumb = state.current_thumbwheel_supported().then(|| {
                    let general_sensitivity = state.app_settings().thumbwheel_sensitivity;
                    let sensitivity = state.current_record().map_or(general_sensitivity, |r| {
                        state.device_thumbwheel_sensitivity(&r.config_key)
                    });
                    ThumbwheelFacts {
                        inverted: state.current_invert_thumbwheel(),
                        native_inversion: state.current_thumbwheel_native_inversion(),
                        sensitivity,
                        general_sensitivity,
                        has_override: state.current_has_thumbwheel_sensitivity_override(),
                    }
                });
                (facts, smooth_wheel, thumb)
            },
        );

        let inversion_row = vertical_inversion_row(&facts, pal);
        let resolution_row = vertical_resolution_row(&facts, pal, cx);
        let smooth_row = smooth_wheel_row(pal, smooth_wheel, facts.hires);
        let thumbwheel_section =
            thumb.map(|thumb| self.render_thumbwheel_section(thumb, pal, window, cx));

        v_flex()
            .gap_4()
            .w_full()
            .child(inversion_row)
            .child(resolution_row)
            .child(smooth_row)
            .children(thumbwheel_section)
    }
}

fn vertical_inversion_row(facts: &ScrollingFacts, pal: Palette) -> impl IntoElement {
    let inversion_description =
        inversion_description(facts.inversion_supported, facts.inversion_is_software);
    h_flex()
        .justify_between()
        .items_center()
        .gap_4()
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .text_body()
                        .text_color(pal.text_primary)
                        .child(tr!("pointer.invert_scroll_direction")),
                )
                .child(
                    div()
                        .text_caption()
                        .text_color(pal.text_muted)
                        .child(inversion_description),
                ),
        )
        .child(
            Toggle::new("invert-scroll-toggle")
                .selected(facts.inverted)
                .disabled(!facts.inversion_supported)
                .accessibility_label(tr!("pointer.invert_scroll_direction"))
                .label((!facts.inversion_supported).then(|| tr!("common.unavailable")))
                .on_change(|inverted, _window, cx| {
                    AppState::apply(cx, |state| state.commit_invert_scroll(*inverted));
                }),
        )
}

fn vertical_resolution_row(
    facts: &ScrollingFacts,
    pal: Palette,
    cx: &gpui::App,
) -> impl IntoElement + use<> {
    let resolution_description = match facts.hires {
        HiresWheel::Here => match facts.resolution {
            None => tr!("pointer.wheel_resolution_device_default_description"),
            Some(ScrollResolution::Low) => {
                tr!("pointer.scrolls_once_per_physical_ratchet_step")
            }
            Some(ScrollResolution::High) => {
                tr!("pointer.high_resolution_scrolling_description")
            }
        },
        HiresWheel::Elsewhere => tr!("pointer.wheel_resolution_other_connection"),
        HiresWheel::Nowhere => tr!("pointer.wheel_resolution_unsupported"),
    };
    v_flex()
        .gap_2()
        .child(
            v_flex()
                .child(
                    div()
                        .text_body()
                        .text_color(pal.text_primary)
                        .child(tr!("pointer.wheel_resolution")),
                )
                .child(
                    div()
                        .text_caption()
                        .text_color(pal.text_muted)
                        .child(resolution_description),
                ),
        )
        .child(wheel_resolution_control(
            facts.resolution,
            facts.hires == HiresWheel::Here,
            cx,
        ))
}

fn group_heading(label: SharedString, pal: Palette) -> impl IntoElement {
    v_flex()
        .gap_3()
        .pt_1()
        .child(div().h(px(1.)).w_full().bg(pal.border))
        .child(div().text_body().text_color(pal.text_primary).child(label))
}

/// Explains the scrolling card's inversion toggle for the three cases a
/// device can be in — and the middle one has to say so: a device whose
/// firmware has no invert bit is reversed by OpenLogi's own capture layer,
/// which is a different guarantee from the device doing it itself.
fn inversion_description(supported: bool, is_software: bool) -> SharedString {
    match (supported, is_software) {
        (false, _) => tr!("pointer.scroll_inversion_unsupported"),
        (true, false) => tr!("pointer.scroll_direction_description"),
        (true, true) => tr!("pointer.scroll_direction_software_description"),
    }
}

/// The scrolling card's smooth-wheel switch. It follows the wheel-resolution
/// control's reasons for being unavailable, since both need `0x2121` on this
/// link. A smooth wheel that is already on stays switchable, so a setting made
/// on another link can always be turned off from here. With Glide on free
/// spin on, turning it off asks to turn both off.
fn smooth_wheel_row(pal: Palette, smooth_wheel: bool, hires: HiresWheel) -> impl IntoElement {
    let available = hires == HiresWheel::Here || smooth_wheel;
    toggle_row(
        "smooth-wheel-row",
        pal,
        tr!("pointer.smooth_wheel"),
        smooth_wheel_caption(hires),
        Toggle::new("smooth-wheel-toggle")
            .selected(smooth_wheel)
            .disabled(!available)
            .label((!available).then(|| tr!("common.unavailable")))
            .on_change(|enabled, window, cx| {
                let gliding = AppState::try_read(cx)
                    .is_some_and(|state| state.current_momentum_scrolling().enabled);
                if !*enabled && gliding {
                    confirm_turning_off_with_smooth_wheel(window, cx);
                } else {
                    AppState::apply(cx, |state| state.commit_smooth_wheel(*enabled));
                }
            }),
    )
}

/// The smooth-wheel row's caption: what the switch does when this link has
/// `0x2121`, otherwise why it can't be turned on here.
fn smooth_wheel_caption(hires: HiresWheel) -> SharedString {
    match hires {
        HiresWheel::Here => tr!("pointer.smooth_wheel_description"),
        HiresWheel::Elsewhere => tr!("pointer.smooth_wheel_other_connection"),
        HiresWheel::Nowhere => tr!("pointer.smooth_wheel_unsupported"),
    }
}

fn wheel_resolution_control(
    selected: Option<ScrollResolution>,
    enabled: bool,
    cx: &gpui::App,
) -> impl IntoElement + use<> {
    let values = [
        None,
        Some(ScrollResolution::Low),
        Some(ScrollResolution::High),
    ];
    ButtonGroup::new("wheel-resolution")
        .w_full()
        .outline()
        .disabled(!enabled)
        .child(
            Button::new("wheel-resolution-default")
                .flex_1()
                .label(tr!("pointer.device_default"))
                .selected(selected.is_none())
                .selected_segment(enabled && selected.is_none(), cx),
        )
        .child(
            Button::new("wheel-resolution-low")
                .flex_1()
                .label(tr!("pointer.standard"))
                .selected(selected == Some(ScrollResolution::Low))
                .selected_segment(enabled && selected == Some(ScrollResolution::Low), cx),
        )
        .child(
            Button::new("wheel-resolution-high")
                .flex_1()
                .label(tr!("pointer.high_resolution"))
                .selected(selected == Some(ScrollResolution::High))
                .selected_segment(enabled && selected == Some(ScrollResolution::High), cx),
        )
        .on_click(move |indices, _window, cx| {
            let Some(value) = indices.first().and_then(|index| values.get(*index)) else {
                return;
            };
            AppState::apply(cx, |state| state.commit_scroll_resolution(*value));
        })
}

#[cfg(test)]
mod tests {
    use gpui::{
        AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, Modifiers,
        ParentElement as _, Render, ScrollDelta, ScrollEvent, StatefulInteractiveElement as _,
        Styled as _, TestAppContext, VisualTestContext, Window, div, point, px, size,
    };
    use gpui_kit::component::{Root, WindowExt};
    use openlogi_core::config::{Config, MomentumScrolling, ThumbwheelSensitivity, UiScale};
    use openlogi_core::device_order::PhysicalDeviceKey;

    use super::{HiresWheel, ScrollingPanel, smooth_wheel_caption, smooth_wheel_row};
    use crate::services::assets::AssetResolver;
    use crate::services::i18n::LOCALE_LOCK;
    use crate::state::tests::{KNOWN_MOUSE_KEY, direct_inventory};
    use crate::state::{AppState, Sources};
    use crate::ui::theme;

    /// Hosts the smooth-wheel row at a card-like width for a device whose
    /// hi-res wheel sits where `hires` says.
    struct SmoothWheelRowHost {
        hires: HiresWheel,
    }

    impl Render for SmoothWheelRowHost {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let smooth_wheel = AppState::try_read(cx).is_some_and(AppState::current_smooth_wheel);
            div().w(px(360.)).child(smooth_wheel_row(
                theme::palette(cx),
                smooth_wheel,
                self.hires,
            ))
        }
    }

    fn smooth_wheel_row_view(
        cx: &mut TestAppContext,
        hires: HiresWheel,
        link_hires: bool,
        config: Config,
    ) -> &mut VisualTestContext {
        cx.update(gpui_kit::init);
        cx.update(|cx| {
            let resolver = AssetResolver::new();
            let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
            let mut inventory = direct_inventory([0xa3, 0x93, 0xca, 0xe0]);
            inventory.paired[0]
                .capabilities
                .as_mut()
                .expect("the fixture mouse has capabilities")
                .hires_wheel = link_hires;
            let state = cx.new(|_| {
                AppState::new(Sources {
                    inventories: &[inventory],
                    ..Sources::in_memory(config, &resolver, commands)
                })
            });
            AppState::set_global(state, cx);
        });
        let (_view, cx) = cx.add_window_view(move |window, cx| {
            let host = cx.new(|_| SmoothWheelRowHost { hires });
            gpui_kit::component::Root::new(host, window, cx)
        });
        cx.simulate_resize(size(px(800.), px(600.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx
    }

    fn click_switch(cx: &mut VisualTestContext) {
        let bounds = cx
            .debug_bounds("smooth-wheel-row-control")
            .expect("the row renders its switch");
        cx.simulate_click(bounds.center(), Modifiers::default());
        cx.update(|window, cx| window.draw(cx).clear(cx));
    }

    fn smooth_wheel_on(cx: &mut VisualTestContext) -> bool {
        cx.update(|_, cx| {
            AppState::try_read(cx)
                .expect("state is installed")
                .current_smooth_wheel()
        })
    }

    #[gpui::test]
    fn the_smooth_wheel_switch_turns_the_setting_on_and_off(cx: &mut TestAppContext) {
        let _locale = LOCALE_LOCK.lock().unwrap();
        rust_i18n::set_locale("el");
        let cx = smooth_wheel_row_view(cx, HiresWheel::Here, true, Config::ephemeral());
        let row = cx
            .debug_bounds("smooth-wheel-row")
            .expect("the row renders");
        let switch = cx
            .debug_bounds("smooth-wheel-row-control")
            .expect("the row renders its switch");
        assert!(row.size.width <= px(360.), "row {row:?} must fit its host");
        assert!(
            switch.left() >= row.left() && switch.right() <= row.right(),
            "switch {switch:?} must sit inside its row {row:?}"
        );
        assert!(!smooth_wheel_on(cx));
        click_switch(cx);
        assert!(smooth_wheel_on(cx));
        click_switch(cx);
        assert!(!smooth_wheel_on(cx));
    }

    #[gpui::test]
    fn an_unavailable_smooth_wheel_switch_changes_nothing(cx: &mut TestAppContext) {
        let _locale = LOCALE_LOCK.lock().unwrap();
        rust_i18n::set_locale("en");
        let cx = smooth_wheel_row_view(cx, HiresWheel::Nowhere, true, Config::ephemeral());
        click_switch(cx);
        assert!(!smooth_wheel_on(cx));
    }

    #[gpui::test]
    fn a_switch_whose_wheel_is_on_another_link_changes_nothing(cx: &mut TestAppContext) {
        let _locale = LOCALE_LOCK.lock().unwrap();
        rust_i18n::set_locale("en");
        let cx = smooth_wheel_row_view(cx, HiresWheel::Elsewhere, true, Config::ephemeral());
        click_switch(cx);
        assert!(!smooth_wheel_on(cx));
    }

    #[gpui::test]
    fn a_smooth_wheel_set_on_another_link_can_be_turned_off_here(cx: &mut TestAppContext) {
        let _locale = LOCALE_LOCK.lock().unwrap();
        rust_i18n::set_locale("en");
        let mut config = Config::ephemeral();
        config.set_smooth_wheel(KNOWN_MOUSE_KEY, true);
        let cx = smooth_wheel_row_view(cx, HiresWheel::Elsewhere, false, config);
        assert!(smooth_wheel_on(cx));
        click_switch(cx);
        assert!(!smooth_wheel_on(cx));
    }

    #[gpui::test]
    fn turning_off_the_smooth_wheel_under_the_glide_asks_first(cx: &mut TestAppContext) {
        let _locale = LOCALE_LOCK.lock().unwrap();
        rust_i18n::set_locale("en");
        let mut config = Config::ephemeral();
        config.set_smooth_wheel(KNOWN_MOUSE_KEY, true);
        config.set_device_momentum_scrolling(
            KNOWN_MOUSE_KEY,
            Some(MomentumScrolling {
                enabled: true,
                ..MomentumScrolling::default()
            }),
        );
        let cx = smooth_wheel_row_view(cx, HiresWheel::Here, true, config);
        let gliding = |cx: &mut VisualTestContext| {
            cx.update(|_, cx| {
                AppState::try_read(cx)
                    .expect("state is installed")
                    .current_momentum_scrolling()
                    .enabled
            })
        };

        click_switch(cx);
        assert!(cx.update(WindowExt::has_active_dialog), "it asks");
        assert!(smooth_wheel_on(cx) && gliding(cx), "asked, not changed");
    }

    #[test]
    fn the_smooth_wheel_caption_says_why_it_cannot_be_turned_on() {
        let _locale = LOCALE_LOCK.lock().unwrap();
        rust_i18n::set_locale("en");
        assert_eq!(
            smooth_wheel_caption(HiresWheel::Here),
            tr!("pointer.smooth_wheel_description")
        );
        assert_eq!(
            smooth_wheel_caption(HiresWheel::Elsewhere),
            tr!("pointer.smooth_wheel_other_connection")
        );
        assert_eq!(
            smooth_wheel_caption(HiresWheel::Nowhere),
            tr!("pointer.smooth_wheel_unsupported")
        );
    }

    struct ScrollablePointerHost {
        panel: Entity<ScrollingPanel>,
    }

    impl Render for ScrollablePointerHost {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .id("scrolling-test-body")
                .debug_selector(|| "scrolling-test-body".into())
                .size_full()
                .overflow_y_scroll()
                .p_6()
                // Preceding card space mirroring the Pointer tab at minimum width (2 cards above Scrolling).
                .child(div().w(px(360.)).h(px(460.)))
                .child(div().w(px(360.)).child(self.panel.clone()))
        }
    }

    fn mount_scrolling_panel(
        cx: &mut TestAppContext,
        thumbwheel: bool,
        thumbwheel_inversion: bool,
        online: bool,
        scale: UiScale,
        config: Config,
    ) -> &mut VisualTestContext {
        cx.update(gpui_kit::init);
        cx.update(|cx| {
            let resolver = AssetResolver::new();
            let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
            let mut inventory = direct_inventory([0xa3, 0x93, 0xca, 0xe0]);
            inventory.paired[0].online = online;
            let caps = inventory.paired[0]
                .capabilities
                .as_mut()
                .expect("fixture mouse has capabilities");
            caps.thumbwheel = thumbwheel;
            caps.thumbwheel_inversion = thumbwheel_inversion;
            let state = cx.new(|_| {
                let mut state = AppState::new(Sources {
                    inventories: &[inventory],
                    ..Sources::in_memory(config, &resolver, commands)
                });
                let _ = state.select_device(0);
                state
            });
            AppState::set_global(state, cx);
        });
        let (_view, cx) = cx.add_window_view(move |window, cx| {
            theme::apply_scale(window, scale);
            let panel = cx.new(ScrollingPanel::new);
            let host = cx.new(|_| ScrollablePointerHost { panel });
            Root::new(host, window, cx)
        });
        cx.simulate_resize(size(px(720.), px(680.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx
    }

    fn scroll_scrolling_host_to_bottom(cx: &mut VisualTestContext) {
        for _ in 0..2 {
            let body = cx
                .debug_bounds("scrolling-test-body")
                .expect("scrollable host renders");
            cx.simulate_event(ScrollEvent {
                position: point(body.left() + px(8.), px(300.)),
                delta: ScrollDelta::Pixels(point(px(0.), px(-4000.))),
                ..Default::default()
            });
            cx.update(|window, cx| window.draw(cx).clear(cx));
        }
    }

    fn assert_thumbwheel_controls_active(cx: &mut TestAppContext, online: bool) {
        let min_window_h = px(680.);
        let mut config = Config::ephemeral();
        config.app_settings.ui_scale = UiScale::ExtraLarge;
        if !online {
            config.adopt_route(
                &PhysicalDeviceKey::parse(KNOWN_MOUSE_KEY).expect("valid physical key"),
                "direct:046d:b023",
                None,
            );
        }
        config.set_device_thumbwheel_sensitivity(
            KNOWN_MOUSE_KEY,
            Some(ThumbwheelSensitivity::try_new(if online { 20 } else { 22 }).unwrap()),
        );
        let visual = mount_scrolling_panel(cx, true, true, online, UiScale::ExtraLarge, config);
        assert!(visual.update(|_, cx| {
            AppState::try_read(cx)
                .unwrap()
                .current_record()
                .is_some_and(|r| r.is_online() == online && r.config_key == KNOWN_MOUSE_KEY)
        }));
        scroll_scrolling_host_to_bottom(visual);
        let scope = visual
            .debug_bounds("thumbwheel-sensitivity-scope")
            .expect("thumbwheel scope hint renders");
        assert!(
            scope.top() >= px(0.) && scope.bottom() <= min_window_h + px(1.),
            "last thumbwheel control must scroll into MIN_WINDOW at 125% scale: {scope:?}"
        );

        let toggle = visual
            .debug_bounds("invert-thumbwheel-row-control")
            .expect("invert thumbwheel toggle renders");
        assert!(
            !visual.update(|_, cx| AppState::try_read(cx).unwrap().current_invert_thumbwheel())
        );
        visual.simulate_click(toggle.center(), Modifiers::default());
        visual.update(|window, cx| window.draw(cx).clear(cx));
        assert!(visual.update(|_, cx| AppState::try_read(cx).unwrap().current_invert_thumbwheel()));
        visual.simulate_click(toggle.center(), Modifiers::default());
        visual.update(|window, cx| window.draw(cx).clear(cx));
        assert!(
            !visual.update(|_, cx| AppState::try_read(cx).unwrap().current_invert_thumbwheel())
        );

        let reset = visual
            .debug_bounds("thumbwheel-sensitivity-use-general")
            .expect("reset button renders when overridden");
        visual.simulate_click(reset.center(), Modifiers::default());
        visual.update(|window, cx| window.draw(cx).clear(cx));
        assert!(!visual.update(|_, cx| {
            AppState::try_read(cx)
                .unwrap()
                .current_has_thumbwheel_sensitivity_override()
        }));
        assert_eq!(
            visual.update(|_, cx| {
                AppState::try_read(cx)
                    .unwrap()
                    .device_thumbwheel_sensitivity(KNOWN_MOUSE_KEY)
            }),
            ThumbwheelSensitivity::DEFAULT
        );
        visual.update(|window, _| window.remove_window());
    }

    #[gpui::test]
    fn scrolling_panel_thumbwheel_controls(cx: &mut TestAppContext) {
        let _locale = LOCALE_LOCK.lock().unwrap();
        rust_i18n::set_locale("en");

        // 1. Supported online mouse: toggle inversion, reset sensitivity, reach last control at MIN_WINDOW + 125%.
        assert_thumbwheel_controls_active(cx, true);

        // 2. Unsupported mouse: thumb-wheel section is hidden.
        let mut unsupported_cfg = Config::ephemeral();
        unsupported_cfg.app_settings.ui_scale = UiScale::ExtraLarge;
        let visual =
            mount_scrolling_panel(cx, false, false, true, UiScale::ExtraLarge, unsupported_cfg);
        assert!(visual.debug_bounds("invert-thumbwheel-row").is_none());
        assert!(
            visual
                .debug_bounds("thumbwheel-sensitivity-scope")
                .is_none()
        );
        visual.update(|window, _| window.remove_window());

        // 3. Offline mouse with cached thumb-wheel capability: controls stay available and writable.
        assert_thumbwheel_controls_active(cx, false);
    }
}
