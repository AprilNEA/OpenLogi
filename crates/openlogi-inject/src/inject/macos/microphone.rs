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

trait MicrophoneBackend {
    fn default_input(&mut self) -> Result<u32, String>;
    fn read_mute(&mut self, device: u32) -> Result<bool, String>;
    fn write_mute(&mut self, device: u32, muted: bool) -> Result<(), String>;
    fn system_listener(&mut self) -> bool;
    fn device_listener(&mut self, device: u32, operation: ListenerOperation) -> bool;
}

struct CoreAudio;

impl MicrophoneBackend for CoreAudio {
    fn default_input(&mut self) -> Result<u32, String> {
        default_input()
    }
    fn read_mute(&mut self, device: u32) -> Result<bool, String> {
        Ok(read(device, mute_address())? != 0)
    }
    fn write_mute(&mut self, device: u32, muted: bool) -> Result<(), String> {
        write_mute(device, muted)
    }
    fn system_listener(&mut self) -> bool {
        listen(
            kAudioObjectSystemObject as u32,
            default_address(),
            ListenerOperation::Register,
        )
    }
    fn device_listener(&mut self, device: u32, operation: ListenerOperation) -> bool {
        listen(device, mute_address(), operation)
    }
}

impl Listeners {
    /// Follow the current input and retry any failed listener operation.
    fn listen_to(&mut self, backend: &mut impl MicrophoneBackend, device: u32) {
        if !self.system {
            self.system = backend.system_listener();
        }
        if self.device != Some(device) {
            if let Some(old) = self.device {
                if !backend.device_listener(old, ListenerOperation::Remove) {
                    return;
                }
                self.device = None;
            }
            if backend.device_listener(device, ListenerOperation::Register) {
                self.device = Some(device);
            }
        }
    }
}

fn read_muted(
    backend: &mut impl MicrophoneBackend,
    listeners: &mut Listeners,
) -> Result<bool, String> {
    let device = backend.default_input()?;
    listeners.listen_to(backend, device);
    // Recheck the default after registering, to close the device-switch race.
    let current = backend.default_input()?;
    if current != device {
        listeners.listen_to(backend, current);
    }
    backend.read_mute(current)
}

fn toggle_with(backend: &mut impl MicrophoneBackend) -> Result<(), String> {
    let device = backend.default_input()?;
    let muted = backend.read_mute(device)?;
    backend.write_mute(device, !muted)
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
fn write_mute(device: u32, muted: bool) -> Result<(), String> {
    let mut value = u32::from(muted);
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
    let mut listeners = LISTENERS.lock().unwrap_or_else(PoisonError::into_inner);
    read_muted(&mut CoreAudio, &mut listeners)
}

pub(super) fn toggle() {
    if let Err(error) = super::super::serialize_microphone_toggle(|| toggle_with(&mut CoreAudio)) {
        tracing::warn!(%error, "could not toggle microphone mute");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeBackend {
        devices: std::collections::VecDeque<Result<u32, String>>,
        muted: Result<bool, String>,
        writes: Vec<(u32, bool)>,
        operations: Vec<(u32, bool)>,
        system_ok: bool,
        listener_ok: bool,
    }

    impl MicrophoneBackend for FakeBackend {
        fn default_input(&mut self) -> Result<u32, String> {
            self.devices.pop_front().expect("scripted lookup")
        }
        fn read_mute(&mut self, _: u32) -> Result<bool, String> {
            self.muted.clone()
        }
        fn write_mute(&mut self, device: u32, muted: bool) -> Result<(), String> {
            self.writes.push((device, muted));
            Ok(())
        }
        fn system_listener(&mut self) -> bool {
            self.system_ok
        }
        fn device_listener(&mut self, device: u32, operation: ListenerOperation) -> bool {
            self.operations
                .push((device, matches!(operation, ListenerOperation::Register)));
            self.listener_ok
        }
    }

    fn fake(devices: &[u32]) -> FakeBackend {
        FakeBackend {
            devices: devices.iter().copied().map(Ok).collect(),
            muted: Ok(false),
            system_ok: true,
            listener_ok: true,
            writes: vec![],
            operations: vec![],
        }
    }

    #[test]
    fn follows_default_input_switch_during_listener_registration() {
        let mut backend = fake(&[1, 2]);
        let mut listeners = Listeners {
            system: false,
            device: None,
        };
        assert!(!read_muted(&mut backend, &mut listeners).unwrap());
        assert_eq!(listeners.device, Some(2));
        assert_eq!(backend.operations, [(1, true), (1, false), (2, true)]);
    }

    #[test]
    fn retries_failed_listener_changes() {
        let mut backend = fake(&[]);
        let mut listeners = Listeners {
            system: false,
            device: Some(1),
        };
        backend.system_ok = false;
        backend.listener_ok = false;
        listeners.listen_to(&mut backend, 2);
        assert!(!listeners.system);
        assert_eq!(listeners.device, Some(1));
        backend.system_ok = true;
        backend.listener_ok = true;
        listeners.listen_to(&mut backend, 2);
        assert!(listeners.system);
        assert_eq!(listeners.device, Some(2));
        assert_eq!(backend.operations, [(1, false), (1, false), (2, true)]);
    }

    #[test]
    fn failed_listener_registration_is_retried() {
        let mut backend = fake(&[]);
        let mut listeners = Listeners {
            system: true,
            device: None,
        };
        backend.listener_ok = false;
        listeners.listen_to(&mut backend, 3);
        assert_eq!(listeners.device, None);
        backend.listener_ok = true;
        listeners.listen_to(&mut backend, 3);
        assert_eq!(listeners.device, Some(3));
        assert_eq!(backend.operations, [(3, true), (3, true)]);
    }

    #[test]
    fn failed_reads_do_not_write_and_successful_toggle_writes_inverse() {
        let mut backend = fake(&[4, 4]);
        backend.muted = Err("read failed".into());
        assert!(toggle_with(&mut backend).is_err());
        assert!(backend.writes.is_empty());
        backend.muted = Ok(true);
        toggle_with(&mut backend).unwrap();
        assert_eq!(backend.writes, [(4, false)]);
    }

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
