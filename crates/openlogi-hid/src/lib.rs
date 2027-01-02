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
    apply_litra, channel_pool, dump_features, dump_firmware_entities, dump_reprog_reporting,
    enumerate, enumerate_hid_only, enumerate_standalone, get_dpi, get_dpi_info,
    get_headphone_volume, get_mic_blend, get_mic_gain, get_mic_mute, get_mic_pattern, get_onboard,
    get_pointer_scaling, get_scroll_wheel_mode, get_sidetone, get_smartshift_status,
    raw_feature_calls, read_battery_raw, read_litra_state, release_reprog_controls, set_dpi,
    set_headphone_volume, set_keyboard_color_with, set_mic_blend, set_mic_gain, set_mic_mute,
    set_mic_pattern, set_pointer_scaling, set_scroll_resolution, set_sidetone, set_smartshift,
    set_smartshift_sensitivity, set_smartshift_torque, toggle_smartshift, walk_per_key_zones,
    watch_button_spy, watch_litra,
};
pub use probe_cache::FileProbeCacheStore;
