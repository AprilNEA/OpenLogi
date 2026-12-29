//! The keypad's surfaces in the Keys view: its binding-page bar, the drawn
//! keycaps beside a markerless render, and the keys mapped onto a render
//! whose positions are known — each grid key wearing the face the agent
//! paints on its LCD.
//!
//! Selection, hover, and the config panel are the parent view's; these only
//! draw the keypad and report clicks and hovers back to it.

use gpui::{
    App, Entity, FontWeight, InteractiveElement, IntoElement, ObjectFit, ParentElement, RenderOnce,
    SharedString, StatefulInteractiveElement as _, Styled, StyledImage as _, Window, div, img,
    prelude::FluentBuilder as _, px, rgb, svg,
};
use gpui_kit::component::button::{Button, ButtonGroup, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::dialog::DialogButtonProps;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{
    Disableable as _, Icon, IconName, Selectable as _, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use openlogi_core::binding::{Cid, GridKey, KeypadPage};
use openlogi_core::config::{KeyFaceStyle, KeySymbol, PictureRevisions, is_local_picture_path};
use openlogi_ui::lucide;

use super::key_colors::{DEFAULT_COLOR, gradient_fill, icon_color};
use super::key_points::{
    KEYCAP_H, KEYCAP_PAGING_H, KEYCAP_W, KeyShape, KeyTarget, KeypadRender, is_paging_cid,
    keypad_canvas,
};
use super::{
    FALLBACK_KEYBOARD_SIZE, FunctionRowView, KEYBOARD_MIN_IMG_H, KEYBOARD_W, KEYS_VERTICAL_RESERVE,
    KeySlot, KeyState, KeySurfaceStyle as _, binding_line, device_highlight, device_scrim,
    image_or_fallback,
};
use crate::features::mouse::geometry::asset_dimensions_for_png;
use crate::services::assets::ResolvedAsset;
use crate::state::AppState;
use crate::ui::theme::{
    self, ACCENT_BLUE, Palette, PressableStyle as _, SelectableStyle as _, Typography as _,
};

/// A keypad's last binding page — the one the page bar can remove.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct LastPage {
    /// The page.
    pub(super) page: KeypadPage,
    /// Whether any profile binds a key on it, so removing it loses bindings.
    pub(super) binds_keys: bool,
}

/// A keypad's binding pages: pick the page the grid keys are edited on, add
/// one after the last, or remove the last. Removing a page that still binds
/// keys asks first, because its bindings go with it; an empty one just goes.
pub(super) fn keypad_page_bar(
    page: KeypadPage,
    last_page: LastPage,
    view: &Entity<FunctionRowView>,
    pal: &Palette,
    cx: &App,
) -> impl IntoElement {
    let last = last_page.page;
    let pages: Vec<KeypadPage> = last.through().collect();
    let select = {
        let view = view.clone();
        let pages = pages.clone();
        move |indices: &Vec<usize>, _: &mut Window, cx: &mut App| {
            if let Some(page) = indices.first().and_then(|index| pages.get(*index)) {
                view.update(cx, |view, cx| view.set_keypad_page(*page, cx));
            }
        }
    };
    let group = ButtonGroup::new("keypad-pages")
        .outline()
        .small()
        .children(pages.iter().map(|candidate| {
            Button::new(("keypad-page", usize::from(candidate.number())))
                .label(candidate.to_string())
                .selected(*candidate == page)
                .selected_segment(*candidate == page, cx)
        }))
        .on_click(select);
    let added = KeypadPage::new(last.number().saturating_add(1));
    let add = {
        let view = view.clone();
        Button::new("keypad-add-page")
            .ghost()
            .small()
            .icon(IconName::Plus)
            .label(tr!("keyboard.add_page"))
            .disabled(added.is_none())
            .on_click(move |_, _, cx| {
                let Some(added) = added else { return };
                AppState::apply(cx, |state| state.commit_keypad_pages(added));
                view.update(cx, |view, cx| view.set_keypad_page(added, cx));
            })
    };
    let remaining = KeypadPage::new(last.number().saturating_sub(1));
    let remove = Button::new("keypad-remove-page")
        .ghost()
        .small()
        .label(tr!("keyboard.remove_page", page => last.number()))
        .disabled(remaining.is_none())
        .on_click(move |_, window, cx| {
            let Some(remaining) = remaining else { return };
            if !last_page.binds_keys {
                AppState::apply(cx, |state| state.commit_keypad_pages(remaining));
                return;
            }
            window.open_alert_dialog(cx, move |alert, _, _| {
                alert
                    .title(tr!("keyboard.remove_page_question", page => last.number()))
                    .description(tr!("keyboard.remove_page_description"))
                    .button_props(
                        DialogButtonProps::default()
                            .ok_text(tr!("keyboard.remove_page", page => last.number()))
                            .ok_variant(ButtonVariant::Danger)
                            .cancel_text(tr!("common.cancel"))
                            .show_cancel(true),
                    )
                    .on_ok(move |_, _, cx| {
                        AppState::apply(cx, |state| state.commit_keypad_pages(remaining));
                        true
                    })
            });
        });
    h_flex()
        .gap_2()
        .items_center()
        .child(
            div()
                .text_caption()
                .text_color(pal.text_muted)
                .child(tr!("keyboard.pages")),
        )
        .child(group)
        .child(add)
        .child(remove)
}

/// A markerless keypad: the device photo beside keycaps drawn from the
/// device model — the nine LCD keys as the 3×3 array they physically are and
/// the two paging keys as lower caps beneath the first two columns. The
/// photo establishes identity; the keycaps are the click targets, so no
/// marker coordinates are invented and nothing pretends the device has keys
/// it lacks. Keycaps carry their binding like callout bubbles, open the same
/// panel on click, and share the selection and hover treatments.
#[derive(IntoElement)]
pub(super) struct KeypadPane {
    slots: Vec<KeySlot>,
    image: Option<std::path::PathBuf>,
    photo: (f32, f32),
    selected: Option<usize>,
    hovered: Option<usize>,
    view: Entity<FunctionRowView>,
}

impl KeypadPane {
    pub(super) fn new(
        slots: Vec<KeySlot>,
        image: Option<std::path::PathBuf>,
        photo: (f32, f32),
        view: Entity<FunctionRowView>,
    ) -> Self {
        Self {
            slots,
            image,
            photo,
            selected: None,
            hovered: None,
            view,
        }
    }

    #[must_use]
    pub(super) fn selected(mut self, selected: impl Into<Option<usize>>) -> Self {
        self.selected = selected.into();
        self
    }

    #[must_use]
    pub(super) fn hovered(mut self, hovered: impl Into<Option<usize>>) -> Self {
        self.hovered = hovered.into();
        self
    }
}

impl RenderOnce for KeypadPane {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let canvas = keypad_canvas();
        let (selected, hovered) = (self.selected, self.hovered);
        let view = self.view;
        let pal = theme::palette(cx);
        let (photo_w, photo_h) = self.photo;
        let keycaps =
            div()
                .relative()
                .w(px(canvas.0))
                .h(px(canvas.1))
                .children(self.slots.into_iter().map(move |slot| KeyCap {
                    cap: (KEYCAP_W, keycap_height(&slot.target)),
                    state: KeyState::of(slot.idx, selected, hovered),
                    slot,
                    canvas,
                    view: view.clone(),
                }));
        // The render keeps the device's identity; the keycaps, sized to the
        // same height, form the aligned pair that replaces photo-plus-band.
        h_flex()
            .items_center()
            .gap_6()
            .when_some(self.image, |row, path| {
                row.child(image_or_fallback(Some(path), photo_w, photo_h, &pal))
            })
            .child(keycaps)
    }
}

/// A keypad drawn the way the device looks: its render with each key mapped
/// onto the physical key the depot's markers (or the stock render's measured
/// centres) name. An LCD
/// grid key shows the face the agent paints on the device — the bound
/// action's glyph, white on black, or nothing when the key does nothing —
/// and the paging keys stay the printed keys of the render, outlined when
/// hovered or selected. Every key is its own click target, opening the same
/// panel as any other key.
#[derive(IntoElement)]
pub(super) struct KeypadPhotoPane {
    slots: Vec<KeySlot>,
    /// The measured render the keys are outlined against.
    render: &'static KeypadRender,
    image: Option<std::path::PathBuf>,
    render_size: (f32, f32),
    selected: Option<usize>,
    hovered: Option<usize>,
    view: Entity<FunctionRowView>,
}

impl KeypadPhotoPane {
    pub(super) fn new(
        slots: Vec<KeySlot>,
        render: &'static KeypadRender,
        image: Option<std::path::PathBuf>,
        render_size: (f32, f32),
        view: Entity<FunctionRowView>,
    ) -> Self {
        Self {
            slots,
            render,
            image,
            render_size,
            selected: None,
            hovered: None,
            view,
        }
    }

    #[must_use]
    pub(super) fn selected(mut self, selected: impl Into<Option<usize>>) -> Self {
        self.selected = selected.into();
        self
    }

    #[must_use]
    pub(super) fn hovered(mut self, hovered: impl Into<Option<usize>>) -> Self {
        self.hovered = hovered.into();
        self
    }
}

impl RenderOnce for KeypadPhotoPane {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let (img_w, img_h) = self.render_size;
        let (selected, hovered) = (self.selected, self.hovered);
        let view = self.view;
        let render = self.render;
        let pal = theme::palette(cx);

        div()
            .relative()
            .w(px(img_w))
            .h(px(img_h))
            .child(image_or_fallback(self.image, img_w, img_h, &pal))
            .children(self.slots.into_iter().map(move |slot| PhotoKey {
                state: KeyState::of(slot.idx, selected, hovered),
                shape: render.key_shape(&slot.target, img_w),
                render: (img_w, img_h),
                slot,
                view: view.clone(),
            }))
    }
}

/// Share of the face the glyph spans when the face also carries a caption.
const LCD_GLYPH_FRAC: f32 = 0.38;
/// Gap between a key's edge and its selection ring, in px.
const PHOTO_RING_GAP: f32 = 3.;
const PHOTO_RING_W: f32 = 2.;
/// The selected key's heavier ring on the photo, in px.
const PHOTO_SELECTED_RING_W: f32 = 3.;

/// One key mapped onto the keypad render: a selection ring around the
/// physical key and, for an LCD grid key, the face the device shows.
#[derive(IntoElement)]
struct PhotoKey {
    slot: KeySlot,
    state: KeyState,
    /// The key's outline on the render, in px.
    shape: KeyShape,
    /// The render's size, in px — what the slot's marker fractions scale by.
    render: (f32, f32),
    view: Entity<FunctionRowView>,
}

impl RenderOnce for PhotoKey {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let shape = self.shape;
        let idx = self.slot.idx;
        let state = self.state;
        let outer = PHOTO_RING_GAP + PHOTO_RING_W;
        let left = self.slot.x_frac * self.render.0 - shape.w / 2. - outer;
        let top = self.slot.y_frac * self.render.1 - shape.h / 2. - outer;
        let tooltip = self.slot.summary();
        let ring = match state {
            KeyState::Selected => rgb(ACCENT_BLUE).into(),
            KeyState::Hovered => device_highlight(0.55),
            KeyState::Rest => device_scrim(0.),
        };
        let face = matches!(self.slot.target, KeyTarget::Grid(_)).then(|| {
            lcd_face(
                self.slot.lcd_icon,
                self.slot.binding.clone(),
                self.slot.face.as_ref(),
                shape,
                state,
            )
        });
        // The ring follows the key's own curve, one gap further out.
        let ring_radii = shape.radii.map(|r| r + outer);
        let [tl, tr, br, bl] = ring_radii.map(px);
        let view_hover = self.view.clone();
        let view_click = self.view;

        div()
            .id(("keypad-photo-key", idx))
            .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
            .absolute()
            .left(px(left))
            .top(px(top))
            .w(px(shape.w + 2. * outer))
            .h(px(shape.h + 2. * outer))
            .p(px(PHOTO_RING_GAP))
            .rounded_tl(tl)
            .rounded_tr(tr)
            .rounded_br(br)
            .rounded_bl(bl)
            .border(px(PHOTO_RING_W))
            .border_color(ring)
            // The key being configured carries a heavier ring and a halo.
            .when(state == KeyState::Selected, |key| {
                key.border(px(PHOTO_SELECTED_RING_W))
                    .child(super::selected_picture_halo(
                        ring_radii,
                        PHOTO_SELECTED_RING_W,
                    ))
            })
            .cursor_pointer()
            .children(face)
            .on_hover(move |hovered, _window, cx| {
                let next = (*hovered).then_some(idx);
                view_hover.update(cx, |v, vcx| v.set_hovered_key(next, vcx));
            })
            .on_click(move |_ev, _window, cx| {
                view_click.update(cx, |v, vcx| v.click_key(idx, vcx));
            })
    }
}

/// Have the faces draw again every picture whose file changed between `old`
/// and `new`: GPUI keeps a picture it loaded by its path alone, so a file
/// replaced at the same path would show its old content until the app
/// restarts. Dropping the cached entry makes the next draw load the file
/// again. Answers whether any picture changed.
pub(super) fn reload_replaced_pictures(
    old: &PictureRevisions,
    new: &PictureRevisions,
    cx: &mut App,
) -> bool {
    let mut changed = false;
    for path in old.changed(new) {
        gpui::ImageSource::from(path.to_path_buf()).remove_asset(cx);
        changed = true;
    }
    changed
}

/// A face's picture, cropped to fill the key and rounded like the key: the
/// face clips its children only to a rectangle, so the picture carries the
/// key's corners itself instead of squaring them off.
fn face_picture(path: std::path::PathBuf, key: KeyShape) -> gpui::Img {
    let [tl, tr, br, bl] = key.radii.map(px);
    img(path)
        .debug_selector(|| "key-face-picture".into())
        .absolute()
        .inset_0()
        .size_full()
        .object_fit(ObjectFit::Cover)
        .rounded_tl(tl)
        .rounded_tr(tr)
        .rounded_br(br)
        .rounded_bl(bl)
}

/// An LCD grid key's face as the device shows it: the key's whole top in
/// black, carrying the bound action's glyph in white (the same icon the agent
/// writes to the key) with the action's name beneath, or blank when the key
/// does nothing — a blank key offers a faint plus while it is hovered or
/// selected. A styled face recolours the key, lays its picture under the
/// glyph, drops the glyph when it is turned off, and shows its label in
/// place of the action's name.
fn lcd_face(
    icon: Option<&'static str>,
    binding: SharedString,
    style: Option<&KeyFaceStyle>,
    key: KeyShape,
    state: KeyState,
) -> gpui::Div {
    let glyph = key.w * LCD_GLYPH_FRAC;
    let [tl, tr, br, bl] = key.radii.map(px);
    // A gradient replaces the flat background.
    let background: gpui::Background = match style {
        Some(KeyFaceStyle {
            gradient: Some(gradient),
            ..
        }) => gradient_fill(*gradient),
        _ => style
            .and_then(|style| style.background)
            .map_or_else(|| device_scrim(1.), |color| rgb(color.packed()).into())
            .into(),
    };
    let foreground: gpui::Hsla = style
        .and_then(|style| style.color)
        .map_or_else(|| device_highlight(1.), |color| rgb(color.packed()).into());
    // The icon or Lucide symbol has its own colour, else the text's.
    let icon_foreground: gpui::Hsla = rgb(style.map_or(DEFAULT_COLOR, icon_color).packed()).into();
    let glyph_face = face_glyph(icon, style);
    let label = style
        .and_then(KeyFaceStyle::trimmed_label)
        .map(|label| SharedString::from(label.to_owned()));
    // Decided from the path alone: a render never touches the file. A file
    // that is missing or unreadable just loads to nothing, in the background.
    let picture = style
        .and_then(|style| style.image.clone())
        .filter(|path| is_local_picture_path(path));
    let caption = |text: SharedString, alpha: f32| {
        div()
            .max_w(px(key.w - 16.))
            .overflow_hidden()
            .whitespace_nowrap()
            .text_ellipsis()
            .text_caption()
            .text_color(foreground.opacity(alpha))
            .child(text)
    };
    let face = v_flex()
        .relative()
        .size_full()
        .items_center()
        .justify_center()
        .gap(px(key.w * 0.06))
        .rounded_tl(tl)
        .rounded_tr(tr)
        .rounded_br(br)
        .rounded_bl(bl)
        .bg(background)
        .overflow_hidden()
        .when_some(picture, |face, path| face.child(face_picture(path, key)));
    let empty = glyph_face.is_none() && label.is_none();
    let drawn = glyph_face.is_some();
    face.when_some(glyph_face, |face, glyph_face| {
        face.child(match glyph_face {
            FaceGlyph::Svg(path) => svg()
                .path(path)
                .size(px(glyph))
                .flex_none()
                .text_color(icon_foreground)
                .into_any_element(),
            // An emoji keeps its own colours.
            FaceGlyph::Emoji(text) => div()
                .text_size(px(glyph * 0.85))
                .line_height(px(glyph))
                .child(text)
                .into_any_element(),
        })
    })
    .map(|face| match label {
        Some(label) => face.children(
            label
                .split('\n')
                .map(|line| caption(SharedString::from(line.to_owned()), 1.)),
        ),
        None if drawn => face.child(caption(binding, 0.72)),
        None => face,
    })
    .when(empty && state != KeyState::Rest, |face| {
        face.child(
            Icon::new(IconName::Plus)
                .size(px(glyph * 0.6))
                .text_color(foreground.opacity(0.45)),
        )
    })
}

/// What an LCD face draws above its label. A chosen symbol takes the action
/// icon's place, whatever `icon` says — the symbol the keypad itself draws
/// ([`KeyFaceStyle::drawn_symbol`]), so the preview shows what the key does.
pub(super) fn face_glyph(
    icon: Option<&'static str>,
    style: Option<&KeyFaceStyle>,
) -> Option<FaceGlyph> {
    match style.and_then(KeyFaceStyle::drawn_symbol) {
        Some(KeySymbol::Lucide(name)) => Some(FaceGlyph::Svg(lucide::asset_path(&name).into())),
        Some(KeySymbol::Emoji(text)) => Some(FaceGlyph::Emoji(text.into())),
        None => icon
            .filter(|_| style.is_none_or(|style| style.icon))
            .map(|icon| FaceGlyph::Svg(icon.into())),
    }
}

/// What an LCD face draws above its label: an SVG (the action's icon or a
/// Lucide symbol, tinted with the face's colour) or an emoji.
#[derive(Debug, PartialEq)]
pub(super) enum FaceGlyph {
    Svg(SharedString),
    Emoji(SharedString),
}

/// The overlay render size: the portrait keypad render as tall as the
/// viewport allows under the same reserve the keyboard path keeps, minus
/// the callout band this pane never draws, capped at [`KEYBOARD_W`].
pub(super) fn keypad_photo_render_size(
    asset: Option<&ResolvedAsset>,
    viewport_h: f32,
) -> (f32, f32) {
    let Some(asset) = asset.filter(|asset| asset.png_height > 0) else {
        return FALLBACK_KEYBOARD_SIZE;
    };
    let target_h = (viewport_h - KEYS_VERTICAL_RESERVE).max(KEYBOARD_MIN_IMG_H);
    asset_dimensions_for_png(asset, target_h, KEYBOARD_W)
}

/// One keycap: face, binding line, click behavior. The keycap itself is the
/// click target — no bubble, no leader line — and it wears the same
/// selected/hover treatment as the photo path's callout bubbles. `canvas`
/// is the space `slot.point` positions it in (the keycap canvas or the
/// render); `cap` is its size in that space.
#[derive(IntoElement)]
struct KeyCap {
    slot: KeySlot,
    state: KeyState,
    canvas: (f32, f32),
    cap: (f32, f32),
    view: Entity<FunctionRowView>,
}

impl RenderOnce for KeyCap {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let (w, h) = self.canvas;
        let (cap_w, cap_h) = self.cap;
        let pal = theme::palette(cx);
        let idx = self.slot.idx;
        let glyph = keycap_glyph(&self.slot.target);
        let state = self.state;
        let highlighted = state.is_highlighted();
        let tooltip = self.slot.label.clone();
        let legend = self.slot.label;
        let binding = self.slot.binding;
        let binding_icon = self.slot.bound.then_some(self.slot.binding_icon);
        let left = self.slot.x_frac * w - cap_w / 2.;
        let top = self.slot.y_frac * h - cap_h / 2.;
        let view_hover = self.view.clone();
        let view_click = self.view;

        div()
            .id(("keycap", idx))
            .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
            .absolute()
            .top(px(top))
            .left(px(left))
            .w(px(cap_w))
            .h(px(cap_h))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(1.))
            .rounded_md()
            .key_state_surface(state, &pal)
            .cursor_pointer()
            .pressable_fill(highlighted, pal)
            .child(
                div()
                    .max_w(px(cap_w - 8.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_base()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(if highlighted {
                        rgb(ACCENT_BLUE).into()
                    } else {
                        pal.text_primary
                    })
                    .child(match glyph {
                        Some(glyph) => glyph.to_string(),
                        None => legend.to_string(),
                    }),
            )
            .child(binding_line(
                binding,
                binding_icon,
                cap_w - 8.,
                highlighted,
                &pal,
            ))
            .on_hover(move |hovered, _window, cx| {
                let next = (*hovered).then_some(idx);
                view_hover.update(cx, |v, vcx| v.set_hovered_key(next, vcx));
            })
            .on_click(move |_ev, _window, cx| {
                view_click.update(cx, |v, vcx| v.click_key(idx, vcx));
            })
    }
}

/// The keycap's face: height and glyph. The schematic canvas sizes grid caps
/// by that model; the photo overlay sizes its caps by the depot's markers.
/// Controls outside the keypad tables draw their localized name, never a
/// made-up glyph.
fn keycap_height(target: &KeyTarget) -> f32 {
    match target {
        KeyTarget::Control(button) if button.cid().is_some_and(is_paging_cid) => KEYCAP_PAGING_H,
        KeyTarget::Control(_)
        | KeyTarget::Grid(_)
        | KeyTarget::FunctionKey(_)
        | KeyTarget::GKey(_)
        | KeyTarget::ModeKey(_) => KEYCAP_H,
    }
}

/// The glyph drawn on a cap's face.
fn keycap_glyph(target: &KeyTarget) -> Option<&'static str> {
    match target {
        KeyTarget::Grid(slot) => Some(grid_glyph(slot.key)),
        KeyTarget::Control(button) => button.cid().and_then(paging_glyph),
        KeyTarget::FunctionKey(_) | KeyTarget::GKey(_) | KeyTarget::ModeKey(_) => None,
    }
}

/// Position glyphs mirroring the physical keypad. Locales differ, geometries
/// don't — and the full key name stays one tooltip away.
fn grid_glyph(key: GridKey) -> &'static str {
    match key {
        GridKey::TopLeft => "↖",
        GridKey::TopMiddle => "↑",
        GridKey::TopRight => "↗",
        GridKey::MiddleLeft => "←",
        GridKey::Middle => "●",
        GridKey::MiddleRight => "→",
        GridKey::BottomLeft => "↙",
        GridKey::BottomMiddle => "↓",
        GridKey::BottomRight => "↘",
    }
}

/// The two paging keys' printed legends.
fn paging_glyph(cid: Cid) -> Option<&'static str> {
    match cid {
        cid if cid == Cid::new(0x01a1) => Some("‹"),
        cid if cid == Cid::new(0x01a2) => Some("›"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use gpui::{Context, IntoElement, Render, Window, div};

    use super::*;

    /// One LCD face, drawn on its own.
    struct Face(KeyFaceStyle);

    impl Render for Face {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let shape = KeyShape {
                w: 96.,
                h: 96.,
                radii: [8.; 4],
            };
            div().size_full().child(lcd_face(
                None,
                "Key".into(),
                Some(&self.0),
                shape,
                KeyState::Rest,
            ))
        }
    }

    /// Drawing a face decides from the path alone whether its picture is
    /// shown: no file check runs on the render thread — a missing file just
    /// loads to nothing in the background — so a picture on a stalled share
    /// cannot freeze the window.
    #[gpui::test]
    fn key_picture_checks_do_not_block_render(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_kit::init);
        let missing = PathBuf::from("/nonexistent/openlogi/key.png");
        let style = KeyFaceStyle {
            image: Some(missing),
            ..KeyFaceStyle::default()
        };
        let (_view, cx) = cx.add_window_view(|_, _| Face(style));
        cx.update(|window, cx| window.draw(cx).clear(cx));

        assert!(
            cx.debug_bounds("key-face-picture").is_some(),
            "the picture is placed without checking the file"
        );
    }

    /// A picture takes its key's corners: the face clips its children only
    /// to a rectangle, so a picture without them squares off the rounded key.
    #[test]
    fn a_picture_is_rounded_like_its_key() {
        use gpui::Styled as _;
        let key = KeyShape {
            w: 96.,
            h: 96.,
            radii: [20., 8., 6., 4.],
        };
        let mut picture = face_picture(PathBuf::from("key.png"), key);
        let corners = &picture.style().corner_radii;
        assert_eq!(
            [
                corners.top_left,
                corners.top_right,
                corners.bottom_right,
                corners.bottom_left
            ],
            key.radii.map(|radius| Some(px(radius).into())),
        );
    }

    /// A picture replaced on disk at the same path is loaded again: its new
    /// version drops what GPUI kept for the path, so the next draw reads the
    /// new file. An unchanged picture keeps its loaded image.
    #[gpui::test]
    fn a_picture_replaced_on_disk_is_loaded_again(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("key.png");
        std::fs::write(&path, b"first").expect("picture written");
        let style = KeyFaceStyle {
            image: Some(path.clone()),
            ..KeyFaceStyle::default()
        };
        let (_view, cx) = cx.add_window_view(|_, _| Face(style));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
        let source = gpui::ImageSource::from(path.clone());
        assert!(cx.update(|_, cx| source.is_asset_cached(cx)), "drawn once");

        let first = PictureRevisions::read([path.clone()]);
        assert!(!cx.update(|_, cx| reload_replaced_pictures(&first, &first, cx)));
        assert!(
            cx.update(|_, cx| source.is_asset_cached(cx)),
            "an unchanged picture stays loaded"
        );

        std::fs::write(&path, b"replaced, and longer").expect("picture replaced");
        let second = PictureRevisions::read([path.clone()]);
        assert!(cx.update(|_, cx| reload_replaced_pictures(&first, &second, cx)));
        assert!(
            !cx.update(|_, cx| source.is_asset_cached(cx)),
            "the replaced picture is loaded again on the next draw"
        );
    }

    /// A picture drawn before the first poll read its version, then replaced
    /// before that poll, is loaded again: the first version the poll reads is
    /// not known to be the one drawn.
    #[gpui::test]
    fn picture_replaced_before_first_poll_reloads_preview(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("key.png");
        std::fs::write(&path, b"first").expect("picture written");
        let style = KeyFaceStyle {
            image: Some(path.clone()),
            ..KeyFaceStyle::default()
        };
        let (_view, cx) = cx.add_window_view(|_, _| Face(style));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
        let source = gpui::ImageSource::from(path.clone());
        assert!(cx.update(|_, cx| source.is_asset_cached(cx)), "drawn once");

        std::fs::write(&path, b"replaced before the first poll").expect("picture replaced");
        let first_poll = PictureRevisions::read([path.clone()]);
        assert!(cx.update(|_, cx| {
            reload_replaced_pictures(&PictureRevisions::default(), &first_poll, cx)
        }));
        assert!(
            !cx.update(|_, cx| source.is_asset_cached(cx)),
            "the picture drawn before the first poll is loaded again"
        );
        assert!(
            !cx.update(|_, cx| reload_replaced_pictures(&first_poll, &first_poll, cx)),
            "a picture the poll already knows is not reloaded again"
        );
    }
}
