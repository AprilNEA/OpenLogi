use super::*;

#[test]
fn installer_manifests_keep_their_exact_json_bytes() {
    for (name, os, arch, format, content_type, minimum_os) in [
        (
            "OpenLogi-v1.2.3-macos-arm64.dmg",
            "macos",
            "arm64",
            "dmg",
            "application/x-apple-diskimage",
            "13.0",
        ),
        (
            "OpenLogi-v1.2.3-windows-x86_64.msi",
            "windows",
            "x86_64",
            "msi",
            "application/x-msi",
            "10.0",
        ),
        (
            "OpenLogi-v1.2.3-windows-arm64.zip",
            "windows",
            "arm64",
            "zip",
            "application/zip",
            "10.0",
        ),
    ] {
        let dist = tempfile::tempdir().unwrap();
        fs_err::write(dist.path().join(name), b"artifact").unwrap();
        fs_err::write(dist.path().join(format!("{name}.minisig")), b"signature").unwrap();
        let manifest = Manifest {
            schema_version: 1,
            app_id: "org.openlogi.openlogi".into(),
            version: "1.2.3".into(),
            tag: "v1.2.3".into(),
            channel: "stable".into(),
            published_at: "2026-12-31T00:00:00Z".into(),
            release_url: "https://github.com/AprilNEA/OpenLogi/releases/tag/v1.2.3".into(),
            assets: collect_assets(dist.path(), "https://updates.example/releases/v1.2.3", true)
                .unwrap(),
        };
        assert_eq!(
            manifest.render().unwrap(),
            format!(
                r#"{{
  "schema_version": 1,
  "app_id": "org.openlogi.openlogi",
  "version": "1.2.3",
  "tag": "v1.2.3",
  "channel": "stable",
  "published_at": "2026-12-31T00:00:00Z",
  "release_url": "https://github.com/AprilNEA/OpenLogi/releases/tag/v1.2.3",
  "assets": [
    {{
      "name": "{name}",
      "url": "https://updates.example/releases/v1.2.3/{name}",
      "signature_url": "https://updates.example/releases/v1.2.3/{name}.minisig",
      "os": "{os}",
      "arch": "{arch}",
      "format": "{format}",
      "content_type": "{content_type}",
      "size": 8,
      "sha256": "c7c5c1d70c5dec4416ab6158afd0b223ef40c29b1dc1f97ed9428b94d4cadb1c",
      "minimum_os_version": "{minimum_os}"
    }}
  ]
}}
"#
            )
        );
    }
}

#[test]
fn collect_assets_requires_minisign_signature_for_each_dmg() {
    let dist = tempfile::tempdir().unwrap();
    fs_err::write(dist.path().join("OpenLogi-v1.2.3-macos-arm64.dmg"), b"dmg").unwrap();

    collect_assets(
        dist.path(),
        "https://updates.example/releases/v1.2.3",
        false,
    )
    .unwrap_err();
}

#[test]
fn collect_assets_publishes_signature_url() {
    let dist = tempfile::tempdir().unwrap();
    fs_err::write(dist.path().join("OpenLogi-v1.2.3-macos-arm64.dmg"), b"dmg").unwrap();
    fs_err::write(
        dist.path().join("OpenLogi-v1.2.3-macos-arm64.dmg.minisig"),
        b"signature",
    )
    .unwrap();

    let assets = collect_assets(
        dist.path(),
        "https://updates.example/releases/v1.2.3",
        false,
    )
    .unwrap();

    assert_eq!(
        assets[0].signature_url,
        "https://updates.example/releases/v1.2.3/OpenLogi-v1.2.3-macos-arm64.dmg.minisig"
    );
}

#[test]
fn collect_assets_skips_windows_artifacts_unless_opted_in() {
    // Off by default: the manifest must never reference Windows objects
    // the release workflow's R2 upload step doesn't ship.
    let dist = tempfile::tempdir().unwrap();
    for name in [
        "OpenLogi-v1.2.3-windows-x86_64.msi",
        "OpenLogi-v1.2.3-windows-x86_64.zip",
    ] {
        fs_err::write(dist.path().join(name), b"artifact").unwrap();
        fs_err::write(dist.path().join(format!("{name}.minisig")), b"signature").unwrap();
    }

    let assets = collect_assets(
        dist.path(),
        "https://updates.example/releases/v1.2.3",
        false,
    )
    .unwrap();

    assert!(assets.is_empty());
}

#[test]
fn collect_assets_includes_windows_msi_and_zip_per_arch() {
    let dist = tempfile::tempdir().unwrap();
    for name in [
        "OpenLogi-v1.2.3-windows-x86_64.msi",
        "OpenLogi-v1.2.3-windows-arm64.msi",
        "OpenLogi-v1.2.3-windows-x86_64.zip",
    ] {
        fs_err::write(dist.path().join(name), b"artifact").unwrap();
        fs_err::write(dist.path().join(format!("{name}.minisig")), b"signature").unwrap();
    }

    let assets =
        collect_assets(dist.path(), "https://updates.example/releases/v1.2.3", true).unwrap();

    assert_eq!(assets.len(), 3);
    assert!(assets.iter().all(|a| a.os == "windows"));
    let msi = assets
        .iter()
        .find(|a| a.name.ends_with("x86_64.msi"))
        .unwrap();
    assert_eq!((msi.arch.as_str(), msi.format.as_str()), ("x86_64", "msi"));
    let zip = assets
        .iter()
        .find(|a| a.name.ends_with("x86_64.zip"))
        .unwrap();
    assert_eq!((zip.arch.as_str(), zip.format.as_str()), ("x86_64", "zip"));
    assert!(assets.iter().any(|a| a.arch == "arm64"));
}

#[test]
fn collect_assets_skips_linux_packages_and_foreign_archives() {
    let dist = tempfile::tempdir().unwrap();
    for name in [
        "openlogi-v1.2.3-linux-amd64.deb",
        "openlogi-v1.2.3-linux-amd64.rpm",
        "not-an-artifact.zip",
        "SHA256SUMS",
    ] {
        fs_err::write(dist.path().join(name), b"artifact").unwrap();
        fs_err::write(dist.path().join(format!("{name}.minisig")), b"signature").unwrap();
    }

    let assets =
        collect_assets(dist.path(), "https://updates.example/releases/v1.2.3", true).unwrap();

    assert!(assets.is_empty());
}
