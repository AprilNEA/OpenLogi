//! The agent reconciles its own autostart on these platforms (its `autostart`
//! module).

use super::ServiceStatus;

pub(super) fn status() -> ServiceStatus {
    ServiceStatus::Unsupported
}

#[expect(
    clippy::unnecessary_wraps,
    reason = "Result is the cross-platform contract; this stub cannot fail"
)]
pub(super) fn ensure_registered() -> Result<(), String> {
    Ok(())
}

pub(super) fn open_login_items_settings() {}
