use std::path::Path;

use serde::Deserialize;

use super::{InstallationSource, same_path};

#[cfg(target_os = "windows")]
pub(super) fn detect(executable: &Path) -> InstallationSource {
    use winreg::RegKey;
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY};

    // Both installer scopes use the 64-bit registry view. Match the running
    // executable against both receipts before considering a portable marker.
    for root in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
        let location = RegKey::predef(root)
            .open_subkey_with_flags(r"Software\OpenLogi", KEY_READ | KEY_WOW64_64KEY)
            .ok()
            .filter(|key| key.get_value::<u32, _>("Installed").ok() == Some(1))
            .and_then(|key| key.get_value::<String, _>("InstallLocation").ok());
        if let Some(source) = msi_source(
            executable,
            location.as_deref().map(Path::new),
            root == HKEY_LOCAL_MACHINE,
        ) {
            return source;
        }
    }
    detect_in(executable, None)
}

fn detect_in(executable: &Path, msi_location: Option<&Path>) -> InstallationSource {
    // An MSI registration wins over a portable marker left in its directory.
    if let Some(source) = msi_source(executable, msi_location, false) {
        return source;
    }
    let Some(directory) = executable.parent() else {
        return InstallationSource::Unknown;
    };
    if same_path(&directory.join("OpenLogi.exe"), executable)
        && std::fs::read(directory.join("openlogi-installation.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Marker>(&bytes).ok())
            .is_some_and(|marker| marker.source == PortableSource::WindowsPortable)
    {
        return InstallationSource::WindowsPortable;
    }
    InstallationSource::Unknown
}

fn msi_source(
    executable: &Path,
    location: Option<&Path>,
    machine: bool,
) -> Option<InstallationSource> {
    let location = location?;
    (location.is_absolute() && same_path(&location.join("OpenLogi.exe"), executable)).then_some(
        if machine {
            InstallationSource::WindowsMachineMsi
        } else {
            InstallationSource::WindowsMsi
        },
    )
}

#[derive(Deserialize)]
struct Marker {
    source: PortableSource,
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
enum PortableSource {
    WindowsPortable,
}

#[cfg(test)]
mod tests;
