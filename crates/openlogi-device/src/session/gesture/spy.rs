//! Host mode for mice with onboard profiles. With a known layout, captured
//! buttons are muted in the `0x8110` mapping and dispatched from spy reports.

use std::sync::{Arc, Mutex, PoisonError};

use hidpp::{
    channel::HidppChannel,
    device::Device,
    feature::{
        CreatableFeature,
        mouse_button_spy::{MouseButtonSpyEvent, MouseButtonSpyFeature},
        onboard_profiles::{OnboardMode, OnboardProfilesFeature},
        root::RootFeature,
    },
    protocol::{
        DeviceIndex,
        v20::{self, FeatureIndex, Hidpp20Error},
    },
};
use openlogi_core::binding::ButtonId;
use openlogi_core::hid::{ProfileIndex, ReportRate, WriteError};
use tokio::sync::mpsc;
use tracing::{debug, info, warn};

use super::CapturedInput;
use crate::SharedChannel;
use crate::session::capture_restore::{CaptureError, listed_index};
use crate::write::set_report_rate_on;

/// Onboard state a capture session sets up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OnboardTarget {
    /// Host mode.
    Host(HostMode),
    /// An onboard profile.
    Profile(ProfileIndex),
}

/// Where host mode sends one button slot's presses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotRoute {
    /// The button's own HID report, as the OS sees it.
    Native,
    /// Muted in the mapping and dispatched from spy reports.
    Captured,
}

/// Host-mode capture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostMode {
    /// Empty for a model whose layout nobody has dumped: host mode then
    /// captures no buttons.
    pub slots: Vec<(ButtonId, SlotRoute)>,
    /// Report rate to set.
    pub report_rate: Option<ReportRate>,
}

impl HostMode {
    fn mapping(&self) -> Vec<u8> {
        self.slots
            .iter()
            .map(|&(button, route)| match route {
                SlotRoute::Captured => 0,
                SlotRoute::Native => native_hid_button(button),
            })
            .collect()
    }

    fn captured(&self) -> impl Iterator<Item = (u8, ButtonId)> + '_ {
        self.slots
            .iter()
            .zip(0u8..)
            .filter(|((_, route), _)| *route == SlotRoute::Captured)
            .map(|(&(button, _), slot)| (slot, button))
    }
}

// Checked on a G502 LIGHTSPEED: only these send anything natively. Other
// models' factory tables are unverified.
fn native_hid_button(button: ButtonId) -> u8 {
    match button {
        ButtonId::LeftClick => 1,
        ButtonId::RightClick => 2,
        ButtonId::MiddleClick => 3,
        ButtonId::Back => 4,
        ButtonId::Forward => 5,
        _ => 0,
    }
}

pub(super) struct ArmedOnboard {
    shared: SharedChannel,
    onboard_index: FeatureIndex,
    mode: ArmedMode,
}

enum ArmedMode {
    Host {
        /// `None` without a layout: no mapping is written and no button
        /// captured.
        spy: Option<ArmedSpy>,
        host: HostMode,
    },
    Profile(ProfileIndex),
}

struct ArmedSpy {
    index: FeatureIndex,
    captured: Vec<(u8, ButtonId)>,
    /// Behind a `Mutex` because a rearm, which takes `&self`, replaces it when a
    /// power cycle put the mouse back onboard.
    baseline: Mutex<Baseline>,
}

#[derive(Clone, Debug)]
enum Baseline {
    Unread,
    NoSlots,
    Mapping(Vec<u8>),
}

impl ArmedSpy {
    fn feature(
        &self,
        chan: &Arc<HidppChannel>,
        device_index: DeviceIndex,
    ) -> MouseButtonSpyFeature {
        MouseButtonSpyFeature::new(Arc::clone(chan), device_index, self.index)
    }
}

impl ArmedOnboard {
    pub(super) fn spy(&self) -> Option<(FeatureIndex, Vec<(u8, ButtonId)>)> {
        match &self.mode {
            ArmedMode::Host { spy: Some(spy), .. } => Some((spy.index, spy.captured.clone())),
            ArmedMode::Host { spy: None, .. } | ArmedMode::Profile(_) => None,
        }
    }

    pub(super) fn is_host(&self) -> bool {
        matches!(self.mode, ArmedMode::Host { .. })
    }

    pub(super) fn restore(&self) -> Option<HostRestore> {
        match &self.mode {
            ArmedMode::Host { spy, .. } => Some(HostRestore {
                onboard_index: self.onboard_index,
                spy: spy.as_ref().map(|spy| SpyRestore {
                    index: spy.index,
                    baseline: spy
                        .baseline
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .clone(),
                }),
            }),
            ArmedMode::Profile(_) => None,
        }
    }

    pub(super) fn captured_count(&self) -> usize {
        self.spy().map_or(0, |(_, captured)| captured.len())
    }

    pub(super) async fn rearm(&self) -> Result<(), CaptureError> {
        let onboard = self.onboard();
        match &self.mode {
            ArmedMode::Host { spy, host } => self.apply_host(&onboard, spy.as_ref(), host).await,
            ArmedMode::Profile(index) => apply_profile(&onboard, *index)
                .await
                .map_err(CaptureError::from),
        }
    }

    fn onboard(&self) -> OnboardProfilesFeature {
        OnboardProfilesFeature::new(
            Arc::clone(self.shared.channel()),
            self.shared.device_index(),
            self.onboard_index,
        )
    }

    async fn apply_host(
        &self,
        onboard: &OnboardProfilesFeature,
        spy: Option<&ArmedSpy>,
        host: &HostMode,
    ) -> Result<(), CaptureError> {
        let feature = spy.map(|spy| spy.feature(self.shared.channel(), self.shared.device_index()));
        if let (Some(spy), Some(feature)) = (spy, &feature)
            && let found @ (Baseline::NoSlots | Baseline::Mapping(_)) =
                read_baseline(onboard, feature, &host.mapping()).await
        {
            *spy.baseline.lock().unwrap_or_else(PoisonError::into_inner) = found;
        }
        onboard.set_mode(OnboardMode::Host).await?;
        if let Some(feature) = &feature {
            feature.set_mapping(&host.mapping()).await?;
            feature.start_spy().await?;
        }
        if let Some(rate) = host.report_rate {
            // The mouse takes a rate write only in host mode, so it goes here.
            match set_report_rate_on(&self.shared, rate).await {
                Ok(_) => {}
                Err(WriteError::FeatureUnsupported { .. }) => {
                    debug!("report rate on a mouse without one — ignored");
                }
                Err(error) => return Err(CaptureError::Hidpp(format!("report rate: {error}"))),
            }
        }
        Ok(())
    }
}

/// The mapping to put back when this mouse leaves host mode, read before it
/// enters: reverse-engineered, the mouse keeps a mapping written in host mode
/// after returning to onboard mode, until a power cycle (measured on a
/// G502 X). The table belongs to the mouse and is not always the identity: a
/// G903's shipped profile reads `01 02 03 00 ..` (#2178), a G502 X's `01..0b`.
///
/// Only a mouse found onboard has one to give, and a read works there on both
/// models. In host mode the table is this session's own or a crash's leftover,
/// so a rearm keeps the baseline it holds and a first arm goes without: the
/// accepted cost is a crashed session's mouse staying muted until a power
/// cycle. Onboard proves no power cycle either, because the mouse keeps the
/// table host mode wrote: a read equal to `ours`, what this session writes, is
/// treated the same way. Any other table replaces the baseline.
///
/// Read over the mouse's whole slot count, because the write pads to sixteen
/// with zeros. An empty read is a mouse with no slots: returned as it is, so
/// the exit knows nothing is owed, and never written. Any failure warns and
/// yields `Unread`: a mapping that cannot be restored costs less than a mouse
/// that cannot arm.
async fn read_baseline(
    onboard: &OnboardProfilesFeature,
    spy: &MouseButtonSpyFeature,
    ours: &[u8],
) -> Baseline {
    match onboard.get_mode().await {
        Ok(OnboardMode::Onboard) => {}
        Ok(OnboardMode::Host) => {
            debug!("mouse already in host mode: its 0x8110 mapping is not a baseline");
            return Baseline::Unread;
        }
        Err(error) => {
            warn!(?error, "reading the onboard mode before host mode failed");
            return Baseline::Unread;
        }
    }
    let read = match spy.get_button_count().await {
        Ok(count) => spy.get_mapping(count).await,
        Err(error) => Err(error),
    };
    match read {
        Ok(found) if !found.is_empty() && is_ours(&found, ours) => {
            warn!("0x8110 mapping found onboard is the one host mode writes: not a baseline");
            Baseline::Unread
        }
        Ok(found) if found.is_empty() => Baseline::NoSlots,
        Ok(found) => Baseline::Mapping(found),
        Err(error) => {
            warn!(?error, "reading the 0x8110 button mapping failed");
            Baseline::Unread
        }
    }
}

/// The write pads with zeros. A mouse whose real table happens to match loses
/// nothing, since its table then needs no restoring.
fn is_ours(found: &[u8], ours: &[u8]) -> bool {
    let mut written = ours.to_vec();
    written.resize(found.len(), 0);
    found == written
}

/// The two writes are independent, because a failed mapping write must not
/// strand the mouse in host mode.
struct HostExit {
    /// The mapping write succeeded, or had nothing to write. A session
    /// without a spy wrote no mapping, so it owes none.
    mapped: bool,
    left: Result<(), Hidpp20Error>,
}

/// The mapping goes first, while the mouse is still in host mode (observed on a
/// G502 X: outside host mode the write errors). Without a baseline no mapping
/// is written: inventing one could switch on slots the mouse had off. An empty
/// baseline is a mouse with no slots, which has nothing to restore.
async fn leave_host_mode(
    onboard: &OnboardProfilesFeature,
    spy: Option<(&MouseButtonSpyFeature, &Baseline)>,
) -> HostExit {
    let mapped = match spy {
        None | Some((_, Baseline::NoSlots)) => true,
        Some((spy, Baseline::Mapping(mapping))) => {
            let written = spy.set_mapping(mapping).await;
            if let Err(error) = &written {
                warn!(?error, "restoring the 0x8110 button mapping failed");
            }
            written.is_ok()
        }
        Some((_, Baseline::Unread)) => {
            warn!("no 0x8110 baseline: the button mapping could not be restored");
            true
        }
    };
    let left = onboard.set_mode(OnboardMode::Onboard).await;
    if let Err(error) = &left {
        warn!(?error, "leaving host mode failed");
    }
    HostExit { mapped, left }
}

/// A session restores its own mapping before a successor arms, so host mode
/// here is another program's, or that of a session that died or a previous
/// run: there is no baseline, and the mapping stays as it is until a power
/// cycle.
async fn apply_profile(
    onboard: &OnboardProfilesFeature,
    index: ProfileIndex,
) -> Result<(), Hidpp20Error> {
    if onboard.get_mode().await? != OnboardMode::Onboard {
        warn!("found in host mode: the 0x8110 button mapping could not be restored");
        onboard.set_mode(OnboardMode::Onboard).await?;
    }
    if onboard.get_current_profile().await? != Some(index.get()) {
        onboard.set_current_profile(index.get()).await?;
    }
    Ok(())
}

// Ownership is recorded before the first write so a failure can roll back.
pub(super) async fn arm_onboard(
    device: &Device,
    shared: &SharedChannel,
    target: &OnboardTarget,
    armed: &mut Option<ArmedOnboard>,
) -> Result<(), CaptureError> {
    let root = device.root();
    let Some(onboard_info) = root.get_feature(OnboardProfilesFeature::ID).await? else {
        debug!("onboard target on a device without 0x8100 — ignored");
        return Ok(());
    };
    let mode = match target {
        OnboardTarget::Profile(index) => ArmedMode::Profile(*index),
        OnboardTarget::Host(host) => {
            // Without a layout there is no mapping to write, so no spy either.
            let spy = if host.slots.is_empty() {
                None
            } else {
                let Some(spy_info) = root.get_feature(MouseButtonSpyFeature::ID).await? else {
                    debug!("host mode requested on a device without 0x8110 — ignored");
                    return Ok(());
                };
                Some(ArmedSpy {
                    index: spy_info.index,
                    captured: host.captured().collect(),
                    baseline: Mutex::new(Baseline::Unread),
                })
            };
            ArmedMode::Host {
                spy,
                host: host.clone(),
            }
        }
    };
    let state = armed.insert(ArmedOnboard {
        shared: shared.clone(),
        onboard_index: onboard_info.index,
        mode,
    });
    let onboard = state.onboard();
    match &state.mode {
        ArmedMode::Host { spy, host } => {
            state.apply_host(&onboard, spy.as_ref(), host).await?;
            let captured = spy.as_ref().map_or(0, |spy| spy.captured.len());
            info!(captured, "host mode active");
        }
        ArmedMode::Profile(index) => {
            apply_profile(&onboard, *index).await?;
        }
    }
    Ok(())
}

#[derive(Debug)]
pub(crate) struct HostRestore {
    onboard_index: FeatureIndex,
    /// `None` for a session that captured no buttons.
    spy: Option<SpyRestore>,
}

#[derive(Debug)]
struct SpyRestore {
    index: FeatureIndex,
    baseline: Baseline,
}

impl HostRestore {
    /// This restore with its feature indexes looked up through `root`, or
    /// `None` when the device lists no `0x8100` there and so has no host mode
    /// to leave.
    pub(crate) async fn relocated(&self, root: &RootFeature) -> Result<Option<Self>, Hidpp20Error> {
        let Some(onboard_index) = listed_index(root, OnboardProfilesFeature::ID).await? else {
            return Ok(None);
        };
        let spy = match &self.spy {
            Some(spy) => listed_index(root, MouseButtonSpyFeature::ID)
                .await?
                .map(|index| SpyRestore {
                    index,
                    baseline: spy.baseline.clone(),
                }),
            None => None,
        };
        Ok(Some(Self { onboard_index, spy }))
    }

    /// `false` keeps the restore owed. A mouse found onboard completes it
    /// without a write, so a mapping-only failure, which still left host mode,
    /// stays stale until a power cycle: the retry has nothing it can do.
    pub(crate) async fn restore_on(
        &self,
        chan: &Arc<HidppChannel>,
        device_index: DeviceIndex,
    ) -> bool {
        let spy = self.spy.as_ref().map(|spy| {
            (
                MouseButtonSpyFeature::new(Arc::clone(chan), device_index, spy.index),
                &spy.baseline,
            )
        });
        let onboard =
            OnboardProfilesFeature::new(Arc::clone(chan), device_index, self.onboard_index);
        if let Some((spy, _)) = &spy
            && let Err(error) = spy.stop_spy().await
        {
            debug!(?error, "stopping 0x8110 spy failed");
        }
        // A mouse already onboard (host mode never took) refuses the mapping
        // write, which would leave this restore owed forever.
        if matches!(onboard.get_mode().await, Ok(OnboardMode::Onboard)) {
            return true;
        }
        let exit = leave_host_mode(
            &onboard,
            spy.as_ref().map(|(spy, baseline)| (spy, *baseline)),
        )
        .await;
        exit.mapped && exit.left.is_ok()
    }
}

pub(super) fn decode_mask(
    msg: &v20::Message,
    device_index: DeviceIndex,
    spy_index: FeatureIndex,
) -> Option<u16> {
    let header = msg.header();
    if header.device_index != device_index
        || header.feature_index != spy_index
        || header.software_id.to_lo() != 0
    {
        return None;
    }
    match MouseButtonSpyEvent::decode(header.function_id.to_lo(), &msg.extend_payload())? {
        MouseButtonSpyEvent::Buttons { mask } => Some(mask),
        _ => None,
    }
}

#[derive(Default)]
pub(super) struct SpyEdges {
    held: u16,
    sink: Option<mpsc::UnboundedSender<CapturedInput>>,
}

impl SpyEdges {
    pub(super) fn attach(&mut self, sink: mpsc::UnboundedSender<CapturedInput>) {
        self.sink = Some(sink);
    }

    /// A mouse that power-cycled reports the held buttons up only as an
    /// unchanged mask, which is no edge, so say their presses ended. That is
    /// not a release: a waiting click must not run.
    pub(super) fn interrupt(&mut self) {
        if self.held != 0
            && let Some(sink) = &self.sink
        {
            let _ = sink.send(CapturedInput::Interrupted);
        }
        self.held = 0;
    }

    pub(super) fn on_mask(
        &mut self,
        mask: u16,
        captured: &[(u8, ButtonId)],
        sink: &mpsc::UnboundedSender<CapturedInput>,
    ) {
        let changed = mask ^ self.held;
        self.held = mask;
        for &(slot, button) in captured {
            let bit = 1u16 << slot;
            if changed & bit == 0 {
                continue;
            }
            let input = if mask & bit == 0 {
                CapturedInput::ButtonUp(button)
            } else {
                CapturedInput::ButtonDown(button)
            };
            let _ = sink.send(input);
        }
    }
}

#[cfg(test)]
mod tests {
    use hidpp::nibble::U4;

    use super::*;

    fn host() -> HostMode {
        HostMode {
            slots: vec![
                (ButtonId::LeftClick, SlotRoute::Native),
                (ButtonId::RightClick, SlotRoute::Native),
                (ButtonId::MiddleClick, SlotRoute::Native),
                (ButtonId::Back, SlotRoute::Captured),
                (ButtonId::Forward, SlotRoute::Native),
                (ButtonId::G6, SlotRoute::Captured),
                (ButtonId::WheelTiltRight, SlotRoute::Native),
            ],
            report_rate: None,
        }
    }

    #[test]
    fn mapping_mutes_captured_slots_and_keeps_native_buttons() {
        assert_eq!(host().mapping(), [1, 2, 3, 0, 5, 0, 0]);
        assert_eq!(
            host().captured().collect::<Vec<_>>(),
            [(3, ButtonId::Back), (5, ButtonId::G6)]
        );
    }

    /// The G502 X LIGHTSPEED puts the sniper on slot 4 and Forward on slot 5;
    /// the mapping follows the button, not the slot index. Built by hand
    /// because the layout lives in `openlogi-core`'s gaming table.
    #[test]
    fn mapping_sends_forward_from_slot_five_and_nothing_for_a_captured_slot_four() {
        let host = HostMode {
            slots: vec![
                (ButtonId::LeftClick, SlotRoute::Native),
                (ButtonId::RightClick, SlotRoute::Native),
                (ButtonId::MiddleClick, SlotRoute::Native),
                (ButtonId::Back, SlotRoute::Native),
                (ButtonId::G6, SlotRoute::Captured),
                (ButtonId::Forward, SlotRoute::Native),
            ],
            report_rate: None,
        };
        assert_eq!(host.mapping(), [1, 2, 3, 4, 0, 5]);
        assert_eq!(host.captured().collect::<Vec<_>>(), [(4, ButtonId::G6)]);
    }

    #[test]
    fn edges_follow_captured_bits_only() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let captured = host().captured().collect::<Vec<_>>();
        let mut edges = SpyEdges::default();
        edges.on_mask(0b10_1001, &captured, &tx); // left, Back, G6 down
        edges.on_mask(0b10_0001, &captured, &tx); // Back up
        edges.on_mask(0, &captured, &tx); // G6 up
        let got: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        assert_eq!(
            got,
            [
                CapturedInput::ButtonDown(ButtonId::Back),
                CapturedInput::ButtonDown(ButtonId::G6),
                CapturedInput::ButtonUp(ButtonId::Back),
                CapturedInput::ButtonUp(ButtonId::G6),
            ]
        );
    }

    /// A mouse that power-cycles with G-Shift or DPI shift held never reports
    /// the release, so the reconnect has to end the press. It must not look
    /// like a release, or a long-press button would run its click.
    #[test]
    fn a_reconnect_interrupts_the_buttons_still_held() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let captured = host().captured().collect::<Vec<_>>();
        let mut edges = SpyEdges::default();
        edges.attach(tx.clone());
        edges.interrupt(); // nothing held: nothing to say
        edges.on_mask(0b10_1000, &captured, &tx); // Back, G6 down
        edges.interrupt();
        edges.on_mask(0, &captured, &tx); // the woken mouse's all-up report
        let got: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        assert_eq!(
            got,
            [
                CapturedInput::ButtonDown(ButtonId::Back),
                CapturedInput::ButtonDown(ButtonId::G6),
                CapturedInput::Interrupted,
            ]
        );
    }

    #[test]
    fn decodes_only_this_sessions_spy_reports() {
        let msg = |device_index, feature_index, software_id| {
            let mut payload = [0; 16];
            payload[..2].copy_from_slice(&[0x01, 0x00]);
            v20::Message::Long(
                v20::MessageHeader {
                    device_index,
                    feature_index: FeatureIndex::new(feature_index),
                    function_id: U4::from_lo(0),
                    software_id: U4::from_lo(software_id),
                },
                payload,
            )
        };
        assert_eq!(
            decode_mask(
                &msg(DeviceIndex::new(1), 10, 0),
                DeviceIndex::new(1),
                FeatureIndex::new(10)
            ),
            Some(0x0100)
        );
        assert_eq!(
            decode_mask(
                &msg(DeviceIndex::new(2), 10, 0),
                DeviceIndex::new(1),
                FeatureIndex::new(10)
            ),
            None
        );
        assert_eq!(
            decode_mask(
                &msg(DeviceIndex::new(1), 9, 0),
                DeviceIndex::new(1),
                FeatureIndex::new(10)
            ),
            None
        );
        assert_eq!(
            decode_mask(
                &msg(DeviceIndex::new(1), 10, 3),
                DeviceIndex::new(1),
                FeatureIndex::new(10)
            ),
            None
        );
    }
}
