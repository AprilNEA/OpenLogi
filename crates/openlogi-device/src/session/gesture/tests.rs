use hidpp::device::Device;
use tokio::sync::{mpsc, oneshot, watch};

use super::accum::handle_reprog;
use super::arm::arm_controls_into;
use super::*;
use crate::SharedChannel;
use crate::backend::NodeId;
use crate::channel::scripted::{ScriptedRawHidChannel, scripted_channel};
use crate::reprog_controls::RawControlEvent;
use crate::session::capture_restore::{
    ArmedReporting, CaptureStop, PointerDivert, ReprogRestore, divert_change, divert_keyboard_key,
    drop_listener_after, restore_after_stop, stop_for_current_publication, stop_for_dead_channel,
    undivert_change, undivert_keyboard_key, wait_for_channel_change,
};
use crate::session::restore::rollback_start;
use crate::{ChannelRegistry, DeviceRoute};

mod accumulator;
mod foreign_change;
mod gesture46;
mod main_wheel;
mod reload;
mod restore;
mod session;
mod thumb_wheel;
mod wheel_hold;

/// A capture over `armed` whose owner never asks for another spec.
async fn gesture_capture(armed: ArmedControls) -> GestureCapture {
    let (raw, _) = ScriptedRawHidChannel::with_dynamic_responder(|_| Some(vec![0; 20]));
    let channel = scripted_channel(raw).await;
    let shared = SharedChannel::new(
        channel,
        DeviceRoute::Direct {
            vendor_id: 0x046d,
            product_id: 0xb034,
        },
    );
    GestureCapture::new(
        armed,
        CaptureSpec::default(),
        watch::channel(CaptureSpec::default()).1,
        mpsc::unbounded_channel().0,
        shared,
    )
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
