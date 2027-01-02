//! Another client (Logi Options+, for example, or another OpenLogi channel to
//! the same HID node) can write `setCidReporting` for a control that this
//! session diverted. The device answers that client, and the response reaches
//! every open handle of the node; the `0x1b04` event stream publishes it
//! through [`reporting_changes`]. Without an answer, the session would keep a
//! diversion that the firmware no longer has, and the control would run its
//! native function until the next reconnect.
//!
//! [`reporting_changes`]: crate::reprog_controls::ReprogControlsV4::reporting_changes

use std::collections::BTreeMap;
use std::time::Duration;

use futures_lite::StreamExt as _;
use hidpp::protocol::v20::Hidpp20Error;
use tokio::time::Instant;
use tracing::{debug, info, warn};

use super::{
    ArmedCapture, ArmedReporting, CaptureStop, MonitorShutdown, RepairGuard, ReportingChangeStream,
    ReprogControlsV4,
};
use crate::reprog_controls::{CidReportingChangeEcho, ControlId};

const WINDOW: Duration = Duration::from_mins(1);

const REDIVERTS_PER_WINDOW: u8 = 3;

/// What a [`ControlRecovery`] allows for one re-divert.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Redivert {
    Allowed,
    Exhausted,
    StillExhausted,
}

/// One control's verification result and re-divert budget for this session.
/// Two clients that each divert a control again after the other hands it back
/// would trade `setCidReporting` writes as fast as the link carries them: the
/// response to each write is the other client's trigger. The budget ends such
/// a loop after a few rounds, and allows re-diverts again once the window
/// passes.
#[derive(Debug, Default)]
struct ControlRecovery {
    window: Option<Window>,
    verification: Verification,
}

#[derive(Debug)]
struct Window {
    opened: Instant,
    used: u8,
    refused: bool,
}

impl Window {
    fn open(now: Instant) -> Self {
        Self {
            opened: now,
            used: 0,
            refused: false,
        }
    }
}

impl ControlRecovery {
    /// Spend one re-divert at `now` if the window has one left.
    fn take(&mut self, now: Instant) -> Redivert {
        let window = self.window.get_or_insert_with(|| Window::open(now));
        if now.duration_since(window.opened) >= WINDOW {
            *window = Window::open(now);
        }
        if window.used < REDIVERTS_PER_WINDOW {
            window.used += 1;
            Redivert::Allowed
        } else if window.refused {
            Redivert::StillExhausted
        } else {
            window.refused = true;
            Redivert::Exhausted
        }
    }
}

pub(super) struct ReportingChanges {
    /// `None` when the session armed no `0x1b04` control, or once the
    /// subscription has closed.
    changes: Option<ReportingChangeStream>,
    recovery: BTreeMap<ControlId, ControlRecovery>,
}

impl ReportingChanges {
    pub(super) fn new(changes: Option<ReportingChangeStream>) -> Self {
        Self {
            changes,
            recovery: BTreeMap::new(),
        }
    }

    /// Never resolves without a subscription, or once the subscription has
    /// closed.
    pub(super) async fn next(&mut self) -> CidReportingChangeEcho {
        loop {
            let Some(changes) = self.changes.as_mut() else {
                return std::future::pending().await;
            };
            if let Some(echo) = changes.next().await {
                return echo;
            }
            self.changes = None;
        }
    }

    /// A wheel reset can also clear the button diversions. Check each one
    /// before writing so that intact controls and new remaps survive.
    pub(super) async fn verify_after_reset<A: ArmedCapture>(
        &mut self,
        armed: &A,
        wheel_reset: bool,
        guard: &mut RepairGuard<'_>,
        shutdown: &mut MonitorShutdown<'_>,
    ) -> Result<(), CaptureStop> {
        let Some((controls, reporting)) = armed.armed_reporting() else {
            return Ok(());
        };
        for &owned in reporting {
            let recovery = self.recovery_for(owned.cid);
            if wheel_reset || recovery.verification == Verification::Retry {
                recovery
                    .verify(controls, owned, A::NAME, Source::Wheel(guard), shutdown)
                    .await?;
            }
        }
        Ok(())
    }

    pub(super) async fn answer<A: ArmedCapture>(
        &mut self,
        armed: &A,
        echo: CidReportingChangeEcho,
        shutdown: &mut MonitorShutdown<'_>,
    ) -> Result<(), CaptureStop> {
        let Some((controls, reporting)) = armed.armed_reporting() else {
            return Ok(());
        };
        let cid = echo.cid;
        let raw_cid = cid.0;
        let Some(owned) = reporting.iter().find(|owned| owned.cid == cid).copied() else {
            debug!(
                cid = format_args!("{raw_cid:#06x}"),
                capture = A::NAME,
                ?echo,
                "another client changed a control that capture does not divert"
            );
            return Ok(());
        };
        self.recovery_for(cid)
            .verify(controls, owned, A::NAME, Source::Foreign(echo), shutdown)
            .await
    }

    fn recovery_for(&mut self, cid: ControlId) -> &mut ControlRecovery {
        self.recovery.entry(cid).or_default()
    }
}

impl ControlRecovery {
    async fn verify(
        &mut self,
        controls: &ReprogControlsV4,
        owned: ArmedReporting,
        capture: &'static str,
        trigger: Source<'_, '_>,
        shutdown: &mut MonitorShutdown<'_>,
    ) -> Result<(), CaptureStop> {
        if self.verification == Verification::Unsupported {
            return Ok(());
        }
        let idle = matches!(trigger, Source::Wheel(_));
        let result = verify_control(controls, owned, self, capture, trigger, shutdown).await?;
        // A foreign echo alone must not schedule idle work.
        if idle || result != Verification::Retry {
            self.verification = result;
        }
        Ok(())
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Verification {
    #[default]
    Complete,
    Retry,
    /// Neither a later reset nor another client's echo can make this
    /// operation supported. A new capture session starts with a fresh map.
    Unsupported,
}

impl Verification {
    fn failed(
        error: &Hidpp20Error,
        cid: ControlId,
        capture: &str,
        source: &str,
        operation: &str,
    ) -> Self {
        let raw_cid = cid.0;
        let outcome = if super::unsupported_operation(error) {
            Self::Unsupported
        } else {
            Self::Retry
        };
        warn!(
            capture,
            source,
            cid = format_args!("{raw_cid:#06x}"),
            operation,
            ?error,
            ?outcome,
            "captured control operation failed"
        );
        outcome
    }
}

enum Source<'a, 'guard> {
    Wheel(&'a mut RepairGuard<'guard>),
    Foreign(CidReportingChangeEcho),
}

async fn verify_control(
    controls: &ReprogControlsV4,
    owned: ArmedReporting,
    budget: &mut ControlRecovery,
    capture: &'static str,
    mut trigger: Source<'_, '_>,
    shutdown: &mut MonitorShutdown<'_>,
) -> Result<Verification, CaptureStop> {
    let cid = owned.cid;
    let raw_cid = cid.0;
    let source = match &trigger {
        Source::Foreign(echo) => {
            debug!(
                capture,
                ?echo,
                "checking a control changed by another client"
            );
            "another client"
        }
        Source::Wheel(guard) if !guard.current() => return Ok(Verification::Retry),
        Source::Wheel(_) => "wheel recovery",
    };
    // Read the full state. A change notification contains only the fields written.
    let current = match shutdown.read(controls.get_cid_reporting(cid)).await? {
        Ok(current) => current,
        Err(error) => {
            return Ok(Verification::failed(
                &error,
                cid,
                capture,
                source,
                "getCidReporting",
            ));
        }
    };
    let Some(change) = owned.redivert_change(current) else {
        debug!(
            capture,
            cid = format_args!("{raw_cid:#06x}"),
            "control remains diverted"
        );
        return Ok(Verification::Complete);
    };
    if let Source::Wheel(guard) = &mut trigger
        && !guard.can_write(shutdown).await?
    {
        return Ok(Verification::Retry);
    }
    match budget.take(Instant::now()) {
        Redivert::Allowed => {}
        Redivert::Exhausted => {
            warn!(
                capture,
                source,
                cid = format_args!("{raw_cid:#06x}"),
                "control repeatedly lost diversion, leaving it native for now"
            );
            return Ok(Verification::Retry);
        }
        Redivert::StillExhausted => return Ok(Verification::Retry),
    }
    if let Source::Foreign(echo) = trigger {
        info!(
            capture,
            cid = format_args!("{raw_cid:#06x}"),
            ?echo,
            "another client undid a captured control's diversion, restoring it"
        );
    } else {
        info!(
            capture,
            cid = format_args!("{raw_cid:#06x}"),
            "restoring a lost control diversion"
        );
    }
    // A keyboard's accessor can give up on a slow write. A repair must finish
    // before cleanup, or it can divert the control again after the restore.
    let repair = controls.clone().drain_writes();
    if let Err(error) = repair
        .set_cid_reporting_until(cid, change, shutdown.withdrawn())
        .await
    {
        return Ok(Verification::failed(
            &error,
            cid,
            capture,
            source,
            "setCidReporting",
        ));
    }
    Ok(Verification::Complete)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reprog_controls::{CidReporting, CidReportingChange, ControlId};
    use crate::session::capture_restore::{ArmedReporting, PointerDivert};

    const CID: ControlId = ControlId(0x00c3);

    fn reporting(diverted: bool, raw_xy: bool, remap: Option<ControlId>) -> CidReporting {
        CidReporting {
            cid: CID,
            diverted,
            persistently_diverted: false,
            force_raw_xy: false,
            raw_xy,
            remap,
            analytics_key_events: false,
            raw_wheel: false,
        }
    }

    #[test]
    fn budget_refuses_after_the_window_is_spent_and_warns_once() {
        let mut changes = ReportingChanges::new(None);
        let mut take = |cid, now| changes.recovery_for(cid).take(now);
        let start = Instant::now();
        for _ in 0..REDIVERTS_PER_WINDOW {
            assert_eq!(take(CID, start), Redivert::Allowed);
        }
        assert_eq!(take(CID, start), Redivert::Exhausted);
        assert_eq!(take(CID, start + WINDOW / 2), Redivert::StillExhausted);
        assert_eq!(take(ControlId(CID.0 + 1), start), Redivert::Allowed);
        assert_eq!(take(CID, start + WINDOW), Redivert::Allowed);
    }

    #[test]
    fn a_change_that_undid_the_diversion_is_reverted_without_touching_the_remap() {
        let armed =
            ArmedReporting::pointer(CID, reporting(false, false, None), PointerDivert::RawXy);
        // Another client remapped the control. `remap: None` keeps whatever
        // remap the device holds when the write lands.
        assert_eq!(
            armed.redivert_change(reporting(false, true, Some(ControlId(0x0052)))),
            Some(CidReportingChange {
                diverted: Some(true),
                raw_xy: Some(true),
                remap: None,
                ..Default::default()
            })
        );
        // Arming a remapped control wrote its remap; the re-divert still
        // leaves it to the device.
        let remapped = ArmedReporting::pointer(
            CID,
            reporting(false, false, Some(ControlId(0x0056))),
            PointerDivert::Plain,
        );
        assert_eq!(
            remapped
                .redivert_change(reporting(false, false, None))
                .map(|change| change.remap),
            Some(None)
        );
        // Raw XY alone counts too: a raw-XY gesture source without it reports
        // no movement.
        assert!(
            armed
                .redivert_change(reporting(true, false, None))
                .is_some()
        );
    }

    #[test]
    fn a_change_that_kept_the_diversion_needs_no_write() {
        let pointer =
            ArmedReporting::pointer(CID, reporting(false, false, None), PointerDivert::Plain);
        assert_eq!(
            pointer.redivert_change(reporting(true, false, Some(ControlId(0x0052)))),
            None
        );
        // A keyboard key never writes raw XY, so raw XY does not matter.
        let key = ArmedReporting::keyboard(CID, reporting(false, false, None));
        assert_eq!(key.redivert_change(reporting(true, true, None)), None);
        assert!(key.redivert_change(reporting(false, false, None)).is_some());
    }
}
