use hidpp::feature::{
    CreatableFeature,
    backlight::{
        BacklightConfig, BacklightEffect, BacklightEffectList, BacklightFeature, BacklightInfo,
        BacklightMode as FirmwareMode, BacklightOptions, BacklightStatus as FirmwareStatus,
        SetBacklightConfig,
    },
};
use tracing::debug;

use crate::SharedChannel;
use crate::backend::HidBackend;
use crate::backlight::{
    BacklightChange, BacklightControls, BacklightDuration, BacklightLevel, BacklightMode,
    BacklightState, BacklightStatus,
};
use crate::channel::route::DeviceRoute;
use openlogi_core::device::UnitId;

use super::{
    HidppOperation, WriteError, classify_hidpp_error, open_feature_with_version, with_route,
};

/// Solaar's `Backlight2Level` setting requires it. Logi Options+ 2.8 does not
/// check the version in `_set_backlight_level`, so this is the conservative
/// choice: an older keyboard is refused a level rather than sent one it may
/// not apply.
const LEVEL_VERSION: u8 = 3;

/// Solaar's `Backlight2Duration` requires it. The durations are in the config
/// this write already round-trips, but an older keyboard is refused a timer
/// rather than sent one it may not apply.
const DURATION_VERSION: u8 = 3;

/// The source enum is `#[non_exhaustive]`; an unmodelled future variant maps to
/// [`BacklightMode::None`], which callers treat as "firmware picks".
fn mode_from_firmware(mode: FirmwareMode) -> BacklightMode {
    match mode {
        FirmwareMode::Automatic => BacklightMode::Automatic,
        FirmwareMode::TemporaryManual => BacklightMode::TemporaryManual,
        FirmwareMode::PermanentManual => BacklightMode::PermanentManual,
        _ => BacklightMode::None,
    }
}

/// [`BacklightMode::TemporaryManual`] is the mode the *keyboard* enters when
/// the user presses its backlight keys; `setBacklightConfig` cannot write it,
/// so it is sent as [`FirmwareMode::Automatic`] — the firmware's own fallback
/// once software takes over the level.
fn mode_to_firmware(mode: BacklightMode) -> FirmwareMode {
    match mode {
        BacklightMode::None => FirmwareMode::None,
        BacklightMode::Automatic | BacklightMode::TemporaryManual => FirmwareMode::Automatic,
        BacklightMode::PermanentManual => FirmwareMode::PermanentManual,
    }
}

/// The source enum is `#[non_exhaustive]`; an unmodelled future variant maps to
/// [`BacklightStatus::AlsAutomatic`], the firmware's out-of-box behaviour.
fn status_from_firmware(status: FirmwareStatus) -> BacklightStatus {
    match status {
        FirmwareStatus::DisabledBySoftware => BacklightStatus::DisabledBySoftware,
        FirmwareStatus::DisabledByCriticalBattery => BacklightStatus::DisabledByCriticalBattery,
        FirmwareStatus::AlsSaturated => BacklightStatus::AlsSaturated,
        FirmwareStatus::TemporaryManual => BacklightStatus::TemporaryManual,
        FirmwareStatus::PermanentManual => BacklightStatus::PermanentManual,
        _ => BacklightStatus::AlsAutomatic,
    }
}

fn controls_from(
    mode: BacklightMode,
    options: BacklightOptions,
    version: u8,
    nb_levels: u8,
) -> BacklightControls {
    // The K868 reports feature version 4 but answers `getConfig` in the v3
    // layout (see `get_backlight_config_versioned`). Its capability word does
    // not advertise the manual-mode bits, yet the level and duration bytes
    // were measured to apply, so v4 offers exactly those two controls —
    // automatic brightness and the power-save toggle stay unoffered.
    if version >= 4 {
        let manual = matches!(mode, BacklightMode::PermanentManual | BacklightMode::None);
        let mut controls = BacklightControls::empty();
        if manual && nb_levels > 1 {
            controls |= BacklightControls::LEVEL;
        }
        return controls | BacklightControls::DURATION;
    }
    let manual = options.contains(BacklightOptions::PERM_MANUAL_SUPPORTED);
    let mut controls = BacklightControls::empty();
    // A switch between the sensor and a held level needs both.
    if manual && options.contains(BacklightOptions::AUTO_MODE_SUPPORTED) {
        controls |= BacklightControls::AUTOMATIC;
    }
    if manual && version >= LEVEL_VERSION && nb_levels > 1 {
        controls |= BacklightControls::LEVEL;
    }
    if options.contains(BacklightOptions::PWR_SAVE_SUPPORTED) {
        controls |= BacklightControls::POWER_SAVE;
    }
    if version >= DURATION_VERSION {
        controls |= BacklightControls::DURATION;
    }
    controls
}

async fn read_raw(
    feature: &BacklightFeature,
    version: u8,
) -> Result<(BacklightConfig, BacklightInfo), WriteError> {
    let config = feature
        .get_backlight_config_versioned(version)
        .await
        .map_err(|e| {
            classify_hidpp_error(e, HidppOperation::ReadBacklight, BacklightFeature::ID)
        })?;
    let info = feature.get_backlight_info().await.map_err(|e| {
        classify_hidpp_error(e, HidppOperation::ReadBacklight, BacklightFeature::ID)
    })?;
    Ok((config, info))
}

fn state_from(config: &BacklightConfig, info: &BacklightInfo, version: u8) -> BacklightState {
    let mode = mode_from_firmware(config.mode);
    BacklightState {
        enabled: config.enabled,
        mode,
        status: status_from_firmware(info.status),
        current_level: BacklightLevel::new(info.current_level),
        nb_levels: info.nb_levels,
        power_save: config.options.contains(BacklightOptions::PWR_SAVE),
        controls: controls_from(mode, config.options, version, info.nb_levels),
        // The timer Logi Options+ shows is the hands-out fade-out. Below the
        // duration version the bytes are preserved on other writes but not
        // reported as a timer software set.
        duration: if version >= DURATION_VERSION {
            BacklightDuration::from_units(config.duration_hands_out)
        } else {
            None
        },
    }
}

/// [`BacklightChange::Automatic`] `(false)` freezes the level the keyboard shows
/// now, so turning the sensor off changes nothing visible and never guesses at
/// the stored level, which may be a deliberate `0`. Below feature version 3
/// software does not choose the level, so the stored one is written back as read
/// and not checked.
fn held_level(
    change: BacklightChange,
    info: &BacklightInfo,
    controls: BacklightControls,
) -> Option<BacklightLevel> {
    match change {
        BacklightChange::Level(level) => Some(level),
        BacklightChange::Automatic(false) if controls.contains(BacklightControls::LEVEL) => {
            Some(BacklightLevel::new(info.current_level))
        }
        _ => None,
    }
}

/// Everything `change` does not touch is written back as read, except a mode of
/// [`BacklightMode::TemporaryManual`], which `setBacklightConfig` cannot write;
/// see [`update_backlight_on`].
fn request_for(
    config: &BacklightConfig,
    change: BacklightChange,
    held: Option<BacklightLevel>,
) -> SetBacklightConfig {
    let mut request = SetBacklightConfig {
        enabled: config.enabled,
        options: config.options,
        mode: mode_to_firmware(mode_from_firmware(config.mode)),
        // `None` sends the 0xff "do not change" sentinel, keeping whichever
        // effect the device already runs.
        effect: None,
        current_level: config.current_level,
        duration_hands_out: config.duration_hands_out,
        duration_hands_in: config.duration_hands_in,
        duration_powered: config.duration_powered,
        duration_not_powered: config.duration_not_powered,
    };
    match change {
        BacklightChange::Enabled(enabled) => request.enabled = enabled,
        BacklightChange::Automatic(true) => request.mode = FirmwareMode::Automatic,
        BacklightChange::Automatic(false) | BacklightChange::Level(_) => {
            request.mode = FirmwareMode::PermanentManual;
            if let Some(level) = held {
                request.current_level = level.into_inner();
            }
        }
        BacklightChange::PowerSave(on) => request.options.set(BacklightOptions::PWR_SAVE, on),
        // One Options+ timer covers both inactivity fades. MX Keys keeps them
        // equal and leaves the plugged-in timeout (`duration_powered`) and the
        // unverified fourth duration alone.
        BacklightChange::Duration(duration) => {
            let units = duration.units();
            request.duration_hands_out = units;
            request.duration_hands_in = units;
        }
    }
    request
}

fn carries(
    config: &BacklightConfig,
    change: BacklightChange,
    held: Option<BacklightLevel>,
    version: u8,
) -> bool {
    let mode = mode_from_firmware(config.mode);
    // The K868 v4 keeps reporting `None` as its mode (options bits 3..4 stay
    // clear), which is the state a held level lives in on that firmware.
    let manual_held =
        mode == BacklightMode::PermanentManual || (version >= 4 && mode == BacklightMode::None);
    match change {
        BacklightChange::Enabled(enabled) => config.enabled == enabled,
        BacklightChange::Automatic(true) => {
            matches!(
                mode,
                BacklightMode::Automatic | BacklightMode::TemporaryManual
            )
        }
        BacklightChange::Automatic(false) | BacklightChange::Level(_) => {
            manual_held && held.is_none_or(|level| config.current_level == level.into_inner())
        }
        BacklightChange::PowerSave(on) => config.options.contains(BacklightOptions::PWR_SAVE) == on,
        BacklightChange::Duration(duration) => {
            let units = duration.units();
            config.duration_hands_out == units && config.duration_hands_in == units
        }
    }
}

/// `FeatureUnsupported` when the device does not expose HID++ `0x1982` — RGB
/// keyboards (`0x8070` / `0x8080`) and every mouse fall in that group.
pub async fn get_backlight(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
) -> Result<BacklightState, WriteError> {
    with_route(backend, route, move |channel| async move {
        get_backlight_on(&channel).await
    })
    .await
}

/// Read the current backlight state on an already-open [`SharedChannel`].
pub async fn get_backlight_on(shared: &SharedChannel) -> Result<BacklightState, WriteError> {
    let mut device = shared.open().await?;
    let (feature, version) = open_feature_with_version::<BacklightFeature>(&mut device).await?;
    let (config, info) = read_raw(&feature, version).await?;
    Ok(state_from(&config, &info, version))
}

/// A read-modify-write of the whole `setBacklightConfig` into non-volatile
/// memory, as Logi Options+ does: the change survives reconnects, host
/// switches and power cycles, so nothing needs to re-apply it. Whatever
/// `change` does not touch is written back as read, so turning the backlight
/// off and on again returns it as it was. A duration sets both inactivity
/// fades, while the plugged-in timeout stays as read. Disabling sets the
/// firmware's own master switch: the LEDs stay dark whatever the sensors see.
///
/// The mode survives too, except from [`BacklightMode::TemporaryManual`] —
/// the state the keyboard enters on its own when the user presses its
/// backlight keys. `setBacklightConfig` cannot write that mode, so it lands
/// in [`BacklightMode::Automatic`] and the level goes back under ambient-light
/// control. Promoting it to [`BacklightMode::PermanentManual`] would hold the
/// level but make a deliberately temporary adjustment permanent, so the
/// firmware's own fallback wins instead. Read the mode first and tell the user
/// when this applies.
///
/// # Errors
///
/// - `FeatureUnsupported` when the device does not expose HID++ `0x1982` —
///   RGB keyboards (`0x8070` / `0x8080`) and every mouse fall in that group.
/// - `BacklightChangeUnsupported` when a fresh read shows the keyboard does
///   not offer `change` (see [`BacklightState::accepts`]); nothing is written.
/// - `BacklightNotApplied` when the keyboard acknowledges the write but the
///   configuration read back afterwards does not carry `change`.
pub async fn update_backlight_on(
    shared: &SharedChannel,
    change: BacklightChange,
) -> Result<BacklightState, WriteError> {
    let index = shared.device_index();
    let mut device = shared.open().await?;
    let (feature, version) = open_feature_with_version::<BacklightFeature>(&mut device).await?;
    let (config, info) = read_raw(&feature, version).await?;
    let before = state_from(&config, &info, version);
    if !before.accepts(change) {
        return Err(WriteError::BacklightChangeUnsupported { change });
    }
    let held = held_level(change, &info, before.controls);
    let mut request = request_for(&config, change, held);
    if version >= 4 {
        // Measured on the Signature Mechanical K868: its v4 firmware answers
        // `InvalidArgument` to any `setConfig` whose options byte carries
        // mode bits 3..4, so a level or duration write keeps the byte as read.
        request.mode = FirmwareMode::None;
    }
    feature.set_backlight_config(request).await.map_err(|e| {
        classify_hidpp_error(e, HidppOperation::WriteBacklight, BacklightFeature::ID)
    })?;
    debug!(index = index.get(), %change, "wrote backlight config");
    let (config, info) = read_raw(&feature, version).await?;
    if !carries(&config, change, held, version) {
        return Err(WriteError::BacklightNotApplied { change });
    }
    Ok(state_from(&config, &info, version))
}

/// The predefined effects the cycle walks, in Logi Options+ order. `None`
/// (v3 effect byte 1) is excluded: it is the "no effect" sentinel, not a
/// mode. A v3 `getConfig` effect list narrower than the full set narrows the
/// walk; a device whose `getConfig` carries no list (or a list without any
/// known effect) walks the full measured set.
fn effect_cycle_list(config: &BacklightConfig) -> Vec<BacklightEffect> {
    const ALL: [BacklightEffect; 6] = [
        BacklightEffect::Static,
        BacklightEffect::Breathing,
        BacklightEffect::Contrast,
        BacklightEffect::Reaction,
        BacklightEffect::Random,
        BacklightEffect::Waves,
    ];
    const FLAGS: [BacklightEffectList; 6] = [
        BacklightEffectList::STATIC,
        BacklightEffectList::BREATHING,
        BacklightEffectList::CONTRAST,
        BacklightEffectList::REACTION,
        BacklightEffectList::RANDOM,
        BacklightEffectList::WAVES,
    ];
    if config.effect_list.is_empty() {
        return ALL.into();
    }
    let listed: Vec<BacklightEffect> = ALL
        .into_iter()
        .zip(FLAGS)
        .filter(|(_, flag)| config.effect_list.contains(*flag))
        .map(|(effect, _)| effect)
        .collect();
    if listed.is_empty() {
        ALL.into()
    } else {
        listed
    }
}

/// Cycles the predefined backlight effect on an already-open channel: static →
/// breathing → contrast → reaction → random → waves → static, matching what the
/// Signature Mechanical K868's firmware does from F6 under Logi Options+. The
/// firmware exposes no effect-cycle command of its own, so software owns the
/// step: the current effect comes from `getBacklightInfo`, the next one is
/// written with `setBacklightEffect` (volatile, RAM-only — a firmware-set
/// effect never clobbers the stored config). Returns the applied effect's
/// byte.
///
/// A receiver slot can be paired to another device between the key press and
/// this queued write, and the route alone cannot tell. The write therefore
/// reads the device's `0x0003` unit ID first and refuses a different device
/// with [`WriteError::DeviceNotFound`]; an unknown `unit_id`, or a device that
/// reports none, skips the comparison.
pub async fn cycle_backlight_effect_on(
    shared: &SharedChannel,
    unit_id: UnitId,
) -> Result<u8, WriteError> {
    let index = shared.device_index();
    let mut device = shared.open().await?;
    ensure_unit_id(&mut device, unit_id).await?;
    let (feature, version) = open_feature_with_version::<BacklightFeature>(&mut device).await?;
    let (config, info) = read_raw(&feature, version).await?;
    let list = effect_cycle_list(&config);
    let current = u8::from(info.effect);
    let next = list
        .iter()
        .copied()
        .find(|effect| u8::from(*effect) > current)
        .unwrap_or(list[0]);
    feature.set_backlight_effect(next).await.map_err(|e| {
        classify_hidpp_error(e, HidppOperation::WriteBacklight, BacklightFeature::ID)
    })?;
    debug!(
        index = index.get(),
        effect = u8::from(next),
        "cycled backlight effect"
    );
    Ok(next.into())
}

/// The same preflight [`crate::session::host_switch`] runs before its writes:
/// a known expected unit against a device that reports a different one fails
/// before anything is written.
async fn ensure_unit_id(
    device: &mut hidpp::device::Device,
    expected: UnitId,
) -> Result<(), WriteError> {
    if !expected.is_known() {
        return Ok(());
    }
    let Some(reported) = crate::write::unit_id(device, HidppOperation::WriteBacklight).await?
    else {
        return Ok(());
    };
    if reported == expected {
        Ok(())
    } else {
        debug!(expected = %expected, reported = %reported, "another device answers on the route; not cycling the backlight effect");
        Err(WriteError::DeviceNotFound)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    use crate::channel::scripted::{ScriptedRawHidChannel, scripted_channel};

    const BACKLIGHT_INDEX: u8 = 0x08;
    const NB_LEVELS: u8 = 8;
    const SHOWN_LEVEL: u8 = 4;

    #[derive(Clone, Copy)]
    struct Keyboard {
        /// The `getBacklightConfig` payload.
        config: [u8; 16],
        version: u8,
        short_config_reply: bool,
        /// Acknowledge `setBacklightConfig` but keep the old level.
        ignores_level: bool,
    }

    impl Keyboard {
        /// Durations 0x0001 / 0x0002 / 0x0003 and a non-zero fourth duration 0x0405.
        fn v3() -> Self {
            let mut config = [0u8; 16];
            config[0] = 1;
            config[1] = u8::from(FirmwareMode::Automatic) << 3;
            config[2] = capability_byte(
                BacklightOptions::AUTO_MODE_SUPPORTED
                    | BacklightOptions::PERM_MANUAL_SUPPORTED
                    | BacklightOptions::PWR_SAVE_SUPPORTED,
            );
            config[5] = 4;
            config[6..14].copy_from_slice(&[0x01, 0, 0x02, 0, 0x03, 0, 0x05, 0x04]);
            Self {
                config,
                version: 3,
                short_config_reply: false,
                ignores_level: false,
            }
        }

        fn mode(mut self, mode: FirmwareMode) -> Self {
            self.config[1] = (self.config[1] & !(0b11 << 3)) | (u8::from(mode) << 3);
            self
        }

        fn level(mut self, level: u8) -> Self {
            self.config[5] = level;
            self
        }

        fn options_low(mut self, options: BacklightOptions) -> Self {
            self.config[1] |= options.bits().to_le_bytes()[0];
            self
        }

        fn capabilities(mut self, options: BacklightOptions) -> Self {
            self.config[2] = capability_byte(options);
            self
        }

        /// The captured Signature Mechanical K868 layout: feature version 4
        /// answers `getConfig` in the standard v3 layout — enabled, options
        /// (`0x4525`), effect list (`0x007d`), level 5, durations 6/6/60/6
        /// units (30 s / 30 s / 300 s / 30 s).
        fn v4() -> Self {
            let mut config = [0u8; 16];
            config[..14].copy_from_slice(&[
                0x01, 0x25, 0x45, 0x7d, 0x00, 0x05, 0x06, 0x00, 0x06, 0x00, 0x3c, 0x00, 0x06, 0x00,
            ]);
            Self {
                config,
                version: 4,
                short_config_reply: false,
                ignores_level: false,
            }
        }
    }

    /// The high (capability) byte of the config's options field.
    fn capability_byte(options: BacklightOptions) -> u8 {
        options.bits().to_le_bytes()[1]
    }

    fn stateful_backlight(
        keyboard: Keyboard,
    ) -> (ScriptedRawHidChannel, crate::replay::ReplayChannelHandle) {
        let state = Mutex::new(keyboard.config);
        ScriptedRawHidChannel::with_dynamic_responder(move |request| {
            if request.len() < 7 || !matches!(request[0], 0x10 | 0x11) {
                return None;
            }
            let mut payload = [0u8; 16];
            let long = match (request[2], request[3] >> 4) {
                (0x00, 0x01) => {
                    payload[0] = 4;
                    false
                }
                (0x00, 0x00) => {
                    if u16::from_be_bytes([request[4], request[5]]) == BacklightFeature::ID {
                        payload[0] = BACKLIGHT_INDEX;
                        payload[2] = keyboard.version;
                    }
                    false
                }
                (BACKLIGHT_INDEX, 0x00) => {
                    payload = *state.lock().expect("backlight state");
                    !keyboard.short_config_reply
                }
                (BACKLIGHT_INDEX, 0x01) => {
                    let mut current = state.lock().expect("backlight state");
                    current[0] = request[4];
                    current[1] = request[5];
                    // Both v3 and the K868's v4 firmware take the setConfig
                    // request in the standard layout: level at byte 3 of the
                    // payload (report byte 7) and the four durations behind it.
                    if !keyboard.ignores_level {
                        current[5] = request[7];
                    }
                    current[6..14].copy_from_slice(&request[8..16]);
                    true
                }
                (BACKLIGHT_INDEX, 0x02) => {
                    let current = state.lock().expect("backlight state");
                    // On the K868 the info and config level bytes stay in
                    // step; the v3 harness models them apart, so the sensor's
                    // shown level stays fixed there.
                    let level = if keyboard.version >= 4 {
                        current[5]
                    } else {
                        SHOWN_LEVEL
                    };
                    payload[..4].copy_from_slice(&[
                        NB_LEVELS,
                        level,
                        // A v4 keyboard reports a status byte the v3 vocabulary
                        // never defined (the K868 sends 6 while an effect runs).
                        if keyboard.version >= 4 {
                            6
                        } else {
                            u8::from(FirmwareStatus::AlsAutomatic)
                        },
                        u8::from(hidpp::feature::backlight::BacklightEffect::Static),
                    ]);
                    true
                }
                _ => return None,
            };
            Some(if long {
                crate::channel::scripted::long_reply(request, payload)
            } else {
                crate::channel::scripted::short_reply(request, [payload[0], payload[1], payload[2]])
            })
        })
    }

    fn config_writes(handle: &crate::replay::ReplayChannelHandle) -> Vec<Vec<u8>> {
        handle
            .written_reports()
            .into_iter()
            .filter(|report| {
                report.len() >= 16 && report[2] == BACKLIGHT_INDEX && report[3] >> 4 == 0x01
            })
            .map(|report| report[4..16].to_vec())
            .collect()
    }

    async fn update(
        keyboard: Keyboard,
        change: BacklightChange,
    ) -> (Result<BacklightState, WriteError>, Vec<Vec<u8>>) {
        let (raw, handle) = stateful_backlight(keyboard);
        let channel = scripted_channel(raw).await;
        let shared = SharedChannel::new(
            channel,
            crate::DeviceRoute::Direct {
                vendor_id: 0x046d,
                product_id: 0xb35b,
            },
        );
        let result = update_backlight_on(&shared, change).await;
        (result, config_writes(&handle))
    }

    /// The effect (`0xff`) is always "do not change".
    fn written(enabled: u8, options_byte: u8, level: u8) -> Vec<u8> {
        vec![
            enabled,
            options_byte,
            0xff,
            level,
            0x01,
            0,
            0x02,
            0,
            0x03,
            0,
            // Bytes 10..12: the fourth duration, written back as read.
            0x05,
            0x04,
        ]
    }

    const AUTOMATIC: u8 = 1 << 3;
    const PERMANENT: u8 = 3 << 3;

    #[tokio::test]
    async fn toggling_keeps_the_fourth_fade_out_duration() -> Result<(), WriteError> {
        let (state, writes) = update(Keyboard::v3(), BacklightChange::Enabled(false)).await;
        assert!(!state?.enabled);
        assert_eq!(writes, vec![written(0, AUTOMATIC, 4)]);
        Ok(())
    }

    #[tokio::test]
    async fn every_change_writes_the_unmodelled_option_bits_back_as_read() -> Result<(), WriteError>
    {
        // Bits 5..=7 of the options byte have no flag. Logi Options+ 2.8
        // reads bit 5 as a third mode bit; Solaar and OpenLogi read two. The
        // keyboard's value goes back as read either way.
        const UNMODELLED: u8 = 0b1110_0000;
        let saving = BacklightOptions::PWR_SAVE.bits().to_le_bytes()[0];
        let keyboard =
            Keyboard::v3().options_low(BacklightOptions::from_bits_retain(UNMODELLED.into()));
        for (change, expected) in [
            (
                BacklightChange::Enabled(false),
                written(0, UNMODELLED | AUTOMATIC, 4),
            ),
            (
                BacklightChange::PowerSave(true),
                written(1, UNMODELLED | AUTOMATIC | saving, 4),
            ),
            // A mode change rewrites bits 3..=4 only.
            (
                BacklightChange::Level(2.into()),
                written(1, UNMODELLED | PERMANENT, 2),
            ),
        ] {
            let (state, writes) = update(keyboard, change).await;
            state?;
            assert_eq!(writes, vec![expected], "{change}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn a_short_config_reply_is_never_written_back() {
        // A three-byte reply would zero-fill the level and every duration.
        let keyboard = Keyboard {
            short_config_reply: true,
            ..Keyboard::v3()
        };
        let (state, writes) = update(keyboard, BacklightChange::Enabled(false)).await;
        assert!(matches!(state, Err(WriteError::UnsupportedResponse { .. })));
        assert!(writes.is_empty());
    }

    #[tokio::test]
    async fn a_level_is_held_in_permanent_manual_mode() -> Result<(), WriteError> {
        let (state, writes) = update(Keyboard::v3(), BacklightChange::Level(2.into())).await;
        let state = state?;
        assert_eq!(writes, vec![written(1, PERMANENT, 2)]);
        assert_eq!(state.mode, BacklightMode::PermanentManual);
        assert!(state.controls.contains(BacklightControls::LEVEL));
        Ok(())
    }

    /// The captured v4 keyboard (Signature Mechanical K868) reads through the
    /// standard layout and writes every byte back as the firmware reports it.
    /// Each assertion dies with its reverted fix:
    ///
    /// - reintroduce a v4-specific config layout (durations starting two
    ///   bytes early), and the duration reads 6400 s instead of 30 s, the
    ///   write carries level `0x7d` and is rejected;
    /// - revert the unknown-status fallback in `get_backlight_info`, and the
    ///   v4 status byte fails the whole read before anything is asserted.
    #[tokio::test]
    async fn a_captured_v4_keyboard_reads_and_writes_through_its_layout() -> Result<(), WriteError>
    {
        let keyboard = Keyboard::v4();

        let (raw, _handle) = stateful_backlight(keyboard);
        let channel = scripted_channel(raw).await;
        let shared = SharedChannel::new(
            channel,
            crate::DeviceRoute::Direct {
                vendor_id: 0x046d,
                product_id: 0xb35b,
            },
        );
        let state = get_backlight_on(&shared).await?;
        assert!(state.enabled);
        assert_eq!(state.mode, BacklightMode::None);
        assert_eq!(
            state.status,
            BacklightStatus::AlsAutomatic,
            "the unmodelled v4 status byte degrades, never fails"
        );
        assert_eq!(state.current_level, BacklightLevel::new(5));
        assert_eq!(state.nb_levels, NB_LEVELS);
        assert_eq!(
            state.duration,
            Some(duration(30)),
            "the captured 6-unit fade-out is 30 seconds, not 6400"
        );
        assert!(
            !state.controls.contains(BacklightControls::AUTOMATIC),
            "v4 offers no automatic brightness: its firmware does not advertise manual mode"
        );
        assert!(state.controls.contains(BacklightControls::LEVEL));
        assert!(state.controls.contains(BacklightControls::DURATION));

        let v4_written = |level: u8, out: u8, hands_in: u8| {
            vec![1, 0x25, 0xff, level, out, 0, hands_in, 0, 0x3c, 0, 0x06, 0]
        };

        let (result, writes) = update(keyboard, BacklightChange::Duration(duration(10))).await;
        let state = result?;
        assert_eq!(
            writes,
            vec![v4_written(5, 2, 2)],
            "the duration lands in the two inactivity fades and keeps the rest"
        );
        assert_eq!(state.duration, Some(duration(10)));

        let (result, writes) = update(keyboard, BacklightChange::Level(2.into())).await;
        let state = result?;
        assert_eq!(
            writes,
            vec![v4_written(2, 6, 6)],
            "the mode byte stays as read, the level still applies"
        );
        assert_eq!(state.mode, BacklightMode::None);
        assert_eq!(state.current_level, BacklightLevel::new(2));
        Ok(())
    }

    #[tokio::test]
    async fn turning_the_sensor_off_freezes_the_level_shown_now() -> Result<(), WriteError> {
        // Whatever level is stored — one software set, or a deliberate 0 —
        // the keyboard keeps showing what the sensor chose.
        for stored in [6, 0] {
            let keyboard = Keyboard::v3().level(stored);
            let (state, writes) = update(keyboard, BacklightChange::Automatic(false)).await;
            assert_eq!(
                state?.mode,
                BacklightMode::PermanentManual,
                "stored {stored}"
            );
            assert_eq!(
                writes,
                vec![written(1, PERMANENT, SHOWN_LEVEL)],
                "stored {stored}"
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn before_version_3_turning_the_sensor_off_keeps_the_stored_level()
    -> Result<(), WriteError> {
        // Software does not choose the level there, so the stored one goes
        // back as read and a keyboard that ignores the byte still succeeds.
        let keyboard = Keyboard {
            version: 2,
            ignores_level: true,
            ..Keyboard::v3().level(6)
        };
        let (state, writes) = update(keyboard, BacklightChange::Automatic(false)).await;
        assert_eq!(state?.mode, BacklightMode::PermanentManual);
        assert_eq!(writes, vec![written(1, PERMANENT, 6)]);
        Ok(())
    }

    #[tokio::test]
    async fn turning_the_sensor_on_keeps_the_stored_level() -> Result<(), WriteError> {
        let keyboard = Keyboard::v3().mode(FirmwareMode::PermanentManual).level(2);
        let (state, writes) = update(keyboard, BacklightChange::Automatic(true)).await;
        assert!(state?.is_automatic());
        assert_eq!(writes, vec![written(1, AUTOMATIC, 2)]);
        Ok(())
    }

    #[tokio::test]
    async fn battery_saving_flips_only_its_own_option() -> Result<(), WriteError> {
        let wow = BacklightOptions::WOW.bits().to_le_bytes()[0];
        let saving = BacklightOptions::PWR_SAVE.bits().to_le_bytes()[0];
        let keyboard = Keyboard::v3().options_low(BacklightOptions::WOW);
        let (state, writes) = update(keyboard, BacklightChange::PowerSave(true)).await;
        assert!(state?.power_save);
        assert_eq!(writes, vec![written(1, AUTOMATIC | wow | saving, 4)]);

        let keyboard =
            Keyboard::v3().options_low(BacklightOptions::WOW | BacklightOptions::PWR_SAVE);
        let (state, writes) = update(keyboard, BacklightChange::PowerSave(false)).await;
        assert!(!state?.power_save);
        assert_eq!(writes, vec![written(1, AUTOMATIC | wow, 4)]);
        Ok(())
    }

    fn duration(seconds: u16) -> BacklightDuration {
        BacklightDuration::try_from(seconds).expect("a listed step is a valid duration")
    }

    #[tokio::test]
    async fn a_duration_sets_both_inactivity_fades_and_keeps_the_rest() -> Result<(), WriteError> {
        let (state, writes) = update(Keyboard::v3(), BacklightChange::Duration(duration(15))).await;
        let state = state?;
        assert_eq!(state.duration, Some(duration(15)));
        assert_eq!(state.mode, BacklightMode::Automatic);
        assert!(state.controls.contains(BacklightControls::DURATION));
        // 15 seconds is 3 units. Powered stays 3; the fourth duration stays
        // 0x0405. Both inactivity fades become 3.
        assert_eq!(
            writes,
            vec![vec![
                1, AUTOMATIC, 0xff, 4, 0x03, 0, 0x03, 0, 0x03, 0, 0x05, 0x04
            ]]
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_change_the_keyboard_does_not_offer_writes_nothing() {
        let before_v3 = Keyboard {
            version: 2,
            ..Keyboard::v3()
        };
        let no_saving = Keyboard::v3().capabilities(
            BacklightOptions::AUTO_MODE_SUPPORTED | BacklightOptions::PERM_MANUAL_SUPPORTED,
        );
        let no_sensor = Keyboard::v3().capabilities(BacklightOptions::PERM_MANUAL_SUPPORTED);
        for (keyboard, change) in [
            (before_v3, BacklightChange::Level(2.into())),
            (before_v3, BacklightChange::Duration(duration(15))),
            (Keyboard::v3(), BacklightChange::Level(NB_LEVELS.into())),
            (no_saving, BacklightChange::PowerSave(true)),
            (no_saving, BacklightChange::PowerSave(true)),
            (no_sensor, BacklightChange::Automatic(true)),
        ] {
            let (state, writes) = update(keyboard, change).await;
            assert!(
                matches!(state, Err(WriteError::BacklightChangeUnsupported { change: c }) if c == change),
                "{change}: {state:?}"
            );
            assert!(writes.is_empty(), "{change}");
        }
    }

    #[tokio::test]
    async fn a_held_level_the_keyboard_did_not_keep_is_reported() {
        let keyboard = Keyboard {
            ignores_level: true,
            ..Keyboard::v3().level(6)
        };
        for change in [
            BacklightChange::Level(2.into()),
            BacklightChange::Automatic(false),
        ] {
            let (state, writes) = update(keyboard, change).await;
            assert!(
                matches!(state, Err(WriteError::BacklightNotApplied { change: c }) if c == change),
                "{change}: {state:?}"
            );
            assert_eq!(writes.len(), 1, "{change}");
        }
    }

    #[test]
    fn a_level_needs_a_held_level_version_3_and_a_choice() {
        let manual = BacklightOptions::PERM_MANUAL_SUPPORTED;
        let permanent = BacklightMode::PermanentManual;
        assert!(controls_from(permanent, manual, 3, 2).contains(BacklightControls::LEVEL));
        assert!(!controls_from(permanent, manual, 2, 8).contains(BacklightControls::LEVEL));
        assert!(!controls_from(permanent, manual, 3, 1).contains(BacklightControls::LEVEL));
        assert!(
            !controls_from(permanent, BacklightOptions::AUTO_MODE_SUPPORTED, 3, 8)
                .contains(BacklightControls::LEVEL)
        );
        let all = controls_from(
            permanent,
            BacklightOptions::AUTO_MODE_SUPPORTED
                | BacklightOptions::PERM_MANUAL_SUPPORTED
                | BacklightOptions::PWR_SAVE_SUPPORTED,
            3,
            8,
        );
        assert_eq!(
            all,
            BacklightControls::AUTOMATIC
                | BacklightControls::LEVEL
                | BacklightControls::POWER_SAVE
                | BacklightControls::DURATION
        );
        assert!(
            controls_from(permanent, BacklightOptions::empty(), 3, 1)
                .contains(BacklightControls::DURATION)
        );
        // The automatic switch needs both the sensor and a held level.
        assert!(
            !controls_from(permanent, BacklightOptions::AUTO_MODE_SUPPORTED, 3, 8)
                .contains(BacklightControls::AUTOMATIC)
        );
        assert!(!controls_from(permanent, manual, 3, 8).contains(BacklightControls::AUTOMATIC));
        assert_eq!(
            controls_from(permanent, BacklightOptions::empty(), 3, 8),
            BacklightControls::DURATION
        );
        assert_eq!(
            controls_from(
                BacklightMode::PermanentManual,
                BacklightOptions::empty(),
                2,
                8
            ),
            BacklightControls::empty()
        );
    }

    #[test]
    fn firmware_modes_round_trip_through_openlogi_modes() {
        assert_eq!(
            mode_from_firmware(FirmwareMode::Automatic),
            BacklightMode::Automatic
        );
        assert_eq!(
            mode_from_firmware(FirmwareMode::PermanentManual),
            BacklightMode::PermanentManual
        );
        assert_eq!(mode_from_firmware(FirmwareMode::None), BacklightMode::None);
    }

    #[test]
    fn temporary_manual_is_downgraded_because_software_cannot_write_it() {
        assert_eq!(
            mode_from_firmware(FirmwareMode::TemporaryManual),
            BacklightMode::TemporaryManual
        );
        assert_eq!(
            mode_to_firmware(BacklightMode::TemporaryManual),
            FirmwareMode::Automatic
        );
    }

    #[test]
    fn writable_modes_survive_the_read_write_round_trip() {
        for mode in [FirmwareMode::None, FirmwareMode::PermanentManual] {
            assert_eq!(mode_to_firmware(mode_from_firmware(mode)), mode);
        }
    }

    #[test]
    fn software_disable_status_is_mapped() {
        assert_eq!(
            status_from_firmware(FirmwareStatus::DisabledBySoftware),
            BacklightStatus::DisabledBySoftware
        );
        assert_eq!(
            status_from_firmware(FirmwareStatus::AlsSaturated),
            BacklightStatus::AlsSaturated
        );
    }

    const DEVICE_INFORMATION_INDEX: u8 = 0x09;
    const UNIT: UnitId = UnitId::new([0, 1, 0xe2, 0x40]);
    const REPLACEMENT_UNIT: UnitId = UnitId::new([0, 9, 0x00, 0x01]);

    /// The scripted keyboard for the effect cycle: it answers the `0x0003`
    /// unit preflight with `unit`, reports `info_effect` as the current one in
    /// `getBacklightInfo`, and records every `setBacklightEffect` write.
    fn cycle_keyboard(
        unit: UnitId,
        info_effect: u8,
    ) -> (
        ScriptedRawHidChannel,
        crate::replay::ReplayChannelHandle,
        std::sync::Arc<Mutex<Vec<u8>>>,
    ) {
        let keyboard = Keyboard::v3();
        let config = Mutex::new(keyboard.config);
        let effect_writes = std::sync::Arc::new(Mutex::new(Vec::new()));
        let recorded = std::sync::Arc::clone(&effect_writes);
        let (raw, handle) = ScriptedRawHidChannel::with_dynamic_responder(move |request| {
            if request.len() < 7 || !matches!(request[0], 0x10 | 0x11) {
                return None;
            }
            let mut payload = [0u8; 16];
            let long = match (request[2], request[3] >> 4) {
                (0x00, 0x01) => {
                    payload[0] = 4;
                    false
                }
                // Feature resolve for `0x0003` (DeviceInformation).
                (0x00, 0x00) if request[4..6] == [0x00, 0x03] => {
                    return Some(crate::channel::scripted::short_reply(
                        request,
                        [DEVICE_INFORMATION_INDEX, 0, 0],
                    ));
                }
                // `getDeviceInfo` — what the preflight compares against.
                (DEVICE_INFORMATION_INDEX, 0x00) => {
                    let mut response = vec![0u8; 20];
                    response[0] = 0x11;
                    response[1..4].copy_from_slice(&request[1..4]);
                    response[5..9].copy_from_slice(unit.as_bytes());
                    return Some(response);
                }
                (0x00, 0x00) => {
                    payload[0] = BACKLIGHT_INDEX;
                    payload[2] = keyboard.version;
                    false
                }
                (BACKLIGHT_INDEX, 0x00) => {
                    payload = *config.lock().expect("backlight config");
                    true
                }
                (BACKLIGHT_INDEX, 0x02) => {
                    payload[..4].copy_from_slice(&[
                        NB_LEVELS,
                        SHOWN_LEVEL,
                        u8::from(FirmwareStatus::AlsAutomatic),
                        info_effect,
                    ]);
                    true
                }
                (BACKLIGHT_INDEX, 0x03) => {
                    recorded.lock().expect("effect writes").push(request[4]);
                    return Some(crate::channel::scripted::short_reply(request, [0, 0, 0]));
                }
                _ => return None,
            };
            Some(if long {
                crate::channel::scripted::long_reply(request, payload)
            } else {
                crate::channel::scripted::short_reply(request, [payload[0], payload[1], payload[2]])
            })
        });
        (raw, handle, effect_writes)
    }

    async fn cycle_against(unit: UnitId, reported: UnitId) -> (Result<u8, WriteError>, Vec<u8>) {
        let (raw, _handle, effect_writes) =
            cycle_keyboard(reported, u8::from(BacklightEffect::Static));
        let channel = scripted_channel(raw).await;
        let shared = SharedChannel::new(
            channel,
            crate::DeviceRoute::Bolt {
                receiver_uid: "AABB".into(),
                slot: 1,
            },
        );
        let result = cycle_backlight_effect_on(&shared, unit).await;
        (result, effect_writes.lock().expect("effect writes").clone())
    }

    #[tokio::test]
    async fn the_cycle_writes_the_next_effect() {
        // Static (0) is the reported effect, so the walk lands on breathing.
        let (result, writes) = cycle_against(UNIT, UNIT).await;
        assert_eq!(
            result.expect("the cycle applies"),
            u8::from(BacklightEffect::Breathing)
        );
        assert_eq!(writes, vec![u8::from(BacklightEffect::Breathing)]);
    }

    #[tokio::test]
    async fn a_replacement_device_on_the_route_is_not_cycled() {
        // A receiver slot paired to another keyboard between the key press
        // and the queued write answers on the same route; only the unit ID
        // tells it apart, and the preflight must refuse before any write.
        let (result, writes) = cycle_against(UNIT, REPLACEMENT_UNIT).await;
        assert!(
            matches!(result, Err(WriteError::DeviceNotFound)),
            "got {result:?}"
        );
        assert!(writes.is_empty(), "a refused cycle writes nothing");
    }

    #[tokio::test]
    async fn an_unknown_unit_id_skips_the_cycle_comparison() {
        let (result, writes) = cycle_against(UnitId::UNKNOWN, REPLACEMENT_UNIT).await;
        assert!(result.is_ok(), "got {result:?}");
        assert_eq!(writes, vec![u8::from(BacklightEffect::Breathing)]);
    }
}
