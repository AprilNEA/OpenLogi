use std::num::NonZeroU32;

use openlogi_camera::{CameraControl, CameraId, StreamMode, VideoSize};
use openlogi_core::config::{CameraStreamMode, ConfigKey};

use super::events::StateEvents;
use super::{AppState, StateEvent};

impl AppState {
    /// A completed poll may be replaced if authorization is still undetermined.
    #[cfg(target_os = "macos")]
    pub(crate) fn request_camera_access(cx: &mut gpui::App) {
        use std::time::Duration;

        const TICK: Duration = Duration::from_millis(250);
        const TICKS_MAX: u32 = 2400; // 10 minutes

        openlogi_camera::request_camera_access();
        Self::update(cx, |state, cx| {
            if state
                .camera_permission_poll
                .as_ref()
                .is_some_and(|poll| !poll.is_ready())
            {
                return;
            }
            state.camera_permission_poll = Some(cx.spawn(async move |state, cx| {
                for _ in 0..TICKS_MAX {
                    cx.background_executor().timer(TICK).await;
                    if openlogi_camera::camera_authorization()
                        != openlogi_camera::CameraAuthorization::Undetermined
                    {
                        break;
                    }
                }
                state
                    .update(cx, |_, cx| cx.emit(StateEvent::CameraPermissionChanged))
                    .ok();
            }));
        });
    }

    /// Gates the camera-permission UI so it only appears when there is actually a
    /// camera to grant access to. Only the platforms that register the permission
    /// page (macOS/Linux) call this; Windows has no such page, so the method is
    /// scoped to match.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[must_use]
    pub fn has_camera(&self) -> bool {
        self.devices
            .records
            .iter()
            .any(|r| matches!(r.kind, openlogi_core::device::DeviceKind::Camera))
    }
    /// The saved value of a UVC control for `config_key`, if any.
    #[must_use]
    pub fn camera_control(&self, config_key: &ConfigKey, control: CameraControl) -> Option<i32> {
        self.config
            .device(config_key)
            .camera_controls
            .as_ref()?
            .0
            .get(control.name())
            .copied()
    }
    /// The saved state of a camera auto toggle for `config_key`, if any.
    #[must_use]
    pub fn camera_auto(
        &self,
        config_key: &ConfigKey,
        toggle: openlogi_camera::AutoToggle,
    ) -> Option<bool> {
        self.config
            .device(config_key)
            .camera_controls
            .as_ref()?
            .0
            .get(toggle.name())
            .map(|v| *v != 0)
    }
    /// No agent IPC — webcams are driven straight from the GUI over USB, so the
    /// agent never sees this.
    pub fn commit_camera_control(
        &mut self,
        config_key: &ConfigKey,
        control: CameraControl,
        value: i32,
    ) -> StateEvents {
        self.commit_camera_entries(config_key, [(control.name(), value)]);
        StateEvent::CameraChanged.into()
    }
    /// Persist a camera auto toggle for `config_key` (stored as 0/1).
    pub fn commit_camera_auto(
        &mut self,
        config_key: &ConfigKey,
        toggle: openlogi_camera::AutoToggle,
        on: bool,
    ) -> StateEvents {
        self.commit_camera_entries(config_key, [(toggle.name(), i32::from(on))]);
        StateEvent::CameraChanged.into()
    }
    /// Not checked against what the camera offers: that needs the device, so the
    /// backend resolves a stale choice to the camera's default instead.
    #[must_use]
    pub fn camera_stream_mode(&self, config_key: &ConfigKey) -> Option<StreamMode> {
        let saved = self.config.device(config_key).camera_stream_mode?;
        Some(StreamMode {
            size: VideoSize::new(saved.width.get(), saved.height.get()),
            fps: saved.fps.get(),
        })
    }

    /// It shapes the preview alone: other applications negotiate their own. No
    /// agent IPC, like the controls: the preview is driven from the GUI. Saved
    /// apart from the UVC controls, so camera profiles neither capture nor apply
    /// it.
    ///
    /// Announces nothing when `mode` is already saved, so picking the selected
    /// option again does not restart the stream, and nothing for a mode with a zero
    /// in it, which no camera offers.
    pub fn commit_camera_stream_mode(
        &mut self,
        config_key: &ConfigKey,
        mode: StreamMode,
    ) -> StateEvents {
        if self.camera_stream_mode(config_key) == Some(mode) {
            return StateEvents::none();
        }
        let (Some(width), Some(height), Some(fps)) = (
            NonZeroU32::new(mode.size.width),
            NonZeroU32::new(mode.size.height),
            NonZeroU32::new(mode.fps),
        ) else {
            return StateEvents::none();
        };
        let saved = CameraStreamMode { width, height, fps };
        self.config.edit(|config| {
            config.edit_device(config_key, |device| device.camera_stream_mode = Some(saved));
        });
        self.persist_config("camera stream mode");
        StateEvent::CameraChanged.into()
    }

    /// Persist a batch of auto toggles and control values for `config_key` as
    /// one announced change — what a reset or an applied profile writes.
    pub fn commit_camera_settings(
        &mut self,
        config_key: &ConfigKey,
        autos: &[(openlogi_camera::AutoToggle, bool)],
        values: &[(CameraControl, i32)],
    ) -> StateEvents {
        self.commit_camera_entries(
            config_key,
            autos
                .iter()
                .map(|(toggle, on)| (toggle.name(), i32::from(*on)))
                .chain(
                    values
                        .iter()
                        .map(|(control, value)| (control.name(), *value)),
                ),
        );
        StateEvent::CameraChanged.into()
    }
    fn commit_camera_entries<'a>(
        &mut self,
        config_key: &ConfigKey,
        entries: impl IntoIterator<Item = (&'a str, i32)>,
    ) {
        let mut entries = entries.into_iter().peekable();
        if entries.peek().is_none() {
            return;
        }
        self.config.edit(|config| {
            config.edit_device(config_key, |device| {
                device
                    .camera_controls
                    .get_or_insert_default()
                    .0
                    .extend(entries.map(|(name, value)| (name.to_owned(), value)));
            });
        });
        self.persist_config("camera controls");
    }
    /// The legacy `camera-<unique_id>` key is port-bound. Settings never use
    /// capture-id suffixes, unlike
    /// [`DeviceRecord::inventory_key`](super::DeviceRecord::inventory_key), so two
    /// serial-less same-model units honestly share one settings bag rather than
    /// risk cross-assigning on port moves.
    pub fn migrate_legacy_camera_key(&mut self, config_key: &ConfigKey, capture_id: &CameraId) {
        if self.camera_key_has_settings(config_key) {
            return;
        }
        let port_key = ConfigKey::legacy_model(format!("camera-{capture_id}"));
        if &port_key == config_key || !self.camera_key_has_settings(&port_key) {
            return;
        }
        self.config.edit(|config| {
            if let Some(legacy) = config.devices.remove(&port_key) {
                config.edit_device(config_key, |device| {
                    device.camera_controls = legacy.camera_controls;
                    device.camera_profiles = legacy.camera_profiles;
                    device.camera_profile = legacy.camera_profile;
                });
            }
        });
        self.persist_config("camera key migration");
    }
    fn camera_key_has_settings(&self, key: &ConfigKey) -> bool {
        let device = self.config.device(key);
        device.camera_controls.is_some()
            || !device.camera_profiles.is_empty()
            || device.camera_profile.is_some()
    }
    /// User-saved camera profiles for `config_key` (name → snapshot).
    #[must_use]
    pub fn camera_profiles(
        &self,
        config_key: &ConfigKey,
    ) -> std::collections::BTreeMap<String, openlogi_core::config::CameraControls> {
        self.config.device(config_key).camera_profiles.clone()
    }
    /// Save a custom camera profile and persist it.
    pub fn save_camera_profile(
        &mut self,
        config_key: &ConfigKey,
        name: &str,
        snap: openlogi_core::config::CameraControls,
    ) -> StateEvents {
        self.config.edit(|config| {
            config.edit_device(config_key, |device| {
                device.camera_profiles.insert(name.to_owned(), snap);
            });
        });
        self.persist_config("camera profile");
        StateEvent::CameraChanged.into()
    }
    /// A profile is always what was last seen while it was selected. Built-in
    /// profiles are never edited.
    pub fn sync_active_camera_profile(
        &mut self,
        config_key: &ConfigKey,
        snap: openlogi_core::config::CameraControls,
    ) -> StateEvents {
        let Some(active) = self.camera_active_profile(config_key) else {
            return StateEvent::CameraChanged.into();
        };
        if self.camera_profiles(config_key).contains_key(&active) {
            return self.save_camera_profile(config_key, &active, snap);
        }
        StateEvent::CameraChanged.into()
    }
    /// Delete a custom camera profile and persist the removal.
    pub fn delete_camera_profile(&mut self, config_key: &ConfigKey, name: &str) -> StateEvents {
        self.config.edit(|config| {
            config.edit_device(config_key, |device| device.delete_camera_profile(name));
        });
        self.persist_config("camera profile removal");
        StateEvent::CameraChanged.into()
    }
    /// The camera profile last applied for `config_key`, if any.
    #[must_use]
    pub fn camera_active_profile(&self, config_key: &ConfigKey) -> Option<String> {
        self.config.device(config_key).camera_profile.clone()
    }
    /// Record (and persist) which camera profile `config_key` last applied.
    pub fn commit_camera_active_profile(
        &mut self,
        config_key: &ConfigKey,
        name: Option<String>,
    ) -> StateEvents {
        self.config
            .edit(|config| config.edit_device(config_key, |device| device.camera_profile = name));
        self.persist_config("camera profile selection");
        StateEvent::CameraChanged.into()
    }
}
