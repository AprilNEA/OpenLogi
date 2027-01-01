//! Named here once because more than one place reads them, and a knob spelled
//! differently in one of them is a knob that silently does nothing there.
//! Build-time knobs (`option_env!` in the updater) and the packaging overrides
//! `xtask` reads belong to the one place that reads them.

/// `dev` or `prod`. Unset, the profile is detected from the bundle the
/// executable lives in.
pub const PROFILE: &str = "OPENLOGI_PROFILE";

/// In `EnvFilter` directive syntax (`hidpp=trace`, `openlogi_agent=debug,info`,
/// …).
pub const LOG: &str = "OPENLOGI_LOG";

/// What every process logs when [`LOG`] is unset.
pub const LOG_DEFAULT: &str = "info";

/// An asset mirror that overrides the configured source.
pub const ASSETS: &str = "OPENLOGI_ASSETS";

/// Pins the GUI's device renders to one depot, for development.
pub const FORCE_DEPOT: &str = "OPENLOGI_FORCE_DEPOT";
