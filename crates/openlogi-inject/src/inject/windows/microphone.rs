//! Default capture endpoint mute through Windows Core Audio.

use windows::Win32::{
    Media::Audio::{
        Endpoints::IAudioEndpointVolume, IMMDeviceEnumerator, MMDeviceEnumerator, eCapture,
        eMultimedia,
    },
    System::Com::{
        CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
    },
};

#[expect(unsafe_code, reason = "Windows Core Audio uses COM")]
fn toggle_inner() -> windows::core::Result<()> {
    // SAFETY: COM is initialized on this thread and uninitialized only if initialization succeeded.
    let initialized = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let owns_com = initialized.is_ok();
    // RPC_E_CHANGED_MODE means this thread already has a different COM apartment.
    if !owns_com && initialized.0 != 0x8001_0106_u32.cast_signed() {
        initialized.ok()?;
    }
    let result = (|| {
        // SAFETY: COM is initialized on this thread; interfaces stay in this apartment.
        unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = enumerator.GetDefaultAudioEndpoint(eCapture, eMultimedia)?;
            let volume: IAudioEndpointVolume = device.Activate(CLSCTX_ALL, None)?;
            let muted = volume.GetMute()?.as_bool();
            volume.SetMute(!muted, std::ptr::null())
        }
    })();
    if owns_com {
        // SAFETY: balances this function's successful CoInitializeEx on the same thread.
        unsafe {
            CoUninitialize();
        }
    }
    result
}

pub(super) fn toggle() {
    if let Err(error) = super::super::serialize_microphone_toggle(toggle_inner) {
        tracing::warn!(%error, "could not toggle microphone mute");
    }
}
