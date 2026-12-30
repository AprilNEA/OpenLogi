use super::images::{contain_fit_bounds, scaled_render_image};
use super::*;
use openlogi_assets::DeviceEntry;
use openlogi_core::device::{DeviceInventory, DeviceTransports, PairedDevice, ReceiverInfo};
use std::collections::HashMap;

/// A resolver over `roots` — the bundle first when there are two, as in
/// production — with `index` already in memory instead of read from them.
fn resolver_over(roots: &[&Path], index: Option<Index>) -> AssetResolver {
    AssetResolver {
        read_roots: roots.iter().map(|root| root.to_path_buf()).collect(),
        write_root: roots[roots.len() - 1].to_path_buf(),
        has_bundle: roots.len() > 1,
        index,
        resolved: RefCell::default(),
    }
}

fn mx_master_3s_entry(model_ids: Vec<String>) -> DeviceEntry {
    DeviceEntry {
        model_id: "2b043".to_string(),
        model_ids,
        display_name: "MX Master 3S".to_string(),
        kind: "mouse".to_string(),
        asset_path: "assets/mx_master_3s/".to_string(),
        files: Vec::new(),
    }
}

fn index_of(depot: &str, entry: DeviceEntry) -> Index {
    let mut devices = HashMap::new();
    devices.insert(depot.to_string(), entry);
    Index {
        schema_version: 1,
        devices,
    }
}

/// The current registry: the 3S depot lists both bolt pids Logi ships for
/// it (`b043` via a Bolt receiver, `b034` over BTLE).
fn mx_master_3s_index() -> Index {
    index_of(
        "mx_master_3s",
        mx_master_3s_entry(vec!["2b043".into(), "2b034".into()]),
    )
}

/// A legacy index generated before `modelIds` existed: only the primary
/// pid `2b043` is listed, so the BTLE pid `b034` matches nothing.
fn legacy_mx_master_3s_index() -> Index {
    index_of("mx_master_3s", mx_master_3s_entry(Vec::new()))
}

/// An MX Master 3S connected over BTLE reports bolt pid `b034` / ext 1.
/// The strict `{ext}{pid}` key (`1b034`) matches no registry entry — the
/// depot lists `2b034`/`2b043` (ext 2) — so the suffix `b034` is what
/// bridges it.
fn btle_3s_model() -> DeviceModelInfo {
    DeviceModelInfo {
        entity_count: 0,
        serial_number: None,
        unit_id: [0; 4],
        transports: DeviceTransports {
            btle: true,
            ..Default::default()
        },
        model_ids: [0xb034, 0, 0],
        extended_model_id: 0x01,
    }
}

#[test]
fn secondary_pid_resolves_btle_3s_without_codename() {
    // The fix: the depot lists `2b034` alongside `2b043`, so the suffix
    // match on `b034` resolves the BTLE 3S by pid — no codename needed.
    let index = mx_master_3s_index();
    let hit = resolve_in_index(&index, &btle_3s_model(), None);
    assert_eq!(hit.map(|(depot, _)| depot), Some("mx_master_3s"));
}

#[test]
fn legacy_index_misses_btle_3s_by_pid() {
    // Before `modelIds`: only `2b043` is listed, so neither strict nor
    // suffix pid matching finds the BTLE 3S (`b034`).
    let index = legacy_mx_master_3s_index();
    assert!(resolve_in_index(&index, &btle_3s_model(), None).is_none());
}

#[test]
fn codename_bridges_btle_3s_on_legacy_index() {
    // Back-compat: on a legacy index the firmware codename still bridges
    // to the depot via displayName.
    let index = legacy_mx_master_3s_index();
    let hit = resolve_in_index(&index, &btle_3s_model(), Some("MX Master 3S"));
    assert_eq!(hit.map(|(depot, _)| depot), Some("mx_master_3s"));
}

fn catalog_entry(model_id: &str, display_name: &str, kind: &str) -> DeviceEntry {
    DeviceEntry {
        model_id: model_id.to_string(),
        model_ids: Vec::new(),
        display_name: display_name.to_string(),
        kind: kind.to_string(),
        asset_path: String::new(),
        files: Vec::new(),
    }
}

fn catalog_index<const N: usize>(entries: [(&str, DeviceEntry); N]) -> Index {
    Index {
        schema_version: 1,
        devices: entries
            .into_iter()
            .map(|(depot, entry)| (depot.to_string(), entry))
            .collect(),
    }
}

/// Both G203 depots as the live catalog lists them: the LIGHTSYNC under
/// `aafd`, the older Prodigy under `c084` with the G102's name.
fn g203_index() -> Index {
    catalog_index([
        (
            "g203_lightsync",
            catalog_entry("aafd", "G203 Lightsync", "MOUSE"),
        ),
        ("g203", catalog_entry("c084", "G102", "MOUSE")),
    ])
}

/// A wired G203 LIGHTSYNC as its live inventory reports it:
/// `model_ids=[c092,0000,0000] ext=00 transports=usb`.
fn g203_lightsync_model() -> DeviceModelInfo {
    DeviceModelInfo {
        transports: DeviceTransports {
            usb: true,
            ..Default::default()
        },
        model_ids: [0xc092, 0, 0],
        ..bare_model()
    }
}

#[test]
fn g203_lightsync_resolves_by_its_firmware_model_words() {
    // No depot lists `c092`, and the firmware name carries "Gaming Mouse",
    // which the catalog's `G203 Lightsync` does not.
    let index = g203_index();
    let model = g203_lightsync_model();
    assert!(resolve_in_index(&index, &model, None).is_none());
    let hit = resolve_in_index(&index, &model, Some("G203 LIGHTSYNC Gaming Mouse"));
    assert_eq!(hit.map(|(depot, _)| depot), Some("g203_lightsync"));
}

#[test]
fn firmware_model_words_must_spell_the_whole_display_name() {
    let index = g203_index();
    let model = g203_lightsync_model();
    for codename in [
        "G203 Gaming Mouse",
        "G102 LIGHTSYNC Gaming Mouse",
        "G203 LIGHTSYNC 2 Gaming Mouse",
        "Gaming Mouse",
    ] {
        assert!(
            resolve_in_index(&index, &model, Some(codename)).is_none(),
            "{codename} must not match a depot"
        );
    }
}

#[test]
fn a_display_name_several_depots_share_matches_none_by_model_words() {
    let index = catalog_index([
        ("pro_mouse", catalog_entry("c085", "PRO", "MOUSE")),
        ("pro_keyboard", catalog_entry("aadc", "PRO", "KEYBOARD")),
        (
            "pro_gaming_headset",
            catalog_entry("0aa7", "PRO", "HEADSET"),
        ),
    ]);
    let hit = resolve_in_index(&index, &bare_model(), Some("PRO Gaming Keyboard"));
    assert!(hit.is_none(), "an ambiguous name must not pick a depot");
}

fn bare_model() -> DeviceModelInfo {
    DeviceModelInfo {
        entity_count: 0,
        serial_number: None,
        unit_id: [0; 4],
        transports: DeviceTransports::default(),
        model_ids: [0; 3],
        extended_model_id: 0,
    }
}

/// Registry `files` entries for `names`; the hashes and sizes are irrelevant to
/// resolution, which only asks which names the depot publishes.
fn registry_files(names: &[&str]) -> Vec<openlogi_assets::FileEntry> {
    names
        .iter()
        .map(|name| openlogi_assets::FileEntry {
            name: (*name).to_string(),
            sha256: String::new(),
            bytes: 0,
        })
        .collect()
}

/// A 24-byte PNG: signature + an `IHDR` chunk header carrying only the
/// width/height — all `read_image_dimensions` reads of a PNG.
fn png_header(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    bytes.extend_from_slice(&13u32.to_be_bytes());
    bytes.extend_from_slice(b"IHDR");
    bytes.extend_from_slice(&width.to_be_bytes());
    bytes.extend_from_slice(&height.to_be_bytes());
    bytes
}

fn offline_bolt_inventory() -> DeviceInventory {
    let offline_device = |slot, wpid, kind, codename: &str| PairedDevice {
        slot,
        codename: Some(codename.into()),
        wpid: Some(wpid),
        kind,
        online: false,
        battery: None,
        model_info: None,
        capabilities: None,
        settings_revision: 0,
        hidpp10: false,
    };
    DeviceInventory {
        receiver: ReceiverInfo {
            name: "Logi Bolt Receiver".into(),
            vendor_id: 0x046d,
            product_id: 0xc548,
            unique_id: None,
        },
        paired: vec![
            offline_device(1, 0xb36d, DeviceKind::Keyboard, "MX Mchncl M"),
            offline_device(6, 0xb36a, DeviceKind::Keyboard, "MX Keys M Mac"),
            offline_device(3, 0xb02a, DeviceKind::Mouse, "Signature M650 Mouse"),
        ],
    }
}

#[test]
fn offline_bolt_devices_get_artwork_on_first_launch_without_renaming() {
    use openlogi_core::config::Config;

    use crate::state::{AppState, Sources};

    let root = tempfile::tempdir().unwrap();
    let inventories = [offline_bolt_inventory()];
    let cold = resolver_over(&[root.path()], None);
    let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = AppState::new(Sources {
        inventories: &inventories,
        ..Sources::in_memory(Config::ephemeral(), &cold, commands)
    });

    assert_eq!(state.devices().len(), 3);
    assert!(state.devices().iter().all(|device| device.asset.is_none()));
    let mut targets: Vec<_> = state.asset_models().iter().map(sync::model_key).collect();
    targets.sort_unstable();
    assert_eq!(
        targets,
        [
            "bolt-pairing:b02a",
            "bolt-pairing:b36a",
            "bolt-pairing:b36d"
        ]
    );
    let initial_names: HashMap<_, _> = state
        .devices()
        .iter()
        .map(|device| (device.slot, device.display_name.clone()))
        .collect();

    let mut devices = HashMap::new();
    for (depot, model_id, display_name, kind) in [
        (
            "mx_mechanical_mini_mac",
            "2b36d",
            "MX Mechanical Mini for Mac",
            "keyboard",
        ),
        (
            "mx_keys_mini_mac",
            "2b36a",
            "MX Keys Mini for Mac",
            "keyboard",
        ),
        ("signature_m650", "2b02a", "Signature M650 L", "mouse"),
    ] {
        devices.insert(
            depot.into(),
            DeviceEntry {
                model_id: model_id.into(),
                model_ids: Vec::new(),
                display_name: display_name.into(),
                kind: kind.into(),
                asset_path: format!("assets/{depot}/"),
                files: registry_files(&["metadata.json", "front.png"]),
            },
        );
        let dir = root.path().join(depot);
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("metadata.json"), r#"{"images":[]}"#).unwrap();
        std::fs::write(dir.join("front.png"), png_header(100, 40)).unwrap();
    }
    let populated = resolver_over(
        &[root.path()],
        Some(Index {
            schema_version: 1,
            devices,
        }),
    );
    assert!(
        !state
            .refresh_inventories(&inventories, &[], &populated, &[])
            .is_empty()
    );

    assert_eq!(state.devices().len(), 3);
    for (slot, depot) in [
        (1, "mx_mechanical_mini_mac"),
        (6, "mx_keys_mini_mac"),
        (3, "signature_m650"),
    ] {
        let device = state
            .devices()
            .iter()
            .find(|device| device.slot == slot)
            .unwrap();
        assert!(!device.is_online());
        assert!(device.model_info.is_none());
        assert_eq!(
            device
                .asset
                .as_ref()
                .and_then(|asset| asset.hero_image_path.as_deref()),
            Some(root.path().join(depot).join("front.png").as_path())
        );
    }
    let m650 = state
        .devices()
        .iter()
        .find(|device| device.slot == 3)
        .unwrap();
    assert_eq!(m650.display_name, initial_names[&3]);
}

/// An old-schema depot (`metadata.json` + `front.png`, no `*_core`
/// names, no manifest) must still resolve — this is what makes the
/// MX Vertical and the older mice render.
#[test]
fn resolves_old_schema_depot_on_disk() {
    let root = tempfile::tempdir().expect("create temp dir");
    let depot = "mx_vertical";
    let dir = root.path().join(depot);
    std::fs::create_dir_all(&dir).expect("create depot dir");
    std::fs::write(
        dir.join("metadata.json"),
        r#"{"images":[
            {"key":"device_image","origin":{"width":100,"height":200}},
            {"key":"device_buttons_image","origin":{"width":100,"height":200},
             "assignments":[{"slotName":"SLOT_NAME_MIDDLE_BUTTON",
                             "marker":{"x":50,"y":50},"label":{"x":0,"y":0}}]}
        ]}"#,
    )
    .expect("write metadata.json");
    std::fs::write(dir.join("front.png"), png_header(100, 200)).expect("write front.png");

    let resolver = resolver_over(&[root.path()], None);
    let entry = DeviceEntry {
        model_id: "eb020".to_string(),
        model_ids: Vec::new(),
        display_name: "MX Vertical".to_string(),
        kind: "MOUSE".to_string(),
        asset_path: format!("v1/devices/{depot}/"),
        files: Vec::new(),
    };

    let asset = resolver
        .load_files(depot, &entry, bare_model().extended_model_id)
        .expect("old-schema depot should resolve");
    assert_eq!(
        asset.image_path.file_name().expect("image has a file name"),
        "front.png"
    );
    assert_eq!((asset.png_width, asset.png_height), (100, 200));
    assert_eq!(asset.metadata.assignments().count(), 1);
}

/// A depot whose variants are handed rather than coloured ships none of
/// [`METADATA_FILES`] — the Lift keys its metadata `core_metadata_left`
/// / `core_metadata_right` and names the right one in the manifest's
/// `image_metadata`. Resolving by well-known name alone skipped the
/// depot outright and rendered the generic silhouette.
#[test]
fn resolves_depot_whose_metadata_is_only_named_by_the_manifest() {
    let root = tempfile::tempdir().expect("create temp dir");
    let depot = "mx_vertical_mini";
    let dir = root.path().join(depot);
    std::fs::create_dir_all(&dir).expect("create depot dir");
    std::fs::write(
        dir.join("manifest.json"),
        r#"{"devices":[{"modelId":"b031_ext4","resources":[
            {"key":"image_metadata","src":"core_metadata_right.json"},
            {"key":"device_image","src":"front_ext_2.png"}
        ]}]}"#,
    )
    .expect("write manifest");
    std::fs::write(
        dir.join("core_metadata_right.json"),
        r#"{"images":[
            {"key":"device_buttons_image","origin":{"width":860,"height":1256},
             "assignments":[{"slotName":"SLOT_NAME_MIDDLE_BUTTON",
                             "marker":{"x":50,"y":50},"label":{"x":0,"y":0}}]}
        ]}"#,
    )
    .expect("write variant metadata");
    std::fs::write(dir.join("front_ext_2.png"), png_header(860, 1256))
        .expect("write variant render");

    let resolver = resolver_over(&[root.path()], None);
    let entry = DeviceEntry {
        model_id: "b031".to_string(),
        model_ids: Vec::new(),
        display_name: "Lift".to_string(),
        kind: "MOUSE".to_string(),
        asset_path: format!("v1/devices/{depot}/"),
        files: Vec::new(),
    };
    let model = DeviceModelInfo {
        extended_model_id: 4,
        ..bare_model()
    };

    let asset = resolver
        .load_files(depot, &entry, model.extended_model_id)
        .expect("manifest-named metadata should resolve the depot");
    assert_eq!(
        asset.image_path.file_name().expect("image has a file name"),
        "front_ext_2.png"
    );
    assert_eq!(asset.metadata.assignments().count(), 1);
}

#[test]
fn resolves_left_handed_lift_for_business_b033_ext6() {
    // #1170: BTLE reports b033/ext=06, but the index keys this depot on 2b033.
    // Both hands exist on disk; resolving the right-hand metadata is not enough.
    let root = tempfile::tempdir().expect("create temp dir");
    let depot = "mx_vertical_mini_for_business";
    let dir = root.path().join(depot);
    std::fs::create_dir_all(&dir).expect("create depot dir");
    std::fs::write(
        dir.join("manifest.json"),
        r#"{"devices":[
            {"modelId":"2b033","resources":[
                {"key":"image_metadata","src":"core_metadata_right.json"},
                {"key":"device_image","src":"front_ext_5.png"},
                {"key":"device_buttons_image","src":"front_ext_5.png"}]},
            {"modelId":"2b033_ext5","resources":[
                {"key":"image_metadata","src":"core_metadata_right.json"},
                {"key":"device_image","src":"front_ext_5.png"},
                {"key":"device_buttons_image","src":"front_ext_5.png"}]},
            {"modelId":"2b033_ext6","resources":[
                {"key":"image_metadata","src":"core_metadata_left.json"},
                {"key":"device_image","src":"front_ext_6.png"},
                {"key":"device_buttons_image","src":"front_ext_6.png"}]}
        ]}"#,
    )
    .expect("write manifest");
    for (hand, marker_x) in [("right", 24), ("left", 76)] {
        std::fs::write(
            dir.join(format!("core_metadata_{hand}.json")),
            format!(
                r#"{{"images":[
                    {{"key":"device_buttons_image","origin":{{"width":860,"height":1256}},
                     "assignments":[{{"slotName":"SLOT_NAME_BACK_BUTTON",
                                     "marker":{{"x":{marker_x},"y":31}}}}]}}
                ]}}"#,
            ),
        )
        .expect("write handed metadata");
    }
    for name in ["front_ext_5.png", "front_ext_6.png"] {
        std::fs::write(dir.join(name), png_header(860, 1256)).expect("write render");
    }
    let entry = DeviceEntry {
        model_id: "2b033".into(),
        model_ids: vec!["2b033".into()],
        display_name: "Lift for Business".into(),
        kind: "MOUSE".into(),
        asset_path: format!("v1/devices/{depot}/"),
        files: Vec::new(),
    };
    let resolver = resolver_over(&[root.path()], Some(index_of(depot, entry)));
    let model = DeviceModelInfo {
        transports: DeviceTransports {
            btle: true,
            ..Default::default()
        },
        model_ids: [0xb033, 0, 0],
        extended_model_id: 0x06,
        ..bare_model()
    };

    let asset = resolver
        .resolve(&model, None)
        .expect("left-handed Lift for Business should resolve without generic metadata");
    assert_eq!(asset.depot, depot);
    assert_eq!(asset.image_path, dir.join("front_ext_6.png"));
    assert_eq!(asset.hero_image_path, Some(dir.join("front_ext_6.png")));
    assert_eq!((asset.png_width, asset.png_height), (860, 1256));
    let mut assignments = asset.metadata.assignments();
    let back = assignments.next().expect("left-hand back button hotspot");
    assert_eq!(back.slot_name, "SLOT_NAME_BACK_BUTTON");
    assert_eq!(
        back.marker,
        openlogi_assets::metadata::Point { x: 76.0, y: 31.0 }
    );
    assert!(assignments.next().is_none());
}

#[test]
fn resolves_standalone_registry_model_without_synthetic_hidpp_info() {
    let root = tempfile::tempdir().expect("create temp dir");
    let depot = root.path().join("litra_glow");
    std::fs::create_dir_all(&depot).expect("create depot dir");
    std::fs::write(
        depot.join("manifest.json"),
        r#"{"devices":[{"modelId":"8c900","resources":[{"key":"device_image","src":"front.png"}]}],"resources":[]}"#,
    )
    .expect("write manifest");
    std::fs::write(depot.join("front.png"), png_header(396, 396)).expect("write front");

    let index = index_of(
        "litra_glow",
        DeviceEntry {
            model_id: "8c900".into(),
            model_ids: vec![],
            display_name: "Litra Glow".into(),
            kind: "ILLUMINATION_LIGHT".into(),
            asset_path: "v1/devices/litra_glow/".into(),
            files: vec![],
        },
    );
    let resolver = resolver_over(&[root.path()], Some(index));

    let asset = resolver
        .resolve_registry_model("8c900")
        .expect("standalone registry model should resolve");
    assert_eq!(asset.display_name, "Litra Glow");
    assert_eq!(asset.kind, Some(DeviceKind::Light));
    assert_eq!(asset.image_path, depot.join("front.png"));
    assert_eq!((asset.png_width, asset.png_height), (396, 396));
}

#[test]
fn standalone_registry_lookup_does_not_cross_model_depots() {
    let root = tempfile::tempdir().expect("create temp dir");
    let depot = root.path().join("litra_beam");
    std::fs::create_dir_all(&depot).expect("create depot dir");
    std::fs::write(
        depot.join("manifest.json"),
        r#"{"devices":[{"modelId":"8c901","resources":[{"key":"device_image","src":"front.png"}]}],"resources":[]}"#,
    )
    .expect("write manifest");
    std::fs::write(depot.join("front.png"), png_header(120, 240)).expect("write front");
    let index = Index {
        schema_version: 1,
        devices: HashMap::from([
            (
                "litra_glow".into(),
                DeviceEntry {
                    model_id: "8c900".into(),
                    model_ids: vec![],
                    display_name: "Litra Glow".into(),
                    kind: "ILLUMINATION_LIGHT".into(),
                    asset_path: "v1/devices/litra_glow/".into(),
                    files: vec![],
                },
            ),
            (
                "litra_beam".into(),
                DeviceEntry {
                    model_id: "8c901".into(),
                    model_ids: vec![],
                    display_name: "Litra Beam".into(),
                    kind: "ILLUMINATION_LIGHT".into(),
                    asset_path: "v1/devices/litra_beam/".into(),
                    files: vec![],
                },
            ),
        ]),
    };
    let resolver = resolver_over(&[root.path()], Some(index));

    assert!(resolver.resolve_registry_model("8c900").is_none());
    assert_eq!(
        resolver
            .resolve_registry_model("8c901")
            .expect("beam should resolve")
            .display_name,
        "Litra Beam"
    );
}

#[test]
fn resolves_depot_with_named_manifest_and_non_standard_render() {
    let root = tempfile::tempdir().expect("create temp dir");
    let depot = "pro_keyboard_ext1";
    let dir = root.path().join(depot);
    std::fs::create_dir_all(&dir).expect("create depot dir");
    std::fs::write(
        dir.join("manifest.json"),
        r#"{"devices":[
            {"modelId":"pro_keyboard_ext1","resources":[{"key":"device_image","src":"front_mx.png"}]},
            {"modelId":"pro_keyboard_ext7","resources":[{"key":"device_image","src":"front_kda.png"}]}
        ],"resources":[]}"#,
    )
    .expect("write manifest");
    std::fs::write(
        dir.join("metadata.json"),
        r#"{"images":[{"key":"device_image","origin":{"width":500,"height":300}}]}"#,
    )
    .expect("write metadata");
    std::fs::write(dir.join("front_mx.png"), png_header(500, 300)).expect("write front_mx.png");
    std::fs::write(dir.join("front_kda.png"), png_header(500, 300)).expect("write front_kda.png");

    let resolver = AssetResolver {
        read_roots: vec![root.path().to_path_buf()],
        write_root: root.path().to_path_buf(),
        has_bundle: false,
        index: None,
        resolved: RefCell::default(),
    };
    let entry = DeviceEntry {
        model_id: "c339".to_string(),
        model_ids: vec!["c339".to_string()],
        display_name: "PRO".to_string(),
        kind: "KEYBOARD".to_string(),
        asset_path: format!("v1/devices/{depot}/"),
        files: Vec::new(),
    };

    // Base model (ext == 0) resolves front_mx.png via pro_keyboard_ext1
    let asset = resolver
        .load_files(depot, &entry, bare_model().extended_model_id)
        .expect("pro keyboard base variant should resolve");
    assert_eq!(
        asset.image_path.file_name().expect("filename"),
        "front_mx.png"
    );

    // KDA variant (ext == 7) resolves front_kda.png via pro_keyboard stem + _ext7
    let mut kda_model = bare_model();
    kda_model.extended_model_id = 7;
    let kda_asset = resolver
        .load_files(depot, &entry, kda_model.extended_model_id)
        .expect("pro keyboard KDA variant should resolve");
    assert_eq!(
        kda_asset.image_path.file_name().expect("filename"),
        "front_kda.png"
    );
}

#[test]
fn unsafe_standalone_manifest_filename_is_rejected() {
    let root = tempfile::tempdir().expect("create temp dir");
    let depot = root.path().join("litra_glow");
    std::fs::create_dir_all(&depot).expect("create depot dir");
    std::fs::write(
        depot.join("manifest.json"),
        r#"{"devices":[{"modelId":"8c900","resources":[{"key":"device_image","src":"../front.png"}]}],"resources":[]}"#,
    )
    .expect("write manifest");
    std::fs::write(root.path().join("front.png"), png_header(1, 1)).expect("write escape");
    let resolver = resolver_over(
        &[root.path()],
        Some(index_of(
            "litra_glow",
            DeviceEntry {
                model_id: "8c900".into(),
                model_ids: vec![],
                display_name: "Litra Glow".into(),
                kind: "ILLUMINATION_LIGHT".into(),
                asset_path: "v1/devices/litra_glow/".into(),
                files: vec![openlogi_assets::FileEntry {
                    name: "front.png".into(),
                    sha256: String::new(),
                    bytes: 0,
                }],
            },
        )),
    );
    assert!(resolver.resolve_registry_model("8c900").is_none());
}

#[test]
fn standalone_resolution_prefers_the_first_read_root() {
    let roots = [
        tempfile::tempdir().expect("create bundle root"),
        tempfile::tempdir().expect("create cache root"),
    ];
    for (root, dimensions) in roots.iter().zip([(10, 10), (20, 20)]) {
        let depot = root.path().join("litra_glow");
        std::fs::create_dir_all(&depot).expect("create depot dir");
        std::fs::write(
            depot.join("front.png"),
            png_header(dimensions.0, dimensions.1),
        )
        .expect("write front");
    }
    let resolver = resolver_over(
        &[roots[0].path(), roots[1].path()],
        Some(index_of(
            "litra_glow",
            DeviceEntry {
                model_id: "8c900".into(),
                model_ids: vec![],
                display_name: "Litra Glow".into(),
                kind: "ILLUMINATION_LIGHT".into(),
                asset_path: "v1/devices/litra_glow/".into(),
                files: vec![openlogi_assets::FileEntry {
                    name: "front.png".into(),
                    sha256: String::new(),
                    bytes: 0,
                }],
            },
        )),
    );

    let asset = resolver
        .resolve_registry_model("8c900")
        .expect("bundle asset should resolve");
    assert_eq!((asset.png_width, asset.png_height), (10, 10));
    assert_eq!(
        asset.image_path,
        roots[0].path().join("litra_glow/front.png")
    );
}

/// A Signature M650 (plain) model, matching the config.toml quoted in
/// issue #1332: `model_ids = [0xb02a, 0, 0]`, `extended_model_id = 8`.
fn m650_plain_model() -> DeviceModelInfo {
    DeviceModelInfo {
        entity_count: 0,
        serial_number: None,
        unit_id: [0; 4],
        transports: DeviceTransports {
            btle: true,
            ..Default::default()
        },
        model_ids: [0xb02a, 0, 0],
        extended_model_id: 8,
    }
}

/// The catalog's single entry for `2b02a`: the Signature M650 *L* depot,
/// whose one `displayName` covers every extended-model-id variant.
fn m650_l_depot_entry() -> DeviceEntry {
    DeviceEntry {
        model_id: "2b02a".to_string(),
        model_ids: Vec::new(),
        display_name: "Signature M650 L".to_string(),
        kind: "mouse".to_string(),
        asset_path: "assets/signature_m650/".to_string(),
        files: Vec::new(),
    }
}

fn m650_index() -> Index {
    index_of("signature_m650", m650_l_depot_entry())
}

#[test]
fn cached_m650_assets_keep_each_devices_firmware_name() {
    let root = tempfile::tempdir().expect("create asset root");
    let depot = root.path().join("signature_m650");
    std::fs::create_dir_all(&depot).unwrap();
    std::fs::write(
        depot.join("metadata.json"),
        r#"{"images":[{"key":"device_image","origin":{"width":100,"height":200}}]}"#,
    )
    .unwrap();
    std::fs::write(depot.join("front.png"), png_header(100, 200)).unwrap();
    let resolver = resolver_over(&[root.path()], Some(m650_index()));
    let model = m650_plain_model();

    // Resolve without a firmware name first, then reuse the same cached
    // artwork for both names. Neither a cache hit nor a previous device may
    // decide the next device's display name.
    for (codename, expected) in [
        (None, "Signature M650 L"),
        (Some("Signature M650 Mouse"), "Signature M650"),
        (Some("Signature M650 L"), "Signature M650 L"),
        (Some("Signature M650 Mouse"), "Signature M650"),
    ] {
        let asset = resolver.resolve(&model, codename).expect("resolve M650");
        assert_eq!(asset.display_name, expected);
        assert_eq!(asset.image_path, depot.join("front.png"));
    }
    assert_eq!(resolver.resolved.borrow().len(), 1, "artwork stays shared");
}

/// A wired G512 as issue #2402's live inventory reports it:
/// `model_ids=[c33c,0000,0000] ext=06 transports=usb`.
fn g512_model() -> DeviceModelInfo {
    DeviceModelInfo {
        transports: DeviceTransports {
            usb: true,
            ..Default::default()
        },
        model_ids: [0xc33c, 0, 0],
        extended_model_id: 6,
        ..bare_model()
    }
}

/// The catalog's single entry for `c33c`: the `g513` depot, whose
/// `displayName` is `G513` for every variant, the G512 ones included.
fn g513_index() -> Index {
    index_of(
        "g513",
        DeviceEntry {
            model_id: "c33c".to_string(),
            model_ids: vec!["c33c".to_string()],
            display_name: "G513".to_string(),
            kind: "KEYBOARD".to_string(),
            asset_path: "v1/devices/g513/".to_string(),
            files: Vec::new(),
        },
    )
}

#[test]
fn g512_in_the_shared_g513_depot_shows_its_own_name() {
    let root = tempfile::tempdir().expect("create asset root");
    let depot = root.path().join("g513");
    std::fs::create_dir_all(&depot).unwrap();
    std::fs::write(depot.join("front.png"), png_header(100, 200)).unwrap();
    std::fs::write(depot.join("front_ext6.png"), png_header(300, 100)).unwrap();
    std::fs::write(
        depot.join("manifest.json"),
        r#"{"devices":[{"modelId":"g512_ext6","resources":[{"key":"device_image","src":"front_ext6.png"},{"key":"image_metadata","src":"metadata_g512.json"}]}]}"#,
    )
    .unwrap();
    std::fs::write(
        depot.join("metadata_g512.json"),
        r#"{"images":[{"key":"device_image","origin":{"width":300,"height":100}}]}"#,
    )
    .unwrap();
    let resolver = resolver_over(&[root.path()], Some(g513_index()));
    let model = g512_model();

    // The same cached extended-model render serves both firmware names.
    for (codename, expected) in [
        (None, "G513"),
        (Some("G512 RGB MECHANICAL GAMING KEYBOARD"), "G512"),
        (Some("G513 RGB MECHANICAL GAMING KEYBOARD"), "G513"),
        (Some("G512 RGB MECHANICAL GAMING KEYBOARD"), "G512"),
    ] {
        let asset = resolver.resolve(&model, codename).expect("resolve c33c");
        assert_eq!(asset.display_name, expected, "codename={codename:?}");
        assert_eq!(asset.depot, "g513");
        assert_eq!(asset.image_path, depot.join("front_ext6.png"));
        assert_eq!(asset.hero_image_path, Some(depot.join("front_ext6.png")));
        assert_eq!((asset.png_width, asset.png_height), (300, 100));
        assert_eq!(asset.metadata.origin().expect("G512 metadata").width, 300);
    }
    assert_eq!(resolver.resolved.borrow().len(), 1, "artwork stays shared");
}

#[test]
fn variant_display_name_preserves_matching_and_whitespace_rules() {
    // None means leave the catalog name untouched, including its whitespace.
    for (catalog, codename, correction) in [
        (
            "Signature M650 L",
            Some("Signature M650 Mouse"),
            Some("Signature M650"),
        ),
        ("Signature M650 L", Some("Signature M650 L"), None),
        ("Signature M650 L", None, None),
        ("MX Master 3S", Some("M3S"), None),
        ("MX Master 3S", Some("MX Master"), None),
        ("MX Master X", Some("MX Master"), None),
        (
            "Signature M650 L LEFT",
            Some("signature m650"),
            Some("Signature M650"),
        ),
        ("Signature M650 L Pro", Some("Signature M650"), None),
        ("Signature M650", Some("Signature M650 L"), None),
        ("Other M650 L", Some("Signature M650"), None),
        ("Signature M650 L", Some(" \t"), None),
        ("Signature M650 L", Some("Mouse Keyboard Trackball"), None),
        ("", Some("Signature M650"), None),
        (
            " \tSignature\u{2003}M650  l \n",
            Some("signature\tM650 mouse"),
            Some("Signature M650"),
        ),
        (" MX\tMaster 3S ", Some("MX Master"), None),
        ("Élan L", Some("Élan Mouse"), Some("Élan")),
        // Characterize existing behavior, not a new tail-only removal policy.
        (
            "Signature M650 L",
            Some("Signature Mouse M650"),
            Some("Signature M650"),
        ),
        (
            "Signature M650 L",
            Some("Signature M650 \u{212a}eyboard"),
            Some("Signature M650"),
        ),
        // A sibling product sharing the depot (#2402), matched on the
        // firmware's leading model word and only within its own depot.
        (
            "G513",
            Some("G512 RGB MECHANICAL GAMING KEYBOARD"),
            Some("G512"),
        ),
        (" g513 ", Some("g512 rgb mechanical gaming"), Some("G512")),
        ("G513", Some("Keyboard G512"), Some("G512")),
        ("G513", Some("G513 RGB MECHANICAL GAMING KEYBOARD"), None),
        ("G513", Some("G512X RGB"), None),
        ("G513", Some("RGB G512"), None),
        ("G513", Some("Keyboard"), None),
        ("G513", None, None),
        ("G915", Some("G512 RGB MECHANICAL GAMING KEYBOARD"), None),
        ("G512", Some("G512 RGB MECHANICAL GAMING KEYBOARD"), None),
    ] {
        assert_eq!(
            variant_display_name_override(catalog, codename).as_deref(),
            correction,
            "catalog={catalog:?}, codename={codename:?}"
        );
    }
}

#[test]
fn cleanup_removes_only_legacy_glow_pngs() {
    let root = tempfile::tempdir().expect("create temp dir");
    let depot = root.path().join("g513");
    std::fs::create_dir_all(&depot).expect("create depot dir");
    std::fs::write(depot.join("glow-ff9500.png"), b"x").expect("write glow png");
    std::fs::write(depot.join("glow-af52de.png.tmp"), b"x").expect("write glow tmp");
    std::fs::write(depot.join("front.png"), b"x").expect("write front render");
    std::fs::write(depot.join("metadata.json"), b"{}").expect("write metadata");

    cleanup_glow_pngs_in(root.path());

    assert!(
        !depot.join("glow-ff9500.png").exists() && !depot.join("glow-af52de.png.tmp").exists(),
        "legacy glow files must be deleted"
    );
    assert!(
        depot.join("front.png").exists() && depot.join("metadata.json").exists(),
        "real assets must be left untouched"
    );
}

/// The depot [`mx_master_3s_index`] maps the MX Master 3S to, with one render
/// of its own width per colour variant. Returns the depot directory.
fn write_variant_depot(root: &Path, variants: &[(u8, u32)]) -> PathBuf {
    let depot = "mx_master_3s";
    let dir = root.join(depot);
    std::fs::create_dir_all(&dir).expect("create depot dir");
    let devices: Vec<String> = variants
        .iter()
        .map(|(ext, _)| {
            format!(
                r#"{{"modelId":"2b034_ext{ext}","resources":[
                    {{"key":"device_buttons_image","src":"side_ext_{ext}.png"}}]}}"#
            )
        })
        .collect();
    std::fs::write(
        dir.join("manifest.json"),
        format!(r#"{{"devices":[{}]}}"#, devices.join(",")),
    )
    .expect("write manifest");
    std::fs::write(dir.join("core_metadata.json"), r#"{"images":[]}"#).expect("write metadata");
    for (ext, width) in variants {
        std::fs::write(
            dir.join(format!("side_ext_{ext}.png")),
            png_header(*width, 10),
        )
        .expect("write render");
    }
    dir
}

fn mx_master_3s(extended_model_id: u8) -> DeviceModelInfo {
    DeviceModelInfo {
        model_ids: [0xb034, 0, 0],
        extended_model_id,
        ..bare_model()
    }
}

/// The device list is rebuilt on every agent snapshot, so a resolver must not
/// go back to disk for an asset it has already found. Deleting the depot
/// between two resolves is the proof: the second answer can only come from
/// memory. A new resolver is the one way to see the change, which is what the
/// runtime builds when a download lands or the cache is cleared.
#[test]
fn a_found_asset_is_answered_from_memory_until_the_resolver_is_replaced() {
    let root = tempfile::tempdir().expect("create temp dir");
    let dir = write_variant_depot(root.path(), &[(2, 100)]);
    let resolver = resolver_over(&[root.path()], Some(mx_master_3s_index()));

    let found = resolver
        .resolve(&mx_master_3s(2), None)
        .expect("the depot is on disk");
    std::fs::remove_dir_all(&dir).expect("remove the depot");

    assert_eq!(resolver.resolve(&mx_master_3s(2), None), Some(found));
    assert_eq!(
        resolver_over(&[root.path()], Some(mx_master_3s_index())).resolve(&mx_master_3s(2), None),
        None,
        "a replacement resolver reads the disk again"
    );
}

#[test]
fn a_found_standalone_asset_is_answered_from_memory_too() {
    let root = tempfile::tempdir().expect("create temp dir");
    let depot = root.path().join("litra_glow");
    std::fs::create_dir_all(&depot).expect("create depot dir");
    std::fs::write(depot.join("front.png"), png_header(396, 396)).expect("write front");
    let index = index_of(
        "litra_glow",
        DeviceEntry {
            model_id: "8c900".into(),
            model_ids: vec![],
            display_name: "Litra Glow".into(),
            kind: "ILLUMINATION_LIGHT".into(),
            asset_path: "v1/devices/litra_glow/".into(),
            files: vec![openlogi_assets::FileEntry {
                name: "front.png".into(),
                sha256: String::new(),
                bytes: 0,
            }],
        },
    );
    let resolver = resolver_over(&[root.path()], Some(index));

    let found = resolver
        .resolve_registry_model("8c900")
        .expect("the depot is on disk");
    std::fs::remove_dir_all(&depot).expect("remove the depot");

    assert_eq!(resolver.resolve_registry_model("8c900"), Some(found));
}

/// Only finds are remembered. A depot that is not on disk yet is downloaded in
/// the background, and partial writes can land before the download that
/// replaces the resolver settles; the next resolve has to see them.
#[test]
fn a_depot_that_lands_after_a_miss_is_found_by_the_same_resolver() {
    let root = tempfile::tempdir().expect("create temp dir");
    let resolver = resolver_over(&[root.path()], Some(mx_master_3s_index()));
    assert_eq!(resolver.resolve(&mx_master_3s(2), None), None);

    write_variant_depot(root.path(), &[(2, 100)]);

    assert!(resolver.resolve(&mx_master_3s(2), None).is_some());
}

/// Two colours of one model share a depot and nothing else: the second must
/// not be handed the render remembered for the first.
#[test]
fn colour_variants_of_one_depot_are_remembered_apart() {
    let root = tempfile::tempdir().expect("create temp dir");
    let dir = write_variant_depot(root.path(), &[(2, 100), (12, 200)]);
    let base = dir.join("front.png");
    std::fs::write(&base, png_header(80, 10)).expect("write base render");
    let resolver = resolver_over(&[root.path()], Some(mx_master_3s_index()));

    let paired = resolver
        .resolve_bolt_pairing(NonZeroU16::new(0xb043).unwrap())
        .expect("pairing artwork resolves");
    assert_eq!(paired.image_path, base);

    let graphite = resolver
        .resolve(&mx_master_3s(2), None)
        .expect("graphite resolves");
    let pale_grey = resolver
        .resolve(&mx_master_3s(12), None)
        .expect("pale grey resolves");

    assert_eq!(graphite.image_path, dir.join("side_ext_2.png"));
    assert_eq!(pale_grey.image_path, dir.join("side_ext_12.png"));
    assert_eq!((graphite.png_width, pale_grey.png_width), (100, 200));
}

/// A camera depot (the C922 / StreamCam family) ships `front.png` and a
/// manifest but none of the hotspot metadata files — its `image_metadata` is a
/// per-PID `metadata_<pid>.json` nobody reads. The render alone must resolve,
/// or every webcam falls back to the gallery glyph.
#[test]
fn resolves_camera_depot_without_hotspot_metadata() {
    let root = tempfile::tempdir().expect("create temp dir");
    let depot = "c922";
    let dir = root.path().join(depot);
    std::fs::create_dir_all(&dir).expect("create depot dir");
    std::fs::write(
        dir.join("manifest.json"),
        r#"{"devices":[{"modelId":"085c","resources":[
            {"key":"device_camera_image","src":"front.png"},
            {"key":"image_metadata","src":"metadata_085c.json"}]}],
          "resources":[]}"#,
    )
    .expect("write manifest.json");
    std::fs::write(dir.join("front.png"), png_header(300, 150)).expect("write front.png");

    let resolver = AssetResolver {
        read_roots: vec![root.path().to_path_buf()],
        write_root: root.path().to_path_buf(),
        has_bundle: false,
        index: None,
        resolved: RefCell::default(),
    };
    let entry = DeviceEntry {
        model_id: "085c".to_string(),
        model_ids: vec!["0883".to_string(), "0894".to_string(), "085c".to_string()],
        display_name: "C922".to_string(),
        kind: "CAMERA".to_string(),
        asset_path: format!("v1/devices/{depot}/"),
        files: registry_files(&["front.png", "manifest.json", "metadata_085c.json"]),
    };
    let mut model = bare_model();
    model.model_ids = [0x085c, 0, 0];

    let asset = resolver
        .load_files(depot, &entry, model.extended_model_id)
        .expect("render-only camera depot should resolve");
    assert_eq!(
        asset.image_path.file_name().expect("image has a file name"),
        "front.png"
    );
    assert_eq!(
        asset.hero_image_path.as_deref(),
        Some(asset.image_path.as_path())
    );
    assert_eq!((asset.png_width, asset.png_height), (300, 150));
    assert_eq!(asset.kind, Some(DeviceKind::Camera));
    assert_eq!(asset.metadata.assignments().count(), 0);
}

/// A depot that *publishes* hotspot metadata (every mouse and keyboard) but has
/// none in this root is a stale or half-synced cache, not a metadata-free
/// device. It must keep missing so the next root or the synthetic fallback
/// serves the device instead of a render with no hotspots.
#[test]
fn metadata_publishing_depot_without_cached_metadata_still_misses() {
    let root = tempfile::tempdir().expect("create temp dir");
    let depot = "mx_master_4";
    let dir = root.path().join(depot);
    std::fs::create_dir_all(&dir).expect("create depot dir");
    std::fs::write(dir.join("front_core.png"), png_header(100, 200)).expect("write render");
    std::fs::write(dir.join("side_core.png"), png_header(100, 200)).expect("write render");

    let resolver = AssetResolver {
        read_roots: vec![root.path().to_path_buf()],
        write_root: root.path().to_path_buf(),
        has_bundle: false,
        index: None,
        resolved: RefCell::default(),
    };
    let entry = DeviceEntry {
        model_id: "2b042".to_string(),
        model_ids: Vec::new(),
        display_name: "MX Master 4".to_string(),
        kind: "MOUSE".to_string(),
        asset_path: format!("v1/devices/{depot}/"),
        files: registry_files(&[
            "core_metadata.json",
            "front_core.png",
            "manifest.json",
            "side_core.png",
        ]),
    };
    assert!(
        resolver
            .load_files(depot, &entry, bare_model().extended_model_id)
            .is_none()
    );
}

/// An unsynced depot directory — no render at all — must still miss, so the
/// metadata relaxation above doesn't turn an empty cache into a broken image.
#[test]
fn depot_without_any_render_still_misses() {
    let root = tempfile::tempdir().expect("create temp dir");
    let depot = "c922";
    let dir = root.path().join(depot);
    std::fs::create_dir_all(&dir).expect("create depot dir");
    std::fs::write(dir.join("manifest.json"), b"{}").expect("write manifest.json");

    let resolver = AssetResolver {
        read_roots: vec![root.path().to_path_buf()],
        write_root: root.path().to_path_buf(),
        has_bundle: false,
        index: None,
        resolved: RefCell::default(),
    };
    let entry = DeviceEntry {
        model_id: "085c".to_string(),
        model_ids: Vec::new(),
        display_name: "C922".to_string(),
        kind: "CAMERA".to_string(),
        asset_path: format!("v1/devices/{depot}/"),
        files: Vec::new(),
    };
    assert!(
        resolver
            .load_files(depot, &entry, bare_model().extended_model_id)
            .is_none()
    );
}

/// The head of a G HUB encrypted asset: a magic, the header length, then a
/// JSON header naming the key. No image decoder reads past it.
fn ghub_encrypted_blob() -> Vec<u8> {
    let mut bytes = b"!\x05! \x82\0\0\0".to_vec();
    bytes.extend_from_slice(br#"{"key-id": "ad3e4085-55be-40ae-8b4a-afeedb479a3d"}"#);
    bytes.extend_from_slice(&[0x34, 0x4d, 0x6d, 0x00, 0x60, 0x28]);
    bytes
}

#[test]
fn renders_are_recognised_by_their_bytes() {
    let root = tempfile::tempdir().expect("create temp dir");
    let write = |name: &str, bytes: &[u8]| {
        let path = root.path().join(name);
        std::fs::write(&path, bytes).expect("write file");
        path
    };
    let png = write("45a9d07d-91e8-47d6-92b3-f3827d951246", &png_header(10, 10));
    let webp = write("front_mihoyo.webp", b"RIFF\x10\0\0\0WEBPVP8 ");
    let blob = write(
        "58ee56b0-5ca6-4e7b-b764-2d1746094b78",
        &ghub_encrypted_blob(),
    );
    assert!(images::is_drawable_image(&png));
    assert!(images::is_drawable_image(&webp));
    assert!(!images::is_drawable_image(&blob));
    assert!(!images::is_drawable_image(&write("empty.png", b"")));
    assert!(!images::is_drawable_image(&root.path().join("missing.png")));
}

/// The head of a WebP file: the `RIFF` header, then the first chunk's `tag`
/// and the start of its `data`. The reader skips both lengths, so they stay
/// zero.
fn webp_header(tag: [u8; 4], data: &[u8]) -> Vec<u8> {
    let mut bytes = b"RIFF\0\0\0\0WEBP".to_vec();
    bytes.extend_from_slice(&tag);
    bytes.extend_from_slice(&[0; 4]);
    bytes.extend_from_slice(data);
    bytes
}

/// An extended-format WebP head, the shape of the catalog's WebP renders: the
/// alpha flag and reserved bits, then the canvas width and height minus one,
/// each 24-bit little-endian.
fn webp_vp8x_header(width: u32, height: u32) -> Vec<u8> {
    let mut data = vec![0x10, 0, 0, 0];
    data.extend_from_slice(&(width - 1).to_le_bytes()[..3]);
    data.extend_from_slice(&(height - 1).to_le_bytes()[..3]);
    webp_header(*b"VP8X", &data)
}

/// #2460: the size behind each render's hotspots, read from the header of
/// either format the catalog ships.
#[test]
fn render_sizes_are_read_from_png_and_webp_headers() {
    let root = tempfile::tempdir().expect("create temp dir");
    let size_of = |bytes: &[u8]| {
        let path = root.path().join("1b909bb1-911c-42b7-bf07-b60be1655de5");
        std::fs::write(&path, bytes).expect("write render");
        images::read_image_dimensions(&path).ok()
    };
    // Lossy: a key-frame tag and the start code, then 640 with the scale bits
    // set, and 480.
    let lossy = [0x30, 0x01, 0x00, 0x9d, 0x01, 0x2a, 0x80, 0x42, 0xe0, 0x01];
    // Lossless: the signature, then 300 and 200 minus one with the alpha bit.
    let mut lossless = vec![0x2f];
    lossless.extend_from_slice(&((300 - 1) | ((200 - 1) << 14) | (1_u32 << 28)).to_le_bytes());

    assert_eq!(size_of(&png_header(1391, 2700)), Some((1391, 2700)));
    assert_eq!(
        size_of(&webp_vp8x_header(1157, 2800)),
        Some((1157, 2800)),
        "the G502 X PLUS ext2 side render"
    );
    assert_eq!(size_of(&webp_header(*b"VP8 ", &lossy)), Some((640, 480)));
    assert_eq!(size_of(&webp_header(*b"VP8L", &lossless)), Some((300, 200)));
}

#[test]
fn a_render_without_a_readable_size_has_none() {
    let root = tempfile::tempdir().expect("create temp dir");
    let size_of = |bytes: &[u8]| {
        let path = root.path().join("render");
        std::fs::write(&path, bytes).expect("write render");
        images::read_image_dimensions(&path).ok()
    };
    let no_start_code = [0x30, 0x01, 0x00, 0, 0, 0, 0x80, 0x02, 0xe0, 0x01];

    assert_eq!(
        size_of(b"RIFF\x10\0\0\0WEBPVP8 "),
        None,
        "a WebP head cut short"
    );
    assert_eq!(size_of(&webp_vp8x_header(1157, 2800)[..28]), None);
    assert_eq!(size_of(&png_header(1391, 2700)[..20]), None);
    assert_eq!(size_of(&webp_header(*b"VP8 ", &no_start_code)), None);
    assert_eq!(
        size_of(&webp_header(*b"VP8L", &[0; 5])),
        None,
        "no lossless signature"
    );
    assert_eq!(size_of(&webp_header(*b"ANIM", &[0; 10])), None);
    assert_eq!(size_of(&ghub_encrypted_blob()), None);
    assert_eq!(size_of(b""), None);
    assert_eq!(
        images::read_image_dimensions(&root.path().join("missing")).ok(),
        None
    );
}

/// The `g502_wireless` depot as the catalog serves it: the black base model
/// in PNG, the purple `ext2` variant as `variant_render` with metadata
/// calibrated for it, everything keyed on the depot name.
fn write_g502_lightspeed_depot(root: &Path, variant_render: &[u8]) -> PathBuf {
    let dir = root.join("g502_wireless");
    std::fs::create_dir_all(&dir).expect("create depot dir");
    std::fs::write(
        dir.join("manifest.json"),
        r#"{"devices":[
            {"modelId":"g502_wireless","resources":[
                {"key":"device_image","src":"front.png"},
                {"key":"device_side","src":"side.png"},
                {"key":"image_metadata","src":"metadata.json"}]},
            {"modelId":"g502_wireless_ext2","resources":[
                {"key":"device_image","src":"58ee56b0-5ca6-4e7b-b764-2d1746094b78"},
                {"key":"device_side","src":"642c5810-f750-48db-99b1-9dc46f750908"},
                {"key":"image_metadata","src":"metadata_ext2.json"}]}
        ]}"#,
    )
    .expect("write manifest");
    for (name, g1_x) in [("metadata.json", 538), ("metadata_ext2.json", 535)] {
        std::fs::write(
            dir.join(name),
            format!(
                r#"{{"images":[
                    {{"key":"device_image","origin":{{"width":1391,"height":2700}},
                     "assignments":[{{"slotId":"g502wireless_g1_m1",
                                     "marker":{{"x":{g1_x},"y":614}}}}]}},
                    {{"key":"device_side","origin":{{"width":936,"height":2700}},
                     "assignments":[{{"slotId":"g502wireless_g4_m1",
                                     "marker":{{"x":580,"y":1800}}}}]}}
                ]}}"#,
            ),
        )
        .expect("write metadata");
    }
    std::fs::write(dir.join("front.png"), png_header(1391, 2700)).expect("write front");
    std::fs::write(dir.join("side.png"), png_header(936, 2700)).expect("write side");
    for name in [
        "58ee56b0-5ca6-4e7b-b764-2d1746094b78",
        "642c5810-f750-48db-99b1-9dc46f750908",
    ] {
        std::fs::write(dir.join(name), variant_render).expect("write variant render");
    }
    dir
}

fn g502_lightspeed_index() -> Index {
    index_of(
        "g502_wireless",
        DeviceEntry {
            model_id: "407f".into(),
            model_ids: vec!["407f".into()],
            display_name: "G502 Lightspeed".into(),
            kind: "MOUSE".into(),
            asset_path: "v1/devices/g502_wireless/".into(),
            files: Vec::new(),
        },
    )
}

fn g502_lightspeed(extended_model_id: u8) -> DeviceModelInfo {
    DeviceModelInfo {
        model_ids: [0x407f, 0xc08d, 0x0000],
        extended_model_id,
        ..bare_model()
    }
}

fn first_front_marker_x(asset: &ResolvedAsset) -> Option<f32> {
    let front = asset.metadata.image("device_image")?;
    front.assignments.first().map(|a| a.marker.x)
}

/// #2375: the purple G502 LIGHTSPEED's renders are encrypted. It drew the blob
/// as its main view, which renders as nothing, beside the black side view and
/// under hotspots calibrated for the purple renders.
#[test]
fn an_encrypted_colour_variant_is_drawn_as_the_base_model() {
    let root = tempfile::tempdir().expect("create temp dir");
    let dir = write_g502_lightspeed_depot(root.path(), &ghub_encrypted_blob());
    let resolver = resolver_over(&[root.path()], Some(g502_lightspeed_index()));

    let asset = resolver
        .resolve(&g502_lightspeed(2), None)
        .expect("the purple G502 LIGHTSPEED resolves");
    assert_eq!(asset.image_path, dir.join("front.png"));
    assert_eq!(asset.hero_image_path, Some(dir.join("front.png")));
    assert_eq!((asset.png_width, asset.png_height), (1391, 2700));
    let side = asset.side_view.as_ref().expect("the side view");
    assert_eq!(side.image_path, dir.join("side.png"));
    assert_eq!(
        first_front_marker_x(&asset),
        Some(538.0),
        "the base model's hotspots"
    );
}

#[test]
fn a_drawable_colour_variant_keeps_its_renders_and_metadata() {
    let root = tempfile::tempdir().expect("create temp dir");
    let dir = write_g502_lightspeed_depot(root.path(), &png_header(1391, 2700));
    let resolver = resolver_over(&[root.path()], Some(g502_lightspeed_index()));

    let asset = resolver
        .resolve(&g502_lightspeed(2), None)
        .expect("the purple G502 LIGHTSPEED resolves");
    assert_eq!(
        asset.image_path,
        dir.join("58ee56b0-5ca6-4e7b-b764-2d1746094b78")
    );
    assert_eq!(first_front_marker_x(&asset), Some(535.0));
}

const G502X_PLUS_EXT2_FRONT: &str = "3253a30b-28e6-4704-85ea-a14a2e5b5df6";
const G502X_PLUS_EXT2_SIDE: &str = "1b909bb1-911c-42b7-bf07-b60be1655de5";

/// A depot whose colour variant ships its renders as WebP and no `side.png`,
/// sized like the G502 X PLUS `ext2` (#2460). Its metadata origins are smaller
/// than the renders, as in the catalog. The catalog keys the variant on the
/// depot name under `images/device/`; this one keys it on the registry model
/// id with flat names, so only the size check decides the side view.
fn write_webp_variant_depot(root: &Path) -> PathBuf {
    let dir = root.join("g502x_plus");
    std::fs::create_dir_all(&dir).expect("create depot dir");
    std::fs::write(
        dir.join("manifest.json"),
        format!(
            r#"{{"devices":[
                {{"modelId":"c095_ext2","resources":[
                    {{"key":"device_image","src":"{G502X_PLUS_EXT2_FRONT}"}},
                    {{"key":"device_side","src":"{G502X_PLUS_EXT2_SIDE}"}}]}}
            ]}}"#,
        ),
    )
    .expect("write manifest");
    std::fs::write(
        dir.join("metadata.json"),
        r#"{"images":[
            {"key":"device_image","origin":{"width":1391,"height":2700},
             "assignments":[{"slotId":"g502x_plus_g1_m1",
                             "marker":{"x":538,"y":614}}]},
            {"key":"device_side","origin":{"width":936,"height":2700},
             "assignments":[{"slotId":"g502x_plus_g4_m1",
                             "marker":{"x":580,"y":1800}}]}
        ]}"#,
    )
    .expect("write metadata");
    std::fs::write(
        dir.join(G502X_PLUS_EXT2_FRONT),
        webp_vp8x_header(1662, 2800),
    )
    .expect("write front render");
    std::fs::write(dir.join(G502X_PLUS_EXT2_SIDE), webp_vp8x_header(1157, 2800))
        .expect("write side render");
    dir
}

/// #2460: a WebP side render got no side view, and a WebP main view took the
/// metadata origin for its size, so its hotspots were scaled wrong.
#[test]
fn a_webp_colour_variant_gets_both_views_at_their_own_size() {
    let root = tempfile::tempdir().expect("create temp dir");
    let dir = write_webp_variant_depot(root.path());
    let index = index_of(
        "g502x_plus",
        DeviceEntry {
            model_id: "c095".into(),
            model_ids: vec!["c095".into(), "4099".into()],
            display_name: "G502 X PLUS".into(),
            kind: "MOUSE".into(),
            asset_path: "v1/devices/g502x_plus/".into(),
            files: Vec::new(),
        },
    );
    let resolver = resolver_over(&[root.path()], Some(index));
    let model = DeviceModelInfo {
        model_ids: [0x4099, 0xc095, 0x0000],
        extended_model_id: 2,
        ..bare_model()
    };

    let asset = resolver
        .resolve(&model, None)
        .expect("the G502 X PLUS ext2 resolves");
    let side = asset.side_view.as_ref().expect("the WebP side view");
    assert_eq!(side.image_path, dir.join(G502X_PLUS_EXT2_SIDE));
    assert_eq!((side.png_width, side.png_height), (1157, 2800));
    assert_eq!(asset.image_path, dir.join(G502X_PLUS_EXT2_FRONT));
    assert_eq!((asset.png_width, asset.png_height), (1662, 2800));
}

#[test]
fn scaled_render_image_preserves_aspect_ratio_and_never_poisons_missing_files() {
    let dir = tempfile::tempdir().expect("tempdir");
    let png_path = dir.path().join("late_arrival.png");

    // 1. Before the file exists on disk, scaled_render_image returns None without
    // poisoning the cache.
    assert!(scaled_render_image(&png_path, 240, 136).is_none());

    // 2. Build a 400x200 RGBA PNG with:
    // - A transparent border (x < 40) carrying poison green RGB [0, 255, 0, 0] so any
    //   non-premultiplied resize bleeds bright green into the silhouette edge.
    // - An opaque red-orange body [240, 20, 40, 255] so BGRA byte-order swapping is
    //   verifiable on every opaque pixel (B=40, G=20, R=240, A=255).
    // - A fine 2px interior legend stroke at x in 200..202 ([180, 20, 40, 255]) so
    //   Lanczos-3 resampling + interior micro-contrast sharpening are verified.
    let mut img = image::RgbaImage::from_pixel(400, 200, image::Rgba([240, 20, 40, 255]));
    for y in 0..200 {
        for x in 0..40 {
            img.put_pixel(x, y, image::Rgba([0, 255, 0, 0]));
        }
        for x in 200..202 {
            img.put_pixel(x, y, image::Rgba([180, 20, 40, 255]));
        }
    }
    img.save(&png_path).expect("save test png");

    // Fits 400x200 (2:1) inside 240x136 -> 240x120 (>= 200x120 so interior sharpening runs).
    let (first_arc, dst_w, dst_h) =
        scaled_render_image(&png_path, 240, 136).expect("scaled image built");
    assert_eq!((dst_w, dst_h), (240, 120));

    let bgra = first_arc.as_bytes(0).expect("frame 0 BGRA bytes");
    let px_at = |x: u32, y: u32| -> [u8; 4] {
        let idx = ((y * dst_w + x) * 4) as usize;
        [bgra[idx], bgra[idx + 1], bgra[idx + 2], bgra[idx + 3]]
    };

    // Counter-proof A (BGRA swap): Opaque body pixel at (100, 60) must be [B=40, G=20, R=240, A=255].
    // Reverting `p.0.swap(0, 2)` yields [240, 20, 40, 255] and fails this assertion.
    assert_eq!(px_at(100, 60), [40, 20, 240, 255]);

    // Counter-proof B (Premultiplied-alpha Lanczos-3): Across the transparent/opaque
    // silhouette transition (x = 20..28, y = 60), no pixel with alpha > 0 may bleed
    // the poison green channel (G=255) from the transparent exterior.
    // Reverting the premultiply pass before `imageops::resize` bleeds G > 80 into x = 23..25.
    for x in 0..dst_w {
        let [_b, g, _r, a] = px_at(x, 60);
        if a > 0 {
            assert!(
                g <= 25,
                "transparent exterior bled green channel G={g} at x={x} (a={a})"
            );
        }
    }

    // Counter-proof C (Lanczos-3 + sharpen_opaque_interior on fine key legends):
    // At the downscaled legend stroke (x = 120, y = 60), Lanczos-3 + interior micro-contrast
    // lowers R below 205 while boosting adjacent shoulder contrast above 240.
    // Replacing FilterType::Lanczos3 with FilterType::Triangle or removing
    // `sharpen_opaque_interior` fails these bounds.
    let [_, _, legend_r, _] = px_at(120, 60);
    let [_, _, shoulder_r, _] = px_at(119, 60);
    assert!(
        legend_r <= 198,
        "expected crisp legend stroke R <= 198, got {legend_r}"
    );
    assert!(
        shoulder_r >= 241,
        "expected micro-contrast shoulder R >= 241, got {shoulder_r}"
    );

    // 3. Subsequent call on an isolated cache returns the cached Arc<RenderImage> pointer.
    let isolated_cache = super::images::ScaledImageCache::new();
    let (cached_first, _, _) = isolated_cache
        .get_or_build(&png_path, 240, 136)
        .expect("isolated first lookup");
    let (cached_second, cached_w, cached_h) = isolated_cache
        .get_or_build(&png_path, 240, 136)
        .expect("isolated second lookup");
    assert_eq!((cached_w, cached_h), (240, 120));
    assert!(Arc::ptr_eq(&cached_first, &cached_second));

    // 4. Clearing the isolated cache evicts the entry so the next lookup rebuilds a fresh Arc.
    isolated_cache.clear();
    let (cached_third, _, _) = isolated_cache
        .get_or_build(&png_path, 240, 136)
        .expect("rebuilt after cache clear");
    assert!(!Arc::ptr_eq(&cached_first, &cached_third));
}

#[test]
fn scaled_image_cache_survives_resolver_creation_and_reuses_decoded_source_across_resizes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let png_path = dir.path().join("resize_reuse.png");
    let img = image::RgbaImage::from_pixel(400, 200, image::Rgba([200, 100, 50, 255]));
    img.save(&png_path).expect("save resize test png");

    // 1. Creating a new AssetResolver between lookups must not evict cached entries
    // in the process-wide cache.
    let (first_global, _, _) =
        scaled_render_image(&png_path, 240, 136).expect("first global lookup");
    let _concurrent_resolver = AssetResolver::new();
    let (second_global, _, _) =
        scaled_render_image(&png_path, 240, 136).expect("second global lookup after resolver");
    assert!(
        Arc::ptr_eq(&first_global, &second_global),
        "AssetResolver::new() must not evict process-wide scaled image cache entries"
    );

    // 2. Resizing the same image to multiple target dimensions (e.g. dragging the
    // Keys view window height) must decode the source image file only once and reuse
    // the cached premultiplied RGBA source for every subsequent size.
    let cache = super::images::ScaledImageCache::new();
    let (_, w1, h1) = cache.get_or_build(&png_path, 200, 120).expect("size 1");
    let (_, w2, h2) = cache.get_or_build(&png_path, 300, 180).expect("size 2");
    let (_, w3, h3) = cache.get_or_build(&png_path, 360, 200).expect("size 3");
    assert_eq!((w1, h1), (200, 100));
    assert_eq!((w2, h2), (300, 150));
    assert_eq!((w3, h3), (360, 180));
    assert_eq!(
        cache.decode_count(&png_path),
        1,
        "changing target size must reuse the cached decoded source instead of decoding again"
    );
}

#[test]
fn clear_rejects_old_worker() {
    let dir = tempfile::tempdir().expect("tempdir");
    let png_path = dir.path().join("worker_race.png");
    let img_v1 = image::RgbaImage::from_pixel(200, 100, image::Rgba([240, 20, 40, 255]));
    img_v1.save(&png_path).expect("save v1 png");

    let cache = super::images::ScaledImageCache::new();

    // 1. Start old worker before cache clear and hold its ticket paused.
    let super::images::RequestStep::Spawn {
        ticket: old_ticket,
        display: initial_display,
    } = cache.begin_request(&png_path, 100, 50)
    else {
        panic!("expected Spawn for cold cache");
    };
    assert!(initial_display.is_none());
    assert!(cache.is_building_with_ticket(&png_path, 100, 50, old_ticket));

    // 2. Clear the cache (Settings -> Assets -> Clear) and start a replacement request.
    cache.clear();
    let super::images::RequestStep::Spawn {
        ticket: replacement_ticket,
        ..
    } = cache.begin_request(&png_path, 100, 50)
    else {
        panic!("expected Spawn for replacement after clear");
    };
    assert_ne!(old_ticket, replacement_ticket);

    // 3. The paused old worker now finishes: it must be rejected, neither publishing
    // its image nor finishing/removing the replacement's Building state.
    assert!(
        cache.run_ticket(&png_path, 100, 50, old_ticket).is_none(),
        "old worker from previous cache generation must be rejected"
    );
    assert!(
        cache.is_building_with_ticket(&png_path, 100, 50, replacement_ticket),
        "old worker must not finish or overwrite the active replacement request"
    );
    assert!(matches!(
        cache.begin_request(&png_path, 100, 50),
        super::images::RequestStep::InFlight { .. }
    ));

    // 4. The replacement worker completes and publishes cleanly.
    let (published_arc, w, h) = cache
        .run_ticket(&png_path, 100, 50, replacement_ticket)
        .expect("replacement worker publishes");
    assert_eq!((w, h), (100, 50));
    let super::images::RequestStep::Ready((ready_arc, _, _)) =
        cache.begin_request(&png_path, 100, 50)
    else {
        panic!("expected Ready after replacement finishes");
    };
    assert!(Arc::ptr_eq(&published_arc, &ready_arc));
}

#[test]
fn refresh_replaces_same_path_artwork() {
    let dir = tempfile::tempdir().expect("tempdir");
    let png_path = dir.path().join("same_path_refresh.png");

    // 1. Write red artwork [R=240, G=20, B=40, A=255] -> BGRA [40, 20, 240, 255].
    let red_img = image::RgbaImage::from_pixel(200, 100, image::Rgba([240, 20, 40, 255]));
    red_img.save(&png_path).expect("save red png");

    let cache = super::images::ScaledImageCache::new();
    let super::images::RequestStep::Spawn { ticket: t1, .. } =
        cache.begin_request(&png_path, 100, 50)
    else {
        panic!("expected initial Spawn");
    };
    let (red_arc, _, _) = cache
        .run_ticket(&png_path, 100, 50, t1)
        .expect("build red image");
    let red_bgra = red_arc.as_bytes(0).expect("red bytes");
    assert_eq!(&red_bgra[0..4], &[40, 20, 240, 255]);

    // Confirm request path returns Ready while file is unchanged.
    assert!(matches!(
        cache.begin_request(&png_path, 100, 50),
        super::images::RequestStep::Ready(_)
    ));

    // 2. Settings -> Assets -> Refresh downloads new blue artwork [R=40, G=20, B=240, A=255]
    // to the exact same path -> BGRA [240, 20, 40, 255] and notifies the cache on sync completion.
    let blue_img = image::RgbaImage::from_pixel(200, 100, image::Rgba([40, 20, 240, 255]));
    blue_img.save(&png_path).expect("overwrite with blue png");
    cache.mark_for_refresh();

    // 3. Requesting the already-cached (100, 50) size through the request path returns
    // the old texture as non-blocking fallback and spawns a background refresh ticket.
    let super::images::RequestStep::Spawn {
        ticket: t2,
        display: fallback,
    } = cache.begin_request(&png_path, 100, 50)
    else {
        panic!("expected Spawn when same-path artwork changes on disk");
    };
    let (fb_arc, _, _) = fallback.expect("previous texture provided as non-blocking fallback");
    assert!(Arc::ptr_eq(&fb_arc, &red_arc));

    let (blue_arc, _, _) = cache
        .run_ticket(&png_path, 100, 50, t2)
        .expect("build refreshed blue image");
    assert!(!Arc::ptr_eq(&red_arc, &blue_arc));

    let super::images::RequestStep::Ready((ready_blue, _, _)) =
        cache.begin_request(&png_path, 100, 50)
    else {
        panic!("expected Ready after refresh ticket completes");
    };
    let blue_bgra = ready_blue.as_bytes(0).expect("blue bytes");
    assert_eq!(&blue_bgra[0..4], &[240, 20, 40, 255]);
}

#[test]
fn fallback_cache_respects_capacity() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cache = super::images::ScaledImageCache::new();
    let total = super::images::MAX_FALLBACK_ENTRIES + 6;
    let mut paths = Vec::with_capacity(total);

    for idx in 0..total {
        let p = dir.path().join(format!("dev_{idx}.png"));
        let color = u8::try_from(idx % 250).unwrap_or(0);
        let img = image::RgbaImage::from_pixel(64, 64, image::Rgba([color, 100, 200, 255]));
        img.save(&p).expect("save fallback test png");
        let _ = cache.get_or_build(&p, 32, 32).expect("build entry");
        paths.push(p);
    }

    assert_eq!(cache.fallback_count(), super::images::MAX_FALLBACK_ENTRIES);
    for evicted in &paths[..6] {
        assert!(
            !cache.has_fallback_for(evicted),
            "expected oldest fallback entry {} to be evicted",
            evicted.display()
        );
    }
    for retained in &paths[6..] {
        assert!(
            cache.has_fallback_for(retained),
            "expected recent fallback entry {} to be retained",
            retained.display()
        );
    }
}

#[test]
#[expect(
    clippy::cast_precision_loss,
    reason = "test stage dimensions fit cleanly in f32"
)]
fn wide_card_stage_fits_keyboard_image_and_glow_to_identical_bounds() {
    // At GALLERY_CARD_MAX_W (25.3125 rem = 405 px) minus 32 px horizontal padding,
    // the card photo stage is 373 x 196 px. A wide keyboard (1376x613) must fill the
    // full 373 px stage width so `ScaledImage::fill_stage` and `glow_canvas` share
    // identical bounds instead of clamping the image at 240 px.
    let stage = gpui::Bounds {
        origin: gpui::point(gpui::px(16.0), gpui::px(16.0)),
        size: gpui::size(gpui::px(373.0), gpui::px(crate::ui::theme::GALLERY_PHOTO_H)),
    };
    let keyboard_aspect = 1376.0_f32 / 613.0_f32;
    let glow_fit = contain_fit_bounds(stage, keyboard_aspect);

    let dir = tempfile::tempdir().expect("tempdir");
    let kbd_path = dir.path().join("wide_kbd.png");
    let img = image::RgbaImage::from_pixel(1376, 613, image::Rgba([220, 220, 220, 255]));
    img.save(&kbd_path).expect("save wide keyboard png");

    let (_, dst_w, dst_h) = scaled_render_image(&kbd_path, 373, 196).expect("scaled wide kbd");
    let image_aspect = (dst_w as f32) / (dst_h as f32);
    let image_fit = contain_fit_bounds(stage, image_aspect);

    assert_eq!(f32::from(image_fit.size.width), 373.0);
    assert!(
        f32::from(image_fit.size.width) > 240.0,
        "wide card keyboard image must not be clamped to 240px"
    );
    assert!((f32::from(image_fit.origin.x) - f32::from(glow_fit.origin.x)).abs() < 0.5);
    assert!((f32::from(image_fit.origin.y) - f32::from(glow_fit.origin.y)).abs() < 0.5);
    assert!((f32::from(image_fit.size.width) - f32::from(glow_fit.size.width)).abs() < 1.0);
    assert!((f32::from(image_fit.size.height) - f32::from(glow_fit.size.height)).abs() < 1.0);
}

#[test]
fn ready_image_requests_do_not_read_source() {
    let dir = tempfile::tempdir().expect("tempdir");
    let png_path = dir.path().join("no_ui_read.png");
    let img = image::RgbaImage::from_pixel(200, 100, image::Rgba([80, 160, 240, 255]));
    img.save(&png_path).expect("save test png");

    let cache = super::images::ScaledImageCache::new();
    assert_eq!(cache.source_read_count(), 0);

    // 1. Cold `begin_request` on the UI thread must not read the source file;
    // only the background `run_ticket` worker reads and hashes the file.
    let super::images::RequestStep::Spawn { ticket, .. } = cache.begin_request(&png_path, 100, 50)
    else {
        panic!("expected Spawn on cold cache");
    };
    assert_eq!(
        cache.source_read_count(),
        0,
        "UI-thread begin_request must not read the source file"
    );

    let (built_arc, _, _) = cache
        .run_ticket(&png_path, 100, 50, ticket)
        .expect("background worker builds texture");
    assert_eq!(cache.source_read_count(), 1);
    assert_eq!(cache.decode_count(&png_path), 1);

    // 2. Even if the source file is removed on disk, repeated `Ready` cache hits
    // serve the cached texture directly from memory with zero file reads.
    std::fs::remove_file(&png_path).expect("remove source file after texture is cached");
    for _ in 0..8 {
        let super::images::RequestStep::Ready((hit_arc, w, h)) =
            cache.begin_request(&png_path, 100, 50)
        else {
            panic!("expected Ready cache hit without touching disk");
        };
        assert_eq!((w, h), (100, 50));
        assert!(Arc::ptr_eq(&built_arc, &hit_arc));
    }
    assert_eq!(
        cache.source_read_count(),
        1,
        "repeated Ready requests must not re-read or hash the source file"
    );
    assert_eq!(cache.decode_count(&png_path), 1);
}
