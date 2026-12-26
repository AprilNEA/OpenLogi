//! Process activity gate for host HID access.
//!
//! The gate carries policy from a host lifecycle observer down to code that
//! may open a HID node or send a request. It contains no host integration of
//! its own, so the device layer remains portable and testable.

use thiserror::Error;
use tokio::sync::watch;

use crate::backend::BackendError;

/// The gate's refusal while host device I/O is suspended.
///
/// Only [`DeviceIoGate::ensure_allowed`] constructs one, so the check and its
/// wording live there; callers convert it into their own error with `?`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("host device I/O is suspended")]
pub struct IoSuspended(());

impl From<IoSuspended> for BackendError {
    fn from(error: IoSuspended) -> Self {
        Self::Backend(error.to_string())
    }
}

/// Non-blocking producer owned by the host lifecycle observer.
#[derive(Clone)]
pub struct DeviceIoSignal {
    sender: watch::Sender<DeviceIoState>,
}

/// Cheaply cloneable read capability for device-I/O producers.
#[derive(Clone)]
pub struct DeviceIoGate {
    receiver: watch::Receiver<DeviceIoState>,
    mouse_power_saving: watch::Sender<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeviceIoState {
    Allowed,
    Suspended,
}

/// Create an initially-open device-I/O gate.
#[must_use]
pub fn device_io_channel() -> (DeviceIoSignal, DeviceIoGate) {
    let (sender, receiver) = watch::channel(DeviceIoState::Allowed);
    let (mouse_power_saving, _) = watch::channel(false);
    (
        DeviceIoSignal { sender },
        DeviceIoGate {
            receiver,
            mouse_power_saving,
        },
    )
}

impl DeviceIoSignal {
    /// Close the gate without blocking the native lifecycle callback.
    ///
    /// Returns whether this call changed the published state.
    #[must_use]
    pub fn suspend(&self) -> bool {
        self.sender.send_if_modified(|state| {
            if *state == DeviceIoState::Suspended {
                return false;
            }
            *state = DeviceIoState::Suspended;
            true
        })
    }

    /// Reopen the gate after a user-visible resume.
    ///
    /// Returns whether this call changed the published state.
    #[must_use]
    pub fn resume(&self) -> bool {
        self.sender.send_if_modified(|state| {
            if *state == DeviceIoState::Allowed {
                return false;
            }
            *state = DeviceIoState::Allowed;
            true
        })
    }
}

impl DeviceIoGate {
    /// Publish mouse probe policy independently of suspend/resume events.
    pub fn set_mouse_power_saving(&self, enabled: bool) {
        self.mouse_power_saving
            .send_if_modified(|current| std::mem::replace(current, enabled) != enabled);
    }

    pub(crate) fn mouse_power_saving(&self) -> watch::Receiver<bool> {
        self.mouse_power_saving.subscribe()
    }

    /// Whether opening a node or sending a request is currently allowed.
    #[must_use]
    pub fn allows_io(&self) -> bool {
        *self.receiver.borrow() == DeviceIoState::Allowed
    }

    /// Refuse an open or a request while host device I/O is suspended.
    ///
    /// # Errors
    ///
    /// Returns [`IoSuspended`] while the gate is closed.
    pub fn ensure_allowed(&self) -> Result<(), IoSuspended> {
        if self.allows_io() {
            Ok(())
        } else {
            Err(IoSuspended(()))
        }
    }

    /// Wait for the next distinct gate transition.
    ///
    /// Returns the new allow-state, or `None` if the lifecycle producer was
    /// dropped.
    pub async fn changed(&mut self) -> Option<bool> {
        self.receiver.changed().await.ok()?;
        Some(self.allows_io())
    }

    /// Wait until the gate is open. Returns `false` if its producer disappears
    /// while it is closed.
    pub async fn wait_until_allowed(&mut self) -> bool {
        while !self.allows_io() {
            if self.changed().await.is_none() {
                return false;
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{BackendError, device_io_channel};

    #[tokio::test]
    async fn latest_transition_is_retained_and_duplicates_coalesce() {
        let (signal, mut gate) = device_io_channel();
        assert!(gate.allows_io());

        assert!(signal.suspend());
        assert!(!signal.suspend());
        gate.changed()
            .await
            .expect("the suspend transition should remain available");
        assert!(!gate.allows_io());
        tokio::time::timeout(Duration::from_millis(10), gate.changed())
            .await
            .expect_err("duplicate suspend publications must coalesce");

        assert!(signal.resume());
        assert!(gate.wait_until_allowed().await);
        assert!(gate.allows_io());
    }

    #[test]
    fn mouse_policy_reaches_existing_and_new_sessions_without_resuming_io() {
        let (signal, gate) = device_io_channel();
        let mut policy = gate.clone().mouse_power_saving();
        assert!(!*policy.borrow_and_update());
        assert!(signal.suspend());
        gate.set_mouse_power_saving(true);
        assert!(*policy.borrow_and_update());
        assert!(*gate.mouse_power_saving().borrow());
        gate.set_mouse_power_saving(true);
        assert_eq!(policy.has_changed().ok(), Some(false));
        gate.set_mouse_power_saving(false);
        assert!(!*policy.borrow_and_update());
        assert!(!gate.allows_io());
    }

    #[test]
    fn a_closed_gate_refuses_until_it_reopens() {
        let (signal, gate) = device_io_channel();
        gate.ensure_allowed()
            .expect("an open gate allows device I/O");

        assert!(signal.suspend());
        let refusal = gate
            .ensure_allowed()
            .expect_err("a suspended gate must refuse device I/O");
        assert!(matches!(
            BackendError::from(refusal),
            BackendError::Backend(message) if message == refusal.to_string()
        ));

        assert!(signal.resume());
        gate.ensure_allowed()
            .expect("a resumed gate allows device I/O again");
    }
}
