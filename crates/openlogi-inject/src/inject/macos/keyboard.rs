//! Pressing keys on macOS: chords, typed text, and held keys.
//!
//! A chord or held key goes out through the virtual HID keyboard when that
//! carries it, otherwise as [`SyntheticEvent`]s. A chord's events press every
//! modifier as a key of its own, in the shape [`keystroke`] builds. Typed text
//! and a [tap under held modifiers](tap_under_held_modifiers) always go out as
//! events.
//!
//! [`post_keystroke`], [`type_text`], and [`tap_to_app`] run under the
//! held-chord lock ([`with_held_modifiers`]), so [`HELD_KEY_PRESSES`] cannot
//! change under them.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, PoisonError};

use core_graphics::event::CGEventFlags;
use objc2::rc::autoreleasepool;
use openlogi_core::binding::{KeyCombo, KeyboardUsage, Modifiers};

use super::super::{HeldKey, KeyPhase, with_held_modifiers};
use super::event::SyntheticEvent;
use super::keyboard_layout::layout_key;
use super::keycode::{hid_usage_to_macos, macos_to_hid_usage};
use super::menu_shortcut::frontmost_pid;
use super::virtual_keyboard;

#[cfg(test)]
mod tests;

pub(in crate::inject) fn press_combo(combo: &KeyCombo) {
    if let Some(vk) = combo_key(combo) {
        post_key(vk, cg_flags(combo.modifiers()));
    }
}

/// Tap `combo`'s key with its modifiers carried only as event flags, for a
/// user who is physically holding a modifier. No modifier key goes down or
/// up: [`press_combo`] would release them as it finishes, and that synthetic
/// release ends the user's own hold for the rest of the system.
///
/// The edges go to the frontmost app's process, not to a tap location.
/// WindowServer takes the flags of an event posted at the HID or session tap
/// as the modifiers now held, so a Command-flagged tap under Option would
/// report Command instead of Option until the next real modifier edge.
pub(in crate::inject) fn tap_under_held_modifiers(combo: &KeyCombo) {
    // Read before the held-chord lock: the layout waits for the main thread.
    let Some(vk) = combo_key(combo) else {
        return;
    };
    let Some(pid) = autoreleasepool(|_| frontmost_pid()) else {
        tracing::debug!("no frontmost app — tap skipped");
        return;
    };
    tap_to_app(vk, cg_flags(combo.modifiers()), pid);
}

/// As [`type_text`] does, the tap skips a key a held chord keeps down and
/// builds both edges before posting either.
fn tap_to_app(vk: u16, flags: CGEventFlags, pid: i32) {
    with_held_modifiers(|_| {
        if held_key_down(vk) {
            tracing::debug!(vk, "a held chord keeps the tapped key down — tap skipped");
            return;
        }
        let (Some(down), Some(up)) = (
            key_event(vk, flags, KeyPhase::Down),
            key_event(vk, flags, KeyPhase::Up),
        ) else {
            return;
        };
        down.post_to_app(pid);
        up.post_to_app(pid);
    });
}

/// The key `combo` presses under the user's keyboard layout, or `None`, with
/// a warning, for a usage macOS has no key for.
fn combo_key(combo: &KeyCombo) -> Option<u16> {
    // Super is Command on macOS, so it selects a layout's Command layer too.
    let vk = key_for(combo.key(), combo.has_command() || combo.has_super());
    if vk.is_none() {
        tracing::warn!(
            usage = combo.key().code(),
            "shortcut usage has no macOS mapping"
        );
    }
    vk
}

pub(super) fn cg_flags(modifiers: Modifiers) -> CGEventFlags {
    let mut flags = CGEventFlags::CGEventFlagNull;
    if modifiers.intersects(Modifiers::COMMAND | Modifiers::SUPER) {
        flags |= CGEventFlags::CGEventFlagCommand;
    }
    if modifiers.contains(Modifiers::SHIFT) {
        flags |= CGEventFlags::CGEventFlagShift;
    }
    if modifiers.contains(Modifiers::CONTROL) {
        flags |= CGEventFlags::CGEventFlagControl;
    }
    if modifiers.contains(Modifiers::OPTION) {
        flags |= CGEventFlags::CGEventFlagAlternate;
    }
    flags
}

/// Keys a layout never moves, and characters it types only with Shift or
/// Option, keep their US ANSI position (see [`super::keyboard_layout`]).
fn key_for(usage: KeyboardUsage, command: bool) -> Option<u16> {
    usage
        .ascii_char()
        .and_then(|ch| layout_key(ch, command))
        .or_else(|| hid_usage_to_macos(usage.code()))
}

/// ⌃←/⌃→ use CGEvents to retain Fn and numeric-pad flags.
pub(super) fn post_key(vk: u16, flags: CGEventFlags) {
    with_held_modifiers(|held| {
        if held_key_down(vk) {
            return;
        }
        if needs_arrow_flags(vk, flags) || !virtual_keyboard::tap(vk, flags) {
            post_keystroke(vk, flags, held);
        }
    });
}

/// The macOS Space shortcuts ⌃←/⌃→ need arrow flags the virtual HID keyboard
/// cannot encode.
pub(super) fn needs_arrow_flags(virtual_key: u16, flags: CGEventFlags) -> bool {
    matches!(virtual_key, 0x7b | 0x7c)
        && flags.contains(CGEventFlags::CGEventFlagControl)
        && !flags.intersects(
            CGEventFlags::CGEventFlagCommand
                | CGEventFlags::CGEventFlagShift
                | CGEventFlags::CGEventFlagAlternate,
        )
}

/// This is the fallback for a key press the virtual HID keyboard declined.
/// A key event that only carries the modifier flags can leave those
/// modifiers down: Command stays held, and an App Switcher that Command-Tab
/// opened never closes (#2178).
///
/// No edge is offered to the virtual keyboard again. It declines a press of
/// a key a held chord keeps down on it, but would accept that key's up edge
/// and release the key under the chord.
fn post_keystroke(virtual_key: u16, flags: CGEventFlags, held: Modifiers) {
    let Some(edges) = keystroke(virtual_key, flags, held) else {
        tracing::warn!(virtual_key, "could not build the shortcut's key events");
        return;
    };
    for edge in edges {
        edge.event.post();
    }
}

/// The modifiers a physical keyboard presses as keys of their own, in press
/// order. Every other bit of a hotkey's mask (Fn, the numeric pad) is a flag
/// the keyboard sets on the key's own events.
const MODIFIER_KEYS: [HeldKey; 4] = [
    HeldKey::Command,
    HeldKey::Control,
    HeldKey::Shift,
    HeldKey::Alt,
];

/// `kVK_LeftArrow`…`kVK_UpArrow`.
const ARROW_KEYS: std::ops::RangeInclusive<u16> = 0x7b..=0x7e;

pub(super) struct KeyEdge {
    pub(super) virtual_key: u16,
    pub(super) phase: KeyPhase,
    pub(super) event: SyntheticEvent,
}

impl KeyEdge {
    fn new(virtual_key: u16, flags: CGEventFlags, phase: KeyPhase) -> Option<Self> {
        Some(Self {
            virtual_key,
            phase,
            event: key_event(virtual_key, flags, phase)?,
        })
    }
}

/// A held modifier the shortcut uses stays down throughout; one it does not use
/// would turn it into a different shortcut.
///
/// WindowServer matches a synthesized symbolic hotkey only in this shape: a
/// key event that merely carries the modifier flags is ignored, as is an
/// arrow key without the numeric-pad flag every Apple keyboard sets on it
/// (#1653). Apple keyboards also set the Fn flag on an arrow key, and the
/// default Mission Control and Spaces records include it, so an arrow key
/// gets both flags. A custom shortcut carries no Fn bit of its own, and
/// without it ⌃← does not move a Space (#2178).
pub(super) fn keystroke(
    virtual_key: u16,
    flags: CGEventFlags,
    held: Modifiers,
) -> Option<Vec<KeyEdge>> {
    let pressed: Vec<HeldKey> = MODIFIER_KEYS
        .into_iter()
        .filter(|key| flags.contains(cg_flags(key.modifier())) && !held.contains(key.modifier()))
        .collect();
    let released: Vec<HeldKey> = MODIFIER_KEYS
        .into_iter()
        .filter(|key| !flags.contains(cg_flags(key.modifier())) && held.contains(key.modifier()))
        .collect();
    let mut key_flags = MODIFIER_KEYS
        .iter()
        .fold(flags, |rest, key| rest.difference(cg_flags(key.modifier())));
    if ARROW_KEYS.contains(&virtual_key) {
        key_flags |= CGEventFlags::CGEventFlagNumericPad | CGEventFlags::CGEventFlagSecondaryFn;
    }

    let mut modifiers = held;
    let mut edges = Vec::with_capacity((pressed.len() + released.len()) * 2 + 2);
    for &key in &released {
        let (vk, edge_flags) = held_key_event(key, KeyPhase::Up, &mut modifiers)?;
        edges.push(KeyEdge::new(vk, edge_flags, KeyPhase::Up)?);
    }
    for &key in &pressed {
        let (vk, edge_flags) = held_key_event(key, KeyPhase::Down, &mut modifiers)?;
        edges.push(KeyEdge::new(vk, edge_flags, KeyPhase::Down)?);
    }
    let chord = cg_flags(modifiers) | key_flags;
    edges.push(KeyEdge::new(virtual_key, chord, KeyPhase::Down)?);
    edges.push(KeyEdge::new(virtual_key, chord, KeyPhase::Up)?);
    for &key in pressed.iter().rev() {
        let (vk, edge_flags) = held_key_event(key, KeyPhase::Up, &mut modifiers)?;
        edges.push(KeyEdge::new(vk, edge_flags, KeyPhase::Up)?);
    }
    for &key in released.iter().rev() {
        let (vk, edge_flags) = held_key_event(key, KeyPhase::Down, &mut modifiers)?;
        edges.push(KeyEdge::new(vk, edge_flags, KeyPhase::Down)?);
    }
    debug_assert_eq!(
        modifiers, held,
        "a keystroke leaves held modifiers as it found them"
    );
    Some(edges)
}

/// A, S, D. The unicode payload decides the inserted character, so the key is
/// only a placeholder.
const TYPED_TEXT_KEYS: [u16; 3] = [0x00, 0x01, 0x02];

/// The events are built and posted under the held-chord lock, on a key no
/// held chord keeps down: a key-up on a held key would end that hold early.
/// Every event is built before the first is posted.
pub(in crate::inject) fn type_text(text: &str) {
    with_held_modifiers(|_| {
        let Some(vk) = typed_text_key() else {
            tracing::warn!("held chords keep every TypeText key down");
            return;
        };
        let Some(events) = text_events(text, vk) else {
            return;
        };
        for event in events {
            event.post();
        }
    });
}

/// Only meaningful under the held-chord lock, as [`held_key_down`] is.
fn typed_text_key() -> Option<u16> {
    TYPED_TEXT_KEYS.into_iter().find(|&vk| !held_key_down(vk))
}

/// The flags are cleared, so a modifier the user or a held chord holds cannot
/// turn a character into a shortcut.
fn text_events(text: &str, vk: u16) -> Option<Vec<SyntheticEvent>> {
    let mut events = Vec::new();
    for ch in text.chars() {
        let s = ch.to_string();
        for phase in [KeyPhase::Down, KeyPhase::Up] {
            let event = key_event(vk, CGEventFlags::empty(), phase)?;
            event.set_string(&s);
            events.push(event);
        }
    }
    Some(events)
}

pub(in crate::inject) fn hold_keys(
    keys: &[HeldKey],
    phase: KeyPhase,
    mut modifiers: Modifiers,
) -> Modifiers {
    match phase {
        KeyPhase::Down => {
            for &key in keys {
                post_held_key(key, phase, &mut modifiers);
            }
        }
        KeyPhase::Up => {
            for &key in keys.iter().rev() {
                post_held_key(key, phase, &mut modifiers);
            }
        }
    }
    modifiers
}

fn post_held_key(key: HeldKey, phase: KeyPhase, modifiers: &mut Modifiers) {
    let Some((vk, flags)) = held_key_event(key, phase, modifiers) else {
        if let HeldKey::Key(usage) = key {
            tracing::warn!(
                usage = usage.code(),
                "held shortcut usage has no macOS mapping — edge ignored"
            );
        }
        return;
    };
    post_key_phase(vk, flags, phase);
}

/// A release lifts the key the press went down on even if the keyboard layout
/// changed while it was held.
static HELD_KEY_PRESSES: LazyLock<Mutex<HashMap<KeyboardUsage, u16>>> =
    LazyLock::new(Mutex::default);

fn held_key_event(
    key: HeldKey,
    phase: KeyPhase,
    modifiers: &mut Modifiers,
) -> Option<(u16, CGEventFlags)> {
    modifiers.set(key.modifier(), phase == KeyPhase::Down);
    let vk = match key {
        HeldKey::Command => 0x37,
        HeldKey::Shift => 0x38,
        HeldKey::Alt => 0x3a,
        HeldKey::Control => 0x3b,
        HeldKey::Key(usage) => held_key(usage, phase, *modifiers)?,
    };
    Some((vk, cg_flags(*modifiers)))
}

fn held_key(usage: KeyboardUsage, phase: KeyPhase, modifiers: Modifiers) -> Option<u16> {
    // The map only caches posted keys; a panic elsewhere leaves it consistent.
    let mut presses = HELD_KEY_PRESSES
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let resolve = || key_for(usage, modifiers.contains(Modifiers::COMMAND));
    match phase {
        KeyPhase::Down => {
            let vk = resolve()?;
            presses.insert(usage, vk);
            Some(vk)
        }
        KeyPhase::Up => presses.remove(&usage).or_else(resolve),
    }
}

/// Only meaningful under the held-chord lock, which orders every held-key edge.
pub(super) fn held_key_down(vk: u16) -> bool {
    HELD_KEY_PRESSES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .values()
        .any(|&held| held == vk)
}

/// The virtual keyboard ignores `flags`, because it already holds the modifier
/// keys whose edges preceded this one.
fn post_key_phase(vk: u16, flags: CGEventFlags, phase: KeyPhase) {
    if !virtual_keyboard::edge(vk, phase) {
        post_cg_key_phase(vk, flags, phase);
    }
}

pub(super) fn post_cg_key_phase(vk: u16, flags: CGEventFlags, phase: KeyPhase) {
    if let Some(event) = key_event(vk, flags, phase) {
        event.post();
    }
}

fn key_event(vk: u16, mut flags: CGEventFlags, phase: KeyPhase) -> Option<SyntheticEvent> {
    // Include keypad identity in the explicit flag mask for taps, held
    // edges, and virtual-HID failure recovery alike.
    if matches!(macos_to_hid_usage(vk), Some(0x54..=0x63 | 0x67)) {
        flags |= CGEventFlags::CGEventFlagNumericPad;
    }
    SyntheticEvent::key(vk, flags, phase)
}
