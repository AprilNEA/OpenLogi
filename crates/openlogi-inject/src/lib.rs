//! OS input-event synthesis split out of openlogi-core so the core stays platform- and IO-free.

mod inject;
#[cfg(target_os = "linux")]
pub mod uinput;

pub use inject::{
    DesktopSwitch, HeldChord, HeldGamepadButton, HeldMouseButton, Rumble, RumbleSink,
    SYNTHETIC_EVENT_USER_DATA, SmoothScrollPhase, VirtualGamepad, ax_navigate_browser, execute,
    flush_media, natural_scrolling, post_phased_scroll, post_scroll, post_smooth_scroll,
    press_gamepad_hold, press_hold, press_hold_modifier, press_mouse_hold, set_desktop_switch,
};

#[cfg(target_os = "linux")]
pub use inject::action_device_path;
#[doc(hidden)]
pub use inject::{MouseEdge, record_mouse_edges};
#[cfg(target_os = "macos")]
pub use inject::{
    VirtualKeyboard, is_virtual_keyboard_product, prepare_menu_shortcuts, zoom_gesture_engaged,
};
