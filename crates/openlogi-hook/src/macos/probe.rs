//! Global display points are the desktop space here, so the cursor position
//! needs no conversion.

use std::io;

use objc2_core_foundation::{CGPoint, CGRect};
use objc2_core_graphics::{
    CGAssociateMouseAndMouseCursorPosition, CGDirectDisplayID, CGDisplayBounds, CGError,
    CGEventSource, CGEventSourceStateID, CGGetActiveDisplayList, CGWarpMouseCursorPosition,
};
use tracing::debug;

use super::translate::modifiers_from_flags;
use crate::{
    CursorPosition, DesktopPoint, DisplayBounds, HookBackend, KeyModifiers, PointerProbe,
    PointerState, Sighting, WarpError,
};

/// macOS supports far fewer.
const MAX_DISPLAYS: u32 = 32;

/// Core Graphics needs no connection, so it holds nothing.
pub(crate) struct Probe;

impl PointerProbe for Probe {
    fn observe(&mut self) -> Option<Sighting> {
        let CursorPosition::Logical { x, y } = <super::Backend as HookBackend>::cursor_position()?
        else {
            return None;
        };
        Some(Sighting::At(PointerState {
            position: DesktopPoint { x, y },
            modifiers: Some(held_modifiers()),
        }))
    }

    fn displays(&mut self) -> Vec<DisplayBounds> {
        let mut ids = [CGDirectDisplayID::default(); MAX_DISPLAYS as usize];
        let mut count = 0_u32;
        // SAFETY: `ids` has room for `MAX_DISPLAYS` ids and `count` is a live
        // `u32`; both outlive the call, which writes at most that many ids.
        let error =
            unsafe { CGGetActiveDisplayList(MAX_DISPLAYS, ids.as_mut_ptr(), &raw mut count) };
        if error != CGError::Success {
            debug!(code = error.0, "listing active displays failed");
            return Vec::new();
        }
        ids.iter()
            .take(count as usize)
            .map(|&id| bounds(CGDisplayBounds(id)))
            .collect()
    }

    fn warp(&mut self, to: DesktopPoint) -> Result<(), WarpError> {
        check(CGWarpMouseCursorPosition(CGPoint::new(to.x, to.y)))?;
        // Re-associate the mouse with the cursor so the next hardware motion
        // moves the cursor from the new position. Whether a warp alone ever
        // leaves them dissociated here is unverified; the call is harmless
        // when they already are associated.
        check(CGAssociateMouseAndMouseCursorPosition(true))
    }
}

/// The modifier keys held right now, from the HID system state. A plain
/// read: safe to call from the tap callback.
pub(crate) fn held_modifiers() -> KeyModifiers {
    modifiers_from_flags(CGEventSource::flags_state(CGEventSourceStateID::HIDSystemState).bits())
}

fn bounds(rect: CGRect) -> DisplayBounds {
    DisplayBounds {
        x: rect.origin.x,
        y: rect.origin.y,
        width: rect.size.width,
        height: rect.size.height,
    }
}

fn check(error: CGError) -> Result<(), WarpError> {
    if error == CGError::Success {
        Ok(())
    } else {
        Err(WarpError::Rejected(io::Error::other(format!(
            "Core Graphics error {}",
            error.0
        ))))
    }
}

#[cfg(test)]
mod tests {
    use objc2_core_graphics::CGEventFlags;

    use super::modifiers_from_flags;
    use crate::KeyModifiers;

    #[test]
    fn each_modifier_flag_maps_to_its_own_key() {
        let flags = CGEventFlags::MaskShift | CGEventFlags::MaskCommand;

        assert_eq!(
            modifiers_from_flags(flags.bits()),
            KeyModifiers {
                shift: true,
                control: false,
                option: false,
                command: true,
            }
        );
        assert_eq!(
            modifiers_from_flags((CGEventFlags::MaskControl | CGEventFlags::MaskAlternate).bits()),
            KeyModifiers {
                shift: false,
                control: true,
                option: true,
                command: false,
            }
        );
        assert!(modifiers_from_flags(CGEventFlags::empty().bits()).is_empty());
    }
}
