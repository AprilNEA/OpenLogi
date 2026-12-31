//! Unicode packets bypass layout translation; ordinary controls remain real keys.

use std::mem::size_of;

use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, SendInput,
    VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_RCONTROL, VK_RETURN, VK_RMENU, VK_RSHIFT,
    VK_RWIN, VK_TAB,
};

use super::{ForegroundLayout, Key, KeyPhase, async_key_down, key_input, synthetic_marker};

const MODIFIERS: [u16; 8] = [
    VK_LSHIFT,
    VK_RSHIFT,
    VK_LCONTROL,
    VK_RCONTROL,
    VK_LMENU,
    VK_RMENU,
    VK_LWIN,
    VK_RWIN,
];

pub(in crate::inject) fn type_text(text: &str) {
    for ch in text.chars() {
        // Held-chord transitions use the same lock. Restore every temporarily
        // lifted key before allowing another transition, including on failure.
        let completed = super::super::with_held_output(|held| {
            let layout = ForegroundLayout::current();
            let control = control_key(ch);
            let mut lifted: Vec<_> = MODIFIERS
                .into_iter()
                .filter(|&vk| async_key_down(vk))
                .map(|vk| Key::for_vk(vk, layout))
                .collect();
            for &key in held.owners.keys() {
                if let Some(key) = super::held_key(key, layout)
                    && !lifted.contains(&key)
                    && (MODIFIERS.contains(&key.vk) || control == Some(key.vk))
                {
                    lifted.push(key);
                }
            }
            if let Some(vk) =
                control.filter(|&vk| async_key_down(vk) && !lifted.iter().any(|key| key.vk == vk))
            {
                lifted.push(Key::for_vk(vk, layout));
            }
            let inputs = transaction_inputs(ch, &lifted, layout);
            send_transaction(&inputs, &lifted, &mut send)
        });
        if !completed {
            break;
        }
    }
}

fn control_key(ch: char) -> Option<u16> {
    match ch {
        '\n' | '\r' => Some(VK_RETURN),
        '\t' => Some(VK_TAB),
        _ => None,
    }
}

fn transaction_inputs(ch: char, lifted: &[Key], layout: ForegroundLayout) -> Vec<INPUT> {
    let control = control_key(ch);
    // Releasing Alt or Win alone opens a menu. Keep Ctrl down until both are
    // lifted, adding a temporary Ctrl only when no original Ctrl can mask them.
    let menu = lifted
        .iter()
        .any(|key| [VK_LMENU, VK_RMENU, VK_LWIN, VK_RWIN].contains(&key.vk));
    let is_ctrl = |key: &&Key| [VK_LCONTROL, VK_RCONTROL].contains(&key.vk);
    let mask =
        (menu && !lifted.iter().any(|key| is_ctrl(&key))).then(|| Key::for_vk(VK_LCONTROL, layout));
    let mut inputs: Vec<_> = mask
        .into_iter()
        .map(|key| key_input(key, KeyPhase::Down))
        .collect();
    inputs.extend(
        lifted
            .iter()
            .filter(|key| !is_ctrl(key))
            .chain(lifted.iter().filter(is_ctrl))
            .map(|&key| key_input(key, KeyPhase::Up)),
    );
    inputs.extend(mask.map(|key| key_input(key, KeyPhase::Up)));
    let mut character = character_inputs(ch, layout);
    if control.is_some_and(|vk| lifted.iter().any(|key| key.vk == vk)) {
        // The text's down edge takes over the original hold. A second down
        // after restoring modifiers would type a second Enter/Tab or a shortcut.
        character.pop();
    }
    inputs.extend(character);
    inputs.extend(
        lifted
            .iter()
            .rev()
            .filter(|key| Some(key.vk) != control)
            .map(|&key| key_input(key, KeyPhase::Down)),
    );
    inputs
}

fn character_inputs(ch: char, layout: ForegroundLayout) -> Vec<INPUT> {
    if let Some(vk) = control_key(ch) {
        return [KeyPhase::Down, KeyPhase::Up]
            .map(|phase| key_input(Key::for_vk(vk, layout), phase))
            .to_vec();
    }
    let mut utf16 = [0; 2];
    ch.encode_utf16(&mut utf16)
        .iter()
        .flat_map(|&unit| [false, true].map(move |up| unicode_input(unit, up)))
        .collect()
}

fn unicode_input(unit: u16, up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: 0,
                wScan: unit,
                dwFlags: KEYEVENTF_UNICODE | if up { KEYEVENTF_KEYUP } else { 0 },
                time: 0,
                dwExtraInfo: synthetic_marker(),
            },
        },
    }
}

fn send_transaction(
    inputs: &[INPUT],
    lifted: &[Key],
    submit: &mut impl FnMut(&[INPUT]) -> usize,
) -> bool {
    let sent = submit(inputs);
    if sent == inputs.len() {
        return true;
    }
    tracing::warn!(
        requested = inputs.len(),
        sent,
        "SendInput accepted only part of Type Text"
    );
    let mut state: Vec<_> = lifted
        .iter()
        .map(|&key| key_input(key, KeyPhase::Down))
        .collect();
    for input in inputs.iter().take(sent) {
        // SAFETY: every input in this transaction is a keyboard INPUT.
        let event = unsafe { input.Anonymous.ki };
        state.retain(|down| {
            // SAFETY: state contains only keyboard INPUT values.
            let down = unsafe { down.Anonymous.ki };
            (down.wVk, down.wScan) != (event.wVk, event.wScan)
        });
        if event.dwFlags & KEYEVENTF_KEYUP == 0 {
            state.push(*input);
        }
    }
    let mut cleanup = Vec::new();
    for mut input in state.iter().copied() {
        // SAFETY: state contains only keyboard INPUT values.
        let event = unsafe { &mut input.Anonymous.ki };
        if !lifted.iter().any(|key| key.vk == event.wVk) {
            event.dwFlags |= KEYEVENTF_KEYUP;
            cleanup.push(input);
        }
    }
    for &key in lifted.iter().rev() {
        let still_down = state.iter().any(|input| {
            // SAFETY: state contains only keyboard INPUT values.
            let event = unsafe { input.Anonymous.ki };
            (event.wVk, event.wScan) == (key.vk, key.scan)
        });
        if !still_down {
            cleanup.push(key_input(key, KeyPhase::Down));
        }
    }
    if !cleanup.is_empty() {
        let recovered = submit(&cleanup);
        for input in &cleanup[recovered..] {
            if submit(std::slice::from_ref(input)) != 1 {
                tracing::error!(
                    "Windows rejected Type Text key-state recovery; check UIPI/integrity level"
                );
            }
        }
    }
    false
}

#[expect(
    clippy::expect_used,
    reason = "a transaction contains one UTF-16 scalar and at most ten lifted keys; INPUT is a fixed Win32 ABI struct"
)]
fn send(inputs: &[INPUT]) -> usize {
    let count = u32::try_from(inputs.len()).expect("a character and eight modifiers fit u32");
    let size = i32::try_from(size_of::<INPUT>()).expect("INPUT size fits i32");
    // SAFETY: the slice contains count initialized INPUT values; SendInput copies them.
    unsafe { SendInput(count, inputs.as_ptr(), size) as usize }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edges(inputs: &[INPUT]) -> Vec<(u16, u16, u32)> {
        inputs
            .iter()
            .map(|input| {
                // SAFETY: the tested builders return keyboard INPUT values.
                let event = unsafe { input.Anonymous.ki };
                assert_eq!(event.dwExtraInfo, 0x4f4c_4749);
                (event.wVk, event.wScan, event.dwFlags)
            })
            .collect()
    }

    #[test]
    fn unicode_packets_preserve_surrogates_and_controls_are_keys() {
        let layout = ForegroundLayout::current();
        assert_eq!(
            edges(&character_inputs('中', layout)),
            [(0, 0x4e2d, 4), (0, 0x4e2d, 6)]
        );
        assert_eq!(
            edges(&character_inputs('😀', layout)),
            [
                (0, 0xd83d, 4),
                (0, 0xd83d, 6),
                (0, 0xde00, 4),
                (0, 0xde00, 6),
            ]
        );
        for (ch, vk) in [('\n', 13), ('\t', 9)] {
            let inputs = edges(&character_inputs(ch, layout));
            assert_eq!(
                inputs
                    .iter()
                    .map(|&(key, _, flags)| (key, flags))
                    .collect::<Vec<_>>(),
                [(vk, 0), (vk, 2)]
            );
        }
    }

    #[test]
    fn a_held_control_character_gets_one_unmodified_down_and_keeps_its_hold() {
        let layout = ForegroundLayout::current();
        for (ch, vk) in [('\n', VK_RETURN), ('\t', VK_TAB)] {
            let lifted = [Key::for_vk(VK_RCONTROL, layout), Key::for_vk(vk, layout)];
            let inputs = transaction_inputs(ch, &lifted, layout);
            assert_eq!(
                edges(&inputs)
                    .iter()
                    .map(|&(key, _, flags)| (key, flags))
                    .collect::<Vec<_>>(),
                [(0xa3, 3), (vk, 2), (vk, 0), (0xa3, 1)]
            );
        }
        for (vk, scan) in [(VK_RCONTROL, 0x1d), (VK_RMENU, 0x38), (VK_RWIN, 0x5c)] {
            assert_eq!(
                edges(&[key_input(Key::for_vk(vk, layout), KeyPhase::Down)]),
                [(vk, scan, 1)]
            );
        }
    }

    #[test]
    fn every_partial_prefix_recovers_original_modifiers_and_releases_packets() {
        let layout = ForegroundLayout::current();
        let ctrl = Key::for_vk(VK_RCONTROL, layout);
        let alt = Key::for_vk(VK_LMENU, layout);
        let win = Key::for_vk(VK_RWIN, layout);
        for (ch, lifted) in [
            ('😀', vec![ctrl]),
            ('中', vec![ctrl]),
            ('\n', vec![ctrl]),
            ('\t', vec![ctrl]),
            ('x', vec![alt, win]),
        ] {
            let inputs = transaction_inputs(ch, &lifted, layout);
            for accepted in 0..inputs.len() {
                let mut observed = Vec::new();
                let mut first = true;
                send_transaction(&inputs, &lifted, &mut |batch| {
                    let count = if first { accepted } else { batch.len() };
                    first = false;
                    observed.extend_from_slice(&batch[..count]);
                    count
                });
                let mut original: Vec<_> = lifted.iter().map(|key| (key.vk, key.scan)).collect();
                let mut down = original.clone();
                for (vk, scan, flags) in edges(&observed) {
                    down.retain(|key| *key != (vk, scan));
                    if flags & 2 == 0 {
                        down.push((vk, scan));
                    }
                }
                down.sort_unstable();
                original.sort_unstable();
                assert_eq!(down, original, "{ch} prefix {accepted}");
            }
        }
    }

    #[test]
    fn lifting_alt_and_win_masks_menu_activation_with_control() {
        let layout = ForegroundLayout::current();
        let lifted = [Key::for_vk(VK_LMENU, layout), Key::for_vk(VK_RWIN, layout)];
        assert_eq!(
            edges(&transaction_inputs('a', &lifted, layout))
                .iter()
                .map(|&(vk, _, flags)| (vk, flags))
                .collect::<Vec<_>>(),
            [
                (0xa2, 0),
                (0xa4, 2),
                (0x5c, 3),
                (0xa2, 2),
                (0, 4),
                (0, 6),
                (0x5c, 1),
                (0xa4, 0),
            ]
        );
    }
}
