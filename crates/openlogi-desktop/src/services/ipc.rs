//! Agent IPC client.
//!
//! The agent owns all HID I/O, so the GUI never opens a HID device — it connects
//! to the agent's local socket and (a) keeps one
//! [`Agent::observe`](openlogi_ipc::Agent::observe) request open for the agent's
//! state, and (b) forwards "apply now" / "read" device commands. Both run on one
//! dedicated OS thread with a tokio runtime (the GPUI thread owns no async
//! runtime): results cross back over `mpsc` to the GPUI loop.
//!
//! There is no poll cadence to tune. `observe` carries a generation, and the
//! agent answers the moment its state differs from the one this client last saw,
//! so the GUI is told *when* to look instead of asking on a timer — and because
//! every answer is the complete state, a reconnect needs no resynchronisation:
//! ask again with generation 0 and the next answer is the whole truth.
//!
//! The connection is one [`link::ConnectionOwner`] over
//! [`link::ConnectionState`]: while up it owns the client, the generation
//! ledger, the observe call, and every in-flight RPC; while down it owns the
//! outage clock and what the window has been told about it. What is left to
//! time is failure. `launch::spawn_agent` brings the agent up when the socket stays
//! down — gated by [`reflex::SpawnReflex`], which fires immediately for an
//! agent that was never reachable but gives a lost connection
//! [`reflex::SPAWN_AFTER_LOSS`] first (the deliberate quits and the supervised
//! restarts announce themselves within that window) and never fires at a live
//! agent newer than this GUI. A lost connection is pushed to the GUI at once
//! as [`GuiUpdate::Reconnecting`], and an outage longer than
//! `link::UNREACHABLE_AFTER` as [`GuiUpdate::Unreachable`], so the window can
//! say so instead of waiting forever; from there [`RetryConnection`] relaunches
//! without waiting out the reflex. A dead agent is noticed the moment the
//! socket closes; a *hung* one is noticed when its hold window passes without
//! an answer.
//!
//! Device commands are transient: one that finds no connection is answered as
//! unavailable by the request itself ([`request::Request::deliver`]) and the
//! next snapshot repairs the panel. A config reload is not — `config.toml` has
//! already changed on disk and the agent must re-read it — but neither is it
//! urgent while no agent is running: an agent that starts reads the file anyway.
//! So a reload ([`ReloadConfig`], [`LoadConfig`]) is held as state rather than
//! dispatched: the loop delivers it over the next live connection and reports
//! the agent's verdict then. That is what keeps an app relaunch that outruns its
//! agent (every self-update does) from latching a "not applied" notice the
//! agent's arrival could never clear.

use std::time::{Duration, Instant};

use openlogi_core::hid::{
    BacklightState, DeviceRoute, DisableKeysState, Dpi, EasySwitchHosts, FnLockState,
    ForceSensingInfo, HeadphoneVolume, LightCommand, MicBlend, MicGain, MicPattern, PointerSpeed,
    ReportRateInfo, SidetoneLevel, WriteError,
};
use openlogi_core::microphone::{Microphone, MicrophoneError};
use openlogi_ipc::client::{self, ConnectError};
use openlogi_ipc::{
    AgentClient, AgentSnapshot, ClientKind, ConfigReloadError, PairingFailure, SavedConfigVerdict,
};
use tokio::sync::mpsc;
use tracing::{debug, warn};

use crate::state::{ConfigKey, FlowPairingRefusal, RemovalOrigin, WriteId};

mod launch;
mod link;
mod reflex;
mod request;

#[cfg(target_os = "macos")]
pub(crate) use launch::agent_binary_path;
use launch::spawn_agent;
use link::{ConnectionEvent, ConnectionOwner};
use reflex::SpawnReflex;
use request::LinkLost;
#[cfg(all(target_os = "macos", debug_assertions))]
pub use request::PollEventMonitor;
pub use request::{
    CancelFlowPairing, CancelPairing, Command, ConfirmFlowPairing, LoadConfig, PairDevice,
    PairFlowPeer, ReadBacklight, ReadDisableKeys, ReadDpi, ReadEasySwitchHosts, ReadFnLock,
    ReadForceSensing, ReadHeadphoneVolume, ReadMicBlend, ReadMicGain, ReadMicMute, ReadMicPattern,
    ReadOnboard, ReadPointerSpeed, ReadReportRate, ReadSidetone, ReadSmartShift, ReloadConfig,
    RenameEasySwitchHost, RequestAccessibilityPrompt, RetryConnection, SetBacklight,
    SetDisableKeys, SetDpi, SetFnLock, SetForceSensing, SetHeadphoneVolume, SetLight,
    SetLightManualPower, SetLighting, SetMicBlend, SetMicGain, SetMicMute, SetMicPattern,
    SetMicrophone, SetPointerSpeed, SetReportRate, SetSidetone, SetSmartShift, StartFlowPairing,
    StartPairing, StopFlowPairing, UnpairDevice,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DisableKeysRequestContext {
    pub(crate) key: ConfigKey,
    pub(crate) route: DeviceRoute,
    pub(crate) route_generation: u64,
    pub(crate) request_id: WriteId,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ConfigReloadContext {
    General,
    DisableKeys(DisableKeysRequestContext),
    /// An externally adopted file, independent of device routes.
    Reconciled(WriteId),
}

/// Retry unavailable connections and unanswered reloads, without polling a live
/// agent once every owed reload has an answer.
const RECONNECT_DELAY: Duration = Duration::from_millis(250);

/// What the client thread tells the GPUI loop.
pub enum GuiUpdate {
    /// As of a generation this client had not seen.
    Snapshot(Box<AgentSnapshot>),
    /// The agent may only be restarting — an update's self-exec, a supervised
    /// respawn — so the window keeps its last snapshot but stops presenting it as
    /// live. Sent once per lost connection; a snapshot or [`Self::Unreachable`]
    /// supersedes it.
    Reconnecting,
    /// No usable connection for `link::UNREACHABLE_AFTER`, so not just starting up;
    /// the window can say so instead of waiting forever. Never sent while a newer
    /// agent is the reason; a snapshot or [`Self::OutdatedGui`] supersedes it.
    Unreachable,
    /// The agent speaks a *newer* protocol — the app was updated on disk while this
    /// GUI kept running, and only a relaunch helps. Sent when an attempt finds one
    /// and not repeated until [`Self::Unreachable`] has superseded it.
    OutdatedGui,
    /// The typed failure reaches the GPUI state model instead of being reduced to a
    /// log line.
    LightCommandResult {
        /// The light that issued the command.
        key: ConfigKey,
        /// Monotonic; used to ignore stale results.
        request_id: WriteId,
        /// The control whose write produced this result.
        command: LightCommand,
        /// Agent acceptance or typed device failure.
        result: Result<(), WriteError>,
    },
    /// What a microphone read back after a control write, or why it refused
    /// it; `None` when the agent could not be reached. Answers
    /// [`SetMicrophone`].
    MicrophoneWritten {
        /// The microphone that was written.
        id: String,
        /// The [`SetMicrophone::write`] this answers.
        write: crate::state::WriteId,
        result: Option<Result<Microphone, MicrophoneError>>,
    },
    /// Result of a guarded Disable Keys replacement.
    DisableKeysWriteResult {
        context: DisableKeysRequestContext,
        result: Result<DisableKeysState, WriteError>,
    },
    /// Only a completed SmartShift write may start its confirmation read.
    SmartShiftWritten {
        key: ConfigKey,
        route: DeviceRoute,
        write: WriteId,
        result: Result<(), WriteError>,
    },
    /// Result of a plain config load, such as startup recovery.
    ConfigLoadResult {
        result: Result<(), ConfigReloadError>,
    },
    /// Whether the agent accepted the exact revision a GUI save wrote.
    ConfigReloadResult {
        context: ConfigReloadContext,
        result: Result<SavedConfigVerdict, ConfigReloadError>,
    },
    /// The device's verdict on a DPI write the GUI asked for: taken, or the
    /// typed refusal. Answers [`SetDpi`].
    DpiWritten {
        /// The device that was written.
        key: ConfigKey,
        /// Which write this answers: [`SetDpi::write`].
        write: crate::state::WriteId,
        /// The DPI that was written.
        dpi: Dpi,
        /// `Ok` once the device took `dpi`, or why it did not.
        result: Result<(), WriteError>,
    },
    /// What a keyboard reports after an Fn-lock write the GUI asked for: the
    /// state it took, or the typed refusal. Answers [`SetFnLock`].
    FnLockWritten {
        /// The keyboard that was written.
        key: ConfigKey,
        /// The local write this answers.
        write: crate::state::WriteId,
        /// The echoed state, or why the write did not land.
        result: Result<FnLockState, WriteError>,
    },
    /// What a mouse reports after a report-rate write the GUI asked for: the
    /// rate it took, or the typed refusal. Answers [`SetReportRate`].
    ReportRateWritten {
        /// The mouse that was written.
        key: ConfigKey,
        /// The local write this answers.
        write: crate::state::WriteId,
        /// The rate list belongs to the connection the write went out on, so an answer
        /// is stale once the mouse moves.
        route: DeviceRoute,
        /// The read-back, or why the write did not land.
        result: Result<ReportRateInfo, WriteError>,
    },
    /// What a mouse reports after a pointer-speed write the GUI asked for:
    /// the speed it took, or the typed refusal. Answers [`SetPointerSpeed`].
    PointerSpeedWritten {
        /// The mouse that was written.
        key: ConfigKey,
        /// The local write this answers.
        write: crate::state::WriteId,
        /// The read-back, or why the write did not land.
        result: Result<PointerSpeed, WriteError>,
    },
    /// What a headset confirms after a sidetone write the GUI asked for: the
    /// level it took, or the typed refusal. Answers [`SetSidetone`].
    SidetoneWritten {
        /// The headset that was written.
        key: ConfigKey,
        /// The local write this answers.
        write: crate::state::WriteId,
        /// The confirmed level, or why the write did not land.
        result: Result<SidetoneLevel, WriteError>,
    },
    /// What a microphone confirms after a gain write the GUI asked for: the
    /// gain it took, or the typed refusal. Answers [`SetMicGain`].
    MicGainWritten {
        /// The microphone that was written.
        key: DeviceKey,
        /// Which write this answers: [`SetMicGain::write`].
        write: crate::state::WriteId,
        /// The confirmed gain, or why the write did not land.
        result: Result<MicGain, WriteError>,
    },
    /// What a microphone confirms after a mute write the GUI asked for:
    /// whether it is muted now, or the typed refusal. Answers [`SetMicMute`].
    MicMuteWritten {
        /// The microphone that was written.
        key: DeviceKey,
        /// Which write this answers: [`SetMicMute::write`].
        write: crate::state::WriteId,
        /// The confirmed mute state, or why the write did not land.
        result: Result<bool, WriteError>,
    },
    /// What a microphone confirms after a headphone volume write the GUI
    /// asked for: the volume it took, or the typed refusal. Answers
    /// [`SetHeadphoneVolume`].
    HeadphoneVolumeWritten {
        /// The microphone that was written.
        key: DeviceKey,
        /// Which write this answers: [`SetHeadphoneVolume::write`].
        write: crate::state::WriteId,
        /// The confirmed volume, or why the write did not land.
        result: Result<HeadphoneVolume, WriteError>,
    },
    /// What a microphone confirms after a blend write the GUI asked for: the
    /// blend it took, or the typed refusal. Answers [`SetMicBlend`].
    MicBlendWritten {
        /// The microphone that was written.
        key: DeviceKey,
        /// Which write this answers: [`SetMicBlend::write`].
        write: crate::state::WriteId,
        /// The confirmed blend, or why the write did not land.
        result: Result<MicBlend, WriteError>,
    },
    /// What a microphone confirms after a polar pattern write the GUI asked
    /// for: the pattern it took, or the typed refusal. Answers
    /// [`SetMicPattern`].
    MicPatternWritten {
        /// The microphone that was written.
        key: DeviceKey,
        /// Which write this answers: [`SetMicPattern::write`].
        write: crate::state::WriteId,
        /// The confirmed pattern, or why the write did not land.
        result: Result<MicPattern, WriteError>,
    },
    /// What a force-sensing button reports after a press-force write the GUI
    /// asked for: the force it took, or the typed refusal. Answers
    /// [`SetForceSensing`].
    ForceSensingWritten {
        /// The device that was written.
        key: ConfigKey,
        /// Which write this answers: [`SetForceSensing::write`].
        write: crate::state::WriteId,
        /// The force that was written: [`SetForceSensing::force`].
        force: u16,
        /// A write the agent superseded before its turn answers with a plain read.
        result: Result<ForceSensingInfo, WriteError>,
    },
    /// What a keyboard reports after a backlight change the GUI asked for:
    /// the backlight it reads back, or the typed refusal. Answers
    /// [`SetBacklight`].
    BacklightWritten {
        /// The keyboard that was written.
        key: ConfigKey,
        /// An answer is stale once the keyboard moves, like
        /// [`Self::ReportRateWritten`]'s.
        route: DeviceRoute,
        /// Which change this answers: [`SetBacklight::write`].
        write: crate::state::WriteId,
        /// The read-back, or why the write did not land.
        result: Result<BacklightState, WriteError>,
    },
    /// What a device reports after an Easy-Switch host rename the GUI asked
    /// for: the slots it reads back, or the typed refusal. Answers
    /// [`RenameEasySwitchHost`].
    EasySwitchHostRenamed {
        /// The device that was written.
        key: ConfigKey,
        /// An answer is stale once the device moves, like
        /// [`Self::ReportRateWritten`]'s.
        route: DeviceRoute,
        /// Which rename this answers: [`RenameEasySwitchHost::write`].
        write: crate::state::WriteId,
        /// The read-back, or why the rename did not land.
        result: Result<EasySwitchHosts, WriteError>,
    },
    /// No session will ever appear in the observed state to explain the silence.
    /// Reported locally rather than faked as a session the agent never had.
    PairingUndeliverable(PairingFailure),
    /// The receiver is available for a new choice.
    PairingCancelled,
    /// The agent did not take a Flow pairing command, or could not be
    /// reached for it.
    FlowPairingRefused(FlowPairingRefusal),
    /// Whether the receiver let a pairing go. Answers [`UnpairDevice`].
    DeviceUnpaired {
        /// The pairing the receiver was asked to drop.
        route: DeviceRoute,
        /// What the removal was for.
        intent: UnpairIntent,
        result: Result<(), UnpairFailure>,
    },
}

/// Why the GUI asked a receiver to drop a pairing, which decides what the
/// answer changes locally.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UnpairIntent {
    /// The device's card and settings go once the receiver lets it go.
    Forget {
        /// The record the user asked to forget.
        record_key: crate::state::RecordKey,
        /// Where its settings live.
        config_key: Option<crate::state::SettingsKey>,
        /// Pairings still to drop after this one. The settings go only once
        /// the last of them is gone.
        pending: Vec<DeviceRoute>,
    },
    /// A leftover slot of a device that stays: nothing local changes, the next
    /// inventory simply no longer lists the slot.
    StalePairing {
        /// For a failure message.
        name: String,
        /// So only the window that asked opens the failure dialog.
        origin: RemovalOrigin,
    },
}

/// Why a forgotten device kept its receiver pairing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UnpairFailure {
    /// The agent refused, or the receiver failed the write.
    Refused(PairingFailure),
    /// No agent could be reached to ask.
    AgentUnreachable,
}

/// Handle the GUI holds to talk to the agent: a stream of state updates and a
/// sender for device commands. Pairing progress arrives through the same state
/// updates as everything else.
pub struct Handle {
    pub updates: mpsc::UnboundedReceiver<GuiUpdate>,
    pub commands: mpsc::UnboundedSender<Command>,
}

/// Spawn the IPC client thread. Returns immediately; the thread connects (and
/// reconnects) on its own.
#[must_use]
pub fn spawn() -> Handle {
    let (update_tx, updates) = mpsc::unbounded_channel();
    let (commands, mut cmd_rx) = mpsc::unbounded_channel::<Command>();

    let started = openlogi_core::worker::spawn("openlogi-ipc-client", move |runtime| {
        runtime.block_on(observe_loop(&mut System, &update_tx, &mut cmd_rx));
    });
    if let Err(error) = started {
        warn!(%error, "could not start the IPC client thread — agent state unavailable");
    }

    Handle { updates, commands }
}

/// The loop's only two effects on the world, behind one seam so the tests can
/// script them.
trait Effects {
    async fn connect(&mut self) -> Result<AgentClient, ConnectError>;
    fn spawn_agent(&mut self);
}

struct System;

impl Effects for System {
    async fn connect(&mut self) -> Result<AgentClient, ConnectError> {
        client::connect_as(ClientKind::Gui).await
    }

    fn spawn_agent(&mut self) {
        spawn_agent();
    }
}

/// Commands share the connection with `observe` — tarpc multiplexes requests,
/// and non-pairing commands run concurrently in `in_flight` so a slow or
/// sleeping device read never head-of-line blocks `observe` snapshots, config
/// reloads, or controls for other devices.
async fn observe_loop(
    effects: &mut impl Effects,
    update_tx: &mpsc::UnboundedSender<GuiUpdate>,
    cmd_rx: &mut mpsc::UnboundedReceiver<Command>,
) {
    let mut connection = ConnectionOwner::cold(Instant::now());
    let mut reflex = SpawnReflex::new();
    let mut owed = OwedReloads::default();
    let mut retry = ticker(RECONNECT_DELAY);
    loop {
        let woken = tokio::select! {
            event = connection.next_event() => Woken::Connection(event),
            cmd = cmd_rx.recv() => Woken::Command(cmd),
            _ = retry.tick(), if connection.is_down() || owed.retry_at.is_some() => Woken::Retry,
        };
        match woken {
            Woken::Connection(ConnectionEvent::Observed(Ok(Some(snapshot)))) => {
                connection.publish_state(snapshot, update_tx);
            }
            // The agent's heartbeat or a stale observe reply.
            Woken::Connection(ConnectionEvent::Observed(Ok(None))) => {}
            // Agent self-exec on update, or a crash. Reconnecting re-reads the whole state,
            // so nothing is lost.
            Woken::Connection(ConnectionEvent::Observed(Err(error))) => {
                debug!(%error, "observe failed — reconnecting");
                connection.lose(Instant::now(), update_tx).await;
            }
            Woken::Connection(ConnectionEvent::CommandFinished(Ok((generation, delivery)))) => {
                let _ = connection
                    .accept_reply(generation, delivery, update_tx, Instant::now())
                    .await;
            }
            Woken::Connection(ConnectionEvent::CommandFinished(Err(error))) => {
                if !error.is_cancelled() {
                    warn!(%error, "in-flight IPC command task failed");
                }
            }
            Woken::Command(None) => break, // GUI dropped the sender → shut down
            Woken::Command(Some(Command::ReloadConfig(reload))) => owed.save(reload),
            Woken::Command(Some(Command::LoadConfig(_))) => owed.load = true,
            // A live link has nothing to retry; a down one starts over as if cold — nobody
            // else is coming — so the reflex fires this turn if the connect fails, and the
            // window is owed a fresh verdict on a fresh outage clock.
            Woken::Command(Some(Command::RetryConnection(_))) => {
                if connection.is_down() {
                    connection.reset_cold(Instant::now());
                    reflex = SpawnReflex::new();
                    connection.ensure(effects, update_tx).await;
                }
            }
            Woken::Command(Some(cmd)) => {
                let pairing_transition =
                    matches!(cmd, Command::StartPairing(_) | Command::CancelPairing(_));
                let client = connection.ensure(effects, update_tx).await.cloned();
                if pairing_transition {
                    // Pairing transitions must reset the `observe` cursor
                    // before the next buffered snapshot can be delivered.
                    if cmd.run(client.as_ref(), update_tx).await.is_err() {
                        connection.lose(Instant::now(), update_tx).await;
                    } else {
                        connection.refresh_state();
                    }
                } else if let Err(cmd) = connection.spawn_command(cmd, update_tx) {
                    let _ = cmd.run(None, update_tx).await;
                }
            }
            Woken::Retry => {
                connection.ensure(effects, update_tx).await;
            }
        }
        // A held reload needs both a live link and an expired retry delay.
        if owed.deliver(&connection, update_tx).await.is_err() {
            connection.lose(Instant::now(), update_tx).await;
        }
        let now = Instant::now();
        if let Some(notice) = connection.down_mut().and_then(|down| down.notice(now)) {
            let _ = update_tx.send(notice);
        }
        if reflex.should_fire(connection.state(), now) {
            effects.spawn_agent();
            reflex.fired(now);
        }
    }
}

/// Each reload re-reads the file, so one owed reload stands for any number of
/// requests and is delivered again over the next live connection.
#[derive(Debug, Default)]
struct OwedReloads {
    load: bool,
    save: Option<ReloadConfig>,
    retry_at: Option<tokio::time::Instant>,
}

impl OwedReloads {
    /// The file is now at the revision of this save, and its chosen controls join
    /// the others. Each transaction still expects its own revision; a retry
    /// replaces only that transaction's expectation, not another device's pending
    /// receipt.
    fn save(&mut self, reload: ReloadConfig) {
        let ReloadConfig {
            chosen,
            revision,
            contexts,
        } = reload;
        let owed = self.save.get_or_insert_with(|| ReloadConfig {
            contexts: Vec::new(),
            ..Default::default()
        });
        owed.revision = revision;
        for context in contexts {
            match owed
                .contexts
                .iter_mut()
                .find(|owed| owed.context() == context.context())
            {
                Some(owed) => *owed = context,
                None => owed.contexts.push(context),
            }
        }
        for light in chosen {
            match owed
                .chosen
                .iter_mut()
                .find(|owed| owed.device == light.device)
            {
                Some(owed) => {
                    owed.power |= light.power;
                    owed.brightness |= light.brightness;
                    owed.temperature |= light.temperature;
                }
                None => owed.chosen.push(light),
            }
        }
    }

    /// The saved reload goes first: it takes the light values of the file as copies
    /// of what the lights reported, so a load of the same file after it replaces no
    /// change made on a light since. Only an agent answer retires the debt; a
    /// request failure preserves it even when the connection remains usable.
    async fn deliver(
        &mut self,
        connection: &ConnectionOwner,
        update_tx: &mpsc::UnboundedSender<GuiUpdate>,
    ) -> Result<(), LinkLost> {
        let Some(client) = connection.client() else {
            return Ok(());
        };
        if self
            .retry_at
            .is_some_and(|deadline| tokio::time::Instant::now() < deadline)
        {
            return Ok(());
        }
        self.retry_at = None;
        if let Some(reload) = self.save.clone() {
            if request::run(reload, Some(client), update_tx).await?
                == request::ReplyStatus::Unavailable
            {
                self.retry_at = Some(tokio::time::Instant::now() + RECONNECT_DELAY);
                return Ok(());
            }
            self.save = None;
        }
        if self.load {
            if request::run(LoadConfig, Some(client), update_tx).await?
                == request::ReplyStatus::Unavailable
            {
                self.retry_at = Some(tokio::time::Instant::now() + RECONNECT_DELAY);
                return Ok(());
            }
            self.load = false;
        }
        Ok(())
    }
}

enum Woken {
    Connection(ConnectionEvent),
    /// `None` once the GUI drops the sender.
    Command(Option<Command>),
    Retry,
}

/// *Delays* missed ticks instead of bursting them: while a connection is live
/// this arm is disabled for hours, and a fresh burst of backdated ticks on
/// reconnect would buy nothing.
fn ticker(period: Duration) -> tokio::time::Interval {
    let mut interval = tokio::time::interval(period);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    interval
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use std::sync::Mutex;

    use openlogi_core::config::{Config, ConfigRevision};
    use openlogi_core::hid::DeviceRoute;
    use openlogi_core::microphone::MicrophoneChange;
    use openlogi_ipc::testing::in_memory_agent;
    use openlogi_ipc::{
        AgentRequest, AgentResponse, AgentStatus, ChosenLight, ForegroundApps, InventoryHealth,
        Observation, PROTOCOL_VERSION, SavedConfig, SavedConfigVerdict,
    };
    use tokio::sync::oneshot;

    use super::*;
    use crate::services::assets::AssetResolver;
    use crate::state::tests::host_microphone::{BLUE_YETI_ID, yeti};
    use crate::state::{AppState, Sources};

    #[derive(Clone, Copy)]
    enum OnReload {
        Accept,
        FileChangedAfterSave,
        /// Close the connection without answering, as a dying agent does.
        Vanish,
    }

    fn scripted_agent(on_reload: OnReload) -> (AgentClient, Arc<AtomicUsize>) {
        let reloads = Arc::new(AtomicUsize::new(0));
        let vanish = Arc::new(tokio::sync::Notify::new());
        let counted = reloads.clone();
        let signal = vanish.clone();
        let client = in_memory_agent(
            move |request| {
                let counted = counted.clone();
                let signal = signal.clone();
                Box::pin(async move {
                    match request {
                        AgentRequest::ReloadConfig {} => Ok(reload_answer(
                            on_reload,
                            &counted,
                            &signal,
                            AgentResponse::ReloadConfig(Ok(())),
                        )
                        .await),
                        AgentRequest::ReloadSavedConfigWithVerdict { .. } => {
                            let verdict = match on_reload {
                                OnReload::FileChangedAfterSave => {
                                    SavedConfigVerdict::FileChangedAfterSave
                                }
                                OnReload::Accept | OnReload::Vanish => SavedConfigVerdict::Accepted,
                            };
                            Ok(reload_answer(
                                on_reload,
                                &counted,
                                &signal,
                                AgentResponse::ReloadSavedConfigWithVerdict(Ok(verdict)),
                            )
                            .await)
                        }
                        AgentRequest::ReadDpi { .. } => {
                            Ok(AgentResponse::ReadDpi(Err(WriteError::AmbiguousRawDevice)))
                        }
                        AgentRequest::Observe { .. } => std::future::pending().await,
                        other => panic!("the client loop sent an unexpected request: {other:?}"),
                    }
                })
            },
            async move { vanish.notified().await },
        );
        (client, reloads)
    }

    async fn reload_answer(
        on_reload: OnReload,
        counted: &AtomicUsize,
        signal: &tokio::sync::Notify,
        accepted: AgentResponse,
    ) -> AgentResponse {
        counted.fetch_add(1, Ordering::SeqCst);
        match on_reload {
            OnReload::Accept | OnReload::FileChangedAfterSave => accepted,
            OnReload::Vanish => {
                signal.notify_one();
                std::future::pending().await
            }
        }
    }

    struct ScriptedEffects {
        attempts: VecDeque<Result<AgentClient, ConnectError>>,
        launches: usize,
    }

    impl ScriptedEffects {
        fn answering(
            attempts: impl IntoIterator<Item = Result<AgentClient, ConnectError>>,
        ) -> Self {
            Self {
                attempts: attempts.into_iter().collect(),
                launches: 0,
            }
        }
    }

    impl Effects for ScriptedEffects {
        #[expect(
            clippy::unused_async_trait_impl,
            reason = "the trait is async for the real socket; the script answers from memory"
        )]
        async fn connect(&mut self) -> Result<AgentClient, ConnectError> {
            self.attempts.pop_front().unwrap_or_else(down)
        }

        fn spawn_agent(&mut self) {
            self.launches += 1;
        }
    }

    fn down() -> Result<AgentClient, ConnectError> {
        Err(std::io::Error::from(std::io::ErrorKind::ConnectionRefused).into())
    }

    fn some_route() -> DeviceRoute {
        DeviceRoute::Bolt {
            receiver_uid: "test-receiver".into(),
            slot: 1,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_deadline_does_not_retire_another_admitted_write() {
        let reading = Arc::new(tokio::sync::Notify::new());
        let writing = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let agent = in_memory_agent(
            {
                let reading = reading.clone();
                let writing = writing.clone();
                let release = release.clone();
                move |request| {
                    let reading = reading.clone();
                    let writing = writing.clone();
                    let release = release.clone();
                    Box::pin(async move {
                        match request {
                            AgentRequest::ReadSidetone { .. } => {
                                reading.notify_one();
                                std::future::pending().await
                            }
                            AgentRequest::SetDpi { .. } => {
                                writing.notify_one();
                                release.notified().await;
                                Ok(AgentResponse::SetDpi(Ok(())))
                            }
                            AgentRequest::Observe { .. } => std::future::pending().await,
                            other => panic!("unexpected request: {other:?}"),
                        }
                    })
                }
            },
            std::future::pending(),
        );
        let mut effects = ScriptedEffects::answering([Ok(agent)]);
        let (updates, mut received) = mpsc::unbounded_channel();
        let (commands, mut requests) = mpsc::unbounded_channel();
        let (reply, answer) = oneshot::channel();
        commands
            .send(
                ReadSidetone {
                    route: some_route(),
                    reply,
                }
                .into(),
            )
            .unwrap();
        let exercise = async {
            reading.notified().await;
            tokio::time::advance(std::time::Duration::from_secs(5)).await;
            commands
                .send(
                    SetDpi {
                        route: some_route(),
                        dpi: Dpi::new(1600),
                        key: ConfigKey::legacy_model("other-mouse"),
                        write: WriteId::next(),
                    }
                    .into(),
                )
                .unwrap();
            writing.notified().await;
            assert_eq!(answer.await.unwrap(), Err(WriteError::AgentUnavailable));
            release.notify_one();
            loop {
                match received.recv().await.unwrap() {
                    GuiUpdate::DpiWritten { result, .. } => {
                        assert_eq!(result, Ok(()));
                        break;
                    }
                    GuiUpdate::Reconnecting | GuiUpdate::Unreachable => {
                        panic!("a deadline retired a live connection")
                    }
                    _ => {}
                }
            }
        };
        tokio::select! {
            () = observe_loop(&mut effects, &updates, &mut requests) => panic!("loop ended"),
            () = exercise => {}
        }
        assert_eq!(effects.launches, 0);
    }

    async fn config_load_result(
        updates: &mut mpsc::UnboundedReceiver<GuiUpdate>,
    ) -> Result<(), ConfigReloadError> {
        loop {
            match updates.recv().await {
                Some(GuiUpdate::ConfigLoadResult { result }) => return result,
                Some(_) => {}
                None => panic!("the loop dropped its update channel"),
            }
        }
    }

    async fn saved_reload_verdict(
        updates: &mut mpsc::UnboundedReceiver<GuiUpdate>,
    ) -> Result<SavedConfigVerdict, ConfigReloadError> {
        loop {
            match updates.recv().await {
                Some(GuiUpdate::ConfigReloadResult {
                    context: ConfigReloadContext::General,
                    result,
                }) => return result,
                Some(_) => {}
                None => panic!("the loop dropped its update channel"),
            }
        }
    }

    async fn saved_reload_verdict_for(
        updates: &mut mpsc::UnboundedReceiver<GuiUpdate>,
        expected: ConfigReloadContext,
    ) -> Result<SavedConfigVerdict, ConfigReloadError> {
        loop {
            match updates.recv().await {
                Some(GuiUpdate::ConfigReloadResult { context, result }) if context == expected => {
                    return result;
                }
                Some(_) => {}
                None => panic!("the loop dropped its update channel"),
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_reload_requested_before_the_agent_is_up_waits_for_it() {
        // The relaunch after a self-update outruns its agent, and the state constructor
        // asks for a reload right away.
        let (agent, reloads) = scripted_agent(OnReload::Accept);
        let mut effects = ScriptedEffects::answering([down(), down(), Ok(agent)]);
        let (update_tx, mut updates) = mpsc::unbounded_channel();
        let (commands, mut cmd_rx) = mpsc::unbounded_channel();
        commands.send(LoadConfig.into()).unwrap();

        let verdict = tokio::select! {
            () = observe_loop(&mut effects, &update_tx, &mut cmd_rx) => {
                panic!("the loop ends only once the GUI hangs up")
            }
            verdict = config_load_result(&mut updates) => verdict,
        };

        assert_eq!(
            verdict,
            Ok(()),
            "the agent's own verdict is what reaches the GUI"
        );
        assert_eq!(reloads.load(Ordering::SeqCst), 1, "delivered exactly once");
        assert_eq!(
            effects.launches, 1,
            "holding the reload does not stall the spawn reflex"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_reload_the_agent_took_down_with_it_reaches_its_successor() {
        // An agent that dies mid-reload has applied nothing.
        let (dying, dying_reloads) = scripted_agent(OnReload::Vanish);
        let (successor, successor_reloads) = scripted_agent(OnReload::Accept);
        let mut effects = ScriptedEffects::answering([Ok(dying), Ok(successor)]);
        let (update_tx, mut updates) = mpsc::unbounded_channel();
        let (commands, mut cmd_rx) = mpsc::unbounded_channel();
        let context = DisableKeysRequestContext {
            key: ConfigKey::legacy_model("keyboard"),
            route: some_route(),
            route_generation: 3,
            request_id: WriteId::next(),
        };
        commands
            .send(ReloadConfig::disable_keys(context.clone(), ConfigRevision::of("saved")).into())
            .unwrap();

        let verdict = tokio::select! {
            () = observe_loop(&mut effects, &update_tx, &mut cmd_rx) => {
                panic!("the loop ends only once the GUI hangs up")
            }
            verdict = saved_reload_verdict_for(&mut updates, ConfigReloadContext::DisableKeys(context)) => verdict,
        };

        assert_eq!(
            verdict,
            Ok(SavedConfigVerdict::Accepted),
            "the lost attempt is never reported as a verdict"
        );
        assert_eq!(dying_reloads.load(Ordering::SeqCst), 1);
        assert_eq!(successor_reloads.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn unanswered_saved_and_plain_reloads_retry_without_retiring_the_link() {
        for saved in [true, false] {
            for server_rejects in [false, true] {
                let attempts = Arc::new(Mutex::new(Vec::new()));
                let recorded = attempts.clone();
                let agent = in_memory_agent(
                    move |request| {
                        let recorded = recorded.clone();
                        Box::pin(async move {
                            let answer = match request {
                                AgentRequest::ReloadSavedConfigWithVerdict { .. } if saved => {
                                    AgentResponse::ReloadSavedConfigWithVerdict(Ok(
                                        SavedConfigVerdict::Accepted,
                                    ))
                                }
                                AgentRequest::ReloadConfig {} if !saved => {
                                    AgentResponse::ReloadConfig(Ok(()))
                                }
                                AgentRequest::Observe { .. } => std::future::pending().await,
                                other => panic!("unexpected request: {other:?}"),
                            };
                            let attempt = {
                                let mut attempts = recorded.lock().unwrap();
                                attempts.push(tokio::time::Instant::now());
                                attempts.len()
                            };
                            if attempt <= 2 {
                                if server_rejects {
                                    return Err(tarpc::ServerError::new(
                                        std::io::ErrorKind::WouldBlock,
                                        "agent is busy".into(),
                                    ));
                                }
                                return std::future::pending().await;
                            }
                            Ok(answer)
                        })
                    },
                    std::future::pending(),
                );
                let mut effects = ScriptedEffects::answering([Ok(agent)]);
                let (update_tx, mut updates) = mpsc::unbounded_channel();
                let (commands, mut cmd_rx) = mpsc::unbounded_channel();
                let context = DisableKeysRequestContext {
                    key: ConfigKey::legacy_model("keyboard"),
                    route: some_route(),
                    route_generation: 3,
                    request_id: WriteId::next(),
                };
                let command = if saved {
                    ReloadConfig::disable_keys(context.clone(), ConfigRevision::of("saved")).into()
                } else {
                    LoadConfig.into()
                };
                commands.send(command).unwrap();
                let exercise = async {
                    loop {
                        match updates.recv().await.unwrap() {
                            GuiUpdate::ConfigReloadResult {
                                context: actual,
                                result,
                            } => {
                                assert!(saved);
                                assert_eq!(
                                    actual,
                                    ConfigReloadContext::DisableKeys(context.clone())
                                );
                                assert_eq!(result, Ok(SavedConfigVerdict::Accepted));
                                break;
                            }
                            GuiUpdate::ConfigLoadResult { result } => {
                                assert!(!saved);
                                assert_eq!(result, Ok(()));
                                break;
                            }
                            GuiUpdate::Reconnecting | GuiUpdate::Unreachable => {
                                panic!("an unanswered reload retired a live connection")
                            }
                            _ => {}
                        }
                    }
                };
                tokio::select! {
                    () = observe_loop(&mut effects, &update_tx, &mut cmd_rx) => panic!("loop ended"),
                    result = tokio::time::timeout(Duration::from_secs(25), exercise) => {
                        result.expect("an unanswered reload remains owed until the agent answers");
                    }
                }
                let attempts = attempts.lock().unwrap();
                assert_eq!(attempts.len(), 3);
                for pair in attempts.windows(2) {
                    assert!(
                        pair[1].duration_since(pair[0]) >= RECONNECT_DELAY,
                        "server rejection must not cause a tight retry loop"
                    );
                }
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn file_changed_after_save_reaches_the_general_context_over_ipc() {
        // This exercises tarpc's generated request and response enums, but over an
        // in-memory channel rather than the production `interprocess` local socket.
        let (agent, reloads) = scripted_agent(OnReload::FileChangedAfterSave);
        let mut effects = ScriptedEffects::answering([Ok(agent)]);
        let (update_tx, mut updates) = mpsc::unbounded_channel();
        let (commands, mut cmd_rx) = mpsc::unbounded_channel();
        commands
            .send(
                ReloadConfig {
                    revision: ConfigRevision::of("saved by the GUI"),
                    ..Default::default()
                }
                .into(),
            )
            .unwrap();

        let verdict = tokio::select! {
            () = observe_loop(&mut effects, &update_tx, &mut cmd_rx) => {
                panic!("the loop ends only once the GUI hangs up")
            }
            verdict = saved_reload_verdict(&mut updates) => verdict,
        };

        assert_eq!(verdict, Ok(SavedConfigVerdict::FileChangedAfterSave));
        assert_eq!(reloads.load(Ordering::SeqCst), 1, "delivered exactly once");
    }

    #[tokio::test(start_paused = true)]
    async fn saves_made_while_the_agent_is_down_reach_it_merged_and_before_the_load() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let recorded = seen.clone();
        let agent = in_memory_agent(
            move |request| {
                let recorded = recorded.clone();
                Box::pin(async move {
                    match request {
                        AgentRequest::ReloadSavedConfigWithVerdict { saved } => {
                            recorded.lock().unwrap().push(Some(saved));
                            Ok(AgentResponse::ReloadSavedConfigWithVerdict(Ok(
                                SavedConfigVerdict::Accepted,
                            )))
                        }
                        AgentRequest::ReloadConfig {} => {
                            recorded.lock().unwrap().push(None);
                            Ok(AgentResponse::ReloadConfig(Ok(())))
                        }
                        AgentRequest::Observe { .. } => std::future::pending().await,
                        other => panic!("the client loop sent an unexpected request: {other:?}"),
                    }
                })
            },
            std::future::pending(),
        );
        let chosen = |device: &str, power, brightness, temperature| ChosenLight {
            device: ConfigKey::legacy_model(device),
            power,
            brightness,
            temperature,
        };
        let mut effects = ScriptedEffects::answering([down(), Ok(agent)]);
        let (update_tx, mut updates) = mpsc::unbounded_channel();
        let (commands, mut cmd_rx) = mpsc::unbounded_channel();
        commands.send(LoadConfig.into()).unwrap();
        for (text, chosen) in [
            ("first", vec![chosen("glow", false, true, false)]),
            ("second", Vec::new()),
            (
                "third",
                vec![
                    chosen("glow", true, false, false),
                    chosen("beam", false, false, true),
                ],
            ),
        ] {
            let revision = ConfigRevision::of(text);
            commands
                .send(
                    ReloadConfig {
                        chosen,
                        revision,
                        ..Default::default()
                    }
                    .into(),
                )
                .unwrap();
        }

        let verdicts = tokio::select! {
            () = observe_loop(&mut effects, &update_tx, &mut cmd_rx) => {
                panic!("the loop ends only once the GUI hangs up")
            }
            verdicts = async {
                let owed = (
                    saved_reload_verdict(&mut updates).await,
                    config_load_result(&mut updates).await,
                );
                // A delivered reload is no longer owed, so the next save goes out alone.
                commands.send(ReloadConfig::default().into()).unwrap();
                let next = saved_reload_verdict(&mut updates).await;
                (owed, next)
            } => verdicts,
        };

        assert_eq!(
            verdicts,
            (
                (Ok(SavedConfigVerdict::Accepted), Ok(())),
                Ok(SavedConfigVerdict::Accepted)
            )
        );
        assert_eq!(
            *seen.lock().unwrap(),
            [
                Some(SavedConfig {
                    revision: ConfigRevision::of("third"),
                    chosen: vec![
                        chosen("glow", true, true, false),
                        chosen("beam", false, false, true),
                    ],
                }),
                None,
                Some(SavedConfig::default()),
            ],
            "one saved reload with every chosen control, then the load, then the next save"
        );
    }

    #[test]
    fn owed_saves_merge_their_chosen_controls_by_light_at_the_latest_revision() {
        let chosen = |device: &str, power, brightness, temperature| ChosenLight {
            device: ConfigKey::legacy_model(device),
            power,
            brightness,
            temperature,
        };
        let save = |text: &str, chosen| ReloadConfig {
            chosen,
            revision: ConfigRevision::of(text),
            ..Default::default()
        };
        // A save that chose nothing is still a save to deliver.
        let mut owed = OwedReloads::default();
        owed.save(save("first", Vec::new()));
        assert_eq!(
            owed.save,
            Some(ReloadConfig {
                revision: ConfigRevision::of("first"),
                chosen: Vec::new(),
                ..Default::default()
            })
        );
        owed.save(save("second", vec![chosen("glow", true, true, true)]));
        owed.save(save(
            "third",
            vec![
                chosen("glow", false, false, false),
                chosen("beam", false, false, true),
            ],
        ));
        assert_eq!(
            owed.save,
            Some(ReloadConfig {
                revision: ConfigRevision::of("third"),
                chosen: vec![
                    chosen("glow", true, true, true),
                    chosen("beam", false, false, true),
                ],
                ..Default::default()
            })
        );
        assert!(!owed.load);
    }

    #[test]
    fn regression_coalesced_reload_must_not_accept_an_earlier_revision() {
        let context = DisableKeysRequestContext {
            key: ConfigKey::legacy_model("keyboard-a"),
            route: some_route(),
            route_generation: 3,
            request_id: WriteId::next(),
        };
        let mut owed = OwedReloads::default();
        owed.save(ReloadConfig::disable_keys(
            context.clone(),
            ConfigRevision::of("policy A saved"),
        ));
        // A later save may have refreshed an external edit that replaced A.
        // Acceptance of B says nothing about the earlier context's revision.
        owed.save(ReloadConfig {
            revision: ConfigRevision::of("policy B after external edit"),
            ..Default::default()
        });
        let reload = owed.save.unwrap();
        let (updates, mut received) = mpsc::unbounded_channel();
        request::Request::deliver(reload, Ok(Ok(SavedConfigVerdict::Accepted)), &updates);
        let mut observed = false;
        while let Ok(update) = received.try_recv() {
            if let GuiUpdate::ConfigReloadResult {
                context: ConfigReloadContext::DisableKeys(actual),
                result,
            } = update
            {
                assert_eq!(actual, context);
                observed = true;
                assert_eq!(result.unwrap(), SavedConfigVerdict::FileChangedAfterSave);
            }
        }
        assert!(
            observed,
            "earlier context must receive a reconciliation verdict"
        );
    }

    #[test]
    fn coalesced_reconciliation_only_accepts_its_own_revision() {
        let first = WriteId::next();
        let second = WriteId::next();
        let mut owed = OwedReloads::default();
        owed.save(ReloadConfig::reconciled(
            first,
            ConfigRevision::of("adopted R3"),
        ));
        owed.save(ReloadConfig::reconciled(
            second,
            ConfigRevision::of("adopted R4"),
        ));
        let reload = owed.save.expect("one batched reload");
        let (updates, mut received) = mpsc::unbounded_channel();
        request::Request::deliver(reload, Ok(Ok(SavedConfigVerdict::Accepted)), &updates);
        for (expected_id, expected_verdict) in [
            (first, SavedConfigVerdict::FileChangedAfterSave),
            (second, SavedConfigVerdict::Accepted),
        ] {
            let Ok(GuiUpdate::ConfigReloadResult { context, result }) = received.try_recv() else {
                panic!("each adoption receives its own verdict");
            };
            assert_eq!(context, ConfigReloadContext::Reconciled(expected_id));
            assert_eq!(result.unwrap(), expected_verdict);
        }
        assert!(received.try_recv().is_err());
    }

    #[test]
    fn owed_saves_preserve_each_transaction_context_at_the_latest_file_revision() {
        let context = DisableKeysRequestContext {
            key: ConfigKey::legacy_model("keyboard"),
            route: some_route(),
            route_generation: 3,
            request_id: WriteId::next(),
        };
        let mut owed = OwedReloads::default();
        owed.save(ReloadConfig::disable_keys(
            context.clone(),
            ConfigRevision::of("first"),
        ));
        let chosen = ChosenLight {
            device: ConfigKey::legacy_model("light"),
            power: true,
            brightness: false,
            temperature: false,
        };
        owed.save(ReloadConfig {
            chosen: vec![chosen.clone()],
            revision: ConfigRevision::of("second"),
            ..Default::default()
        });
        owed.save(ReloadConfig::disable_keys(
            context.clone(),
            ConfigRevision::of("third"),
        ));
        let reload = owed.save.expect("one coalesced reload");
        assert_eq!(reload.revision, ConfigRevision::of("third"));
        assert_eq!(reload.chosen, [chosen]);
        assert_eq!(
            reload.contexts,
            [
                request::SavedReloadContext::DisableKeys {
                    context: context.clone(),
                    revision: ConfigRevision::of("third"),
                },
                request::SavedReloadContext::General
            ]
        );
        let (updates, mut received) = mpsc::unbounded_channel();
        request::Request::deliver(reload, Ok(Ok(SavedConfigVerdict::Accepted)), &updates);
        assert!(
            matches!(received.try_recv(), Ok(GuiUpdate::ConfigReloadResult {
            context: ConfigReloadContext::DisableKeys(actual),
            result: Ok(SavedConfigVerdict::Accepted)
        }) if actual == context)
        );
        assert!(matches!(
            received.try_recv(),
            Ok(GuiUpdate::ConfigReloadResult {
                context: ConfigReloadContext::General,
                result: Ok(SavedConfigVerdict::Accepted)
            })
        ));
        assert!(
            received.try_recv().is_err(),
            "a duplicate context is answered only once"
        );
    }

    #[test]
    fn coalesced_reload_keeps_per_device_verdicts_and_preserves_failures() {
        let first = DisableKeysRequestContext {
            key: ConfigKey::legacy_model("keyboard-a"),
            route: some_route(),
            route_generation: 3,
            request_id: WriteId::next(),
        };
        let second = DisableKeysRequestContext {
            key: ConfigKey::legacy_model("keyboard-b"),
            route: DeviceRoute::Bolt {
                receiver_uid: "test-receiver".into(),
                slot: 2,
            },
            ..first.clone()
        };
        for same_revision in [false, true] {
            let mut owed = OwedReloads::default();
            owed.save(ReloadConfig::disable_keys(
                first.clone(),
                ConfigRevision::of(if same_revision { "latest" } else { "earlier" }),
            ));
            owed.save(ReloadConfig::disable_keys(
                second.clone(),
                ConfigRevision::of("latest"),
            ));
            owed.save(ReloadConfig {
                revision: ConfigRevision::of("latest"),
                ..Default::default()
            });
            let reload = owed.save.expect("one coalesced reload");
            for verdict in [
                Ok(SavedConfigVerdict::Accepted),
                Ok(SavedConfigVerdict::FileChangedAfterSave),
                Err(ConfigReloadError {
                    message: "invalid config".into(),
                }),
            ] {
                let (updates, mut received) = mpsc::unbounded_channel();
                request::Request::deliver(reload.clone(), Ok(verdict.clone()), &updates);
                let first_verdict = if !same_revision && verdict == Ok(SavedConfigVerdict::Accepted)
                {
                    Ok(SavedConfigVerdict::FileChangedAfterSave)
                } else {
                    verdict.clone()
                };
                for (expected_context, expected_result) in [
                    (
                        ConfigReloadContext::DisableKeys(first.clone()),
                        first_verdict,
                    ),
                    (
                        ConfigReloadContext::DisableKeys(second.clone()),
                        verdict.clone(),
                    ),
                    (ConfigReloadContext::General, verdict.clone()),
                ] {
                    let GuiUpdate::ConfigReloadResult { context, result } =
                        received.try_recv().unwrap()
                    else {
                        panic!("expected a saved-reload verdict");
                    };
                    assert_eq!(context, expected_context);
                    assert_eq!(result, expected_result);
                }
                assert!(received.try_recv().is_err(), "one result per recipient");
            }
            let (updates, mut received) = mpsc::unbounded_channel();
            request::Request::deliver(reload, Err(request::Unavailable), &updates);
            assert!(
                received.try_recv().is_err(),
                "transport failure must not acknowledge any save"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn coalesced_device_saves_deliver_independent_receipts_after_reconnect() {
        let (agent, reloads) = scripted_agent(OnReload::Accept);
        let mut effects = ScriptedEffects::answering([down(), Ok(agent)]);
        let (update_tx, mut updates) = mpsc::unbounded_channel();
        let (commands, mut cmd_rx) = mpsc::unbounded_channel();
        let first = DisableKeysRequestContext {
            key: ConfigKey::legacy_model("keyboard-a"),
            route: some_route(),
            route_generation: 3,
            request_id: WriteId::next(),
        };
        let second = DisableKeysRequestContext {
            key: ConfigKey::legacy_model("keyboard-b"),
            route: DeviceRoute::Bolt {
                receiver_uid: "test-receiver".into(),
                slot: 2,
            },
            ..first.clone()
        };
        for (context, text) in [
            (first.clone(), "first save"),
            (second.clone(), "second save"),
        ] {
            commands
                .send(ReloadConfig::disable_keys(context, ConfigRevision::of(text)).into())
                .unwrap();
        }
        let verdicts = tokio::select! {
            () = observe_loop(&mut effects, &update_tx, &mut cmd_rx) => panic!("client stopped"),
            verdicts = async {
                let first = saved_reload_verdict_for(&mut updates, ConfigReloadContext::DisableKeys(first)).await;
                let second = saved_reload_verdict_for(&mut updates, ConfigReloadContext::DisableKeys(second)).await;
                (first, second)
            } => verdicts,
        };
        assert_eq!(
            verdicts,
            (
                Ok(SavedConfigVerdict::FileChangedAfterSave),
                Ok(SavedConfigVerdict::Accepted)
            )
        );
        assert_eq!(
            reloads.load(Ordering::SeqCst),
            1,
            "batching still sends one RPC"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_read_while_the_agent_is_down_is_answered_unavailable() {
        // A read cannot wait for an agent the way a reload does: the panel is showing a
        // spinner for it.
        let mut effects = ScriptedEffects::answering([]);
        let (update_tx, _updates) = mpsc::unbounded_channel();
        let (commands, mut cmd_rx) = mpsc::unbounded_channel();
        let (reply, answer) = oneshot::channel();
        commands
            .send(
                ReadDpi {
                    route: some_route(),
                    reply,
                }
                .into(),
            )
            .unwrap();

        let answer = tokio::select! {
            () = observe_loop(&mut effects, &update_tx, &mut cmd_rx) => {
                panic!("the loop ends only once the GUI hangs up")
            }
            answer = answer => answer.expect("every read is answered"),
        };

        assert!(matches!(answer, Err(WriteError::AgentUnavailable)));
    }

    #[tokio::test(start_paused = true)]
    async fn a_command_brings_the_link_up_and_carries_the_agents_answer() {
        let (agent, _) = scripted_agent(OnReload::Accept);
        let mut effects = ScriptedEffects::answering([Ok(agent)]);
        let (update_tx, _updates) = mpsc::unbounded_channel();
        let (commands, mut cmd_rx) = mpsc::unbounded_channel();
        let (reply, answer) = oneshot::channel();
        commands
            .send(
                ReadDpi {
                    route: some_route(),
                    reply,
                }
                .into(),
            )
            .unwrap();

        let answer = tokio::select! {
            () = observe_loop(&mut effects, &update_tx, &mut cmd_rx) => {
                panic!("the loop ends only once the GUI hangs up")
            }
            answer = answer => answer.expect("every read is answered"),
        };

        assert!(matches!(answer, Err(WriteError::AmbiguousRawDevice)));
        assert_eq!(effects.launches, 0, "a reachable agent is never spawned at");
    }

    #[tokio::test(start_paused = true)]
    async fn a_retry_launches_the_agent_without_waiting_out_the_reflex() {
        // The reflex fired for this cold start and would not fire again for
        // `SPAWN_RETRY_PERIOD`. The user's Retry must not wait that out.
        let mut effects = ScriptedEffects::answering([]);
        let (update_tx, _updates) = mpsc::unbounded_channel();
        let (commands, mut cmd_rx) = mpsc::unbounded_channel();

        tokio::select! {
            () = observe_loop(&mut effects, &update_tx, &mut cmd_rx) => {
                panic!("the loop ends only once the GUI hangs up")
            }
            // Retry between two reconnect ticks, so only the retry can launch.
            () = async {
                tokio::time::sleep(RECONNECT_DELAY / 2).await;
                commands.send(RetryConnection.into()).unwrap();
                tokio::time::sleep(RECONNECT_DELAY / 4).await;
            } => {}
        }

        assert_eq!(
            effects.launches, 2,
            "one launch for the cold start, and one for the retry"
        );
    }

    /// The tests tell snapshots apart by the camera flag.
    pub(super) fn snapshot(camera_active: bool) -> AgentSnapshot {
        AgentSnapshot {
            status: AgentStatus {
                accessibility_granted: true,
                hook_installed: true,
                launch_at_login: false,
                inventory: InventoryHealth::Ready,
                protocol_version: PROTOCOL_VERSION,
                agent_version: "observe-loop-test".to_owned(),
                input_monitoring_granted: true,
                hid_open_failures: false,
                secure_input: openlogi_ipc::SecureInput::Off,
                virtual_keyboard: openlogi_ipc::VirtualKeyboardStatus::Unsupported,
            },
            inventory: Vec::new(),
            standalone: Vec::new(),
            camera_active,
            pairing: None,
            foreground: ForegroundApps::default(),
            lights: Vec::new(),
            flow: openlogi_ipc::FlowStatus::default(),
            config_revision: openlogi_core::config::ConfigRevision::default(),
            microphones: Vec::new(),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn cancellation_discards_an_observation_buffered_before_cleanup() {
        let calls = Arc::new(AtomicUsize::new(0));
        let old_started = Arc::new(tokio::sync::Notify::new());
        let release_old = Arc::new(tokio::sync::Notify::new());
        let old_answered = Arc::new(tokio::sync::Notify::new());
        let started = old_started.clone();
        let agent = in_memory_agent(
            move |request| {
                let calls = calls.clone();
                let started = started.clone();
                let release = release_old.clone();
                let answered = old_answered.clone();
                Box::pin(async move {
                    match request {
                        AgentRequest::Observe { .. } => {
                            let call = calls.fetch_add(1, Ordering::SeqCst);
                            if call > 2 {
                                return std::future::pending().await;
                            }
                            let mut state = snapshot(false);
                            if call < 2 {
                                state.pairing = Some(openlogi_ipc::PairingPhase::Searching);
                            }
                            if call == 1 {
                                started.notify_one();
                                release.notified().await;
                                answered.notify_one();
                            }
                            Ok(AgentResponse::Observe(Observation {
                                generation: call as u64 + 1,
                                snapshot: state,
                            }))
                        }
                        AgentRequest::CancelPairing {} => {
                            release.notify_one();
                            answered.notified().await;
                            Ok(AgentResponse::CancelPairing(Ok(())))
                        }
                        other => panic!("unexpected request: {other:?}"),
                    }
                })
            },
            std::future::pending(),
        );
        let mut effects = ScriptedEffects::answering([Ok(agent)]);
        let (update_tx, mut updates) = mpsc::unbounded_channel();
        let (commands, mut cmd_rx) = mpsc::unbounded_channel();
        tokio::select! {
            () = observe_loop(&mut effects, &update_tx, &mut cmd_rx) => panic!("client stopped"),
            () = async {
                assert!(matches!(updates.recv().await, Some(GuiUpdate::Snapshot(_))));
                old_started.notified().await;
                commands.send(CancelPairing.into()).unwrap();
                assert!(matches!(updates.recv().await, Some(GuiUpdate::PairingCancelled)));
                let Some(GuiUpdate::Snapshot(current)) = updates.recv().await else { panic!("expected current state"); };
                assert_eq!(current.pairing, None, "a stale active phase must not replace cancellation completion");
            } => {}
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_newer_snapshot_reaches_the_window_and_a_heartbeat_does_not() {
        // The agent answers the hold elapsing with the generation the client
        // already has. That keeps the link alive and must not repaint a
        // window that is already current.
        let answers = Arc::new(Mutex::new(VecDeque::from([
            (1, snapshot(false)),
            (1, snapshot(false)),
            (2, snapshot(true)),
        ])));
        let agent = in_memory_agent(
            move |request| {
                let answers = answers.clone();
                Box::pin(async move {
                    let AgentRequest::Observe { .. } = request else {
                        panic!("the client loop sent an unexpected request: {request:?}");
                    };
                    let next = answers.lock().unwrap().pop_front();
                    match next {
                        Some((generation, snapshot)) => Ok(AgentResponse::Observe(Observation {
                            generation,
                            snapshot,
                        })),
                        None => std::future::pending().await,
                    }
                })
            },
            std::future::pending(),
        );
        let mut effects = ScriptedEffects::answering([Ok(agent)]);
        let (update_tx, mut updates) = mpsc::unbounded_channel();
        let (_commands, mut cmd_rx) = mpsc::unbounded_channel();

        let seen = tokio::select! {
            () = observe_loop(&mut effects, &update_tx, &mut cmd_rx) => {
                panic!("the loop ends only once the GUI hangs up")
            }
            seen = async {
                let mut seen = Vec::new();
                while seen.len() < 2 {
                    if let Some(GuiUpdate::Snapshot(snapshot)) = updates.recv().await {
                        seen.push(*snapshot);
                    }
                }
                seen
            } => seen,
        };

        assert_eq!(seen, [snapshot(false), snapshot(true)]);
    }

    fn slow_read_agent(
        slow_started: Arc<tokio::sync::Notify>,
        release_slow: Arc<tokio::sync::Notify>,
        release_snapshot: Arc<tokio::sync::Notify>,
    ) -> AgentClient {
        let observe_calls = Arc::new(AtomicUsize::new(0));
        in_memory_agent(
            move |request| {
                let started = Arc::clone(&slow_started);
                let release_read = Arc::clone(&release_slow);
                let release_snap = Arc::clone(&release_snapshot);
                let observe_calls = Arc::clone(&observe_calls);
                Box::pin(async move {
                    match request {
                        AgentRequest::Observe { .. } => {
                            let call = observe_calls.fetch_add(1, Ordering::SeqCst);
                            if call == 0 {
                                Ok(AgentResponse::Observe(Observation {
                                    generation: 1,
                                    snapshot: snapshot(false),
                                }))
                            } else if call == 1 {
                                release_snap.notified().await;
                                Ok(AgentResponse::Observe(Observation {
                                    generation: 2,
                                    snapshot: snapshot(true),
                                }))
                            } else {
                                std::future::pending().await
                            }
                        }
                        AgentRequest::ReadDpi { .. } => {
                            started.notify_one();
                            release_read.notified().await;
                            Ok(AgentResponse::ReadDpi(Err(WriteError::AmbiguousRawDevice)))
                        }
                        AgentRequest::ReadFnLock { .. } => {
                            Ok(AgentResponse::ReadFnLock(Ok(FnLockState {
                                fn_lock: true,
                                default_fn_lock: Some(false),
                            })))
                        }
                        other => panic!("unexpected request: {other:?}"),
                    }
                })
            },
            std::future::pending(),
        )
    }

    async fn bounded<F: std::future::Future>(label: &str, future: F) -> F::Output {
        tokio::time::timeout(Duration::from_secs(5), future)
            .await
            .unwrap_or_else(|_| panic!("{label} timed out"))
    }

    #[tokio::test(start_paused = true)]
    async fn slow_command_does_not_head_of_line_block_other_commands_or_snapshots() {
        // Opening a device page fires several reads at once.
        let slow_started = Arc::new(tokio::sync::Notify::new());
        let release_slow = Arc::new(tokio::sync::Notify::new());
        let release_snapshot = Arc::new(tokio::sync::Notify::new());
        let agent = slow_read_agent(
            Arc::clone(&slow_started),
            Arc::clone(&release_slow),
            Arc::clone(&release_snapshot),
        );

        let mut effects = ScriptedEffects::answering([Ok(agent)]);
        let (update_tx, mut updates) = mpsc::unbounded_channel();
        let (commands, mut cmd_rx) = mpsc::unbounded_channel();

        let (slow_tx, slow_rx) = oneshot::channel();
        let (fast_tx, fast_rx) = oneshot::channel();
        commands
            .send(
                ReadDpi {
                    route: some_route(),
                    reply: slow_tx,
                }
                .into(),
            )
            .unwrap();

        tokio::select! {
            () = observe_loop(&mut effects, &update_tx, &mut cmd_rx) => {
                panic!("the loop ends only once the GUI hangs up")
            }
            () = bounded("concurrent command driver", async {
                let initial = bounded("initial snapshot", updates.recv()).await;
                assert!(matches!(initial, Some(GuiUpdate::Snapshot(_))));
                bounded("slow ReadDpi start", slow_started.notified()).await;

                commands
                    .send(
                        ReadFnLock {
                            route: some_route(),
                            reply: fast_tx,
                        }
                        .into(),
                    )
                    .unwrap();
                release_snapshot.notify_one();

                let fn_lock = tokio::time::timeout(Duration::from_millis(200), fast_rx)
                    .await
                    .expect("fast read must not wait behind a slow read")
                    .expect("fast read reply delivered");
                assert_eq!(
                    fn_lock.expect("fn lock answer"),
                    FnLockState {
                        fn_lock: true,
                        default_fn_lock: Some(false),
                    }
                );

                let next_snap = tokio::time::timeout(Duration::from_millis(200), updates.recv())
                    .await
                    .expect("snapshot must not wait behind a slow read");
                assert!(
                    matches!(next_snap, Some(GuiUpdate::Snapshot(s)) if s.camera_active),
                    "second snapshot reached the window while the first read was in flight"
                );

                release_slow.notify_one();
                let slow_answer = tokio::time::timeout(Duration::from_millis(200), slow_rx)
                    .await
                    .expect("released slow read finishes")
                    .expect("slow read reply delivered");
                assert!(matches!(slow_answer, Err(WriteError::AmbiguousRawDevice)));
            }) => {}
        }
    }

    /// The snapshot between an unmute and its answer can be older than the
    /// write. The panel must not call an open microphone muted until the next.
    #[tokio::test(start_paused = true)]
    async fn an_unmute_stays_shown_when_another_change_is_reported_before_its_answer() {
        let shown = muted_shown_after_unmuting(DuringUnmute::CameraStarts).await;

        assert!(shown.iter().all(|muted| *muted == Some(false)), "{shown:?}");
    }

    /// Someone presses the mute button before the app hears that its unmute
    /// worked. No snapshot has reported the press yet.
    #[tokio::test(start_paused = true)]
    async fn a_mute_on_the_microphone_shows_as_soon_as_the_older_unmute_is_answered() {
        let shown = muted_shown_after_unmuting(DuringUnmute::MuteButtonPressed).await;

        assert_eq!(shown.last(), Some(&Some(true)), "{shown:?}");
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum DuringUnmute {
        /// Before the write, and the app gets a snapshot of it.
        CameraStarts,
        /// After the write.
        MuteButtonPressed,
    }

    /// Unmute a muted microphone, and return whether the panel shows it muted
    /// after each update up to the answer.
    async fn muted_shown_after_unmuting(during: DuringUnmute) -> Vec<Option<bool>> {
        let mut effects = ScriptedEffects::answering([Ok(muted_microphone_agent(during))]);
        let (update_tx, mut updates) = mpsc::unbounded_channel();
        let (commands, mut cmd_rx) = mpsc::unbounded_channel();
        let resolver = AssetResolver::new();
        let mut state = AppState::new(Sources::in_memory(Config::ephemeral(), &resolver, commands));
        let shown = async {
            let Some(GuiUpdate::Snapshot(muted)) = updates.recv().await else {
                panic!("the agent reports its microphone first");
            };
            let _ = state.apply_agent_snapshot(&muted, &resolver, &[]);
            let _ = state.select_device(0);
            let _ = state.change_microphone(BLUE_YETI_ID, MicrophoneChange::Muted(false));
            let mut shown = Vec::new();
            loop {
                let answered = match updates.recv().await {
                    Some(GuiUpdate::Snapshot(snapshot)) => {
                        let _ = state.apply_agent_snapshot(&snapshot, &resolver, &[]);
                        false
                    }
                    Some(GuiUpdate::MicrophoneWritten { id, write, result }) => {
                        let _ = state.apply_microphone_written(&id, write, result);
                        true
                    }
                    _ => panic!("only snapshots and the answer were expected"),
                };
                let record = state.current_record().expect("the microphone's record");
                let microphone = state.microphone_for(record).expect("still connected");
                shown.push(microphone.controls.muted);
                if answered {
                    return shown;
                }
            }
        };
        tokio::select! {
            () = observe_loop(&mut effects, &update_tx, &mut cmd_rx) => {
                panic!("the loop ends only once the GUI hangs up")
            }
            shown = bounded("the answer to the unmute", shown) => shown,
        }
    }

    /// Publishes each change as the real agent does: a write before its
    /// answer. The observation that waits when the write lands is still on its
    /// way when the answer arrives.
    fn muted_microphone_agent(during: DuringUnmute) -> AgentClient {
        let observation = |generation, camera_active, muted| Observation {
            generation,
            snapshot: AgentSnapshot {
                microphones: vec![yeti(muted)],
                ..snapshot(camera_active)
            },
        };
        let (published, _) = tokio::sync::watch::channel(observation(1, false, true));
        let published = Arc::new(published);
        let camera_seen = Arc::new(tokio::sync::Notify::new());
        in_memory_agent(
            move |request| {
                let published = Arc::clone(&published);
                let camera_seen = Arc::clone(&camera_seen);
                Box::pin(async move {
                    match request {
                        AgentRequest::Observe { since: 0 } => {
                            Ok(AgentResponse::Observe(published.borrow().clone()))
                        }
                        AgentRequest::Observe { since: 1 }
                            if during == DuringUnmute::CameraStarts =>
                        {
                            let mut reports = published.subscribe();
                            let camera = reports
                                .wait_for(|state| state.snapshot.camera_active)
                                .await
                                .expect("the agent keeps publishing")
                                .clone();
                            Ok(AgentResponse::Observe(camera))
                        }
                        AgentRequest::Observe { .. } => {
                            camera_seen.notify_one();
                            std::future::pending().await
                        }
                        AgentRequest::SetMicrophone { .. } => {
                            match during {
                                DuringUnmute::CameraStarts => {
                                    published.send_replace(observation(2, true, true));
                                    camera_seen.notified().await;
                                    published.send_replace(observation(3, true, false));
                                }
                                DuringUnmute::MuteButtonPressed => {
                                    published.send_replace(observation(2, false, false));
                                    published.send_replace(observation(3, false, true));
                                }
                            }
                            Ok(AgentResponse::SetMicrophone(Ok(yeti(false))))
                        }
                        other => panic!("unexpected request: {other:?}"),
                    }
                })
            },
            std::future::pending(),
        )
    }

    #[tokio::test(start_paused = true)]
    async fn stale_in_flight_disconnect_does_not_drop_replacement_connection() {
        let (drop_first, first_dropped) = oneshot::channel::<()>();
        let first_read_started = Arc::new(tokio::sync::Notify::new());
        let first_started = Arc::clone(&first_read_started);
        let first_agent = in_memory_agent(
            move |request| {
                let first_started = Arc::clone(&first_started);
                Box::pin(async move {
                    match request {
                        AgentRequest::Observe { .. } => std::future::pending().await,
                        AgentRequest::ReadDpi { .. } => {
                            first_started.notify_one();
                            std::future::pending().await
                        }
                        other => panic!("unexpected first-agent request: {other:?}"),
                    }
                })
            },
            async move {
                let _ = first_dropped.await;
            },
        );

        let second_observe_calls = Arc::new(AtomicUsize::new(0));
        let second_agent = in_memory_agent(
            move |request| {
                let calls = Arc::clone(&second_observe_calls);
                Box::pin(async move {
                    let AgentRequest::Observe { .. } = request else {
                        panic!("unexpected second-agent request: {request:?}");
                    };
                    let n = calls.fetch_add(1, Ordering::SeqCst);
                    if n == 0 {
                        Ok(AgentResponse::Observe(Observation {
                            generation: 1,
                            snapshot: snapshot(true),
                        }))
                    } else {
                        std::future::pending().await
                    }
                })
            },
            std::future::pending(),
        );

        let mut effects = ScriptedEffects::answering([Ok(first_agent), Ok(second_agent)]);
        let (update_tx, mut updates) = mpsc::unbounded_channel();
        let (commands, mut cmd_rx) = mpsc::unbounded_channel();
        let (reply_tx, reply_rx) = oneshot::channel();
        commands
            .send(
                ReadDpi {
                    route: some_route(),
                    reply: reply_tx,
                }
                .into(),
            )
            .unwrap();

        tokio::select! {
            () = observe_loop(&mut effects, &update_tx, &mut cmd_rx) => {
                panic!("the loop ends only once the GUI hangs up")
            }
            () = bounded("stale disconnect driver", async {
                bounded("first ReadDpi start", first_read_started.notified()).await;
                let _ = drop_first.send(());

                // Either delivered directly or via task abort when observe drops the link
                // first.
                let reply = bounded("stalled ReadDpi reply", reply_rx)
                    .await
                    .unwrap_or(Err(WriteError::AgentUnavailable));
                assert!(matches!(reply, Err(WriteError::AgentUnavailable)));
                assert!(matches!(
                    bounded("reconnecting notice", updates.recv()).await,
                    Some(GuiUpdate::Reconnecting)
                ));
                let Some(GuiUpdate::Snapshot(s)) =
                    bounded("replacement snapshot", updates.recv()).await
                else {
                    panic!("expected snapshot from replacement agent");
                };
                assert!(s.camera_active);

                tokio::time::sleep(RECONNECT_DELAY * 2).await;
                assert!(
                    updates.try_recv().is_err(),
                    "replacement connection must remain up without spurious reconnect"
                );
            }) => {}
        }
    }

    #[tokio::test(start_paused = true)]
    async fn retired_connection_never_publishes_in_flight_write_after_reconnect() {
        let (drop_first, first_dropped) = oneshot::channel::<()>();
        let write_started = Arc::new(tokio::sync::Notify::new());
        let release_write = Arc::new(tokio::sync::Notify::new());
        let first_write_started = Arc::clone(&write_started);
        let first_release_write = Arc::clone(&release_write);
        let first_agent = in_memory_agent(
            move |request| {
                let write_started = Arc::clone(&first_write_started);
                let release_write = Arc::clone(&first_release_write);
                Box::pin(async move {
                    match request {
                        AgentRequest::Observe { .. } => std::future::pending().await,
                        AgentRequest::SetFnLock { fn_lock, .. } => {
                            write_started.notify_one();
                            release_write.notified().await;
                            Ok(AgentResponse::SetFnLock(Ok(FnLockState {
                                fn_lock,
                                default_fn_lock: None,
                            })))
                        }
                        other => panic!("unexpected first-agent request: {other:?}"),
                    }
                })
            },
            async move {
                let _ = first_dropped.await;
            },
        );

        let second_observe_calls = Arc::new(AtomicUsize::new(0));
        let second_agent = in_memory_agent(
            move |request| {
                let calls = Arc::clone(&second_observe_calls);
                Box::pin(async move {
                    let AgentRequest::Observe { .. } = request else {
                        panic!("unexpected second-agent request: {request:?}");
                    };
                    if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                        Ok(AgentResponse::Observe(Observation {
                            generation: 1,
                            snapshot: snapshot(true),
                        }))
                    } else {
                        std::future::pending().await
                    }
                })
            },
            std::future::pending(),
        );

        let mut effects = ScriptedEffects::answering([Ok(first_agent), Ok(second_agent)]);
        let (update_tx, mut updates) = mpsc::unbounded_channel();
        let (commands, mut cmd_rx) = mpsc::unbounded_channel();
        commands
            .send(
                SetFnLock {
                    route: some_route(),
                    fn_lock: true,
                    key: ConfigKey::legacy_model("keyboard"),
                    write: crate::state::WriteId::next(),
                }
                .into(),
            )
            .unwrap();

        tokio::select! {
            () = observe_loop(&mut effects, &update_tx, &mut cmd_rx) => {
                panic!("the loop ends only once the GUI hangs up")
            }
            () = bounded("retired write driver", async {
                bounded("SetFnLock start", write_started.notified()).await;
                let _ = drop_first.send(());

                let mut saw_reconnecting = false;
                let mut saw_unavailable = false;
                loop {
                    match bounded("reconnect sequence", updates.recv()).await {
                        Some(GuiUpdate::Snapshot(s)) if s.camera_active => break,
                        Some(GuiUpdate::Reconnecting) => saw_reconnecting = true,
                        Some(GuiUpdate::FnLockWritten {
                            result: Err(WriteError::AgentUnavailable),
                            ..
                        }) if !saw_reconnecting => {
                            saw_unavailable = true;
                        }
                        Some(GuiUpdate::FnLockWritten { .. }) => {
                            panic!("retired SetFnLock must not publish after disconnect");
                        }
                        Some(_) => panic!("unexpected update before replacement snapshot"),
                        None => panic!("update channel closed before replacement snapshot"),
                    }
                }
                assert!(
                    saw_unavailable,
                    "retired SetFnLock must settle as AgentUnavailable when connection drops"
                );

                release_write.notify_waiters();
                tokio::time::sleep(RECONNECT_DELAY * 2).await;
                assert!(
                    updates.try_recv().is_err(),
                    "retired connection must never publish late FnLockWritten after reconnect"
                );
            }) => {}
        }
    }

    fn stalling_light_agent(
        both_started: &Arc<tokio::sync::Notify>,
        release: &Arc<tokio::sync::Notify>,
        dropped: oneshot::Receiver<()>,
    ) -> AgentClient {
        let started = Arc::new(AtomicUsize::new(0));
        let both = Arc::clone(both_started);
        let release = Arc::clone(release);
        in_memory_agent(
            move |request| {
                let (started, both, release) = (
                    Arc::clone(&started),
                    Arc::clone(&both),
                    Arc::clone(&release),
                );
                Box::pin(async move {
                    let response = match request {
                        AgentRequest::Observe { .. } => return std::future::pending().await,
                        AgentRequest::SetLight { .. } => AgentResponse::SetLight(Ok(())),
                        AgentRequest::SetLightManualPower { .. } => {
                            AgentResponse::SetLightManualPower(Ok(()))
                        }
                        other => panic!("unexpected first-agent request: {other:?}"),
                    };
                    if started.fetch_add(1, Ordering::SeqCst) + 1 == 2 {
                        both.notify_one();
                    }
                    release.notified().await;
                    Ok(response)
                })
            },
            async move {
                let _ = dropped.await;
            },
        )
    }

    fn replacement_light_agent() -> AgentClient {
        let observe_calls = Arc::new(AtomicUsize::new(0));
        in_memory_agent(
            move |request| {
                let calls = Arc::clone(&observe_calls);
                Box::pin(async move {
                    match request {
                        AgentRequest::Observe { .. }
                            if calls.fetch_add(1, Ordering::SeqCst) == 0 =>
                        {
                            Ok(AgentResponse::Observe(Observation {
                                generation: 1,
                                snapshot: snapshot(true),
                            }))
                        }
                        AgentRequest::Observe { .. } => std::future::pending().await,
                        AgentRequest::SetLight { .. } => Ok(AgentResponse::SetLight(Ok(()))),
                        other => panic!("unexpected replacement-agent request: {other:?}"),
                    }
                })
            },
            std::future::pending(),
        )
    }

    #[tokio::test(start_paused = true)]
    async fn light_write_settles_after_connection_loss() {
        let (drop_first, first_dropped) = oneshot::channel::<()>();
        let both_started = Arc::new(tokio::sync::Notify::new());
        let release_first = Arc::new(tokio::sync::Notify::new());
        let first_agent = stalling_light_agent(&both_started, &release_first, first_dropped);
        let second_agent = replacement_light_agent();

        let mut effects = ScriptedEffects::answering([Ok(first_agent), Ok(second_agent)]);
        let (update_tx, mut updates) = mpsc::unbounded_channel();
        let (commands, mut cmd_rx) = mpsc::unbounded_channel();
        let key = ConfigKey::legacy_model("litra-glow");
        let first = WriteId::next();
        let second = WriteId::next();
        let third = WriteId::next();
        let send_light = |request_id, command| {
            commands
                .send(
                    SetLight {
                        route: some_route(),
                        command,
                        key: key.clone(),
                        request_id,
                    }
                    .into(),
                )
                .unwrap();
        };
        send_light(
            first,
            LightCommand::BrightnessPercent(openlogi_core::hid::Percent::clamped(65)),
        );
        commands
            .send(
                SetLightManualPower {
                    route: some_route(),
                    enabled: false,
                    key: key.clone(),
                    request_id: second,
                }
                .into(),
            )
            .unwrap();

        tokio::select! {
            () = observe_loop(&mut effects, &update_tx, &mut cmd_rx) => {
                panic!("the loop ends only once the GUI hangs up")
            }
            () = bounded("light disconnect driver", async {
                bounded("in-flight light commands start", both_started.notified()).await;
                let _ = drop_first.send(());

                let mut settled = Vec::new();
                let mut saw_reconnecting = false;
                loop {
                    match bounded("light reconnect sequence", updates.recv()).await {
                        Some(GuiUpdate::Snapshot(s)) if s.camera_active => break,
                        Some(GuiUpdate::Reconnecting) => saw_reconnecting = true,
                        Some(GuiUpdate::LightCommandResult {
                            key: got_key,
                            request_id,
                            command,
                            result: Err(WriteError::AgentUnavailable),
                        }) if !saw_reconnecting => {
                            assert_eq!(got_key, key);
                            settled.push((request_id, command));
                        }
                        _ => panic!("unexpected update before replacement snapshot"),
                    }
                }
                settled.sort_by_key(|(request_id, _)| *request_id);
                assert_eq!(
                    settled,
                    vec![
                        (first, LightCommand::BrightnessPercent(openlogi_core::hid::Percent::clamped(65))),
                        (second, LightCommand::Power(false)),
                    ],
                    "every in-flight light command must settle on disconnect"
                );

                // Waking the retired server must not publish stale Ok results.
                release_first.notify_waiters();
                tokio::time::sleep(RECONNECT_DELAY * 2).await;
                assert!(updates.try_recv().is_err());

                send_light(third, LightCommand::BrightnessPercent(openlogi_core::hid::Percent::clamped(90)));
                assert!(matches!(
                    bounded("post-reconnect SetLight", updates.recv()).await,
                    Some(GuiUpdate::LightCommandResult {
                        key: got_key,
                        request_id,
                        command: LightCommand::BrightnessPercent(percent),
                        result: Ok(()),
                    }) if got_key == key && request_id == third && percent.into_inner() == 90
                ));
            }) => {}
        }
    }

    #[tokio::test(start_paused = true)]
    async fn bounded_wait_times_out_when_request_never_starts() {
        let never_started = Arc::new(tokio::sync::Notify::new());
        let mut effects = ScriptedEffects::answering([down()]);
        let (update_tx, _updates) = mpsc::unbounded_channel();
        let (_commands, mut cmd_rx) = mpsc::unbounded_channel();

        tokio::select! {
            () = observe_loop(&mut effects, &update_tx, &mut cmd_rx) => {
                panic!("the loop ends only once the GUI hangs up")
            }
            result = tokio::time::timeout(Duration::from_secs(1), never_started.notified()) => {
                assert!(
                    result.is_err(),
                    "a never-started request wait must fail on timeout rather than hang"
                );
            }
        }
    }
}
