//! Standalone light writes: failures, superseded writes and transient state.

use super::*;

fn next_light_command(
    receiver: &mut tokio::sync::mpsc::UnboundedReceiver<crate::services::ipc::Command>,
) -> (openlogi_core::hid::LightCommand, u64) {
    let Ok(crate::services::ipc::Command::SetLight(SetLight {
        command,
        request_id,
        ..
    })) = receiver.try_recv()
    else {
        panic!("expected a light command");
    };
    (command, request_id)
}

#[test]
fn light_write_failure_reaches_the_gui_state() {
    let light = StandaloneDevice {
        address: RawDeviceAddress {
            vendor_id: 0x046d,
            product_id: 0xc900,
            usage_page: 0xff43,
            usage_id: 0x0202,
            identity: "serial:glow-1".into(),
        },
        display_name: "Litra Glow".into(),
        manufacturer: Some("Logi".into()),
        serial_number: Some("glow-1".into()),
        unit_id: [0; 4],
        kind: DeviceKind::Light,
        online: true,
        capabilities: None,
        light_capabilities: Some(LightCapabilities {
            power: true,
            brightness: Some(
                LightValueRange::new(20, 250, 1, LightValueUnit::Lumens).expect("valid range"),
            ),
            ..LightCapabilities::default()
        }),
        driver_id: "litra".into(),
        registry_model_id: Some("8c900".into()),
    };
    let (commands, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = AppState::new(Sources {
        standalone: &[light],
        ..Sources::in_memory(Config::default(), &AssetResolver::new(), commands)
    });
    let key = state.current_record().expect("light record").device_key();
    let requested = LightSettings::new(false, 50, None);
    let _ = state.commit_light(requested);
    let Ok(crate::services::ipc::Command::SetLight(SetLight {
        command: openlogi_core::hid::LightCommand::Power(false),
        request_id,
        ..
    })) = receiver.try_recv()
    else {
        panic!("expected the power command");
    };
    let Ok(crate::services::ipc::Command::SetLight(SetLight {
        command: openlogi_core::hid::LightCommand::BrightnessPercent(50),
        request_id: brightness_request_id,
        ..
    })) = receiver.try_recv()
    else {
        panic!("expected the brightness command");
    };
    assert_eq!(brightness_request_id, request_id);
    assert_eq!(state.light(), requested);
    assert_eq!(state.config.light(key.as_str()), None);
    assert!(matches!(
        state.light_command_status(),
        Some(LightCommandStatus::Pending)
    ));
    assert_eq!(
        state.apply_light_command_result(
            key.clone(),
            request_id,
            openlogi_core::hid::LightCommand::Power(false),
            Ok(()),
        ),
        [lighting_changed(&key)]
    );
    assert_eq!(state.light(), requested);
    assert_eq!(
        state.apply_light_command_result(
            key.clone(),
            request_id,
            openlogi_core::hid::LightCommand::BrightnessPercent(50),
            Err(WriteError::AmbiguousRawDevice),
        ),
        [lighting_changed(&key)]
    );
    assert!(matches!(
        state.light_command_status(),
        Some(LightCommandStatus::Failed(message)) if message.contains("multiple raw HID")
    ));
    assert_eq!(
        state.light(),
        LightSettings::new(false, LightSettings::default().brightness_percent, None)
    );
    assert_eq!(state.config.light(key.as_str()), Some(state.light()));
}

#[test]
fn superseded_light_write_keeps_prior_successes_for_reconciliation() {
    let light = superseded_litra_light();
    let (commands, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = AppState::new(Sources {
        standalone: &[light],
        ..Sources::in_memory(Config::default(), &AssetResolver::new(), commands)
    });
    let key = state.current_record().expect("light record").device_key();

    let _ = state.commit_light(LightSettings::new(false, 40, None));
    let (first_power, first_request_id) = next_light_command(&mut receiver);
    let (first_brightness, first_brightness_request_id) = next_light_command(&mut receiver);
    assert_eq!(first_power, openlogi_core::hid::LightCommand::Power(false));
    assert_eq!(
        first_brightness,
        openlogi_core::hid::LightCommand::BrightnessPercent(40)
    );
    assert_eq!(first_brightness_request_id, first_request_id);

    let _ = state.commit_light(LightSettings::new(true, 60, None));
    let (second_power, second_request_id) = next_light_command(&mut receiver);
    let (second_brightness, second_brightness_request_id) = next_light_command(&mut receiver);
    assert_eq!(second_power, openlogi_core::hid::LightCommand::Power(true));
    assert_eq!(
        second_brightness,
        openlogi_core::hid::LightCommand::BrightnessPercent(60)
    );
    assert_ne!(second_request_id, first_request_id);
    assert_eq!(second_brightness_request_id, second_request_id);

    assert_eq!(
        state.apply_light_command_result(
            key.clone(),
            second_request_id,
            openlogi_core::hid::LightCommand::Power(true),
            Ok(()),
        ),
        [lighting_changed(&key)]
    );
    assert_eq!(
        state.apply_light_command_result(
            key.clone(),
            second_request_id,
            openlogi_core::hid::LightCommand::BrightnessPercent(60),
            Err(WriteError::AmbiguousRawDevice),
        ),
        [lighting_changed(&key)]
    );
    assert_eq!(state.light(), LightSettings::new(true, 60, None));
    assert!(matches!(
        state.light_command_status(),
        Some(LightCommandStatus::Pending)
    ));

    assert_eq!(
        state.apply_light_command_result(
            key.clone(),
            first_request_id,
            openlogi_core::hid::LightCommand::Power(false),
            Ok(()),
        ),
        [lighting_changed(&key)]
    );
    assert_eq!(
        state.apply_light_command_result(
            key.clone(),
            first_request_id,
            openlogi_core::hid::LightCommand::BrightnessPercent(40),
            Ok(()),
        ),
        [lighting_changed(&key)]
    );

    assert!(matches!(
        state.light_command_status(),
        Some(LightCommandStatus::Failed(message)) if message.contains("multiple raw HID")
    ));
    assert_eq!(state.light(), LightSettings::new(true, 40, None));
    assert_eq!(state.config.light(key.as_str()), Some(state.light()));
}

#[test]
fn a_change_made_while_the_light_is_offline_replaces_a_write_still_in_flight() {
    let (commands, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = AppState::new(Sources {
        standalone: &[superseded_litra_light()],
        ..Sources::in_memory(Config::default(), &AssetResolver::new(), commands)
    });
    let key = state.current_record().expect("light record").device_key();
    let _ = state.commit_light(LightSettings::new(false, 40, None));
    let in_flight = [
        next_light_command(&mut receiver),
        next_light_command(&mut receiver),
    ];

    for record in &mut state.devices.records {
        record.presence = Presence::Listed(Link::Offline);
    }
    let offline_choice = LightSettings::new(true, 70, None);
    let _ = state.commit_light(offline_choice);
    assert_eq!(
        state.light_command_status(),
        Some(LightCommandStatus::Offline)
    );

    // The older write's answers arrive after all. They belong to no live
    // request, so neither its rejection nor its rollback replaces the newer
    // change.
    for (command, request_id) in in_flight {
        assert_eq!(
            state.apply_light_command_result(
                key.clone(),
                request_id,
                command,
                Err(WriteError::AmbiguousRawDevice),
            ),
            []
        );
    }
    assert_eq!(
        state.light_command_status(),
        Some(LightCommandStatus::Offline)
    );
    assert_eq!(state.light(), offline_choice);
    assert_eq!(state.config.light(key.as_str()), Some(offline_choice));
}

#[test]
fn transient_light_state_is_kept_in_memory_and_only_supported_commands_are_sent() {
    let light = StandaloneDevice {
        address: RawDeviceAddress {
            vendor_id: 0x046d,
            product_id: 0xc900,
            usage_page: 0xff43,
            usage_id: 0x0202,
            identity: "id:session-node".into(),
        },
        display_name: "Brightness-only light".into(),
        manufacturer: Some("Test".into()),
        serial_number: None,
        unit_id: [0; 4],
        kind: DeviceKind::Light,
        online: true,
        capabilities: None,
        light_capabilities: Some(LightCapabilities {
            power: false,
            brightness: Some(
                LightValueRange::new(0, 100, 1, LightValueUnit::Percent).expect("valid range"),
            ),
            ..LightCapabilities::default()
        }),
        driver_id: "test-light".into(),
        registry_model_id: None,
    };
    let (commands, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = AppState::new(Sources {
        standalone: &[light],
        ..Sources::in_memory(Config::default(), &AssetResolver::new(), commands)
    });
    let settings = LightSettings::new(false, 37, None);

    let _ = state.commit_light(settings);

    assert_eq!(state.light(), settings);
    assert!(!state.light_enabled());
    assert!(matches!(
        receiver.try_recv(),
        Ok(crate::services::ipc::Command::SetLight(SetLight {
            command: openlogi_core::hid::LightCommand::BrightnessPercent(37),
            ..
        }))
    ));
    assert!(receiver.try_recv().is_err());
}

mod g512x {
    use std::collections::{BTreeMap, BTreeSet};
    use std::num::NonZeroU16;

    use openlogi_core::color::Rgb;
    use openlogi_core::config::lighting::{
        ControlIndex, EffectSlot, LightingEffect, LightingKey, LightingZone, PowerSaving,
        RippleRate, Signature, StartupAnimation, WaveDirection,
    };
    use openlogi_core::config::{Config, DeviceConfig, DeviceIdentity, Lighting, LinkConfig};
    use openlogi_core::device::{Capabilities, DeviceKind};
    use openlogi_core::hid::LOGITECH_VENDOR_ID;

    use super::super::*;
    use crate::state::lighting_effects::{
        self, EffectKind, LightingEffectsCapabilities, LightingZoneTarget, PERIOD_MAX_MS,
        PERIOD_MIN_MS, RIPPLE_RATE_MAX_MS, RIPPLE_RATE_MIN_MS,
    };

    const FULL_CAPS: LightingEffectsCapabilities = LightingEffectsCapabilities::G512_X_75;

    fn direct_keyboard(product_id: u16, unit_id: [u8; 4], lighting: bool) -> DeviceInventory {
        let mut inventory = direct_inventory(unit_id);
        inventory.receiver.vendor_id = LOGITECH_VENDOR_ID;
        inventory.receiver.product_id = product_id;
        inventory.paired[0].kind = DeviceKind::Keyboard;
        inventory.paired[0].capabilities = Some(Capabilities {
            lighting,
            ..Capabilities::default()
        });
        inventory
    }

    #[test]
    fn effect_selection_produces_expected_static_and_periodic_configs() {
        let base = Lighting {
            enabled: false,
            color: Rgb::new(0x10, 0x20, 0x30),
            brightness: 80,
            ..Lighting::default()
        };

        let fixed = lighting_effects::select_effect(
            &base,
            &FULL_CAPS,
            LightingZoneTarget::Both,
            EffectKind::Fixed,
        );
        assert!(fixed.enabled);
        assert_eq!(fixed.effect, LightingEffect::Fixed);
        assert_eq!(fixed.bar, None);

        let off = lighting_effects::select_effect(
            &fixed,
            &FULL_CAPS,
            LightingZoneTarget::Both,
            EffectKind::Off,
        );
        assert!(off.enabled);
        assert_eq!(off.effect, LightingEffect::Off);

        let breathing = lighting_effects::select_effect(
            &fixed,
            &FULL_CAPS,
            LightingZoneTarget::Both,
            EffectKind::Breathing,
        );
        assert_eq!(
            breathing.effect,
            LightingEffect::Breathing {
                period_ms: NonZeroU16::new(3000).unwrap(),
            }
        );

        let faster = lighting_effects::set_period_ms(&breathing, LightingZoneTarget::Both, 4500);
        let cycle = lighting_effects::select_effect(
            &faster,
            &FULL_CAPS,
            LightingZoneTarget::Both,
            EffectKind::Cycle,
        );
        assert_eq!(
            cycle.effect,
            LightingEffect::Cycle {
                period_ms: NonZeroU16::new(4500).unwrap(),
                saturated: true,
            }
        );

        let pastel = lighting_effects::set_saturated(&cycle, LightingZoneTarget::Both, false);
        let wave = lighting_effects::select_effect(
            &pastel,
            &FULL_CAPS,
            LightingZoneTarget::Both,
            EffectKind::Wave,
        );
        assert_eq!(
            wave.effect,
            LightingEffect::Wave {
                period_ms: NonZeroU16::new(4500).unwrap(),
                saturated: false,
                direction: WaveDirection::Horizontal,
            }
        );
        let wave_center = lighting_effects::set_wave_direction(
            &wave,
            LightingZoneTarget::Both,
            WaveDirection::CenterOut,
        );
        assert_eq!(
            wave_center.effect,
            LightingEffect::Wave {
                period_ms: NonZeroU16::new(4500).unwrap(),
                saturated: false,
                direction: WaveDirection::CenterOut,
            }
        );
    }

    #[test]
    fn effect_selection_produces_expected_ripple_signature_and_slot_configs() {
        let fixed = Lighting::default();

        let ripple = lighting_effects::select_effect(
            &fixed,
            &FULL_CAPS,
            LightingZoneTarget::Both,
            EffectKind::Ripple,
        );
        assert_eq!(
            ripple.effect,
            LightingEffect::Ripple {
                rate_ms: Some(RippleRate::try_new(20).unwrap()),
                saturation: 255,
            }
        );

        let sig = lighting_effects::select_effect(
            &fixed,
            &FULL_CAPS,
            LightingZoneTarget::Both,
            EffectKind::Signature,
        );
        assert_eq!(
            sig.effect,
            LightingEffect::Signature {
                preset: Signature::Pulsar,
                color1: None,
                color2: None,
                period_ms: NonZeroU16::new(3000).unwrap(),
            }
        );
        let sig_custom = lighting_effects::set_signature_color1(
            &sig,
            LightingZoneTarget::Both,
            Rgb::new(1, 2, 3),
        );
        let sig_custom = lighting_effects::set_signature_color2(
            &sig_custom,
            LightingZoneTarget::Both,
            Rgb::new(4, 5, 6),
        );
        let sig_neon = lighting_effects::set_signature_preset(
            &sig_custom,
            LightingZoneTarget::Both,
            Signature::Neon,
        );
        assert_eq!(
            sig_neon.effect,
            LightingEffect::Signature {
                preset: Signature::Neon,
                color1: None,
                color2: None,
                period_ms: NonZeroU16::new(3000).unwrap(),
            }
        );

        let on_device = lighting_effects::select_effect(
            &sig_neon,
            &FULL_CAPS,
            LightingZoneTarget::Both,
            EffectKind::OnDevice,
        );
        assert_eq!(
            on_device.effect,
            LightingEffect::OnDevice(EffectSlot::try_new(0).unwrap())
        );
        let slot3 = lighting_effects::set_on_device_slot(&on_device, 3);
        assert_eq!(
            slot3.effect,
            LightingEffect::OnDevice(EffectSlot::try_new(3).unwrap())
        );
        assert_eq!(slot3.bar, None);
    }

    #[test]
    fn zone_restrictions_enforce_ripple_keys_only_and_on_device_synced_only() {
        assert!(FULL_CAPS.allows_effect(LightingZoneTarget::Both, EffectKind::Ripple));
        assert!(FULL_CAPS.allows_effect(LightingZoneTarget::Keys, EffectKind::Ripple));
        assert!(!FULL_CAPS.allows_effect(LightingZoneTarget::Bar, EffectKind::Ripple));

        assert!(FULL_CAPS.allows_effect(LightingZoneTarget::Both, EffectKind::OnDevice));
        assert!(!FULL_CAPS.allows_effect(LightingZoneTarget::Keys, EffectKind::OnDevice));
        assert!(!FULL_CAPS.allows_effect(LightingZoneTarget::Bar, EffectKind::OnDevice));

        let split = lighting_effects::set_zone_mode(
            &Lighting::default(),
            &FULL_CAPS,
            LightingZoneTarget::Bar,
        );
        assert_eq!(
            lighting_effects::select_effect(
                &split,
                &FULL_CAPS,
                LightingZoneTarget::Bar,
                EffectKind::Ripple
            ),
            split,
            "ripple must be rejected for the light bar"
        );
        assert_eq!(
            lighting_effects::select_effect(
                &split,
                &FULL_CAPS,
                LightingZoneTarget::Keys,
                EffectKind::OnDevice
            ),
            split,
            "on-device effects must be rejected while editing keys independently"
        );
        assert_eq!(
            lighting_effects::select_effect(
                &split,
                &FULL_CAPS,
                LightingZoneTarget::Bar,
                EffectKind::OnDevice
            ),
            split,
            "on-device effects must be rejected while editing the light bar independently"
        );

        // Splitting out of synced Ripple leaves keys on Ripple and gives the bar a valid Fixed effect.
        let synced_ripple = lighting_effects::select_effect(
            &Lighting::default(),
            &FULL_CAPS,
            LightingZoneTarget::Both,
            EffectKind::Ripple,
        );
        let split_from_ripple =
            lighting_effects::set_zone_mode(&synced_ripple, &FULL_CAPS, LightingZoneTarget::Bar);
        assert!(matches!(
            split_from_ripple.effect,
            LightingEffect::Ripple { .. }
        ));
        assert_eq!(
            split_from_ripple.bar,
            Some(LightingZone {
                color: Some(synced_ripple.color),
                effect: LightingEffect::Fixed,
            })
        );

        // Splitting out of synced OnDevice resets both clusters to Fixed.
        let synced_slot = lighting_effects::set_on_device_slot(&Lighting::default(), 2);
        let split_from_slot =
            lighting_effects::set_zone_mode(&synced_slot, &FULL_CAPS, LightingZoneTarget::Keys);
        assert_eq!(split_from_slot.effect, LightingEffect::Fixed);
        assert_eq!(
            split_from_slot.bar,
            Some(LightingZone {
                color: Some(synced_slot.color),
                effect: LightingEffect::Fixed,
            })
        );
    }

    #[test]
    fn single_zone_capability_subset_restricts_effects_and_zones() {
        let single_zone = LightingEffectsCapabilities {
            primary_effects: &[EffectKind::Fixed, EffectKind::Breathing, EffectKind::Cycle],
            secondary_zone: None,
            on_device_slots: false,
            startup_animation: false,
            power_saving: false,
        };
        assert!(!single_zone.has_multiple_zones());
        assert_eq!(
            single_zone.available_effects(LightingZoneTarget::Both),
            vec![EffectKind::Fixed, EffectKind::Breathing, EffectKind::Cycle]
        );
        assert!(
            single_zone
                .available_effects(LightingZoneTarget::Bar)
                .is_empty()
        );

        let base = Lighting::default();
        assert_eq!(
            single_zone.effective_zone(&base, LightingZoneTarget::Bar),
            LightingZoneTarget::Both
        );
        // Attempting to split zones on a single-zone device keeps bar == None.
        let split = lighting_effects::set_zone_mode(&base, &single_zone, LightingZoneTarget::Bar);
        assert_eq!(split.bar, None);

        // Unadvertised effects are rejected.
        for disallowed in [
            EffectKind::Off,
            EffectKind::Wave,
            EffectKind::Ripple,
            EffectKind::Signature,
            EffectKind::OnDevice,
        ] {
            assert_eq!(
                lighting_effects::select_effect(
                    &base,
                    &single_zone,
                    LightingZoneTarget::Both,
                    disallowed,
                ),
                base
            );
        }

        // Advertised Breathing is accepted.
        let breathing = lighting_effects::select_effect(
            &base,
            &single_zone,
            LightingZoneTarget::Both,
            EffectKind::Breathing,
        );
        assert!(matches!(breathing.effect, LightingEffect::Breathing { .. }));
    }

    #[test]
    fn zone_transitions_preserve_independent_colors_and_sync_back_to_both() {
        let red = Rgb::new(0xff, 0x00, 0x00);
        let blue = Rgb::new(0x00, 0x00, 0xff);
        let lighting = lighting_effects::set_zone_color(
            &Lighting::default(),
            &FULL_CAPS,
            LightingZoneTarget::Keys,
            red,
        );
        let lighting =
            lighting_effects::set_zone_mode(&lighting, &FULL_CAPS, LightingZoneTarget::Bar);
        let lighting =
            lighting_effects::set_zone_color(&lighting, &FULL_CAPS, LightingZoneTarget::Bar, blue);
        let lighting = lighting_effects::select_effect(
            &lighting,
            &FULL_CAPS,
            LightingZoneTarget::Bar,
            EffectKind::Cycle,
        );

        assert_eq!(lighting.color, red);
        assert_eq!(lighting.effect, LightingEffect::Fixed);
        assert_eq!(
            lighting.bar,
            Some(LightingZone {
                color: Some(blue),
                effect: LightingEffect::Cycle {
                    period_ms: NonZeroU16::new(3000).unwrap(),
                    saturated: true,
                },
            })
        );
        assert_eq!(
            lighting_effects::color_for(&lighting, LightingZoneTarget::Keys),
            red
        );
        assert_eq!(
            lighting_effects::color_for(&lighting, LightingZoneTarget::Bar),
            blue
        );

        let resynced =
            lighting_effects::set_zone_mode(&lighting, &FULL_CAPS, LightingZoneTarget::Both);
        assert_eq!(resynced.bar, None);
        assert_eq!(resynced.color, red);
        assert_eq!(resynced.effect, LightingEffect::Fixed);
    }

    #[test]
    fn parameter_clamping_bounds_period_rate_saturation_brightness_and_slots() {
        assert_eq!(lighting_effects::clamp_period_ms(0).get(), PERIOD_MIN_MS);
        assert_eq!(lighting_effects::clamp_period_ms(500).get(), PERIOD_MIN_MS);
        assert_eq!(lighting_effects::clamp_period_ms(3000).get(), 3000);
        assert_eq!(
            lighting_effects::clamp_period_ms(u16::MAX).get(),
            PERIOD_MAX_MS
        );

        assert_eq!(
            lighting_effects::clamp_ripple_rate(0).into_inner(),
            RIPPLE_RATE_MIN_MS
        );
        assert_eq!(
            lighting_effects::clamp_ripple_rate(1).into_inner(),
            RIPPLE_RATE_MIN_MS
        );
        assert_eq!(lighting_effects::clamp_ripple_rate(42).into_inner(), 42);
        assert_eq!(
            lighting_effects::clamp_ripple_rate(255).into_inner(),
            RIPPLE_RATE_MAX_MS
        );

        assert_eq!(lighting_effects::percent_to_saturation(0), 0);
        assert_eq!(lighting_effects::percent_to_saturation(50), 128);
        assert_eq!(lighting_effects::percent_to_saturation(100), 255);
        assert_eq!(lighting_effects::percent_to_saturation(200), 255);
        assert_eq!(lighting_effects::saturation_to_percent(0), 0);
        assert_eq!(lighting_effects::saturation_to_percent(128), 50);
        assert_eq!(lighting_effects::saturation_to_percent(255), 100);

        assert_eq!(lighting_effects::clamp_brightness(0), 0);
        assert_eq!(lighting_effects::clamp_brightness(100), 100);
        assert_eq!(lighting_effects::clamp_brightness(250), 100);

        assert_eq!(lighting_effects::clamp_effect_slot(0).into_inner(), 0);
        assert_eq!(lighting_effects::clamp_effect_slot(7).into_inner(), 7);
        assert_eq!(lighting_effects::clamp_effect_slot(8).into_inner(), 7);
        assert_eq!(lighting_effects::clamp_effect_slot(255).into_inner(), 7);

        let ripple = lighting_effects::select_effect(
            &Lighting::default(),
            &FULL_CAPS,
            LightingZoneTarget::Both,
            EffectKind::Ripple,
        );
        let clamped_ripple =
            lighting_effects::set_ripple_rate(&ripple, LightingZoneTarget::Both, 250);
        let clamped_ripple = lighting_effects::set_ripple_saturation_percent(
            &clamped_ripple,
            LightingZoneTarget::Both,
            150,
        );
        assert_eq!(
            clamped_ripple.effect,
            LightingEffect::Ripple {
                rate_ms: Some(RippleRate::try_new(RIPPLE_RATE_MAX_MS).unwrap()),
                saturation: 255,
            }
        );
    }

    #[test]
    fn startup_animation_and_power_saving_preserve_unrelated_fields() {
        let mut keys = BTreeMap::new();
        keys.insert(
            "W".parse::<LightingKey>().unwrap(),
            Rgb::new(0xff, 0x80, 0x00),
        );
        let mut game_mode_keys = BTreeSet::new();
        game_mode_keys.insert(ControlIndex::try_new(71).unwrap());

        let base = Lighting {
            enabled: false,
            keys: keys.clone(),
            game_mode_keys: Some(game_mode_keys.clone()),
            ..Lighting::default()
        };

        assert_eq!(
            lighting_effects::effective_startup(&base),
            StartupAnimation::default()
        );
        assert_eq!(
            lighting_effects::effective_power_saving(&base),
            PowerSaving {
                idle_seconds: 0,
                off_seconds: 0,
            }
        );

        let updated = lighting_effects::set_startup_enabled(&base, false);
        let updated = lighting_effects::set_startup_color1(&updated, Rgb::new(0xaa, 0xbb, 0xcc));
        let updated = lighting_effects::set_startup_color2(&updated, Rgb::new(0x11, 0x22, 0x33));
        let updated = lighting_effects::set_power_saving_idle(&updated, 300);
        let updated = lighting_effects::set_power_saving_off(&updated, 600);

        assert!(
            !updated.enabled,
            "startup/power edits must not force main lighting on"
        );
        assert_eq!(
            updated.startup,
            Some(StartupAnimation {
                enabled: false,
                color1: Rgb::new(0xaa, 0xbb, 0xcc),
                color2: Rgb::new(0x11, 0x22, 0x33),
            })
        );
        assert_eq!(
            updated.power_saving,
            Some(PowerSaving {
                idle_seconds: 300,
                off_seconds: 600,
            })
        );
        assert_eq!(updated.keys, keys, "per-key overrides stay intact on Fixed");
        assert_eq!(
            updated.game_mode_keys,
            Some(game_mode_keys.clone()),
            "game_mode_keys stays untouched"
        );

        // A firmware program suspends overrides without deleting them.
        let wave = lighting_effects::select_effect(
            &updated,
            &FULL_CAPS,
            LightingZoneTarget::Both,
            EffectKind::Wave,
        );
        assert_eq!(wave.keys, keys);
        assert!(!wave.uses_per_key_frame());
        let fixed = lighting_effects::select_effect(
            &wave,
            &FULL_CAPS,
            LightingZoneTarget::Both,
            EffectKind::Fixed,
        );
        assert_eq!(fixed.keys, keys);
        assert!(fixed.uses_per_key_frame());
        assert_eq!(wave.game_mode_keys, Some(game_mode_keys));

        // Never (0) is supported alongside custom TOML values in power_saving_options.
        assert_eq!(
            lighting_effects::set_power_saving_idle(&updated, 0).power_saving,
            Some(PowerSaving {
                idle_seconds: 0,
                off_seconds: 600,
            })
        );
        assert!(lighting_effects::power_saving_options(45).contains(&45));
        assert!(lighting_effects::power_saving_options(45).contains(&0));
    }

    #[test]
    fn commit_edits_the_active_override_and_preserves_the_device_default() {
        let keyboard = direct_keyboard(0xc35f, [1, 2, 3, 4], true);
        let mut config = Config::ephemeral();
        let key = "unit:01020304";
        let route = "direct:046d:c35f";
        let base = Lighting::default();
        config.set_lighting(key, base.clone());
        config
            .devices
            .get_mut(key)
            .unwrap()
            .links
            .entry(route.into())
            .or_default()
            .overrides
            .lighting = Some(Lighting {
            brightness: 30,
            ..base.clone()
        });
        let (commands, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut state = AppState::new(Sources {
            inventories: &[keyboard],
            ..Sources::in_memory(config, &AssetResolver::new(), commands)
        });
        let mut edit = state.lighting();
        assert_eq!(edit.brightness, 30);
        edit.brightness = 71;
        let _ = state.commit_lighting(edit.clone());
        assert_eq!(state.lighting(), edit);
        assert_eq!(state.config.lighting(key), Some(base));
    }

    #[test]
    fn capability_gate_matches_c35f_online_and_offline_and_excludes_other_keyboards() {
        // 1. G512 X 75 (046d:c35f) online with lighting capability -> Some(G512_X_75).
        const G512X_PRODUCT_ID: u16 = 0xc35f;
        let g512x = direct_keyboard(G512X_PRODUCT_ID, [0x11, 0x22, 0x33, 0x44], true);
        // 2. Classic G512 (046d:c33c) online with lighting capability -> None.
        let classic_g512 = direct_keyboard(0xc33c, [0x22, 0x33, 0x44, 0x55], true);
        // 3. G512 X 75 without lighting capability -> None.
        let no_lighting = direct_keyboard(G512X_PRODUCT_ID, [0x33, 0x44, 0x55, 0x66], false);

        let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let mut state = AppState::new(Sources {
            inventories: &[g512x, classic_g512, no_lighting],
            ..Sources::in_memory(Config::ephemeral(), &AssetResolver::new(), commands)
        });
        let index_of = |state: &AppState, unit_id: [u8; 4]| {
            state
                .devices()
                .iter()
                .position(|record| record.unit_id == unit_id)
                .expect("device in inventory")
        };

        let _ = state.select_device(index_of(&state, [0x11, 0x22, 0x33, 0x44]));
        assert_eq!(
            state.lighting_effects_capabilities(),
            Some(FULL_CAPS),
            "online G512 X 75"
        );

        let _ = state.select_device(index_of(&state, [0x22, 0x33, 0x44, 0x55]));
        assert_eq!(
            state.lighting_effects_capabilities(),
            None,
            "classic G512 (046d:c33c) must keep stock lighting UI"
        );
        // Committing basic solid lighting on classic G512 leaves extended fields unset.
        let mut next = state.lighting();
        next.color = Rgb::new(0x00, 0x7a, 0xff);
        next.brightness = 75;
        let _ = state.commit_lighting(next);
        let saved = state.lighting();
        assert_eq!(saved.effect, LightingEffect::Fixed);
        assert_eq!(saved.bar, None);
        assert_eq!(saved.startup, None);
        assert_eq!(saved.power_saving, None);

        let _ = state.select_device(index_of(&state, [0x33, 0x44, 0x55, 0x66]));
        assert_eq!(
            state.lighting_effects_capabilities(),
            None,
            "device without lighting capability must not show firmware lighting"
        );

        // 4. Offline G512 X 75 persisted in config with its direct link -> Some(G512_X_75).
        let mut config = Config::ephemeral();
        let mut dev = DeviceConfig::default();
        dev.identity = Some(DeviceIdentity {
            display_name: "G512 X 75".into(),
            model_info: None,
            codename: None,
            kind: DeviceKind::Keyboard,
            capabilities: Capabilities {
                lighting: true,
                ..Capabilities::default()
            },
            light_capabilities: None,
            driver_id: None,
            registry_model_id: None,
        });
        dev.links
            .insert("direct:046d:c35f".into(), LinkConfig::default());
        config.devices.insert("unit:aabbccdd".into(), dev);

        let (commands2, _receiver2) = tokio::sync::mpsc::unbounded_channel();
        let offline_state =
            AppState::new(Sources::in_memory(config, &AssetResolver::new(), commands2));
        assert_eq!(
            offline_state.lighting_effects_capabilities(),
            Some(FULL_CAPS),
            "offline G512 X 75 keeps effect controls via its saved direct link"
        );
    }
}
