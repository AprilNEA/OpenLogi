//! OS input-event synthesis split out of openlogi-core so the core stays platform- and IO-free.

mod inject;
#[cfg(target_os = "linux")]
pub mod uinput;

pub use inject::{
    DesktopSwitch, HeldChord, HeldMouseButton, KeyboardModifiers, SYNTHETIC_EVENT_USER_DATA,
    SmoothScrollPhase, ax_navigate_browser, execute, flush_media, natural_scrolling,
    post_phased_scroll, post_scroll, post_smooth_scroll, press_hold, press_hold_modifier,
    press_mouse_hold, set_desktop_switch,
};

#[cfg(target_os = "linux")]
pub use inject::action_device_path;
#[cfg(target_os = "macos")]
pub use inject::{
    JOINING_EVENT_USER_DATA, VirtualKeyboard, forget_keyboard_modifiers, is_synthetic_event,
    is_virtual_keyboard_product, join_keyboard_modifiers, keyboard_modifier_changed,
    prepare_menu_shortcuts, zoom_gesture_engaged_by,
};
#[doc(hidden)]
pub use inject::{MouseEdge, record_mouse_edges};
