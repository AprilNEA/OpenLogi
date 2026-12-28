//! Mice OpenLogi draws itself.
//!
//! The asset registry is where a device's picture and button markers normally
//! come from. A model it does not carry would get the generic silhouette,
//! whose five buttons are a guess that is wrong for a mouse with fewer. A
//! model listed here gets source-owned artwork and its real controls instead;
//! a registry render, once there is one, still wins.

use gpui::{
    BorderStyle, Bounds, Corners, Edges, Hsla, IntoElement, Pixels, Styled as _, Window, canvas,
    fill, hsla, linear_color_stop, linear_gradient, outline, point, px, quad, size,
};
use openlogi_core::binding::ButtonId;
use openlogi_core::device::DeviceModelInfo;

use super::hotspots::Hotspot;
use crate::services::assets::contain_fit_bounds;

/// A model with source-owned artwork.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DrawnMouse {
    /// Logitech Mobi Fold and Mobi Fold for Business. Its only controls
    /// besides the primary clicks are Forward and Back, one behind the other
    /// under the touch strip that replaces the wheel: there is no wheel click,
    /// DPI button or gesture button.
    MobiFold,
}

/// Bluetooth product IDs of the Mobi Fold and the Mobi Fold for Business.
const MOBI_FOLD_PRODUCT_IDS: [u16; 2] = [0xb045, 0xb047];

/// The canvas [`paint_mobi_fold`] and the Mobi Fold's hotspots are authored in.
const MOBI_FOLD_SIZE: (f32, f32) = (454., 960.);

impl DrawnMouse {
    /// The artwork for `model`, whichever colour or transport it reports.
    #[must_use]
    pub(crate) fn for_model(model: &DeviceModelInfo) -> Option<Self> {
        model
            .model_ids
            .iter()
            .any(|id| MOBI_FOLD_PRODUCT_IDS.contains(id))
            .then_some(Self::MobiFold)
    }

    /// The canvas the artwork and [`Self::hotspots`] are authored in.
    #[must_use]
    pub(super) const fn size(self) -> (f32, f32) {
        match self {
            Self::MobiFold => MOBI_FOLD_SIZE,
        }
    }

    /// Every remappable control, in [`Self::size`] coordinates.
    #[must_use]
    pub(super) fn hotspots(self) -> Vec<Hotspot> {
        match self {
            // Both sit on the strip's centre line, so their order decides the
            // sides of a two-sided layout: Back left, Forward right.
            Self::MobiFold => vec![
                Hotspot {
                    id: ButtonId::Back.into(),
                    x: 162.,
                    y: 147.,
                    w: 130.,
                    h: 130.,
                },
                Hotspot {
                    id: ButtonId::Forward.into(),
                    x: 162.,
                    y: 17.,
                    w: 130.,
                    h: 130.,
                },
            ],
        }
    }

    /// The artwork, contain-fitted to its parent. Painted at the size it is
    /// shown at, so it stays sharp both on a gallery card and in the editor.
    pub(crate) fn art(self) -> impl IntoElement {
        let (w, h) = self.size();
        canvas(
            |_, _, _| (),
            move |bounds, (), window, _| {
                let bounds = contain_fit_bounds(bounds, w / h);
                match self {
                    Self::MobiFold => paint_mobi_fold(bounds, window),
                }
            },
        )
        .size_full()
    }
}

/// A shade of the Mobi Fold's pale grey shell. Like the generic silhouette's
/// colours these belong to the illustration, not to the UI theme.
fn shell(lightness: f32) -> Hsla {
    hsla(0.6, 0.02, lightness, 1.)
}

/// The Mobi Fold from above, unfolded: the front half with its touch strip,
/// the fold, and the ribbed rear half.
fn paint_mobi_fold(bounds: Bounds<Pixels>, window: &mut Window) {
    const BODY_RADIUS: f32 = 135.;
    const FOLD_Y: f32 = 377.;
    const RIB_TOP: f32 = 411.;
    const RIB_PITCH: f32 = 21.;
    const RIBS: u8 = 8;
    const STRIP_W: f32 = 130.;
    const STRIP_H: f32 = 294.;

    let (body_w, body_h) = MOBI_FOLD_SIZE;
    let scale = f32::from(bounds.size.width) / body_w;
    let part = |x: f32, y: f32, w: f32, h: f32| Bounds {
        origin: point(
            bounds.origin.x + px(x * scale),
            bounds.origin.y + px(y * scale),
        ),
        size: size(px(w * scale), px(h * scale)),
    };
    let shaded = |top: f32, bottom: f32| {
        linear_gradient(
            180.,
            linear_color_stop(shell(top), 0.),
            linear_color_stop(shell(bottom), 1.),
        )
    };
    let line = px((2. * scale).max(1.));
    let body_radius = px(BODY_RADIUS * scale);
    let strip_radius = px(STRIP_W / 2. * scale);

    window.paint_quad(
        fill(part(0., 0., body_w, FOLD_Y), shaded(0.77, 0.81)).corner_radii(Corners {
            top_left: body_radius,
            top_right: body_radius,
            ..Corners::default()
        }),
    );
    window.paint_quad(
        fill(part(0., FOLD_Y, body_w, body_h - FOLD_Y), shaded(0.78, 0.7)).corner_radii(Corners {
            bottom_left: body_radius,
            bottom_right: body_radius,
            ..Corners::default()
        }),
    );
    for rib in 0..RIBS {
        let y = RIB_TOP + f32::from(rib) * RIB_PITCH;
        window.paint_quad(
            fill(part(8., y, body_w - 16., RIB_PITCH), shaded(0.82, 0.66))
                .corner_radii(px(RIB_PITCH / 2. * scale)),
        );
    }
    let fold = Bounds {
        size: size(bounds.size.width, line),
        ..part(0., FOLD_Y, body_w, 0.)
    };
    window.paint_quad(fill(fold, shell(0.6)));
    window.paint_quad(quad(
        part((body_w - STRIP_W) / 2., 0., STRIP_W, STRIP_H),
        Corners {
            bottom_left: strip_radius,
            bottom_right: strip_radius,
            ..Corners::default()
        },
        shaded(0.78, 0.82),
        Edges {
            top: px(0.),
            right: line,
            bottom: line,
            left: line,
        },
        shell(0.35),
        BorderStyle::default(),
    ));
    window
        .paint_quad(outline(bounds, shell(0.55), BorderStyle::default()).corner_radii(body_radius));
}

#[cfg(test)]
mod tests {
    use openlogi_core::device::DeviceTransports;

    use super::*;

    fn model(model_ids: [u16; 3], extended_model_id: u8) -> DeviceModelInfo {
        DeviceModelInfo {
            entity_count: 4,
            serial_number: None,
            unit_id: [0; 4],
            transports: DeviceTransports::default(),
            model_ids,
            extended_model_id,
        }
    }

    #[test]
    fn every_mobi_fold_colour_and_edition_is_drawn() {
        for extended_model_id in [0, 1, 2, 4] {
            assert_eq!(
                DrawnMouse::for_model(&model([0xb045, 0, 0], extended_model_id)),
                Some(DrawnMouse::MobiFold)
            );
        }
        assert_eq!(
            DrawnMouse::for_model(&model([0xb047, 0, 0], 0)),
            Some(DrawnMouse::MobiFold)
        );
        // Its neighbours in the product-id range are other mice.
        for other in [0xb042, 0xb046, 0xb048] {
            assert_eq!(DrawnMouse::for_model(&model([other, 0, 0], 2)), None);
        }
    }

    #[test]
    fn mobi_fold_controls_sit_apart_on_its_touch_strip() {
        let hotspots = DrawnMouse::MobiFold.hotspots();
        let at = |button: ButtonId| {
            *hotspots
                .iter()
                .find(|hotspot| hotspot.id == button.into())
                .expect("the control is on the model")
        };
        let (back, forward) = (at(ButtonId::Back), at(ButtonId::Forward));
        assert_eq!(hotspots.len(), 2);
        assert!(
            forward.y + forward.h <= back.y,
            "Forward is in front of Back, and their targets do not overlap"
        );
    }
}
