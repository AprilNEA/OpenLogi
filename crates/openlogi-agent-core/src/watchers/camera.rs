//! Camera-use watcher used by standalone-light automation.
//!
//! CoreMediaIO exposes whether each camera device is running in any client.
//! Polling that read-only property covers physical webcams, virtual cameras,
//! capture cards, and SLR devices without coupling the policy to a particular
//! meeting or recording application.

use std::time::Duration;

use tokio::sync::mpsc;
#[cfg(any(target_os = "macos", test))]
use tracing::{debug, info, warn};

use super::light::WatchedLights;

/// CoreMediaIO can briefly report no running stream while a camera client
/// renegotiates or switches capture mode. Requiring two consecutive inactive
/// samples prevents that gap from turning linked lights off and back on.
#[cfg(any(target_os = "macos", test))]
const INACTIVE_CONFIRMATIONS: u8 = 2;

#[cfg(any(target_os = "macos", test))]
#[derive(Default)]
struct CameraDebouncer {
    emitted: Option<bool>,
    inactive_samples: u8,
}

#[cfg(any(target_os = "macos", test))]
impl CameraDebouncer {
    fn observe(&mut self, active: bool) -> Option<bool> {
        if active {
            self.inactive_samples = 0;
            return (self.emitted != Some(true)).then(|| {
                self.emitted = Some(true);
                true
            });
        }

        if self.emitted != Some(true) {
            return (self.emitted != Some(false)).then(|| {
                self.emitted = Some(false);
                false
            });
        }

        self.inactive_samples = self.inactive_samples.saturating_add(1);
        if self.inactive_samples < INACTIVE_CONFIRMATIONS {
            return None;
        }
        self.inactive_samples = 0;
        self.emitted = Some(false);
        Some(false)
    }

    fn retain_last_state_after_probe_error(&mut self) {
        self.inactive_samples = 0;
    }
}

/// Start the macOS camera-use watcher. Polling runs only while at least one
/// standalone light is online (`watched_lights` non-empty); with no lights
/// connected the worker sleeps parked with zero CoreMediaIO wakeups.
/// Dropping the receiver or the lights channel stops the worker promptly.
#[cfg(target_os = "macos")]
#[must_use]
pub fn spawn(period: Duration, watched_lights: WatchedLights) -> mpsc::UnboundedReceiver<bool> {
    spawn_with_probe(period, watched_lights, macos::camera_in_use)
}

#[cfg(any(target_os = "macos", test))]
fn spawn_with_probe<F>(
    period: Duration,
    mut watched_lights: WatchedLights,
    mut probe: F,
) -> mpsc::UnboundedReceiver<bool>
where
    F: FnMut() -> Result<bool, i32> + Send + 'static,
{
    let (tx, rx) = mpsc::unbounded_channel();
    let spawn_result = openlogi_core::worker::spawn("openlogi-camera-watcher", move |runtime| {
        runtime.block_on(async move {
            let mut debouncer = CameraDebouncer::default();
            loop {
                while watched_lights.borrow_and_update().is_empty() {
                    debouncer = CameraDebouncer::default();
                    tokio::select! {
                        () = tx.closed() => {
                            debug!("camera watcher receiver dropped — exiting");
                            return;
                        }
                        changed = watched_lights.changed() => {
                            if changed.is_err() {
                                debug!("watched-lights channel closed — exiting camera watcher");
                                return;
                            }
                        }
                    }
                }
                match probe() {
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
                        warn!(error, "camera state probe failed — retaining last state");
                    }
                }
                tokio::select! {
                    () = tx.closed() => {
                        debug!("camera watcher receiver dropped — exiting");
                        return;
                    }
                    changed = watched_lights.changed() => {
                        if changed.is_err() {
                            debug!("watched-lights channel closed — exiting camera watcher");
                            return;
                        }
                    }
                    () = tokio::time::sleep(period) => {}
                }
            }
        });
    });
    if let Err(error) = spawn_result {
        warn!(error = %error, "could not spawn camera watcher");
    }
    rx
}

/// Return an inert watcher on platforms that do not yet expose a supported
/// aggregate camera-use provider. Camera-linked settings retain manual power.
#[cfg(not(target_os = "macos"))]
#[must_use]
pub fn spawn(_period: Duration, _watched_lights: WatchedLights) -> mpsc::UnboundedReceiver<bool> {
    let (_tx, rx) = mpsc::unbounded_channel();
    rx
}

#[cfg(target_os = "macos")]
mod macos {
    use std::mem::size_of;
    use std::ptr;

    use objc2_core_media_io::{
        CMIOObjectGetPropertyData, CMIOObjectGetPropertyDataSize, CMIOObjectID,
        CMIOObjectPropertyAddress, CMIOObjectPropertySelector,
        kCMIODevicePropertyDeviceIsRunningSomewhere, kCMIOHardwarePropertyDevices,
        kCMIOObjectPropertyElementMain, kCMIOObjectPropertyScopeGlobal, kCMIOObjectSystemObject,
    };

    fn global_property(selector: CMIOObjectPropertySelector) -> CMIOObjectPropertyAddress {
        CMIOObjectPropertyAddress {
            mSelector: selector,
            mScope: kCMIOObjectPropertyScopeGlobal,
            mElement: kCMIOObjectPropertyElementMain,
        }
    }

    #[expect(
        unsafe_code,
        reason = "CoreMediaIO property reads write to caller-provided buffers"
    )]
    pub(super) fn camera_in_use() -> Result<bool, i32> {
        let devices_address = global_property(kCMIOHardwarePropertyDevices);
        let mut data_size = 0;
        // SAFETY: CoreMediaIO receives a valid system-object property address
        // and a writable UInt32 for the byte count; no qualifier is used.
        let status = unsafe {
            CMIOObjectGetPropertyDataSize(
                kCMIOObjectSystemObject,
                &raw const devices_address,
                0,
                ptr::null(),
                &raw mut data_size,
            )
        };
        if status != 0 {
            return Err(status);
        }

        let object_size = size_of::<CMIOObjectID>();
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

        let mut devices: Vec<CMIOObjectID> = vec![0; device_count];
        let mut data_used = 0;
        // SAFETY: `devices` has the byte capacity reported by the preceding
        // size query and remains alive for the duration of the call.
        let status = unsafe {
            CMIOObjectGetPropertyData(
                kCMIOObjectSystemObject,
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

        let running_address = global_property(kCMIODevicePropertyDeviceIsRunningSomewhere);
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
    use super::CameraDebouncer;

    #[test]
    fn inactive_transition_requires_two_consecutive_samples() {
        let mut debouncer = CameraDebouncer::default();
        assert_eq!(debouncer.observe(false), Some(false));
        assert_eq!(debouncer.observe(true), Some(true));
        assert_eq!(debouncer.observe(false), None);
        assert_eq!(debouncer.observe(false), Some(false));
    }

    #[test]
    fn active_sample_cancels_pending_inactive_transition() {
        let mut debouncer = CameraDebouncer::default();
        assert_eq!(debouncer.observe(true), Some(true));
        assert_eq!(debouncer.observe(false), None);
        assert_eq!(debouncer.observe(true), None);
        assert_eq!(debouncer.observe(false), None);
        assert_eq!(debouncer.observe(false), Some(false));
    }

    #[test]
    fn probe_error_cancels_pending_inactive_transition() {
        let mut debouncer = CameraDebouncer::default();
        assert_eq!(debouncer.observe(true), Some(true));
        assert_eq!(debouncer.observe(false), None);
        debouncer.retain_last_state_after_probe_error();
        assert_eq!(debouncer.observe(false), None);
        assert_eq!(debouncer.observe(false), Some(false));
    }

    #[test]
    fn camera_watcher_stays_idle_without_lights_and_probes_once_a_light_appears() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Duration;

        use openlogi_hid::{DeviceRoute, LitraModel};
        use tokio::sync::watch;

        use super::super::light::WatchedLight;
        use super::spawn_with_probe;

        let probes = Arc::new(AtomicUsize::new(0));
        let probe_count = Arc::clone(&probes);
        let (lights_tx, lights_rx) = watch::channel(Arc::new(Vec::new()));
        let mut rx = spawn_with_probe(Duration::from_millis(10), lights_rx, move || {
            probe_count.fetch_add(1, Ordering::AcqRel);
            Ok(true)
        });

        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(
            probes.load(Ordering::Acquire),
            0,
            "camera watcher must not poll while no standalone lights are online"
        );

        let light = WatchedLight {
            route: DeviceRoute::Direct {
                vendor_id: 0x046d,
                product_id: 0xc900,
            },
            model: LitraModel::Glow,
        };
        lights_tx.send(Arc::new(vec![light])).unwrap();

        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let mut received = None;
        while std::time::Instant::now() < deadline {
            if let Ok(value) = rx.try_recv() {
                received = Some(value);
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(received, Some(true));
        assert!(probes.load(Ordering::Acquire) >= 1);
    }
}
