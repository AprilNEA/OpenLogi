//! USB microphones as the agent reports them, and the control writes the
//! settings app sends them.
//!
//! The agent re-reads every microphone about once a second and after each
//! write, so the list here is the device's own state; nothing is kept in
//! `config.toml`. Other apps, the system's sound settings and the microphone's
//! own buttons change the same controls, and a saved copy would fight them.
//!
//! A choice shows at once, over the reading, until its write is answered.
//! Writes run side by side, so their answers can arrive out of order. Each
//! write is numbered, and only the newest write of a control is answered. An
//! answer moves only the control it wrote: the rest of its reading can be
//! older than another write's.
//!
//! The snapshots arrive in the order the agent read the microphones, and the
//! agent publishes a write before it answers it. So an answer moves its
//! control only when no snapshot came after the choice. One that did may
//! already hold the write and a later change made on the microphone.
//!
//! One that did may also be older than the write. So the agent link reads the
//! state again after each successful write, and hands over that snapshot
//! before the answer. The reading under the choice is then never older than
//! the write.

use std::mem::discriminant;

use openlogi_core::microphone::{Microphone, MicrophoneChange, MicrophoneError};
use tracing::debug;

use super::{AppState, DeviceRecord, StateEvent, StateEvents, WriteId};

/// The key a microphone's device record is filed under. Device records and
/// the panel both derive it here, so they cannot disagree.
pub(crate) fn microphone_record_key(id: &str) -> String {
    format!("{RECORD_KEY_PREFIX}{id}")
}

const RECORD_KEY_PREFIX: &str = "microphone:";

impl DeviceRecord {
    /// Whether the host's audio stack lists and drives this microphone, as it
    /// does a Blue Yeti.
    ///
    /// The device kind cannot tell: a Yeti X is a microphone as well, but the
    /// HID inventory lists it and HID++ drives it.
    pub(crate) fn is_host_microphone(&self) -> bool {
        self.config_key.starts_with(RECORD_KEY_PREFIX)
    }
}

/// A disconnected microphone has no entry. A [`WriteId`] is never used twice, so
/// a new connection never accepts a previous connection's reply.
#[derive(Debug, Default)]
pub(crate) struct MicrophoneSession {
    connected: Vec<Connection>,
}

#[derive(Debug)]
struct Connection {
    confirmed: Microphone,
    /// Only controls with a write in progress or a refusal need an entry.
    controls: Vec<ControlState>,
}

#[derive(Debug, Clone, Copy)]
enum ControlState {
    Writing(PendingWrite),
    /// A snapshot arrived first. A refusal still matters, but the reply
    /// can no longer replace the reading.
    Refreshed(PendingWrite),
    Refused(MicrophoneError),
}

#[derive(Debug, Clone, Copy)]
struct PendingWrite {
    number: WriteId,
    change: MicrophoneChange,
}

impl ControlState {
    fn pending(self) -> Option<PendingWrite> {
        match self {
            Self::Writing(write) | Self::Refreshed(write) => Some(write),
            Self::Refused(_) => None,
        }
    }
}

impl MicrophoneSession {
    fn refresh(&mut self, microphones: &[Microphone]) -> StateEvents {
        // Even an identical snapshot can include a write and its undoing.
        for connection in &mut self.connected {
            for state in &mut connection.controls {
                if let ControlState::Writing(write) = *state {
                    *state = ControlState::Refreshed(write);
                }
            }
        }
        if self.connected.iter().map(|c| &c.confirmed).eq(microphones) {
            return StateEvents::none();
        }

        // Move each surviving connection's choices with its reading. Dropping
        // the others also drops their writes and refusals.
        let mut previous = std::mem::take(&mut self.connected);
        self.connected = microphones
            .iter()
            .map(|microphone| {
                let controls = previous
                    .iter()
                    .position(|c| c.confirmed.id == microphone.id)
                    .map_or_else(Vec::new, |index| previous.swap_remove(index).controls);
                Connection {
                    confirmed: microphone.clone(),
                    controls,
                }
            })
            .collect();
        StateEvent::HostMicrophonesChanged.into()
    }

    fn begin_write(&mut self, id: &str, change: MicrophoneChange) -> Option<WriteId> {
        let connection = self.connected.iter_mut().find(|c| c.confirmed.id == id)?;
        let number = WriteId::next();
        // A new choice clears the last refusal and replaces only its own control.
        connection.controls.retain(|state| {
            state
                .pending()
                .is_some_and(|write| discriminant(&write.change) != discriminant(&change))
        });
        connection
            .controls
            .push(ControlState::Writing(PendingWrite { number, change }));
        Some(number)
    }

    fn settle_write(
        &mut self,
        id: &str,
        number: WriteId,
        result: Option<Result<Microphone, MicrophoneError>>,
    ) -> StateEvents {
        if matches!(&result, Some(Ok(reading)) if reading.id != id) {
            return StateEvents::none();
        }
        let Some(connection) = self.connected.iter_mut().find(|c| c.confirmed.id == id) else {
            return StateEvents::none();
        };
        let Some(index) = connection
            .controls
            .iter()
            .position(|state| state.pending().is_some_and(|write| write.number == number))
        else {
            return StateEvents::none();
        };
        let settled = connection.controls.swap_remove(index);
        match (settled, result) {
            (ControlState::Writing(write), Some(Ok(reading))) => {
                connection
                    .confirmed
                    .controls
                    .adopt(write.change, &reading.controls);
            }
            (_, Some(Err(error))) => {
                connection
                    .controls
                    .retain(|state| state.pending().is_some());
                connection.controls.push(ControlState::Refused(error));
            }
            _ => {}
        }
        StateEvent::HostMicrophonesChanged.into()
    }
}

impl AppState {
    /// The connected microphones, as the agent last read them.
    pub(super) fn microphones(&self) -> Vec<Microphone> {
        self.microphones
            .connected
            .iter()
            .map(|c| c.confirmed.clone())
            .collect()
    }

    /// The microphone behind `record`, with unanswered choices over its reading.
    pub(crate) fn microphone_for(&self, record: &DeviceRecord) -> Option<Microphone> {
        let connection = self
            .microphones
            .connected
            .iter()
            .find(|c| microphone_record_key(&c.confirmed.id) == record.config_key.as_str())?;
        let mut microphone = connection.confirmed.clone();
        for pending in connection
            .controls
            .iter()
            .filter_map(|state| state.pending())
        {
            if let Err(error) = microphone.controls.apply(pending.change) {
                debug!(%error, change = ?pending.change, "a microphone lost the control being written");
            }
        }
        Some(microphone)
    }

    /// Why the last write to microphone `id` was refused, if it was.
    pub(crate) fn microphone_failure(&self, id: &str) -> Option<MicrophoneError> {
        let connection = self
            .microphones
            .connected
            .iter()
            .find(|c| c.confirmed.id == id)?;
        connection.controls.iter().find_map(|state| match state {
            ControlState::Refused(error) => Some(*error),
            _ => None,
        })
    }

    /// Adopt the microphones a snapshot carries.
    pub(super) fn set_microphones(&mut self, microphones: &[Microphone]) -> StateEvents {
        self.microphones.refresh(microphones)
    }

    /// Ask the agent to apply `change` to microphone `id`.
    pub(crate) fn change_microphone(&mut self, id: &str, change: MicrophoneChange) -> StateEvents {
        let Some(write) = self.microphones.begin_write(id, change) else {
            return StateEvents::none();
        };
        let sent = self.send_ipc(crate::services::ipc::SetMicrophone {
            id: id.to_owned(),
            change,
            write,
        });
        if !sent {
            return self.apply_microphone_written(id, write, None);
        }
        StateEvent::HostMicrophonesChanged.into()
    }

    /// Fold in the agent's answer to the [`Self::change_microphone`] numbered
    /// `write`: what the microphone read back for that control, or why it
    /// refused. `None` means the agent was unreachable. Either way the control
    /// shows the microphone's reading again, which is a snapshot's when one
    /// arrived after the choice. The answer to a write that a newer one
    /// replaced changes nothing.
    pub(crate) fn apply_microphone_written(
        &mut self,
        id: &str,
        write: WriteId,
        result: Option<Result<Microphone, MicrophoneError>>,
    ) -> StateEvents {
        self.microphones.settle_write(id, write, result)
    }
}
