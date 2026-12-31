//! The CoreAudio backend.
//!
//! CoreAudio lists one audio device per engine, so a Yeti is two devices: one
//! with the capture controls (gain, mute, play-through monitoring) and one with
//! the headphone output's volume and mute. They are grouped back into one
//! microphone by their device-UID stem (see [`crate::identity`]), and each
//! control is looked up on whichever device of the group carries it.
//!
//! A control is a property on its scope's main element, or — under Apple's own
//! driver, which publishes a feature unit's per-channel volume as it is — one
//! property per channel. Writes go to every element. A level reads from the
//! first one, and a switch from them all: a write that fails partway leaves the
//! channels different, and a mute must not hide the one that is still live.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::{self, NonNull};

use objc2_core_audio::{
    AudioObjectGetPropertyData, AudioObjectGetPropertyDataSize, AudioObjectHasProperty,
    AudioObjectID, AudioObjectIsPropertySettable, AudioObjectPropertyAddress,
    AudioObjectPropertyElement, AudioObjectPropertyScope, AudioObjectPropertySelector,
    AudioObjectSetPropertyData, kAudioDevicePropertyDeviceUID, kAudioDevicePropertyModelUID,
    kAudioDevicePropertyMute, kAudioDevicePropertyPlayThru,
    kAudioDevicePropertyPlayThruVolumeDecibels, kAudioDevicePropertyPlayThruVolumeRangeDecibels,
    kAudioDevicePropertyVolumeDecibels, kAudioDevicePropertyVolumeRangeDecibels,
    kAudioHardwarePropertyDevices, kAudioHardwareUnknownPropertyError,
    kAudioObjectPropertyElementMain, kAudioObjectPropertyScopeGlobal,
    kAudioObjectPropertyScopeInput, kAudioObjectPropertyScopeOutput, kAudioObjectSystemObject,
};
use objc2_core_audio_types::AudioValueRange;
use objc2_core_foundation::{CFRetained, CFString};
use openlogi_core::microphone::{
    GainStage, Microphone, MicrophoneChange, MicrophoneControls, MicrophoneError, MilliDecibels,
};
use openlogi_device_registry::microphone::{MicrophoneDescriptor, find_microphone};
use tracing::info;

use crate::identity::{device_stem, usb_ids_from_model_uid};
use crate::{Control, ControlValue, control_for};

/// An `OSStatus`: CoreAudio's error code, `0` on success.
type Status = i32;

/// The most channels probed for a per-channel control. A stereo microphone
/// has two; this leaves room without probing forever.
const MAX_CHANNELS: AudioObjectPropertyElement = 8;

pub(crate) fn microphones() -> Result<Vec<Microphone>, MicrophoneError> {
    Ok(groups()
        .map_err(MicrophoneError::Rejected)?
        .iter()
        .map(Group::read)
        .collect())
}

pub(crate) fn apply(id: &str, change: MicrophoneChange) -> Result<Microphone, MicrophoneError> {
    let groups = groups().map_err(MicrophoneError::Rejected)?;
    let group = groups
        .iter()
        .find(|group| group.id == id)
        .ok_or(MicrophoneError::NotConnected)?;
    let (control, value) = control_for(change);
    let located = group
        .locate(control)
        .ok_or(MicrophoneError::NoSuchControl)?;
    located.write(value).map_err(MicrophoneError::Rejected)?;
    Ok(group.read())
}

/// The CoreAudio devices of one recognized microphone.
struct Group {
    id: String,
    descriptor: &'static MicrophoneDescriptor,
    devices: Vec<AudioObjectID>,
}

impl Group {
    fn read(&self) -> Microphone {
        Microphone {
            id: self.id.clone(),
            vendor_id: self.descriptor.vendor_id,
            product_id: self.descriptor.product_id,
            name: self.descriptor.name.to_owned(),
            registry_model_id: Some(self.descriptor.registry_model_id.to_owned()),
            controls: MicrophoneControls {
                gain: self.level(Control::Gain),
                muted: self.switch(Control::Muted),
                headphone_volume: self.level(Control::HeadphoneVolume),
                headphones_muted: self.switch(Control::HeadphonesMuted),
                monitoring: self.switch(Control::Monitoring),
                monitoring_level: self.level(Control::MonitoringLevel),
            },
        }
    }

    fn level(&self, control: Control) -> Option<GainStage> {
        self.locate(control)?.read_level()
    }

    fn switch(&self, control: Control) -> Option<bool> {
        self.locate(control)?.read_switch(read)
    }

    /// The first device of the group that carries `control` as a settable
    /// property, and the elements it is published on.
    fn locate(&self, control: Control) -> Option<Located> {
        let (selector, scope) = selectors(control);
        self.devices.iter().find_map(|&device| {
            let main = address(selector, scope, kAudioObjectPropertyElementMain);
            let elements: Vec<AudioObjectPropertyElement> = if has(device, main) {
                vec![kAudioObjectPropertyElementMain]
            } else {
                (1..=MAX_CHANNELS)
                    .filter(|&element| has(device, address(selector, scope, element)))
                    .collect()
            };
            let writable = !elements.is_empty()
                && elements
                    .iter()
                    .all(|&element| settable(device, address(selector, scope, element)));
            writable.then_some(Located {
                device,
                control,
                elements,
            })
        })
    }
}

/// A control found on one device of a group.
struct Located {
    device: AudioObjectID,
    control: Control,
    elements: Vec<AudioObjectPropertyElement>,
}

impl Located {
    fn address(&self, selector: AudioObjectPropertySelector) -> AudioObjectPropertyAddress {
        let (_, scope) = selectors(self.control);
        address(selector, scope, self.elements[0])
    }

    fn read_level(&self) -> Option<GainStage> {
        let (selector, _) = selectors(self.control);
        let range_selector = range_selector(self.control)?;
        let decibels = read(self.device, self.address(selector), 0.0_f32).ok()?;
        let empty = AudioValueRange {
            mMinimum: 0.0,
            mMaximum: 0.0,
        };
        let range = read(self.device, self.address(range_selector), empty).ok()?;
        Some(GainStage {
            level: MilliDecibels::from_decibels(f64::from(decibels))?,
            min: MilliDecibels::from_decibels(range.mMinimum)?,
            max: MilliDecibels::from_decibels(range.mMaximum)?,
        })
    }

    /// One channel that lets sound through decides the switch: a mute then reads
    /// as off, and monitoring as on. The silent state needs every channel to
    /// report it, so a failed read can leave the switch unknown.
    fn read_switch(
        &self,
        mut get: impl FnMut(AudioObjectID, AudioObjectPropertyAddress, u32) -> Result<u32, Status>,
    ) -> Option<bool> {
        let (selector, scope) = selectors(self.control);
        let audible = self.control == Control::Monitoring;
        let mut all_read = true;
        for &element in &self.elements {
            match get(self.device, address(selector, scope, element), 0) {
                Ok(value) if (value != 0) == audible => return Some(audible),
                Ok(_) => {}
                Err(_) => all_read = false,
            }
        }
        all_read.then_some(!audible)
    }

    fn write(&self, value: ControlValue) -> Result<(), Status> {
        match value {
            ControlValue::Level(level) => {
                let level = self.read_level().map_or(level, |stage| stage.clamp(level));
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "a gain in dB fits f32, CoreAudio's own type for it"
                )]
                let decibels = level.decibels() as f32;
                self.write_elements(decibels, write)
            }
            ControlValue::Switch(on) => self.write_elements(u32::from(on), write),
        }
    }

    fn write_elements<T: Copy + std::fmt::Debug>(
        &self,
        value: T,
        mut set: impl FnMut(AudioObjectID, AudioObjectPropertyAddress, T) -> Result<(), Status>,
    ) -> Result<(), Status> {
        let (selector, scope) = selectors(self.control);
        for &element in &self.elements {
            set(self.device, address(selector, scope, element), value)?;
        }
        info!(device = self.device, control = ?self.control, ?value, "microphone control written");
        Ok(())
    }
}

/// The value property of `control` and the scope it lives in.
fn selectors(control: Control) -> (AudioObjectPropertySelector, AudioObjectPropertyScope) {
    match control {
        Control::Gain => (
            kAudioDevicePropertyVolumeDecibels,
            kAudioObjectPropertyScopeInput,
        ),
        Control::Muted => (kAudioDevicePropertyMute, kAudioObjectPropertyScopeInput),
        Control::HeadphoneVolume => (
            kAudioDevicePropertyVolumeDecibels,
            kAudioObjectPropertyScopeOutput,
        ),
        Control::HeadphonesMuted => (kAudioDevicePropertyMute, kAudioObjectPropertyScopeOutput),
        Control::Monitoring => (kAudioDevicePropertyPlayThru, kAudioObjectPropertyScopeInput),
        Control::MonitoringLevel => (
            kAudioDevicePropertyPlayThruVolumeDecibels,
            kAudioObjectPropertyScopeInput,
        ),
    }
}

/// The dB range property of a level control.
fn range_selector(control: Control) -> Option<AudioObjectPropertySelector> {
    match control {
        Control::Gain | Control::HeadphoneVolume => Some(kAudioDevicePropertyVolumeRangeDecibels),
        Control::MonitoringLevel => Some(kAudioDevicePropertyPlayThruVolumeRangeDecibels),
        Control::Muted | Control::HeadphonesMuted | Control::Monitoring => None,
    }
}

/// The recognized microphones among CoreAudio's devices, in a stable order.
fn groups() -> Result<Vec<Group>, Status> {
    scan(devices, read_string)
}

/// Group the devices `list` answers with by the identity strings `text` reads.
///
/// Callers treat a microphone missing from the result as unplugged. So the scan
/// fails when a device's model cannot be read, or a recognized microphone has no
/// UID, instead of returning a partial list.
fn scan(
    list: impl FnOnce() -> Result<Vec<AudioObjectID>, Status>,
    mut text: impl FnMut(AudioObjectID, AudioObjectPropertySelector) -> Result<Option<String>, Status>,
) -> Result<Vec<Group>, Status> {
    let mut groups: BTreeMap<String, Group> = BTreeMap::new();
    for device in list()? {
        let model = match text(device, kAudioDevicePropertyModelUID) {
            Ok(Some(model)) => model,
            // Without a model, a device has no USB identity to recognize.
            Ok(None) => continue,
            Err(status) if status == kAudioHardwareUnknownPropertyError => continue,
            Err(status) => return Err(status),
        };
        let Some(descriptor) = usb_ids_from_model_uid(&model)
            .and_then(|(vendor, product)| find_microphone(vendor, product))
        else {
            continue;
        };
        // A read that succeeds without a UID has no error status to pass on.
        let uid = text(device, kAudioDevicePropertyDeviceUID)?
            .filter(|uid| !uid.is_empty())
            .ok_or(-1)?;
        let id = device_stem(&uid).to_owned();
        groups
            .entry(id.clone())
            .or_insert_with(|| Group {
                id,
                descriptor,
                devices: Vec::new(),
            })
            .devices
            .push(device);
    }
    Ok(groups.into_values().collect())
}

/// Every audio device CoreAudio knows.
fn devices() -> Result<Vec<AudioObjectID>, Status> {
    let system = kAudioObjectSystemObject.cast_unsigned();
    let address = address(
        kAudioHardwarePropertyDevices,
        kAudioObjectPropertyScopeGlobal,
        kAudioObjectPropertyElementMain,
    );
    let mut size = 0_u32;
    // SAFETY: `address` and `size` are valid for the call; no qualifier is
    // passed.
    let status = unsafe {
        AudioObjectGetPropertyDataSize(
            system,
            NonNull::from(&address),
            0,
            ptr::null(),
            NonNull::from(&mut size),
        )
    };
    if status != 0 {
        return Err(status);
    }
    let capacity = usize::try_from(size).unwrap_or(0) / size_of::<AudioObjectID>();
    let mut devices: Vec<AudioObjectID> = vec![0; capacity];
    if devices.is_empty() {
        return Ok(devices);
    }
    // SAFETY: `devices` holds `size` bytes, the size CoreAudio just reported;
    // CoreAudio writes at most that many and updates `size` to what it wrote.
    let status = unsafe {
        AudioObjectGetPropertyData(
            system,
            NonNull::from(&address),
            0,
            ptr::null(),
            NonNull::from(&mut size),
            NonNull::new_unchecked(devices.as_mut_ptr()).cast::<c_void>(),
        )
    };
    if status != 0 {
        return Err(status);
    }
    devices.truncate(usize::try_from(size).unwrap_or(0) / size_of::<AudioObjectID>());
    Ok(devices)
}

fn address(
    selector: AudioObjectPropertySelector,
    scope: AudioObjectPropertyScope,
    element: AudioObjectPropertyElement,
) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        mSelector: selector,
        mScope: scope,
        mElement: element,
    }
}

fn has(device: AudioObjectID, address: AudioObjectPropertyAddress) -> bool {
    // SAFETY: `address` is a valid property address for the call.
    unsafe { AudioObjectHasProperty(device, NonNull::from(&address)) }
}

fn settable(device: AudioObjectID, address: AudioObjectPropertyAddress) -> bool {
    let mut settable = 0_u8;
    // SAFETY: `address` and the one-byte `Boolean` out-parameter are valid.
    let status = unsafe {
        AudioObjectIsPropertySettable(
            device,
            NonNull::from(&address),
            NonNull::from(&mut settable),
        )
    };
    status == 0 && settable != 0
}

/// Read a fixed-size property value — `f32` dB, `u32` switch, or a range —
/// into `value`.
fn read<T: Copy>(
    device: AudioObjectID,
    address: AudioObjectPropertyAddress,
    value: T,
) -> Result<T, Status> {
    let mut value = value;
    let expected = u32::try_from(size_of::<T>()).unwrap_or(u32::MAX);
    let mut size = expected;
    // SAFETY: `value` is a live `T` of `size` bytes; CoreAudio writes at most
    // `size` bytes and reports how many it wrote.
    let status = unsafe {
        AudioObjectGetPropertyData(
            device,
            NonNull::from(&address),
            0,
            ptr::null(),
            NonNull::from(&mut size),
            NonNull::from(&mut value).cast::<c_void>(),
        )
    };
    if status != 0 {
        return Err(status);
    }
    if size != expected {
        return Err(-1);
    }
    Ok(value)
}

fn write<T: Copy>(
    device: AudioObjectID,
    address: AudioObjectPropertyAddress,
    value: T,
) -> Result<(), Status> {
    let mut value = value;
    let size = u32::try_from(size_of::<T>()).unwrap_or(u32::MAX);
    // SAFETY: `value` is a live `T` of `size` bytes, which CoreAudio only
    // reads for the duration of the call.
    let status = unsafe {
        AudioObjectSetPropertyData(
            device,
            NonNull::from(&address),
            0,
            ptr::null(),
            size,
            NonNull::from(&mut value).cast::<c_void>(),
        )
    };
    if status == 0 { Ok(()) } else { Err(status) }
}

/// Read a global `CFString` property, which CoreAudio returns retained. `None`
/// is a property that holds no string.
fn read_string(
    device: AudioObjectID,
    selector: AudioObjectPropertySelector,
) -> Result<Option<String>, Status> {
    let address = address(
        selector,
        kAudioObjectPropertyScopeGlobal,
        kAudioObjectPropertyElementMain,
    );
    let mut string: *const CFString = ptr::null();
    let mut size = u32::try_from(size_of::<*const CFString>()).unwrap_or(u32::MAX);
    // SAFETY: `string` is a pointer-sized out-parameter for the `CFStringRef`
    // this property holds.
    let status = unsafe {
        AudioObjectGetPropertyData(
            device,
            NonNull::from(&address),
            0,
            ptr::null(),
            NonNull::from(&mut size),
            NonNull::from(&mut string).cast::<c_void>(),
        )
    };
    if status != 0 {
        return Err(status);
    }
    let Some(string) = NonNull::new(string.cast_mut()) else {
        return Ok(None);
    };
    // SAFETY: CoreAudio hands string properties to the caller under the Create
    // rule, so this takes over its one retain.
    let string = unsafe { CFRetained::from_raw(string) };
    Ok(Some(string.to_string()))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::io::Read as _;
    use std::sync::Mutex;

    use objc2_core_audio::{kAudioHardwareNotReadyError, kAudioHardwareUnknownPropertyError};

    use super::{
        AudioObjectID, AudioObjectPropertyElement, AudioObjectPropertySelector, Control, Located,
        Status, kAudioDevicePropertyDeviceUID, kAudioDevicePropertyModelUID, scan,
    };

    #[test]
    fn only_a_complete_microphone_write_is_logged_at_info() {
        let mute = Located {
            device: 42,
            control: Control::Muted,
            elements: vec![1, 2],
        };
        let (mut reader, writer) = std::io::pipe().expect("log pipe");
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .with_ansi(false)
            .with_writer(Mutex::new(writer))
            .finish();

        tracing::subscriber::with_default(subscriber, || {
            let partial = mute.write_elements(0_u32, |_, address, _| {
                if address.mElement == 2 {
                    Err(-1)
                } else {
                    Ok(())
                }
            });
            assert_eq!(partial, Err(-1));
            mute.write_elements(1_u32, |_, _, _| Ok(()))
                .expect("both channels");
        });

        let mut log = String::new();
        reader.read_to_string(&mut log).expect("log text");
        assert_eq!(log.lines().count(), 1, "{log}");
        for field in [
            "INFO",
            "microphone control written",
            "device=42",
            "control=Muted",
            "value=1",
        ] {
            assert!(log.contains(field), "missing {field} in {log}");
        }
    }

    #[test]
    fn a_mute_that_reached_only_one_channel_does_not_read_as_muted() {
        for control in [Control::Muted, Control::HeadphonesMuted] {
            let mute = switch(control, &[1, 2]);
            let mut channels = BTreeMap::from([(1, 0_u32), (2, 0)]);

            let written = mute.write_elements(1_u32, |_, address, value| {
                if address.mElement == 2 {
                    return Err(-1);
                }
                channels.insert(address.mElement, value);
                Ok(())
            });
            let polled = mute.read_switch(|_, address, _| Ok(channels[&address.mElement]));

            assert_eq!(written, Err(-1), "{control:?}");
            assert_eq!(channels, BTreeMap::from([(1, 1), (2, 0)]), "{control:?}");
            assert_eq!(polled, Some(false), "{control:?}");
        }
    }

    #[test]
    fn a_switch_reads_as_silent_only_when_every_channel_is_known_to_be() {
        const OFF: Result<u32, i32> = Ok(0);
        const ON: Result<u32, i32> = Ok(1);
        const FAILED: Result<u32, i32> = Err(-1);
        // What a mute reads as, and what monitoring reads as.
        let cases = [
            (vec![(0, OFF)], Some(false), Some(false)),
            (vec![(0, ON)], Some(true), Some(true)),
            (vec![(0, FAILED)], None, None),
            (vec![(1, OFF), (2, OFF)], Some(false), Some(false)),
            (vec![(1, ON), (2, ON)], Some(true), Some(true)),
            (vec![(1, ON), (2, OFF)], Some(false), Some(true)),
            (vec![(1, OFF), (2, ON)], Some(false), Some(true)),
            (vec![(1, ON), (2, FAILED)], None, Some(true)),
            (vec![(1, FAILED), (2, ON)], None, Some(true)),
            (vec![(1, OFF), (2, FAILED)], Some(false), None),
            (vec![(1, FAILED), (2, OFF)], Some(false), None),
        ];

        for (channels, muted, monitoring) in cases {
            let channels = BTreeMap::from_iter(channels);
            let elements: Vec<_> = channels.keys().copied().collect();
            for (control, expected) in [
                (Control::Muted, muted),
                (Control::HeadphonesMuted, muted),
                (Control::Monitoring, monitoring),
            ] {
                let read = switch(control, &elements)
                    .read_switch(|_, address, _| channels[&address.mElement]);

                assert_eq!(read, expected, "{control:?} of {channels:?}");
            }
        }
    }

    /// A scan that leaves out a microphone, or one of its two devices, reads as
    /// an unplug or a lost control.
    #[test]
    fn a_failed_identity_read_fails_the_scan_until_it_works_again() {
        for device in [YETI_INPUT, YETI_OUTPUT] {
            for property in [kAudioDevicePropertyModelUID, kAudioDevicePropertyDeviceUID] {
                let mut host = HostDevices::with_a_yeti();
                let identity = host.strings.insert((device, property), Err(NOT_READY));

                let failed = host.scan();
                host.strings.insert((device, property), identity.unwrap());
                let recovered = host.scan();

                assert_eq!(failed, Err(NOT_READY), "{property:#x} of {device}");
                assert_eq!(recovered, Ok(vec![yeti()]), "{property:#x} of {device}");
            }
        }
    }

    #[test]
    fn a_recognized_microphone_without_a_uid_fails_the_scan() {
        for device in [YETI_INPUT, YETI_OUTPUT] {
            for (uid, status) in [
                (Ok(None), -1),
                (Ok(Some("")), -1),
                (Err(NO_SUCH_PROPERTY), NO_SUCH_PROPERTY),
            ] {
                let mut host = HostDevices::with_a_yeti();
                host.strings
                    .insert((device, kAudioDevicePropertyDeviceUID), uid);

                assert_eq!(host.scan(), Err(status), "{uid:?} of {device}");
            }
        }
    }

    #[test]
    fn an_unrecognized_device_does_not_fail_the_scan() {
        for model in [
            Err(NO_SUCH_PROPERTY),
            Ok(None),
            Ok(Some("Digital Mic")),
            Ok(Some("Webcam:046D:085E")),
        ] {
            let mut host = HostDevices::with_a_yeti();
            host.devices.insert(0, OTHER);
            host.strings
                .insert((OTHER, kAudioDevicePropertyModelUID), model);
            host.strings
                .insert((OTHER, kAudioDevicePropertyDeviceUID), Err(NOT_READY));

            assert_eq!(host.scan(), Ok(vec![yeti()]), "{model:?}");
        }
    }

    #[test]
    fn an_unplugged_microphone_leaves_the_scan() {
        let mut host = HostDevices::with_a_yeti();
        host.devices.clear();

        assert_eq!(host.scan(), Ok(vec![]));
    }

    const YETI_INPUT: AudioObjectID = 41;
    const YETI_OUTPUT: AudioObjectID = 42;
    const OTHER: AudioObjectID = 43;
    const NOT_READY: Status = kAudioHardwareNotReadyError;
    const NO_SUCH_PROPERTY: Status = kAudioHardwareUnknownPropertyError;

    /// The audio devices of a host and what their identity strings read as.
    struct HostDevices {
        devices: Vec<AudioObjectID>,
        strings: BTreeMap<
            (AudioObjectID, AudioObjectPropertySelector),
            Result<Option<&'static str>, Status>,
        >,
    }

    impl HostDevices {
        fn with_a_yeti() -> Self {
            let model = Ok(Some("Yeti Stereo Microphone:046D:0AB7"));
            Self {
                devices: vec![YETI_INPUT, YETI_OUTPUT],
                strings: BTreeMap::from([
                    ((YETI_INPUT, kAudioDevicePropertyModelUID), model),
                    ((YETI_OUTPUT, kAudioDevicePropertyModelUID), model),
                    (
                        (YETI_INPUT, kAudioDevicePropertyDeviceUID),
                        Ok(Some("AppleUSBAudioEngine:Yeti:SN1:1")),
                    ),
                    (
                        (YETI_OUTPUT, kAudioDevicePropertyDeviceUID),
                        Ok(Some("AppleUSBAudioEngine:Yeti:SN1:2")),
                    ),
                ]),
            }
        }

        /// The identity and the devices of each microphone a scan finds.
        fn scan(&self) -> Result<Vec<(String, Vec<AudioObjectID>)>, Status> {
            let groups = scan(
                || Ok(self.devices.clone()),
                |device, property| {
                    self.strings[&(device, property)].map(|string| string.map(str::to_owned))
                },
            )?;
            Ok(groups
                .into_iter()
                .map(|group| (group.id, group.devices))
                .collect())
        }
    }

    fn yeti() -> (String, Vec<AudioObjectID>) {
        (
            "AppleUSBAudioEngine:Yeti:SN1".to_owned(),
            vec![YETI_INPUT, YETI_OUTPUT],
        )
    }

    fn switch(control: Control, elements: &[AudioObjectPropertyElement]) -> Located {
        Located {
            device: 42,
            control,
            elements: elements.to_vec(),
        }
    }
}
