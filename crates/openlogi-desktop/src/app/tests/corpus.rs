//! Every contributed profile reaches the desktop snapshot and panel-selection boundaries.

use super::super::DetailTab;
use crate::services::assets::AssetResolver;
use crate::state::{AppState, DeviceRecord, Sources, tests::device_list::snapshot_candidate};
use openlogi_core::{config::Config, hid::DeviceRoute};

#[test]
fn contributed_corpus_projects_identity_battery_capabilities_and_detail_tabs() {
    let Some(corpus) = openlogi_fixture::fs::repository_corpus().expect("valid corpus") else {
        return;
    };
    // No downloaded depots: a keyboard without HID++ controls gets its Keys
    // tab from one, and the developer's cache must not decide the result.
    let assets = tempfile::tempdir().expect("asset root");
    for fixture in corpus {
        let resolver = AssetResolver::isolated(assets.path());
        let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let mut state = AppState::new(Sources::in_memory(Config::ephemeral(), &resolver, commands));
        let mut snapshot = snapshot_candidate(fixture.profile());
        let changes = state.apply_agent_snapshot(&snapshot, &resolver, &[]);
        assert!(changes.inventory_ready);
        assert_eq!(
            state.devices().len(),
            fixture
                .profile()
                .inventories
                .iter()
                .map(|inventory| inventory.paired.len())
                .sum::<usize>()
                + fixture.profile().standalone.len()
        );
        for inventory in &fixture.profile().inventories {
            for device in &inventory.paired {
                let route = DeviceRoute::for_slot(inventory, device.slot).expect("recorded route");
                let record = state
                    .devices()
                    .iter()
                    .find(|record| record.route.as_ref() == Some(&route))
                    .expect("recorded device is visible");
                let model = device.model_info.as_ref().expect("recorded model identity");
                assert_eq!(record.unit_id, model.unit_id);
                assert_eq!(record.serial_number, model.serial_number);
                assert_eq!(record.model_info.as_ref(), Some(model));
                assert_eq!(record.kind, device.kind);
                assert_eq!(record.capabilities, device.capabilities);
                assert_eq!(record.battery, device.battery);
                assert_eq!(record.is_online(), device.online);
                let expected = reviewed_detail_tabs(&fixture.manifest().id);
                assert_eq!(
                    DetailTab::tabs_for(record),
                    expected,
                    "{}",
                    fixture.manifest().id
                );
                // Existing corpus devices (G915, G915 TKL, G815, classic G512,
                // PRO, mice) do not carry per-cluster 0x8071 effect metadata in
                // the snapshot and must keep the stock solid-colour Lighting UI.
                let index = state
                    .devices()
                    .iter()
                    .position(|entry| entry.route.as_ref() == Some(&route))
                    .expect("device index");
                let _ = state.select_device(index);
                assert_eq!(
                    state.lighting_effects_capabilities(),
                    None,
                    "{} must keep stock lighting UI until per-cluster capabilities are measured",
                    fixture.manifest().id
                );
            }
        }
        // A sleeping device retains measured feature availability and stable identity.
        let keys: Vec<_> = state
            .devices()
            .iter()
            .map(DeviceRecord::device_key)
            .collect();
        let tabs: Vec<_> = state.devices().iter().map(DetailTab::tabs_for).collect();
        for inventory in &mut snapshot.inventory {
            for device in &mut inventory.paired {
                device.online = false;
            }
        }
        state.apply_agent_snapshot(&snapshot, &resolver, &[]);
        assert!(state.devices().iter().all(|record| !record.is_online()));
        assert_eq!(
            state
                .devices()
                .iter()
                .map(DeviceRecord::device_key)
                .collect::<Vec<_>>(),
            keys
        );
        assert_eq!(
            state
                .devices()
                .iter()
                .map(DetailTab::tabs_for)
                .collect::<Vec<_>>(),
            tabs
        );
        state.apply_agent_snapshot(&snapshot_candidate(fixture.profile()), &resolver, &[]);
        assert!(state.devices().iter().all(DeviceRecord::is_online));
        assert_eq!(
            state
                .devices()
                .iter()
                .map(DeviceRecord::device_key)
                .collect::<Vec<_>>(),
            keys
        );
    }
}

/// The detail tabs reviewed for each contributed profile's devices.
fn reviewed_detail_tabs(id: &str) -> Vec<DetailTab> {
    match id {
        // The MX Ergo has no DPI or wheel feature. Its Pointer tab carries
        // the software scroll inversion, which Windows does not have.
        "mx-ergo-001" if openlogi_hook::SOFTWARE_SCROLL_INVERSION => vec![
            DetailTab::Buttons,
            DetailTab::ActionsRing,
            DetailTab::Pointer,
            DetailTab::Device,
        ],
        "mx-ergo-001" => vec![
            DetailTab::Buttons,
            DetailTab::ActionsRing,
            DetailTab::Device,
        ],
        "mx-master-4-001" | "mx-master-3s-001" | "mx-master-3-001" | "mx-master-2s-001"
        | "mx-anywhere-3s-001" => vec![
            DetailTab::Buttons,
            DetailTab::ActionsRing,
            DetailTab::Pointer,
            DetailTab::Device,
        ],
        // The G604 exposes pointer and lighting capabilities, but no mapped
        // reprogrammable controls yet.
        "g604-001" => vec![DetailTab::Pointer, DetailTab::Lighting, DetailTab::Device],
        // A keyboard with HID++ controls and no pointer sensor gets Keys and
        // the ring editor. Its Fn lock, OS layout, backlight, Easy-Switch, and
        // disabled-key settings are cards on the Device tab, not extra tabs.
        // The keypad (kind Numpad, a measured 0x1b04 table, no pointer
        // sensor) is configured on Keys too, and a key can open the Actions
        // Ring, so the ring editor follows it.
        "mx-mechanical-mini-mac-001"
        | "mx-keys-s-001"
        | "mx-keys-mac-001"
        | "pop-icon-keys-001"
        | "mx-creative-keypad-001" => {
            vec![DetailTab::Keys, DetailTab::ActionsRing, DetailTab::Device]
        }
        // The G305 has no ReprogControls, so it is a gaming mouse with the
        // standard buttons: the OS hook remaps them, and it gets no Actions
        // Ring. Its DPI (0x2201) adds Pointer and its DPI LED (0x8070) adds
        // Lighting.
        "g305-001" => vec![
            DetailTab::Buttons,
            DetailTab::Pointer,
            DetailTab::Lighting,
            DetailTab::Device,
        ],
        // The G915, G915 TKL and G512 are the same kind of keyboard. The
        // RGB effect engine (0x8071) and per-key lighting (0x8081) of the
        // G915 and G915 TKL add the Lighting tab; the G512 reaches it
        // through the older 0x8070 and 0x8080 pair.
        "g512-001" | "g915-001" | "g915-tkl-001" => vec![
            DetailTab::Keys,
            DetailTab::ActionsRing,
            DetailTab::Lighting,
            DetailTab::Device,
        ],
        // The G502 X has no 0x1b04, but its 0x8100/0x8110 gaming tables give
        // it the Buttons panel (the OS hook remaps middle, back and forward)
        // and, being a gaming mouse, no ring. Its DPI feature adds Pointer.
        "g502-x-lightspeed-001" => vec![DetailTab::Buttons, DetailTab::Pointer, DetailTab::Device],
        // The PRO keyboard has the G512's 0x8070/0x8080 lighting pair but no
        // 0x1b04, so it has no HID++ controls for a Keys tab. Once its asset
        // depot is downloaded, Keys (the OS-hook F-row) and the ring follow.
        // The G815 and the PRO X TKL are the same with the G915's 0x8071/0x8081
        // pair.
        "pro-gaming-keyboard-001" | "g815-001" | "pro-x-tkl-lightspeed-001" => {
            vec![DetailTab::Lighting, DetailTab::Device]
        }
        id => panic!("{id}: add reviewed desktop panel expectations"),
    }
}
