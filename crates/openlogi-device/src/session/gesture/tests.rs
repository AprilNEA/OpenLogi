use hidpp::channel::HidppChannel;
use hidpp::device::Device;
use tokio::sync::{mpsc, oneshot};

use super::arm::{divert_controls, plan_diverts};
use super::*;
use crate::backend::NodeId;
use crate::channel::scripted::{ScriptedRawHidChannel, scripted_channel};
use crate::reprog_controls::RawControlEvent;
use crate::session::capture_restore::{
    ArmedReporting, CaptureStop, PointerDivert, ReprogRestore, divert_change, divert_keyboard_key,
    drop_listener_after, restore_after_stop, stop_for_current_publication, stop_for_dead_channel,
    undivert_change, undivert_keyboard_key, wait_for_channel_change,
};
use crate::session::restore::rollback_start;
use crate::{ChannelRegistry, DeviceIndex, DeviceRoute};

mod accumulator;
mod foreign_change;
mod gesture46;
mod main_wheel;
mod release;
mod restore;
mod session;
mod stop;
mod thumb_wheel;
mod wheel_hold;
mod wheel_release;

/// The host kernel diverts nothing on this route.
const TEST_ROUTE: DeviceRoute = DeviceRoute::Direct {
    vendor_id: 0x046d,
    product_id: 0xb35b,
};

const fn captured(cid: u16, button: ButtonId, role: CaptureRole) -> CapturedControl {
    CapturedControl {
        cid: ControlId(cid),
        button,
        role,
    }
}

/// Without the release of leaked diversions.
async fn arm_controls_into(
    device: &Device,
    chan: &Arc<HidppChannel>,
    slot: u8,
    spec: &CaptureSpec,
    armed: &mut ArmedControls,
) -> Result<(), CaptureError> {
    let plan = plan_diverts(device, chan, DeviceIndex::new(slot), spec, armed).await?;
    let route = if slot == 0xff {
        TEST_ROUTE
    } else {
        DeviceRoute::Bolt {
            receiver_uid: "capture-test".into(),
            slot,
        }
    };
    let shared = SharedChannel::new(Arc::clone(chan), route);
    divert_controls(device, &shared, spec, plan, armed).await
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
