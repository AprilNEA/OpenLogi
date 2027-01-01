//! Reusable, theme-aware desktop components.
//!
//! The `RenderOnce` components resolve the active palette at render time, so
//! callers do not have to thread colours through them.

use super::theme::FocusRingStyle as _;
use gpui::{
    AnyElement, App, ClickEvent, Div, ElementId, Entity, Hsla, InteractiveElement, Interactivity,
    IntoElement, ParentElement, PathBuilder, Pixels, Point, RenderOnce, Role, SharedString,
    Stateful, StatefulInteractiveElement, Styled, Window, div, hsla, linear_color_stop,
    linear_gradient, point, prelude::FluentBuilder as _, px, rems,
};
use gpui_kit::base::Button as BaseButton;
use gpui_kit::component::{
    Disableable, Icon, IconName, Selectable, Sizable, WindowExt as _,
    button::{ButtonVariant, ButtonVariants as _},
    dialog::{Cancel, Confirm, DialogButtonProps, DialogFooter},
    h_flex,
    input::{Input, InputState},
    searchable_list::SearchableListDelegate,
    select::{Select, SelectState},
    switch::Switch,
    tooltip::Tooltip,
    v_flex,
};

use super::theme::{self, PressableStyle as _, SelectableStyle as _, Typography as _};

/// Padding lets the final list row scroll clear of the bottom fade.
pub(crate) const LIST_FADE_H: f32 = 24.;

/// Fade a clipped list into its containing panel.
pub(crate) fn list_fade(pal: theme::Palette) -> Div {
    div()
        .absolute()
        .bottom_0()
        .left_0()
        .right_0()
        .h(px(LIST_FADE_H))
        .bg(linear_gradient(
            180.,
            linear_color_stop(pal.panel.opacity(0.), 0.),
            linear_color_stop(pal.panel, 1.),
        ))
}

/// The color of a callout that is not highlighted.
pub(crate) fn leader_rest_color() -> Hsla {
    hsla(0., 0., 0.55, 0.35)
}

/// Paint a routed callout in canvas-local coordinates without changing its route.
pub(crate) fn paint_leader(
    origin: Point<Pixels>,
    corners: &[(f32, f32)],
    highlighted: bool,
    window: &mut Window,
) {
    let (width, color) = if highlighted {
        (px(2.), theme::accent())
    } else {
        (px(1.), leader_rest_color())
    };
    paint_leader_line(origin, corners, width, color, window);
}

/// [`paint_leader`] for a view whose callouts have more states than two.
pub(crate) fn paint_leader_line(
    origin: Point<Pixels>,
    corners: &[(f32, f32)],
    width: Pixels,
    color: Hsla,
    window: &mut Window,
) {
    let mut path = PathBuilder::stroke(width);
    for (i, &(x, y)) in corners.iter().enumerate() {
        let corner = origin + point(px(x), px(y));
        if i == 0 {
            path.move_to(corner);
        } else {
            path.line_to(corner);
        }
    }
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

/// gpui-component's size ladder (20/24/32/44 px) has no step at the app's 30 px
/// control rhythm, and this rev's custom `Size::Size` is broken for heights
/// (`input_h` falls through to 24 px, and the text scales with the size).
/// Standalone form controls therefore take `.small()` typography and pin
/// [`theme::CONTROL_H`] explicitly — construct them through these helpers; a
/// bare `.small()` on one is a bug. Ghost and link affordances, pills, and
/// icon-only toggles stay on the stock ladder on purpose.
pub(crate) fn control_button(id: impl Into<ElementId>) -> gpui_kit::component::button::Button {
    gpui_kit::component::button::Button::new(id)
        .small()
        .h(px(theme::CONTROL_H))
}

/// Pins via `min_h` because the inherent `Input::h` is multi-line-only.
pub(crate) fn control_input(state: &Entity<InputState>) -> Input {
    Input::new(state).small().min_h(px(theme::CONTROL_H))
}

/// A plain gpui-component dialog paints only the footer it is given: the
/// buttons its `DialogButtonProps` describe are drawn by the alert dialog
/// alone, so a form dialog that sets only `button_props` can be committed by
/// nothing but the Enter key. Save confirms the dialog, so its `on_ok` still
/// decides whether it closes.
pub(crate) fn save_cancel_footer() -> DialogFooter {
    DialogFooter::new()
        .child(
            control_button("dialog-cancel")
                .debug_selector(|| "dialog-cancel".into())
                .label(tr!("common.cancel"))
                .on_click(|_, window, cx| window.dispatch_action(Box::new(Cancel), cx)),
        )
        .child(
            control_button("dialog-save")
                .debug_selector(|| "dialog-save".into())
                .primary()
                .label(tr!("common.save"))
                .on_click(|_, window, cx| {
                    window.dispatch_action(Box::new(Confirm { secondary: false }), cx);
                }),
        )
}

/// A confirmation always offers Cancel and closes after the requested action.
pub(crate) struct Confirmation<F> {
    content: F,
    danger: bool,
}

impl<F: Fn() -> (SharedString, SharedString, SharedString) + 'static> Confirmation<F> {
    /// Resolve title, description and action label on each repaint so an open
    /// dialog follows language changes.
    pub(crate) fn new(content: F) -> Self {
        Self {
            content,
            danger: false,
        }
    }

    pub(crate) fn danger(mut self) -> Self {
        self.danger = true;
        self
    }

    pub(crate) fn open(
        self,
        window: &mut Window,
        cx: &mut App,
        on_confirm: impl Fn(&mut Window, &mut App) + 'static,
    ) {
        let on_confirm = std::rc::Rc::new(on_confirm);
        window.open_alert_dialog(cx, move |alert, _, _| {
            let (title, description, label) = (self.content)();
            let mut buttons = DialogButtonProps::default()
                .ok_text(label)
                .cancel_text(tr!("common.cancel"))
                .show_cancel(true);
            if self.danger {
                buttons = buttons.ok_variant(ButtonVariant::Danger);
            }
            let on_confirm = on_confirm.clone();
            alert
                .title(title)
                .description(description)
                .button_props(buttons)
                .on_ok(move |_, window, cx| {
                    on_confirm(window, cx);
                    true
                })
        });
    }
}

/// Placeholders are stored inside [`InputState`] at construction, so a live
/// language switch leaves them stale — the owning view calls this from render
/// with a fresh `tr!` string to keep them current. Guarded, because
/// `set_placeholder` notifies unconditionally and a bare per-render call would
/// re-render forever.
pub(crate) fn localize_placeholder(
    state: &Entity<InputState>,
    text: SharedString,
    window: &mut Window,
    cx: &mut App,
) {
    if *state.read(cx).presentation().placeholder() != text {
        state.update(cx, |state, cx| state.set_placeholder(text, window, cx));
    }
}

pub(crate) fn control_select<D: SearchableListDelegate + 'static>(
    state: &Entity<SelectState<D>>,
) -> Select<D> {
    Select::new(state).small().min_h(px(theme::CONTROL_H))
}

/// It carries no "On" / "Off" word: the row or heading beside it names the
/// setting, and the switch's position says the state — the word shifted the
/// switch sideways as its length changed between states and languages, and a
/// screen reader took it for the switch's name.
#[derive(IntoElement)]
pub(crate) struct Toggle {
    id: ElementId,
    selected: bool,
    disabled: bool,
    label: Option<SharedString>,
    accessibility_label: Option<SharedString>,
    icon: Option<IconName>,
    on_change: Option<SwitchHandler>,
}

type SwitchHandler = std::rc::Rc<dyn Fn(&bool, &mut Window, &mut App)>;

impl Toggle {
    pub(crate) fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            selected: false,
            disabled: false,
            label: None,
            accessibility_label: None,
            icon: None,
            on_change: None,
        }
    }

    /// For a word the switch's position cannot say — "Unavailable" on a disabled
    /// switch, or the setting's own name where no row names it.
    #[must_use]
    pub(crate) fn label(mut self, label: impl Into<Option<SharedString>>) -> Self {
        self.label = label.into();
        self
    }

    /// Without one, the switch is announced by its visible [`Toggle::label`], which
    /// for "Unavailable" names the wrong thing.
    #[must_use]
    pub(crate) fn accessibility_label(mut self, label: impl Into<SharedString>) -> Self {
        self.accessibility_label = Some(label.into());
        self
    }

    #[must_use]
    pub(crate) fn icon(mut self, icon: impl Into<Option<IconName>>) -> Self {
        self.icon = icon.into();
        self
    }

    #[must_use]
    pub(crate) fn on_change(
        mut self,
        handler: impl Fn(&bool, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_change = Some(std::rc::Rc::new(handler));
        self
    }
}

impl Selectable for Toggle {
    fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    fn is_selected(&self) -> bool {
        self.selected
    }
}

impl Disableable for Toggle {
    fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

impl RenderOnce for Toggle {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        // The checked fill is the theme's `primary`, the same one the Settings
        // pages' stock switches take, so one page shows one kind of switch.
        let mut toggle = Switch::new(self.id)
            .checked(self.selected)
            .disabled(self.disabled)
            .small();
        if let Some(label) = self.label {
            toggle = toggle.label(label);
        }
        if let Some(name) = self.accessibility_label {
            toggle = toggle.accessibility_label(name);
        }
        if let Some(handler) = self.on_change {
            toggle = toggle.on_click(move |selected, window, cx| handler(selected, window, cx));
        }
        h_flex()
            .items_center()
            .gap_2()
            .when_some(self.icon, |row, icon| row.child(Icon::new(icon).size_3()))
            .child(toggle)
    }
}

/// The caption column shrinks and wraps, so a long translation cannot push the
/// toggle out of its card or panel. The title is the setting's name, so it is
/// what a screen reader announces for the toggle unless the toggle names
/// itself. `selector` names the row for layout tests, and `{selector}-control`
/// the control's slot.
pub(crate) fn toggle_row(
    selector: &'static str,
    pal: theme::Palette,
    title: SharedString,
    description: SharedString,
    mut control: Toggle,
) -> impl IntoElement {
    if control.accessibility_label.is_none() {
        control.accessibility_label = Some(title.clone());
    }
    h_flex()
        .debug_selector(move || selector.into())
        .justify_between()
        .items_center()
        .gap_4()
        .child(setting_text(pal, title, description).flex_1().min_w_0())
        .child(
            div()
                .debug_selector(move || format!("{selector}-control"))
                .flex_shrink_0()
                .child(control),
        )
}

/// For a control too wide to share a narrow column with its text — a segmented
/// choice in the Actions Ring's 320 px column, say — so the caption keeps the
/// full width.
pub(crate) fn stacked_row(
    selector: &'static str,
    pal: theme::Palette,
    title: SharedString,
    description: SharedString,
    control: impl IntoElement,
) -> impl IntoElement {
    v_flex()
        .debug_selector(move || selector.into())
        .items_start()
        .gap_2()
        .child(setting_text(pal, title, description).w_full())
        .child(
            div()
                .debug_selector(move || format!("{selector}-control"))
                .child(control),
        )
}

/// The first and last row sit flush, so the card's own padding is the only
/// inset around them.
pub(crate) fn divided_rows(
    rows: impl IntoIterator<Item = impl IntoElement>,
    pal: theme::Palette,
) -> Div {
    v_flex()
        .w_full()
        .children(rows.into_iter().enumerate().map(|(index, row)| {
            div()
                .w_full()
                .when(index > 0, |slot| {
                    slot.mt_2p5()
                        .pt_2p5()
                        .border_t_1()
                        .border_color(pal.border.opacity(0.6))
                })
                .child(row)
        }))
}

pub(crate) fn setting_text(
    pal: theme::Palette,
    title: SharedString,
    description: SharedString,
) -> Div {
    v_flex()
        .gap_0p5()
        .child(div().text_body().text_color(pal.text_primary).child(title))
        .child(
            div()
                .text_description()
                .text_color(pal.text_muted)
                .child(description),
        )
}

#[derive(IntoElement)]
pub(crate) struct PanelCard {
    title: SharedString,
    icon: Icon,
    content: AnyElement,
    fill: bool,
}

impl PanelCard {
    pub(crate) fn new(
        title: impl Into<SharedString>,
        icon: Icon,
        content: impl IntoElement,
    ) -> Self {
        Self {
            title: title.into(),
            icon,
            content: content.into_any_element(),
            fill: false,
        }
    }

    #[must_use]
    pub(crate) fn fill(mut self) -> Self {
        self.fill = true;
        self
    }
}

impl RenderOnce for PanelCard {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let pal = theme::palette(cx);
        div()
            .w_full()
            .when(self.fill, gpui::Styled::h_full)
            .max_w_full()
            .min_w_0()
            .rounded(pal.card_radius)
            .border_1()
            .border_color(pal.border)
            .bg(pal.panel)
            .p(theme::CARD_PAD.rems())
            .child(
                v_flex()
                    .gap(theme::CARD_GAP.rems())
                    .when(!self.title.is_empty(), |this| {
                        this.child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .text_color(pal.text_primary)
                                .child(self.icon.size_4().text_color(pal.text_muted))
                                .child(div().text_card_title().child(self.title)),
                        )
                    })
                    .child(self.content),
            )
    }
}

type ClickHandler = std::rc::Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

#[derive(IntoElement)]
pub(crate) struct MenuRow {
    base: BaseButton,
    selected: bool,
    choice: bool,
    selector: Option<String>,
    children: Vec<AnyElement>,
    on_click: Option<ClickHandler>,
}

impl MenuRow {
    pub(crate) fn new(id: impl Into<ElementId>) -> Self {
        Self {
            base: BaseButton::new(id),
            selected: false,
            choice: false,
            selector: None,
            children: Vec::new(),
            on_click: None,
        }
    }

    pub(crate) fn choice(id: impl Into<ElementId>, icon: Icon, label: impl IntoElement) -> Self {
        Self {
            choice: true,
            ..Self::new(id)
        }
        .child(
            h_flex()
                .min_w_0()
                .gap_2()
                .child(icon.size_4().flex_none())
                .child(label),
        )
    }

    #[must_use]
    pub(crate) fn debug_selector(mut self, selector: impl FnOnce() -> String) -> Self {
        let selector = selector();
        self.base = self.base.debug_selector(|| selector.clone());
        self.selector = Some(selector);
        self
    }

    #[must_use]
    pub(crate) fn role(mut self, role: Role) -> Self {
        self.base = self.base.role(role);
        self
    }

    #[must_use]
    pub(crate) fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(std::rc::Rc::new(handler));
        self
    }
}

impl Selectable for MenuRow {
    fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    fn is_selected(&self) -> bool {
        self.selected
    }
}

impl ParentElement for MenuRow {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl InteractiveElement for MenuRow {
    fn interactivity(&mut self) -> &mut Interactivity {
        self.base.interactivity()
    }
}

impl StatefulInteractiveElement for MenuRow {}

impl RenderOnce for MenuRow {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let pal = theme::palette(cx);
        let selected = self.selected;
        self.base
            .selected(selected)
            .aria_selected(selected)
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .px_2()
            .py_1p5()
            .rounded(pal.control_radius)
            .text_body()
            .text_color(pal.text_primary)
            .selected_fill(selected)
            .pressable_fill(selected, pal)
            .focus_visible(move |style| style.focus_ring(pal))
            .children(self.children)
            .when(self.choice && selected, |row| {
                row.child(
                    div()
                        .when_some(self.selector, |check, selector| {
                            check.debug_selector(|| format!("{selector}-check"))
                        })
                        .size_3()
                        .flex_none()
                        .child(
                            Icon::new(IconName::Check)
                                .size_3()
                                .text_color(theme::accent()),
                        ),
                )
            })
            .when_some(self.on_click, |row, handler| {
                row.on_click(move |event, window, cx| handler(event, window, cx))
            })
    }
}

pub(crate) fn segment_track(pal: theme::Palette) -> gpui::Div {
    h_flex()
        .flex_shrink_0()
        .gap_0p5()
        .p_0p5()
        .rounded(pal.control_radius)
        .bg(pal.muted)
}

/// Selection is a neutral lift, so the accent stays reserved for what is
/// switched on.
pub(crate) fn segment(id: impl Into<ElementId>, selected: bool, pal: theme::Palette) -> BaseButton {
    segment_style(BaseButton::new(id), selected, pal)
        .when(selected, |segment| segment.bg(pal.control))
}

fn segment_style(base: BaseButton, selected: bool, pal: theme::Palette) -> BaseButton {
    base.selected(selected)
        .flex()
        .items_center()
        .justify_center()
        .gap_1()
        .h(rems(1.5))
        .px_2()
        .rounded(pal.control_radius * 0.75)
        .text_caption()
        .text_color(if selected {
            pal.text_primary
        } else {
            pal.text_muted
        })
        .pressable_fill(false, pal)
        .focus_visible(move |style| style.focus_ring(pal))
}

#[derive(IntoElement)]
pub(crate) struct ProfileTab {
    base: BaseButton,
    label: SharedString,
    leading: Option<AnyElement>,
    selected: bool,
    children: Vec<AnyElement>,
    on_click: Option<ClickHandler>,
    delete: Option<(ElementId, ClickHandler)>,
}

impl ProfileTab {
    pub(crate) fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            base: BaseButton::new(id).role(Role::Tab),
            label: label.into(),
            leading: None,
            selected: false,
            children: Vec::new(),
            on_click: None,
            delete: None,
        }
    }

    /// An application mark or an action glyph before the profile name.
    #[must_use]
    pub(crate) fn leading(mut self, leading: impl IntoElement) -> Self {
        self.leading = Some(leading.into_any_element());
        self
    }

    #[must_use]
    pub(crate) fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(std::rc::Rc::new(handler));
        self
    }

    #[must_use]
    pub(crate) fn on_delete(
        mut self,
        id: impl Into<ElementId>,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.delete = Some((id.into(), std::rc::Rc::new(handler)));
        self
    }
}

impl Selectable for ProfileTab {
    fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    fn is_selected(&self) -> bool {
        self.selected
    }
}

impl ParentElement for ProfileTab {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl InteractiveElement for ProfileTab {
    fn interactivity(&mut self) -> &mut Interactivity {
        self.base.interactivity()
    }
}

impl StatefulInteractiveElement for ProfileTab {}

impl RenderOnce for ProfileTab {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let pal = theme::palette(cx);
        let has_delete = self.delete.is_some();
        let label = self.label;
        segment_style(self.base, self.selected, pal)
            .selected_on_panel(self.selected, pal)
            .h(px(theme::CONTROL_H))
            .px_2p5()
            .text_body()
            .text_color(pal.text_primary)
            .aria_selected(self.selected)
            .accessibility_label(label.clone())
            .when(has_delete, gpui::Styled::pr_1)
            .children(self.leading)
            .child(label.clone())
            .children(self.children)
            .when_some(self.on_click, |tab, handler| {
                tab.on_click(move |event, window, cx| handler(event, window, cx))
            })
            .when_some(self.delete, |tab, (id, handler)| {
                let remove = tr!("common.remove_named_item", name => label.to_string());
                tab.child(
                    BaseButton::new(id)
                        .accessibility_label(remove.clone())
                        .tooltip(move |window, cx| Tooltip::new(remove.clone()).build(window, cx))
                        .size_5()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .text_color(pal.text_muted)
                        // The glyph brightens instead of taking a fill: a fill
                        // would match the tab's own hover fill under it, and
                        // the tab, hovered and pressed along with the glyph,
                        // already gives the press feedback.
                        .hover(|style| style.text_color(pal.text_primary))
                        .focus_visible(move |style| style.focus_ring(pal))
                        .child(Icon::new(IconName::Close).size_3())
                        .on_click(move |event, window, cx| {
                            cx.stop_propagation();
                            handler(event, window, cx);
                        }),
                )
            })
    }
}

#[derive(IntoElement)]
pub(crate) struct PresetChip {
    base: Stateful<gpui::Div>,
    selected: bool,
    children: Vec<AnyElement>,
}

impl PresetChip {
    pub(crate) fn new(id: impl Into<ElementId>) -> Self {
        Self {
            base: h_flex().id(id),
            selected: false,
            children: Vec::new(),
        }
    }
}

impl Selectable for PresetChip {
    fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    fn is_selected(&self) -> bool {
        self.selected
    }
}

impl ParentElement for PresetChip {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl RenderOnce for PresetChip {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let pal = theme::palette(cx);
        let selected = self.selected;
        self.base
            .h(px(28.))
            .px_2()
            .gap_2()
            .items_center()
            .rounded(pal.control_radius)
            .selected_border(selected, pal)
            .bg(pal.control)
            .selected_fill(selected)
            .pressable_fill(selected, pal)
            .children(self.children)
    }
}

/// A stock gpui-component `Button` paints its selected state with the theme's
/// pressed fill, which on the light theme is about 1.07:1 from the resting
/// fill, so the chosen value could not be told apart (#2046). A pill takes the
/// house selected look from [`theme::SelectableStyle`] instead. A disabled pill
/// keeps the stock disabled look, because there is nothing to choose.
#[derive(IntoElement)]
pub(crate) struct Pill {
    button: gpui_kit::component::button::Button,
    selected: bool,
    disabled: bool,
}

impl Pill {
    pub(crate) fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            button: gpui_kit::component::button::Button::new(id)
                .compact()
                .label(label),
            selected: false,
            disabled: false,
        }
    }

    #[must_use]
    pub(crate) fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.button = self.button.on_click(handler);
        self
    }

    fn into_button(self, pal: theme::Palette) -> gpui_kit::component::button::Button {
        let marked = self.selected && !self.disabled;
        self.button
            .selected(self.selected)
            .disabled(self.disabled)
            .when(marked, |pill| {
                pill.selected_border(true, pal).selected_fill(true)
            })
    }
}

impl Selectable for Pill {
    fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    fn is_selected(&self) -> bool {
        self.selected
    }
}

impl Disableable for Pill {
    fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

impl RenderOnce for Pill {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        self.into_button(theme::palette(cx))
    }
}

#[cfg(test)]
mod tests;
