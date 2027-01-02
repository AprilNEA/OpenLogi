#![expect(
    clippy::tests_outside_test_module,
    reason = "integration tests are test targets by construction"
)]

use std::path::Path;

/// The skills in `.agents/skills/external` that come from gpui-kit describe its
/// API, so they have to be the copy from the revision the workspace builds.
#[test]
fn the_gpui_kit_skills_come_from_the_pinned_revision() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask is a directory of the repository");
    // The Nix package tests a source tree without agent files.
    if !root.join(".agents").is_dir() {
        return;
    }
    let sources = fs_err::read_to_string(root.join(".agents/skills/external/README.md"))
        .expect("the source table");
    let manifest: toml::Table = fs_err::read_to_string(root.join("Cargo.toml"))
        .expect("the workspace manifest")
        .parse()
        .expect("valid TOML");
    let dependency = &manifest["workspace"]["dependencies"]["gpui-kit"];
    let revision = dependency
        .get("rev")
        .or_else(|| dependency.get("tag"))
        .and_then(toml::Value::as_str)
        .expect("gpui-kit is pinned to a commit or a tag");

    assert!(
        sources.contains(&format!(
            "https://github.com/longbridge/gpui-kit/tree/{revision}/skills"
        )),
        "Cargo.toml pins gpui-kit to {revision}: update the gpui-kit skills as \
         .agents/skills/external/README.md describes"
    );
}
