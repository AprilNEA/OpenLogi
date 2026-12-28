//! The user's own Actions Ring icons, as the slot editor lists and imports them.
//!
//! The folder and the format rule belong to `openlogi_core::custom_icons`; this
//! module only makes a scan drawable (by registering it with the shared asset
//! source) and turns an import's outcome into copy the editor can show.

use std::path::Path;
use std::sync::Arc;

use gpui::SharedString;
use openlogi_core::binding::{ActionRingEntry, CustomIconName, RingIcon};
use openlogi_core::custom_icons::{self, CustomIconScan, IconRejection, ImportError};
use openlogi_ui::action_icons::register_custom_icon;

use super::action_icons::action_icon_path;

/// Orders folder scans that finish out of order: only the most recently
/// started scan may replace the panel's list. A rescan begun before an import
/// wrote its file but finishing after the import's own scan would otherwise
/// put back a list without the new icon.
#[derive(Debug, Default)]
pub(super) struct ScanOrder {
    issued: u64,
}

/// Identifies one scan for [`ScanOrder::is_latest`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ScanTicket(u64);

impl ScanOrder {
    /// Start a scan, superseding every earlier one.
    pub(super) const fn issue(&mut self) -> ScanTicket {
        self.issued += 1;
        ScanTicket(self.issued)
    }

    /// Whether no scan was started after `ticket`'s.
    pub(super) fn is_latest(&self, ticket: ScanTicket) -> bool {
        ticket == ScanTicket(self.issued)
    }
}

/// The folder the editor lists and imports icons from: the user's icons
/// folder, or `None` when the config directory cannot be resolved, which
/// lists nothing and refuses every import.
pub(super) type IconsDir = Option<Arc<Path>>;

/// The user's icons folder, as the editor uses it outside tests.
pub(super) fn user_icons_dir() -> IconsDir {
    custom_icons::icons_dir()
        .map_err(|error| {
            tracing::warn!(%error, "cannot locate the custom Actions Ring icons folder");
        })
        .ok()
        .map(Arc::from)
}

/// Scan `dir` and make every valid icon drawable in this process.
pub(super) fn scan_and_register(dir: Option<&Path>) -> CustomIconScan {
    let scan = dir.map_or_default(custom_icons::scan_dir);
    register(&scan);
    scan
}

fn register(scan: &CustomIconScan) {
    for icon in scan.icons.values() {
        register_custom_icon(icon);
    }
}

/// The asset path a slot shows: its chosen icon when that resolves, otherwise
/// the action's own glyph — the same fallback the agent applies, so the
/// preview never promises a glyph the overlay will not draw.
pub(super) fn slot_icon_path(entry: &ActionRingEntry, scan: &CustomIconScan) -> SharedString {
    match entry.custom_icon() {
        Some(RingIcon::Builtin(icon)) => icon.asset_path().into(),
        Some(RingIcon::Custom(name)) => scan.get(name).map_or_else(
            || action_icon_path(entry.action()).into(),
            |svg| svg.asset_path().to_owned().into(),
        ),
        None => action_icon_path(entry.action()).into(),
    }
}

/// Import `source` into `dir` and rescan it. Returns the fresh scan and the
/// imported name, or the user-facing reason it was refused.
pub(super) fn import(
    dir: Option<&Path>,
    source: &Path,
) -> Result<(CustomIconScan, CustomIconName), SharedString> {
    let dir = dir.ok_or_else(|| tr!("action_ring.icon_error_unreadable"))?;
    let name =
        custom_icons::import_into(dir, source).map_err(|error| import_error_message(&error))?;
    Ok((scan_and_register(Some(dir)), name))
}

/// One line telling the user why an icon was refused and what the format is.
pub(super) fn import_error_message(error: &ImportError) -> SharedString {
    match error {
        ImportError::Rejected(rejection) => rejection_message(rejection),
        ImportError::AlreadyExists(name) => {
            tr!("action_ring.icon_error_exists", name => name.as_str())
        }
        ImportError::InvalidName(_) => tr!("action_ring.icon_error_name"),
        ImportError::Io(_) => tr!("action_ring.icon_error_unreadable"),
    }
}

/// The localized reason a file in the icons folder was skipped.
pub(super) fn rejection_message(rejection: &IconRejection) -> SharedString {
    rust_i18n::t!(rejection.translation_key())
        .to_string()
        .into()
}

#[cfg(test)]
mod tests {
    use openlogi_core::binding::{Action, ActionRingIcon, CustomIconSvg, RingAction};

    use super::*;

    const GLYPH: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="6" height="6"/></svg>"#;

    fn entry_with(icon: Option<RingIcon>) -> ActionRingEntry {
        let mut layout = openlogi_core::binding::ActionRingLayout::default();
        let slot = openlogi_core::binding::ActionRingSlot::Top;
        layout.set_action(
            slot,
            Some(RingAction::new(Action::Copy).expect("copy is a ring action")),
        );
        layout.set_icon(slot, icon);
        layout.slots.remove(&slot).expect("slot populated")
    }

    #[test]
    fn only_the_newest_scan_may_replace_the_list() {
        let mut order = ScanOrder::default();
        let rescan = order.issue();
        let import = order.issue();
        // The import's scan lands first, then the older rescan finishes.
        assert!(order.is_latest(import));
        assert!(
            !order.is_latest(rescan),
            "an older scan finishing late is dropped"
        );
        let next = order.issue();
        assert!(!order.is_latest(import));
        assert!(order.is_latest(next));
    }

    #[test]
    fn the_preview_resolves_custom_icons_and_falls_back_like_the_agent() {
        let name = CustomIconName::new("zoom").expect("valid name");
        let svg = CustomIconSvg::validate(GLYPH.as_bytes()).expect("valid glyph");
        let mut scan = CustomIconScan::default();
        scan.icons.insert(name.clone(), svg.clone());
        let copy = ActionRingIcon::Copy.asset_path();

        assert_eq!(slot_icon_path(&entry_with(None), &scan).as_ref(), copy);
        assert_eq!(
            slot_icon_path(&entry_with(Some(ActionRingIcon::Lock.into())), &scan).as_ref(),
            ActionRingIcon::Lock.asset_path()
        );
        let custom = entry_with(Some(RingIcon::Custom(name)));
        assert_eq!(slot_icon_path(&custom, &scan).as_ref(), svg.asset_path());
        assert_eq!(
            slot_icon_path(&custom, &CustomIconScan::default()).as_ref(),
            copy
        );
    }
}
