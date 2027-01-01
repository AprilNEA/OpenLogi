#[path = "../windows_resources.rs"]
mod resources;

fn main() {
    // Cargo does not track the locale files read by the i18n proc macro.
    println!("cargo:rerun-if-changed=../openlogi-ui/locales");
    resources::embed("OpenLogi Actions Ring Overlay", "openlogi-overlay.exe");
}
