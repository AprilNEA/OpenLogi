//! Camera-use watcher used by standalone-light automation.
//!
//! macOS reads CoreMediaIO's "running in any client" property; Linux watches
//! for processes holding a V4L2 `/dev/video*` node open. Both poll a read-only
//! OS fact, so the policy stays independent of any particular meeting or
//! recording application.

use std::time::Duration;

#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::thread;
use tokio::sync::mpsc;
#[cfg(any(target_os = "macos", target_os = "linux"))]
use tracing::{debug, info, warn};

/// A camera client can briefly drop its stream while renegotiating or
/// switching capture mode. Requiring two consecutive inactive samples keeps
/// that gap from turning linked lights off and back on.
#[cfg(any(target_os = "macos", target_os = "linux"))]
const INACTIVE_CONFIRMATIONS: u8 = 2;

/// macOS reports a running stream directly, so the first active sample is the
/// transition. Linux infers use from an open V4L2 node, which short metadata
/// probes (including OpenLogi's own camera enumeration) also do; requiring two
/// consecutive samples keeps those blips from switching the light.
#[cfg(target_os = "macos")]
const ACTIVE_CONFIRMATIONS: u8 = 1;
#[cfg(target_os = "linux")]
const ACTIVE_CONFIRMATIONS: u8 = 2;

#[cfg(any(target_os = "macos", target_os = "linux", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CameraPhase {
    /// No sample has been emitted yet.
    Unknown,
    /// The first active sample arrived. A false sample here still emits the
    /// initial state, unlike one that arrives after `Inactive`.
    InitialActive { samples: u8 },
    /// No camera in use, with no transition pending.
    Inactive,
    /// Emitting active needs more consecutive samples.
    BecomingActive { samples: u8 },
    /// A camera is in use, with no transition pending.
    Active,
    /// Emitting inactive needs more consecutive samples.
    BecomingInactive { samples: u8 },
}

#[cfg(any(target_os = "macos", target_os = "linux", test))]
#[derive(Debug, Clone, Copy)]
enum CameraEvent {
    Sample(bool),
    ProbeError,
}

#[cfg(any(target_os = "macos", target_os = "linux", test))]
#[derive(Debug)]
struct CameraDebouncer {
    phase: CameraPhase,
    active_confirmations: u8,
    inactive_confirmations: u8,
}

#[cfg(any(target_os = "macos", target_os = "linux", test))]
impl CameraDebouncer {
    fn new(active_confirmations: u8, inactive_confirmations: u8) -> Self {
        Self {
            phase: CameraPhase::Unknown,
            active_confirmations,
            inactive_confirmations,
        }
    }

    fn observe(&mut self, active: bool) -> Option<bool> {
        self.step(CameraEvent::Sample(active))
    }

    fn retain_last_state_after_probe_error(&mut self) {
        self.step(CameraEvent::ProbeError);
    }

    /// The only writer of `phase`: every sample and probe error is one
    /// transition, so the counters cannot describe an impossible phase.
    fn step(&mut self, event: CameraEvent) -> Option<bool> {
        use CameraPhase::{
            Active, BecomingActive, BecomingInactive, Inactive, InitialActive, Unknown,
        };

        let active = match event {
            CameraEvent::ProbeError => {
                self.phase = match self.phase {
                    Unknown | InitialActive { .. } => Unknown,
                    Inactive | BecomingActive { .. } => Inactive,
                    Active | BecomingInactive { .. } => Active,
                };
                return None;
            }
            CameraEvent::Sample(active) => active,
        };

        let (phase, emitted) = match (self.phase, active) {
            (Unknown | InitialActive { .. }, false) => (Inactive, Some(false)),
            (Unknown, true) => match self.active_confirmations {
                0 | 1 => (Active, Some(true)),
                _ => (InitialActive { samples: 1 }, None),
            },
            (InitialActive { samples }, true) => {
                let samples = samples.saturating_add(1);
                if samples >= self.active_confirmations {
                    (Active, Some(true))
                } else {
                    (InitialActive { samples }, None)
                }
            }
            (Inactive | BecomingActive { .. }, false) => (Inactive, None),
            (Inactive, true) => match self.active_confirmations {
                0 | 1 => (Active, Some(true)),
                _ => (BecomingActive { samples: 1 }, None),
            },
            (BecomingActive { samples }, true) => {
                let samples = samples.saturating_add(1);
                if samples >= self.active_confirmations {
                    (Active, Some(true))
                } else {
                    (BecomingActive { samples }, None)
                }
            }
            (Active | BecomingInactive { .. }, true) => (Active, None),
            (Active, false) => match self.inactive_confirmations {
                0 | 1 => (Inactive, Some(false)),
                _ => (BecomingInactive { samples: 1 }, None),
            },
            (BecomingInactive { samples }, false) => {
                let samples = samples.saturating_add(1);
                if samples >= self.inactive_confirmations {
                    (Inactive, Some(false))
                } else {
                    (BecomingInactive { samples }, None)
                }
            }
        };
        self.phase = phase;
        emitted
    }
}

/// Start the camera-use watcher. The first successful sample is emitted
/// immediately on macOS; Linux requires two consecutive active samples (see
/// `ACTIVE_CONFIRMATIONS`). Later samples are emitted only after a debounced
/// state change. Dropping the receiver stops the worker on its next attempted
/// send.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[must_use]
pub fn spawn(period: Duration) -> mpsc::UnboundedReceiver<bool> {
    let (tx, rx) = mpsc::unbounded_channel();
    let spawn_result = thread::Builder::new()
        .name("openlogi-camera-watcher".into())
        .spawn(move || {
            let mut debouncer = CameraDebouncer::new(ACTIVE_CONFIRMATIONS, INACTIVE_CONFIRMATIONS);
            loop {
                match camera_in_use() {
                    Ok(active) => {
                        if let Some(active) = debouncer.observe(active) {
                            info!(active, "camera usage state changed");
                            if tx.send(active).is_err() {
                                debug!("camera watcher receiver dropped — exiting");
                                return;
                            }
                        }
                    }
                    Err(error) => {
                        debouncer.retain_last_state_after_probe_error();
                        warn!(error = %error, "camera state probe failed — retaining last state");
                    }
                }
                thread::sleep(period);
            }
        });
    if let Err(error) = spawn_result {
        warn!(error = %error, "could not spawn camera watcher");
    }
    rx
}

/// A watcher that never reports camera use, for platforms and sandboxes
/// where the host's camera clients are not visible. Camera-linked settings
/// retain manual power.
#[must_use]
pub fn inert() -> mpsc::UnboundedReceiver<bool> {
    let (_tx, rx) = mpsc::unbounded_channel();
    rx
}

/// Return an inert watcher on platforms that do not yet expose a supported
/// aggregate camera-use provider. Camera-linked settings retain manual power.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
#[must_use]
pub fn spawn(_period: Duration) -> mpsc::UnboundedReceiver<bool> {
    inert()
}

#[cfg(target_os = "linux")]
mod linux;

#[cfg(target_os = "linux")]
use linux::camera_in_use;
#[cfg(target_os = "macos")]
use macos::camera_in_use;

#[cfg(target_os = "macos")]
#[expect(
    unsafe_code,
    reason = "CoreMediaIO exposes the camera-running property through a C API"
)]
mod macos {
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::ptr;

    type ObjectId = u32;
    type Selector = u32;
    type Scope = u32;
    type Element = u32;

    #[repr(C)]
    struct PropertyAddress {
        selector: Selector,
        scope: Scope,
        element: Element,
    }

    // CoreMediaIO constants are four-character codes from CMIOTypes.h.
    const SYSTEM_OBJECT: ObjectId = 1;
    const SCOPE_GLOBAL: Scope = u32::from_be_bytes(*b"glob");
    const ELEMENT_MASTER: Element = 0;
    const HARDWARE_DEVICES: Selector = u32::from_be_bytes(*b"dev#");
    const DEVICE_RUNNING_SOMEWHERE: Selector = u32::from_be_bytes(*b"gone");

    #[link(name = "CoreMediaIO", kind = "framework")]
    unsafe extern "C" {
        fn CMIOObjectGetPropertyDataSize(
            object_id: ObjectId,
            address: *const PropertyAddress,
            qualifier_data_size: u32,
            qualifier_data: *const c_void,
            data_size: *mut u32,
        ) -> i32;

        fn CMIOObjectGetPropertyData(
            object_id: ObjectId,
            address: *const PropertyAddress,
            qualifier_data_size: u32,
            qualifier_data: *const c_void,
            data_size: u32,
            data_used: *mut u32,
            data: *mut c_void,
        ) -> i32;
    }

    pub(super) fn camera_in_use() -> Result<bool, i32> {
        let devices_address = PropertyAddress {
            selector: HARDWARE_DEVICES,
            scope: SCOPE_GLOBAL,
            element: ELEMENT_MASTER,
        };
        let mut data_size = 0;
        // SAFETY: CoreMediaIO receives a valid system-object property address
        // and a writable UInt32 for the byte count; no qualifier is used.
        let status = unsafe {
            CMIOObjectGetPropertyDataSize(
                SYSTEM_OBJECT,
                &raw const devices_address,
                0,
                ptr::null(),
                &raw mut data_size,
            )
        };
        if status != 0 {
            return Err(status);
        }

        let object_size = size_of::<ObjectId>();
        let Some(device_count) = usize::try_from(data_size)
            .ok()
            .filter(|bytes| bytes % object_size == 0)
            .map(|bytes| bytes / object_size)
        else {
            return Err(-1);
        };
        if device_count == 0 {
            return Ok(false);
        }

        let mut devices = vec![0; device_count];
        let mut data_used = 0;
        // SAFETY: `devices` has the byte capacity reported by the preceding
        // size query and remains alive for the duration of the call.
        let status = unsafe {
            CMIOObjectGetPropertyData(
                SYSTEM_OBJECT,
                &raw const devices_address,
                0,
                ptr::null(),
                data_size,
                &raw mut data_used,
                devices.as_mut_ptr().cast(),
            )
        };
        if status != 0 {
            return Err(status);
        }
        let Some(used_count) = usize::try_from(data_used)
            .ok()
            .filter(|bytes| bytes % object_size == 0)
            .map(|bytes| bytes / object_size)
            .filter(|count| *count <= devices.len())
        else {
            return Err(-1);
        };
        devices.truncate(used_count);

        let running_address = PropertyAddress {
            selector: DEVICE_RUNNING_SOMEWHERE,
            scope: SCOPE_GLOBAL,
            element: ELEMENT_MASTER,
        };
        let mut last_error = None;
        let mut read_any = false;
        for device in devices {
            let mut running = 0_u32;
            let property_size = u32::try_from(size_of::<u32>()).unwrap_or(u32::MAX);
            let mut property_used = 0;
            // SAFETY: `running` and the size counter are valid writable
            // buffers; each device ID came from CoreMediaIO itself.
            let status = unsafe {
                CMIOObjectGetPropertyData(
                    device,
                    &raw const running_address,
                    0,
                    ptr::null(),
                    property_size,
                    &raw mut property_used,
                    (&raw mut running).cast(),
                )
            };
            if status != 0 {
                last_error = Some(status);
                continue;
            }
            if property_used != property_size {
                last_error = Some(-1);
                continue;
            }
            read_any = true;
            if running != 0 {
                return Ok(true);
            }
        }
        if read_any {
            Ok(false)
        } else {
            Err(last_error.unwrap_or(-1))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{CameraDebouncer, CameraEvent, CameraPhase};

    fn debouncer_at(phase: CameraPhase) -> CameraDebouncer {
        CameraDebouncer {
            phase,
            active_confirmations: 2,
            inactive_confirmations: 2,
        }
    }

    #[test]
    fn inactive_transition_requires_two_consecutive_samples() {
        let mut debouncer = CameraDebouncer::new(1, 2);
        assert_eq!(debouncer.observe(false), Some(false));
        assert_eq!(debouncer.observe(true), Some(true));
        assert_eq!(debouncer.observe(false), None);
        assert_eq!(debouncer.observe(false), Some(false));
    }

    #[test]
    fn active_sample_cancels_pending_inactive_transition() {
        let mut debouncer = CameraDebouncer::new(1, 2);
        assert_eq!(debouncer.observe(true), Some(true));
        assert_eq!(debouncer.observe(false), None);
        assert_eq!(debouncer.observe(true), None);
        assert_eq!(debouncer.observe(false), None);
        assert_eq!(debouncer.observe(false), Some(false));
    }

    #[test]
    fn active_transition_requires_the_configured_consecutive_samples() {
        let mut debouncer = CameraDebouncer::new(2, 2);
        assert_eq!(debouncer.observe(false), Some(false));
        assert_eq!(debouncer.observe(true), None);
        assert_eq!(debouncer.observe(true), Some(true));
        assert_eq!(debouncer.observe(true), None);
    }

    #[test]
    fn an_inactive_sample_cancels_a_pending_active_transition() {
        let mut debouncer = CameraDebouncer::new(2, 2);
        assert_eq!(debouncer.observe(true), None);
        assert_eq!(debouncer.observe(false), Some(false));
        assert_eq!(debouncer.observe(true), None);
        assert_eq!(debouncer.observe(true), Some(true));
    }

    #[test]
    fn probe_error_cancels_pending_inactive_transition() {
        let mut debouncer = CameraDebouncer::new(1, 2);
        assert_eq!(debouncer.observe(true), Some(true));
        assert_eq!(debouncer.observe(false), None);
        debouncer.retain_last_state_after_probe_error();
        assert_eq!(debouncer.observe(false), None);
        assert_eq!(debouncer.observe(false), Some(false));
    }

    #[test]
    fn probe_error_cancels_pending_active_transition() {
        let mut debouncer = CameraDebouncer::new(2, 2);
        assert_eq!(debouncer.observe(false), Some(false));
        assert_eq!(debouncer.observe(true), None);
        debouncer.retain_last_state_after_probe_error();
        assert_eq!(debouncer.observe(true), None);
        assert_eq!(debouncer.observe(true), Some(true));
    }

    #[test]
    fn every_phase_handles_every_event() {
        use CameraEvent::{ProbeError, Sample};
        use CameraPhase::{
            Active, BecomingActive, BecomingInactive, Inactive, InitialActive, Unknown,
        };

        let cases = [
            (Unknown, Sample(false), Inactive, Some(false)),
            (Unknown, Sample(true), InitialActive { samples: 1 }, None),
            (Unknown, ProbeError, Unknown, None),
            (
                InitialActive { samples: 1 },
                Sample(true),
                Active,
                Some(true),
            ),
            (
                InitialActive { samples: 1 },
                Sample(false),
                Inactive,
                Some(false),
            ),
            (InitialActive { samples: 1 }, ProbeError, Unknown, None),
            (Inactive, Sample(false), Inactive, None),
            (Inactive, Sample(true), BecomingActive { samples: 1 }, None),
            (Inactive, ProbeError, Inactive, None),
            (
                BecomingActive { samples: 1 },
                Sample(true),
                Active,
                Some(true),
            ),
            (BecomingActive { samples: 1 }, Sample(false), Inactive, None),
            (BecomingActive { samples: 1 }, ProbeError, Inactive, None),
            (Active, Sample(true), Active, None),
            (Active, Sample(false), BecomingInactive { samples: 1 }, None),
            (Active, ProbeError, Active, None),
            (
                BecomingInactive { samples: 1 },
                Sample(false),
                Inactive,
                Some(false),
            ),
            (BecomingInactive { samples: 1 }, Sample(true), Active, None),
            (BecomingInactive { samples: 1 }, ProbeError, Active, None),
        ];
        for (phase, event, expected_phase, expected) in cases {
            let mut debouncer = debouncer_at(phase);
            assert_eq!(debouncer.step(event), expected, "{phase:?} {event:?}");
            assert_eq!(debouncer.phase, expected_phase, "{phase:?} {event:?}");
        }
    }

    #[test]
    fn one_confirmation_emits_the_first_sample_of_each_kind() {
        let mut debouncer = CameraDebouncer::new(1, 1);
        assert_eq!(debouncer.observe(true), Some(true));
        assert_eq!(debouncer.observe(false), Some(false));
        assert_eq!(debouncer.observe(true), Some(true));
    }
}
