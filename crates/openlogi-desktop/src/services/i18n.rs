//! **`en.toml` is the English source of truth**. Stable semantic keys are
//! shared by every locale, so English copy can change without changing message
//! identity. New messages must land in **every** `locales/*.toml` in the same
//! change — `openlogi-ui`'s parity test enforces a key-for-key match. Crowdin
//! improves non-English values over time and the workflow downloads only real
//! translations (`skip_untranslated_strings`). Missing keys render as the key,
//! so catalogs must not lag.
//!
//! The current locale is a process-global atomic inside `rust_i18n`. Setting it
//! re-localizes both our own call sites *and* gpui-component's built-in widget
//! strings, since the framework reads the same global. Each change must be
//! followed by a window refresh so open views re-render with the new locale.

use openlogi_core::config::AppSettings;
use openlogi_core::locale::activate;

/// Serializes tests that mutate `rust_i18n`'s process-global locale, so a
/// locale switch in one test cannot interleave with another's assertions.
///
/// Every test that simulates pointer input (click, press, move or scroll)
/// holds it too. A press refreshes the window, and the redraw before the
/// release lays it out in the current locale. A switch by a parallel test
/// then moves the target, and GPUI drops the click without an error.
#[cfg(test)]
pub(crate) static LOCALE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Safe to call before any window opens — the locale is a plain atomic.
pub fn apply(settings: &AppSettings) {
    activate(settings.language.as_deref());
}

#[cfg(test)]
mod tests;
