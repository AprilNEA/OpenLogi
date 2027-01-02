//! Debug-only gallery for reviewing shared controls without app runtime state.

use super::theme::FocusRingStyle as _;
use gpui::{
    App, AppContext as _, Context, InteractiveElement, IntoElement, ParentElement, Render, Role,
    SharedString, Size, StatefulInteractiveElement as _, Styled, Window, WindowOptions, div,
    prelude::FluentBuilder as _, px, rems,
};
use gpui_kit::base::Button as BaseButton;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Root, Selectable as _, Sizable as _, Theme,
    ThemeMode, ThemeRegistry,
    button::{Button, ButtonGroup, ButtonVariants as _},
    h_flex,
    scroll::ScrollableElement as _,
    slider::Slider,
    v_flex,
};
use openlogi_core::brand::APP_ID;
use openlogi_core::config::UiScale;
use openlogi_core::device::{BatteryInfo, BatteryLevel, BatteryStatus};

use super::battery::BatteryIndicator;
use super::carousel::Carousel;
use super::choice_card::ChoiceCard;
use super::commit_slider::{CommitSlider, SliderRange};
use super::components::{
    Confirmation, MenuRow, PanelCard, Pill, PresetChip, ProfileTab, Toggle, divided_rows,
    list_fade, stacked_row, toggle_row,
};
use super::slider_row::{SliderRow, disabled_track};
use super::status::{retry_line, status_line};
use super::theme::{
    self, ContentWidth, OPENLOGI_DARK, OPENLOGI_LIGHT, Palette, PressableStyle as _,
    SelectableStyle as _, Typography as _,
};

const TITLE: &str = "OpenLogi Component Gallery";

pub(crate) fn run() {
    let app = gpui_kit::application().with_assets(crate::app_assets::AppAssets);
    app.run(|cx| {
        gpui_kit::init(cx);
        theme::register_builtin_themes(cx);
        install_openlogi_themes(cx);

        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        let fit = crate::windows::WindowFit::on_primary_display(
            Size::new(px(1100.), px(800.)),
            Size::new(px(760.), px(600.)),
            cx,
        );
        let options = WindowOptions {
            app_id: Some(APP_ID.into()),
            titlebar: Some(crate::windows::titlebar_options(TITLE)),
            ..WindowOptions::from(fit)
        };
        let opened = cx.open_window(options, |window, cx| {
            theme::apply_scale(window, UiScale::Normal);
            let view = cx.new(ComponentGallery::new);
            cx.new(|cx| Root::new(view, window, cx).bg(cx.theme().background))
        });

        cx.spawn(async move |cx| {
            let opened = opened.await;
            cx.update(|cx| match opened {
                Ok(handle) => {
                    let _ = handle.update(cx, |_, window, _| window.activate_window());
                    cx.activate(true);
                }
                Err(error) => {
                    tracing::error!(%error, "could not open component gallery");
                    cx.quit();
                }
            });
        })
        .detach();
    });
}

fn install_openlogi_themes(cx: &mut App) {
    let (light, dark) = {
        let registry = ThemeRegistry::global(cx);
        (
            registry.themes().get(OPENLOGI_LIGHT).cloned(),
            registry.themes().get(OPENLOGI_DARK).cloned(),
        )
    };
    let active = Theme::global_mut(cx);
    if let Some(light) = light {
        active.light_theme = light;
    }
    if let Some(dark) = dark {
        active.dark_theme = dark;
    }
    Theme::change(ThemeMode::Light, None, cx);
}

struct ComponentGallery {
    mode: ThemeMode,
    scale: UiScale,
    choice_selected: usize,
    toggle_selected: bool,
    segment_selected: usize,
    menu_selected: usize,
    profile_selected: usize,
    preset_selected: bool,
    pill_selected: usize,
    carousel_selected: usize,
    slider: CommitSlider<u8>,
    slider_committed: u8,
    row_slider: CommitSlider<u8>,
    row_committed: u8,
    compact_slider: CommitSlider<u8>,
    entry_slider: CommitSlider<u8>,
    entry_auto: bool,
}

const ROW_DEFAULT: u8 = 14;

impl ComponentGallery {
    fn new(cx: &mut Context<Self>) -> Self {
        // The first translated text loads every locale catalog, in one very
        // large stack frame. During layout the stack has no room for it.
        let _ = rust_i18n::available_locales!();
        let slider_committed = 40;
        let slider = CommitSlider::new(
            SliderRange::new(0, 100),
            slider_committed,
            cx,
            |this: &mut Self, value, _| this.slider_committed = value,
        );
        let row_slider = CommitSlider::new(
            SliderRange::new(1, 100),
            ROW_DEFAULT,
            cx,
            |this: &mut Self, value, _| this.row_committed = value,
        );
        let compact_slider = CommitSlider::new(SliderRange::new(1, 20), 10, cx, |_, _, _| {});
        // A release takes the value over from Auto, as on the camera page.
        let entry_slider = CommitSlider::new(
            SliderRange::new(0, 255),
            128,
            cx,
            |this: &mut Self, _, _| this.entry_auto = false,
        );
        Self {
            mode: ThemeMode::Light,
            scale: UiScale::Normal,
            choice_selected: 0,
            toggle_selected: true,
            segment_selected: 1,
            menu_selected: 0,
            profile_selected: 1,
            preset_selected: true,
            pill_selected: 1,
            carousel_selected: 1,
            slider,
            slider_committed,
            row_slider,
            row_committed: ROW_DEFAULT,
            compact_slider,
            entry_slider,
            entry_auto: true,
        }
    }

    fn toolbar(&self, pal: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let mode = self.mode;
        let scale = self.scale;
        h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .flex_wrap()
            .gap_4()
            .px_5()
            .py_3()
            .border_b_1()
            .border_color(pal.border)
            .child(
                v_flex()
                    .gap_0p5()
                    .child(div().text_heading().child(TITLE))
                    .child(
                        div()
                            .text_caption()
                            .text_color(pal.text_muted)
                            .child("Debug-only · no config, IPC, or hardware"),
                    ),
            )
            .child(
                h_flex()
                    .items_center()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        Button::new("gallery-mode-light")
                            .outline()
                            .label("Light")
                            .selected(mode == ThemeMode::Light)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.mode = ThemeMode::Light;
                                Theme::change(ThemeMode::Light, Some(window), cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("gallery-mode-dark")
                            .outline()
                            .label("Dark")
                            .selected(mode == ThemeMode::Dark)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.mode = ThemeMode::Dark;
                                Theme::change(ThemeMode::Dark, Some(window), cx);
                                cx.notify();
                            })),
                    )
                    .children(UiScale::ALL.map(|candidate| {
                        Button::new(("gallery-scale", u32::from(candidate.percent())))
                            .outline()
                            .label(format!("{}%", candidate.percent()))
                            .selected(scale == candidate)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.scale = candidate;
                                theme::apply_scale(window, candidate);
                                cx.notify();
                            }))
                    })),
            )
    }

    fn controls(&self, pal: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .w_full()
            .items_start()
            .flex_wrap()
            .gap_4()
            .child(self.choice_panel(pal, cx))
            .child(self.toggle_panel(pal, cx))
            .child(gallery_panel(
                "Confirmation",
                IconName::Settings,
                h_flex()
                    .gap_2()
                    .child(Button::new("gallery-confirm").label("Confirm").on_click(
                        |_, window, cx| {
                            Confirmation::new(|| {
                                (
                                    "Apply this change?".into(),
                                    "This example does not change settings.".into(),
                                    "Apply".into(),
                                )
                            })
                            .open(window, cx, |_, _| {});
                        },
                    ))
                    .child(
                        Button::new("gallery-confirm-danger")
                            .label("Delete")
                            .on_click(|_, window, cx| {
                                Confirmation::new(|| {
                                    (
                                        "Delete this example?".into(),
                                        "This example does not delete anything.".into(),
                                        "Delete".into(),
                                    )
                                })
                                .danger()
                                .open(window, cx, |_, _| {});
                            }),
                    ),
                pal,
            ))
            .child(self.menu_panel(pal, cx))
            .child(gallery_panel(
                "List fade",
                IconName::LayoutDashboard,
                div()
                    .relative()
                    .h_16()
                    .overflow_hidden()
                    .child(v_flex().children((0..5).map(|_| div().child("List row"))))
                    .child(list_fade(pal)),
                pal,
            ))
            .child(self.profile_panel(pal, cx))
            .child(self.preset_panel(pal, cx))
            .child(self.pill_panel(pal, cx))
            .child(self.slider_panel(pal))
            .child(self.slider_row_panel(pal, cx))
            .child(Self::battery_panel(pal))
            .child(Self::divided_rows_panel(pal))
            .child(gallery_panel(
                "Status and retry",
                IconName::Settings,
                v_flex()
                    .gap_2()
                    .child(status_line("Reading…", pal))
                    .child(retry_line("gallery-retry", "Retry", |_| {}))
                    .child(
                        retry_line("gallery-retry-disabled", "Retry (offline)", |_| {})
                            .disabled(true),
                    ),
                pal,
            ))
    }

    fn choice_panel(&self, pal: Palette, cx: &mut Context<Self>) -> gpui::Div {
        gallery_panel(
            "ChoiceCard",
            IconName::LayoutDashboard,
            v_flex()
                .gap_2()
                .child(
                    choice_card(
                        "gallery-choice-active",
                        "Primary choice",
                        self.choice_selected == 0,
                        pal,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.choice_selected = 0;
                        cx.notify();
                    })),
                )
                .child(
                    choice_card(
                        "gallery-choice-secondary",
                        "Secondary choice",
                        self.choice_selected == 1,
                        pal,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.choice_selected = 1;
                        cx.notify();
                    })),
                )
                .child(
                    choice_card("gallery-choice-disabled", "Disabled choice", false, pal)
                        .disabled(true),
                ),
            pal,
        )
    }

    fn toggle_panel(&self, pal: Palette, cx: &mut Context<Self>) -> gpui::Div {
        gallery_panel(
            "Toggle",
            IconName::Settings,
            v_flex()
                .gap_3()
                .child(
                    Toggle::new("gallery-toggle")
                        .selected(self.toggle_selected)
                        .accessibility_label("Toggle")
                        .on_change(cx.listener(|this, selected: &bool, _, cx| {
                            this.toggle_selected = *selected;
                            cx.notify();
                        })),
                )
                .child(
                    Toggle::new("gallery-toggle-disabled")
                        .selected(true)
                        .accessibility_label("Disabled toggle")
                        .label(Some(SharedString::from("Unavailable")))
                        .disabled(true),
                )
                .child(toggle_row(
                    "gallery-toggle-row",
                    pal,
                    SharedString::from("Setting"),
                    SharedString::from(
                        "The caption under the title says what the setting changes and wraps \
                         instead of pushing the toggle out.",
                    ),
                    Toggle::new("gallery-toggle-row-control")
                        .selected(self.toggle_selected)
                        .on_change(cx.listener(|this, selected: &bool, _, cx| {
                            this.toggle_selected = *selected;
                            cx.notify();
                        })),
                ))
                .child(toggle_row(
                    "gallery-toggle-row-captionless",
                    pal,
                    SharedString::from("Setting without a caption"),
                    None,
                    Toggle::new("gallery-toggle-row-captionless-control")
                        .selected(self.toggle_selected)
                        .on_change(cx.listener(|this, selected: &bool, _, cx| {
                            this.toggle_selected = *selected;
                            cx.notify();
                        })),
                ))
                .child(stacked_row(
                    "gallery-stacked-row",
                    pal,
                    SharedString::from("Stacked setting"),
                    SharedString::from(
                        "A control too wide to share a narrow column with this caption sits \
                         under it at the leading edge.",
                    ),
                    ButtonGroup::new("gallery-stacked-row-segment")
                        .outline()
                        .children(["Small", "Medium", "Large"].into_iter().enumerate().map(
                            |(index, label)| {
                                let selected = self.segment_selected == index;
                                Button::new(("gallery-stacked-row-segment", index))
                                    .label(label)
                                    .selected(selected)
                                    .selected_segment(selected, cx)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.segment_selected = index;
                                        cx.notify();
                                    }))
                            },
                        )),
                )),
            pal,
        )
    }

    fn menu_panel(&self, pal: Palette, cx: &mut Context<Self>) -> gpui::Div {
        gallery_panel(
            "MenuRow",
            IconName::Menu,
            v_flex()
                .gap_1()
                .child(
                    MenuRow::choice(
                        "gallery-menu-primary",
                        Icon::empty().path("action-icons/mouse.svg"),
                        "Primary action",
                    )
                    .role(Role::MenuItem)
                    .aria_label("Primary action")
                    .selected(self.menu_selected == 0)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.menu_selected = 0;
                        cx.notify();
                    })),
                )
                .child(
                    MenuRow::choice(
                        "gallery-menu-secondary",
                        Icon::empty().path("action-icons/keyboard.svg"),
                        "Secondary action",
                    )
                    .role(Role::MenuItem)
                    .aria_label("Secondary action")
                    .selected(self.menu_selected == 1)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.menu_selected = 1;
                        cx.notify();
                    })),
                ),
            pal,
        )
    }

    fn profile_panel(&self, pal: Palette, cx: &mut Context<Self>) -> gpui::Div {
        gallery_panel(
            "ProfileTab",
            IconName::Eye,
            h_flex()
                .gap_1()
                .child(
                    ProfileTab::new("gallery-profile-default", "Default")
                        .selected(self.profile_selected == 0)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.profile_selected = 0;
                            cx.notify();
                        })),
                )
                .child(
                    ProfileTab::new("gallery-profile-custom", "Custom")
                        .leading(Icon::new(IconName::File).size_3())
                        .selected(self.profile_selected == 1)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.profile_selected = 1;
                            cx.notify();
                        }))
                        .on_delete("gallery-profile-delete", |_, _, _| {}),
                ),
            pal,
        )
    }

    fn preset_panel(&self, pal: Palette, cx: &mut Context<Self>) -> gpui::Div {
        gallery_panel(
            "PresetChip",
            IconName::Cpu,
            PresetChip::new("gallery-preset")
                .selected(self.preset_selected)
                .child(
                    Button::new("gallery-preset-apply")
                        .ghost()
                        .xsmall()
                        .label("800 DPI")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.preset_selected = !this.preset_selected;
                            cx.notify();
                        })),
                )
                .child(
                    BaseButton::new("gallery-preset-remove")
                        .accessibility_label("Remove preset")
                        .px_1()
                        .text_color(pal.text_muted)
                        .child(Icon::new(IconName::Close).size_3()),
                ),
            pal,
        )
    }

    fn pill_panel(&self, pal: Palette, cx: &mut Context<Self>) -> gpui::Div {
        const STEPS: [&str; 3] = ["5 s", "10 s", "30 s"];
        gallery_panel(
            "Pill",
            IconName::Sun,
            v_flex()
                .gap_2()
                .child(
                    h_flex()
                        .gap_2()
                        .flex_wrap()
                        .children(STEPS.into_iter().enumerate().map(|(index, label)| {
                            Pill::new(("gallery-pill", index), label)
                                .selected(self.pill_selected == index)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.pill_selected = index;
                                    cx.notify();
                                }))
                        })),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .flex_wrap()
                        .children(STEPS.into_iter().enumerate().map(|(index, label)| {
                            Pill::new(("gallery-pill-disabled", index), label)
                                .selected(self.pill_selected == index)
                                .disabled(true)
                        })),
                ),
            pal,
        )
    }

    fn slider_panel(&self, pal: Palette) -> gpui::Div {
        gallery_panel(
            "CommitSlider",
            IconName::Sun,
            v_flex()
                .gap_2()
                .child(Slider::new(self.slider.slider()).horizontal())
                .child(
                    div()
                        .text_caption()
                        .text_color(pal.text_muted)
                        .child(format!(
                            "Showing {} · committed {}",
                            self.slider.shown(self.slider_committed),
                            self.slider_committed
                        )),
                ),
            pal,
        )
    }

    fn slider_row_panel(&self, pal: Palette, cx: &mut Context<Self>) -> gpui::Div {
        let shown = self.row_slider.shown(self.row_committed);
        gallery_panel(
            "SliderRow",
            IconName::Settings,
            v_flex()
                .gap_4()
                .child(
                    SliderRow::new(
                        "Sensitivity",
                        Slider::new(self.row_slider.slider()).horizontal(),
                    )
                    .value(shown.to_string(), ["100"])
                    .when(shown == ROW_DEFAULT, |row| row.marker("Default"))
                    .description(
                        "The value column keeps the width of the widest value, so dragging \
                         moves neither the number nor the label.",
                    )
                    .hint(format!("1–100 · committed {}", self.row_committed)),
                )
                .child(
                    SliderRow::new("Scrolling force", disabled_track(pal))
                        .value("50%", ["100%"])
                        .description("Applies in ratchet mode only.")
                        .disabled(true),
                )
                .child(self.entry_row(pal, cx))
                .child(
                    SliderRow::new(
                        "Compact, for Settings",
                        Slider::new(self.compact_slider.slider()).horizontal(),
                    )
                    .value(self.compact_slider.value(cx).to_string(), ["20"])
                    .description(
                        "The type step of the kit's SettingItem, so a row in a SettingGroup \
                         matches the switches beside it.",
                    )
                    .compact(),
                ),
            pal,
        )
    }

    fn entry_row(&self, pal: Palette, cx: &mut Context<Self>) -> SliderRow {
        let auto = self.entry_auto;
        SliderRow::new(
            "Value readout",
            div()
                .w_full()
                .when(auto, |track| track.opacity(0.55))
                .child(Slider::new(self.entry_slider.slider()).horizontal()),
        )
        .value(self.entry_slider.value(cx).to_string(), ["0", "255"])
        .marker(
            BaseButton::new("gallery-row-auto")
                .role(Role::CheckBox)
                .selected(auto)
                .accessibility_label("Auto")
                .px_1p5()
                .py_0p5()
                .rounded_full()
                .bg(pal.control)
                .selected_border(auto, pal)
                .selected_fill(auto)
                .text_caption()
                .text_color(if auto {
                    pal.text_primary
                } else {
                    pal.text_muted
                })
                .pressable_fill(auto, pal)
                .focus_visible(move |style| style.focus_ring(pal))
                .child("Auto")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.entry_auto = !this.entry_auto;
                    cx.notify();
                })),
        )
        .description("The readout holds its width; Auto mutes it until the thumb moves.")
        .hint(format!("0–255 · {}", if auto { "auto" } else { "manual" }))
        .disabled(auto)
    }

    fn divided_rows_panel(pal: Palette) -> gpui::Div {
        gallery_panel(
            "divided_rows",
            IconName::Menu,
            divided_rows(
                ["First row", "Second row", "Third row"]
                    .map(|label| div().text_body().child(label)),
                pal,
            ),
            pal,
        )
    }

    fn battery_panel(pal: Palette) -> gpui::Div {
        let battery = |percentage, level, status| BatteryInfo {
            percentage,
            level,
            status,
        };
        gallery_panel(
            "BatteryIndicator",
            IconName::Battery,
            v_flex()
                .gap_3()
                .child(BatteryIndicator::status(
                    &battery(Some(78), BatteryLevel::Good, BatteryStatus::Discharging),
                    true,
                ))
                .child(BatteryIndicator::status(
                    &battery(Some(100), BatteryLevel::Full, BatteryStatus::Full),
                    true,
                ))
                .child(BatteryIndicator::status(
                    &battery(Some(42), BatteryLevel::Good, BatteryStatus::Charging),
                    true,
                ))
                .child(BatteryIndicator::status(
                    &battery(Some(0), BatteryLevel::Unknown, BatteryStatus::Charging),
                    true,
                ))
                .child(BatteryIndicator::status(
                    &battery(Some(14), BatteryLevel::Low, BatteryStatus::Discharging),
                    false,
                ))
                .child(BatteryIndicator::status(
                    &battery(None, BatteryLevel::Good, BatteryStatus::Discharging),
                    true,
                ))
                .child(BatteryIndicator::status(
                    &battery(Some(35), BatteryLevel::Unknown, BatteryStatus::Error),
                    true,
                )),
            pal,
        )
    }

    fn carousel(&self, pal: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = self.carousel_selected;
        let view = cx.entity();
        div().w_full().child(PanelCard::new(
            "Carousel",
            Icon::new(IconName::GalleryVerticalEnd).text_color(pal.text_muted),
            // Enough cards to overflow, so the faded edge shows on the panel.
            div().w_full().child(
                Carousel::new("gallery-carousel", rems(12.))
                    .len(6)
                    .selected(selected)
                    .surface(pal.panel)
                    .render_item(move |index, selected, _, cx| {
                        let pal = theme::palette(cx);
                        let view = view.clone();
                        ChoiceCard::new(
                            ("gallery-carousel-card", index),
                            format!("Card {}", index + 1),
                        )
                        .selected(selected)
                        .size_full()
                        .p_3()
                        .rounded(pal.card_radius)
                        .border_1()
                        .border_color(if selected {
                            theme::accent()
                        } else {
                            pal.border
                        })
                        .bg(pal.control)
                        .items_center()
                        .justify_center()
                        .text_body()
                        .child(format!("Card {}", index + 1))
                        .on_click(move |_, _, cx| {
                            view.update(cx, |this, cx| {
                                this.carousel_selected = index;
                                cx.notify();
                            });
                        })
                        .into_any_element()
                    })
                    .on_select(cx.listener(|this, index: &usize, _, cx| {
                        this.carousel_selected = *index;
                        cx.notify();
                    })),
            ),
        ))
    }
}

impl Render for ComponentGallery {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        theme::apply_scale(window, self.scale);
        let pal = theme::palette(cx);
        v_flex()
            .size_full()
            .bg(pal.page)
            .text_color(pal.text_primary)
            .child(crate::windows::aux_title_bar(TITLE, cx))
            .child(self.toolbar(pal, cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .items_center()
                    .p_5()
                    .child(
                        v_flex()
                            .w_full()
                            .max_w(ContentWidth::DoubleExtraLarge.rems())
                            .gap_4()
                            .child(self.controls(pal, cx))
                            .child(self.carousel(pal, cx)),
                    ),
            )
    }
}

fn gallery_panel(
    title: impl Into<SharedString>,
    icon: IconName,
    content: impl IntoElement,
    pal: Palette,
) -> gpui::Div {
    div()
        .w(rems(20.))
        .min_w(rems(18.))
        .flex_1()
        .child(PanelCard::new(
            title,
            Icon::new(icon).text_color(pal.text_muted),
            content,
        ))
}

fn choice_card(id: &'static str, label: &'static str, selected: bool, pal: Palette) -> ChoiceCard {
    ChoiceCard::new(id, label)
        .selected(selected)
        .w_full()
        .p_2()
        .rounded(pal.control_radius)
        .border_1()
        .border_color(if selected {
            theme::accent()
        } else {
            pal.border
        })
        .bg(pal.control)
        .pressable_fill(false, pal)
        .focus_visible(move |style| style.focus_ring(pal))
        .gap_1()
        .child(div().h(px(6.)).rounded_full().bg(pal.border))
        .child(div().text_body().child(label))
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::*;

    #[gpui::test]
    fn gallery_renders_without_application_state(cx: &mut TestAppContext) {
        let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
        cx.update(gpui_kit::init);
        cx.update(theme::register_builtin_themes);
        cx.update(install_openlogi_themes);
        let (view, cx) = cx.add_window_view(|_, cx| ComponentGallery::new(cx));

        cx.update(|window, cx| window.draw(cx).clear(cx));
        view.update(cx, |gallery, cx| {
            gallery.mode = ThemeMode::Dark;
            gallery.scale = UiScale::ExtraLarge;
            cx.notify();
        });
        cx.update(|window, cx| {
            Theme::change(ThemeMode::Dark, Some(window), cx);
            window.draw(cx).clear(cx);
        });
    }

    /// A row without a caption is drawn next to the one with a caption, so a
    /// change to their spacing or alignment shows in both.
    #[gpui::test]
    fn the_gallery_shows_a_toggle_row_with_and_without_a_caption(cx: &mut TestAppContext) {
        let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
        cx.update(gpui_kit::init);
        cx.update(theme::register_builtin_themes);
        cx.update(install_openlogi_themes);
        let (_, cx) = cx.add_window_view(|_, cx| ComponentGallery::new(cx));

        cx.update(|window, cx| window.draw(cx).clear(cx));

        let mut bounds = |selector| {
            cx.debug_bounds(selector)
                .unwrap_or_else(|| panic!("the gallery shows no {selector}"))
        };
        let captioned = bounds("gallery-toggle-row");
        let captionless = bounds("gallery-toggle-row-captionless");
        let control = bounds("gallery-toggle-row-captionless-control");
        assert!(captionless.size.height < captioned.size.height);
        assert_eq!(captionless.right(), captioned.right());
        assert_eq!(control.right(), captionless.right());
        assert!((control.center().y - captionless.center().y).abs() < px(1.));
    }
}
