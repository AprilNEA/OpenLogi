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

trait EndpointBackend {
    type Endpoint;
    type Error;
    fn default_endpoint(&mut self) -> Result<Self::Endpoint, Self::Error>;
    fn read_mute(&mut self, endpoint: &Self::Endpoint) -> Result<bool, Self::Error>;
    fn write_mute(&mut self, endpoint: &Self::Endpoint, muted: bool) -> Result<(), Self::Error>;
}

fn toggle_with<B: EndpointBackend>(backend: &mut B) -> Result<(), B::Error> {
    let endpoint = backend.default_endpoint()?;
    let muted = backend.read_mute(&endpoint)?;
    backend.write_mute(&endpoint, !muted)
}

struct CoreAudio;

#[expect(unsafe_code, reason = "Windows Core Audio uses COM")]
impl EndpointBackend for CoreAudio {
    type Endpoint = IAudioEndpointVolume;
    type Error = windows::core::Error;

    fn default_endpoint(&mut self) -> Result<Self::Endpoint, Self::Error> {
        // SAFETY: the caller has initialized COM and retains these objects in the apartment.
        unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = enumerator.GetDefaultAudioEndpoint(eCapture, eMultimedia)?;
            device.Activate(CLSCTX_ALL, None)
        }
    }
    fn read_mute(&mut self, endpoint: &Self::Endpoint) -> Result<bool, Self::Error> {
        // SAFETY: the endpoint belongs to the caller's initialized COM apartment.
        unsafe { endpoint.GetMute().map(windows::core::BOOL::as_bool) }
    }
    fn write_mute(&mut self, endpoint: &Self::Endpoint, muted: bool) -> Result<(), Self::Error> {
        // SAFETY: the endpoint belongs to the caller's initialized COM apartment.
        unsafe { endpoint.SetMute(muted, std::ptr::null()) }
    }
}

#[expect(unsafe_code, reason = "Windows Core Audio uses COM")]
fn toggle_inner() -> windows::core::Result<()> {
    // SAFETY: COM is initialized on this thread and uninitialized only if initialization succeeded.
    let initialized = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let owns_com = initialized.is_ok();
    // RPC_E_CHANGED_MODE means this thread already has a different COM apartment.
    if !owns_com && initialized.0 != 0x8001_0106_u32.cast_signed() {
        initialized.ok()?;
    }
    let result = toggle_with(&mut CoreAudio);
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

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake {
        endpoint: Result<u8, &'static str>,
        muted: Result<bool, &'static str>,
        writes: Vec<(u8, bool)>,
    }
    impl EndpointBackend for Fake {
        type Endpoint = u8;
        type Error = &'static str;
        fn default_endpoint(&mut self) -> Result<u8, Self::Error> {
            self.endpoint
        }
        fn read_mute(&mut self, _: &u8) -> Result<bool, Self::Error> {
            self.muted
        }
        fn write_mute(&mut self, endpoint: &u8, muted: bool) -> Result<(), Self::Error> {
            self.writes.push((*endpoint, muted));
            Ok(())
        }
    }

    #[test]
    fn endpoint_lookup_and_reads_gate_mute_writes() {
        let mut backend = Fake {
            endpoint: Err("no endpoint"),
            muted: Ok(false),
            writes: vec![],
        };
        assert_eq!(toggle_with(&mut backend), Err("no endpoint"));
        backend.endpoint = Ok(9);
        backend.muted = Err("read failed");
        assert_eq!(toggle_with(&mut backend), Err("read failed"));
        assert!(backend.writes.is_empty());
        backend.muted = Ok(true);
        toggle_with(&mut backend).unwrap();
        assert_eq!(backend.writes, [(9, false)]);
    }
}
