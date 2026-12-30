use super::*;
use crate::channel::scripted::{ScriptedRawHidChannel, feature_error, scripted_channel};
use openlogi_core::{
    color::Rgb,
    config::lighting::{
        EffectSlot, LightingEffect, LightingZone, PowerSaving, Signature, StartupAnimation,
        WaveDirection,
    },
};
use std::sync::atomic::{AtomicBool, Ordering};

fn route() -> DeviceRoute {
    DeviceRoute::Direct {
        vendor_id: 0x046d,
        product_id: 0xc35f,
    }
}

// Deliberately shuffled feature and effect tables, including a different
// index for the very same program on the two physical clusters.
fn reply(req: &[u8]) -> Option<Vec<u8>> {
    assert_eq!(req[1], 0xff);
    if req[3].trailing_zeros() >= 4 {
        return None;
    }
    let mut r = vec![0; 20];
    r[..req.len()].copy_from_slice(req);
    r[0] = 0x11;
    match (req[2], req[3] >> 4) {
        (0, 1) => r[4] = 4,
        (0, 0) => {
            r[4] = match &req[4..6] {
                [0x80, 0x71] => 8,
                [0x81, 1] => 9,
                [0x80, 0x81] => 7,
                [0x45, 0x23] => 13,
                _ => 0,
            }
        }
        (8, 0) if req[6] == 1 => {
            assert_eq!(req[4..7], [255, 1, 1]);
            if req[7] == 0 {
                match req[8] {
                    2 => r[9..].copy_from_slice(b"ABCDEFGHIJK"),
                    3 => r[9..14].copy_from_slice(b"LMNOP"),
                    4 => r[9..].copy_from_slice(b"Magnetic Pi"),
                    5 => r[9..11].copy_from_slice(b"nk"),
                    6 => {}
                    _ => panic!("invalid page"),
                }
            }
        }
        (8, 0) => {
            let ids: &[u8] = match req[4] {
                0 => &[0, 1, 10, 21, 22, 23, 24],
                1 => &[1, 0, 10, 21, 22, 24],
                255 => &[24, 12, 22, 21, 10],
                _ => panic!("invalid cluster"),
            };
            if req[5] == 255 {
                r[6] = 2;
                r[if req[4] == 255 { 11 } else { 8 }] = ids.len().try_into().unwrap();
            } else {
                r[7] = ids[usize::from(req[5])];
            }
        }
        (9, 6) if req[4] == 15 => r[6] = 2,
        // The G512 X 75 lists the applied zones of setIndividualRgbZones
        // back to back rather than where the request carried them.
        (7, 1) => {
            let zones = [req[4], req[8], req[12], req[16]];
            r[4..].fill(0);
            r[4..8].copy_from_slice(&zones);
        }
        (8, 1 | 3 | 5 | 7) | (7, 2 | 5 | 6 | 7) | (13, 0) | (9, 6) => {}
        (9, 8) => assert_eq!(req[4..8], [0, 9, 0, 111]),
        (9, 12) => match req[5] {
            64 => r[16] = 8,
            80 => {
                r[4..].fill(0);
                r[8] = 128;
            }
            // The whole 111-byte profile is read; only bytes 76–91 matter.
            0 | 16 | 32 | 48 | 96 => r[4..].fill(0),
            _ => panic!("incorrect page offset"),
        },
        (7, 0) => match req[5] {
            0 => r[6..].fill(255),
            1 => {
                r[12..16].fill(255);
                r[16] = 1;
            }
            _ => {}
        },
        _ => return Some(feature_error(req, 7)),
    }
    Some(r)
}

async fn apply_config(lighting: &Lighting) -> Vec<Vec<u8>> {
    let (raw, handle) = ScriptedRawHidChannel::with_responder(reply);
    let channel = SharedChannel::new(scripted_channel(raw).await, route());
    configure(&channel, lighting, || false, || true)
        .await
        .unwrap();
    handle.written_reports()
}

fn payloads(reports: &[Vec<u8>], feature: u8, function: u8) -> Vec<&[u8]> {
    reports
        .iter()
        .filter(|r| r[2] == feature && r[3] >> 4 == function)
        .map(|r| &r[4..])
        .collect()
}

/// The effect writes after the ones that turn both clusters off.
fn effects_after_clearing(reports: &[Vec<u8>]) -> Vec<&[u8]> {
    let mut effects = payloads(reports, 8, 1);
    let rest = effects.split_off(2);
    assert_eq!(effects[0][..2], [0, 0]);
    assert_eq!(effects[1][..2], [1, 1]);
    rest
}

#[tokio::test]
async fn captured_programs_use_the_discovered_index_and_volatile_flag() {
    use LightingEffect::{Breathing, Cycle, OnDevice, Ripple, Wave};
    let ms = |v| std::num::NonZeroU16::new(v).unwrap();
    let mut lighting = Lighting {
        color: Rgb::new(0xff, 0x80, 0),
        ..Lighting::default()
    };
    // Synced firmware programs go to each cluster, as in the captures
    // (golden.json `fx_*`): the same index and parameters on keys and bar.
    for (effect, index, params) in [
        (
            Breathing {
                period_ms: ms(2000),
            },
            2,
            [255, 128, 0, 7, 208, 0, 100, 0, 0, 0],
        ),
        (
            Cycle {
                period_ms: ms(3000),
                saturated: true,
            },
            3,
            [0, 255, 0, 0, 0, 0, 11, 184, 100, 0],
        ),
        (
            Wave {
                period_ms: ms(6000),
                saturated: false,
                direction: WaveDirection::Vertical,
            },
            4,
            [0, 0, 0, 0, 0, 0, 23, 112, 100, 2],
        ),
    ] {
        lighting.effect = effect;
        let reports = apply_config(&lighting).await;
        let effects = effects_after_clearing(&reports);
        assert_eq!(effects.len(), 2, "{effect:?}");
        for (cluster, written) in effects.iter().enumerate() {
            assert_eq!(written[..2], [u8::try_from(cluster).unwrap(), index]);
            assert_eq!(written[2..12], params);
            assert_eq!(written[12], 1, "volatile");
        }
    }
    // Stored effects exist only in the multi-cluster list.
    lighting.effect = OnDevice(EffectSlot::try_new(1).unwrap());
    let reports = apply_config(&lighting).await;
    let effects = effects_after_clearing(&reports);
    assert_eq!(effects.len(), 1);
    assert_eq!(
        effects[0][..13],
        [255, 1, 1, 0, 0, 0, 0, 0, 32, 100, 0, 0, 1]
    );
    lighting.effect = Ripple {
        rate_ms: None,
        saturation: 255,
    };
    lighting.color = Rgb::new(94, 94, 94);
    let reports = apply_config(&lighting).await;
    assert_eq!(
        effects_after_clearing(&reports)[0][..13],
        [0, 5, 94, 94, 94, 255, 1, 0, 0, 20, 0, 0, 1]
    );
    lighting.bar = Some(LightingZone {
        effect: lighting.effect,
        color: None,
    });
    let (raw, handle) = ScriptedRawHidChannel::with_responder(reply);
    let channel = SharedChannel::new(scripted_channel(raw).await, route());
    assert!(matches!(
        configure(&channel, &lighting, || false, || true).await,
        Err(ConfigureError {
            error: WriteError::LightUnsupported { .. },
            retained: None,
            handed_back: false
        })
    ));
    assert!(payloads(&handle.written_reports(), 9, 6).is_empty());
}

#[tokio::test]
async fn signatures_and_distinct_bar_indices() {
    for (preset, palette, index) in [
        (Signature::Pulsar, [255, 0, 171, 0, 184, 252], 0),
        (Signature::RemindsMeOf, [255, 0, 0, 0, 0, 0], 1),
        (Signature::Neon, [255, 0, 171, 0, 0, 0], 2),
        (Signature::Space, [255, 255, 100, 0, 0, 0], 3),
    ] {
        let effect = LightingEffect::Signature {
            preset,
            color1: None,
            color2: None,
            period_ms: 3000.try_into().unwrap(),
        };
        let reports = apply_config(&Lighting {
            effect,
            bar: Some(LightingZone {
                effect,
                color: None,
            }),
            ..Lighting::default()
        })
        .await;
        // A signature shared by both zones goes to the multi-cluster list:
        // written per cluster, hardware animates only about half the keys.
        let programs = effects_after_clearing(&reports);
        assert_eq!(programs.len(), 1);
        assert_eq!(programs[0][..2], [255, 0]);
        assert_eq!(programs[0][2..8], palette);
        assert_eq!(programs[0][8..13], [11, 184, 100, index, 1]);
        // The synced default (no bar zone) does the same.
        let reports = apply_config(&Lighting {
            effect,
            ..Lighting::default()
        })
        .await;
        let programs = effects_after_clearing(&reports);
        assert_eq!(programs.len(), 1);
        assert_eq!(programs[0][..2], [255, 0]);
        // A different bar program keeps per-cluster writes.
        let reports = apply_config(&Lighting {
            effect,
            bar: Some(LightingZone {
                effect: LightingEffect::Fixed,
                color: None,
            }),
            ..Lighting::default()
        })
        .await;
        let programs = effects_after_clearing(&reports);
        assert_eq!(programs[0][..2], [0, 6]);
        assert_eq!(programs[1][..2], [1, 0]);
        assert_eq!(programs[0][2..8], palette);
    }
}

#[tokio::test]
async fn dormant_keys_resume_only_after_both_clusters_are_fixed() {
    let mut lighting = Lighting {
        keys: [("W".parse().unwrap(), Rgb::WHITE)].into(),
        ..Lighting::default()
    };
    for (effect, secondary) in [
        (LightingEffect::Off, LightingEffect::Fixed),
        (LightingEffect::Fixed, LightingEffect::Off),
    ] {
        lighting.effect = effect;
        lighting.bar = Some(LightingZone {
            effect: secondary,
            color: None,
        });
        let reports = apply_config(&lighting).await;
        assert!(!reports.iter().any(|r| r[2] == 7));
        assert_eq!(effects_after_clearing(&reports).len(), 2);
    }
    lighting.bar = Some(LightingZone::default());
    let reports = apply_config(&lighting).await;
    assert_eq!(payloads(&reports, 7, 7).len(), 1);
}

/// The keyboard shows an earlier per-key frame above any effect but off. A
/// fixed colour covers it, without going dark on every colour change; any
/// other program turns the clusters off first, which discards it.
#[tokio::test]
async fn an_earlier_frame_is_covered_by_a_colour_and_discarded_by_an_effect() {
    let mut lighting = Lighting {
        color: Rgb::new(0x12, 0x34, 0x56),
        ..Lighting::default()
    };
    let written = |reports: &[Vec<u8>]| {
        payloads(reports, 8, 1)
            .iter()
            .map(|p| [p[0], p[1]])
            .collect::<Vec<_>>()
    };
    let reports = apply_config(&lighting).await;
    assert_eq!(written(&reports), [[0, 1], [1, 0]]);
    assert_eq!(
        payloads(&reports, 7, 5)[0][..10],
        [1, 111, 18, 52, 86, 160, 192, 18, 52, 86]
    );
    assert_eq!(payloads(&reports, 7, 7).len(), 1);

    lighting.effect = LightingEffect::Breathing {
        period_ms: 2000.try_into().unwrap(),
    };
    let reports = apply_config(&lighting).await;
    assert_eq!(written(&reports), [[0, 0], [1, 1], [0, 2], [1, 2]]);
    assert!(payloads(&reports, 7, 7).is_empty());
}

#[tokio::test]
async fn physical_frame_uses_all_four_addressing_modes_and_one_commit() {
    let mut lighting = Lighting {
        color: Rgb::new(0x12, 0x34, 0x56),
        ..Lighting::default()
    };
    for (i, key) in [
        "A", "B", "C", "D", "E", "W", "LCtrl", "RWin", "Bar1", "Bar33",
    ]
    .into_iter()
    .enumerate()
    {
        lighting
            .keys
            .insert(key.parse().unwrap(), Rgb::new(i.try_into().unwrap(), 1, 2));
    }
    for key in ["F1", "F3", "F5", "F7", "F9"] {
        lighting.keys.insert(key.parse().unwrap(), Rgb::WHITE);
    }
    let reports = apply_config(&lighting).await;
    assert_eq!(
        payloads(&reports, 8, 1)[0][..13],
        [0, 1, 18, 52, 86, 2, 0, 0, 0, 0, 0, 0, 1]
    );
    assert_eq!(
        payloads(&reports, 7, 5)[0][..10],
        [1, 111, 18, 52, 86, 160, 192, 18, 52, 86]
    );
    assert_eq!(
        payloads(&reports, 7, 2)[0],
        [1, 0, 1, 2, 1, 1, 2, 2, 1, 2, 3, 1, 2, 4, 1, 2]
    );
    assert_eq!(
        payloads(&reports, 7, 6)[0][..9],
        [255, 255, 255, 55, 57, 59, 61, 63, 0]
    );
    let singles = payloads(&reports, 7, 1);
    assert_eq!(
        singles[0],
        [23, 5, 1, 2, 104, 6, 1, 2, 111, 7, 1, 2, 160, 8, 1, 2]
    );
    assert_eq!(singles[1][..4], [192, 9, 1, 2]);
    assert_eq!(payloads(&reports, 7, 7), [&[0; 16]]);
}

#[tokio::test]
async fn startup_power_and_game_mask_are_not_repeated_on_repaint() {
    let lighting = Lighting {
        startup: Some(StartupAnimation {
            enabled: true,
            color1: Rgb::new(255, 0, 0),
            color2: Rgb::new(0, 255, 0),
        }),
        power_saving: Some(PowerSaving {
            idle_seconds: 60,
            off_seconds: 120,
        }),
        game_mode_keys: Some(["3".parse().unwrap(), "71".parse().unwrap()].into()),
        ..Lighting::default()
    };
    let dropped = Arc::new(AtomicBool::new(false));
    let lost = Arc::clone(&dropped);
    let (raw, handle) = ScriptedRawHidChannel::with_dynamic_responder(move |req| {
        if lost.swap(false, Ordering::SeqCst) {
            None
        } else {
            reply(req)
        }
    });
    let send = raw.incoming_sender();
    let channel = SharedChannel::new(scripted_channel(raw).await, route());
    let (lease, (mut listener, paint)) = configure(&channel, &lighting, || false, || true)
        .await
        .unwrap();
    for frame in [
        [0x10, 255, 8, 0x30, 0, 0, 128],
        [0x10, 255, 8, 0x30, 2, 0, 0],
        [0x10, 255, 8, 0x30, 2, 0, 128],
        [0x10, 255, 8, 0x10, 0, 0, 0],
        [0x10, 255, 8, 0x10, 1, 0, 0],
    ] {
        send.send(frame.to_vec()).unwrap();
    }
    for event in [Event::Idle, Event::Active] {
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(1), listener.next_event())
                .await
                .unwrap(),
            Some(event)
        );
    }
    for action in [
        Repaint::AfterScan,
        Repaint::Idle,
        Repaint::Sleep,
        Repaint::Wake,
    ] {
        if action == Repaint::Wake {
            dropped.store(true, Ordering::SeqCst);
        }
        paint.repaint(action, || true).await.unwrap();
    }
    crate::write::release_rgb_control(&channel, lease, || true)
        .await
        .unwrap();
    let reports = handle.written_reports();
    assert_eq!(
        payloads(&reports, 9, 6)
            .iter()
            .map(|p| p[0])
            .collect::<Vec<_>>(),
        [5, 5, 0]
    );
    let claims: Vec<_> = payloads(&reports, 8, 5)
        .into_iter()
        .filter(|p| p[0] == 1)
        .map(|p| &p[..3])
        .collect();
    assert_eq!(
        claims,
        [[1, 3, 7], [1, 3, 7], [1, 3, 3], [1, 3, 5], [1, 0, 0]]
    );
    let host = reports
        .iter()
        .position(|r| r[2] == 9 && r[3] >> 4 == 6)
        .unwrap();
    let get = reports
        .iter()
        .position(|r| r[2] == 8 && r[3] >> 4 == 3)
        .unwrap();
    assert!(host < get);
    let nv = payloads(&reports, 8, 3);
    assert_eq!(nv.len(), 2);
    assert_eq!(nv[1][..10], [1, 0, 1, 1, 255, 0, 0, 0, 255, 0]);
    assert_eq!(payloads(&reports, 8, 7)[0][..7], [1, 0, 0, 0, 60, 0, 120]);
    assert_eq!(payloads(&reports, 8, 7).len(), 1);
    assert_eq!(
        payloads(&reports, 13, 0),
        [&[8, 0, 0, 0, 0, 0, 0, 0, 128, 0, 0, 0, 0, 0, 0, 0]]
    );
    let effects = payloads(&reports, 8, 1);
    assert_eq!(effects.len(), 10);
    assert_eq!(effects[4][2..5], [127; 3]);
    assert_eq!(effects[6][..2], [0, 0]);
    assert_eq!(effects[7][..2], [1, 1]);
    assert_eq!(effects[8], effects[0]);
}

#[tokio::test]
async fn reads_slot_pages_and_profile_mask_without_writing_live_state() {
    let (raw, handle) = ScriptedRawHidChannel::with_responder(reply);
    let channel = scripted_channel(raw).await;
    let mut d = device(&channel, 255).await.unwrap();
    let rgb = open_feature::<RgbEffectsFeature>(&mut d).await.unwrap();
    assert_eq!(
        effects::slots(&rgb).await.unwrap(),
        [StoredEffect {
            slot: 0,
            uuid: *b"ABCDEFGHIJKLMNOP",
            name: "Magnetic Pink".into()
        }]
    );
    let profile = open_feature::<ProfileManagementFeature>(&mut d)
        .await
        .unwrap();
    let keys = diagnostics::decode_mask(profile.stored_game_mask().await.unwrap());
    assert_eq!(
        keys.into_iter()
            .map(openlogi_core::config::lighting::ControlIndex::into_inner)
            .collect::<Vec<_>>(),
        [3, 71]
    );
    assert!(payloads(&handle.written_reports(), 13, 0).is_empty());
}

#[tokio::test]
async fn truncated_effect_id_cannot_be_chosen_as_off() {
    let (raw, handle) = ScriptedRawHidChannel::with_responder(|req| {
        if req[2] == 8 && req[3] >> 4 == 0 && req[4..6] == [0, 0] {
            let mut short = req[..7].to_vec();
            short[0] = 0x10;
            return Some(short);
        }
        reply(req)
    });
    let channel = SharedChannel::new(scripted_channel(raw).await, route());
    let lighting = Lighting {
        enabled: false,
        ..Lighting::default()
    };
    assert!(
        configure(&channel, &lighting, || false, || true)
            .await
            .is_err()
    );
    let reports = handle.written_reports();
    assert!(payloads(&reports, 9, 6).is_empty());
    assert!(payloads(&reports, 8, 1).is_empty());
}

#[tokio::test]
async fn failed_bar_write_releases_rgb_and_returns_to_onboard_mode() {
    let (raw, handle) = ScriptedRawHidChannel::with_responder(|req| {
        if req[2] == 8 && req[3] >> 4 == 1 && req[4] == 1 {
            return Some(feature_error(req, 2));
        }
        reply(req)
    });
    let channel = SharedChannel::new(scripted_channel(raw).await, route());
    assert!(
        configure(&channel, &Lighting::default(), || false, || true)
            .await
            .is_err()
    );
    let reports = handle.written_reports();
    let control = payloads(&reports, 8, 5);
    assert_eq!(control[1][..3], [1, 3, 7]);
    assert_eq!(control[2][..3], [1, 0, 0]);
    let mode = payloads(&reports, 9, 6);
    assert_eq!(mode[0][0], 5);
    assert_eq!(mode[1][0], 0);
}

#[tokio::test]
async fn stale_flags_are_cleared_and_onboard_is_attempted_even_if_release_fails() {
    for rollback in [false, true] {
        let (raw, handle) = ScriptedRawHidChannel::with_dynamic_responder(move |req| {
            match (req[2], req[3] >> 4, req[4]) {
                (8, 5, 0) => {
                    let mut r = reply(req)?;
                    r[5..7].copy_from_slice(&[3, 7]);
                    Some(r)
                }
                (8, 5, 1) if req[5] == 0 => Some(feature_error(req, 2)),
                (8, 1, _) if rollback => Some(feature_error(req, 8)),
                _ => reply(req),
            }
        });
        let channel = SharedChannel::new(scripted_channel(raw).await, route());
        let result = configure(&channel, &Lighting::default(), || false, || true).await;
        if rollback {
            assert!(result.is_err());
        } else {
            let (lease, _) = result.unwrap();
            crate::write::release_rgb_control(&channel, lease, || true)
                .await
                .unwrap_err();
        }
        let reports = handle.written_reports();
        assert_eq!(payloads(&reports, 8, 5).last().unwrap()[..3], [1, 0, 0]);
        assert_eq!(payloads(&reports, 9, 6).last().unwrap()[0], 0);
    }
}

#[tokio::test]
async fn lost_release_reply_leaves_time_for_onboard_mode() {
    // Drop only the release's fn5 reply, not anything the claim sends.
    let releasing = std::sync::Arc::new(AtomicBool::new(false));
    let dropping = releasing.clone();
    let (raw, handle) = ScriptedRawHidChannel::with_dynamic_responder(move |req| {
        if dropping.load(Ordering::SeqCst) && (req[2], req[3] >> 4, req[4], req[5]) == (8, 5, 1, 0)
        {
            return None;
        }
        reply(req)
    });
    let channel = SharedChannel::new(scripted_channel(raw).await, route());
    let (lease, _) = configure(&channel, &Lighting::default(), || false, || true)
        .await
        .unwrap();
    releasing.store(true, Ordering::SeqCst);
    tokio::time::timeout(
        Duration::from_secs(1),
        crate::write::release_rgb_control(&channel, lease, || true),
    )
    .await
    .expect("fn5 must leave time for fn6 during shutdown")
    .unwrap_err();
    assert_eq!(
        payloads(&handle.written_reports(), 9, 6).last().unwrap()[0],
        0
    );
}

#[tokio::test]
async fn standalone_color_hands_control_back_before_returning() {
    let (raw, handle) = ScriptedRawHidChannel::with_responder(reply);
    let channel = SharedChannel::new(scripted_channel(raw).await, route());
    crate::write::set_keyboard_color_on(&channel, 1, 2, 3)
        .await
        .unwrap();
    let reports = handle.written_reports();
    assert_eq!(payloads(&reports, 8, 5).last().unwrap()[..3], [1, 0, 0]);
    assert_eq!(payloads(&reports, 9, 6).last().unwrap()[0], 0);
}

#[tokio::test]
async fn omitted_or_disabled_policy_resets_firmware_timeouts() {
    for power_saving in [
        None,
        Some(PowerSaving {
            idle_seconds: 0,
            off_seconds: 20,
        }),
    ] {
        let reports = apply_config(&Lighting {
            power_saving,
            ..Lighting::default()
        })
        .await;
        assert_eq!(payloads(&reports, 8, 7)[0][..7], [1, 0, 0, 0, 0, 0, 0]);
    }
}

#[tokio::test]
async fn unreadable_startup_animation_is_skipped_without_failing_the_lighting() {
    let (raw, handle) = ScriptedRawHidChannel::with_responder(|req| {
        if (req[2], req[3] >> 4, req[4]) == (8, 3, 0) {
            return Some(feature_error(req, 5));
        }
        reply(req)
    });
    let channel = SharedChannel::new(scripted_channel(raw).await, route());
    let lighting = Lighting {
        startup: Some(StartupAnimation {
            enabled: true,
            color1: Rgb::new(255, 0, 0),
            color2: Rgb::new(0, 255, 0),
        }),
        ..Lighting::default()
    };
    configure(&channel, &lighting, || false, || true)
        .await
        .unwrap();
    let reports = handle.written_reports();
    assert!(
        payloads(&reports, 8, 3).iter().all(|p| p[0] != 1),
        "no blind write of the startup animation"
    );
    assert_ne!(
        payloads(&reports, 8, 1).len(),
        0,
        "effects were still painted"
    );
}
