use std::io::Cursor;

use image::{DynamicImage, Rgba, RgbaImage};

use super::*;
use crate::binding::{GridKey, KeypadPage, LongPressBinding};
use crate::config::DeviceConfig;
use crate::config::keypad_profile::valid_profile_id;

fn keypad() -> &'static KeypadDescriptor {
    KEYPADS.first().expect("MX Creative Keypad descriptor")
}

fn grid(key: GridKey) -> ButtonId {
    ButtonId::grid(key)
}

fn png() -> Vec<u8> {
    let image = RgbaImage::from_pixel(3, 2, Rgba([20, 40, 60, 255]));
    let mut output = Cursor::new(Vec::new());
    DynamicImage::ImageRgba8(image)
        .write_to(&mut output, ImageFormat::Png)
        .expect("encode test PNG");
    output.into_inner()
}

fn profile(app: Option<&str>) -> StoredKeypadProfile {
    StoredKeypadProfile {
        metadata: KeypadProfileMetadata {
            name: "Streaming profile".to_string(),
            author: Some("OpenLogi tests".to_string()),
            description: Some("Roundtrip fixture".to_string()),
        },
        model: keypad().model.to_string(),
        geometry_version: keypad().geometry_version,
        app: app.map(str::to_string),
        pages: KeypadPage::FIRST,
        bindings: BTreeMap::from([(grid(GridKey::TopLeft), Action::Copy)]),
        images: BTreeMap::from([(
            grid(GridKey::TopLeft),
            KeyImageSource::Custom("images/key.png".into()),
        )]),
    }
}

fn manifest(profile: StoredKeypadProfile) -> KeypadPackageManifest {
    KeypadPackageManifest {
        format: KEYPAD_PACKAGE_FORMAT.to_string(),
        version: KEYPAD_PACKAGE_VERSION,
        profile,
    }
}

fn zip_bytes(manifest: Option<&str>, entries: Vec<(&str, Vec<u8>)>) -> Vec<u8> {
    let mut archive = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    if let Some(manifest) = manifest {
        archive
            .start_file("profile.toml", options)
            .expect("manifest");
        archive
            .write_all(manifest.as_bytes())
            .expect("manifest bytes");
    }
    for (name, bytes) in entries {
        archive.start_file(name, options).expect("entry name");
        archive.write_all(&bytes).expect("entry bytes");
    }
    archive.finish().expect("finish ZIP").into_inner()
}

fn read_bytes(bytes: Vec<u8>) -> Result<KeypadPackage, KeypadPackageError> {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("fixture.openlogi");
    fs::write(&path, bytes).expect("write ZIP fixture");
    KeypadPackage::read_from_path(&path)
}

fn valid_package(app: Option<&str>) -> KeypadPackage {
    let manifest = toml::to_string_pretty(&manifest(profile(app))).expect("manifest TOML");
    read_bytes(zip_bytes(Some(&manifest), vec![("images/key.png", png())])).expect("valid package")
}

fn config() -> Config {
    let mut config = Config::default();
    config
        .devices
        .insert("keypad".to_string(), DeviceConfig::default());
    config
}

fn active_snapshot(config: &Config) -> (DeviceConfig, KeypadPage) {
    let device = &config.devices["keypad"];
    let mut active = device.clone();
    active.keypad_profiles.clear();
    (active, device.keypad_pages)
}

#[test]
fn package_roundtrip_preserves_manifest_and_image_bytes() {
    let package = valid_package(Some("com.example.Editor"));
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("roundtrip.openlogi");
    package.write_to_path(&path).expect("write package");
    let loaded = KeypadPackage::read_from_path(&path).expect("read package");
    assert_eq!(loaded.manifest(), package.manifest());
    assert_eq!(
        loaded.images[Path::new("images/key.png")].bytes,
        package.images[Path::new("images/key.png")].bytes
    );
}

#[test]
fn import_is_inactive_and_deterministic_ids_get_collision_suffixes() {
    let directory = tempfile::tempdir().expect("tempdir");
    let package = valid_package(None);
    let mut config = config();
    {
        let device = config.devices.get_mut("keypad").expect("device");
        device.keypad_pages = KeypadPage::new(2).expect("second page");
        device
            .bindings
            .insert(ButtonId::Back, Binding::Single(Action::MouseBack));
        device
            .bindings
            .insert(grid(GridKey::TopLeft), Binding::Single(Action::Undo));
        device.per_app_bindings.insert(
            "com.example.Editor".to_string(),
            BTreeMap::from([(ButtonId::Back, Action::Redo)]),
        );
    }
    let before = active_snapshot(&config);

    let first = config
        .import_keypad_package("keypad", keypad(), &package, directory.path())
        .expect("first import");
    let second = config
        .import_keypad_package("keypad", keypad(), &package, directory.path())
        .expect("second import");

    assert_ne!(first, second);
    assert!(valid_profile_id(&first));
    assert!(valid_profile_id(&second));
    let device = &config.devices["keypad"];
    assert_eq!(
        device.keypad_profiles[&first].metadata.name,
        device.keypad_profiles[&second].metadata.name
    );
    assert_eq!(active_snapshot(&config), before);
    let stored = &device.keypad_profiles[&first];
    let image = stored.images[&grid(GridKey::TopLeft)]
        .custom_path()
        .expect("custom image");
    assert!(image.starts_with(KEYPAD_ASSET_DIR));
    assert!(directory.path().join(image).is_file());
}

#[test]
fn shared_package_image_is_materialized_once_for_every_reference() {
    let mut stored = profile(None);
    stored.pages = KeypadPage::MAX;
    let buttons: Vec<_> = KeypadPage::MAX
        .through()
        .flat_map(|page| GridKey::ALL.map(move |key| ButtonId::Grid(GridSlot { page, key })))
        .collect();
    stored.bindings = buttons
        .iter()
        .map(|button| (*button, Action::Copy))
        .collect();
    stored.images = buttons
        .iter()
        .map(|button| {
            (
                *button,
                KeyImageSource::Custom(Path::new("images/key.png").to_path_buf()),
            )
        })
        .collect();
    let manifest = toml::to_string_pretty(&manifest(stored)).expect("manifest TOML");
    let package = read_bytes(zip_bytes(Some(&manifest), vec![("images/key.png", png())]))
        .expect("valid shared-image package");
    let mut imported = package.manifest().profile.clone();
    let mut reads = 0;

    remap_profile_images(&mut imported, &package, |path, _| {
        reads += 1;
        assert_eq!(path, Path::new("images/key.png"));
        Ok(PathBuf::from("images/keypad/shared.png"))
    })
    .expect("remap shared image");

    assert_eq!(reads, 1, "one read for 135 references to the same image");
    assert_eq!(imported.images.len(), 135);
    assert!(imported.images.values().all(|source| {
        source == &KeyImageSource::Custom(PathBuf::from("images/keypad/shared.png"))
    }));
}

#[test]
fn explicit_activation_and_remove_preserve_active_non_keypad_bindings() {
    let directory = tempfile::tempdir().expect("tempdir");
    let app = "com.example.Editor";
    let package = valid_package(Some(app));
    let mut config = config();
    {
        let device = config.devices.get_mut("keypad").expect("device");
        device
            .bindings
            .insert(ButtonId::Back, Binding::Single(Action::MouseBack));
        device.per_app_bindings.insert(
            app.to_string(),
            BTreeMap::from([
                (ButtonId::Back, Action::Redo),
                (grid(GridKey::TopLeft), Action::Undo),
            ]),
        );
    }
    let id = config
        .import_keypad_package("keypad", keypad(), &package, directory.path())
        .expect("import");
    assert_eq!(
        config.devices["keypad"].per_app_bindings[app][&grid(GridKey::TopLeft)],
        Action::Undo,
        "import must not activate"
    );

    config
        .activate_keypad_profile("keypad", keypad(), &id)
        .expect("activate");
    let device = &config.devices["keypad"];
    assert_eq!(
        device.per_app_bindings[app][&grid(GridKey::TopLeft)],
        Action::Copy
    );
    assert_eq!(device.per_app_bindings[app][&ButtonId::Back], Action::Redo);
    assert_eq!(
        device.bindings.get(&ButtonId::Back),
        Some(&Binding::Single(Action::MouseBack))
    );

    config.remove_keypad_profile("keypad", &id).expect("remove");
    assert!(!config.devices["keypad"].keypad_profiles.contains_key(&id));
    assert_eq!(
        config.devices["keypad"].per_app_bindings[app][&grid(GridKey::TopLeft)],
        Action::Copy,
        "removing an inactive copy must not roll back active config"
    );
}

#[test]
fn active_export_is_a_full_exact_profile_snapshot() {
    let directory = tempfile::tempdir().expect("tempdir");
    let app = "com.example.Editor";
    let source = Path::new("images/source.png");
    fs::create_dir_all(directory.path().join("images")).expect("image directory");
    fs::write(directory.path().join(source), png()).expect("source image");
    let mut config = config();
    {
        let device = config.devices.get_mut("keypad").expect("device");
        device.keypad_pages = KeypadPage::new(2).expect("second page");
        device
            .bindings
            .insert(grid(GridKey::TopLeft), Binding::Single(Action::Copy));
        device
            .bindings
            .insert(ButtonId::Back, Binding::Single(Action::MouseBack));
        device.per_app_bindings.insert(
            app.to_string(),
            BTreeMap::from([(grid(GridKey::TopLeft), Action::Paste)]),
        );
        device
            .bindings
            .insert(grid(GridKey::TopMiddle), Binding::Single(Action::Copy));
        device.key_images.insert(
            grid(GridKey::TopMiddle),
            KeyImageSource::Custom(source.to_path_buf()),
        );
        device.per_app_key_images.insert(
            app.to_string(),
            BTreeMap::from([(grid(GridKey::TopLeft), KeyImageSource::ActionIcon)]),
        );
    }
    let metadata = KeypadProfileMetadata {
        name: "Active export".to_string(),
        author: None,
        description: None,
    };
    let package = config
        .export_active_keypad_package("keypad", keypad(), Some(app), metadata, directory.path())
        .expect("export active");
    let exported = &package.manifest().profile;
    assert_eq!(exported.pages, KeypadPage::new(2).expect("second page"));
    assert_eq!(exported.bindings.len(), 18);
    assert_eq!(exported.images.len(), 18);
    assert_eq!(exported.bindings[&grid(GridKey::TopLeft)], Action::Paste);
    assert!(!exported.bindings.contains_key(&ButtonId::Back));
    assert_eq!(
        exported.images[&grid(GridKey::TopLeft)],
        KeyImageSource::ActionIcon
    );
    assert!(
        exported.images[&grid(GridKey::TopMiddle)]
            .custom_path()
            .expect("packaged default image")
            .starts_with("images/")
    );
}

#[test]
fn active_export_skips_dormant_images_after_clearing_an_action() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let mut config = config();
    let id = config
        .import_keypad_package("keypad", keypad(), &valid_package(None), root)
        .unwrap();
    config
        .activate_keypad_profile("keypad", keypad(), &id)
        .unwrap();
    let app = "com.example.Editor";
    let cleared = grid(GridKey::TopLeft);
    let missing = grid(GridKey::TopMiddle);
    let visible = grid(GridKey::TopRight);
    config.set_per_app_binding("keypad", app, cleared, Some(Action::None));
    config.set_key_image_source(
        "keypad",
        Some(app),
        missing,
        Some(KeyImageSource::Custom("images/missing.png".into())),
    );
    let mut original = Cursor::new(Vec::new());
    DynamicImage::new_rgb8(2, 2)
        .write_to(&mut original, ImageFormat::Jpeg)
        .unwrap();
    let original = original.into_inner();
    let source = materialize_keypad_image(root, &original).unwrap();
    config.set_binding("keypad", visible, Binding::Single(Action::Paste));
    config.set_key_image_source(
        "keypad",
        None,
        visible,
        Some(KeyImageSource::Custom(source)),
    );

    let path = root.join("active.openlogi");
    config
        .export_active_keypad_package("keypad", keypad(), Some(app), profile(None).metadata, root)
        .unwrap()
        .write_to_path(&path)
        .unwrap();
    let archive = ZipArchive::new(File::open(&path).unwrap()).unwrap();
    assert_eq!(archive.len(), 2, "only the manifest and the visible image");
    let loaded = KeypadPackage::read_from_path(&path).unwrap();
    let exported = &loaded.manifest().profile;
    for button in [cleared, missing] {
        assert_eq!(exported.bindings[&button], Action::None);
        assert_eq!(exported.images[&button], KeyImageSource::ActionIcon);
    }
    let packed = exported.images[&visible].custom_path().unwrap();
    assert_eq!(loaded.images[packed].bytes, original);
    let stored = &config.devices["keypad"].keypad_profiles[&id];
    let dormant = stored.images[&cleared].custom_path().unwrap();
    assert_eq!(fs::read(root.join(dormant)).unwrap(), png());
}

#[test]
fn active_export_rejects_non_single_keypad_bindings() {
    let directory = tempfile::tempdir().expect("tempdir");
    let mut config = config();
    config
        .devices
        .get_mut("keypad")
        .expect("device")
        .bindings
        .insert(
            grid(GridKey::TopLeft),
            Binding::LongPress(LongPressBinding::new(Action::Copy, Action::Paste)),
        );
    let metadata = KeypadProfileMetadata {
        name: "Unsupported".to_string(),
        author: None,
        description: None,
    };
    assert!(matches!(
        config.export_active_keypad_package("keypad", keypad(), None, metadata, directory.path(),),
        Err(KeypadPackageError::Profile(
            KeypadProfileError::UnsupportedBindingShape { .. }
        ))
    ));
}

#[test]
fn model_and_geometry_mismatches_are_structured_and_non_mutating() {
    let mut unknown = profile(None);
    unknown.model = "unknown-keypad".to_string();
    let encoded = toml::to_string_pretty(&manifest(unknown)).expect("manifest");
    assert!(matches!(
        read_bytes(zip_bytes(Some(&encoded), vec![("images/key.png", png())])),
        Err(KeypadPackageError::UnknownModel(model)) if model == "unknown-keypad"
    ));

    let mut old_geometry = profile(None);
    old_geometry.geometry_version = 1;
    let encoded = toml::to_string_pretty(&manifest(old_geometry)).expect("manifest");
    assert!(matches!(
        read_bytes(zip_bytes(Some(&encoded), vec![("images/key.png", png())])),
        Err(KeypadPackageError::Profile(
            KeypadProfileError::GeometryMismatch { .. }
        ))
    ));

    let directory = tempfile::tempdir().expect("tempdir");
    let package = valid_package(None);
    let mut config = config();
    let before = active_snapshot(&config);
    let mut wrong = *keypad();
    wrong.geometry_version += 1;
    assert!(matches!(
        config.import_keypad_package("keypad", &wrong, &package, directory.path()),
        Err(KeypadPackageError::Profile(
            KeypadProfileError::GeometryMismatch { .. }
        ))
    ));
    assert_eq!(active_snapshot(&config), before);
    assert!(config.devices["keypad"].keypad_profiles.is_empty());
}

#[test]
fn explicit_zip_directories_are_accepted_and_count_towards_the_entry_limit() {
    let encoded = toml::to_string_pretty(&manifest(profile(None))).unwrap();
    let bytes = zip_bytes(Some(&encoded), vec![("images/key.png", png())]);
    let mut archive = ZipWriter::new_append(Cursor::new(bytes)).unwrap();
    let options = SimpleFileOptions::default();
    archive.add_directory("images/", options).unwrap();
    archive.add_directory("images/nested/", options).unwrap();
    let bytes = archive.finish().unwrap().into_inner();
    let package = read_bytes(bytes.clone()).unwrap();
    assert_eq!(package.images[Path::new("images/key.png")].bytes, png());

    let mut archive = ZipWriter::new_append(Cursor::new(bytes)).unwrap();
    for i in 4..=MAX_PACKAGE_ENTRIES {
        archive
            .add_directory(format!("images/{i}/"), options)
            .unwrap();
    }
    assert!(matches!(
        read_bytes(archive.finish().unwrap().into_inner()),
        Err(KeypadPackageError::TooManyEntries { .. })
    ));
}

#[test]
fn unsafe_zip_directories_links_and_disguised_data_are_rejected() {
    for name in [
        "../",
        "/images/",
        "images/../",
        "images//",
        "C:/",
        "images\\",
    ] {
        assert!(matches!(
            read_bytes(zip_bytes(None, vec![(name, Vec::new())])),
            Err(KeypadPackageError::UnsafePath(_))
        ));
    }
    assert!(matches!(
        read_bytes(zip_bytes(None, vec![("images/", png())])),
        Err(KeypadPackageError::EntryTooLarge { limit: 0, .. })
    ));

    let mut archive = ZipWriter::new(Cursor::new(Vec::new()));
    archive
        .add_symlink("images/", "", SimpleFileOptions::default())
        .unwrap();
    assert!(matches!(
        read_bytes(archive.finish().unwrap().into_inner()),
        Err(KeypadPackageError::UnsafePath(_))
    ));
}

#[test]
fn duplicate_directory_entries_are_rejected_despite_zip_name_deduplication() {
    let mut bytes = zip_bytes(
        None,
        vec![("images/a/", Vec::new()), ("images/b/", Vec::new())],
    );
    // ZipWriter forbids duplicate names; change both headers after writing.
    while let Some(start) = bytes.windows(9).position(|name| name == b"images/b/") {
        bytes[start + 7] = b'a';
    }
    assert!(matches!(
        read_bytes(bytes),
        Err(KeypadPackageError::Zip(
            zip::result::ZipError::InvalidArchive(_)
        ))
    ));
}

#[test]
fn traversal_absolute_parent_and_windows_paths_are_rejected() {
    let mut empty = profile(None);
    empty.images.clear();
    let encoded = toml::to_string_pretty(&manifest(empty)).expect("manifest");
    for name in [
        "../outside.png",
        "/absolute.png",
        "images/../../outside.png",
        "C:/outside.png",
        "images\\outside.png",
        "images/./outside.png",
    ] {
        assert!(matches!(
            read_bytes(zip_bytes(Some(&encoded), vec![(name, png())])),
            Err(KeypadPackageError::UnsafePath(path)) if path == name
        ));
    }
}

#[test]
fn duplicate_button_aliases_and_non_single_bindings_are_rejected() {
    let duplicate = r#"
format = "openlogi-keypad-profile"
version = 1
[profile]
model = "mx-creative-keypad"
geometry_version = 2
pages = 2
[profile.metadata]
name = "Duplicate"
[profile.bindings]
"page2:gridTopLeft" = "Copy"
"page02:gridTopLeft" = "Paste"
"#;
    assert!(matches!(
        read_bytes(zip_bytes(Some(duplicate), Vec::new())),
        Err(KeypadPackageError::ManifestDecode(_))
    ));

    let unsupported = r#"
format = "openlogi-keypad-profile"
version = 1
[profile]
model = "mx-creative-keypad"
geometry_version = 2
pages = 1
[profile.metadata]
name = "Unsupported"
[profile.bindings.gridTopLeft]
short = "Copy"
long = "Paste"
"#;
    assert!(matches!(
        read_bytes(zip_bytes(Some(unsupported), Vec::new())),
        Err(KeypadPackageError::ManifestDecode(_))
    ));
}

#[test]
fn invalid_oversize_and_unexpected_images_are_rejected() {
    let encoded = toml::to_string_pretty(&manifest(profile(None))).expect("manifest");
    assert!(matches!(
        read_bytes(zip_bytes(
            Some(&encoded),
            vec![("images/key.png", b"not an image".to_vec())],
        )),
        Err(KeypadPackageError::InvalidImage { .. })
    ));
    assert!(matches!(
        read_bytes(zip_bytes(Some(&encoded), vec![("images/key.jpg", png())],)),
        Err(KeypadPackageError::ImageExtensionMismatch { .. })
    ));

    let mut huge_profile = profile(None);
    huge_profile.images.insert(
        grid(GridKey::TopLeft),
        KeyImageSource::Custom("images/huge.png".into()),
    );
    let huge_manifest = toml::to_string_pretty(&manifest(huge_profile)).expect("manifest");
    let oversized = vec![0; MAX_IMAGE_BYTES + 1];
    assert!(matches!(
        read_bytes(zip_bytes(
            Some(&huge_manifest),
            vec![("images/huge.png", oversized)],
        )),
        Err(KeypadPackageError::EntryTooLarge { .. })
    ));

    let mut empty = profile(None);
    empty.images.clear();
    let empty_manifest = toml::to_string_pretty(&manifest(empty)).expect("manifest");
    assert!(matches!(
        read_bytes(zip_bytes(
            Some(&empty_manifest),
            vec![("payload.exe", b"not executable content".to_vec())],
        )),
        Err(KeypadPackageError::UnexpectedEntry(name)) if name == "payload.exe"
    ));
}

#[test]
fn oversized_manifest_is_rejected_before_toml_parsing() {
    let size = usize::try_from(MAX_MANIFEST_BYTES).expect("manifest limit fits usize") + 1;
    let bytes = zip_bytes(None, vec![("profile.toml", vec![b' '; size])]);
    assert!(matches!(
        read_bytes(bytes),
        Err(KeypadPackageError::EntryTooLarge { entry, .. }) if entry == "profile.toml"
    ));
}

#[test]
fn native_image_materialization_reuses_content() {
    let directory = tempfile::tempdir().expect("tempdir");
    let bytes = png();
    let relative = materialize_keypad_image(directory.path(), &bytes).expect("materialize");
    assert!(relative.starts_with(KEYPAD_ASSET_DIR));
    assert!(is_safe_relative_image_path(&relative));
    let absolute = directory.path().join(&relative);
    assert_eq!(fs::read(&absolute).expect("written image"), bytes);

    let same_relative = materialize_keypad_image(directory.path(), &bytes).expect("reuse");
    assert_eq!(same_relative, relative);
    assert_eq!(fs::read(&absolute).expect("reused image"), bytes);

    assert!(matches!(
        materialize_keypad_image(directory.path(), b"invalid"),
        Err(KeypadPackageError::InvalidImage { .. })
    ));
}

#[test]
fn undefined_app_alias_is_rejected_before_mutation_or_asset_writes() {
    let directory = tempfile::tempdir().expect("tempdir");
    let package = valid_package(Some("app:missing"));
    let mut config = config();
    let before = config.clone();

    assert!(matches!(
        config.import_keypad_package("keypad", keypad(), &package, directory.path()),
        Err(KeypadPackageError::Profile(KeypadProfileError::InvalidProfile {
            reason,
            ..
        })) if reason.contains("app:missing")
    ));
    assert_eq!(active_snapshot(&config), active_snapshot(&before));
    assert!(config.devices["keypad"].keypad_profiles.is_empty());
    assert!(!directory.path().join(KEYPAD_ASSET_DIR).exists());
}

#[test]
fn shared_source_image_is_packaged_once_for_multiple_keys() {
    let directory = tempfile::tempdir().expect("tempdir");
    let first_relative = materialize_keypad_image(directory.path(), &png()).expect("materialize");
    let second_relative = PathBuf::from("images/keypad/copy.png");
    fs::write(directory.path().join(&second_relative), png()).expect("duplicate source");
    let mut config = config();
    {
        let device = config.devices.get_mut("keypad").expect("device");
        for (key, action, image_path) in [
            (GridKey::TopLeft, Action::Copy, first_relative),
            (GridKey::TopMiddle, Action::Paste, second_relative),
        ] {
            device.bindings.insert(grid(key), Binding::Single(action));
            device
                .key_images
                .insert(grid(key), KeyImageSource::Custom(image_path));
        }
    }

    let package = config
        .export_active_keypad_package(
            "keypad",
            keypad(),
            None,
            profile(None).metadata,
            directory.path(),
        )
        .expect("shared image export");
    assert_eq!(package.images.len(), 1);
    let first = package.manifest().profile.images[&grid(GridKey::TopLeft)]
        .custom_path()
        .expect("first image");
    let second = package.manifest().profile.images[&grid(GridKey::TopMiddle)]
        .custom_path()
        .expect("second image");
    assert_eq!(first, second);

    let path = directory.path().join("shared.openlogi");
    package.write_to_path(&path).expect("write shared package");
    KeypadPackage::read_from_path(&path).expect("read shared package");
}

#[test]
fn package_budget_checks_reject_overflow_without_large_allocations() {
    assert!(matches!(
        validate_package_budget_bytes(MAX_MANIFEST_BYTES + 1, 1, 0),
        Err(KeypadPackageError::EntryTooLarge { .. })
    ));
    assert!(matches!(
        validate_package_budget_bytes(0, MAX_PACKAGE_ENTRIES + 1, 0),
        Err(KeypadPackageError::TooManyEntries { .. })
    ));
    assert!(matches!(
        validate_package_budget_bytes(0, 1, MAX_PACKAGE_UNCOMPRESSED_BYTES + 1),
        Err(KeypadPackageError::PackageTooLarge { .. })
    ));
    validate_package_budget_bytes(1, 1, 0).unwrap();
}

#[test]
fn picker_reads_reject_oversized_files_before_reading_them() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("huge.png");
    let file = File::create(&path).expect("create sparse file");
    file.set_len(byte_count(MAX_IMAGE_BYTES) + 1)
        .expect("set oversized length");
    assert!(matches!(
        read_keypad_image(&path),
        Err(KeypadPackageError::EntryTooLarge { .. })
    ));
}

#[test]
fn early_budget_counts_identical_content_only_once() {
    let mut canonical = BTreeMap::new();
    let mut total = 0;
    for index in 0..9 {
        let is_new = count_new_source(
            &mut canonical,
            &mut total,
            [7; 32],
            Path::new("same.png"),
            MAX_IMAGE_BYTES,
        )
        .unwrap();
        assert_eq!(is_new, index == 0);
    }
    assert_eq!(total, byte_count(MAX_IMAGE_BYTES));

    let mut canonical = BTreeMap::new();
    let mut total = 0;
    for index in 0_u8..8 {
        assert!(
            count_new_source(
                &mut canonical,
                &mut total,
                [index; 32],
                Path::new("unique.png"),
                MAX_IMAGE_BYTES,
            )
            .unwrap()
        );
    }
    assert!(matches!(
        count_new_source(
            &mut canonical,
            &mut total,
            [8; 32],
            Path::new("overflow.png"),
            MAX_IMAGE_BYTES,
        ),
        Err(KeypadPackageError::PackageTooLarge { .. })
    ));
}

#[cfg(unix)]
#[test]
fn export_updates_existing_and_dangling_symlink_targets() {
    use std::os::unix::fs::symlink;

    let directory = tempfile::tempdir().expect("tempdir");
    let package = valid_package(None);
    let target = directory.path().join("target.openlogi");
    let link = directory.path().join("linked.openlogi");
    fs::write(&target, b"old").expect("old target");
    symlink("target.openlogi", &link).expect("target symlink");

    package.write_to_path(&link).expect("write through symlink");
    assert!(
        fs::symlink_metadata(&link)
            .expect("link metadata")
            .file_type()
            .is_symlink()
    );
    assert_ne!(fs::read(&target).expect("updated target"), b"old");
    assert_eq!(
        fs::read(&target).expect("updated target"),
        fs::read(&link).expect("linked package")
    );

    let dangling_target = directory.path().join("new-target.openlogi");
    let dangling = directory.path().join("dangling.openlogi");
    symlink("new-target.openlogi", &dangling).expect("dangling symlink");
    package
        .write_to_path(&dangling)
        .expect("write through dangling symlink");
    assert!(dangling_target.is_file());
    assert!(
        fs::symlink_metadata(&dangling)
            .expect("dangling link metadata")
            .file_type()
            .is_symlink()
    );
}

#[test]
fn default_activation_does_not_materialize_implicit_action_icons() {
    let directory = tempfile::tempdir().expect("tempdir");
    let mut config = config();
    let package = config
        .export_active_keypad_package(
            "keypad",
            keypad(),
            None,
            KeypadProfileMetadata {
                name: "Default".to_string(),
                author: None,
                description: None,
            },
            directory.path(),
        )
        .expect("export default");
    let id = config
        .import_keypad_package("keypad", keypad(), &package, directory.path())
        .expect("import default");

    config
        .activate_keypad_profile("keypad", keypad(), &id)
        .expect("activate default");

    assert!(
        config.devices["keypad"].key_images.is_empty(),
        "implicit action icons must not become stored overrides"
    );
    assert!(!config.keypad_page_binds("keypad", KeypadPage::FIRST));
}

#[test]
fn portable_app_keys_prefer_aliases_and_executable_selectors() {
    let aliases: AppAliases = toml::from_str(
        r#"
        [editor]
        macos = "/Users/alice/Applications/Editor.app/Contents/MacOS/Editor"
        linux = "/home/alice/editor"
        windows = "c:\\users\\alice\\editor\\editor.exe"
        "#,
    )
    .expect("valid aliases");
    let no_aliases = AppAliases::default();

    assert_eq!(
        portable_app_key(
            &aliases,
            r"c:\users\alice\editor\editor.exe",
            AppPlatform::Windows
        )
        .as_deref(),
        Some("app:editor")
    );
    assert_eq!(
        portable_app_key(
            &no_aliases,
            r"c:\users\alice\editor\editor.exe",
            AppPlatform::Windows
        )
        .as_deref(),
        Some("exe:editor.exe")
    );
    assert_eq!(
        portable_app_key(
            &no_aliases,
            "/Users/alice/Applications/Editor.app/Contents/MacOS/Editor",
            AppPlatform::MacOs
        ),
        None
    );
    assert_eq!(
        portable_app_key(&no_aliases, "com.example.Editor", AppPlatform::MacOs).as_deref(),
        Some("com.example.Editor")
    );
    assert_eq!(
        portable_app_key(&no_aliases, "app:missing", AppPlatform::MacOs),
        None
    );
}

#[test]
fn active_export_substitutes_the_alias_for_the_local_app_identifier() {
    let directory = tempfile::tempdir().expect("tempdir");
    let identifier = match AppPlatform::CURRENT {
        AppPlatform::MacOs => "/Users/alice/Applications/Editor.app/Contents/MacOS/Editor",
        AppPlatform::Linux => "/home/alice/editor",
        AppPlatform::Windows => r"c:\users\alice\editor\editor.exe",
    };
    let aliases: AppAliases = toml::from_str(&format!(
        "[editor]\n{} = {identifier:?}",
        AppPlatform::CURRENT.field()
    ))
    .expect("valid current-platform alias");
    let mut config = config();
    config.apps = aliases;
    config
        .devices
        .get_mut("keypad")
        .expect("device")
        .per_app_bindings
        .insert(
            identifier.to_string(),
            BTreeMap::from([(grid(GridKey::TopLeft), Action::Copy)]),
        );

    let package = config
        .export_active_keypad_package(
            "keypad",
            keypad(),
            Some(identifier),
            KeypadProfileMetadata {
                name: "Editor".to_string(),
                author: None,
                description: None,
            },
            directory.path(),
        )
        .expect("export app profile");

    assert_eq!(
        package.manifest().profile.app.as_deref(),
        Some("app:editor")
    );
    let manifest = toml::to_string_pretty(package.manifest()).expect("manifest TOML");
    assert!(
        !manifest.contains("alice"),
        "local identifier leaked: {manifest}"
    );
}
