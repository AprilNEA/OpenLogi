//! The binding labels beside the mouse render: what each control card says and how it is placed in the side gutter.

use super::super::hotspots::MouseControlId;
use super::super::leader_lines::{Label, Side};
use super::super::thumbwheel::{ThumbwheelPreset, custom_pair_label};
use crate::features::binding_editor::{GESTURE_BUTTON_ICON, action_icon_path};
use crate::ui::action::localized_action_label;
use crate::ui::theme::FocusRingStyle as _;
use crate::ui::theme::{self, ACCENT_BLUE, PressableStyle as _, Typography as _};
use gpui::{
    App, ElementId, Entity, Hsla, IndentAdjustment, InteractiveElement, IntoElement, LineFragment,
    ParentElement, Pixels, Refineable as _, RenderOnce, SharedString,
    StatefulInteractiveElement as _, Styled, Window, div, prelude::FluentBuilder as _, px, rems,
    rgb, svg,
};
use gpui_kit::base::Button as BaseButton;
use gpui_kit::component::{Icon, IconName, h_flex};
use openlogi_core::binding::{Action, ButtonId, HeldDrag, default_binding};

use super::{ModelRect, MouseModelView, SIDE_GAP, set_control_hovered};

/// Either side, in rems.
const CARD_PAD_X: f32 = 0.75;
/// In rems.
const VALUE_ICON: f32 = 1.;
/// In rems.
const VALUE_GAP: f32 = 0.5;
/// In rems.
const CHEVRON: f32 = 0.75;
/// The card's `border_1` on either side, in pixels.
const CARD_BORDERS: f32 = 2.;
/// Layout snaps every box's edges to whole pixels, which can take up to a
/// pixel from the value's box, so a card sized to the exact text width could
/// still cut it off.
const PIXEL_SNAP: f32 = 1.;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct CardSize {
    pub(super) w: f32,
    pub(super) h: f32,
    pub(super) value_lines: usize,
}

pub(super) const MAX_VALUE_LINES: usize = 3;

#[derive(Clone, Copy, Debug)]
pub(super) struct ValueMetrics {
    /// `fit_w[n]` fits every value in `n + 1` lines, wrapped where the text
    /// itself wraps: `fit_w[0]` is the widest value on one line.
    pub(super) fit_w: [f32; MAX_VALUE_LINES],
    pub(super) chrome_w: f32,
    pub(super) line_h: f32,
}

impl ValueMetrics {
    pub(super) fn measure(values: impl IntoIterator<Item = SharedString>, window: &Window) -> Self {
        let mut style = window.text_style();
        style.refine(div().text_body().text_style());
        let rem = window.rem_size();
        let font_size = style.font_size.to_pixels(rem);
        let line_w = |line: &str| {
            let shaped = window.text_system().shape_line(
                SharedString::from(line.to_owned()),
                font_size,
                &[style.to_run(line.len())],
                None,
            );
            f32::from(shaped.width)
        };
        let mut wrapper = window.text_system().line_wrapper(style.font(), font_size);
        let mut fit_w = [0.; MAX_VALUE_LINES];
        for text in values {
            let one_line = text.lines().map(line_w).fold(0., f32::max);
            fit_w[0] = f32::max(fit_w[0], one_line);
            for lines in 2..=MAX_VALUE_LINES {
                // The rendered value indents no continuation line, so the
                // measurement must not either.
                let wraps_to = |width: f32| {
                    wrapper
                        .wrap_line(
                            &[LineFragment::text(&text)],
                            px(width),
                            IndentAdjustment::NoIndent,
                        )
                        .count()
                        + 1
                };
                fit_w[lines - 1] = f32::max(fit_w[lines - 1], narrowest(one_line, lines, wraps_to));
            }
        }
        Self {
            fit_w,
            chrome_w: card_chrome_w(rem),
            line_h: f32::from(style.line_height_in_pixels(rem)),
        }
    }

    /// `None` when even [`MAX_VALUE_LINES`] cut one off.
    pub(super) fn lines_at(&self, value_w: f32) -> Option<usize> {
        self.fit_w
            .iter()
            .position(|&fit| fit <= value_w)
            .map(|index| index + 1)
    }
}

/// To a tenth of a pixel, for two or more `lines`. At its one-line width the
/// text fits, whatever the wrapper rounds.
fn narrowest(one_line: f32, lines: usize, mut wraps_to: impl FnMut(f32) -> usize) -> f32 {
    let mut fits = one_line + PIXEL_SNAP;
    let mut short = 0.;
    while fits - short > 0.1 {
        let mid = f32::midpoint(short, fits);
        if wraps_to(mid) <= lines {
            fits = mid;
        } else {
            short = mid;
        }
    }
    fits
}

fn card_chrome_w(rem: Pixels) -> f32 {
    f32::from(rems(2. * CARD_PAD_X + VALUE_ICON + 2. * VALUE_GAP + CHEVRON).to_pixels(rem))
        + CARD_BORDERS
        + PIXEL_SNAP
}

/// Selection updates the fixed inspector; labels never own editor overlays.
pub(super) fn label_control(
    idx: usize,
    label: Label,
    binding: BindingLabel,
    highlighted: bool,
    model: ModelRect,
    selected: bool,
    view: &Entity<MouseModelView>,
) -> gpui::Div {
    let card = model.card;
    let x = match label.side {
        Side::Left => model.left - SIDE_GAP - card.w,
        Side::Right => model.left + model.width + SIDE_GAP,
    };
    let view = view.clone();
    let control = label.id;
    let trigger = LabelTrigger {
        id: ("label-trigger", idx).into(),
        label,
        binding,
        value_lines: card.value_lines,
        highlighted,
        selected,
        view,
    };
    div()
        .absolute()
        .left(px(x))
        .top(px(label.y - card.h / 2.))
        .w(px(card.w))
        .h(px(card.h))
        .debug_selector(move || format!("label-card-{control:?}"))
        .child(trigger)
}

pub(super) struct BindingLabel {
    pub(super) text: SharedString,
    icon: &'static str,
}

impl BindingLabel {
    /// A label for what a mouse holds in its own flash that no action names:
    /// a macro or a function OpenLogi does not know.
    pub(super) fn held_on_mouse(text: SharedString) -> Self {
        Self {
            text,
            icon: "action-icons/list-checks.svg",
        }
    }

    fn row(
        self,
        control: MouseControlId,
        color: Hsla,
        value_lines: usize,
        pal: theme::Palette,
    ) -> gpui::Div {
        h_flex()
            .items_center()
            .gap(rems(VALUE_GAP))
            .child(
                svg()
                    .path(self.icon)
                    .size(rems(VALUE_ICON))
                    .flex_none()
                    .text_color(color),
            )
            .child(
                // Shrink so a value too long for the card keeps the chevron
                // inside it.
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .when(value_lines == 1, Styled::whitespace_nowrap)
                    .line_clamp(value_lines)
                    .text_body()
                    .text_color(color)
                    .debug_selector(move || format!("label-value-text-{control:?}"))
                    .child(self.text),
            )
            .child(
                Icon::new(IconName::ChevronRight)
                    .size(rems(CHEVRON))
                    .text_color(pal.text_muted),
            )
    }
}

#[derive(IntoElement)]
struct LabelTrigger {
    id: ElementId,
    label: Label,
    binding: BindingLabel,
    value_lines: usize,
    highlighted: bool,
    selected: bool,
    view: Entity<MouseModelView>,
}

impl RenderOnce for LabelTrigger {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let highlighted = self.highlighted || self.selected;
        let selected = self.selected;
        let btn = self.label.id;
        let value_lines = self.value_lines;
        let view = self.view;
        let click_view = view.clone();
        let pal = theme::palette(cx);
        let binding_color = if highlighted {
            rgb(ACCENT_BLUE).into()
        } else {
            pal.text_primary
        };
        // Default and customised bindings use the same neutral value colour; only the
        // actively highlighted control takes the accent.
        let binding_description = self.binding.text.clone();
        let button_name = tr!(self.label.id.translation_key());
        BaseButton::new(self.id)
            .selected(selected)
            .accessibility_label(tr!("actions.bind_control", name => button_name.clone()))
            .aria_description(binding_description)
            .aria_selected(selected)
            .flex()
            .flex_col()
            .items_stretch()
            .size_full()
            .px(rems(CARD_PAD_X))
            .justify_center()
            .gap_0p5()
            .rounded(pal.control_radius)
            .border_1()
            .border_color(if highlighted {
                rgb(ACCENT_BLUE).into()
            } else {
                pal.border
            })
            .bg(if highlighted {
                theme::accent_tint()
            } else {
                pal.control
            })
            .cursor_pointer()
            .pressable_fill(highlighted, pal)
            .focus_visible(move |style| style.focus_ring(pal))
            // The same size as the inspector title and category headers it shares the
            // binding flow with.
            .child(
                div()
                    .text_caption()
                    .text_color(pal.text_muted)
                    .child(button_name),
            )
            // The same size as the action rows it edits.
            .child(
                self.binding
                    .row(btn, binding_color, value_lines, pal)
                    .debug_selector(move || format!("label-value-row-{btn:?}")),
            )
            .on_click(move |_event, _window, cx| {
                click_view.update(cx, |this, cx| {
                    this.select(btn);
                    cx.notify();
                });
            })
            .on_hover(move |hovered, _window, cx| {
                set_control_hovered(&view, btn, *hovered, cx);
            })
    }
}

fn drag_hold_label(drag: HeldDrag) -> BindingLabel {
    BindingLabel {
        text: drag_hold_text(drag),
        icon: drag_hold_icon(drag),
    }
}

/// Names what the drag does.
pub(in crate::features::mouse) fn drag_hold_text(drag: HeldDrag) -> SharedString {
    match drag {
        HeldDrag::TwoFingerSwipe => tr!("actions.drag_swipe_pages"),
        HeldDrag::ThreeFingerSwipe => tr!("actions.drag_swipe_spaces"),
    }
}

/// The trackpad fingers a drag-hold swipe stands for, its choice's hint.
pub(in crate::features::mouse) fn drag_hold_fingers(drag: HeldDrag) -> SharedString {
    match drag {
        HeldDrag::TwoFingerSwipe => tr!("actions.two_finger_swipe"),
        HeldDrag::ThreeFingerSwipe => tr!("actions.three_finger_swipe"),
    }
}

/// Scrolling for two fingers, the Spaces grid for three.
pub(in crate::features::mouse) const fn drag_hold_icon(drag: HeldDrag) -> &'static str {
    match drag {
        HeldDrag::TwoFingerSwipe => "action-icons/scroll-text.svg",
        HeldDrag::ThreeFingerSwipe => "action-icons/layout-grid.svg",
    }
}

/// In an app profile a button the app overrides runs the app's action, so its
/// global held mode is left out.
pub(super) fn callout_held_modes<G>(
    gesture_maps: &std::collections::BTreeMap<ButtonId, G>,
    drag_holds: &std::collections::BTreeMap<ButtonId, HeldDrag>,
    editing_app: bool,
    overridden: Option<&std::collections::BTreeMap<ButtonId, Action>>,
) -> (
    Vec<ButtonId>,
    std::collections::BTreeMap<ButtonId, HeldDrag>,
) {
    let shown = |button: &ButtonId| {
        !editing_app || !overridden.is_some_and(|overrides| overrides.contains_key(button))
    };
    let gesture_buttons = gesture_maps.keys().copied().filter(shown).collect();
    let drags = drag_holds
        .iter()
        .filter(|(button, _)| shown(button))
        .map(|(button, drag)| (*button, *drag))
        .collect();
    (gesture_buttons, drags)
}

pub(super) fn binding_label_for_control(
    control: MouseControlId,
    bindings: &std::collections::BTreeMap<ButtonId, Action>,
    gesture_buttons: &[ButtonId],
    drag_holds: &std::collections::BTreeMap<ButtonId, HeldDrag>,
) -> BindingLabel {
    if control
        .button()
        .is_some_and(|button| gesture_buttons.contains(&button))
    {
        return BindingLabel {
            text: tr!("actions.five_directions"),
            icon: GESTURE_BUTTON_ICON,
        };
    }
    // A drag-hold button reads as its swipe, as a gesture button reads as
    // its directions: the swipe is what holding it does.
    if let Some(drag) = control.button().and_then(|button| drag_holds.get(&button)) {
        return drag_hold_label(*drag);
    }

    match control {
        MouseControlId::Button(button) => {
            let action = bindings
                .get(&button)
                .cloned()
                .unwrap_or_else(|| default_binding(button));
            BindingLabel {
                text: localized_action_label(&action),
                icon: action_icon_path(&action),
            }
        }
        MouseControlId::ThumbwheelRotation => {
            let backward = bindings
                .get(&ButtonId::ThumbwheelScrollDown)
                .cloned()
                .unwrap_or_else(|| default_binding(ButtonId::ThumbwheelScrollDown));
            let forward = bindings
                .get(&ButtonId::ThumbwheelScrollUp)
                .cloned()
                .unwrap_or_else(|| default_binding(ButtonId::ThumbwheelScrollUp));
            if let Some(preset) = ThumbwheelPreset::recognize(&backward, &forward) {
                BindingLabel {
                    text: tr!(preset.translation_key()),
                    icon: preset.icon(),
                }
            } else {
                BindingLabel {
                    text: custom_pair_label(&backward, &forward),
                    icon: "action-icons/chevrons-right.svg",
                }
            }
        }
    }
}
