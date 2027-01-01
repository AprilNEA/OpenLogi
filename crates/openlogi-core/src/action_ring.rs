//! A shared contract: the agent derives the session's expiry window from this
//! constant and the overlay helper times its own window by it, so the two
//! clocks cannot drift out of step.

use std::time::Duration;

/// Counted from the moment the overlay's window opens.
pub const DISPLAY_LIFETIME: Duration = Duration::from_secs(15);
