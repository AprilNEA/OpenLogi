//! The one owner of what a microphone's settings read and of the writes to
//! them.
//!
//! Each setting of each connected microphone is one [`Connection`], whose
//! [`Reading`] says both what the microphone last reported and which choice
//! still waits for its answer. Every change to it goes through a `Reading`
//! method, so a reading and a pending write can not drift apart.
//!
//! A pending write lives inside the connection it was sent over. A reconnect
//! or a new route ends it, and write numbers are never used twice, so an
//! answer from an earlier connection finds nothing waiting for it.

use std::collections::BTreeMap;
use std::fmt::Debug;
use std::sync::Arc;

use gpui::{Context, Subscription};
use openlogi_core::device::Capabilities;
use openlogi_core::hid::{DeviceRoute, HeadphoneVolume, MicBlend, MicGain, MicPattern, WriteError};
use swr_core::{QueryOptions, Retry, SwrClient};
use swr_gpui::Query;
use tokio::sync::{mpsc, oneshot};

use super::{
    Cached, DeviceReads, READ_RETRY_POLICY, project_load, query_key, read_ipc, read_through,
    unsupported_error_is_permanent,
};
use crate::services::ipc::{
    Command, ReadHeadphoneVolume, ReadMicBlend, ReadMicGain, ReadMicMute, ReadMicPattern,
    SetHeadphoneVolume, SetMicBlend, SetMicGain, SetMicMute, SetMicPattern,
};
use crate::state::{AppState, DeviceKey, Load};

/// One setting of a microphone: how it is asked for and written, and where
/// its connections are kept.
pub(crate) trait MicSetting: 'static {
    type Value: Debug + Copy + PartialEq + Send + Sync + 'static;

    /// The setting in the query cache and in the log.
    const KIND: &'static str;

    fn supported(capabilities: Capabilities) -> bool;

    fn read(route: DeviceRoute, reply: oneshot::Sender<Result<Self::Value, WriteError>>)
    -> Command;

    fn write(route: DeviceRoute, value: Self::Value, key: DeviceKey, write: u64) -> Command;

    fn connections(reads: &MicrophoneReads) -> &Connections<Self::Value>;

    fn connections_mut(reads: &mut MicrophoneReads) -> &mut Connections<Self::Value>;
}

macro_rules! mic_settings {
    ($(
        $(#[$doc:meta])*
        $setting:ident {
            kind: $kind:literal,
            capability: $capability:ident,
            connections: $connections:ident,
            read: $read:ident,
            write: $write:ident { $field:ident: $value:ty },
        }
    )*) => {
        $(
            $(#[$doc])*
            pub(crate) struct $setting;

            impl MicSetting for $setting {
                type Value = $value;

                const KIND: &'static str = $kind;

                fn supported(capabilities: Capabilities) -> bool {
                    capabilities.$capability
                }

                fn read(
                    route: DeviceRoute,
                    reply: oneshot::Sender<Result<$value, WriteError>>,
                ) -> Command {
                    $read { route, reply }.into()
                }

                fn write(
                    route: DeviceRoute,
                    $field: $value,
                    key: DeviceKey,
                    write: u64,
                ) -> Command {
                    $write { route, $field, key, write }.into()
                }

                fn connections(reads: &MicrophoneReads) -> &Connections<$value> {
                    &reads.$connections
                }

                fn connections_mut(reads: &mut MicrophoneReads) -> &mut Connections<$value> {
                    &mut reads.$connections
                }
            }
        )*

        /// The settings of every microphone being read.
        #[derive(Default)]
        pub(crate) struct MicrophoneReads {
            next_write: u64,
            $($connections: Connections<$value>,)*
        }

        impl MicrophoneReads {
            /// `key`'s settings being read, whichever they are.
            fn settings(
                &mut self,
                key: &DeviceKey,
            ) -> impl Iterator<Item = &mut dyn AnyConnection> {
                [$(
                    self.$connections
                        .get_mut(key)
                        .map(|connection| connection as &mut dyn AnyConnection),
                )*]
                .into_iter()
                .flatten()
            }

            pub(super) fn keys(&self) -> impl Iterator<Item = &DeviceKey> {
                std::iter::empty()$(.chain(self.$connections.keys()))*
            }

            /// Forget `key`'s readings and the writes that wait for an answer.
            pub(super) fn remove(&mut self, key: &DeviceKey) {
                for setting in self.settings(key) {
                    setting.fence();
                }
                $(self.$connections.remove(key);)*
            }
        }
    };
}

mic_settings! {
    /// Input gain (field 1 of HID++ `0x8370`).
    Gain {
        kind: "mic-gain",
        capability: mic_gain,
        connections: gain,
        read: ReadMicGain,
        write: SetMicGain { gain: MicGain },
    }
    /// Mute (field 0 of HID++ `0x8370`), `true` when muted.
    Mute {
        kind: "mic-mute",
        capability: mic_mute,
        connections: mute,
        read: ReadMicMute,
        write: SetMicMute { mute: bool },
    }
    /// Headphone volume (HID++ `0x8360`).
    Volume {
        kind: "headphone-volume",
        capability: headphone_volume,
        connections: volume,
        read: ReadHeadphoneVolume,
        write: SetHeadphoneVolume { volume: HeadphoneVolume },
    }
    /// The mix of the microphone and the computer's sound (HID++ `0x8350`).
    Blend {
        kind: "mic-blend",
        capability: mic_blend,
        connections: blend,
        read: ReadMicBlend,
        write: SetMicBlend { blend: MicBlend },
    }
    /// Polar pattern (HID++ `0x8330`).
    Pattern {
        kind: "mic-pattern",
        capability: mic_pattern,
        connections: pattern,
        read: ReadMicPattern,
        write: SetMicPattern { pattern: MicPattern },
    }
}

type Connections<T> = BTreeMap<DeviceKey, Connection<T>>;

/// What is known of one setting over one connection.
#[derive(Debug, PartialEq)]
enum Reading<T> {
    /// No choice waits for its answer: what the last read told.
    Settled(Load<Arc<T>>),
    /// The choice numbered `write` waits for the microphone's answer.
    Writing {
        write: u64,
        requested: Arc<T>,
        /// What the microphone last reported. A read answered meanwhile lands
        /// here, because it can be from before the choice.
        confirmed: Load<Arc<T>>,
        /// The agent announced a change after the choice, so the answer can
        /// be older than the microphone's present value.
        reread: bool,
    },
}

/// What an answered choice leaves to do.
#[derive(Debug, PartialEq)]
enum Answered<T> {
    /// The microphone holds this value.
    Confirmed(Arc<T>),
    /// As `Confirmed`, but the microphone can have changed since.
    Outdated(Arc<T>),
    /// The microphone's value is not known.
    Refused,
}

impl<T> Reading<T> {
    /// What the controls show: an unanswered choice, else the last reading.
    fn load(&self) -> Load<Arc<T>> {
        match self {
            Self::Settled(load) => load.clone(),
            Self::Writing { requested, .. } => Load::Ready(requested.clone()),
        }
    }

    /// A read told `load`. Whether the controls show something else now.
    fn read(&mut self, load: Load<Arc<T>>) -> bool
    where
        T: PartialEq,
    {
        match self {
            Self::Settled(shown) if *shown == load => false,
            Self::Settled(shown) => {
                *shown = load;
                true
            }
            Self::Writing { confirmed, .. } => {
                *confirmed = load;
                false
            }
        }
    }

    /// The user chose `requested`, sent as `write`. It replaces an earlier
    /// choice, whose answer no longer counts.
    fn choose(&mut self, write: u64, requested: T) {
        let confirmed = match self {
            Self::Settled(load) => load,
            Self::Writing { confirmed, .. } => confirmed,
        };
        *self = Self::Writing {
            write,
            requested: Arc::new(requested),
            confirmed: std::mem::take(confirmed),
            reread: false,
        };
    }

    /// The microphone's answer to `write`, or `None` when that choice does
    /// not wait for one.
    fn answer(&mut self, write: u64, value: Option<T>) -> Option<Answered<T>> {
        let Self::Writing {
            write: pending,
            confirmed,
            reread,
            ..
        } = self
        else {
            return None;
        };
        if *pending != write {
            return None;
        }
        let Some(value) = value.map(Arc::new) else {
            *self = Self::Settled(std::mem::take(confirmed));
            return Some(Answered::Refused);
        };
        let answered = if *reread {
            Answered::Outdated(value.clone())
        } else {
            Answered::Confirmed(value.clone())
        };
        *self = Self::Settled(Load::Ready(value));
        Some(answered)
    }

    /// The agent announced a change on the microphone. Whether to read it
    /// now; an unanswered choice is read after its answer instead.
    fn announce(&mut self) -> bool {
        match self {
            Self::Settled(_) => true,
            Self::Writing { reread, .. } => {
                *reread = true;
                false
            }
        }
    }

    /// The microphone is on a new connection. A choice sent over the old one
    /// is not known to hold.
    fn reconnect(&mut self) {
        if let Self::Writing { confirmed, .. } = self {
            *self = Self::Settled(std::mem::take(confirmed));
        }
    }

    /// The user asked again for a reading that failed. Whether to read now.
    fn retry(&mut self) -> bool {
        let Self::Settled(load) = self else {
            return false;
        };
        if !load.is_ready() {
            *load = Load::Loading;
        }
        true
    }
}

/// One setting of one microphone, read over one route.
pub(crate) struct Connection<T: 'static> {
    route: DeviceRoute,
    /// The subscription this is. A callback of an earlier one is stale.
    flight: u64,
    reading: Reading<T>,
    client: SwrClient,
    query_key: (&'static str, &'static str, String),
    query: Query<Cached<T>, WriteError>,
    _observer: Subscription,
}

impl<T: Send + Sync + 'static> Connection<T> {
    /// Read the microphone, and drop the answer to any read begun before.
    fn read_afresh(&self) {
        self.client.invalidate(self.query_key.clone());
    }

    /// Hold `value` as what the microphone reads, and drop the answer to any
    /// read begun before.
    fn hold(&self, value: Cached<T>) {
        self.client
            .set::<_, Cached<T>, WriteError>(self.query_key.clone(), value);
    }
}

/// What happens to every setting of a microphone at once.
trait AnyConnection {
    /// Bring in a change nothing announced, if a value is on screen.
    fn follow(&self);
    /// Bring in a change nothing announced, also where a read gave up.
    fn refresh(&self);
    fn announced(&mut self);
    fn reconnected(&mut self);
    /// Drop the answer to any read begun before this connection ends.
    fn fence(&self);
}

impl<T: Send + Sync + 'static> AnyConnection for Connection<T> {
    fn follow(&self) {
        if matches!(self.reading, Reading::Settled(Load::Ready(_))) {
            self.query.revalidate();
        }
    }

    fn refresh(&self) {
        if matches!(self.reading, Reading::Settled(_)) {
            self.query.revalidate();
        }
    }

    fn announced(&mut self) {
        if self.reading.announce() {
            self.read_afresh();
        }
    }

    fn reconnected(&mut self) {
        self.reading.reconnect();
        self.read_afresh();
    }

    fn fence(&self) {
        self.hold(None);
    }
}

impl DeviceReads {
    /// Start reading a setting of `key`'s microphone, unless it is already
    /// read over `route`.
    pub(crate) fn ensure_microphone<S: MicSetting>(
        &mut self,
        key: DeviceKey,
        route: DeviceRoute,
        commands: mpsc::UnboundedSender<Command>,
        cx: &mut Context<AppState>,
    ) {
        if self
            .connection::<S>(&key)
            .is_some_and(|connection| connection.route == route)
        {
            return;
        }
        if let Some(earlier) = S::connections_mut(&mut self.microphones).remove(&key) {
            earlier.fence();
        }
        let Some((client, runtime)) = self.cache() else {
            return;
        };
        let flight = self.take_flight();
        let fetch_route = route.clone();
        let fetcher = Retry::new(
            runtime,
            move |_| {
                let commands = commands.clone();
                let route = fetch_route.clone();
                read_ipc(move |reply| S::read(route, reply), commands)
            },
            READ_RETRY_POLICY,
        )
        .retry_if(|error| !unsupported_error_is_permanent(error));
        let query_key = query_key(S::KIND, &key);
        let handle = client.subscribe(query_key.clone(), fetcher, QueryOptions::immutable());
        read_through(&client, S::KIND, &key, &handle);
        let query = Query::new(&client, handle, cx);
        let load = project_load(query.read(cx), unsupported_error_is_permanent);
        let observed_key = key.clone();
        let observer = cx.observe(query.state(), move |state, query_state, cx| {
            let load = project_load(query_state.read(cx), unsupported_error_is_permanent);
            state
                .apply_mic_setting_read::<S>(&observed_key, flight, load)
                .emit(cx);
        });
        S::connections_mut(&mut self.microphones).insert(
            key,
            Connection {
                route,
                flight,
                reading: Reading::Settled(load),
                client,
                query_key,
                query,
                _observer: observer,
            },
        );
    }

    /// Take what the query of the connection numbered `flight` read. `true`
    /// when the control now shows something else.
    #[must_use]
    pub(crate) fn read_microphone<S: MicSetting>(
        &mut self,
        key: &DeviceKey,
        flight: u64,
        load: Load<Arc<S::Value>>,
    ) -> bool {
        S::connections_mut(&mut self.microphones)
            .get_mut(key)
            .filter(|connection| connection.flight == flight)
            .is_some_and(|connection| connection.reading.read(load))
    }

    /// What the controls show for a setting of `key`'s microphone.
    #[must_use]
    pub(crate) fn microphone_load<S: MicSetting>(&self, key: &DeviceKey) -> Load<Arc<S::Value>> {
        self.connection::<S>(key)
            .map_or_default(|connection| connection.reading.load())
    }

    /// Show `value` as `key`'s setting until the microphone answers, and
    /// return the number to send the write with.
    pub(crate) fn choose_microphone<S: MicSetting>(
        &mut self,
        key: &DeviceKey,
        value: S::Value,
    ) -> u64 {
        let write = self.microphones.next_write;
        self.microphones.next_write = write.saturating_add(1);
        if let Some(connection) = S::connections_mut(&mut self.microphones).get_mut(key) {
            connection.reading.choose(write, value);
        }
        write
    }

    /// Take the microphone's answer to the choice numbered `write`: the value
    /// it holds, or `None` when that is not known, and then it is read again.
    /// `false`, and nothing changes, when that choice waits for no answer.
    #[must_use]
    pub(crate) fn answer_microphone<S: MicSetting>(
        &mut self,
        key: &DeviceKey,
        write: u64,
        value: Option<S::Value>,
    ) -> bool {
        let Some(connection) = S::connections_mut(&mut self.microphones).get_mut(key) else {
            return false;
        };
        match connection.reading.answer(write, value) {
            None => return false,
            Some(Answered::Confirmed(value)) => connection.hold(Some(value)),
            Some(Answered::Outdated(value)) => {
                connection.hold(Some(value));
                connection.read_afresh();
            }
            Some(Answered::Refused) => connection.read_afresh(),
        }
        true
    }

    /// Read a setting again whose read gave up.
    pub(crate) fn retry_microphone<S: MicSetting>(&mut self, key: &DeviceKey) {
        if let Some(connection) = S::connections_mut(&mut self.microphones).get_mut(key)
            && connection.reading.retry()
        {
            connection.query.revalidate();
        }
    }

    /// Read again those of `key`'s settings that have a value on screen. One
    /// with an unanswered choice is left out: its answer brings the value.
    pub(crate) fn follow_microphone(&mut self, key: &DeviceKey) {
        for setting in self.microphones.settings(key) {
            setting.follow();
        }
    }

    /// As [`Self::follow_microphone`], and those whose read gave up too.
    pub(crate) fn refresh_microphone(&mut self, key: &DeviceKey) {
        for setting in self.microphones.settings(key) {
            setting.refresh();
        }
    }

    /// The agent announced a change on `key`.
    pub(super) fn microphone_announced(&mut self, key: &DeviceKey) {
        for setting in self.microphones.settings(key) {
            setting.announced();
        }
    }

    /// `key` came back over the route it had. Nothing the earlier connection
    /// still answers counts, and every setting is read again.
    pub(crate) fn microphone_reconnected(&mut self, key: &DeviceKey) {
        for setting in self.microphones.settings(key) {
            setting.reconnected();
        }
    }

    fn connection<S: MicSetting>(&self, key: &DeviceKey) -> Option<&Connection<S::Value>> {
        S::connections(&self.microphones).get(key)
    }
}
