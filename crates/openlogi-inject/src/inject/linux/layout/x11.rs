//! The layout of an X11 session, read from the X server.

use x11rb::errors::ReplyError;
use x11rb::protocol::xinput::{ConnectionExt as _, Device, DeviceType};
use x11rb::xcb_ffi::XCBConnection;
use xkbcommon::xkb;

use super::ActiveKeymap;

/// `None` as well when there is no X server.
pub(super) fn active_keymap() -> Option<ActiveKeymap> {
    keymap_for(Some(crate::uinput::Device::ActionInjector.name()))
}

/// XTEST uses the core keyboard, not the uinput action device.
pub(super) fn text_keymap() -> Option<ActiveKeymap> {
    keymap_for(None)
}

fn keymap_for(device_name: Option<&str>) -> Option<ActiveKeymap> {
    let (connection, _) = XCBConnection::connect(None)
        .map_err(|e| tracing::debug!("no X server to read a keymap from: {e}"))
        .ok()?;
    if !setup_xkb(&connection) {
        tracing::debug!("the X server has no usable XKB extension");
        return None;
    }
    let core = xkb::x11::get_core_keyboard_device_id(&connection);
    let device = device_name
        .and_then(|name| {
            keyboard_id(&connection, name)
                .map_err(|e| tracing::debug!("listing the X11 keyboards failed: {e}"))
                .ok()
                .flatten()
        })
        .unwrap_or(core);
    read_keymap(&connection, device, core)
}

fn setup_xkb(connection: &XCBConnection) -> bool {
    let (mut major, mut minor, mut event, mut error) = (0, 0, 0, 0);
    xkb::x11::setup_xkb_extension(
        connection,
        xkb::x11::MIN_MAJOR_XKB_VERSION,
        xkb::x11::MIN_MINOR_XKB_VERSION,
        xkb::x11::SetupXkbExtensionFlags::NoFlags,
        &mut major,
        &mut minor,
        &mut event,
        &mut error,
    )
}

/// X keeps a keymap per device and applies the one of the device a key came
/// from, so this reads the map of `device`: a session that sets its layout once
/// at login leaves a later device on the server's default. The active layout is
/// the session's, which the `core` keyboard holds.
fn read_keymap(connection: &XCBConnection, device: i32, core: i32) -> Option<ActiveKeymap> {
    let keymap = xkb::x11::keymap_new_from_device(
        &xkb::Context::new(xkb::CONTEXT_NO_FLAGS),
        connection,
        device,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    );
    // The bindings wrap a failed read as a null pointer.
    if keymap.get_raw_ptr().is_null() {
        tracing::debug!(device, "the X server gave no keymap");
        return None;
    }
    let state = xkb::x11::state_new_from_device(&keymap, connection, core);
    let layout = if state.get_raw_ptr().is_null() {
        0
    } else {
        state.serialize_layout(xkb::STATE_LAYOUT_EFFECTIVE)
    };
    Some(ActiveKeymap { keymap, layout })
}

fn keyboard_id(connection: &XCBConnection, name: &str) -> Result<Option<i32>, ReplyError> {
    connection.xinput_xi_query_version(2, 0)?.reply()?;
    let devices = connection.xinput_xi_query_device(Device::ALL)?.reply()?;
    Ok(devices
        .infos
        .iter()
        .find(|info| info.type_ == DeviceType::SLAVE_KEYBOARD && info.name == name.as_bytes())
        .map(|info| i32::from(info.deviceid)))
}
