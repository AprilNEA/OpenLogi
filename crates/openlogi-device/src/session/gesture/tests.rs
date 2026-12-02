use hidpp::device::Device;
use tokio::sync::{mpsc, oneshot};

use super::accum::handle_reprog;
use super::arm::arm_controls_into;
use super::*;
use crate::backend::NodeId;
use crate::channel::scripted::{ScriptedRawHidChannel, scripted_channel};
use crate::reprog_controls::RawControlEvent;
use crate::session::capture_restore::{
    ArmedReporting, CaptureStop, PointerDivert, ReprogRestore, divert_change, divert_keyboard_key,
    drop_listener_after, release_unowned_diversion_change, restore_after_stop,
    stop_for_current_publication, stop_for_dead_channel, undivert_change, undivert_keyboard_key,
    wait_for_channel_change,
};
use crate::session::restore::rollback_start;
use crate::{ChannelRegistry, DeviceRoute};

mod accumulator;
mod foreign_change;
mod gesture46;
mod main_wheel;
mod restore;
mod session;
mod thumb_wheel;
mod unowned_diversion;
mod wheel_hold;

/// A route the host kernel never diverts controls on.
fn test_route() -> DeviceRoute {
    DeviceRoute::Unifying {
        receiver_uid: "gesture-test".into(),
        slot: 1,
    }
}

fn reporting(
    diverted: bool,
    remap: Option<reprog_controls::ControlId>,
) -> reprog_controls::CidReporting {
    reprog_controls::CidReporting {
        cid: reprog_controls::ControlId(reprog_controls::GESTURE_BUTTON_CID),
        diverted,
        persistently_diverted: true,
        force_raw_xy: true,
        raw_xy: true,
        remap,
        analytics_key_events: true,
        raw_wheel: true,
    }
}
