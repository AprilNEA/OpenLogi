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

use std::collections::HashMap;
use std::mem::{Discriminant, discriminant};

use openlogi_core::microphone::{Microphone, MicrophoneChange, MicrophoneError};
use tracing::debug;

use super::{AppState, DeviceRecord, StateEvent, StateEvents};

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

/// The microphones from the latest snapshot, the writes still unanswered, and
/// the last refused write.
#[derive(Debug, Default)]
pub(crate) struct MicrophoneSession {
    list: Vec<Microphone>,
    failure: Option<Failure>,
    /// The newest unanswered write of each control.
    pending: HashMap<(String, Discriminant<MicrophoneChange>), PendingWrite>,
    next_write: u64,
}

/// A change sent to the agent and not answered yet.
#[derive(Debug, Clone, Copy)]
struct PendingWrite {
    write: u64,
    change: MicrophoneChange,
    /// Whether a snapshot arrived after the change was sent.
    snapshot_since: bool,
}

impl MicrophoneSession {
    /// Number a write of `change` to microphone `id` as the newest of its
    /// control.
    fn begin_write(&mut self, id: &str, change: MicrophoneChange) -> u64 {
        let write = self.next_write;
        self.next_write += 1;
        self.pending.insert(
            (id.to_owned(), discriminant(&change)),
            PendingWrite {
                write,
                change,
                snapshot_since: false,
            },
        );
        write
    }

    /// Settle `write` and return it. `None` when a newer write of the same
    /// control replaced it, so its answer no longer says anything.
    fn settle_write(&mut self, write: u64) -> Option<PendingWrite> {
        self.pending
            .extract_if(|_, pending| pending.write == write)
            .next()
            .map(|(_, pending)| pending)
    }
}

/// A write a microphone refused, kept until the next write to it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Failure {
    id: String,
    error: MicrophoneError,
}

impl AppState {
    /// The connected microphones, as the agent last read them.
    pub(crate) fn microphones(&self) -> &[Microphone] {
        &self.microphones.list
    }

    /// The microphone behind `record`, while it is connected: its reading,
    /// with every choice still being written in place of the value it
    /// replaces.
    pub(crate) fn microphone_for(&self, record: &DeviceRecord) -> Option<Microphone> {
        let mut microphone = self
            .microphones
            .list
            .iter()
            .find(|microphone| microphone_record_key(&microphone.id) == record.config_key)?
            .clone();
        for ((id, _), pending) in &self.microphones.pending {
            if *id == microphone.id
                && let Err(error) = microphone.controls.apply(pending.change)
            {
                // The agent refuses the write for the same reason.
                debug!(%error, change = ?pending.change, "a microphone lost the control being written");
            }
        }
        Some(microphone)
    }

    /// Why the last write to microphone `id` was refused, if it was.
    pub(crate) fn microphone_failure(&self, id: &str) -> Option<MicrophoneError> {
        self.microphones
            .failure
            .as_ref()
            .filter(|failure| failure.id == id)
            .map(|failure| failure.error)
    }

    /// Adopt the microphones a snapshot carries.
    pub(super) fn set_microphones(&mut self, microphones: &[Microphone]) -> StateEvents {
        // Also when the list is the same: the write and its undoing can share
        // one snapshot.
        for pending in self.microphones.pending.values_mut() {
            pending.snapshot_since = true;
        }
        if self.microphones.list == microphones {
            return StateEvents::none();
        }
        self.microphones.list = microphones.to_vec();
        StateEvent::HostMicrophonesChanged.into()
    }

    /// Ask the agent to apply `change` to microphone `id`.
    pub(crate) fn change_microphone(&mut self, id: &str, change: MicrophoneChange) -> StateEvents {
        self.microphones.failure.take_if(|failure| failure.id == id);
        let write = self.microphones.begin_write(id, change);
        let sent = self.send_ipc(crate::services::ipc::SetMicrophone {
            id: id.to_owned(),
            change,
            write,
        });
        if !sent {
            return self.apply_microphone_written(id.to_owned(), write, None);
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
        id: String,
        write: u64,
        result: Option<Result<Microphone, MicrophoneError>>,
    ) -> StateEvents {
        let Some(settled) = self.microphones.settle_write(write) else {
            return StateEvents::none();
        };
        match result {
            Some(Ok(_)) if settled.snapshot_since => {}
            Some(Ok(microphone)) => {
                if let Some(listed) = self
                    .microphones
                    .list
                    .iter_mut()
                    .find(|listed| listed.id == microphone.id)
                {
                    listed.controls.adopt(settled.change, &microphone.controls);
                }
            }
            Some(Err(error)) => self.microphones.failure = Some(Failure { id, error }),
            None => {}
        }
        StateEvent::HostMicrophonesChanged.into()
    }
}
