//! What the GUI asks of the agent: one type per request.
//!
//! A request knows two things about itself — how to make its RPC over a live
//! client, and how to deliver the outcome to whoever asked, including the
//! outcome "no agent could be reached". Both live in one `impl`, so the
//! unreachable answer cannot drift from the reachable one, and adding a
//! request is one type plus one line in [`Command`], not an edit to parallel
//! dispatch tables.
//!
//! Replies take the shape the asker can consume. A read answers the task
//! awaiting it over a `oneshot`. Any other outcome the state acts on goes
//! through the GUI update stream, because the state is synchronous and the
//! runtime is the one place that turns an IPC reply into a state event.

use std::fmt::Display;
use std::future::Future;
use std::pin::Pin;

use openlogi_core::config::{ConfigRevision, Lighting};
use openlogi_core::hid::{
    BacklightChange, BacklightState, DeviceRoute, DisableKeysMask, DisableKeysState, Dpi, DpiInfo,
    EasySwitchHosts, FnLockState, ForceSensingInfo, HeadphoneVolume, HostSlot, LightCommand,
    MicBlend, MicGain, MicPattern, OnboardState, PointerSpeed, ReceiverSelector, ReportRate,
    ReportRateInfo, SidetoneLevel, SmartShiftStatus, WriteError,
};
use openlogi_core::microphone::{Microphone, MicrophoneChange, MicrophoneError};
use openlogi_ipc::{
    AgentClient, ChosenLight, ConfigReloadError, FlowPairTarget, FlowPairingCommandError,
    PairingCommandError, PairingFailure, SavedConfig, SavedConfigVerdict,
};
use tarpc::client::RpcError;
use tarpc::context;
use tokio::sync::{mpsc, oneshot};
use tracing::{debug, warn};

use super::{
    ConfigReloadContext, DisableKeysRequestContext, GuiUpdate, UnpairFailure, UnpairIntent,
};
use crate::state::{ConfigKey, FlowPairingRefusal, WriteId};

pub(super) type UpdateSender = mpsc::UnboundedSender<GuiUpdate>;

/// The socket was down when the request was dequeued, or the connection dropped
/// before the answer arrived.
pub(super) struct Unavailable;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct LinkLost;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReplyStatus {
    Answered,
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeliveryMode {
    Normal,
    /// The originating connection was retired before the reply was accepted:
    /// discard any RPC success and settle the caller as [`Unavailable`] so
    /// pending GUI writes never stall.
    Retired,
}

/// Preserves the contract that every command handed to the IPC client is
/// answered exactly once, even if its task is aborted before the RPC finishes.
struct AbortGuard<R: Request> {
    request: Option<R>,
    updates: UpdateSender,
}

impl<R: Request> Drop for AbortGuard<R> {
    fn drop(&mut self) {
        if let Some(request) = self.request.take() {
            request.deliver(Err(Unavailable), &self.updates);
        }
    }
}

type DeliveryPublisher = Box<dyn FnOnce(DeliveryMode, &UpdateSender) + Send>;

/// Held until the owning connection generation accepts it for delivery, so
/// replies from a retired connection can never publish to the GUI update
/// stream.
pub(super) struct PendingDelivery {
    publish: DeliveryPublisher,
    completion: Result<ReplyStatus, LinkLost>,
    follows_state: bool,
}

impl PendingDelivery {
    pub(super) fn deliver(self, updates: &UpdateSender) {
        (self.publish)(DeliveryMode::Normal, updates);
    }

    pub(super) fn settle_retired(self, updates: &UpdateSender) {
        (self.publish)(DeliveryMode::Retired, updates);
    }

    pub(super) const fn transport(&self) -> Result<(), LinkLost> {
        match self.completion {
            Ok(_) => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// [`Request::follows_state`] of the answer held here.
    pub(super) const fn follows_state(&self) -> bool {
        self.follows_state
    }

    #[cfg(test)]
    pub(super) fn for_test(
        transport: Result<(), LinkLost>,
        publish: impl FnOnce(&UpdateSender) + Send + 'static,
    ) -> Self {
        Self {
            publish: Box::new(move |_mode, updates| publish(updates)),
            completion: transport.map(|()| ReplyStatus::Answered),
            follows_state: false,
        }
    }
}

pub(super) trait Request: Send + 'static {
    type Answer: Send;

    fn call(
        &self,
        client: &AgentClient,
    ) -> impl Future<Output = Result<Self::Answer, RpcError>> + Send;

    /// Whether the GUI must get the agent's state, read after `answer`, before
    /// it gets `answer`. A snapshot already sent can be older or newer than the
    /// write, and only a later read settles which value stands.
    fn follows_state(_answer: &Self::Answer) -> bool {
        false
    }

    /// Consumes the request, so a reply channel it carries can be used.
    fn deliver(self, outcome: Result<Self::Answer, Unavailable>, updates: &UpdateSender);
}

/// `Err` means the transport dropped mid-call, which the loop treats as a lost
/// link; the request has already been told. A live link alone does not establish
/// that the agent answered the request.
pub(super) async fn run<R: Request>(
    request: R,
    client: Option<&AgentClient>,
    updates: &UpdateSender,
) -> Result<ReplyStatus, LinkLost> {
    let Some(client) = client else {
        request.deliver(Err(Unavailable), updates);
        return Ok(ReplyStatus::Unavailable);
    };
    let pending = execute(request, client.clone(), updates.clone()).await;
    let completion = pending.completion;
    pending.deliver(updates);
    completion
}

/// Builds the [`AbortGuard`] synchronously before returning the future so even
/// a task aborted before its first poll settles as [`Unavailable`].
pub(super) fn execute<R: Request>(
    request: R,
    client: AgentClient,
    updates: UpdateSender,
) -> impl Future<Output = PendingDelivery> + Send {
    let mut guard = AbortGuard {
        request: Some(request),
        updates,
    };
    async move {
        let result = {
            let Some(request) = guard.request.as_ref() else {
                unreachable!("AbortGuard keeps request until completion");
            };
            request.call(&client).await
        };
        let Some(request) = guard.request.take() else {
            unreachable!("AbortGuard keeps request until completion");
        };
        match result {
            Ok(answer) => PendingDelivery {
                follows_state: R::follows_state(&answer),
                publish: Box::new(move |mode, updates| match mode {
                    DeliveryMode::Normal => request.deliver(Ok(answer), updates),
                    DeliveryMode::Retired => request.deliver(Err(Unavailable), updates),
                }),
                completion: Ok(ReplyStatus::Answered),
            },
            Err(error) => {
                let completion =
                    if matches!(error, RpcError::DeadlineExceeded | RpcError::Server(_)) {
                        Ok(ReplyStatus::Unavailable)
                    } else {
                        Err(LinkLost)
                    };
                debug!(%error, reconnecting = completion.is_err(), "agent request failed");
                PendingDelivery {
                    publish: Box::new(move |_mode, updates| {
                        request.deliver(Err(Unavailable), updates);
                    }),
                    completion,
                    follows_state: false,
                }
            }
        }
    }
}

/// Transient, not a permanent feature error: the agent is just restarting, so a
/// panel keeps retrying instead of latching "unsupported".
fn or_unavailable<T>(outcome: Result<Result<T, WriteError>, Unavailable>) -> Result<T, WriteError> {
    outcome.unwrap_or(Err(WriteError::AgentUnavailable))
}

/// Hand the GUI `answer`, the answer to the write numbered `write` on the
/// microphone `device`. When the GUI no longer listens, the log says which
/// answer was lost.
fn deliver_microphone_answer(
    updates: &UpdateSender,
    device: impl Display,
    write: WriteId,
    answer: GuiUpdate,
) {
    if updates.send(answer).is_err() {
        warn!(%device, ?write, "nobody received the answer to a microphone write");
    }
}

fn log_rejection(what: &str, outcome: Result<Result<(), WriteError>, Unavailable>) {
    if let Ok(Err(error)) = outcome {
        warn!(%error, what, "agent rejected device command");
    }
}

/// Write a DPI value to a device now, answered as [`GuiUpdate::DpiWritten`]
/// with the device's verdict.
pub struct SetDpi {
    pub route: DeviceRoute,
    pub dpi: Dpi,
    pub key: ConfigKey,
    /// Returned with the answer so it is matched to the write it answers.
    pub write: WriteId,
}

impl Request for SetDpi {
    type Answer = Result<(), WriteError>;

    async fn call(&self, client: &AgentClient) -> Result<Self::Answer, RpcError> {
        client
            .set_dpi(context::current(), self.route.clone(), self.dpi)
            .await
    }

    fn deliver(self, outcome: Result<Self::Answer, Unavailable>, updates: &UpdateSender) {
        let _ = updates.send(GuiUpdate::DpiWritten {
            key: self.key,
            write: self.write,
            dpi: self.dpi,
            result: or_unavailable(outcome),
        });
    }
}

/// Apply a keyboard lighting configuration now.
pub struct SetLighting {
    pub route: DeviceRoute,
    pub lighting: Lighting,
}

impl Request for SetLighting {
    type Answer = Result<(), WriteError>;

    async fn call(&self, client: &AgentClient) -> Result<Self::Answer, RpcError> {
        client
            .set_lighting(
                context::current(),
                self.route.clone(),
                self.lighting.clone(),
            )
            .await
    }

    fn deliver(self, outcome: Result<Self::Answer, Unavailable>, _: &UpdateSender) {
        log_rejection("lighting", outcome);
    }
}

/// Write keyboard Fn-lock now, answered as [`GuiUpdate::FnLockWritten`] with
/// the state the keyboard echoes back.
pub struct SetFnLock {
    pub route: DeviceRoute,
    pub fn_lock: bool,
    pub key: ConfigKey,
    pub write: WriteId,
}

impl Request for SetFnLock {
    type Answer = Result<FnLockState, WriteError>;

    async fn call(&self, client: &AgentClient) -> Result<Self::Answer, RpcError> {
        client
            .set_fn_lock(context::current(), self.route.clone(), self.fn_lock)
            .await
    }

    fn deliver(self, outcome: Result<Self::Answer, Unavailable>, updates: &UpdateSender) {
        let _ = updates.send(GuiUpdate::FnLockWritten {
            key: self.key,
            write: self.write,
            result: or_unavailable(outcome),
        });
    }
}

/// Write a mouse's report rate now, answered as
/// [`GuiUpdate::ReportRateWritten`] with what the mouse reads back.
pub struct SetReportRate {
    pub route: DeviceRoute,
    pub rate: ReportRate,
    pub key: ConfigKey,
    pub write: WriteId,
}

impl Request for SetReportRate {
    type Answer = Result<ReportRateInfo, WriteError>;

    async fn call(&self, client: &AgentClient) -> Result<Self::Answer, RpcError> {
        client
            .set_report_rate(context::current(), self.route.clone(), self.rate)
            .await
    }

    fn deliver(self, outcome: Result<Self::Answer, Unavailable>, updates: &UpdateSender) {
        let _ = updates.send(GuiUpdate::ReportRateWritten {
            key: self.key,
            route: self.route,
            write: self.write,
            result: or_unavailable(outcome),
        });
    }
}

/// Write a mouse's pointer speed now, answered as
/// [`GuiUpdate::PointerSpeedWritten`] with what the mouse reads back.
pub struct SetPointerSpeed {
    pub route: DeviceRoute,
    pub speed: PointerSpeed,
    pub key: ConfigKey,
    pub write: WriteId,
}

impl Request for SetPointerSpeed {
    type Answer = Result<PointerSpeed, WriteError>;

    async fn call(&self, client: &AgentClient) -> Result<Self::Answer, RpcError> {
        client
            .set_pointer_speed(context::current(), self.route.clone(), self.speed)
            .await
    }

    fn deliver(self, outcome: Result<Self::Answer, Unavailable>, updates: &UpdateSender) {
        let _ = updates.send(GuiUpdate::PointerSpeedWritten {
            key: self.key,
            write: self.write,
            result: or_unavailable(outcome),
        });
    }
}

/// Write a headset's sidetone level now, answered as
/// [`GuiUpdate::SidetoneWritten`] with the level the headset confirms.
pub struct SetSidetone {
    pub route: DeviceRoute,
    pub level: SidetoneLevel,
    pub key: ConfigKey,
    pub write: WriteId,
}

impl Request for SetSidetone {
    type Answer = Result<SidetoneLevel, WriteError>;

    async fn call(&self, client: &AgentClient) -> Result<Self::Answer, RpcError> {
        client
            .set_sidetone(context::current(), self.route.clone(), self.level)
            .await
    }

    fn deliver(self, outcome: Result<Self::Answer, Unavailable>, updates: &UpdateSender) {
        let _ = updates.send(GuiUpdate::SidetoneWritten {
            key: self.key,
            write: self.write,
            result: or_unavailable(outcome),
        });
    }
}

/// Write a microphone's input gain now, answered as
/// [`GuiUpdate::MicGainWritten`] with the gain the microphone confirms.
pub struct SetMicGain {
    pub route: DeviceRoute,
    pub gain: MicGain,
    pub key: ConfigKey,
    /// Which write this is, echoed in the answer so an older answer can be
    /// told from the newest.
    pub write: WriteId,
}

impl Request for SetMicGain {
    type Answer = Result<MicGain, WriteError>;

    async fn call(&self, client: &AgentClient) -> Result<Self::Answer, RpcError> {
        client
            .set_mic_gain(context::current(), self.route.clone(), self.gain)
            .await
    }

    fn deliver(self, outcome: Result<Self::Answer, Unavailable>, updates: &UpdateSender) {
        deliver_microphone_answer(
            updates,
            self.key.clone(),
            self.write,
            GuiUpdate::MicGainWritten {
                key: self.key,
                write: self.write,
                result: or_unavailable(outcome),
            },
        );
    }
}

/// Mute or unmute a microphone now, answered as
/// [`GuiUpdate::MicMuteWritten`] with the state the microphone confirms.
pub struct SetMicMute {
    pub route: DeviceRoute,
    /// `true` mutes the microphone.
    pub mute: bool,
    pub key: ConfigKey,
    /// Which write this is, echoed in the answer so an older answer can be
    /// told from the newest.
    pub write: WriteId,
}

impl Request for SetMicMute {
    type Answer = Result<bool, WriteError>;

    async fn call(&self, client: &AgentClient) -> Result<Self::Answer, RpcError> {
        client
            .set_mic_mute(context::current(), self.route.clone(), self.mute)
            .await
    }

    fn deliver(self, outcome: Result<Self::Answer, Unavailable>, updates: &UpdateSender) {
        deliver_microphone_answer(
            updates,
            self.key.clone(),
            self.write,
            GuiUpdate::MicMuteWritten {
                key: self.key,
                write: self.write,
                result: or_unavailable(outcome),
            },
        );
    }
}

/// Write a microphone's headphone volume now, answered as
/// [`GuiUpdate::HeadphoneVolumeWritten`] with the volume the microphone
/// confirms.
pub struct SetHeadphoneVolume {
    pub route: DeviceRoute,
    pub volume: HeadphoneVolume,
    pub key: ConfigKey,
    /// Which write this is, echoed in the answer so an older answer can be
    /// told from the newest.
    pub write: WriteId,
}

impl Request for SetHeadphoneVolume {
    type Answer = Result<HeadphoneVolume, WriteError>;

    async fn call(&self, client: &AgentClient) -> Result<Self::Answer, RpcError> {
        client
            .set_headphone_volume(context::current(), self.route.clone(), self.volume)
            .await
    }

    fn deliver(self, outcome: Result<Self::Answer, Unavailable>, updates: &UpdateSender) {
        deliver_microphone_answer(
            updates,
            self.key.clone(),
            self.write,
            GuiUpdate::HeadphoneVolumeWritten {
                key: self.key,
                write: self.write,
                result: or_unavailable(outcome),
            },
        );
    }
}

/// Write a microphone's blend now, answered as
/// [`GuiUpdate::MicBlendWritten`] with the blend the microphone
/// confirms.
pub struct SetMicBlend {
    pub route: DeviceRoute,
    pub blend: MicBlend,
    pub key: ConfigKey,
    /// Which write this is, echoed in the answer so an older answer can be
    /// told from the newest.
    pub write: WriteId,
}

impl Request for SetMicBlend {
    type Answer = Result<MicBlend, WriteError>;

    async fn call(&self, client: &AgentClient) -> Result<Self::Answer, RpcError> {
        client
            .set_mic_blend(context::current(), self.route.clone(), self.blend)
            .await
    }

    fn deliver(self, outcome: Result<Self::Answer, Unavailable>, updates: &UpdateSender) {
        deliver_microphone_answer(
            updates,
            self.key.clone(),
            self.write,
            GuiUpdate::MicBlendWritten {
                key: self.key,
                write: self.write,
                result: or_unavailable(outcome),
            },
        );
    }
}

/// Select a microphone's polar pattern now, answered as
/// [`GuiUpdate::MicPatternWritten`] with the pattern the microphone confirms.
pub struct SetMicPattern {
    pub route: DeviceRoute,
    pub pattern: MicPattern,
    pub key: ConfigKey,
    /// Which write this is, echoed in the answer so an older answer can be
    /// told from the newest.
    pub write: WriteId,
}

impl Request for SetMicPattern {
    type Answer = Result<MicPattern, WriteError>;

    async fn call(&self, client: &AgentClient) -> Result<Self::Answer, RpcError> {
        client
            .set_mic_pattern(context::current(), self.route.clone(), self.pattern)
            .await
    }

    fn deliver(self, outcome: Result<Self::Answer, Unavailable>, updates: &UpdateSender) {
        deliver_microphone_answer(
            updates,
            self.key.clone(),
            self.write,
            GuiUpdate::MicPatternWritten {
                key: self.key,
                write: self.write,
                result: or_unavailable(outcome),
            },
        );
    }
}

/// Write the press force of a force-sensing button now, answered as
/// [`GuiUpdate::ForceSensingWritten`] with what the device reads back.
pub struct SetForceSensing {
    pub route: DeviceRoute,
    pub force: u16,
    pub key: ConfigKey,
    /// Returned with the answer so it is matched to the write it answers.
    pub write: WriteId,
}

impl Request for SetForceSensing {
    type Answer = Result<ForceSensingInfo, WriteError>;

    async fn call(&self, client: &AgentClient) -> Result<Self::Answer, RpcError> {
        client
            .set_force_sensing(context::current(), self.route.clone(), self.force)
            .await
    }

    fn deliver(self, outcome: Result<Self::Answer, Unavailable>, updates: &UpdateSender) {
        let _ = updates.send(GuiUpdate::ForceSensingWritten {
            key: self.key,
            write: self.write,
            force: self.force,
            result: or_unavailable(outcome),
        });
    }
}

/// Apply one backlight change to a keyboard now, answered as
/// [`GuiUpdate::BacklightWritten`] with what the keyboard reads back.
pub struct SetBacklight {
    pub route: DeviceRoute,
    pub change: BacklightChange,
    pub key: ConfigKey,
    /// Returned with the answer so it is matched to the change it answers.
    pub write: WriteId,
}

impl Request for SetBacklight {
    type Answer = Result<BacklightState, WriteError>;

    async fn call(&self, client: &AgentClient) -> Result<Self::Answer, RpcError> {
        client
            .set_backlight(context::current(), self.route.clone(), self.change)
            .await
    }

    fn deliver(self, outcome: Result<Self::Answer, Unavailable>, updates: &UpdateSender) {
        let _ = updates.send(GuiUpdate::BacklightWritten {
            key: self.key,
            route: self.route,
            write: self.write,
            result: or_unavailable(outcome),
        });
    }
}

/// Name the computer on one Easy-Switch slot of a device now, answered as
/// [`GuiUpdate::EasySwitchHostRenamed`] with the slots the device reads back.
pub struct RenameEasySwitchHost {
    pub route: DeviceRoute,
    /// Zero-based.
    pub slot: HostSlot,
    pub name: String,
    pub key: ConfigKey,
    /// Returned with the answer so it is matched to the rename it answers.
    pub write: WriteId,
}

impl Request for RenameEasySwitchHost {
    type Answer = Result<EasySwitchHosts, WriteError>;

    async fn call(&self, client: &AgentClient) -> Result<Self::Answer, RpcError> {
        client
            .rename_easy_switch_host(
                context::current(),
                self.route.clone(),
                self.slot,
                self.name.clone(),
            )
            .await
    }

    fn deliver(self, outcome: Result<Self::Answer, Unavailable>, updates: &UpdateSender) {
        let _ = updates.send(GuiUpdate::EasySwitchHostRenamed {
            key: self.key,
            route: self.route,
            write: self.write,
            result: or_unavailable(outcome),
        });
    }
}

/// Apply a SmartShift configuration now.
pub struct SetSmartShift {
    pub route: DeviceRoute,
    pub status: SmartShiftStatus,
    pub key: ConfigKey,
    pub write: WriteId,
}

impl Request for SetSmartShift {
    type Answer = Result<(), WriteError>;

    async fn call(&self, client: &AgentClient) -> Result<Self::Answer, RpcError> {
        client
            .set_smartshift(context::current(), self.route.clone(), self.status)
            .await
    }

    fn deliver(self, outcome: Result<Self::Answer, Unavailable>, updates: &UpdateSender) {
        let _ = updates.send(GuiUpdate::SmartShiftWritten {
            key: self.key,
            route: self.route,
            write: self.write,
            result: or_unavailable(outcome),
        });
    }
}

/// `key` and `request_id` identify the edit, so a slow failure cannot overwrite
/// the status of a newer slider release.
fn report_light_result(
    updates: &UpdateSender,
    key: ConfigKey,
    request_id: WriteId,
    command: LightCommand,
    outcome: Result<Result<(), WriteError>, Unavailable>,
) {
    let _ = updates.send(GuiUpdate::LightCommandResult {
        key,
        request_id,
        command,
        result: or_unavailable(outcome),
    });
}

/// One standalone-light control write, answered as a
/// [`GuiUpdate::LightCommandResult`] for the edit `key`/`request_id` names.
pub struct SetLight {
    pub route: DeviceRoute,
    pub command: LightCommand,
    pub key: ConfigKey,
    pub request_id: WriteId,
}

impl Request for SetLight {
    type Answer = Result<(), WriteError>;

    async fn call(&self, client: &AgentClient) -> Result<Self::Answer, RpcError> {
        client
            .set_light(context::current(), self.route.clone(), self.command)
            .await
    }

    fn deliver(self, outcome: Result<Self::Answer, Unavailable>, updates: &UpdateSender) {
        report_light_result(updates, self.key, self.request_id, self.command, outcome);
    }
}

/// One microphone control write, answered as a
/// [`GuiUpdate::MicrophoneWritten`] with what the microphone read back.
pub struct SetMicrophone {
    pub id: String,
    pub change: MicrophoneChange,
    /// Which write this is, so its answer can be told from an older one's.
    pub write: WriteId,
}

impl Request for SetMicrophone {
    type Answer = Result<Microphone, MicrophoneError>;

    async fn call(&self, client: &AgentClient) -> Result<Self::Answer, RpcError> {
        client
            .set_microphone(context::current(), self.id.clone(), self.change)
            .await
    }

    /// The agent publishes a write before it answers it, so that state holds
    /// the write and any later change made on the microphone. It publishes
    /// nothing for a refusal.
    fn follows_state(answer: &Self::Answer) -> bool {
        answer.is_ok()
    }

    fn deliver(self, outcome: Result<Self::Answer, Unavailable>, updates: &UpdateSender) {
        if let Ok(Err(error)) = &outcome {
            warn!(%error, change = ?self.change, "agent rejected microphone change");
        }
        deliver_microphone_answer(
            updates,
            self.id.clone(),
            self.write,
            GuiUpdate::MicrophoneWritten {
                id: self.id,
                write: self.write,
                result: outcome.ok(),
            },
        );
    }
}

/// Switch a standalone light's manual power, answered like [`SetLight`] under
/// [`LightCommand::Power`].
pub struct SetLightManualPower {
    pub route: DeviceRoute,
    pub enabled: bool,
    pub key: ConfigKey,
    pub request_id: WriteId,
}

impl Request for SetLightManualPower {
    type Answer = Result<(), WriteError>;

    async fn call(&self, client: &AgentClient) -> Result<Self::Answer, RpcError> {
        client
            .set_light_manual_power(context::current(), self.route.clone(), self.enabled)
            .await
    }

    fn deliver(self, outcome: Result<Self::Answer, Unavailable>, updates: &UpdateSender) {
        report_light_result(
            updates,
            self.key,
            self.request_id,
            LightCommand::Power(self.enabled),
            outcome,
        );
    }
}

/// Guardedly replace a device's Disable Keys mask and report the confirmed
/// device state to the transaction that requested it.
pub struct SetDisableKeys {
    pub context: DisableKeysRequestContext,
    pub desired: DisableKeysMask,
}

impl Request for SetDisableKeys {
    type Answer = Result<DisableKeysState, WriteError>;

    async fn call(&self, client: &AgentClient) -> Result<Self::Answer, RpcError> {
        client
            .set_disable_keys(context::current(), self.context.route.clone(), self.desired)
            .await
    }

    fn deliver(self, outcome: Result<Self::Answer, Unavailable>, updates: &UpdateSender) {
        let _ = updates.send(GuiUpdate::DisableKeysWriteResult {
            context: self.context,
            result: or_unavailable(outcome),
        });
    }
}

/// The loop holds this one until a connection exists and never answers it
/// locally (module doc), so `deliver` only ever reports the agent's own
/// verdict: a reload that did not happen is not one the agent refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReloadConfig {
    /// The controls of lights the user set in the save without a write to
    /// the light. A change made on the light to one of them gives way.
    pub chosen: Vec<ChosenLight>,
    /// The agent takes a file at another revision as edited after the save.
    pub revision: ConfigRevision,
    pub(crate) contexts: Vec<SavedReloadContext>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SavedReloadContext {
    /// Application-wide saves retain the aggregate reload result.
    General,
    /// A hardware transaction must confirm its own save, not a later batch member.
    DisableKeys {
        context: DisableKeysRequestContext,
        revision: ConfigRevision,
    },
    /// External adoption must confirm its own revision, not a later batch member.
    Reconciled {
        request_id: WriteId,
        revision: ConfigRevision,
    },
}

impl SavedReloadContext {
    /// Identity used to replace a retry of the same transaction while batching.
    pub(crate) fn context(&self) -> ConfigReloadContext {
        match self {
            Self::General => ConfigReloadContext::General,
            Self::DisableKeys { context, .. } => ConfigReloadContext::DisableKeys(context.clone()),
            Self::Reconciled { request_id, .. } => ConfigReloadContext::Reconciled(*request_id),
        }
    }

    fn verdict(
        &self,
        submitted: ConfigRevision,
        outcome: Result<SavedConfigVerdict, ConfigReloadError>,
    ) -> Result<SavedConfigVerdict, ConfigReloadError> {
        match (self, outcome) {
            (
                Self::DisableKeys { revision, .. } | Self::Reconciled { revision, .. },
                Ok(SavedConfigVerdict::Accepted),
            ) if *revision != submitted => Ok(SavedConfigVerdict::FileChangedAfterSave),
            (_, outcome) => outcome,
        }
    }
}

impl Default for ReloadConfig {
    fn default() -> Self {
        Self {
            chosen: Vec::new(),
            revision: ConfigRevision::default(),
            contexts: vec![SavedReloadContext::General],
        }
    }
}

impl ReloadConfig {
    /// Leaves general-save error presentation unchanged.
    pub(crate) fn reconciled(request_id: WriteId, revision: ConfigRevision) -> Self {
        Self {
            contexts: vec![SavedReloadContext::Reconciled {
                request_id,
                revision,
            }],
            revision,
            ..Default::default()
        }
    }

    /// Also confirm a later general save while external-file reconciliation is pending.
    pub(crate) fn track_reconciliation(&mut self, request_id: WriteId) {
        self.contexts.push(SavedReloadContext::Reconciled {
            request_id,
            revision: self.revision,
        });
    }

    pub(crate) fn disable_keys(
        context: DisableKeysRequestContext,
        revision: ConfigRevision,
    ) -> Self {
        Self {
            contexts: vec![SavedReloadContext::DisableKeys { context, revision }],
            revision,
            ..Default::default()
        }
    }
}

impl Request for ReloadConfig {
    type Answer = Result<SavedConfigVerdict, ConfigReloadError>;

    async fn call(&self, client: &AgentClient) -> Result<Self::Answer, RpcError> {
        let saved = SavedConfig {
            revision: self.revision,
            chosen: self.chosen.clone(),
        };
        client
            .reload_saved_config_with_verdict(context::current(), saved)
            .await
    }

    fn deliver(self, outcome: Result<Self::Answer, Unavailable>, updates: &UpdateSender) {
        report_saved_reload(self.contexts, self.revision, outcome, updates);
    }
}

/// For a `config.toml` the agent did not see the GUI save, as at startup, so
/// edits made while the GUI was closed apply. Held and answered like
/// [`ReloadConfig`].
pub struct LoadConfig;

impl Request for LoadConfig {
    type Answer = Result<(), ConfigReloadError>;

    async fn call(&self, client: &AgentClient) -> Result<Self::Answer, RpcError> {
        client.reload_config(context::current()).await
    }

    fn deliver(self, outcome: Result<Self::Answer, Unavailable>, updates: &UpdateSender) {
        if let Ok(result) = outcome {
            let _ = updates.send(GuiUpdate::ConfigLoadResult { result });
        }
    }
}

fn report_saved_reload(
    contexts: impl IntoIterator<Item = SavedReloadContext>,
    submitted: ConfigRevision,
    outcome: Result<Result<SavedConfigVerdict, ConfigReloadError>, Unavailable>,
    updates: &UpdateSender,
) {
    if let Ok(verdict) = outcome {
        for context in contexts {
            let _ = updates.send(GuiUpdate::ConfigReloadResult {
                context: context.context(),
                result: context.verdict(submitted, verdict.clone()),
            });
        }
    }
}

/// The agent owns the CGEventTap, so the system dialog must name (and
/// authorize) the *agent* binary, not the GUI — prompting locally would grant
/// the wrong process. An unreachable agent cannot prompt, and the snapshot
/// shows the permission state either way.
pub struct RequestAccessibilityPrompt;

impl Request for RequestAccessibilityPrompt {
    type Answer = ();

    async fn call(&self, client: &AgentClient) -> Result<Self::Answer, RpcError> {
        client
            .request_accessibility_prompt(context::current())
            .await
    }

    fn deliver(self, _: Result<Self::Answer, Unavailable>, _: &UpdateSender) {}
}

/// The observe loop handles it before dispatch (it starts a fresh outage); over
/// a live connection there is nothing to retry, so running it asks the agent
/// nothing.
pub struct RetryConnection;

impl Request for RetryConnection {
    type Answer = ();

    fn call(&self, _: &AgentClient) -> impl Future<Output = Result<Self::Answer, RpcError>> + Send {
        std::future::ready(Ok(()))
    }

    fn deliver(self, _: Result<Self::Answer, Unavailable>, _: &UpdateSender) {}
}

/// An accepted pairing command needs no reply — its progress shows up in the
/// observed state. A *rejected* one never becomes a session, and neither does
/// one the agent never received, so the refusal is reported here or the
/// window would wait for something that will never come.
fn report_pairing_refusal(
    updates: &UpdateSender,
    outcome: Result<Result<(), PairingCommandError>, Unavailable>,
) {
    let failure = match outcome {
        Ok(Ok(())) => return,
        Ok(Err(refused)) => PairingFailure::from(refused),
        Err(Unavailable) => PairingFailure::AgentRestarted,
    };
    let _ = updates.send(GuiUpdate::PairingUndeliverable(failure));
}

/// Begin a pairing session on a receiver.
pub struct StartPairing {
    pub selector: ReceiverSelector,
}

impl Request for StartPairing {
    type Answer = Result<(), PairingCommandError>;

    async fn call(&self, client: &AgentClient) -> Result<Self::Answer, RpcError> {
        client
            .start_pairing(context::current(), self.selector.clone())
            .await
    }

    fn deliver(self, outcome: Result<Self::Answer, Unavailable>, updates: &UpdateSender) {
        report_pairing_refusal(updates, outcome);
    }
}

/// Pair a discovered device by address.
pub struct PairDevice {
    pub address: [u8; 6],
}

impl Request for PairDevice {
    type Answer = Result<(), PairingCommandError>;

    async fn call(&self, client: &AgentClient) -> Result<Self::Answer, RpcError> {
        client.pair_device(context::current(), self.address).await
    }

    fn deliver(self, outcome: Result<Self::Answer, Unavailable>, updates: &UpdateSender) {
        report_pairing_refusal(updates, outcome);
    }
}

/// Acknowledged only after the agent releases the session.
pub struct CancelPairing;

impl Request for CancelPairing {
    type Answer = Result<(), PairingCommandError>;

    async fn call(&self, client: &AgentClient) -> Result<Self::Answer, RpcError> {
        client.cancel_pairing(context::current()).await
    }

    fn deliver(self, outcome: Result<Self::Answer, Unavailable>, updates: &UpdateSender) {
        match outcome {
            Ok(Ok(())) => {
                let _ = updates.send(GuiUpdate::PairingCancelled);
            }
            other => report_pairing_refusal(updates, other),
        }
    }
}

/// Progress after an accepted command shows in the snapshot's
/// `FlowStatus::pairing`, so an accepted one reports nothing.
fn report_flow_pairing_refusal(
    updates: &UpdateSender,
    outcome: Result<Result<(), FlowPairingCommandError>, Unavailable>,
) {
    let refusal = match outcome {
        Ok(Ok(())) => return,
        Ok(Err(refused)) => FlowPairingRefusal::Refused(refused),
        Err(Unavailable) => FlowPairingRefusal::AgentUnreachable,
    };
    let _ = updates.send(GuiUpdate::FlowPairingRefused(refusal));
}

/// This computer and the others with pairing open find each other.
pub struct StartFlowPairing;

impl Request for StartFlowPairing {
    type Answer = Result<(), FlowPairingCommandError>;

    async fn call(&self, client: &AgentClient) -> Result<Self::Answer, RpcError> {
        client.start_flow_pairing(context::current()).await
    }

    fn deliver(self, outcome: Result<Self::Answer, Unavailable>, updates: &UpdateSender) {
        report_flow_pairing_refusal(updates, outcome);
    }
}

/// Pair with a nearby computer or one at an address.
pub struct PairFlowPeer {
    pub target: FlowPairTarget,
}

impl Request for PairFlowPeer {
    type Answer = Result<(), FlowPairingCommandError>;

    async fn call(&self, client: &AgentClient) -> Result<Self::Answer, RpcError> {
        client
            .pair_flow_peer(context::current(), self.target.clone())
            .await
    }

    fn deliver(self, outcome: Result<Self::Answer, Unavailable>, updates: &UpdateSender) {
        report_flow_pairing_refusal(updates, outcome);
    }
}

/// The user saw the same code on both computers.
pub struct ConfirmFlowPairing;

impl Request for ConfirmFlowPairing {
    type Answer = Result<(), FlowPairingCommandError>;

    async fn call(&self, client: &AgentClient) -> Result<Self::Answer, RpcError> {
        client.confirm_flow_pairing(context::current()).await
    }

    fn deliver(self, outcome: Result<Self::Answer, Unavailable>, updates: &UpdateSender) {
        report_flow_pairing_refusal(updates, outcome);
    }
}

/// Also dismisses an attempt's result; pairing stays open.
pub struct CancelFlowPairing;

impl Request for CancelFlowPairing {
    type Answer = Result<(), FlowPairingCommandError>;

    async fn call(&self, client: &AgentClient) -> Result<Self::Answer, RpcError> {
        client.cancel_flow_pairing(context::current()).await
    }

    fn deliver(self, outcome: Result<Self::Answer, Unavailable>, updates: &UpdateSender) {
        report_flow_pairing_refusal(updates, outcome);
    }
}

/// An unreachable agent has nothing open to close.
pub struct StopFlowPairing;

impl Request for StopFlowPairing {
    type Answer = ();

    async fn call(&self, client: &AgentClient) -> Result<Self::Answer, RpcError> {
        client.stop_flow_pairing(context::current()).await
    }

    fn deliver(self, _: Result<Self::Answer, Unavailable>, _: &UpdateSender) {}
}

/// Local state changes only once the receiver has let the pairing go.
pub struct UnpairDevice {
    pub route: DeviceRoute,
    /// What the pairing's removal is for.
    pub intent: UnpairIntent,
}

impl Request for UnpairDevice {
    type Answer = Result<(), PairingFailure>;

    async fn call(&self, client: &AgentClient) -> Result<Self::Answer, RpcError> {
        client
            .unpair_device(context::current(), self.route.clone())
            .await
    }

    fn deliver(self, outcome: Result<Self::Answer, Unavailable>, updates: &UpdateSender) {
        let result = match outcome {
            Ok(Ok(())) => Ok(()),
            Ok(Err(failure)) => Err(UnpairFailure::Refused(failure)),
            Err(Unavailable) => Err(UnpairFailure::AgentUnreachable),
        };
        let _ = updates.send(GuiUpdate::DeviceUnpaired {
            route: self.route,
            intent: self.intent,
            result,
        });
    }
}

/// The first poll enables monitoring agent-side; the agent auto-disables it
/// once polls stop. An unreachable agent has nothing to drain.
#[cfg(all(target_os = "macos", debug_assertions))]
pub struct PollEventMonitor {
    pub reply: oneshot::Sender<Vec<openlogi_ipc::MonitorEvent>>,
}

#[cfg(all(target_os = "macos", debug_assertions))]
impl Request for PollEventMonitor {
    type Answer = Vec<openlogi_ipc::MonitorEvent>;

    async fn call(&self, client: &AgentClient) -> Result<Self::Answer, RpcError> {
        client.poll_event_monitor(context::current()).await
    }

    fn deliver(self, outcome: Result<Self::Answer, Unavailable>, _: &UpdateSender) {
        let _ = self.reply.send(outcome.unwrap_or_default());
    }
}

/// Route-scoped reads deliver the device verdict through their reply channel.
macro_rules! read_requests {
    ($($name:ident: $answer:ty => $method:ident),* $(,)?) => {
        $(
            #[doc = concat!("Read the device's `", stringify!($answer), "` through `reply`.")]
            pub struct $name {
                pub route: DeviceRoute,
                pub reply: oneshot::Sender<Result<$answer, WriteError>>,
            }

            impl Request for $name {
                type Answer = Result<$answer, WriteError>;

                async fn call(&self, client: &AgentClient) -> Result<Self::Answer, RpcError> {
                    client.$method(context::current(), self.route.clone()).await
                }

                fn deliver(self, outcome: Result<Self::Answer, Unavailable>, _: &UpdateSender) {
                    let _ = self.reply.send(or_unavailable(outcome));
                }
            }
        )*
    };
}

read_requests! {
    ReadDpi: DpiInfo => read_dpi,
    ReadSmartShift: SmartShiftStatus => read_smartshift,
    ReadDisableKeys: DisableKeysState => read_disable_keys,
    ReadReportRate: ReportRateInfo => read_report_rate,
    ReadPointerSpeed: PointerSpeed => read_pointer_speed,
    ReadSidetone: SidetoneLevel => read_sidetone,
    ReadMicGain: MicGain => read_mic_gain,
    ReadMicMute: bool => read_mic_mute,
    ReadHeadphoneVolume: HeadphoneVolume => read_headphone_volume,
    ReadMicPattern: MicPattern => read_mic_pattern,
    ReadMicBlend: MicBlend => read_mic_blend,
    ReadForceSensing: ForceSensingInfo => read_force_sensing,
    ReadBacklight: BacklightState => read_backlight,
    ReadEasySwitchHosts: EasySwitchHosts => read_easy_switch_hosts,
    ReadFnLock: FnLockState => read_fn_lock,
    ReadOnboard: OnboardState => read_onboard,
}

/// One variant per request type, so the state tests can see exactly what was
/// sent.
macro_rules! commands {
    ($($(#[$cfg:meta])* $variant:ident),* $(,)?) => {
        /// A request from the GPUI thread to the client thread.
        pub enum Command {
            $($(#[$cfg])* $variant($variant),)*
        }

        $($(#[$cfg])*
        impl From<$variant> for Command {
            fn from(request: $variant) -> Self {
                Self::$variant(request)
            }
        })*

        impl Command {
            pub(super) async fn run(
                self,
                client: Option<&AgentClient>,
                updates: &UpdateSender,
            ) -> Result<(), LinkLost> {
                match self {
                    $($(#[$cfg])* Self::$variant(request) => run(request, client, updates).await.map(|_| ()),)*
                }
            }

            pub(super) fn execute(
                self,
                client: AgentClient,
                updates: UpdateSender,
            ) -> Pin<Box<dyn Future<Output = PendingDelivery> + Send>> {
                match self {
                    $($(#[$cfg])* Self::$variant(request) => Box::pin(execute(request, client, updates)),)*
                }
            }
        }
    };
}

commands! {
    SetDpi,
    SetLighting,
    SetLight,
    SetLightManualPower,
    SetMicrophone,
    SetSmartShift,
    SetFnLock,
    SetReportRate,
    SetPointerSpeed,
    SetSidetone,
    SetMicGain,
    SetMicMute,
    SetHeadphoneVolume,
    SetMicBlend,
    SetMicPattern,
    SetForceSensing,
    SetBacklight,
    RenameEasySwitchHost,
    ReadDpi,
    ReadSmartShift,
    ReadFnLock,
    ReadReportRate,
    ReadPointerSpeed,
    ReadSidetone,
    ReadMicGain,
    ReadMicMute,
    ReadHeadphoneVolume,
    ReadMicBlend,
    ReadMicPattern,
    ReadForceSensing,
    ReadBacklight,
    ReadEasySwitchHosts,
    LoadConfig,
    ReadDisableKeys,
    SetDisableKeys,
    ReadOnboard,
    ReloadConfig,
    RequestAccessibilityPrompt,
    RetryConnection,
    StartPairing,
    PairDevice,
    CancelPairing,
    UnpairDevice,
    StartFlowPairing,
    PairFlowPeer,
    ConfirmFlowPairing,
    CancelFlowPairing,
    StopFlowPairing,
    #[cfg(all(target_os = "macos", debug_assertions))]
    PollEventMonitor,
}

#[cfg(test)]
pub(super) mod tests {
    use std::io::{Read as _, Seek as _};
    use std::sync::Arc;

    use super::*;

    /// Everything `run` logs on this thread.
    pub(in crate::services::ipc) fn logged(run: impl FnOnce()) -> String {
        let log = Arc::new(tempfile::tempfile().expect("a temporary log"));
        let subscriber = tracing_subscriber::fmt()
            .with_writer(Arc::clone(&log))
            .with_ansi(false)
            .finish();
        tracing::subscriber::with_default(subscriber, run);
        let mut log = log.as_ref();
        log.rewind().expect("the log is readable");
        let mut text = String::new();
        log.read_to_string(&mut text).expect("the log is text");
        text
    }

    /// A microphone write whose answer reaches nobody leaves its control
    /// waiting, so the log says which one.
    #[test]
    fn a_microphone_answer_nobody_receives_is_logged_with_its_device_and_write() {
        let (updates, received) = mpsc::unbounded_channel();
        drop(received);
        let route = || DeviceRoute::Direct {
            vendor_id: 0x046d,
            product_id: 0x0aaf,
        };
        let key = || ConfigKey::legacy_model("yeti-x");
        let sent: [WriteId; 6] = std::array::from_fn(|_| WriteId::next());
        let log = logged(|| {
            SetMicGain {
                route: route(),
                gain: MicGain::clamped(1),
                key: key(),
                write: sent[0],
            }
            .deliver(Err(Unavailable), &updates);
            SetMicMute {
                route: route(),
                mute: true,
                key: key(),
                write: sent[1],
            }
            .deliver(Err(Unavailable), &updates);
            SetHeadphoneVolume {
                route: route(),
                volume: HeadphoneVolume::clamped(1),
                key: key(),
                write: sent[2],
            }
            .deliver(Err(Unavailable), &updates);
            SetMicBlend {
                route: route(),
                blend: MicBlend::clamped(1),
                key: key(),
                write: sent[3],
            }
            .deliver(Err(Unavailable), &updates);
            SetMicPattern {
                route: route(),
                pattern: MicPattern::Cardioid,
                key: key(),
                write: sent[4],
            }
            .deliver(Err(Unavailable), &updates);
            SetMicrophone {
                id: "blue-yeti".into(),
                change: MicrophoneChange::Muted(true),
                write: sent[5],
            }
            .deliver(Err(Unavailable), &updates);
        });

        for (write, device) in sent.into_iter().zip([
            "yeti-x",
            "yeti-x",
            "yeti-x",
            "yeti-x",
            "yeti-x",
            "blue-yeti",
        ]) {
            let lost = format!("device={device} write={write:?}");
            assert!(log.contains(&lost), "no {lost:?} in {log:?}");
        }
    }

    #[test]
    fn a_pairing_command_the_agent_never_received_fails_the_window_out_of_waiting() {
        let (updates, mut received) = mpsc::unbounded_channel();

        StartPairing {
            selector: ReceiverSelector::First,
        }
        .deliver(Err(Unavailable), &updates);

        assert!(matches!(
            received.try_recv(),
            Ok(GuiUpdate::PairingUndeliverable(
                PairingFailure::AgentRestarted
            ))
        ));
    }

    #[test]
    fn an_accepted_pairing_command_reports_nothing() {
        // Progress arrives in the observed state; a local "accepted" would
        // only race it.
        let (updates, mut received) = mpsc::unbounded_channel();

        PairDevice { address: [0; 6] }.deliver(Ok(Ok(())), &updates);

        assert!(received.try_recv().is_err());
    }

    #[test]
    fn a_cancel_that_found_no_agent_releases_the_local_wait_with_an_error() {
        let (updates, mut received) = mpsc::unbounded_channel();

        CancelPairing.deliver(Err(Unavailable), &updates);

        assert!(matches!(
            received.try_recv(),
            Ok(GuiUpdate::PairingUndeliverable(
                PairingFailure::AgentRestarted
            ))
        ));
    }

    #[test]
    fn a_completed_cancel_acknowledges_even_without_a_snapshot_change() {
        let (updates, mut received) = mpsc::unbounded_channel();
        CancelPairing.deliver(Ok(Ok(())), &updates);
        assert!(matches!(
            received.try_recv(),
            Ok(GuiUpdate::PairingCancelled)
        ));
    }

    #[test]
    fn a_reload_that_never_reached_the_agent_is_not_a_verdict() {
        let (updates, mut received) = mpsc::unbounded_channel();

        ReloadConfig::default().deliver(Err(Unavailable), &updates);
        LoadConfig.deliver(Err(Unavailable), &updates);

        assert!(received.try_recv().is_err());
    }
}
