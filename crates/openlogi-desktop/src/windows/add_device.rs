//! The "Add device" window — drives a wireless pairing session.
//!
//! Pairing runs in the **agent** (it owns device I/O, so it opens the receiver,
//! not the GUI). This window is a thin state machine that talks to the agent
//! over IPC:
//!
//! - The buttons send [`StartPairing`] / [`PairDevice`] / [`CancelPairing`]
//!   through the agent IPC client.
//! - [`PairingUi`] — the latest session state, taken from the agent's observed
//!   state by the runtime via [`apply_state`], or a refusal the agent never
//!   turned into a session via [`apply_undeliverable`]. The view observes it
//!   and repaints on change.
//!
//! Bolt is interactive (discover → pick → enter a passkey on the device);
//! Unifying just opens a lock and waits for the next device to link, so it
//! jumps straight from *searching* to *paired*.

use std::mem::Discriminant;
use std::time::{Duration, Instant};

use crate::ui::theme::FocusRingStyle as _;
use gpui::{
    App, Context, ElementId, FocusHandle, FontWeight, Global, InteractiveElement, IntoElement,
    KeyDownEvent, ParentElement as _, Render, ScrollHandle, SharedString, Size,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div,
    prelude::FluentBuilder as _, px, svg,
};
use gpui_kit::base::Button as BaseButton;
use gpui_kit::component::{
    Icon, IconName, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    scroll::ScrollableElement as _,
    spinner::Spinner,
    v_flex,
};
use openlogi_core::device::ReceiverInfo;
use openlogi_core::hid::{Click, PasskeyMethod, ReceiverSelector, find_receiver, pairing};
use openlogi_ipc::{FoundDevice, PairingFailure, PairingPhase};

use crate::app::menu::{DIALOG_KEY_CONTEXT, Dismiss};
use crate::services::ipc::{CancelPairing, Command, PairDevice, StartPairing};
use crate::state::{AppState, StateEvent};
use crate::ui::components::control_button;
use crate::ui::theme::{self, Palette, PressableStyle as _, Typography as _};
use crate::windows::{self, AuxWindow};

/// The pairing flow as the window renders it: the agent's [`PairingPhase`]
/// plus local command failures and cancellation awaiting acknowledgement.
#[derive(Clone, Default, PartialEq, Eq)]
pub enum PairingUi {
    /// No session in flight (initial, or after Done / dismissing a failure).
    #[default]
    Idle,
    /// Discovery (Bolt) or the pairing lock (Unifying) is open.
    Searching,
    /// Bolt: devices discovered so far, awaiting the user's pick.
    Found(Vec<FoundDevice>),
    /// A device was picked; waiting for the receiver's next step.
    Pairing,
    /// Bolt: the device asks the user to enter a passkey.
    Passkey(PasskeyMethod),
    /// A device paired into `slot`.
    Paired { slot: u8 },
    /// The session ended without pairing.
    Failed(PairingFailure),
    /// A command failed without an agent session to carry its explanation.
    /// Empty snapshots cannot dismiss this local result.
    CommandFailed(PairingFailure),
    /// Waiting for the agent to restore the receiver and release its session.
    Cancelling,
}

impl Global for PairingUi {}

/// A step the receiver ends by itself after a fixed time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TimedStage {
    /// The receiver is searching: Bolt discovery, or the Unifying lock.
    Search,
    /// The receiver waits for the passkey.
    Passkey,
}

impl TimedStage {
    fn of(ui: &PairingUi) -> Option<Self> {
        match ui {
            PairingUi::Searching | PairingUi::Found(_) => Some(Self::Search),
            PairingUi::Passkey(_) => Some(Self::Passkey),
            PairingUi::Idle
            | PairingUi::Pairing
            | PairingUi::Paired { .. }
            | PairingUi::Failed(_)
            | PairingUi::CommandFailed(_)
            | PairingUi::Cancelling => None,
        }
    }

    fn window(self) -> Duration {
        match self {
            Self::Search => pairing::search_window(),
            Self::Passkey => pairing::PASSKEY_WINDOW,
        }
    }
}

/// How near its end a step counts as run out when the session fails: the
/// receiver's report and this window's clock do not start at the same instant.
const RAN_OUT_SLACK: Duration = Duration::from_secs(2);

/// The receiver's own deadline for the step on screen. Written only by
/// [`set_ui`], next to the [`PairingUi`] it is derived from.
///
/// The agent's phase carries no start time, so a step is counted from when
/// this app first saw it: the seconds shown can be a moment off the
/// receiver's, and by more after the app reconnects to a session under way.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct StageClock {
    /// The timed step in progress and when it began.
    running: Option<(TimedStage, Instant)>,
    /// The step whose time had run out when the session failed.
    ran_out: Option<TimedStage>,
}

impl Global for StageClock {}

impl StageClock {
    /// The clock after the flow moves to `next` at `now`. A step that only
    /// updates — more devices found during one search — keeps its start.
    fn advance(self, next: &PairingUi, now: Instant) -> Self {
        if matches!(next, PairingUi::Failed(_)) {
            let ran_out = self.running.and_then(|(stage, since)| {
                let spent = now.saturating_duration_since(since) + RAN_OUT_SLACK;
                (spent >= stage.window()).then_some(stage)
            });
            // A second, different failure does not undo what the first showed.
            return Self {
                running: None,
                ran_out: ran_out.or(self.ran_out),
            };
        }
        let running = TimedStage::of(next).map(|stage| match self.running {
            Some((current, since)) if current == stage => (stage, since),
            _ => (stage, now),
        });
        Self {
            running,
            ran_out: None,
        }
    }

    /// Whole seconds the receiver still gives the step in progress, rounded up.
    fn seconds_left(self, now: Instant) -> Option<u64> {
        let (stage, since) = self.running?;
        let left = stage
            .window()
            .saturating_sub(now.saturating_duration_since(since));
        Some(left.as_secs() + u64::from(left.subsec_nanos() > 0))
    }
}

/// The one place the pairing step changes, so the receiver's deadline for it
/// moves with it.
fn set_ui(cx: &mut App, next: PairingUi) {
    cx.set_global(stage_clock(cx).advance(&next, now(cx)));
    cx.set_global(next);
}

/// The user's pairing target outlives the auxiliary window, just like the
/// agent's session. Closing a window must not discard the target for Retry.
#[derive(Default)]
struct PairingSelection(Option<ReceiverInfo>);

impl Global for PairingSelection {}

/// Open the Add Device window. The user chooses a receiver before discovery
/// starts; re-opening an active session just focuses the existing window.
pub fn open(cx: &mut App) {
    windows::open_or_focus(
        |reg| &mut reg.add_device,
        window_title(),
        Size::new(px(520.), px(400.)),
        AddDeviceView::new,
        cx,
    );
}

/// The window's native title — one definition for open and the live-language
/// retitle ([`windows::retitle_open`]), so the two cannot drift.
pub(crate) fn window_title() -> SharedString {
    tr!("pairing.add_device")
}

/// Show the agent's pairing session. `None` is no session — including after a
/// cancel, and after an agent restart, which is why a window left mid-flow no
/// longer needs a terminal event synthesized on its behalf.
///
/// The accumulation this used to do (collecting discovered devices out of an
/// event stream) belongs to the agent, which is the side that knows what it has
/// discovered; nothing is folded here any more.
pub fn apply_state(cx: &mut App, phase: Option<PairingPhase>) {
    if matches!(cx.try_global::<PairingUi>(), Some(PairingUi::Cancelling)) {
        // Only the command acknowledgement proves cancellation finished.
        return;
    }
    if phase.is_none()
        && matches!(
            cx.try_global::<PairingUi>(),
            Some(PairingUi::CommandFailed(_))
        )
    {
        // A refusal never created a session. Its refreshed empty snapshot
        // acknowledges no UI action and must not erase the error or Retry.
        return;
    }
    let next = match phase {
        None => PairingUi::Idle,
        Some(PairingPhase::Searching) => PairingUi::Searching,
        Some(PairingPhase::Found(devices)) => PairingUi::Found(devices),
        Some(PairingPhase::Pairing) => PairingUi::Pairing,
        Some(PairingPhase::Passkey(method)) => PairingUi::Passkey(method),
        Some(PairingPhase::Paired { slot }) => PairingUi::Paired { slot },
        Some(PairingPhase::Failed(failure)) => PairingUi::Failed(failure),
    };
    if cx.try_global::<PairingUi>() == Some(&next) {
        return;
    }
    set_ui(cx, next);
}

/// Report an undelivered or refused command separately from a session result.
/// Retry, cancellation acknowledgement, or a new session replaces this verdict.
pub fn apply_undeliverable(cx: &mut App, failure: PairingFailure) {
    set_ui(cx, PairingUi::CommandFailed(failure));
}

/// The agent has finished cancellation, including when no session existed.
pub fn apply_cancelled(cx: &mut App) {
    set_ui(cx, PairingUi::Idle);
}

pub(crate) fn pairing_failure_text(failure: &PairingFailure) -> String {
    match failure {
        PairingFailure::Hid { message } => {
            tr!("pairing.hid_transport_error", message => message.clone()).to_string()
        }
        PairingFailure::ReceiverNotFound => tr!("pairing.pairing_receiver_not_found").to_string(),
        PairingFailure::Register { message } => {
            tr!("pairing.receiver_register_error", message => message.clone()).to_string()
        }
        PairingFailure::Timeout => tr!("pairing.pairing_timed_out").to_string(),
        PairingFailure::Device { code } => tr!(
            "pairing.receiver_pairing_error",
            code => format!("0x{code:02x}"),
        )
        .to_string(),
        PairingFailure::Cancelled => tr!("pairing.pairing_was_cancelled").to_string(),
        PairingFailure::ReceiverBusy => {
            tr!("pairing.the_receiver_is_busy_try_pairing_again").to_string()
        }
        PairingFailure::WatcherUnavailable => tr!("pairing.pairing_agent_not_ready").to_string(),
        PairingFailure::AgentRestarted => tr!("agent.agent_restarted_during_pairing").to_string(),
        PairingFailure::ReceiverAccessUnavailable => {
            tr!("pairing.pairing_receiver_access_unrecorded").to_string()
        }
        PairingFailure::AlreadyActive => {
            tr!("pairing.a_pairing_session_is_already_active").to_string()
        }
        PairingFailure::UnknownDevice => {
            tr!("pairing.pairing_device_no_longer_available").to_string()
        }
        PairingFailure::NoActiveSession => tr!("pairing.no_pairing_session_is_active").to_string(),
        PairingFailure::ReceiverFull => tr!("pairing.receiver_full").to_string(),
    }
}

fn send(cx: &App, command: impl Into<Command>) {
    if let Some(state) = AppState::try_global(cx) {
        let _ = state.read(cx).ipc_sender().send(command.into());
    }
}

fn receiver_selector(receiver: &ReceiverInfo) -> Option<ReceiverSelector> {
    find_receiver(receiver.vendor_id, receiver.product_id)?;
    let uid = receiver.unique_id.as_ref().filter(|uid| !uid.is_empty())?;
    Some(ReceiverSelector::ReceiverUid {
        product_id: receiver.product_id,
        uid: uid.clone(),
    })
}

fn start_search(cx: &mut App, selector: ReceiverSelector) {
    set_ui(cx, PairingUi::Searching);
    send(cx, StartPairing { selector });
}

fn cancel_search(cx: &mut App) {
    set_ui(cx, PairingUi::Cancelling);
    send(cx, CancelPairing);
}

/// Standalone Add Device window root view.
pub struct AddDeviceView {
    focus_handle: FocusHandle,
    /// The step last shown, to tell a new step from an update within one.
    step: Discriminant<PairingUi>,
    rows: Rows,
    scroll: ScrollHandle,
    /// The row last scrolled into view, so a frame without a focus change
    /// leaves the scroll position to the user.
    revealed: Option<FocusHandle>,
    appearance_obs: Option<Subscription>,
    #[expect(dead_code, reason = "held to keep the PairingUi observer alive")]
    state_obs: Subscription,
    #[expect(
        dead_code,
        reason = "held to repaint when the receiver inventory changes"
    )]
    inventory_obs: Subscription,
    #[expect(dead_code, reason = "held to take focus back from a row that is gone")]
    focus_lost_obs: Subscription,
    /// Repaints the seconds left; held only while a timed step is on screen.
    countdown: Option<Task<()>>,
}

/// How often a running countdown repaints.
const COUNTDOWN_TICK: Duration = Duration::from_secs(1);

/// The current step's [`choice_row`]s in the order they are shown.
#[derive(Default)]
struct Rows(Vec<Row>);

struct Row {
    id: ElementId,
    /// The row's place among the children of the scrolled body.
    child: usize,
    focus: FocusHandle,
}

impl Rows {
    /// Append a row, keeping the focus handle it had in the last frame: the
    /// list may grow or shrink around the row the user is on.
    fn push(&mut self, id: ElementId, child: usize, last: &Rows, cx: &App) -> FocusHandle {
        let focus = last
            .0
            .iter()
            .find(|row| row.id == id)
            .map_or_else(|| cx.focus_handle(), |row| row.focus.clone());
        self.0.push(Row {
            id,
            child,
            focus: focus.clone(),
        });
        focus
    }

    fn focused(&self, window: &Window) -> Option<usize> {
        self.0.iter().position(|row| row.focus.is_focused(window))
    }

    /// The row `key` moves to. Without a focused row, it enters the list from
    /// the end it points away from; past either end there is nothing to move to.
    fn target(&self, key: &str, window: &Window) -> Option<&Row> {
        let last = self.0.len().checked_sub(1)?;
        let focused = self.focused(window);
        let index = match key {
            "down" => focused.map_or(0, |index| index + 1),
            "up" => focused.map_or(Some(last), |index| index.checked_sub(1))?,
            "home" => 0,
            "end" => last,
            _ => return None,
        };
        self.0.get(index)
    }
}

impl AddDeviceView {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);
        // A new step replaces the controls, usually including the one just
        // clicked. Focus left on a control that is gone strands Tab, so the
        // window takes focus back and Tab starts from the new step's first
        // control.
        let state_obs = cx.observe_global_in::<PairingUi>(window, |this, window, cx| {
            let step = current_step(cx);
            if step != this.step {
                this.step = step;
                this.focus_handle.focus(window, cx);
            }
            this.sync_countdown(cx);
            cx.notify();
        });
        let inventory_obs = AppState::repaint_on(cx, |event| {
            matches!(
                event,
                StateEvent::InventoryChanged | StateEvent::AgentChanged
            )
        });
        // A row can also go without a new step, with the receiver it names.
        let focus_lost_obs = cx.on_focus_lost(window, |this, window, cx| {
            this.focus_handle.focus(window, cx);
        });
        // The window may open on a session already at a timed step.
        let countdown = stage_clock(cx)
            .running
            .is_some()
            .then(|| Self::countdown(cx));
        Self {
            focus_handle,
            step: current_step(cx),
            rows: Rows::default(),
            scroll: ScrollHandle::new(),
            revealed: None,
            appearance_obs: None,
            state_obs,
            inventory_obs,
            focus_lost_obs,
            countdown,
        }
    }

    /// Keep the repaint task for exactly as long as a timed step is shown.
    fn sync_countdown(&mut self, cx: &mut Context<Self>) {
        if stage_clock(cx).running.is_none() {
            self.countdown = None;
        } else if self.countdown.is_none() {
            self.countdown = Some(Self::countdown(cx));
        }
    }

    /// The passkey step has no spinner to repaint it, and a search must not
    /// depend on one to keep its seconds moving.
    fn countdown(cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(COUNTDOWN_TICK).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        })
    }

    fn move_focus(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        if keystroke.modifiers.modified() {
            return;
        }
        if let Some(row) = self.rows.target(&keystroke.key, window) {
            row.focus.focus(window, cx);
            cx.stop_propagation();
        }
    }

    /// Scroll to a row the keyboard just moved to. A pointer is already on the
    /// row it presses, and moving that row away would lose the click.
    fn reveal_focused_row(&mut self, window: &Window) {
        let row = self.rows.focused(window).map(|index| &self.rows.0[index]);
        let focus = row.map(|row| row.focus.clone());
        if self.revealed == focus {
            return;
        }
        if let Some(row) = row.filter(|_| window.last_input_was_keyboard()) {
            self.scroll.scroll_to_item(row.child);
        }
        self.revealed = focus;
    }

    /// Step one's body: the receivers that can pair, or why there are none.
    fn receiver_picker(rows: &mut Rows, last: &Rows, pal: Palette, cx: &App) -> gpui::Div {
        let receivers: Vec<_> = AppState::try_read(cx)
            .filter(|state| state.agent_status().is_some())
            .into_iter()
            .flat_map(AppState::last_inventory)
            .map(|inventory| &inventory.receiver)
            .filter(|receiver| find_receiver(receiver.vendor_id, receiver.product_id).is_some())
            .cloned()
            .collect();
        let mut col = v_flex().w_full().gap_3();
        if receivers.is_empty() {
            return col.child(hint(tr!("pairing.connect_receiver"), pal));
        }
        for (child, receiver) in receivers.into_iter().enumerate() {
            let Some(selector) = receiver_selector(&receiver) else {
                col = col.child(hint(
                    tr!("pairing.receiver_unavailable", name => receiver.name.clone()),
                    pal,
                ));
                continue;
            };
            let id = receiver_element_id(&receiver);
            let element_id = ElementId::from(SharedString::from(id.clone()));
            let focus = rows.push(element_id.clone(), child, last, cx);
            col = col.child(
                choice_row(element_id, &focus, receiver_label(&receiver), pal)
                    .debug_selector(move || id.clone())
                    .on_click(move |_, _, cx| {
                        cx.set_global(PairingSelection(Some(receiver.clone())));
                        start_search(cx, selector.clone());
                    }),
            );
        }
        col
    }
}

fn stage_clock(cx: &App) -> StageClock {
    cx.try_global::<StageClock>().copied().unwrap_or_default()
}

/// The time on the clock that also runs the repaint task, so the seconds
/// shown and the tick that redraws them cannot drift apart.
fn now(cx: &App) -> Instant {
    cx.background_executor().now()
}

fn current_step(cx: &App) -> Discriminant<PairingUi> {
    std::mem::discriminant(cx.try_global::<PairingUi>().unwrap_or(&PairingUi::Idle))
}

fn receiver_element_id(receiver: &ReceiverInfo) -> String {
    format!(
        "pairing-receiver-{:04x}-{}",
        receiver.product_id,
        receiver.unique_id.as_deref().unwrap_or_default()
    )
}

fn receiver_label(receiver: &ReceiverInfo) -> SharedString {
    // The suffix distinguishes otherwise identical receivers without exposing a
    // full hardware identifier in the normal pairing UI.
    let suffix: String = receiver
        .unique_id
        .as_deref()
        .unwrap_or_default()
        .chars()
        .rev()
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("{} · {suffix}", receiver.name).into()
}

impl AuxWindow for AddDeviceView {
    fn set_appearance_obs(&mut self, sub: Subscription) {
        self.appearance_obs = Some(sub);
    }
}

impl Render for AddDeviceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        theme::apply_ui_scale(window, cx);
        let pal = theme::palette(cx);
        let state = cx.try_global::<PairingUi>().cloned().unwrap_or_default();
        let selected = cx
            .try_global::<PairingSelection>()
            .and_then(|s| s.0.clone());
        let last = std::mem::take(&mut self.rows);
        let rows = &mut self.rows;
        // The window is already titled "Add Device", so the page heading names
        // the step instead, with the step's context muted beneath it.
        let (title, subtitle, body) = if state == PairingUi::Idle {
            (
                tr!("pairing.choose_receiver"),
                Some(tr!("pairing.choose_receiver_hint")),
                Self::receiver_picker(rows, &last, pal, cx),
            )
        } else {
            (
                tr!("pairing.pair_a_device"),
                selected.as_ref().map(receiver_label),
                pairing_body(&state, rows, &last, pal, cx),
            )
        };
        let target = selected.as_ref().and_then(receiver_selector);
        self.reveal_focused_row(window);

        v_flex()
            .size_full()
            .bg(pal.page)
            .text_color(pal.text_primary)
            .key_context(DIALOG_KEY_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(|_: &Dismiss, window, cx| dismiss(window, cx))
            .on_key_down(cx.listener(Self::move_focus))
            // Only where the compositor left the chrome to us; the padded
            // content sits in the flex-column below it.
            .when(windows::needs_client_titlebar(window), |this| {
                this.child(windows::aux_title_bar(tr!("pairing.add_device"), cx))
            })
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .pt_6()
                    .gap_5()
                    .child(
                        v_flex()
                            .px_6()
                            .gap_1()
                            .child(div().text_heading().child(title))
                            .when_some(subtitle, |this, subtitle| this.child(hint(subtitle, pal))),
                    )
                    // The scroll owner spans the window, so its scrollbar sits
                    // on the window edge; the page inset lives inside it.
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .child(
                                body.id("pairing-content")
                                    .size_full()
                                    .px_6()
                                    .track_scroll(&self.scroll)
                                    .overflow_y_scroll(),
                            )
                            .vertical_scrollbar(&self.scroll),
                    ),
            )
            // Outside the scroller, so long copy or a larger interface scale
            // cannot push the step's actions out of reach.
            .child(action_bar(&state, target))
    }
}

/// Step two's body for the agent's current phase; its actions are in
/// [`action_bar`].
fn pairing_body(
    state: &PairingUi,
    rows: &mut Rows,
    last: &Rows,
    pal: Palette,
    cx: &App,
) -> gpui::Div {
    let col = v_flex().w_full().gap_4();
    let clock = stage_clock(cx);
    let left = clock.seconds_left(now(cx));
    match state {
        PairingUi::Idle => col,
        PairingUi::Cancelling => col.child(busy_line(tr!("pairing.cancelling"), None, pal)),
        PairingUi::Searching => col
            .child(busy_line(tr!("pairing.searching_for_devices"), left, pal))
            .child(hint(tr!("pairing.pairing_search_hint"), pal)),
        PairingUi::Found(devices) => {
            let col = col.child(busy_line(tr!("pairing.searching_for_devices"), left, pal));
            if devices.is_empty() {
                col.child(hint(tr!("pairing.no_devices_found_yet"), pal))
            } else {
                let col = col.child(hint(tr!("pairing.select_a_device_to_pair"), pal));
                // The rows follow the busy line and the hint.
                col.children(devices.iter().enumerate().map(|(index, device)| {
                    let focus = rows.push(device_element_id(device), 2 + index, last, cx);
                    device_row(device, &focus, pal)
                }))
            }
        }
        PairingUi::Pairing => col
            .child(busy_line(tr!("pairing.pairing"), None, pal))
            .child(hint(
                tr!("pairing.follow_the_instructions_on_your_device"),
                pal,
            )),
        PairingUi::Passkey(method) => col
            .child(passkey_panel(method, pal))
            .when_some(left, |this, seconds| this.child(time_left(seconds, pal))),
        PairingUi::Paired { slot } => {
            col.child(status_line(tr!("pairing.device_paired")))
                .child(hint(
                    tr!("pairing.paired_receiver_slot", slot => slot.to_string()),
                    pal,
                ))
        }
        PairingUi::Failed(failure) | PairingUi::CommandFailed(failure) => col
            .child(status_line(tr!("pairing.pairing_failed")))
            .child(hint(pairing_failure_text(failure), pal))
            .when_some(ran_out_text(clock, failure), |this, text| {
                this.child(
                    div()
                        .id("pairing-ran-out")
                        .debug_selector(|| "pairing-ran-out".into())
                        .child(hint(text, pal)),
                )
            })
            .when(
                matches!(failure, PairingFailure::ReceiverNotFound),
                |this| this.child(hint(tr!("device.device_connection_help"), pal)),
            ),
    }
}

/// What to do differently when the session failed as the receiver's time for
/// a step ran out. The receiver reports that as a bare error code, or not at
/// all, so the code alone does not tell the user the step was timed.
fn ran_out_text(clock: StageClock, failure: &PairingFailure) -> Option<SharedString> {
    if !matches!(
        failure,
        PairingFailure::Device { .. } | PairingFailure::Timeout
    ) {
        return None;
    }
    let stage = clock.ran_out?;
    let seconds = stage.window().as_secs().to_string();
    Some(match stage {
        TimedStage::Search => tr!("pairing.search_ran_out", seconds => seconds),
        TimedStage::Passkey => tr!("pairing.passkey_ran_out", seconds => seconds),
    })
}

/// Escape: what the step's leading button does — close the window before a
/// receiver is chosen, otherwise end the search and return to the picker.
fn dismiss(window: &mut Window, cx: &mut App) {
    match cx.try_global::<PairingUi>().cloned().unwrap_or_default() {
        PairingUi::Idle => window.remove_window(),
        PairingUi::Cancelling => {}
        _ => cancel_search(cx),
    }
}

/// The step's buttons, right-aligned along the window's bottom edge with the
/// primary action last. Before a receiver is chosen, Cancel closes the window;
/// once a search runs, it ends the agent's session and returns to the picker.
fn action_bar(state: &PairingUi, target: Option<ReceiverSelector>) -> impl IntoElement {
    let bar = h_flex()
        .flex_shrink_0()
        .w_full()
        .justify_end()
        .gap_2()
        .px_6()
        .pt_4()
        .pb_6();
    match state {
        PairingUi::Idle => {
            bar.child(cancel_button().on_click(|_, window, _| window.remove_window()))
        }
        PairingUi::Cancelling => bar,
        PairingUi::Searching | PairingUi::Found(_) | PairingUi::Pairing | PairingUi::Passkey(_) => {
            bar.child(cancel_button().on_click(|_, _, cx| cancel_search(cx)))
        }
        PairingUi::Paired { .. } => bar.child(
            control_button("ad-done")
                .primary()
                .label(tr!("common.done"))
                .on_click(|_, _, cx| cancel_search(cx)),
        ),
        PairingUi::Failed(_) | PairingUi::CommandFailed(_) => bar
            .child(
                control_button("ad-change-receiver")
                    .label(tr!("pairing.change_receiver"))
                    .debug_selector(|| "pairing-change-receiver".to_string())
                    .on_click(|_, _, cx| cancel_search(cx)),
            )
            .when_some(target, |this, selector| {
                this.child(
                    control_button("ad-retry")
                        .primary()
                        .label(tr!("common.try_again"))
                        .debug_selector(|| "pairing-retry".to_string())
                        .on_click(move |_, _, cx| start_search(cx, selector.clone())),
                )
            }),
    }
}

fn cancel_button() -> Button {
    control_button("ad-cancel")
        .label(tr!("common.cancel"))
        .debug_selector(|| "pairing-cancel".to_string())
}

/// A full-width row that advances the flow: a receiver to search on, or a
/// discovered device to pair. The chevron and hover fill say it is clickable.
fn choice_row(id: ElementId, focus: &FocusHandle, label: SharedString, pal: Palette) -> BaseButton {
    BaseButton::new(id)
        .track_focus(focus)
        .accessibility_label(label.clone())
        .w_full()
        .flex_none()
        .flex()
        .items_center()
        .justify_between()
        .gap_3()
        .px_4()
        .py_3()
        .rounded(pal.control_radius)
        .border_1()
        .border_color(pal.border)
        .bg(pal.control)
        .cursor_pointer()
        .pressable_fill(false, pal)
        .focus_visible(move |s| s.focus_ring(pal))
        .child(div().flex_1().min_w_0().truncate().text_body().child(label))
        .child(
            Icon::new(IconName::ChevronRight)
                .size_4()
                .flex_none()
                .text_color(pal.text_muted),
        )
}

fn device_address_id(device: &FoundDevice) -> u64 {
    let address = device.address;
    u64::from_be_bytes([
        0, 0, address[0], address[1], address[2], address[3], address[4], address[5],
    ])
}

fn device_element_id(device: &FoundDevice) -> ElementId {
    ("found-device", device_address_id(device)).into()
}

/// A discovered-device row; clicking it pairs with that device.
fn device_row(device: &FoundDevice, focus: &FocusHandle, pal: Palette) -> BaseButton {
    let address = device.address;
    let address_id = device_address_id(device);
    choice_row(
        device_element_id(device),
        focus,
        SharedString::from(device.name.clone()),
        pal,
    )
    .debug_selector(move || format!("pairing-device-{address_id:012x}"))
    .on_click(move |_, _, cx| send(cx, PairDevice { address }))
}

/// The passkey-entry instructions panel.
fn passkey_panel(method: &PasskeyMethod, pal: Palette) -> impl IntoElement {
    let mut col = v_flex().w_full().gap_3();
    match method {
        PasskeyMethod::Keyboard(digits) => {
            col = col
                .child(status_line(tr!(
                    "pairing.keyboard_pairing_passkey_instructions"
                )))
                .child(div().text_title().child(SharedString::from(digits.clone())));
        }
        PasskeyMethod::Pointer { clicks, .. } => {
            col = col
                .child(status_line(tr!(
                    "pairing.mouse_pairing_passkey_instructions"
                )))
                .child(
                    h_flex()
                        .id("passkey-sequence")
                        .debug_selector(|| "passkey-sequence".into())
                        // The icons carry no text of their own, so the order is
                        // spelled out once here rather than left to assistive
                        // tech as a row of unlabelled images.
                        .aria_label(spoken_click_sequence(clicks))
                        .gap_2()
                        .children(clicks.iter().enumerate().map(|(step, click)| {
                            v_flex()
                                .items_center()
                                .gap_0p5()
                                .child(click_icon_svg(*click, pal))
                                .child(
                                    div()
                                        .text_caption()
                                        .text_color(pal.text_muted)
                                        .child((step + 1).to_string()),
                                )
                        })),
                );
        }
    }
    col
}

/// Click glyph with explicit text color so GPUI's SVG renderer paints its path.
fn click_icon_svg(click: Click, pal: Palette) -> gpui::Svg {
    svg()
        .path(click_icon(click))
        .size_6()
        .flex_none()
        .text_color(pal.text_primary)
}

/// The mouse body with the button this step wants filled in.
fn click_icon(click: Click) -> &'static str {
    match click {
        Click::Left => "action-icons/mouse-left.svg",
        Click::Right => "action-icons/mouse-right.svg",
    }
}

/// The click sequence as an ordered sentence, for the accessibility tree.
fn spoken_click_sequence(clicks: &[Click]) -> String {
    clicks
        .iter()
        .enumerate()
        .map(|(step, click)| {
            let label = match click {
                Click::Left => tr!("actions.left_click"),
                Click::Right => tr!("actions.right_click"),
            };
            format!("{}. {label}", step + 1)
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn status_line(text: impl Into<SharedString>) -> impl IntoElement {
    div()
        .text_body()
        .font_weight(FontWeight::MEDIUM)
        .child(text.into())
}

/// A status line for a phase that waits on the receiver or the agent, with a
/// spinner so a long wait does not read as a hang. The spinner repaints every
/// frame while mounted; the agent bounds each such phase with a session
/// timeout. `left` is the receiver's own remaining time for the phase, when it
/// has one.
fn busy_line(text: impl Into<SharedString>, left: Option<u64>, pal: Palette) -> impl IntoElement {
    h_flex()
        .w_full()
        .justify_between()
        .gap_3()
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .gap_2()
                .child(Spinner::new().small().color(pal.text_muted))
                .child(status_line(text)),
        )
        .when_some(left, |this, seconds| this.child(time_left(seconds, pal)))
}

/// The seconds the receiver still gives the current step.
fn time_left(seconds: u64, pal: Palette) -> impl IntoElement {
    div()
        .id("pairing-time-left")
        .debug_selector(|| "pairing-time-left".into())
        .flex_none()
        .text_caption()
        .text_color(pal.text_muted)
        .child(tr!("pairing.time_left", seconds => seconds.to_string()))
}

fn hint(text: impl Into<SharedString>, pal: Palette) -> impl IntoElement {
    div()
        .text_caption()
        .text_color(pal.text_muted)
        .child(text.into())
}

#[cfg(test)]
mod tests;
