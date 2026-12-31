//! What a microphone's settings read and the writes to them.
//!
//! A choice waits for its answer in the [`DeviceRead`] of the connection it was
//! sent over. A reconnect or a new route ends it, and write numbers are never
//! used twice, so an answer from an earlier connection finds nothing waiting
//! for it.
//!
//! [`DeviceRead`]: super::DeviceRead

use std::fmt::Debug;
use std::sync::Arc;

use openlogi_core::hid::{DeviceRoute, HeadphoneVolume, MicBlend, MicGain, MicPattern};

use super::{DeviceReads, DeviceSetting, Reads, Reply, publish, query_key};
use crate::services::ipc::{
    Command, ReadHeadphoneVolume, ReadMicBlend, ReadMicGain, ReadMicMute, ReadMicPattern,
    SetHeadphoneVolume, SetMicBlend, SetMicGain, SetMicMute, SetMicPattern,
};
use crate::state::{ConfigKey, DeviceRecord, Load, StateEvent, WriteId};

/// Whether a microphone is muted, the one setting a device answers with a bare
/// `bool`.
pub(crate) type MicMute = bool;

pub(crate) trait MicSetting:
    DeviceSetting<Writes = Option<Choice<Self>>> + Copy + Debug
{
    fn write(self, route: DeviceRoute, key: ConfigKey, write: WriteId) -> Command;
}

/// A choice the microphone has not answered yet.
pub(crate) struct Choice<T> {
    write: WriteId,
    requested: Arc<T>,
    /// What the microphone last reported, or how its read stands while it has
    /// reported nothing. A read answered meanwhile lands here, because it can
    /// be from before the choice.
    confirmed: Load<Arc<T>>,
    /// The agent announced a change after the choice, so the answer can be
    /// older than the microphone's present value.
    reread: bool,
}

macro_rules! mic_settings {
    ($(
        $setting:ident {
            kind: $kind:literal,
            reads: $reads:ident,
            capability: $capability:ident,
            read: $read:ident,
            write: $write:ident { $field:ident },
        }
    )*) => {
        $(
            impl DeviceSetting for $setting {
                const KIND: &'static str = $kind;
                type Writes = Option<Choice<Self>>;

                fn supported(record: &DeviceRecord) -> bool {
                    record.capabilities.is_some_and(|caps| caps.$capability)
                }

                fn reads(reads: &DeviceReads) -> &Reads<Self> {
                    &reads.$reads
                }

                fn reads_mut(reads: &mut DeviceReads) -> &mut Reads<Self> {
                    &mut reads.$reads
                }

                fn request(route: DeviceRoute, reply: Reply<Self>) -> Command {
                    $read { route, reply }.into()
                }

                fn changed(key: ConfigKey) -> StateEvent {
                    StateEvent::MicrophoneChanged(key)
                }

                fn projected(
                    choice: &mut Self::Writes,
                    load: Load<Arc<Self>>,
                ) -> Load<Arc<Self>> {
                    let Some(choice) = choice else {
                        return load;
                    };
                    // A failed read says nothing about the value reported before it.
                    if load.is_ready() || !choice.confirmed.is_ready() {
                        choice.confirmed = load;
                    }
                    Load::Ready(choice.requested.clone())
                }
            }

            impl MicSetting for $setting {
                fn write(self, route: DeviceRoute, key: ConfigKey, write: WriteId) -> Command {
                    $write { route, $field: self, key, write }.into()
                }
            }
        )*

        impl DeviceReads {
            fn reread_microphone(&mut self, key: &ConfigKey, cause: Reread) {
                $(self.reread::<$setting>(key, cause);)*
            }

            /// Stop reading an offline microphone: nothing answers until it is
            /// back, and then it is read afresh. A choice it has not answered
            /// goes too, because it is not known to hold.
            pub(crate) fn retire_microphone(&mut self, key: &ConfigKey) {
                $(self.forget::<$setting>(key);)*
            }
        }
    };
}

mic_settings! {
    MicGain {
        kind: "mic-gain",
        reads: mic_gain,
        capability: mic_gain,
        read: ReadMicGain,
        write: SetMicGain { gain },
    }
    MicMute {
        kind: "mic-mute",
        reads: mic_mute,
        capability: mic_mute,
        read: ReadMicMute,
        write: SetMicMute { mute },
    }
    HeadphoneVolume {
        kind: "headphone-volume",
        reads: headphone_volume,
        capability: headphone_volume,
        read: ReadHeadphoneVolume,
        write: SetHeadphoneVolume { volume },
    }
    MicBlend {
        kind: "mic-blend",
        reads: mic_blend,
        capability: mic_blend,
        read: ReadMicBlend,
        write: SetMicBlend { blend },
    }
    MicPattern {
        kind: "mic-pattern",
        reads: mic_pattern,
        capability: mic_pattern,
        read: ReadMicPattern,
        write: SetMicPattern { pattern },
    }
}

/// Why every setting of a microphone is read again.
#[derive(Clone, Copy)]
enum Reread {
    /// Its page stays on screen.
    Followed,
    /// Its window came to the front.
    Refreshed,
    /// The agent announced a change on it.
    Announced,
}

impl DeviceReads {
    /// Show `value` as `key`'s setting until the microphone answers, and
    /// return the number to send the write with. It replaces an earlier
    /// choice, whose answer no longer counts.
    pub(crate) fn choose_microphone<T: MicSetting>(
        &mut self,
        key: &ConfigKey,
        value: T,
    ) -> WriteId {
        let write = WriteId::next();
        if let Some(read) = T::reads_mut(self).get_mut(key) {
            let requested = Arc::new(value);
            let shown = std::mem::replace(&mut read.load, Load::Ready(requested.clone()));
            let confirmed = read
                .writes
                .take()
                .map_or(shown, |earlier| earlier.confirmed);
            read.writes = Some(Choice {
                write,
                requested,
                confirmed,
                reread: false,
            });
        }
        write
    }

    /// Take the microphone's answer to the choice numbered `write`: the value
    /// it holds, or `None` when that is not known, and then it is read again.
    /// `false`, and nothing changes, when that choice waits for no answer.
    #[must_use]
    pub(crate) fn answer_microphone<T: MicSetting>(
        &mut self,
        key: &ConfigKey,
        write: WriteId,
        value: Option<T>,
    ) -> bool {
        let Some(read) = T::reads_mut(self).get_mut(key) else {
            return false;
        };
        let Some(choice) = read.writes.take_if(|choice| choice.write == write) else {
            return false;
        };
        let Some(value) = value.map(Arc::new) else {
            read.load = choice.confirmed;
            self.read_afresh::<T>(key);
            return true;
        };
        read.load = Load::Ready(value.clone());
        publish(self.client.as_ref(), key, Some(value));
        if choice.reread {
            self.read_afresh::<T>(key);
        }
        true
    }

    /// Read again those of `key`'s settings that have a value on screen. One
    /// with an unanswered choice is left out: its answer brings the value.
    pub(crate) fn follow_microphone(&mut self, key: &ConfigKey) {
        self.reread_microphone(key, Reread::Followed);
    }

    /// As [`Self::follow_microphone`], and those whose read gave up too.
    pub(crate) fn refresh_microphone(&mut self, key: &ConfigKey) {
        self.reread_microphone(key, Reread::Refreshed);
    }

    pub(super) fn microphone_announced(&mut self, key: &ConfigKey) {
        self.reread_microphone(key, Reread::Announced);
    }

    fn reread<T: MicSetting>(&mut self, key: &ConfigKey, cause: Reread) {
        let Some(read) = T::reads_mut(self).get_mut(key) else {
            return;
        };
        match (cause, &mut read.writes) {
            (Reread::Followed, None) if !read.load.is_ready() => {}
            (Reread::Followed | Reread::Refreshed, None) => {
                read.query.revalidate();
            }
            (Reread::Followed | Reread::Refreshed, Some(_)) => {}
            (Reread::Announced, Some(choice)) => choice.reread = true,
            (Reread::Announced, None) => self.read_afresh::<T>(key),
        }
    }

    /// Drops the answer to any read begun before.
    fn read_afresh<T: MicSetting>(&self, key: &ConfigKey) {
        if let Some(client) = &self.client {
            client.invalidate(query_key::<T>(key));
        }
    }
}
