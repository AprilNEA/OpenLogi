//! Lightweight GPUI host for the cursor-centred Actions Ring, the notices the
//! agent posts, and its transient keyboard indicators.
//!
//! This process is a pure IPC client. The agent owns HID++, session validation,
//! haptic output, and action execution; the overlay only renders the
//! agent-snapshotted actions and reports hover/activate/cancel interactions,
//! and draws whichever notices and indicators the agent says are current.

#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

// `t!` resolves against a backend the invoking crate must generate itself, so
// both binaries expand `i18n!` over the one catalog in `openlogi-ui` — the same
// crate this one already depends on for locale negotiation.
rust_i18n::i18n!("../openlogi-ui/locales", fallback = "en");

mod backlight;
mod ipc;
mod lock_key;
mod notice;
mod platform;
mod ring;
mod session;
#[cfg(target_os = "macos")]
mod warm_up;
mod windowing;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use anyhow::Result;
use tracing::{debug, warn};

use openlogi_core::action_ring::DISPLAY_LIFETIME;

use crate::ipc::OverlayCommand;
use crate::notice::NoticeShelf;
use crate::platform::RingPlacement;
use crate::ring::Geometry;
use crate::session::{
    ClickAwaySession, claim_the_role, close_all_ring_windows, close_ring_windows,
    spawn_click_away_dismissal,
};

fn main() -> Result<()> {
    openlogi_core::logging::init_stderr();

    openlogi_core::locale::activate(None);
    // Held for the whole run: dropping it hands the role to the replacement.
    let _tenancy = claim_the_role()?;
    let ipc::Handle {
        mut invocations,
        mut backlights,
        mut notices,
        mut lock_keys,
        commands,
    } = ipc::spawn();

    // GPUI 0.3.4 never releases a window's AccessKit adapter, and the adapter
    // keeps the window's view, renderer and Metal surfaces alive, so every
    // ring the overlay opened stayed in memory (#1741). The ring exposes no
    // accessibility roles, so the overlay runs without AccessKit.
    let mut app = gpui::Application::new_inaccessible(gpui_platform::current_platform(false))
        .with_assets(openlogi_ui::action_icons::ActionIcons);
    // Application construction establishes GPUI's NSApplication subclass.
    // Asking AppKit for its singleton sooner creates a plain NSApplication,
    // which lacks the `platform` ivar GPUI needs. Set Accessory policy now:
    // GPUI owns the singleton, but `app.run` has not finished launching yet.
    platform::configure_application();
    app = app.with_quit_mode(gpui::QuitMode::Explicit);
    if let Some(mode) = windowing::initial() {
        app = app.with_windowing(mode);
    }
    app.run(move |cx| {
        // GPUI's didFinishLaunching callback resets the policy to Regular.
        // Reapply the helper policy after that reset, without constructing
        // NSApplication before GPUI has installed its subclass.
        platform::configure_application();
        windowing::install(cx);
        #[cfg(target_os = "macos")]
        warm_up::warm_up(cx);
        let live_session = Arc::new(ClickAwaySession::new());
        spawn_click_away_dismissal(cx, Arc::clone(&live_session));
        let shelf = Rc::new(RefCell::new(NoticeShelf::default()));
        cx.spawn(async move |cx| {
            while let Some(observed) = notices.recv().await {
                openlogi_core::locale::activate(observed.language.as_deref());
                // Connect before the shelf records the list as shown, so a
                // list that could not be shown is still new the next time.
                if !observed.notices.is_empty()
                    && let Err(error) = cx.update(windowing::connect).await
                {
                    warn!(%error, "could not connect to the display for a notice");
                    continue;
                }
                let Some(cards) = shelf.borrow_mut().observe(observed.notices) else {
                    continue;
                };
                cx.update(|cx| notice::present(cx, &shelf, &cards));
            }
        })
        .detach();
        cx.spawn(async move |cx| {
            // The agent's timer is the indicator's only clock: it reports
            // nothing showing when the time is up, or when it is gone.
            while let Some(observed) = lock_keys.recv().await {
                openlogi_core::locale::activate(observed.language.as_deref());
                if observed.shown.is_some()
                    && let Err(error) = cx.update(windowing::connect).await
                {
                    warn!(%error, "could not connect to the display for a lock-key indicator");
                    continue;
                }
                cx.update(|cx| lock_key::present(cx, observed.shown));
            }
        })
        .detach();
        cx.spawn(async move |cx| {
            while let Some(observed) = invocations.recv().await {
                // No ring is what a dismissal looks like: close whatever is
                // showing and open nothing. The agent has already forgotten the
                // session, so there is nothing to acknowledge either.
                let Some(invocation) = observed else {
                    cx.update(close_all_ring_windows);
                    continue;
                };
                openlogi_core::locale::activate(invocation.language.as_deref());
                if let Err(error) = cx.update(windowing::connect).await {
                    warn!(%error, "could not connect to the display for the Actions Ring");
                    let _ = commands.send(OverlayCommand::Cancel {
                        session_id: invocation.session_id,
                    });
                    continue;
                }
                if enter_child_ring(cx, &invocation, &commands, &live_session) {
                    continue;
                }
                present_ring_invocation(cx, &invocation, &commands, &live_session);
            }
        })
        .detach();
        cx.spawn(async move |cx| {
            while let Some(observation) = backlights.recv().await {
                debug!(
                    level = observation.current_level,
                    visible = observation.visible,
                    "backlight observation received"
                );
                if observation.visible
                    && let Err(error) = cx.update(windowing::connect).await
                {
                    warn!(%error, "could not connect to the display for the backlight indicator");
                    continue;
                }
                cx.update(|cx| backlight::present(cx, &observation));
            }
        })
        .detach();
    });
    Ok(())
}

/// Show a submenu in the ring window that is already open: a child invocation
/// replaces the parent's slots in place instead of opening a new window.
/// Returns `false` (nothing shown) when `invocation` is not a child or no open
/// ring accepts it, so the caller presents it as a fresh ring.
fn enter_child_ring(
    cx: &mut gpui::AsyncApp,
    invocation: &openlogi_ipc::ActionRingInvocation,
    commands: &tokio::sync::mpsc::UnboundedSender<OverlayCommand>,
    live_session: &Arc<ClickAwaySession>,
) -> bool {
    if invocation.parent.is_none() {
        return false;
    }
    let session_id = invocation.session_id;
    let timeout_commands = commands.clone();
    cx.update(|cx| {
        let mut replaced = false;
        for handle in cx.windows() {
            if let Some(ring) = handle.downcast::<ring::RingView>() {
                replaced |= ring
                    .update(cx, |view, window, cx| {
                        view.enter_child(invocation, live_session, window, cx)
                    })
                    .unwrap_or(false);
            }
        }
        if replaced {
            cx.spawn(async move |cx| {
                cx.background_executor().timer(DISPLAY_LIFETIME).await;
                if cx.update(|cx| close_ring_windows(cx, session_id)) {
                    let _ = timeout_commands.send(OverlayCommand::Cancel { session_id });
                }
            })
            .detach();
        }
        replaced
    })
}

/// Present one Actions Ring invocation on macOS by reusing the parked `NSPanel`
/// (repositioning, redrawing off screen, and ordering front outside `App::update`
/// so GPUI's native callbacks can borrow `App` cleanly).
#[cfg(target_os = "macos")]
fn present_ring_invocation(
    cx: &mut gpui::AsyncApp,
    invocation: &openlogi_ipc::ActionRingInvocation,
    commands: &tokio::sync::mpsc::UnboundedSender<OverlayCommand>,
    live_session: &Arc<ClickAwaySession>,
) {
    let session_id = invocation.session_id;
    let timeout_commands = commands.clone();
    let prepared = cx.update(|cx| {
        let edge = gpui::px(Geometry::of(invocation.size).window);
        let mut placement = match RingPlacement::capture(cx, edge) {
            Ok(placement) => placement,
            Err(error) => {
                close_all_ring_windows(cx);
                warn!(%error, "could not locate Actions Ring display");
                let _ = commands.send(OverlayCommand::Cancel { session_id });
                return None;
            }
        };
        let (Some((cocoa_frame, cursor_in_window)), Some(hidden_options)) =
            (placement.cocoa_placement(), placement.hidden_options())
        else {
            close_all_ring_windows(cx);
            warn!("could not resolve macOS screen geometry for Actions Ring placement");
            let _ = commands.send(OverlayCommand::Cancel { session_id });
            return None;
        };
        let handle = match ring::present_reusable(
            cx,
            hidden_options,
            invocation,
            cursor_in_window,
            commands,
            live_session,
        ) {
            Ok(handle) => handle,
            Err(error) => {
                warn!(%error, "could not open reusable Actions Ring window");
                let _ = commands.send(OverlayCommand::Cancel { session_id });
                return None;
            }
        };
        let mac_window = handle
            .update(cx, |_, window, _| platform::mac_ring_window(window))
            .ok()
            .flatten();
        Some((cocoa_frame, mac_window))
    });
    let Some((cocoa_frame, mac_window)) = prepared else {
        return;
    };
    if let Some(mac_window) = mac_window {
        mac_window.place_and_show(cocoa_frame);
    }
    cx.spawn(async move |cx| {
        cx.background_executor().timer(DISPLAY_LIFETIME).await;
        if cx.update(|cx| close_ring_windows(cx, session_id)) {
            let _ = timeout_commands.send(OverlayCommand::Cancel { session_id });
        }
    })
    .detach();
}

/// Present one Actions Ring invocation on Linux or Windows by opening fresh
/// window(s) for the session and closing any previous ring windows.
#[cfg(not(target_os = "macos"))]
fn present_ring_invocation(
    cx: &mut gpui::AsyncApp,
    invocation: &openlogi_ipc::ActionRingInvocation,
    commands: &tokio::sync::mpsc::UnboundedSender<OverlayCommand>,
    live_session: &Arc<ClickAwaySession>,
) {
    cx.update(|cx| {
        close_all_ring_windows(cx);
        let edge = gpui::px(Geometry::of(invocation.size).window);
        #[cfg_attr(
            windows,
            expect(unused_mut, reason = "only the Wayland placement drains its openings")
        )]
        let mut placement = match RingPlacement::capture(cx, edge) {
            Ok(placement) => placement,
            Err(error) => {
                warn!(%error, "could not locate Actions Ring display");
                let _ = commands.send(OverlayCommand::Cancel {
                    session_id: invocation.session_id,
                });
                return;
            }
        };
        let commands = commands.clone();
        let timeout_commands = commands.clone();
        let session_id = invocation.session_id;
        let Some(primary) = ring::open_windows(
            cx,
            placement.openings(),
            invocation,
            &commands,
            live_session,
        ) else {
            return;
        };
        if let Err(error) = primary
            .update(cx, |_, window, cx| {
                // Native placement resizes the window inside this
                // update, where GPUI's own resize/move callbacks
                // cannot borrow the app. Resync its viewport and
                // scale, or it keeps rendering at the bootstrap size.
                placement.show(window).map(|()| window.bounds_changed(cx))
            })
            .and_then(std::convert::identity)
        {
            warn!(%error, "could not position Actions Ring window");
            close_ring_windows(cx, session_id);
            let _ = timeout_commands.send(OverlayCommand::Cancel { session_id });
            return;
        }
        cx.spawn(async move |cx| {
            cx.background_executor().timer(DISPLAY_LIFETIME).await;
            if cx.update(|cx| close_ring_windows(cx, session_id)) {
                let _ = timeout_commands.send(OverlayCommand::Cancel { session_id });
            }
        })
        .detach();
    });
}

#[cfg(test)]
mod tests;
