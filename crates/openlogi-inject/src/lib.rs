//! OS input-event synthesis split out of openlogi-core so the core stays platform- and IO-free.

mod inject;
#[cfg(target_os = "linux")]
pub mod uinput;

#[cfg(target_os = "windows")]
pub use inject::observe_physical_modifier_key;
#[cfg(target_os = "windows")]
pub use inject::physical_mouse_modifiers;
#[cfg(target_os = "windows")]
pub use inject::reset_physical_modifier_keys;
pub use inject::{
    DesktopSwitch, HeldChord, HeldMouseButton, SYNTHETIC_EVENT_USER_DATA, SmoothScrollPhase,
    ax_navigate_browser, execute, execute_with_modifier_mask, flush_media, natural_scrolling,
    post_phased_scroll, post_scroll, post_smooth_scroll, press_hold, press_hold_modifier,
    press_mouse_hold, set_desktop_switch, synthetic_modifiers,
};

#[cfg(target_os = "linux")]
pub use inject::action_device_path;
#[doc(hidden)]
pub use inject::{MouseEdge, record_mouse_edges};
#[cfg(target_os = "macos")]
pub use inject::{
    VirtualKeyboard, is_virtual_keyboard_product, prepare_menu_shortcuts, zoom_gesture_engaged,
};
