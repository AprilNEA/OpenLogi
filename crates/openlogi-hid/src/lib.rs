//! `openlogi-device` over `async-hid`: this host's HID stack, and the wiring
//! that points the device layer at it.
//!
//! Everything that knows HID++ lives in `openlogi-device` and is handed a
//! backend. This crate is the backend — enumeration and opening through
//! `async-hid`, the Windows composite channel, macOS Input Monitoring, the
//! on-disk probe cache — plus [`host`], which supplies it to the entry points
//! so a caller who simply means "this machine" need not say so.
//!
//! The device layer's own types are re-exported unchanged, so a consumer
//! reaches for one path whether it is protocol or platform.

#![deny(missing_docs)]
#![deny(rustdoc::bare_urls)]
#![deny(rustdoc::broken_intra_doc_links)]

mod transport;

pub mod host;
pub mod lighting;
pub mod permissions;
pub mod probe_cache;
pub mod recording;

// `host` shadows the entry points that need a backend with versions that supply
// this host's; everything else is the same item under a shorter path.
pub use openlogi_device::*;
pub use openlogi_device::{backend, inventory, pairing, session, write};

pub use hidpp::feature::FeatureType;
pub use hidpp::feature::device_information::DeviceEntityType;
pub use host::{
    apply_litra, channel_pool, dump_features, dump_firmware_entities, dump_reprog_controls,
    dump_reprog_reporting, enumerate, enumerate_hid_only, enumerate_standalone, get_auto_sleep,
    get_backlight, get_dpi, get_dpi_info, get_eco_mode, get_equalizer, get_headset_tones,
    get_logi_voice, get_logi_voice_effects, get_mic_gain, get_microphone, get_onboard,
    get_pointer_scaling, get_scroll_wheel_mode, get_sidetone, get_smartshift_status,
    list_pairing_receivers, play_haptic, raw_feature_calls, read_battery_raw, read_litra_state,
    release_reprog_controls, set_auto_sleep, set_dpi, set_eco_mode, set_equalizer, set_fn_lock,
    set_headset_tones, set_keyboard_color, set_keyboard_color_with, set_logi_voice,
    set_logi_voice_effect, set_mic_gain, set_mute_led, set_pointer_scaling, set_scroll_inversion,
    set_scroll_resolution, set_scroll_wheel_mode, set_sidetone, set_smartshift,
    set_smartshift_sensitivity, set_smartshift_torque, toggle_smartshift, update_backlight,
    walk_per_key_zones, watch_button_spy, watch_hotplug, watch_litra,
};
pub use lighting::{set_keyboard_color_on, set_keyboard_color_with_on};
pub use probe_cache::FileProbeCacheStore;
