use objc2_application_services::{AXError, AXUIElement};
use objc2_core_foundation::{CFRetained, CFString, Type as _};
use openlogi_core::app::ProcessId;

use super::ax::{attr_string, children, copy_attr};

/// Bundled so [`find_button`]'s argument list does not grow with the tree depth
/// it searches.
struct AxAttrs {
    role: CFRetained<CFString>,
    identifier: CFRetained<CFString>,
}

/// Retain the matching button independently of the parent arrays as we unwind.
fn find_button(
    el: &AXUIElement,
    target_ids: &[&str],
    attrs: &AxAttrs,
    depth: u8,
) -> Option<CFRetained<AXUIElement>> {
    if depth == 0 {
        return None;
    }
    if let Some(role) = attr_string(el, &attrs.role) {
        // Skip tab-bar subtrees before searching the toolbar.
        if matches!(
            role.as_str(),
            "AXSplitGroup" | "AXTabGroup" | "AXOpaqueProviderGroup" | "AXRadioButton"
        ) {
            return None;
        }
        if role == "AXButton" {
            return attr_string(el, &attrs.identifier)
                .as_deref()
                .is_some_and(|identifier| target_ids.contains(&identifier))
                .then(|| el.retain());
        }
    }
    children(el).find_map(|child| find_button(&child, target_ids, attrs, depth - 1))
}

/// Stable `AXIdentifier`s avoid localized descriptions and positional guesses.
/// All AppKit/AX work runs on the action worker, never in the event tap.
#[expect(unsafe_code, reason = "typed AX creation and action calls require FFI")]
pub(in crate::inject) fn ax_browser_navigate(forward: bool, pid: ProcessId) -> bool {
    use objc2::rc::autoreleasepool;

    let Ok(pid) = i32::try_from(pid.get()) else {
        return false;
    };
    let attr_focused_window = CFString::from_static_str("AXFocusedWindow");
    let attrs = AxAttrs {
        role: CFString::from_static_str("AXRole"),
        identifier: CFString::from_static_str("AXIdentifier"),
    };
    let ax_press = CFString::from_static_str("AXPress");
    let target_identifiers = if forward {
        ["ForwardButton", "BackForwardToolbarButton_Forward"]
    } else {
        ["BackButton", "BackForwardToolbarButton_Back"]
    };

    autoreleasepool(|pool| {
        if !safari_is_frontmost(pid, pool) {
            return None;
        }
        // SAFETY: pid identifies the live frontmost Safari process.
        let app = unsafe { AXUIElement::new_application(pid) };
        let window = copy_attr(&app, &attr_focused_window)?
            .downcast::<AXUIElement>()
            .ok()?;
        let button = find_button(&window, &target_identifiers, &attrs, 6);
        let result = button.map(|btn| {
            // AX traversal can block. Revalidate immediately before dispatch
            // so switching apps during the search cancels navigation.
            if !safari_is_frontmost(pid, pool) {
                return false;
            }
            // SAFETY: btn is a retained AXUIElement and ax_press is a valid string.
            unsafe { btn.perform_action(&ax_press) == AXError::Success }
        });

        match result {
            Some(true) => {
                tracing::debug!(forward, "AX browser navigate succeeded");
                Some(())
            }
            Some(false) => {
                tracing::debug!(forward, "AX browser navigate: AXPress failed");
                None
            }
            None => {
                tracing::debug!(forward, "AX browser navigate: button not found");
                None
            }
        }
    })
    .is_some()
}

#[expect(
    unsafe_code,
    reason = "NSString UTF-8 view borrows from the autorelease pool"
)]
fn safari_is_frontmost(pid: i32, pool: objc2::rc::AutoreleasePool<'_>) -> bool {
    objc2_app_kit::NSWorkspace::sharedWorkspace()
        .frontmostApplication()
        .is_some_and(|app| {
            app.processIdentifier() == pid
                && app.bundleIdentifier().is_some_and(|id| {
                    // SAFETY: the UTF-8 view is consumed before the pool drains.
                    unsafe { id.to_str(pool) == "com.apple.Safari" }
                })
        })
}
