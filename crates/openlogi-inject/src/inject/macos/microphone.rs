//! Default input master mute through Core Audio.

use objc2_core_audio::{
    AudioObjectGetPropertyData, AudioObjectPropertyAddress, AudioObjectSetPropertyData,
    kAudioDevicePropertyMute, kAudioHardwarePropertyDefaultInputDevice,
    kAudioObjectPropertyElementMain, kAudioObjectPropertyScopeGlobal,
    kAudioObjectPropertyScopeInput, kAudioObjectSystemObject, kAudioObjectUnknown,
};
use std::ptr::{NonNull, null};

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
    let address = AudioObjectPropertyAddress {
        mSelector: kAudioHardwarePropertyDefaultInputDevice,
        mScope: kAudioObjectPropertyScopeGlobal,
        mElement: kAudioObjectPropertyElementMain,
    };
    let device = read(kAudioObjectSystemObject as u32, address)?;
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

pub(super) fn toggle() {
    if let Err(error) = toggle_inner() {
        tracing::warn!(%error, "could not toggle microphone mute");
    }
}
