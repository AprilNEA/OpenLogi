use super::images::{contain_fit_bounds, scaled_render_image};
use super::*;
use openlogi_assets::DeviceEntry;
use openlogi_core::device::{DeviceTransports, UnitId};
use std::collections::BTreeMap;

/// The bundle comes first when there are two roots, as in production.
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
    let mut devices = BTreeMap::new();
    devices.insert(depot.to_string(), entry);
    Index {
        schema_version: 1,
        devices,
    }
}

/// The 3S depot lists both bolt pids Logi ships for it (`b043` via a Bolt
/// receiver, `b034` over BTLE).
fn mx_master_3s_index() -> Index {
    index_of(
        "mx_master_3s",
        mx_master_3s_entry(vec!["2b043".into(), "2b034".into()]),
    )
}

/// Generated before `modelIds` existed: only the primary pid `2b043` is listed,
/// so the BTLE pid `b034` matches nothing.
fn legacy_mx_master_3s_index() -> Index {
    index_of("mx_master_3s", mx_master_3s_entry(Vec::new()))
}

/// The strict `{ext}{pid}` key (`1b034`) matches no registry entry — the depot
/// lists `2b034`/`2b043` (ext 2) — so the suffix `b034` is what bridges it.
fn btle_3s_model() -> DeviceModelInfo {
    DeviceModelInfo {
        entity_count: 0,
        serial_number: None,
        unit_id: UnitId::UNKNOWN,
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
    let index = mx_master_3s_index();
    let hit = resolve_in_index(&index, &btle_3s_model(), None);
    assert_eq!(hit.map(|(depot, _)| depot), Some("mx_master_3s"));
}

#[test]
fn legacy_index_misses_btle_3s_by_pid() {
    let index = legacy_mx_master_3s_index();
    assert!(resolve_in_index(&index, &btle_3s_model(), None).is_none());
}

#[test]
fn codename_bridges_btle_3s_on_legacy_index() {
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

/// As the live catalog lists them: the LIGHTSYNC under `aafd`, the older
/// Prodigy under `c084` with the G102's name.
fn g203_index() -> Index {
    catalog_index([
        (
            "g203_lightsync",
            catalog_entry("aafd", "G203 Lightsync", "MOUSE"),
        ),
        ("g203", catalog_entry("c084", "G102", "MOUSE")),
    ])
}

/// As its live inventory reports it:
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

#[test]
fn depots_that_share_every_model_id_are_told_apart_by_firmware_name() {
    // The live catalog lists the European `g913` and the US `g915` under the
    // same ids and `displayName`, and their renders show different layouts.
    let entry = || DeviceEntry {
        model_ids: vec!["407c".into(), "aae3".into(), "b354".into(), "c33e".into()],
        ..catalog_entry("c33e", "G915", "KEYBOARD")
    };
    let index = catalog_index([("g913", entry()), ("g915", entry())]);
    let model = DeviceModelInfo {
        model_ids: [0xb354, 0x407c, 0xc33e],
        extended_model_id: 2,
        ..bare_model()
    };
    for (codename, expected) in [
        (Some("G915 WIRELESS RGB MECHANICAL GAMING KEYBOARD"), "g915"),
        (Some("G913 WIRELESS RGB MECHANICAL GAMING KEYBOARD"), "g913"),
        (Some("Wireless Keyboard"), "g913"),
        (None, "g913"),
    ] {
        let hit = resolve_in_index(&index, &model, codename);
        assert_eq!(
            hit.map(|(depot, _)| depot),
            Some(expected),
            "codename={codename:?}"
        );
    }
}

fn bare_model() -> DeviceModelInfo {
    DeviceModelInfo {
        entity_count: 0,
        serial_number: None,
        unit_id: UnitId::UNKNOWN,
        transports: DeviceTransports::default(),
        model_ids: [0; 3],
        extended_model_id: 0,
    }
}

/// The hashes and sizes are irrelevant to resolution, which only asks which
/// names the depot publishes.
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

/// Only the signature and the `IHDR` width/height — all `read_image_dimensions`
/// reads of a PNG.
fn png_header(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    bytes.extend_from_slice(&13u32.to_be_bytes());
    bytes.extend_from_slice(b"IHDR");
    bytes.extend_from_slice(&width.to_be_bytes());
    bytes.extend_from_slice(&height.to_be_bytes());
    bytes
}

/// `metadata.json` + `front.png`, no `*_core` names, no manifest: this is what
/// makes the MX Vertical and the older mice render.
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
    assert_eq!(asset.image_size, ImageSize::new(100, 200));
    assert_eq!(asset.metadata.assignments().count(), 1);
}

/// The Lift keys its metadata `core_metadata_left` / `core_metadata_right` and
/// names the right one in the manifest's `image_metadata`. Resolving by
/// well-known name alone skipped the depot outright and rendered the generic
/// silhouette.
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
    assert_eq!(asset.image_size, ImageSize::new(860, 1256));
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
    assert_eq!(asset.image_size, ImageSize::new(396, 396));
}

/// G HUB's own depots key their manifest by the depot name, not the model ID
/// the index lists (the Yeti's `yeti_classic` for model `0ab7`), and ship a
/// capitalised `Front.png`. The render the depot sync fetched must resolve.
#[test]
fn resolves_a_standalone_render_the_manifest_keys_by_depot_name() {
    let root = tempfile::tempdir().expect("create temp dir");
    let depot = root.path().join("yeti_classic");
    std::fs::create_dir_all(&depot).expect("create depot dir");
    std::fs::write(
        depot.join("manifest.json"),
        r#"{"devices":[{"modelId":"yeti_classic","resources":[{"key":"device_image","src":"Front.png"}]}],"resources":[]}"#,
    )
    .expect("write manifest");
    std::fs::write(depot.join("Front.png"), png_header(350, 350)).expect("write front");

    let index = index_of(
        "yeti_classic",
        DeviceEntry {
            model_id: "0ab7".into(),
            model_ids: vec!["0ab7".into()],
            display_name: "Yeti".into(),
            kind: "MICROPHONE".into(),
            asset_path: "v1/devices/yeti_classic/".into(),
            files: vec![],
        },
    );
    let resolver = resolver_over(&[root.path()], Some(index));

    let asset = resolver
        .resolve_registry_model("0ab7")
        .expect("the depot-keyed render should resolve");
    assert_eq!(asset.display_name, "Yeti");
    assert_eq!(asset.kind, Some(DeviceKind::Microphone));
    assert_eq!(asset.image_path, depot.join("Front.png"));
}

/// One depot that lists two models and maps each to its own render, neither of
/// them a baseline `front*.png`: the registry index and the files it hashes.
fn two_model_depot() -> (serde_json::Value, [(&'static str, Vec<u8>); 3]) {
    let files = [
        (
            "manifest.json",
            br#"{"devices":[
                {"modelId":"c903","resources":[{"key":"device_image","src":"black.png"}]},
                {"modelId":"c904","resources":[{"key":"device_image","src":"white.png"}]}
            ]}"#
            .to_vec(),
        ),
        ("black.png", png_header(120, 240)),
        ("white.png", png_header(130, 260)),
    ];
    let listed: Vec<_> = files
        .iter()
        .map(|(name, bytes)| {
            serde_json::json!({
                "name": name,
                "sha256": openlogi_assets::sha256_hex(bytes),
                "bytes": bytes.len(),
            })
        })
        .collect();
    let index = serde_json::json!({
        "schema_version": 1,
        "devices": {
            "litra_beam_lx": {
                "modelId": "c903",
                "modelIds": ["c903", "c904"],
                "displayName": "Litra Beam LX",
                "type": "ILLUMINATION_LIGHT",
                "asset_path": "v1/devices/litra_beam_lx/",
                "files": listed,
            },
        },
    });
    (index, files)
}

#[test]
fn each_standalone_model_of_a_shared_depot_resolves_its_own_render() {
    let root = tempfile::tempdir().expect("create temp dir");
    let depot = root.path().join("litra_beam_lx");
    std::fs::create_dir_all(&depot).expect("create depot dir");
    let (index, files) = two_model_depot();
    for (name, bytes) in files {
        std::fs::write(depot.join(name), bytes).expect("write depot file");
    }
    let index = serde_json::from_value(index).expect("parse index");
    let resolver = resolver_over(&[root.path()], Some(index));

    let [secondary, primary] = ["c904", "c903"].map(|model_id| {
        resolver
            .resolve_registry_model(model_id)
            .expect("each listed model should resolve")
            .image_path
    });

    assert_eq!(secondary, depot.join("white.png"));
    assert_eq!(primary, depot.join("black.png"));
}

/// Starts with no cache, so the render on screen is the one the sync chose.
/// Runs in a child process because the sync writes to the per-user cache root,
/// which only the environment can move.
#[test]
fn an_empty_cache_downloads_only_the_requested_standalone_models_render() {
    const TEST: &str = "services::assets::tests::an_empty_cache_downloads_only_the_requested_standalone_models_render";
    const CHILD: &str = "OPENLOGI_EMPTY_ASSET_CACHE_TEST";
    if std::env::var_os(CHILD).is_none() {
        let data = tempfile::tempdir().expect("isolated data home");
        let output = std::process::Command::new(std::env::current_exe().expect("test executable"))
            .args(["--exact", TEST, "--nocapture"])
            .env(CHILD, "1")
            .env("XDG_DATA_HOME", data.path())
            .env_remove(openlogi_core::env::FORCE_DEPOT)
            .output()
            .expect("run the isolated sync");
        let stdout = String::from_utf8_lossy(&output.stdout);
        // `--exact` with a stale name runs nothing and still succeeds.
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let (index, files) = two_model_depot();
    let mut served = HashMap::from([("/index.json".to_owned(), index.to_string().into_bytes())]);
    served.extend(files.map(|(name, bytes)| (format!("/v1/devices/litra_beam_lx/{name}"), bytes)));
    let (base, requests) = serve(served);

    let registry = sync::load_registry(Some(openlogi_assets::AssetSource::Override(base)))
        .expect("load index");
    let target = sync::AssetTarget::Standalone {
        registry_model_id: "c904".into(),
    };
    sync::sync_target(&registry, &target).expect("sync the requested model");
    let asset = AssetResolver::new().resolve_registry_model("c904");

    assert_eq!(
        requests.try_iter().collect::<Vec<_>>(),
        [
            "/index.json",
            "/v1/devices/litra_beam_lx/manifest.json",
            "/v1/devices/litra_beam_lx/white.png",
        ]
    );
    assert_eq!(
        asset.map(|asset| asset.image_path),
        Some(user_cache_root().join("litra_beam_lx").join("white.png"))
    );
}

/// Serve `files` by URL path on a loopback port until the process exits.
/// Returns the base URL and every path requested, in order.
fn serve(files: HashMap<String, Vec<u8>>) -> (String, std::sync::mpsc::Receiver<String>) {
    use std::io::{BufRead as _, BufReader, Write as _};

    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let base = format!("http://{}", listener.local_addr().expect("local address"));
    let (requested, requests) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.expect("accept");
            let head: Vec<String> = BufReader::new(&stream)
                .lines()
                .map(|line| line.expect("read request"))
                .take_while(|line| !line.is_empty())
                .collect();
            let path = head[0].split(' ').nth(1).expect("request path").to_owned();
            let (status, body) = files
                .get(&path)
                .map_or(("404 Not Found", &[][..]), |body| ("200 OK", body));
            requested.send(path).expect("record request");
            write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .and_then(|()| stream.write_all(body))
            .expect("write response");
        }
    });
    (base, requests)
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
        devices: BTreeMap::from([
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

    // Resolves via pro_keyboard_ext1.
    let asset = resolver
        .load_files(depot, &entry, bare_model().extended_model_id)
        .expect("pro keyboard base variant should resolve");
    assert_eq!(
        asset.image_path.file_name().expect("filename"),
        "front_mx.png"
    );

    // Resolves via the pro_keyboard stem + _ext7.
    let mut kda_model = bare_model();
    kda_model.extended_model_id = 7;
    let kda_asset = resolver
        .load_files(depot, &entry, kda_model.extended_model_id)
        .expect("pro keyboard KDA variant should resolve");
    assert_eq!(
        kda_asset.image_path.file_name().expect("filename"),
        "front_kda.png"
    );

    // The registry knows ext 9, the manifest does not, and the depot ships no
    // `front.png` to fall back to.
    let unlisted = resolver
        .load_files(depot, &entry, 9)
        .expect("a variant the manifest leaves out should draw the base model");
    assert_eq!(
        unlisted.image_path.file_name().expect("filename"),
        "front_mx.png"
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
    assert_eq!(asset.image_size, ImageSize::new(10, 10));
    assert_eq!(
        asset.image_path,
        roots[0].path().join("litra_glow/front.png")
    );
}

/// Matches the config.toml quoted in issue #1332: `model_ids = [0xb02a, 0, 0]`,
/// `extended_model_id = 8`.
fn m650_plain_model() -> DeviceModelInfo {
    DeviceModelInfo {
        entity_count: 0,
        serial_number: None,
        unit_id: UnitId::UNKNOWN,
        transports: DeviceTransports {
            btle: true,
            ..Default::default()
        },
        model_ids: [0xb02a, 0, 0],
        extended_model_id: 8,
    }
}

/// The catalog's single entry for `2b02a`: its one `displayName` covers every
/// extended-model-id variant.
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

    // Neither a cache hit nor a previous device may decide the next device's
    // display name.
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

/// As issue #2402's live inventory reports it:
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
        assert_eq!(asset.image_size, ImageSize::new(300, 100));
        let canvas = asset.metadata.origin().expect("G512 metadata");
        assert_eq!((canvas.width, canvas.height), (300., 100.));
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

/// One render of its own width per `(ext, width)` colour variant.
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

/// Deleting the depot between two resolves is the proof: the second answer can
/// only come from memory.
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

/// A depot that is not on disk yet is downloaded in the background, and partial
/// writes can land before the download that replaces the resolver settles; the
/// next resolve has to see them.
#[test]
fn a_depot_that_lands_after_a_miss_is_found_by_the_same_resolver() {
    let root = tempfile::tempdir().expect("create temp dir");
    let resolver = resolver_over(&[root.path()], Some(mx_master_3s_index()));
    assert_eq!(resolver.resolve(&mx_master_3s(2), None), None);

    write_variant_depot(root.path(), &[(2, 100)]);

    assert!(resolver.resolve(&mx_master_3s(2), None).is_some());
}

#[test]
fn colour_variants_of_one_depot_are_remembered_apart() {
    let root = tempfile::tempdir().expect("create temp dir");
    let dir = write_variant_depot(root.path(), &[(2, 100), (12, 200)]);
    let resolver = resolver_over(&[root.path()], Some(mx_master_3s_index()));

    let graphite = resolver
        .resolve(&mx_master_3s(2), None)
        .expect("graphite resolves");
    let pale_grey = resolver
        .resolve(&mx_master_3s(12), None)
        .expect("pale grey resolves");

    assert_eq!(graphite.image_path, dir.join("side_ext_2.png"));
    assert_eq!(pale_grey.image_path, dir.join("side_ext_12.png"));
    assert_eq!(graphite.image_size.unwrap().width(), 100);
    assert_eq!(pale_grey.image_size.unwrap().width(), 200);
}

/// The C922 / StreamCam family ships `front.png` and a manifest but none of the
/// hotspot metadata files — its `image_metadata` is a per-PID
/// `metadata_<pid>.json` nobody reads. The render alone must resolve, or every
/// webcam falls back to the gallery glyph.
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
    assert_eq!(asset.image_size, ImageSize::new(300, 150));
    assert_eq!(asset.kind, Some(DeviceKind::Camera));
    assert_eq!(asset.metadata.assignments().count(), 0);
}

/// This root is a stale or half-synced cache, not a metadata-free device.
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

/// The metadata relaxation above must not turn an empty cache into a broken
/// image.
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

/// The reader skips both lengths, so they stay zero.
fn webp_header(tag: [u8; 4], data: &[u8]) -> Vec<u8> {
    let mut bytes = b"RIFF\0\0\0\0WEBP".to_vec();
    bytes.extend_from_slice(&tag);
    bytes.extend_from_slice(&[0; 4]);
    bytes.extend_from_slice(data);
    bytes
}

/// The shape of the catalog's WebP renders, with the alpha flag set.
fn webp_vp8x_header(width: u32, height: u32) -> Vec<u8> {
    let mut data = vec![0x10, 0, 0, 0];
    data.extend_from_slice(&(width - 1).to_le_bytes()[..3]);
    data.extend_from_slice(&(height - 1).to_le_bytes()[..3]);
    webp_header(*b"VP8X", &data)
}

/// #2460: the size behind each render's hotspots.
#[test]
fn render_sizes_are_read_from_png_and_webp_headers() {
    let root = tempfile::tempdir().expect("create temp dir");
    let size_of = |bytes: &[u8]| {
        let path = root.path().join("1b909bb1-911c-42b7-bf07-b60be1655de5");
        std::fs::write(&path, bytes).expect("write render");
        images::read_image_dimensions(&path)
            .ok()
            .map(|size| (size.width(), size.height()))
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
        images::read_image_dimensions(&path)
            .ok()
            .map(|size| (size.width(), size.height()))
    };
    let no_start_code = [0x30, 0x01, 0x00, 0, 0, 0, 0x80, 0x02, 0xe0, 0x01];

    assert_eq!(
        size_of(b"RIFF\x10\0\0\0WEBPVP8 "),
        None,
        "a WebP head cut short"
    );
    assert_eq!(size_of(&webp_vp8x_header(1157, 2800)[..28]), None);
    assert_eq!(size_of(&png_header(1391, 2700)[..20]), None);
    assert_eq!(size_of(&png_header(0, 2700)), None);
    assert_eq!(size_of(&png_header(1391, 0)), None);
    assert_eq!(
        size_of(&webp_header(
            *b"VP8 ",
            &[0x30, 0x01, 0x00, 0x9d, 0x01, 0x2a, 0, 0, 0xe0, 0x01]
        )),
        None
    );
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

/// As the catalog serves it: the black base model in PNG, the purple `ext2`
/// variant as `variant_render` with metadata calibrated for it, everything
/// keyed on the depot name.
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
    assert_eq!(asset.image_size, ImageSize::new(1391, 2700));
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
    assert_eq!(
        asset
            .side_view
            .as_ref()
            .expect("the variant side view")
            .image_path,
        dir.join("642c5810-f750-48db-99b1-9dc46f750908"),
        "a drawable depot-keyed variant must not use the base side view"
    );
}

const G502X_PLUS_EXT2_FRONT: &str = "3253a30b-28e6-4704-85ea-a14a2e5b5df6";
const G502X_PLUS_EXT2_SIDE: &str = "1b909bb1-911c-42b7-bf07-b60be1655de5";

/// Sized like the G502 X PLUS `ext2` (#2460). Its metadata origins are smaller
/// than the renders, as in the catalog. The catalog keys the variant on the
/// depot name under `images/device/`; this one keys it on the registry model id
/// with flat names, so only the size check decides the side view.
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
    assert_eq!(side.image_size, ImageSize::new(1157, 2800).unwrap());
    assert_eq!(asset.image_path, dir.join(G502X_PLUS_EXT2_FRONT));
    assert_eq!(asset.image_size, ImageSize::new(1662, 2800));
}

#[test]
fn scaled_render_image_preserves_aspect_ratio_and_never_poisons_missing_files() {
    let dir = tempfile::tempdir().expect("tempdir");
    let png_path = dir.path().join("late_arrival.png");

    assert!(scaled_render_image(&png_path, ImageSize::new(240, 136).unwrap()).is_none());

    // - A transparent border carrying poison green RGB, so any non-premultiplied
    //   resize bleeds bright green into the silhouette edge.
    // - An opaque red-orange body, so BGRA byte-order swapping is verifiable on
    //   every opaque pixel.
    // - A fine 2px interior legend stroke, so Lanczos-3 resampling + interior
    //   micro-contrast sharpening are verified.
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

    // 240x120 is >= 200x120, so interior sharpening runs.
    let (first_arc, size) = scaled_render_image(&png_path, ImageSize::new(240, 136).unwrap())
        .expect("scaled image built");
    assert_eq!(Some(size), ImageSize::new(240, 120));
    let dst_w = size.width();

    let bgra = first_arc.as_bytes(0).expect("frame 0 BGRA bytes");
    let px_at = |x: u32, y: u32| -> [u8; 4] {
        let idx = ((y * dst_w + x) * 4) as usize;
        [bgra[idx], bgra[idx + 1], bgra[idx + 2], bgra[idx + 3]]
    };

    // Reverting `p.0.swap(0, 2)` yields [240, 20, 40, 255] and fails this
    // assertion.
    assert_eq!(px_at(100, 60), [40, 20, 240, 255]);

    // Reverting the premultiply pass before `imageops::resize` bleeds G > 80 into
    // x = 23..25.
    for x in 0..dst_w {
        let [_b, g, _r, a] = px_at(x, 60);
        if a > 0 {
            assert!(
                g <= 25,
                "transparent exterior bled green channel G={g} at x={x} (a={a})"
            );
        }
    }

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

    let isolated_cache = super::images::ScaledImageCache::new();
    let (cached_first, _) = isolated_cache
        .get_or_build(&png_path, ImageSize::new(240, 136).unwrap())
        .expect("isolated first lookup");
    let (cached_second, cached_size) = isolated_cache
        .get_or_build(&png_path, ImageSize::new(240, 136).unwrap())
        .expect("isolated second lookup");
    assert_eq!(Some(cached_size), ImageSize::new(240, 120));
    assert!(Arc::ptr_eq(&cached_first, &cached_second));

    isolated_cache.clear();
    let (cached_third, _) = isolated_cache
        .get_or_build(&png_path, ImageSize::new(240, 136).unwrap())
        .expect("rebuilt after cache clear");
    assert!(!Arc::ptr_eq(&cached_first, &cached_third));
}

#[test]
fn scaled_image_cache_survives_resolver_creation_and_reuses_decoded_source_across_resizes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let png_path = dir.path().join("resize_reuse.png");
    let img = image::RgbaImage::from_pixel(400, 200, image::Rgba([200, 100, 50, 255]));
    img.save(&png_path).expect("save resize test png");

    let (first_global, _) = scaled_render_image(&png_path, ImageSize::new(240, 136).unwrap())
        .expect("first global lookup");
    let _concurrent_resolver = AssetResolver::new();
    let (second_global, _) = scaled_render_image(&png_path, ImageSize::new(240, 136).unwrap())
        .expect("second global lookup after resolver");
    assert!(
        Arc::ptr_eq(&first_global, &second_global),
        "AssetResolver::new() must not evict process-wide scaled image cache entries"
    );

    // Dragging the Keys view window height resizes one image to many target sizes.
    let cache = super::images::ScaledImageCache::new();
    let (_, size1) = cache
        .get_or_build(&png_path, ImageSize::new(200, 120).unwrap())
        .expect("size 1");
    let (_, size2) = cache
        .get_or_build(&png_path, ImageSize::new(300, 180).unwrap())
        .expect("size 2");
    let (_, size3) = cache
        .get_or_build(&png_path, ImageSize::new(360, 200).unwrap())
        .expect("size 3");
    assert_eq!(Some(size1), ImageSize::new(200, 100));
    assert_eq!(Some(size2), ImageSize::new(300, 150));
    assert_eq!(Some(size3), ImageSize::new(360, 180));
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

    let super::images::RequestStep::Spawn {
        ticket: old_ticket,
        display: initial_display,
    } = cache.begin_request(&png_path, ImageSize::new(100, 50).unwrap())
    else {
        panic!("expected Spawn for cold cache");
    };
    assert!(initial_display.is_none());
    assert!(cache.is_building_with_ticket(&png_path, ImageSize::new(100, 50).unwrap(), old_ticket));

    cache.clear();
    let super::images::RequestStep::Spawn {
        ticket: replacement_ticket,
        ..
    } = cache.begin_request(&png_path, ImageSize::new(100, 50).unwrap())
    else {
        panic!("expected Spawn for replacement after clear");
    };
    assert_ne!(old_ticket, replacement_ticket);

    assert!(
        cache
            .run_ticket(&png_path, ImageSize::new(100, 50).unwrap(), old_ticket)
            .image
            .is_none(),
        "old worker from previous cache generation must be rejected"
    );
    assert!(
        cache.is_building_with_ticket(
            &png_path,
            ImageSize::new(100, 50).unwrap(),
            replacement_ticket
        ),
        "old worker must not finish or overwrite the active replacement request"
    );
    assert!(matches!(
        cache.begin_request(&png_path, ImageSize::new(100, 50).unwrap()),
        super::images::RequestStep::InFlight { .. }
    ));

    let (published_arc, size) = cache
        .run_ticket(
            &png_path,
            ImageSize::new(100, 50).unwrap(),
            replacement_ticket,
        )
        .image
        .expect("replacement worker publishes");
    assert_eq!(Some(size), ImageSize::new(100, 50));
    let super::images::RequestStep::Ready((ready_arc, _)) =
        cache.begin_request(&png_path, ImageSize::new(100, 50).unwrap())
    else {
        panic!("expected Ready after replacement finishes");
    };
    assert!(Arc::ptr_eq(&published_arc, &ready_arc));
}

#[test]
fn a_download_during_an_image_build_still_publishes_and_rechecks() {
    use super::images::{RequestStep, ScaledImageCache};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pending.png");
    image::RgbaImage::from_pixel(20, 10, image::Rgba([240, 20, 40, 255]))
        .save(&path)
        .unwrap();
    let cache = ScaledImageCache::new();
    let bounds = ImageSize::new(10, 5).unwrap();
    let RequestStep::Spawn { ticket, .. } = cache.begin_request(&path, bounds) else {
        panic!("cold image must build");
    };
    cache.mark_for_refresh();
    let (image, _) = cache
        .run_ticket(&path, bounds, ticket)
        .image
        .expect("the pending build must publish so its completion repaints");
    assert_eq!(&image.as_bytes(0).unwrap()[..4], &[40, 20, 240, 255]);
    let RequestStep::Spawn { ticket, display } = cache.begin_request(&path, bounds) else {
        panic!("the next frame must recheck a download that overtook the build");
    };
    assert!(
        display.is_some(),
        "keep the published texture during recheck"
    );
    cache.run_ticket(&path, bounds, ticket).image.unwrap();
    assert!(matches!(
        cache.begin_request(&path, bounds),
        RequestStep::Ready(_)
    ));
}

#[test]
fn an_invalidated_failed_image_build_repaints_once_without_a_retry_loop() {
    use super::images::{RequestStep, ScaledImageCache};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("not-yet-downloaded.png");
    let cache = ScaledImageCache::new();
    let bounds = ImageSize::new(10, 5).unwrap();
    for invalidated in [true, false] {
        let RequestStep::Spawn { ticket, .. } = cache.begin_request(&path, bounds) else {
            panic!("missing source starts a build");
        };
        if invalidated {
            cache.mark_for_refresh();
        }
        let result = cache.run_ticket(&path, bounds, ticket);
        assert!(result.image.is_none());
        assert_eq!(result.recheck, invalidated);
    }
}

#[test]
fn refresh_replaces_same_path_artwork() {
    let dir = tempfile::tempdir().expect("tempdir");
    let png_path = dir.path().join("same_path_refresh.png");

    let red_img = image::RgbaImage::from_pixel(200, 100, image::Rgba([240, 20, 40, 255]));
    red_img.save(&png_path).expect("save red png");

    let cache = super::images::ScaledImageCache::new();
    let super::images::RequestStep::Spawn { ticket: t1, .. } =
        cache.begin_request(&png_path, ImageSize::new(100, 50).unwrap())
    else {
        panic!("expected initial Spawn");
    };
    let (red_arc, _) = cache
        .run_ticket(&png_path, ImageSize::new(100, 50).unwrap(), t1)
        .image
        .expect("build red image");
    let red_bgra = red_arc.as_bytes(0).expect("red bytes");
    assert_eq!(&red_bgra[0..4], &[40, 20, 240, 255]);

    assert!(matches!(
        cache.begin_request(&png_path, ImageSize::new(100, 50).unwrap()),
        super::images::RequestStep::Ready(_)
    ));

    // Settings -> Assets -> Refresh downloads new artwork to the exact same path.
    let blue_img = image::RgbaImage::from_pixel(200, 100, image::Rgba([40, 20, 240, 255]));
    blue_img.save(&png_path).expect("overwrite with blue png");
    cache.mark_for_refresh();

    let super::images::RequestStep::Spawn {
        ticket: t2,
        display: fallback,
    } = cache.begin_request(&png_path, ImageSize::new(100, 50).unwrap())
    else {
        panic!("expected Spawn when same-path artwork changes on disk");
    };
    let (fb_arc, _) = fallback.expect("previous texture provided as non-blocking fallback");
    assert!(Arc::ptr_eq(&fb_arc, &red_arc));

    let (blue_arc, _) = cache
        .run_ticket(&png_path, ImageSize::new(100, 50).unwrap(), t2)
        .image
        .expect("build refreshed blue image");
    assert!(!Arc::ptr_eq(&red_arc, &blue_arc));

    let super::images::RequestStep::Ready((ready_blue, _)) =
        cache.begin_request(&png_path, ImageSize::new(100, 50).unwrap())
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
        let _ = cache
            .get_or_build(&p, ImageSize::new(32, 32).unwrap())
            .expect("build entry");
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
fn wide_card_stage_fits_keyboard_image_and_glow_to_identical_bounds() {
    // At GALLERY_CARD_MAX_W (25.3125 rem = 405 px) minus 32 px horizontal padding,
    // the card photo stage is 373 x 196 px.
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

    let (_, size) =
        scaled_render_image(&kbd_path, ImageSize::new(373, 196).unwrap()).expect("scaled wide kbd");
    let image_fit = contain_fit_bounds(stage, size.aspect());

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

    let super::images::RequestStep::Spawn { ticket, .. } =
        cache.begin_request(&png_path, ImageSize::new(100, 50).unwrap())
    else {
        panic!("expected Spawn on cold cache");
    };
    assert_eq!(
        cache.source_read_count(),
        0,
        "UI-thread begin_request must not read the source file"
    );

    let (built_arc, _) = cache
        .run_ticket(&png_path, ImageSize::new(100, 50).unwrap(), ticket)
        .image
        .expect("background worker builds texture");
    assert_eq!(cache.source_read_count(), 1);
    assert_eq!(cache.decode_count(&png_path), 1);

    std::fs::remove_file(&png_path).expect("remove source file after texture is cached");
    for _ in 0..8 {
        let super::images::RequestStep::Ready((hit_arc, size)) =
            cache.begin_request(&png_path, ImageSize::new(100, 50).unwrap())
        else {
            panic!("expected Ready cache hit without touching disk");
        };
        assert_eq!(Some(size), ImageSize::new(100, 50));
        assert!(Arc::ptr_eq(&built_arc, &hit_arc));
    }
    assert_eq!(
        cache.source_read_count(),
        1,
        "repeated Ready requests must not re-read or hash the source file"
    );
    assert_eq!(cache.decode_count(&png_path), 1);
}
