//! The spawn reflex: when the loop may bring the agent up itself.
//!
//! The agent is normally started by launchd; the GUI is the responder of last
//! resort when the socket stays down. The rule is all timing and no I/O,
//! driven by an explicit `now` so the tests can pin it, and reads the loop's
//! [`ConnectionState`] rather than mirroring it.

use std::time::{Duration, Instant};

use super::link::{ConnectionState, Outage};

/// Minimum gap between agent-launch attempts while the socket is unreachable.
/// Long enough that a missing or crash-looping binary can't be respawned in a
/// tight loop, short enough that a quit / crashed agent is recovered promptly.
pub(super) const SPAWN_RETRY_PERIOD: Duration = Duration::from_secs(30);

/// How long a *lost* connection must stay down before the reflex may fire.
/// Every cause of a warm loss has a better first responder — launchd's crash
/// respawn, the agent's self-exec on update, the quit the agent sends this GUI
/// before it leaves for good — and the reflex waits them out (~8 reconnect
/// attempts). A connection that never existed has no first responder; the
/// cold path fires on the first failure.
pub(super) const SPAWN_AFTER_LOSS: Duration = Duration::from_secs(2);

/// What the reflex remembers between turns: only when it last fired. Everything
/// else it decides on is the connection's own state.
pub(super) struct SpawnReflex {
    last_fired: Option<Instant>,
}

impl SpawnReflex {
    pub(super) const fn new() -> Self {
        Self { last_fired: None }
    }

    /// The trigger rule: fire immediately while cold, wait out the first
    /// responders after a loss, never at a newer agent, at most once per
    /// [`SPAWN_RETRY_PERIOD`].
    pub(super) fn should_fire(&self, state: &ConnectionState, now: Instant) -> bool {
        let ConnectionState::Down(down) = state else {
            return false;
        };
        if down.agent_is_newer {
            return false;
        }
        let waited = match down.outage {
            Outage::Cold => true,
            Outage::Lost => now.saturating_duration_since(down.since) >= SPAWN_AFTER_LOSS,
        };
        waited
            && self
                .last_fired
                .is_none_or(|t| now.saturating_duration_since(t) >= SPAWN_RETRY_PERIOD)
    }

    pub(super) fn fired(&mut self, now: Instant) {
        self.last_fired = Some(now);
    }
}

#[cfg(test)]
mod tests {
    use openlogi_ipc::client::{ConnectError, ProtocolSkew};

    use super::super::link::{ConnectionOwner, Down};
    use super::*;

    #[test]
    fn a_never_reached_agent_is_spawned_immediately() {
        let t0 = Instant::now();
        let owner = ConnectionOwner::cold(t0);
        assert!(SpawnReflex::new().should_fire(owner.state(), t0));
    }

    #[test]
    fn a_lost_connection_waits_out_the_first_responders() {
        // A supervised restart, a self-exec, or the agent's quit of this GUI
        // announce themselves within the grace window; the reflex must not
        // race them.
        let lost_at = Instant::now();
        let state = ConnectionState::Down(Down::new(Outage::Lost, lost_at));
        let reflex = SpawnReflex::new();
        assert!(!reflex.should_fire(&state, lost_at + Duration::from_secs(1)));
        assert!(reflex.should_fire(&state, lost_at + SPAWN_AFTER_LOSS));
    }

    #[test]
    fn a_live_newer_agent_is_never_spawned_at() {
        // Kickstart would no-op and a fresh copy exits as a duplicate; only
        // relaunching the GUI helps, so firing is pure churn.
        let t0 = Instant::now();
        let mut owner = ConnectionOwner::cold(t0);
        let reflex = SpawnReflex::new();
        owner
            .down_mut()
            .expect("cold is down")
            .connect_failed(&ConnectError::Skew(ProtocolSkew::AgentNewer {
                agent: u32::MAX,
            }));
        assert!(!reflex.should_fire(owner.state(), t0 + Duration::from_secs(120)));

        // The newer agent going away (it was quit or replaced) re-arms the
        // reflex on the next failed attempt.
        owner
            .down_mut()
            .expect("still down")
            .connect_failed(&std::io::Error::from(std::io::ErrorKind::ConnectionRefused).into());
        assert!(reflex.should_fire(owner.state(), t0 + Duration::from_secs(120)));
    }

    #[test]
    fn retries_are_rate_limited() {
        let t0 = Instant::now();
        let owner = ConnectionOwner::cold(t0);
        let mut reflex = SpawnReflex::new();
        reflex.fired(t0);
        assert!(!reflex.should_fire(owner.state(), t0 + Duration::from_secs(29)));
        assert!(reflex.should_fire(owner.state(), t0 + SPAWN_RETRY_PERIOD));
    }
}
