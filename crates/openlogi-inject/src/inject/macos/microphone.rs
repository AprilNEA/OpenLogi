//! Default input master mute through Core Audio.

use objc2_core_audio::{
    AudioObjectAddPropertyListener, AudioObjectGetPropertyData, AudioObjectPropertyAddress,
    AudioObjectRemovePropertyListener, AudioObjectSetPropertyData, kAudioDevicePropertyMute,
    kAudioHardwarePropertyDefaultInputDevice, kAudioObjectPropertyElementMain,
    kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyScopeInput, kAudioObjectSystemObject,
    kAudioObjectUnknown,
};
use std::ptr::{NonNull, null, null_mut};
use std::sync::{Mutex, PoisonError};
use tokio::sync::Notify;

static CHANGED: Notify = Notify::const_new();
static LISTENERS: Mutex<Listeners> = Mutex::new(Listeners {
    system: false,
    device: None,
});

struct Listeners {
    system: bool,
    device: Option<u32>,
}

#[expect(
    unsafe_code,
    reason = "Core Audio calls this listener for registered properties"
)]
unsafe extern "C-unwind" fn changed(
    _object: u32,
    _count: u32,
    _addresses: NonNull<AudioObjectPropertyAddress>,
    _context: *mut std::ffi::c_void,
) -> i32 {
    CHANGED.notify_one();
    0
}

#[derive(Clone, Copy)]
enum ListenerOperation {
    Register,
    Remove,
}

#[expect(unsafe_code, reason = "Core Audio listener registration requires FFI")]
fn listen(
    object: u32,
    mut address: AudioObjectPropertyAddress,
    operation: ListenerOperation,
) -> bool {
    // SAFETY: address is valid for the call, the static callback retains no context,
    // and both operations use the same object, address and callback.
    let status = unsafe {
        if matches!(operation, ListenerOperation::Register) {
            AudioObjectAddPropertyListener(
                object,
                NonNull::from(&mut address),
                Some(changed),
                null_mut(),
            )
        } else {
            AudioObjectRemovePropertyListener(
                object,
                NonNull::from(&mut address),
                Some(changed),
                null_mut(),
            )
        }
    };
    status == 0
}

fn default_address() -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        mSelector: kAudioHardwarePropertyDefaultInputDevice,
        mScope: kAudioObjectPropertyScopeGlobal,
        mElement: kAudioObjectPropertyElementMain,
    }
}

/// Ensure listeners follow the current input before reading its state.
fn listen_to(device: u32) {
    let mut listeners = LISTENERS.lock().unwrap_or_else(PoisonError::into_inner);
    if !listeners.system {
        listeners.system = listen(
            kAudioObjectSystemObject as u32,
            default_address(),
            ListenerOperation::Register,
        );
    }
    if listeners.device != Some(device) {
        if let Some(old) = listeners.device.take() {
            let _ = listen(old, mute_address(), ListenerOperation::Remove);
        }
        if listen(device, mute_address(), ListenerOperation::Register) {
            listeners.device = Some(device);
        }
    }
}

/// Wait for a Core Audio default-input or input-mute notification.
pub(crate) async fn changed_notification() {
    CHANGED.notified().await;
}

#[expect(unsafe_code, reason = "Core Audio property access requires FFI")]
fn read(object: u32, mut address: AudioObjectPropertyAddress) -> Result<u32, String> {
    let mut value = 0_u32;
    let mut size = 4_u32;
    // SAFETY: the address, size, and output point to valid values for the duration of the call.
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&mut address),
            0,
            null(),
            NonNull::from(&mut size),
            NonNull::from(&mut value).cast(),
        )
    };
    if status == 0 && size == 4 {
        Ok(value)
    } else {
        Err(format!("Core Audio read failed: {status}, size {size}"))
    }
}

fn default_input() -> Result<u32, String> {
    let device = read(kAudioObjectSystemObject as u32, default_address())?;
    if device == kAudioObjectUnknown {
        Err("no default input device".into())
    } else {
        Ok(device)
    }
}

fn mute_address() -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        mSelector: kAudioDevicePropertyMute,
        mScope: kAudioObjectPropertyScopeInput,
        mElement: kAudioObjectPropertyElementMain,
    }
}

#[expect(unsafe_code, reason = "Core Audio property access requires FFI")]
fn toggle_inner() -> Result<(), String> {
    let device = default_input()?;
    let mut value = u32::from(read(device, mute_address())? == 0);
    let mut address = mute_address();
    // SAFETY: the property address and input value remain valid for the duration of the call.
    let status = unsafe {
        AudioObjectSetPropertyData(
            device,
            NonNull::from(&mut address),
            0,
            null(),
            4,
            NonNull::from(&mut value).cast(),
        )
    };
    if status == 0 {
        Ok(())
    } else {
        Err(format!("Core Audio mute failed: {status}"))
    }
}

/// Read the default input master mute state.
pub(crate) fn muted() -> Result<bool, String> {
    let device = default_input()?;
    listen_to(device);
    // Recheck the default after registering, to close the device-switch race.
    let current = default_input()?;
    if current != device {
        listen_to(current);
    }
    Ok(read(current, mute_address())? != 0)
}

pub(super) fn toggle() {
    if let Err(error) = super::super::serialize_microphone_toggle(toggle_inner) {
        tracing::warn!(%error, "could not toggle microphone mute");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[expect(
        unsafe_code,
        reason = "exercise the Core Audio callback with a valid property address"
    )]
    async fn external_property_notification_wakes_the_observer() {
        let mut address = mute_address();
        // SAFETY: the callback ignores the supplied address and context; the
        // address is valid and no native device or listener is required.
        unsafe { changed(1, 1, NonNull::from(&mut address), null_mut()) };
        tokio::time::timeout(std::time::Duration::from_secs(1), changed_notification())
            .await
            .expect("a Core Audio notification wakes the observer");
    }
}
