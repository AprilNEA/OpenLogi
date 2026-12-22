//! Host OS audio-endpoint controls for headsets (Windows Core Audio / WASAPI).
//!
//! Reads and updates the matching headset's real OS playback volume/mute,
//! microphone input gain/mute, live peak meter, installed APO labels
//! (read-only), and an in-memory WASAPI record-and-playback mic test.
//! Non-Windows platforms compile to clean no-op stubs.

use std::sync::{Arc, Mutex, PoisonError};

/// Volume (`0..=100` %) and mute state for one OS audio endpoint.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EndpointVolume {
    pub volume: u8,
    pub muted: bool,
}

/// Snapshot of a headset's host OS playback and microphone endpoints.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HostAudioState {
    /// Matching playback endpoint volume/mute, if found on this host.
    pub output: Option<EndpointVolume>,
    /// Matching microphone (capture) endpoint volume/mute, if found.
    pub mic: Option<EndpointVolume>,
    /// Instantaneous microphone peak level (`0.0..=1.0`).
    pub mic_peak: f32,
    /// Read-only name of any playback audio enhancement APO installed on the
    /// endpoint (for example `Logitech HX2E Surround Sound Effect`).
    pub surround_apo_name: Option<String>,
    /// Read-only name of any capture audio enhancement APO installed on the
    /// endpoint (for example `Logitech Blue VO!CE Effect`).
    pub voice_apo_name: Option<String>,
}

/// Typed failure reason for the microphone test, translated in the view via
/// catalog keys so native OS error strings never leak untranslated copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MicTestError {
    #[cfg_attr(
        target_os = "windows",
        expect(dead_code, reason = "constructed by non-Windows platform stubs")
    )]
    UnsupportedPlatform,
    EndpointMissing,
    EndpointAmbiguous,
    AudioSystemFailed(String),
}

/// Why resolving a physical audio endpoint failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EndpointLookupError {
    Missing,
    Ambiguous,
}

impl From<EndpointLookupError> for MicTestError {
    fn from(value: EndpointLookupError) -> Self {
        match value {
            EndpointLookupError::Missing => Self::EndpointMissing,
            EndpointLookupError::Ambiguous => Self::EndpointAmbiguous,
        }
    }
}

/// Candidate endpoint metadata used by the pure matcher and its unit tests.
#[cfg(any(target_os = "windows", test))]
#[derive(Debug, Clone, PartialEq, Eq)]
struct EndpointCandidate {
    id: String,
    iface_name: String,
    friendly_name: String,
    desc_name: String,
}

/// Select the unique highest-ranked audio endpoint matching `device_name`.
///
/// Returns [`EndpointLookupError::Ambiguous`] if two or more endpoints tie at
/// the highest match rank so the app never silently targets the wrong device.
#[cfg(any(target_os = "windows", test))]
fn select_endpoint_candidate(
    candidates: &[EndpointCandidate],
    device_name: &str,
) -> Result<usize, EndpointLookupError> {
    let needle = device_name.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return Err(EndpointLookupError::Missing);
    }
    let mut best_rank = 0_u8;
    let mut best_idx: Option<usize> = None;
    let mut tied = false;

    for (idx, c) in candidates.iter().enumerate() {
        let iface = c.iface_name.to_ascii_lowercase();
        let friendly = c.friendly_name.to_ascii_lowercase();
        let desc = c.desc_name.to_ascii_lowercase();
        let rank = if iface.contains("logitech") && iface.contains(&needle) {
            3
        } else if iface.contains(&needle) {
            2
        } else if friendly.contains(&needle) || desc.contains(&needle) {
            // Demote virtual audio bridges when a real USB DAC exists.
            u8::from(!(iface.contains("virtual") || friendly.contains("virtual")))
        } else {
            0
        };
        if rank == 0 {
            continue;
        }
        if rank > best_rank {
            best_rank = rank;
            best_idx = Some(idx);
            tied = false;
        } else if rank == best_rank {
            tied = true;
        }
    }

    match (best_idx, tied) {
        (Some(_), true) => Err(EndpointLookupError::Ambiguous),
        (Some(idx), false) => Ok(idx),
        (None, _) => Err(EndpointLookupError::Missing),
    }
}

/// Cached endpoint IDs for one device name.
#[cfg(any(target_os = "windows", test))]
#[derive(Clone, Default)]
struct CachedEndpoints {
    render_id: Option<String>,
    capture_id: Option<String>,
    surround_apo: Option<String>,
    voice_apo: Option<String>,
}

/// Only reuse a cached lookup when **both** playback and capture IDs were
/// found and are still live. A partial hit (e.g. playback-only while the mic
/// was disabled) must re-enumerate so newly enabled sides are discovered.
#[cfg(any(target_os = "windows", test))]
const fn should_reuse_cached(
    entry: &CachedEndpoints,
    render_live: bool,
    capture_live: bool,
) -> bool {
    entry.render_id.is_some() && entry.capture_id.is_some() && render_live && capture_live
}

/// Lifecycle of the in-memory WASAPI microphone test ("Test Mic").
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MicTestPhase {
    #[default]
    Idle,
    Recording {
        elapsed_ms: u32,
    },
    Stopping,
    Ready {
        total_ms: u32,
    },
    Playing {
        elapsed_ms: u32,
        total_ms: u32,
    },
}

/// Immutable view snapshot of [`MicTester`].
#[derive(Debug, Clone, PartialEq)]
pub struct MicTestSnapshot {
    pub phase: MicTestPhase,
    pub live_peak: f32,
    pub has_clip: bool,
    pub last_error: Option<MicTestError>,
}

/// Captured mono audio clip kept purely in memory for mic testing.
#[derive(Debug, Clone)]
struct RecordedClip {
    sample_rate: u32,
    samples: Vec<f32>,
}

impl RecordedClip {
    fn duration_ms(&self) -> u32 {
        if self.sample_rate == 0 {
            return 0;
        }
        let ms = (self.samples.len() as u64)
            .saturating_mul(1000)
            .checked_div(u64::from(self.sample_rate))
            .unwrap_or(0);
        u32::try_from(ms).unwrap_or(u32::MAX)
    }
}

/// Single state-machine representation owning the active session, recorded
/// clip, live peak meter, and latest error together.
#[derive(Debug)]
enum MicTestState {
    Idle {
        clip: Option<RecordedClip>,
        last_error: Option<MicTestError>,
    },
    Recording {
        session: u64,
        elapsed_ms: u32,
        live_peak: f32,
    },
    Stopping {
        session: u64,
        prev_clip: Option<RecordedClip>,
    },
    Playing {
        session: u64,
        clip: RecordedClip,
        elapsed_ms: u32,
        live_peak: f32,
    },
}

impl Default for MicTestState {
    fn default() -> Self {
        Self::Idle {
            clip: None,
            last_error: None,
        }
    }
}

#[derive(Default)]
struct MicTesterInner {
    next_session: u64,
    state: MicTestState,
}

impl MicTesterInner {
    fn mint_session(&mut self) -> u64 {
        self.next_session = self.next_session.wrapping_add(1);
        self.next_session
    }

    fn begin_record(&mut self) -> u64 {
        let session = self.mint_session();
        self.state = MicTestState::Recording {
            session,
            elapsed_ms: 0,
            live_peak: 0.0,
        };
        session
    }

    fn begin_play(&mut self) -> Option<(u64, RecordedClip)> {
        let clip = match &self.state {
            MicTestState::Idle {
                clip: Some(clip), ..
            } if clip.duration_ms() > 0 => clip.clone(),
            _ => return None,
        };
        let session = self.mint_session();
        self.state = MicTestState::Playing {
            session,
            clip: clip.clone(),
            elapsed_ms: 0,
            live_peak: 0.0,
        };
        Some((session, clip))
    }

    fn stop(&mut self) {
        let current = std::mem::take(&mut self.state);
        self.state = match current {
            MicTestState::Recording { session, .. } => MicTestState::Stopping {
                session,
                prev_clip: None,
            },
            MicTestState::Playing { session, clip, .. } => MicTestState::Stopping {
                session,
                prev_clip: Some(clip),
            },
            other => other,
        };
    }

    fn is_active(&self, session: u64) -> bool {
        matches!(
            self.state,
            MicTestState::Recording { session: s, .. } | MicTestState::Playing { session: s, .. }
                if s == session
        )
    }

    fn update_record_progress(&mut self, session: u64, elapsed_ms: u32, live_peak: f32) {
        if let MicTestState::Recording {
            session: s,
            elapsed_ms: e,
            live_peak: p,
        } = &mut self.state
            && *s == session
        {
            *e = elapsed_ms;
            *p = live_peak.clamp(0.0, 1.0);
        }
    }

    fn update_play_progress(&mut self, session: u64, elapsed_ms: u32, live_peak: f32) {
        if let MicTestState::Playing {
            session: s,
            elapsed_ms: e,
            live_peak: p,
            ..
        } = &mut self.state
            && *s == session
        {
            *e = elapsed_ms;
            *p = live_peak.clamp(0.0, 1.0);
        }
    }

    fn finish_record(&mut self, session: u64, result: Result<RecordedClip, MicTestError>) {
        match &self.state {
            MicTestState::Recording { session: s, .. }
            | MicTestState::Stopping { session: s, .. }
                if *s == session => {}
            _ => return,
        }
        let prev = std::mem::take(&mut self.state);
        let was_stopping = matches!(prev, MicTestState::Stopping { .. });
        let prev_clip = match prev {
            MicTestState::Stopping { prev_clip, .. } => prev_clip,
            _ => None,
        };
        self.state = match result {
            Ok(clip) if clip.duration_ms() > 0 => MicTestState::Idle {
                clip: Some(clip),
                last_error: None,
            },
            Ok(_) => MicTestState::Idle {
                clip: prev_clip,
                last_error: None,
            },
            Err(_) if was_stopping => MicTestState::Idle {
                clip: prev_clip,
                last_error: None,
            },
            Err(err) => MicTestState::Idle {
                clip: None,
                last_error: Some(err),
            },
        };
    }

    fn finish_play(&mut self, session: u64, result: Result<(), MicTestError>) {
        match &self.state {
            MicTestState::Playing { session: s, .. }
            | MicTestState::Stopping { session: s, .. }
                if *s == session => {}
            _ => return,
        }
        let prev = std::mem::take(&mut self.state);
        self.state = match prev {
            MicTestState::Playing { clip, .. } => MicTestState::Idle {
                clip: Some(clip),
                last_error: result.err(),
            },
            MicTestState::Stopping { prev_clip, .. } => MicTestState::Idle {
                clip: prev_clip,
                last_error: None,
            },
            other => other,
        };
    }

    fn snapshot(&self) -> MicTestSnapshot {
        match &self.state {
            MicTestState::Idle {
                clip: Some(clip),
                last_error,
            } => MicTestSnapshot {
                phase: MicTestPhase::Ready {
                    total_ms: clip.duration_ms(),
                },
                live_peak: 0.0,
                has_clip: true,
                last_error: last_error.clone(),
            },
            MicTestState::Idle {
                clip: None,
                last_error,
            } => MicTestSnapshot {
                phase: MicTestPhase::Idle,
                live_peak: 0.0,
                has_clip: false,
                last_error: last_error.clone(),
            },
            MicTestState::Recording {
                elapsed_ms,
                live_peak,
                ..
            } => MicTestSnapshot {
                phase: MicTestPhase::Recording {
                    elapsed_ms: *elapsed_ms,
                },
                live_peak: *live_peak,
                has_clip: false,
                last_error: None,
            },
            MicTestState::Stopping { prev_clip, .. } => MicTestSnapshot {
                phase: MicTestPhase::Stopping,
                live_peak: 0.0,
                has_clip: prev_clip.is_some(),
                last_error: None,
            },
            MicTestState::Playing {
                clip,
                elapsed_ms,
                live_peak,
                ..
            } => MicTestSnapshot {
                phase: MicTestPhase::Playing {
                    elapsed_ms: *elapsed_ms,
                    total_ms: clip.duration_ms(),
                },
                live_peak: *live_peak,
                has_clip: true,
                last_error: None,
            },
        }
    }
}

/// Controller for the headset's in-memory record & playback mic test.
#[derive(Clone, Default)]
pub struct MicTester {
    inner: Arc<Mutex<MicTesterInner>>,
}

impl MicTester {
    #[must_use]
    pub fn snapshot(&self) -> MicTestSnapshot {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .snapshot()
    }

    #[must_use]
    pub fn phase(&self) -> MicTestPhase {
        self.snapshot().phase
    }

    #[must_use]
    pub fn live_peak(&self) -> f32 {
        self.snapshot().live_peak
    }

    pub fn stop(&self) {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .stop();
    }

    pub fn start_recording(&self, device_name: String) {
        let my_session = self
            .inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .begin_record();
        let inner = Arc::clone(&self.inner);
        std::thread::spawn(move || {
            if !inner
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .is_active(my_session)
            {
                inner
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .finish_record(my_session, Err(MicTestError::EndpointMissing));
                return;
            }
            let result = platform::record_mic_clip(&device_name, &inner, my_session);
            inner
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .finish_record(my_session, result);
        });
    }

    pub fn start_playback(&self, device_name: String) {
        let Some((my_session, clip)) = self
            .inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .begin_play()
        else {
            return;
        };
        let inner = Arc::clone(&self.inner);
        std::thread::spawn(move || {
            if !inner
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .is_active(my_session)
            {
                inner
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .finish_play(my_session, Ok(()));
                return;
            }
            let result = platform::play_mic_clip(&device_name, &clip, &inner, my_session);
            inner
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .finish_play(my_session, result);
        });
    }
}

/// Whether this host platform supports direct OS audio-endpoint controls.
#[must_use]
pub const fn is_supported() -> bool {
    cfg!(target_os = "windows")
}

/// Read current OS playback/mic volume, mute, peak meter, and APO names for the
/// headset matching `device_name` (e.g. `"PRO X"`).
#[must_use]
pub fn read_audio_state(device_name: &str) -> Option<HostAudioState> {
    platform::read_audio_state(device_name)
}

/// Read only the live microphone peak level (`0.0..=1.0`) for `device_name`.
#[must_use]
pub fn read_mic_peak(device_name: &str) -> Option<f32> {
    platform::read_mic_peak(device_name)
}

/// Set the headset's OS playback master volume (`0..=100` %).
pub fn set_output_volume(device_name: &str, percent: u8) -> Result<(), String> {
    platform::set_output_volume(device_name, percent)
}

/// Mute or unmute the headset's OS playback endpoint.
pub fn set_output_muted(device_name: &str, muted: bool) -> Result<(), String> {
    platform::set_output_muted(device_name, muted)
}

/// Set the headset's OS microphone input gain (`0..=100` %).
pub fn set_mic_volume(device_name: &str, percent: u8) -> Result<(), String> {
    platform::set_mic_volume(device_name, percent)
}

/// Mute or unmute the headset's OS microphone endpoint.
pub fn set_mic_muted(device_name: &str, muted: bool) -> Result<(), String> {
    platform::set_mic_muted(device_name, muted)
}

/// Open the host operating system's Sound Settings panel.
pub fn open_sound_settings() {
    #[cfg(target_os = "windows")]
    let _ = opener::open("ms-settings:sound");
    #[cfg(target_os = "macos")]
    let _ = opener::open("x-apple.systempreferences:com.apple.Sound-Settings.extension");
}

#[cfg(not(target_os = "windows"))]
mod platform {
    use std::sync::Mutex;

    use super::{HostAudioState, MicTestError, MicTesterInner, RecordedClip};

    pub(super) fn read_audio_state(_device_name: &str) -> Option<HostAudioState> {
        None
    }

    pub(super) fn read_mic_peak(_device_name: &str) -> Option<f32> {
        None
    }

    pub(super) fn set_output_volume(_device_name: &str, _percent: u8) -> Result<(), String> {
        Err("host audio controls are only available on Windows".to_string())
    }

    pub(super) fn set_output_muted(_device_name: &str, _muted: bool) -> Result<(), String> {
        Err("host audio controls are only available on Windows".to_string())
    }

    pub(super) fn set_mic_volume(_device_name: &str, _percent: u8) -> Result<(), String> {
        Err("host audio controls are only available on Windows".to_string())
    }

    pub(super) fn set_mic_muted(_device_name: &str, _muted: bool) -> Result<(), String> {
        Err("host audio controls are only available on Windows".to_string())
    }

    pub(super) fn record_mic_clip(
        _device_name: &str,
        _inner: &Mutex<MicTesterInner>,
        _session: u64,
    ) -> Result<RecordedClip, MicTestError> {
        Err(MicTestError::UnsupportedPlatform)
    }

    pub(super) fn play_mic_clip(
        _device_name: &str,
        _clip: &RecordedClip,
        _inner: &Mutex<MicTesterInner>,
        _session: u64,
    ) -> Result<(), MicTestError> {
        Err(MicTestError::UnsupportedPlatform)
    }
}

#[cfg(target_os = "windows")]
#[expect(
    unsafe_code,
    reason = "Windows Core Audio / WASAPI COM APIs require unsafe FFI calls"
)]
mod platform {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock, PoisonError};
    use std::time::{Duration, Instant};

    use windows::Win32::Devices::FunctionDiscovery::{
        PKEY_Device_DeviceDesc, PKEY_Device_FriendlyName, PKEY_DeviceInterface_FriendlyName,
    };
    use windows::Win32::Media::Audio::Endpoints::{IAudioEndpointVolume, IAudioMeterInformation};
    use windows::Win32::Media::Audio::{
        AUDCLNT_SHAREMODE_SHARED, DEVICE_STATE_ACTIVE, EDataFlow, IAudioCaptureClient,
        IAudioClient, IAudioRenderClient, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator,
        WAVE_FORMAT_PCM, WAVEFORMATEX, WAVEFORMATEXTENSIBLE, eCapture, eRender,
    };
    use windows::Win32::Media::KernelStreaming::WAVE_FORMAT_EXTENSIBLE;
    use windows::Win32::Media::Multimedia::WAVE_FORMAT_IEEE_FLOAT;
    use windows::Win32::System::Com::{
        CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
        CoUninitialize, STGM_READ,
    };
    use windows::core::{GUID, HSTRING};
    use winreg::RegKey;
    use winreg::enums::HKEY_LOCAL_MACHINE;

    use super::{
        CachedEndpoints, EndpointCandidate, EndpointLookupError, EndpointVolume, HostAudioState,
        MicTestError, MicTesterInner, RecordedClip, select_endpoint_candidate, should_reuse_cached,
    };

    /// Standard Windows `KSDATAFORMAT_SUBTYPE_IEEE_FLOAT` GUID
    /// (`{00000003-0000-0010-8000-00aa00389b71}`).
    const SUBTYPE_IEEE_FLOAT: GUID = GUID::from_u128(0x0000_0003_0000_0010_8000_00aa_0038_9b71);
    const MAX_MIC_TEST_DURATION: Duration = Duration::from_secs(15);

    fn endpoint_cache() -> &'static Mutex<HashMap<String, CachedEndpoints>> {
        static CACHE: OnceLock<Mutex<HashMap<String, CachedEndpoints>>> = OnceLock::new();
        CACHE.get_or_init(|| Mutex::new(HashMap::new()))
    }

    fn open_cached_device(enumerator: &IMMDeviceEnumerator, id: &str) -> Option<IMMDevice> {
        let wide = HSTRING::from(id);
        // SAFETY: Documented Core Audio lookup by persistent endpoint ID.
        unsafe { enumerator.GetDevice(&wide) }.ok()
    }

    struct ComGuard {
        initialized: bool,
    }

    impl ComGuard {
        fn init() -> Self {
            // SAFETY: COM initialization on the calling thread; `CoUninitialize`
            // runs in `Drop` iff `CoInitializeEx` succeeded.
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            Self {
                initialized: hr.is_ok(),
            }
        }
    }

    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.initialized {
                // SAFETY: Balanced with `CoInitializeEx` in `Self::init`.
                unsafe { CoUninitialize() };
            }
        }
    }

    struct MixFormatGuard(*mut WAVEFORMATEX);

    impl Drop for MixFormatGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: Pointer came from `IAudioClient::GetMixFormat`.
                unsafe { CoTaskMemFree(Some(self.0.cast())) };
            }
        }
    }

    fn create_enumerator() -> Result<IMMDeviceEnumerator, String> {
        // SAFETY: Standard documented COM activation of `MMDeviceEnumerator`.
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
            .map_err(|e| format!("MMDeviceEnumerator failed: {e}"))
    }

    fn find_endpoint(
        enumerator: &IMMDeviceEnumerator,
        flow: EDataFlow,
        device_name: &str,
    ) -> Result<(IMMDevice, String), EndpointLookupError> {
        // SAFETY: Documented Core Audio endpoint enumeration on live enumerator.
        let collection = unsafe { enumerator.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE) }
            .map_err(|_| EndpointLookupError::Missing)?;
        // SAFETY: `collection` is a valid COM `IMMDeviceCollection`.
        let count = unsafe { collection.GetCount() }.map_err(|_| EndpointLookupError::Missing)?;
        let mut devices: Vec<(IMMDevice, EndpointCandidate)> = Vec::new();
        for idx in 0..count {
            // SAFETY: `idx < count` on valid `IMMDeviceCollection`.
            let Ok(dev) = (unsafe { collection.Item(idx) }) else {
                continue;
            };
            // SAFETY: Read-only property store on valid `IMMDevice`.
            let Ok(store) = (unsafe { dev.OpenPropertyStore(STGM_READ) }) else {
                continue;
            };
            // SAFETY: Standard Core Audio property queries on valid `IPropertyStore`.
            let iface_name = unsafe { store.GetValue(&PKEY_DeviceInterface_FriendlyName) }
                .ok()
                .map_or_default(|v| v.to_string());
            // SAFETY: Standard Core Audio property query on valid `IPropertyStore`.
            let friendly_name = unsafe { store.GetValue(&PKEY_Device_FriendlyName) }
                .ok()
                .map_or_default(|v| v.to_string());
            // SAFETY: Standard Core Audio property query on valid `IPropertyStore`.
            let desc_name = unsafe { store.GetValue(&PKEY_Device_DeviceDesc) }
                .ok()
                .map_or_default(|v| v.to_string());
            // SAFETY: `GetId` allocates a CoTaskMem UTF-16 string freed immediately below.
            let id = unsafe { dev.GetId() }
                .ok()
                .and_then(|pwstr| {
                    // SAFETY: `pwstr` is a valid NUL-terminated UTF-16 string from `GetId`.
                    let s = unsafe { pwstr.to_string() }.ok();
                    // SAFETY: `pwstr` was allocated by COM task allocator in `GetId`.
                    unsafe { CoTaskMemFree(Some(pwstr.0.cast())) };
                    s
                })
                .unwrap_or_default();
            devices.push((
                dev,
                EndpointCandidate {
                    id,
                    iface_name,
                    friendly_name,
                    desc_name,
                },
            ));
        }
        let candidates: Vec<EndpointCandidate> = devices.iter().map(|(_, c)| c.clone()).collect();
        let chosen = select_endpoint_candidate(&candidates, device_name)?;
        let (dev, meta) = devices.swap_remove(chosen);
        Ok((dev, meta.id))
    }

    fn read_apo_display_name(flow_dir: &str, endpoint_id: &str) -> Option<String> {
        let guid = endpoint_id.rsplit('.').next()?;
        let path = format!(
            "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\MMDevices\\Audio\\{flow_dir}\\{guid}\\FxProperties"
        );
        let key = RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey(&path).ok()?;
        let name: String = key
            .get_value("{b725f130-47ef-101a-a5f1-02608c9eebac},10")
            .ok()?;
        let trimmed = name.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    }

    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "scalar volume is clamped to 0.0..=1.0 before scaling to 0..=100"
    )]
    fn scalar_to_percent(scalar: f32) -> u8 {
        (scalar.clamp(0.0, 1.0) * 100.0).round() as u8
    }

    fn read_volume_and_mute(dev: &IMMDevice) -> Option<EndpointVolume> {
        // SAFETY: Standard Core Audio `IAudioEndpointVolume` activation.
        let vol: IAudioEndpointVolume = unsafe { dev.Activate(CLSCTX_ALL, None) }.ok()?;
        // SAFETY: Querying scalar master volume on active `IAudioEndpointVolume`.
        let scalar = unsafe { vol.GetMasterVolumeLevelScalar() }.ok()?;
        // SAFETY: Querying mute state on active `IAudioEndpointVolume`.
        let muted = unsafe { vol.GetMute() }.ok()?.as_bool();
        Some(EndpointVolume {
            volume: scalar_to_percent(scalar),
            muted,
        })
    }

    fn read_peak_on(dev: &IMMDevice) -> Option<f32> {
        // SAFETY: Standard Core Audio `IAudioMeterInformation` activation.
        let meter: IAudioMeterInformation = unsafe { dev.Activate(CLSCTX_ALL, None) }.ok()?;
        // SAFETY: Reading peak meter scalar on active `IAudioMeterInformation`.
        let peak = unsafe { meter.GetPeakValue() }.ok()?;
        Some(peak.clamp(0.0, 1.0))
    }

    fn resolve_cached(
        enumerator: &IMMDeviceEnumerator,
        device_name: &str,
    ) -> (
        Result<IMMDevice, EndpointLookupError>,
        Result<IMMDevice, EndpointLookupError>,
        CachedEndpoints,
    ) {
        let key = device_name.trim().to_ascii_lowercase();
        let cached = endpoint_cache()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key)
            .cloned();
        if let Some(entry) = cached {
            let render = entry
                .render_id
                .as_deref()
                .and_then(|id| open_cached_device(enumerator, id));
            let capture = entry
                .capture_id
                .as_deref()
                .and_then(|id| open_cached_device(enumerator, id));
            if should_reuse_cached(&entry, render.is_some(), capture.is_some())
                && let (Some(r), Some(c)) = (render, capture)
            {
                return (Ok(r), Ok(c), entry);
            }
        }
        let mut entry = CachedEndpoints::default();
        let render = find_endpoint(enumerator, eRender, device_name).map(|(dev, id)| {
            entry.surround_apo = read_apo_display_name("Render", &id);
            entry.render_id = Some(id);
            dev
        });
        let capture = find_endpoint(enumerator, eCapture, device_name).map(|(dev, id)| {
            entry.voice_apo = read_apo_display_name("Capture", &id);
            entry.capture_id = Some(id);
            dev
        });
        if render.is_ok() || capture.is_ok() {
            endpoint_cache()
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(key, entry.clone());
        }
        (render, capture, entry)
    }

    pub(super) fn read_audio_state(device_name: &str) -> Option<HostAudioState> {
        let _com = ComGuard::init();
        let enumerator = create_enumerator().ok()?;
        let (render, capture, entry) = resolve_cached(&enumerator, device_name);
        let output = render.ok().as_ref().and_then(read_volume_and_mute);
        let mic_dev = capture.ok();
        let mic = mic_dev.as_ref().and_then(read_volume_and_mute);
        let mic_peak = mic_dev.as_ref().and_then(read_peak_on).unwrap_or(0.0);
        (output.is_some() || mic.is_some()).then_some(HostAudioState {
            output,
            mic,
            mic_peak,
            surround_apo_name: entry.surround_apo,
            voice_apo_name: entry.voice_apo,
        })
    }

    pub(super) fn read_mic_peak(device_name: &str) -> Option<f32> {
        let _com = ComGuard::init();
        let enumerator = create_enumerator().ok()?;
        let (_, capture, _) = resolve_cached(&enumerator, device_name);
        read_peak_on(&capture.ok()?)
    }

    fn open_flow_endpoint(
        enumerator: &IMMDeviceEnumerator,
        flow: EDataFlow,
        device_name: &str,
    ) -> Result<IMMDevice, EndpointLookupError> {
        let (render, capture, _) = resolve_cached(enumerator, device_name);
        if flow == eRender { render } else { capture }
    }

    fn set_volume_for(flow: EDataFlow, device_name: &str, percent: u8) -> Result<(), String> {
        let _com = ComGuard::init();
        let enumerator = create_enumerator()?;
        let dev = open_flow_endpoint(&enumerator, flow, device_name)
            .map_err(|e| format!("resolve endpoint for {device_name}: {e:?}"))?;
        // SAFETY: Standard Core Audio `IAudioEndpointVolume` activation.
        let vol: IAudioEndpointVolume = unsafe { dev.Activate(CLSCTX_ALL, None) }
            .map_err(|e| format!("activate IAudioEndpointVolume: {e}"))?;
        let scalar = f32::from(percent.min(100)) / 100.0;
        // SAFETY: Setting master scalar volume with null event context GUID.
        unsafe { vol.SetMasterVolumeLevelScalar(scalar, std::ptr::null()) }
            .map_err(|e| format!("SetMasterVolumeLevelScalar: {e}"))
    }

    fn set_mute_for(flow: EDataFlow, device_name: &str, muted: bool) -> Result<(), String> {
        let _com = ComGuard::init();
        let enumerator = create_enumerator()?;
        let dev = open_flow_endpoint(&enumerator, flow, device_name)
            .map_err(|e| format!("resolve endpoint for {device_name}: {e:?}"))?;
        // SAFETY: Standard Core Audio `IAudioEndpointVolume` activation.
        let vol: IAudioEndpointVolume = unsafe { dev.Activate(CLSCTX_ALL, None) }
            .map_err(|e| format!("activate IAudioEndpointVolume: {e}"))?;
        // SAFETY: Setting mute state with null event context GUID.
        unsafe { vol.SetMute(muted, std::ptr::null()) }.map_err(|e| format!("SetMute: {e}"))
    }

    pub(super) fn set_output_volume(device_name: &str, percent: u8) -> Result<(), String> {
        set_volume_for(eRender, device_name, percent)
    }

    pub(super) fn set_output_muted(device_name: &str, muted: bool) -> Result<(), String> {
        set_mute_for(eRender, device_name, muted)
    }

    pub(super) fn set_mic_volume(device_name: &str, percent: u8) -> Result<(), String> {
        set_volume_for(eCapture, device_name, percent)
    }

    pub(super) fn set_mic_muted(device_name: &str, muted: bool) -> Result<(), String> {
        set_mute_for(eCapture, device_name, muted)
    }

    fn is_ieee_float_format(fmt: *const WAVEFORMATEX) -> bool {
        // SAFETY: Caller passes a valid `WAVEFORMATEX` returned by `GetMixFormat`.
        let base = unsafe { *fmt };
        if u32::from(base.wFormatTag) == WAVE_FORMAT_IEEE_FLOAT {
            return true;
        }
        if u32::from(base.wFormatTag) == WAVE_FORMAT_EXTENSIBLE && base.cbSize >= 22 {
            // SAFETY: `WAVEFORMATEXTENSIBLE` starts with `WAVEFORMATEX` and has
            // `cbSize >= 22` bytes of extension data.
            let ext = unsafe { std::ptr::read_unaligned(fmt.cast::<WAVEFORMATEXTENSIBLE>()) };
            let sub = ext.SubFormat;
            return sub == SUBTYPE_IEEE_FLOAT;
        }
        false
    }

    fn decode_capture_packet(
        bytes: &[u8],
        channels: usize,
        is_float: bool,
        is_pcm16: bool,
        samples: &mut Vec<f32>,
    ) -> f32 {
        let mut peak = 0.0_f32;
        if is_float {
            let stride = channels * 4;
            for frame in bytes.chunks_exact(stride) {
                let s = f32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]]);
                peak = peak.max(s.abs());
                samples.push(s);
            }
        } else if is_pcm16 {
            let stride = channels * 2;
            for frame in bytes.chunks_exact(stride) {
                let raw = i16::from_le_bytes([frame[0], frame[1]]);
                let s = f32::from(raw) / 32768.0;
                peak = peak.max(s.abs());
                samples.push(s);
            }
        }
        peak
    }

    fn encode_render_packet(
        bytes: &mut [u8],
        mono: &[f32],
        channels: usize,
        is_float: bool,
        is_pcm16: bool,
    ) -> f32 {
        let mut peak = 0.0_f32;
        bytes.fill(0);
        if is_float {
            let stride = channels * 4;
            for (frame, &s) in bytes.chunks_exact_mut(stride).zip(mono) {
                peak = peak.max(s.abs());
                let raw = s.to_le_bytes();
                frame[0..4].copy_from_slice(&raw);
                if channels > 1 {
                    frame[4..8].copy_from_slice(&raw);
                }
            }
        } else if is_pcm16 {
            let stride = channels * 2;
            for (frame, &sample) in bytes.chunks_exact_mut(stride).zip(mono) {
                let s = sample.clamp(-1.0, 1.0);
                peak = peak.max(s.abs());
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "sample clamped to -1.0..=1.0 before i16 scaling"
                )]
                let raw = ((s * 32767.0).round() as i16).to_le_bytes();
                frame[0..2].copy_from_slice(&raw);
                if channels > 1 {
                    frame[2..4].copy_from_slice(&raw);
                }
            }
        }
        peak
    }

    fn resample_mono(clip: &RecordedClip, out_rate: u32) -> Vec<f32> {
        if out_rate == clip.sample_rate {
            return clip.samples.clone();
        }
        let ratio = f64::from(clip.sample_rate) / f64::from(out_rate);
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::cast_precision_loss,
            reason = "bounded short audio clip length resampling"
        )]
        let out_len = ((clip.samples.len() as f64) / ratio).round() as usize;
        let last = clip.samples.len().saturating_sub(1);
        let mut out = Vec::with_capacity(out_len);
        for i in 0..out_len {
            #[expect(
                clippy::cast_precision_loss,
                reason = "short audio clip sample index fits in f64"
            )]
            let pos = (i as f64) * ratio;
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "pos is non-negative and bounded by clip.samples.len()"
            )]
            let idx = (pos.floor() as usize).min(last);
            let next = (idx + 1).min(last);
            #[expect(
                clippy::cast_possible_truncation,
                reason = "fractional interpolation weight in 0.0..1.0"
            )]
            let frac = (pos - pos.floor()) as f32;
            let a = clip.samples.get(idx).copied().unwrap_or(0.0);
            let b = clip.samples.get(next).copied().unwrap_or(a);
            out.push(a + (b - a) * frac);
        }
        out
    }

    pub(super) fn record_mic_clip(
        device_name: &str,
        inner: &Mutex<MicTesterInner>,
        session: u64,
    ) -> Result<RecordedClip, MicTestError> {
        let _com = ComGuard::init();
        let enumerator = create_enumerator().map_err(MicTestError::AudioSystemFailed)?;
        let dev = open_flow_endpoint(&enumerator, eCapture, device_name)?;
        // SAFETY: Standard WASAPI `IAudioClient` activation on capture endpoint.
        let client: IAudioClient = unsafe { dev.Activate(CLSCTX_ALL, None) }
            .map_err(|e| MicTestError::AudioSystemFailed(format!("activate capture: {e}")))?;
        // SAFETY: `GetMixFormat` returns a CoTaskMem `WAVEFORMATEX` guarded by `MixFormatGuard`.
        let raw_fmt = unsafe { client.GetMixFormat() }
            .map_err(|e| MicTestError::AudioSystemFailed(format!("capture format: {e}")))?;
        let _fmt_guard = MixFormatGuard(raw_fmt);
        // SAFETY: `raw_fmt` is valid until `_fmt_guard` drops.
        let fmt = unsafe { *raw_fmt };
        let is_float = is_ieee_float_format(raw_fmt) && fmt.wBitsPerSample == 32;
        let is_pcm16 = u32::from(fmt.wFormatTag) == WAVE_FORMAT_PCM && fmt.wBitsPerSample == 16;
        let channels = usize::from(fmt.nChannels.max(1));
        let bytes_per_frame = usize::from(fmt.nBlockAlign.max(1));
        let sample_rate = fmt.nSamplesPerSec.max(8_000);

        // SAFETY: Shared-mode 100 ms buffer initialization with endpoint mix format.
        unsafe {
            client
                .Initialize(AUDCLNT_SHAREMODE_SHARED, 0, 1_000_000, 0, raw_fmt, None)
                .map_err(|e| MicTestError::AudioSystemFailed(format!("capture init: {e}")))?;
        }
        // SAFETY: Acquiring capture service on initialized `IAudioClient`.
        let capture: IAudioCaptureClient = unsafe { client.GetService() }
            .map_err(|e| MicTestError::AudioSystemFailed(format!("capture service: {e}")))?;
        // SAFETY: Starting initialized WASAPI capture stream.
        unsafe { client.Start() }
            .map_err(|e| MicTestError::AudioSystemFailed(format!("capture start: {e}")))?;

        let started = Instant::now();
        let mut samples = Vec::with_capacity(usize::try_from(sample_rate).unwrap_or(48_000) * 5);

        while inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_active(session)
            && started.elapsed() < MAX_MIC_TEST_DURATION
        {
            std::thread::sleep(Duration::from_millis(15));
            let mut peak = 0.0_f32;
            loop {
                // SAFETY: Polling available capture packet frames.
                let packet_frames = unsafe { capture.GetNextPacketSize() }.unwrap_or(0);
                if packet_frames == 0 {
                    break;
                }
                let mut data_ptr = std::ptr::null_mut();
                let mut num_frames = 0_u32;
                let mut flags = 0_u32;
                // SAFETY: Reading next WASAPI capture buffer using raw out-pointers.
                if unsafe {
                    capture.GetBuffer(
                        &raw mut data_ptr,
                        &raw mut num_frames,
                        &raw mut flags,
                        None,
                        None,
                    )
                }
                .is_err()
                {
                    break;
                }
                let frames = usize::try_from(num_frames).unwrap_or(0);
                if !data_ptr.is_null() && frames > 0 {
                    // SAFETY: WASAPI guarantees `data_ptr` holds `frames * nBlockAlign` readable bytes until `ReleaseBuffer`.
                    let bytes =
                        unsafe { std::slice::from_raw_parts(data_ptr, frames * bytes_per_frame) };
                    let packet_peak =
                        decode_capture_packet(bytes, channels, is_float, is_pcm16, &mut samples);
                    peak = peak.max(packet_peak);
                }
                // SAFETY: Releasing buffer previously acquired from `GetBuffer`.
                let _ = unsafe { capture.ReleaseBuffer(num_frames) };
            }
            let elapsed_ms = u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX);
            inner
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .update_record_progress(session, elapsed_ms, peak);
        }

        // SAFETY: Stopping started WASAPI capture stream.
        let _ = unsafe { client.Stop() };
        Ok(RecordedClip {
            sample_rate,
            samples,
        })
    }

    pub(super) fn play_mic_clip(
        device_name: &str,
        clip: &RecordedClip,
        inner: &Mutex<MicTesterInner>,
        session: u64,
    ) -> Result<(), MicTestError> {
        let _com = ComGuard::init();
        let enumerator = create_enumerator().map_err(MicTestError::AudioSystemFailed)?;
        let dev = open_flow_endpoint(&enumerator, eRender, device_name)?;
        // SAFETY: Standard WASAPI `IAudioClient` activation on render endpoint.
        let client: IAudioClient = unsafe { dev.Activate(CLSCTX_ALL, None) }
            .map_err(|e| MicTestError::AudioSystemFailed(format!("activate render: {e}")))?;
        // SAFETY: `GetMixFormat` returns a CoTaskMem `WAVEFORMATEX` guarded by `MixFormatGuard`.
        let raw_fmt = unsafe { client.GetMixFormat() }
            .map_err(|e| MicTestError::AudioSystemFailed(format!("render format: {e}")))?;
        let _fmt_guard = MixFormatGuard(raw_fmt);
        // SAFETY: `raw_fmt` is valid until `_fmt_guard` drops.
        let fmt = unsafe { *raw_fmt };
        let is_float = is_ieee_float_format(raw_fmt) && fmt.wBitsPerSample == 32;
        let is_pcm16 = u32::from(fmt.wFormatTag) == WAVE_FORMAT_PCM && fmt.wBitsPerSample == 16;
        let channels = usize::from(fmt.nChannels.max(1));
        let bytes_per_frame = usize::from(fmt.nBlockAlign.max(1));
        let out_rate = fmt.nSamplesPerSec.max(8_000);

        let resampled = resample_mono(clip, out_rate);

        // SAFETY: Shared-mode 100 ms buffer initialization with endpoint mix format.
        unsafe {
            client
                .Initialize(AUDCLNT_SHAREMODE_SHARED, 0, 1_000_000, 0, raw_fmt, None)
                .map_err(|e| MicTestError::AudioSystemFailed(format!("render init: {e}")))?;
        }
        // SAFETY: Querying buffer capacity on initialized `IAudioClient`.
        let buffer_frames = unsafe { client.GetBufferSize() }
            .map_err(|e| MicTestError::AudioSystemFailed(format!("render buffer size: {e}")))?;
        // SAFETY: Acquiring render service on initialized `IAudioClient`.
        let render: IAudioRenderClient = unsafe { client.GetService() }
            .map_err(|e| MicTestError::AudioSystemFailed(format!("render service: {e}")))?;
        // SAFETY: Starting initialized WASAPI render stream.
        unsafe { client.Start() }
            .map_err(|e| MicTestError::AudioSystemFailed(format!("render start: {e}")))?;

        let total_ms = clip.duration_ms();
        let mut cursor = 0_usize;
        let total_frames = resampled.len();

        while cursor < total_frames
            && inner
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .is_active(session)
        {
            // SAFETY: Querying queued frames on started render client.
            let padding = unsafe { client.GetCurrentPadding() }.unwrap_or(0);
            let avail = usize::try_from(buffer_frames.saturating_sub(padding)).unwrap_or(0);
            let to_write = avail.min(total_frames - cursor);
            if to_write == 0 {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
            let frames_u32 = u32::try_from(to_write).unwrap_or(0);
            // SAFETY: Requesting writable render buffer of `frames_u32 <= avail`.
            let Ok(buf_ptr) = (unsafe { render.GetBuffer(frames_u32) }) else {
                break;
            };
            // SAFETY: WASAPI guarantees `buf_ptr` holds `to_write * nBlockAlign` writable bytes until `ReleaseBuffer`.
            let bytes =
                unsafe { std::slice::from_raw_parts_mut(buf_ptr, to_write * bytes_per_frame) };
            let peak = encode_render_packet(
                bytes,
                &resampled[cursor..cursor + to_write],
                channels,
                is_float,
                is_pcm16,
            );
            // SAFETY: Submitting `frames_u32` written frames back to WASAPI.
            let _ = unsafe { render.ReleaseBuffer(frames_u32, 0) };
            cursor += to_write;

            let elapsed_ms = u32::try_from(
                (cursor as u64)
                    .saturating_mul(1000)
                    .checked_div(u64::from(out_rate))
                    .unwrap_or(0),
            )
            .unwrap_or(total_ms);
            inner
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .update_play_progress(session, elapsed_ms.min(total_ms), peak);
            std::thread::sleep(Duration::from_millis(10));
        }

        if inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_active(session)
        {
            std::thread::sleep(Duration::from_millis(90));
        }
        // SAFETY: Stopping started WASAPI render stream.
        let _ = unsafe { client.Stop() };
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mic_state_machine_handles_stop_empty_play_and_stale_sessions() {
        let mut inner = MicTesterInner::default();
        assert!(
            inner.begin_play().is_none(),
            "play without clip must be ignored"
        );

        let s1 = inner.begin_record();
        assert_eq!(
            inner.snapshot().phase,
            MicTestPhase::Recording { elapsed_ms: 0 }
        );
        inner.stop();
        assert_eq!(inner.snapshot().phase, MicTestPhase::Stopping);

        let s2 = inner.begin_record();
        // Stale session s1 completion must never overwrite s2.
        inner.finish_record(
            s1,
            Ok(RecordedClip {
                sample_rate: 1000,
                samples: vec![0.1; 500],
            }),
        );
        assert_eq!(
            inner.snapshot().phase,
            MicTestPhase::Recording { elapsed_ms: 0 }
        );

        inner.stop();
        inner.finish_record(
            s2,
            Ok(RecordedClip {
                sample_rate: 1000,
                samples: vec![0.2; 400],
            }),
        );
        assert_eq!(
            inner.snapshot().phase,
            MicTestPhase::Ready { total_ms: 400 }
        );

        let (p1, _) = inner.begin_play().expect("clip ready for playback");
        assert!(matches!(
            inner.snapshot().phase,
            MicTestPhase::Playing { total_ms: 400, .. }
        ));
        inner.stop();
        assert_eq!(inner.snapshot().phase, MicTestPhase::Stopping);
        inner.finish_play(p1, Err(MicTestError::EndpointMissing));
        // Stopping cleanly returns to Ready without sticking or showing cancel errors.
        let snap = inner.snapshot();
        assert_eq!(snap.phase, MicTestPhase::Ready { total_ms: 400 });
        assert!(snap.last_error.is_none());
    }

    #[test]
    fn ambiguous_endpoints_are_refused() {
        let candidates = vec![
            EndpointCandidate {
                id: "ep-1".into(),
                iface_name: "Logitech PRO X Gaming Headset".into(),
                friendly_name: "Speakers (PRO X)".into(),
                desc_name: "PRO X".into(),
            },
            EndpointCandidate {
                id: "ep-2".into(),
                iface_name: "Logitech PRO X Gaming Headset".into(),
                friendly_name: "Speakers (PRO X) 2".into(),
                desc_name: "PRO X".into(),
            },
        ];
        assert_eq!(
            select_endpoint_candidate(&candidates, "PRO X"),
            Err(EndpointLookupError::Ambiguous)
        );
    }

    #[test]
    fn partial_cache_re_enumerates_missing_side() {
        let playback_only = CachedEndpoints {
            render_id: Some("r1".into()),
            capture_id: None,
            ..CachedEndpoints::default()
        };
        assert!(!should_reuse_cached(&playback_only, true, false));
        assert!(!should_reuse_cached(&playback_only, true, true));

        let both = CachedEndpoints {
            render_id: Some("r1".into()),
            capture_id: Some("c1".into()),
            ..CachedEndpoints::default()
        };
        assert!(should_reuse_cached(&both, true, true));
        assert!(!should_reuse_cached(&both, true, false));
    }

    #[test]
    fn host_audio_probe_never_panics() {
        let state = read_audio_state("PRO X");
        if let Some(s) = &state {
            if let Some(out) = s.output {
                assert!(out.volume <= 100);
            }
            if let Some(mic) = s.mic {
                assert!(mic.volume <= 100);
            }
            assert!((0.0..=1.0).contains(&s.mic_peak));
        }
    }
}
