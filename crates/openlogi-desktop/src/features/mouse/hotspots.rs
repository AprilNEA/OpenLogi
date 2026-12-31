//! Mouse hotspot geometry. Bounds are authored in model-local pixels (the
//! SVG canvas is 420×560 — see [`MOUSE_MODEL_SIZE`]) and
//! stored as plain `f32` tuples so this module stays purely data and doesn't
//! drag in `gpui` types.

use openlogi_core::binding::ButtonId;
use openlogi_core::device::Capabilities;

/// One visual target in the mouse diagram.
///
/// Most targets correspond to one physical button. Thumb-wheel rotation is a
/// single visual target backed by two directional bindings, so it has its own
/// identity rather than pretending to be either direction or the wheel click.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, derive_more::From)]
pub(crate) enum MouseControlId {
    Button(ButtonId),
    ThumbwheelRotation,
}

impl MouseControlId {
    /// Return the physical button when this target represents one.
    #[must_use]
    pub(crate) const fn button(self) -> Option<ButtonId> {
        match self {
            Self::Button(button) => Some(button),
            Self::ThumbwheelRotation => None,
        }
    }

    /// Collapse either live thumb-wheel direction into the one diagram target.
    #[must_use]
    pub(crate) const fn from_active_button(button: ButtonId) -> Self {
        match button {
            ButtonId::ThumbwheelScrollUp | ButtonId::ThumbwheelScrollDown => {
                Self::ThumbwheelRotation
            }
            _ => Self::Button(button),
        }
    }

    #[must_use]
    pub(crate) fn translation_key(self) -> &'static str {
        match self {
            Self::Button(button) => button.translation_key(),
            Self::ThumbwheelRotation => "pointer.thumb_wheel",
        }
    }
}

/// The size of the mouse model canvas. Hotspot coords are relative to this.
pub const MOUSE_MODEL_SIZE: (f32, f32) = (420., 560.);

/// Hotspot rectangle in mouse-model-local coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hotspot {
    pub(crate) id: MouseControlId,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Hotspot {
    /// Returns the center point — convenient for leader lines.
    #[inline]
    #[must_use]
    pub fn center(&self) -> (f32, f32) {
        (self.x + self.w * 0.5, self.y + self.h * 0.5)
    }
}

/// The body the synthetic silhouette draws for a mouse without a render.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum SilhouetteShape {
    /// A scroll wheel, and Back and Forward on the left side.
    #[default]
    Standard,
    /// A touch strip instead of the wheel, with Forward under its front half
    /// and Back under its rear half, and no side buttons.
    TouchStrip,
}

impl SilhouetteShape {
    /// The shape of the model with this HID++ model key.
    pub(super) fn for_model_key(model_key: &str) -> Self {
        match model_key {
            // Mobi Fold. The strip's buttons use the ordinary Back and Forward
            // control IDs, so nothing it reports gives their place away.
            "0b045" => Self::TouchStrip,
            _ => Self::Standard,
        }
    }
}

/// What the synthetic silhouette needs to know about a mouse without a render.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct FallbackModel {
    pub capabilities: Capabilities,
    pub shape: SilhouetteShape,
}

impl FallbackModel {
    /// Whether a completed control read showed that the mouse has no `button`.
    pub(super) fn lacks(self, button: ButtonId) -> bool {
        let present = match button {
            ButtonId::MiddleClick => self.capabilities.middle_button,
            ButtonId::DpiToggle => self.capabilities.dpi_button,
            ButtonId::GestureButton => self.capabilities.gesture_button,
            _ => None,
        };
        present == Some(false)
    }
}

/// The touch strip's `(x, y, w, h)` on [`SilhouetteShape::TouchStrip`], in
/// [`MOUSE_MODEL_SIZE`] coordinates.
pub(super) const TOUCH_STRIP: (f32, f32, f32, f32) = (190., 80., 40., 200.);

/// Move Back and Forward from the side onto the touch strip.
pub(super) fn place_on_touch_strip(hotspots: &mut [Hotspot]) {
    let (x, y, w, strip_h) = TOUCH_STRIP;
    let h = strip_h / 2.;
    for hotspot in hotspots {
        let y = match hotspot.id.button() {
            Some(ButtonId::Forward) => y,
            Some(ButtonId::Back) => y + h,
            _ => continue,
        };
        *hotspot = Hotspot {
            id: hotspot.id,
            x,
            y,
            w,
            h,
        };
    }
}

/// Where the silhouette places a G-series button it has no hotspot for, when
/// the mouse has no artwork: the wheel tilts beside the wheel, G7/G8 by the
/// left click, G9 behind the wheel and G6 on the side.
pub(super) fn gaming_fallback_hotspot(button: ButtonId) -> Option<Hotspot> {
    let (x, y, w, h) = match button {
        ButtonId::WheelTiltLeft => (138., 120., 38., 70.),
        ButtonId::WheelTiltRight => (244., 120., 38., 70.),
        ButtonId::G6 => (0., 360., 40., 50.),
        ButtonId::G7 => (100., 60., 50., 50.),
        ButtonId::G8 => (100., 120., 50., 50.),
        ButtonId::G9 => (185., 215., 50., 40.),
        _ => return None,
    };
    Some(Hotspot {
        id: button.into(),
        x,
        y,
        w,
        h,
    })
}

/// Fallback hotspot layout for the no-asset path (synthetic silhouette).
/// Primary L/R click are intentionally absent — Logi doesn't expose them
/// as remappable and we follow the same rule everywhere.
#[must_use]
pub fn default_hotspots(thumbwheel: bool) -> Vec<Hotspot> {
    let mut hotspots = vec![
        Hotspot {
            id: ButtonId::MiddleClick.into(),
            x: 180.,
            y: 110.,
            w: 60.,
            h: 90.,
        },
        // Logitech side buttons put Forward at the front and Back behind it
        // (the G302's own markers sit that way), and the silhouette's top is
        // the front, so Forward takes the upper slot.
        Hotspot {
            id: ButtonId::Forward.into(),
            x: 0.,
            y: 220.,
            w: 40.,
            h: 60.,
        },
        Hotspot {
            id: ButtonId::Back.into(),
            x: 0.,
            y: 290.,
            w: 40.,
            h: 60.,
        },
        Hotspot {
            id: ButtonId::DpiToggle.into(),
            x: 175.,
            y: 230.,
            w: 70.,
            h: 40.,
        },
        Hotspot {
            id: ButtonId::GestureButton.into(),
            x: 8.,
            y: 380.,
            w: 44.,
            h: 80.,
        },
    ];
    if thumbwheel {
        hotspots.push(Hotspot {
            id: MouseControlId::ThumbwheelRotation,
            x: 8.,
            y: 140.,
            w: 44.,
            h: 70.,
        });
    }
    hotspots
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_thumbwheel_directions_share_one_control() {
        assert_eq!(
            MouseControlId::from_active_button(ButtonId::ThumbwheelScrollUp),
            MouseControlId::ThumbwheelRotation
        );
        assert_eq!(
            MouseControlId::from_active_button(ButtonId::ThumbwheelScrollDown),
            MouseControlId::ThumbwheelRotation
        );
    }

    #[test]
    fn fallback_thumbwheel_is_capability_gated() {
        assert!(
            !default_hotspots(false)
                .iter()
                .any(|hotspot| { hotspot.id == MouseControlId::ThumbwheelRotation })
        );
        assert_eq!(
            default_hotspots(true)
                .iter()
                .filter(|hotspot| hotspot.id == MouseControlId::ThumbwheelRotation)
                .count(),
            1
        );
    }

    #[test]
    fn default_hotspots_put_forward_in_front_of_back() {
        let hotspots = default_hotspots(false);
        let y = |button| {
            hotspots
                .iter()
                .find(|hotspot| hotspot.id == MouseControlId::Button(button))
                .expect("both side buttons are present")
                .y
        };
        assert!(
            y(ButtonId::Forward) < y(ButtonId::Back),
            "the front side button is Forward on Logitech mice"
        );
    }

    #[test]
    fn default_hotspots_expose_the_gesture_button() {
        let hotspots = default_hotspots(false);
        assert!(
            hotspots
                .iter()
                .any(|h| { h.id == MouseControlId::Button(ButtonId::GestureButton) }),
            "the gesture button must be a mappable hotspot in the synthetic model"
        );
    }

    #[test]
    fn default_hotspots_omit_primary_clicks() {
        let hotspots = default_hotspots(false);
        assert!(
            !hotspots.iter().any(|h| {
                matches!(
                    h.id,
                    MouseControlId::Button(ButtonId::LeftClick | ButtonId::RightClick)
                )
            }),
            "primary clicks are not remappable and must stay out of the model"
        );
    }
}
