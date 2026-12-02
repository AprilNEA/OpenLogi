//! fork: the Actions Ring theme picker, and the still previews of the themes
//! the fork adds over the upstream ring.
//!
//! `Classic` is the upstream ring, so its preview is the upstream one in
//! [`super`]; every other theme's preview is drawn here from
//! [`openlogi_ui::ring_style`], which the overlay draws from too, so the
//! preview cannot drift from the ring. Only the motion is missing. The slots
//! are the editor's slot picker as well, as the upstream preview's are.

use gpui::{
    AnyElement, AppContext as _, Context, Div, Entity, Hsla, InteractiveElement as _, IntoElement,
    ParentElement, SharedString, StatefulInteractiveElement as _, Styled, Window, div,
    prelude::FluentBuilder as _, px, svg,
};
use gpui_kit::base::Button as BaseButton;
use gpui_kit::component::{
    Icon, IconName,
    select::{SelectEvent, SelectItem, SelectState},
    tooltip::Tooltip,
};
use openlogi_core::binding::{
    ActionRingEntry, ActionRingIcon, ActionRingLayout, ActionRingSlot, ActionRingTheme,
};
use openlogi_ui::action_icons::RING_CANCEL_ICON;
use openlogi_ui::color;
use openlogi_ui::ring_style::{
    EMPTY_SLOT_OUTLINE, in_motion, obsidian, obsidian_signal, porcelain,
};

use super::action_icons::action_icon_path;
use super::{ActionRingPanel, PREVIEW_SIZE, entry_caption};
use crate::state::AppState;
use crate::ui::components::{control_select, stacked_row};
use crate::ui::theme::{FocusRingStyle as _, Palette};

/// The theme picker's state.
pub(super) type ThemeSelect = SelectState<Vec<ThemeOption>>;

impl ActionRingPanel {
    /// Get-or-create the theme picker, pointed at `current`: the device the
    /// panel shows can change under a picker that was built for another one.
    pub(super) fn theme_select(
        &mut self,
        current: ActionRingTheme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ThemeSelect> {
        let state = self
            .theme_select
            .get_or_insert_with(|| {
                let options = ActionRingTheme::ALL.map(ThemeOption).to_vec();
                let state = cx.new(|cx| SelectState::new(options, None, window, cx));
                cx.subscribe_in(&state, window, |_, state, event, _, cx| {
                    let SelectEvent::Confirm(_) = event;
                    if let Some(&theme) = state.read(cx).selected_value() {
                        AppState::apply(cx, |app| app.commit_action_ring_theme(theme));
                    }
                })
                .detach();
                state
            })
            .clone();
        if state.read(cx).selected_value() != Some(&current) {
            state.update(cx, |state, cx| {
                state.set_selected_value(&current, window, cx);
            });
        }
        state
    }
}

/// One entry of the theme picker.
#[derive(Clone)]
pub(super) struct ThemeOption(ActionRingTheme);

impl SelectItem for ThemeOption {
    type Value = ActionRingTheme;

    fn title(&self) -> SharedString {
        match self.0 {
            ActionRingTheme::Classic => tr!("action_ring.theme_classic"),
            ActionRingTheme::InMotion => tr!("action_ring.theme_in_motion"),
            ActionRingTheme::Obsidian => tr!("action_ring.theme_obsidian"),
            ActionRingTheme::Porcelain => tr!("action_ring.theme_porcelain"),
            ActionRingTheme::ObsidianSignal => tr!("action_ring.theme_obsidian_signal"),
        }
    }

    fn value(&self) -> &Self::Value {
        &self.0
    }
}

/// The overlay theme picker. A select rather than a segment, so adding a
/// theme adds a row, not a button the row must find room for.
pub(super) fn theme_row(select: &Entity<ThemeSelect>, pal: Palette) -> impl IntoElement {
    stacked_row(
        "ring-theme-row",
        pal,
        tr!("action_ring.theme"),
        tr!("action_ring.theme_description"),
        div().w(px(180.0)).child(control_select(select)),
    )
}

/// What the ring floats over in a themed preview: a mid grey, so In Motion's
/// dark and white pills, Obsidian's glass cards and Porcelain's light platter
/// all read against it, as they do over a desktop.
const PREVIEW_STAGE: Hsla = Hsla {
    h: 0.0,
    s: 0.0,
    l: 0.32,
    a: 1.0,
};

/// How a themed preview draws a slot: the theme's shape, at the preview's
/// scale.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SlotShape {
    /// In Motion: a pill carrying icon and caption.
    Pill,
    /// Obsidian: a glass card, icon above caption.
    Card,
    /// Porcelain: a ceramic disc with its caption under it, on a clear node.
    Disc,
    /// Obsidian Signal: Obsidian's card on the graphite chassis, rounded
    /// into a circle when hovered, on a clear node.
    Cell,
}

impl SlotShape {
    /// The shape `theme` draws, or `None` for the upstream ring.
    const fn of(theme: ActionRingTheme) -> Option<Self> {
        match theme {
            ActionRingTheme::Classic => None,
            ActionRingTheme::InMotion => Some(Self::Pill),
            ActionRingTheme::Obsidian => Some(Self::Card),
            ActionRingTheme::Porcelain => Some(Self::Disc),
            ActionRingTheme::ObsidianSignal => Some(Self::Cell),
        }
    }

    /// The theme's panel shrunk to the preview: every size the ring style
    /// gives is multiplied by this.
    const fn scale(self) -> f32 {
        match self {
            Self::Pill => PREVIEW_SIZE / in_motion::DESIGN_EDGE,
            Self::Card => PREVIEW_SIZE / obsidian::DESIGN_EDGE,
            Self::Disc => PREVIEW_SIZE / porcelain::DESIGN_EDGE,
            Self::Cell => PREVIEW_SIZE / obsidian_signal::DESIGN_EDGE,
        }
    }

    /// Distance from the preview's centre to each slot's centre.
    const fn radius(self) -> f32 {
        match self {
            Self::Pill => in_motion::RADIUS * self.scale(),
            Self::Card => obsidian::RADIUS * self.scale(),
            Self::Disc => porcelain::RADIUS * self.scale(),
            Self::Cell => obsidian_signal::RADIUS * self.scale(),
        }
    }

    const fn size(self) -> (f32, f32) {
        match self {
            Self::Pill => (
                in_motion::PILL_W * self.scale(),
                in_motion::PILL_H * self.scale(),
            ),
            Self::Card => (
                obsidian::CARD_W * self.scale(),
                obsidian::CARD_H * self.scale(),
            ),
            Self::Disc => (
                porcelain::NODE_W * self.scale(),
                porcelain::NODE_H * self.scale(),
            ),
            Self::Cell => (
                obsidian_signal::CARD_W * self.scale(),
                obsidian_signal::CARD_H * self.scale(),
            ),
        }
    }

    /// Top-left of `slot`, with its centre on the slot circle.
    fn origin(self, slot: ActionRingSlot) -> (f32, f32) {
        let (x, y) = slot.unit_offset();
        let (width, height) = self.size();
        (
            PREVIEW_SIZE / 2.0 + x * self.radius() - width / 2.0,
            PREVIEW_SIZE / 2.0 + y * self.radius() - height / 2.0,
        )
    }

    const fn debug_selector(self) -> &'static str {
        match self {
            Self::Pill => "action-ring-preview-pill",
            Self::Card => "action-ring-preview-card",
            Self::Disc => "action-ring-preview-disc",
            Self::Cell => "action-ring-preview-cell",
        }
    }

    /// The slot's caption, when the shape carries one beside its glyph: the
    /// cell keeps its caption in with its glyph.
    const fn carries_caption(self) -> bool {
        !matches!(self, Self::Cell)
    }
}

/// A still frame of the ring as `theme` draws it, with the selected slot in
/// its hovered state: the upstream preview for `Classic`, the theme's own
/// otherwise.
pub(super) fn ring_preview(
    theme: ActionRingTheme,
    layout: &ActionRingLayout,
    selected_slot: ActionRingSlot,
    view: &Entity<ActionRingPanel>,
    pal: Palette,
) -> AnyElement {
    let Some(shape) = SlotShape::of(theme) else {
        return super::ring_preview(layout, selected_slot, view, pal).into_any_element();
    };
    let backdrop = match shape {
        SlotShape::Pill => in_motion_backdrop(),
        SlotShape::Card => obsidian_backdrop(),
        SlotShape::Disc => porcelain_backdrop(),
        SlotShape::Cell => obsidian_signal_backdrop(),
    };
    div()
        .relative()
        .flex_none()
        .size(px(PREVIEW_SIZE))
        .rounded_lg()
        .overflow_hidden()
        .bg(PREVIEW_STAGE)
        .child(backdrop)
        .children(ActionRingSlot::ALL.into_iter().map(|slot| {
            slot_button(
                shape,
                slot,
                layout.slots.get(&slot),
                selected_slot == slot,
                view,
                pal,
            )
        }))
        .into_any_element()
}

/// A centred circle of `diameter`, for the backdrops.
fn centred_circle(diameter: f32) -> Div {
    div()
        .absolute()
        .left(px(PREVIEW_SIZE / 2.0 - diameter / 2.0))
        .top(px(PREVIEW_SIZE / 2.0 - diameter / 2.0))
        .size(px(diameter))
        .rounded_full()
}

/// In Motion's hub glow, HUD tracks and hub, still: the glow and tracks at
/// the middle of their breath, the arcs that travel them left out.
fn in_motion_backdrop() -> Div {
    let scale = SlotShape::Pill.scale();
    let track = in_motion::RADIUS * scale;
    div()
        .absolute()
        .size_full()
        .children(in_motion::HUB_GLOW.map(|(radius, alpha, swing)| {
            centred_circle(2.0 * radius * scale).bg(color::accent().alpha(alpha + swing / 2.0))
        }))
        .children(
            [in_motion::TRACK_INNER, 1.0, in_motion::TRACK_OUTER].map(|fraction| {
                centred_circle(2.0 * track * fraction)
                    .border_1()
                    .border_color(in_motion::track(0.5))
            }),
        )
        .child(
            centred_circle(in_motion::HUB * scale)
                .flex()
                .items_center()
                .justify_center()
                .bg(in_motion::hub_fill())
                .text_color(in_motion::CANCEL_GLYPH)
                .child(
                    svg()
                        .path(RING_CANCEL_ICON)
                        .size(px(in_motion::HUB_GLYPH * scale))
                        .flex_none(),
                ),
        )
}

/// Obsidian's dial at rest: the soft disc, the two orbit lines and the hub.
/// The ticks, the sector and the dot are left out: they are hover state, and
/// a still frame would spend 48 elements on hairlines.
fn obsidian_backdrop() -> Div {
    obsidian_dial(
        SlotShape::Card.scale(),
        obsidian::ambient_shadow(),
        obsidian::hub_shadow(),
        obsidian::signal(),
    )
}

/// Obsidian Signal's dial at rest: Obsidian's, shrunk onto the graphite
/// chassis that holds the whole ring.
fn obsidian_signal_backdrop() -> Div {
    let scale = SlotShape::Cell.scale();
    div()
        .absolute()
        .size_full()
        .child(
            centred_circle(2.0 * obsidian_signal::CHASSIS * scale)
                .bg(obsidian_signal::chassis_fill())
                .border_1()
                .border_color(obsidian_signal::chassis_border())
                .shadow(obsidian_signal::chassis_shadow()),
        )
        .child(obsidian_dial(
            scale * obsidian_signal::SHRINK,
            obsidian_signal::ambient_shadow(),
            obsidian_signal::hub_shadow(),
            obsidian_signal::cross(),
        ))
}

/// Obsidian's dial at `scale`: the soft disc, the two orbit lines and the
/// hub, with the shadows and cross colour the theme gives them.
fn obsidian_dial(
    scale: f32,
    ambient_shadow: Vec<gpui::BoxShadow>,
    hub_shadow: Vec<gpui::BoxShadow>,
    cross: Hsla,
) -> Div {
    div()
        .absolute()
        .size_full()
        .child(
            centred_circle(2.0 * obsidian::AMBIENT * scale)
                .bg(obsidian::ambient_fill())
                .shadow(ambient_shadow),
        )
        .children(
            [
                (obsidian::ORBIT_OUTER, obsidian::orbit_outer()),
                (obsidian::ORBIT_INNER, obsidian::orbit_inner()),
            ]
            .map(|(radius, color)| {
                centred_circle(2.0 * radius * scale)
                    .border_1()
                    .border_color(color)
            }),
        )
        .child(
            centred_circle(obsidian::HUB * scale)
                .flex()
                .items_center()
                .justify_center()
                .bg(obsidian::hub_fill())
                .border_1()
                .border_color(obsidian::hub_border())
                .shadow(hub_shadow)
                .text_color(cross)
                .child(
                    svg()
                        .path(RING_CANCEL_ICON)
                        .size(px(obsidian::HUB_GLYPH * scale))
                        .flex_none(),
                ),
        )
}

/// Porcelain's dial at rest: the platter, the ring inside it and the hub.
/// The needle is hover state and is left out of the still.
fn porcelain_backdrop() -> Div {
    let scale = SlotShape::Disc.scale();
    div()
        .absolute()
        .size_full()
        .child(
            centred_circle(2.0 * porcelain::PLATTER * scale)
                .bg(porcelain::platter_fill())
                .border_1()
                .border_color(porcelain::platter_border())
                .shadow(porcelain::platter_shadow()),
        )
        .child(
            centred_circle(2.0 * porcelain::INSET_RING * scale)
                .border_1()
                .border_color(porcelain::inset_ring_border()),
        )
        .child(
            centred_circle(porcelain::HUB * scale)
                .flex()
                .items_center()
                .justify_center()
                .bg(porcelain::hub_fill())
                .border_1()
                .border_color(porcelain::hub_border())
                .shadow(porcelain::hub_shadow())
                .text_color(porcelain::muted())
                .child(
                    svg()
                        .path(RING_CANCEL_ICON)
                        .size(px(porcelain::HUB_GLYPH * scale))
                        .flex_none(),
                ),
        )
}

/// A Porcelain disc at the preview's scale: at rest, or pressed in as the
/// ring shows the hovered one, its 1.5 px sink aside.
fn preview_disc(hovered: bool) -> Div {
    let scale = SlotShape::Disc.scale();
    let (border, shadow) = if hovered {
        (
            porcelain::disc_border_hovered(),
            porcelain::disc_shadow_hovered(),
        )
    } else {
        (porcelain::disc_border(), porcelain::disc_shadow())
    };
    div()
        .size(px(porcelain::DISC * scale))
        .flex_none()
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(porcelain::disc_fill())
        .border_1()
        .border_color(border)
        .shadow(shadow)
}

/// A slot's caption as `shape` carries it: the pill's runs on from its glyph,
/// the card's and the disc's sit centred under theirs.
fn slot_caption(shape: SlotShape, selected: bool, caption: SharedString) -> Div {
    let scale = shape.scale();
    let (width, centred) = match shape {
        SlotShape::Card => ((obsidian::CARD_W - 6.0) * scale, true),
        SlotShape::Disc => ((porcelain::NODE_W - 2.0) * scale, true),
        SlotShape::Cell if selected => (obsidian_signal::CELL_LABEL * scale, true),
        SlotShape::Cell => ((obsidian_signal::CARD_W - 6.0) * scale, true),
        SlotShape::Pill => (
            (in_motion::PILL_W - in_motion::PILL_CAPTION_INSET) * scale,
            false,
        ),
    };
    div()
        .w(px(width))
        .text_xs()
        .when(centred, Div::text_center)
        .truncate()
        .child(caption)
}

/// An Obsidian Signal card at the preview's scale: at rest, or rounded into
/// its circle and pressed in, as the ring shows the hovered one. The glyph
/// and caption go inside it.
fn preview_cell(hovered: bool) -> Div {
    let scale = SlotShape::Cell.scale();
    let (w, h, radius, gap) = if hovered {
        let circle = obsidian_signal::CELL;
        (circle, circle, circle / 2.0, obsidian_signal::CELL_GAP)
    } else {
        (
            obsidian_signal::CARD_W,
            obsidian_signal::CARD_H,
            obsidian_signal::CARD_RADIUS,
            obsidian_signal::CARD_GAP,
        )
    };
    let (border, shadow) = if hovered {
        (
            obsidian_signal::cell_border_hovered(),
            obsidian_signal::cell_shadow_hovered(),
        )
    } else {
        (
            obsidian_signal::card_border(false),
            obsidian_signal::cell_shadow(),
        )
    };
    div()
        .w(px(w * scale))
        .h(px(h * scale))
        .flex_none()
        .rounded(px(radius * scale))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(gap * scale))
        .bg(obsidian_signal::cell_fill(false))
        .border_1()
        .border_color(border)
        .shadow(shadow)
}

/// A slot's caption colour, its glyph colour and its glyph size, for `shape`
/// with the slot selected or not.
///
/// The card's glyph takes the signal colour when the card is pressed and a
/// muted one otherwise, the cell's brightens to the text's under the pointer,
/// and the disc's caption warms under the pointer while its glyph stays
/// inked; the pill inks glyph and caption alike.
fn slot_inks(shape: SlotShape, selected: bool) -> (Hsla, Hsla, f32) {
    let hover = if selected { 1.0 } else { 0.0 };
    let ink = match shape {
        SlotShape::Pill => in_motion::slot_ink(hover),
        SlotShape::Card | SlotShape::Cell => obsidian::text(),
        SlotShape::Disc if selected => porcelain::label_hovered(),
        SlotShape::Disc => porcelain::label(),
    };
    let glyph_ink = match shape {
        SlotShape::Card if selected => obsidian::signal(),
        SlotShape::Cell if selected => obsidian::text(),
        SlotShape::Card | SlotShape::Cell => obsidian::glyph(),
        SlotShape::Disc => porcelain::ink(),
        SlotShape::Pill => ink,
    };
    let glyph = match shape {
        SlotShape::Pill => in_motion::PILL_GLYPH,
        SlotShape::Card => obsidian::CARD_GLYPH,
        SlotShape::Disc => porcelain::DISC_GLYPH,
        SlotShape::Cell => obsidian_signal::CARD_GLYPH,
    } * shape.scale();
    (ink, glyph_ink, glyph)
}

fn slot_button(
    shape: SlotShape,
    slot: ActionRingSlot,
    entry: Option<&ActionRingEntry>,
    selected: bool,
    view: &Entity<ActionRingPanel>,
    pal: Palette,
) -> impl IntoElement {
    let index = slot.index();
    let (left, top) = shape.origin(slot);
    let (width, height) = shape.size();
    let scale = shape.scale();
    let label = entry.map_or_else(
        || tr!("action_ring.empty_slot").to_string(),
        |entry| entry_caption(entry).to_string(),
    );
    let icon_path = entry.map(|entry| {
        entry.custom_icon().map_or_else(
            || action_icon_path(entry.action()),
            ActionRingIcon::asset_path,
        )
    });
    let accessible_label = label.clone();
    let caption = SharedString::from(label.clone());
    let selected_view = view.clone();
    // The ring hides an empty slot; the editor shows it as an outline so it
    // can still be picked.
    let empty = entry.is_none();
    let hover = if selected { 1.0 } else { 0.0 };
    let (ink, glyph_ink, glyph) = slot_inks(shape, selected);

    BaseButton::new(("action-ring-slot", index))
        .debug_selector(move || shape.debug_selector().to_string())
        .selected(selected)
        .absolute()
        .left(px(left))
        .top(px(top))
        .w(px(width))
        .h(px(height))
        .flex()
        .items_center()
        .justify_center()
        .map(|button| match shape {
            SlotShape::Pill => button.rounded_full(),
            SlotShape::Card => button.rounded(px(obsidian::CARD_RADIUS * scale)),
            SlotShape::Disc => button.rounded(px(14.0 * scale)),
            SlotShape::Cell => button.rounded(px(obsidian_signal::CARD_RADIUS * scale)),
        })
        .text_color(ink)
        .cursor_pointer()
        .map(|button| match (shape, empty) {
            (_, true) => button.border_1().border_color(EMPTY_SLOT_OUTLINE),
            (SlotShape::Pill, false) => button.bg(in_motion::slot_fill(hover)),
            // The still frame shows the selected card pressed: its 2 px lift
            // would not read at this scale, the mint tint does.
            (SlotShape::Card, false) => button
                .bg(obsidian::card_fill(selected))
                .border_1()
                .border_color(obsidian::card_border(selected))
                .shadow(obsidian::card_shadow(selected)),
            // The node is clear, as the ring's is: the disc or cell inside it
            // carries the look.
            (SlotShape::Disc | SlotShape::Cell, false) => button,
        })
        // How the glyph and caption sit: the pill in a row from its left edge,
        // the card in a column.
        .map(|button| match (shape, empty) {
            (SlotShape::Pill, false) => button
                .justify_start()
                .gap(px(in_motion::PILL_GAP * scale))
                .px(px(in_motion::PILL_PADDING * scale)),
            (SlotShape::Card, false) => button
                .flex_col()
                .gap(px(obsidian::CARD_GAP * scale)),
            (SlotShape::Disc, false) => button
                .flex_col()
                .justify_start()
                .pt(px(porcelain::NODE_PAD_TOP * scale))
                .gap(px(porcelain::NODE_GAP * scale)),
            (SlotShape::Cell, _) | (_, true) => button,
        })
        .accessibility_label(accessible_label)
        .tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
        .when_some(icon_path, |button, path| {
            let icon = svg()
                .path(path)
                .size(px(glyph))
                .flex_none()
                .text_color(glyph_ink);
            button.child(match shape {
                SlotShape::Disc => preview_disc(selected).child(icon).into_any_element(),
                SlotShape::Cell => preview_cell(selected)
                    .child(icon)
                    .child(slot_caption(shape, selected, caption.clone()))
                    .into_any_element(),
                SlotShape::Pill | SlotShape::Card => icon.into_any_element(),
            })
        })
        .when(empty, |button| {
            button.child(Icon::new(IconName::Plus).size_4())
        })
        // The pill, the card and the disc carry their caption, as the ring's
        // do.
        .when(shape.carries_caption() && !empty, |button| {
            button.child(slot_caption(shape, selected, caption))
        })
        // A themed slot keeps its theme's fill, so hover only dims it.
        .hover(|button| button.opacity(0.85))
        .focus_visible(move |style| style.focus_ring(pal))
        .on_click(move |_, _, cx| {
            selected_view.update(cx, |panel, cx| {
                panel.selected_slot = slot;
                cx.notify();
            });
        })
}

#[cfg(test)]
mod tests {
    use gpui::{Render, TestAppContext};
    use openlogi_core::config::Config;

    use super::*;
    use crate::services::assets::AssetResolver;
    use crate::state::Sources;
    use crate::ui::theme;

    /// A state with no device: enough for the panel entity the preview's slot
    /// buttons report their selection to.
    fn install_app_state(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let resolver = AssetResolver::new();
            let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
            let state = cx.new(|_| {
                AppState::new(Sources::in_memory(Config::ephemeral(), &resolver, commands))
            });
            AppState::set_global(state, cx);
        });
    }

    /// The preview on its own, for a theme.
    struct PreviewOnly {
        theme: ActionRingTheme,
        panel: Entity<ActionRingPanel>,
    }

    impl Render for PreviewOnly {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let layout = ActionRingLayout::default();
            ring_preview(
                self.theme,
                &layout,
                ActionRingSlot::Top,
                &self.panel,
                theme::palette(cx),
            )
        }
    }

    #[gpui::test]
    fn the_preview_follows_the_theme(cx: &mut TestAppContext) {
        const SHAPED: [&str; 4] = [
            "action-ring-preview-pill",
            "action-ring-preview-card",
            "action-ring-preview-disc",
            "action-ring-preview-cell",
        ];
        // The slots render localized captions.
        let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
        cx.update(gpui_kit::init);
        install_app_state(cx);
        for theme in ActionRingTheme::ALL {
            let (_, cx) = cx.add_window_view(move |_, cx| PreviewOnly {
                theme,
                panel: cx.new(ActionRingPanel::new),
            });
            cx.run_until_parked();
            cx.update(|window, cx| drop(window.draw(cx)));
            let shape = SlotShape::of(theme);
            if let Some(shape) = shape {
                let present = shape.debug_selector();
                let slot = cx
                    .debug_bounds(present)
                    .unwrap_or_else(|| panic!("{theme:?} draws {present}"));
                // At the theme's own scale, give or take GPUI's pixel snapping.
                let (width, height) = shape.size();
                assert!(
                    (f32::from(slot.size.width) - width).abs() <= 1.0
                        && (f32::from(slot.size.height) - height).abs() <= 1.0,
                    "{theme:?}: {:?} is not {width}×{height}",
                    slot.size
                );
            }
            for other in SHAPED {
                if shape.is_some_and(|shape| shape.debug_selector() == other) {
                    continue;
                }
                assert!(
                    cx.debug_bounds(other).is_none(),
                    "{theme:?} draws no {other}"
                );
            }
        }
    }
}
