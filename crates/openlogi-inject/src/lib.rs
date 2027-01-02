//! OS input-event synthesis split out of openlogi-core so the core stays platform- and IO-free.

mod inject;
#[cfg(target_os = "linux")]
pub mod uinput;

pub use inject::{
    DesktopSwitch, HeldChord, HeldMouseButton, SYNTHETIC_EVENT_USER_DATA, SmoothScrollPhase,
    TrackpadDrag, TrackpadGlide, ax_navigate_browser, execute, flush_media, flush_text,
    natural_scrolling, post_phased_scroll, post_scroll, post_smooth_scroll, press_hold,
    press_hold_modifier, press_mouse_hold, set_desktop_switch, tap_under_held_modifiers,
};

#[cfg(target_os = "linux")]
pub use inject::action_device_path;
#[doc(hidden)]
pub use inject::{MouseEdge, record_mouse_edges};
#[cfg(target_os = "macos")]
pub use inject::{
    VirtualKeyboard, is_virtual_keyboard_product, prepare_menu_shortcuts, zoom_gesture_engaged_by,
    zoom_gesture_engaged_while,
};

/// Read the macOS default input master mute state.
#[cfg(target_os = "macos")]
pub fn microphone_muted() -> Result<bool, std::io::Error> {
    inject::microphone_muted().map_err(std::io::Error::other)
}

/// Wait for a macOS Core Audio input-device or mute-property change.
#[cfg(target_os = "macos")]
pub async fn microphone_changed() {
    inject::microphone_changed().await;
}
