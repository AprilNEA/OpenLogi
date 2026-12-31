//! XTEST reuses layout keys and reserves distinct spare codes for Unicode.
//! A batch's mapping stays stable until clients have had time to consume it.

use std::cell::Cell;
use std::collections::HashMap;
use std::io;
use std::time::Duration;

use evdev::KeyCode;
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::xkb::{
    ConnectionExt as _, GetMapRequest, GetStateReply, ID, KeySymMap, MapPart, SetMapAux,
    SetMapFlags, SetMapRequest, VMod,
};
use x11rb::protocol::xproto::{ConnectionExt as _, KEY_PRESS_EVENT, KEY_RELEASE_EVENT, ModMask};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use super::super::layout::{Stroke, x11_text_plan};

type Error = Box<dyn std::error::Error + Send + Sync>;

// MappingNotify has no application-consumed acknowledgement. Paid per batch,
// this allows much more client scheduling time than xdotool's per-key delay.
const KEYMAP_SETTLE: Duration = Duration::from_millis(200);

pub(super) fn type_text(text: &str) -> io::Result<()> {
    run(text).map_err(io::Error::other)
}

fn run(text: &str) -> Result<(), Error> {
    let plan = x11_text_plan(text)?;
    let (connection, _) = x11rb::connect(None)?;
    connection.xkb_use_extension(1, 0)?.reply()?;
    let setup = connection.setup();
    let map = connection
        .send_trait_request_with_reply(GetMapRequest {
            device_spec: ID::USE_CORE_KBD.into(),
            full: MapPart::KEY_SYMS | MapPart::KEY_ACTIONS,
            ..GetMapRequest::default()
        })?
        .reply()?;
    let original = map
        .map
        .syms_rtrn
        .ok_or("X11 returned no keyboard symbols")?;
    let actions = map
        .map
        .key_actions
        .ok_or("X11 returned no keyboard actions")?;
    let pressed = connection.query_keymap()?.reply()?.keys;
    let mut modifiers = connection.get_modifier_mapping()?.reply()?.keycodes;
    // XKB actions can set virtual modifiers without a core modifier-map entry,
    // as German Right Alt does. The shared planner discovers those actions.
    modifiers.extend(
        plan.modifier_keys
            .iter()
            .filter_map(|key| u8::try_from(u32::from(key.0) + 8).ok()),
    );
    let spares: Vec<_> = original
        .iter()
        .enumerate()
        .filter_map(|(index, symbols)| {
            let code = map.first_key_sym.checked_add(u8::try_from(index).ok()?)?;
            let action_index = usize::from(code.checked_sub(map.first_key_action)?);
            (symbols.syms.iter().all(|&sym| sym == 0)
                && actions.acts_rtrn_count.get(action_index) == Some(&0)
                && !modifiers.contains(&code)
                && !is_down(&pressed, code))
            .then_some(code)
        })
        .collect();
    let batches = batches(text, plan.characters, &spares)?;
    let mapping = Mapping {
        connection: &connection,
        first: map.first_key_sym,
        min: setup.min_keycode,
        max: setup.max_keycode,
        original,
        changed: Cell::new(false),
    };
    for batch in batches {
        if !batch.symbols.is_empty() {
            let mut symbols = mapping.original.clone();
            for (code, sym) in batch.symbols {
                symbols[usize::from(code - mapping.first)] = KeySymMap {
                    kt_index: [0; 4], // XKB's predefined ONE_LEVEL type.
                    group_info: 1,
                    width: 1,
                    syms: vec![sym],
                };
            }
            mapping.changed.set(true);
            mapping.replace(symbols)?;
            std::thread::sleep(KEYMAP_SETTLE);
        }
        for sequence in batch.characters {
            type_character(&connection, &sequence, &modifiers)?;
        }
        if mapping.changed.get() {
            connection.sync()?;
            std::thread::sleep(KEYMAP_SETTLE);
        }
    }
    mapping.restore()?;
    Ok(())
}

struct Batch {
    characters: Vec<Vec<Stroke>>,
    symbols: Vec<(u8, u32)>,
}

fn batches(
    text: &str,
    characters: Vec<Option<Vec<Stroke>>>,
    spares: &[u8],
) -> Result<Vec<Batch>, Error> {
    let mut result = Vec::new();
    let mut batch = Batch {
        characters: Vec::new(),
        symbols: Vec::new(),
    };
    let mut assigned = HashMap::new();
    for (ch, strokes) in text.chars().zip(characters) {
        let strokes = if let Some(strokes) = strokes {
            strokes
        } else {
            if spares.is_empty() {
                return Err("X11 has no unpressed, unmapped key for Unicode text".into());
            }
            if !assigned.contains_key(&ch) && assigned.len() == spares.len() {
                result.push(batch);
                batch = Batch {
                    characters: Vec::new(),
                    symbols: Vec::new(),
                };
                assigned.clear();
            }
            let code = *assigned.entry(ch).or_insert_with(|| {
                let code = spares[batch.symbols.len()];
                batch.symbols.push((code, keysym(ch)));
                code
            });
            vec![Stroke {
                key: KeyCode(u16::from(code) - 8),
                modifiers: vec![],
            }]
        };
        batch.characters.push(strokes);
    }
    result.push(batch);
    Ok(result)
}

fn is_down(pressed: &[u8; 32], code: u8) -> bool {
    pressed[usize::from(code) / 8] & (1 << (code % 8)) != 0
}

fn type_character(
    connection: &RustConnection,
    sequence: &[Stroke],
    modifiers: &[u8],
) -> Result<(), Error> {
    // State reads stay outside HELD_OUTPUT, so waiting on X cannot stop a
    // button worker from releasing a held chord.
    let before = super::super::super::with_held_output(super::held_codes);
    let state = connection.xkb_get_state(ID::USE_CORE_KBD.into())?.reply()?;
    if state.latched_mods != ModMask::default() || state.latched_group != 0 {
        return Err(
            "X11 has a latched modifier/group; refusing to consume its one-shot state".into(),
        );
    }
    let down = connection.query_keymap()?.reply()?.keys;
    let mut held_keys: Vec<_> = modifiers
        .iter()
        .copied()
        .filter(|&code| code != 0 && is_down(&down, code))
        .filter(|&code| {
            !before
                .iter()
                .any(|key| u32::from(key.0) + 8 == u32::from(code))
        })
        .collect();
    super::super::super::with_held_output(|held| -> Result<(), Error> {
        let current = super::held_codes(held);
        held_keys.extend(
            current
                .iter()
                .filter_map(|key| u8::try_from(u32::from(key.0) + 8).ok())
                .filter(|key| modifiers.contains(key)),
        );
        held_keys.sort_unstable();
        held_keys.dedup();
        let mut text_keys = Vec::new();
        let mut original_keys = Vec::new();
        for stroke in sequence {
            let code = u8::try_from(u32::from(stroke.key.0) + 8)?;
            if current.contains(&stroke.key)
                || (is_down(&down, code) && !before.contains(&stroke.key))
            {
                original_keys.push(code);
            }
            text_keys.push(code);
            for key in &stroke.modifiers {
                text_keys.push(u8::try_from(u32::from(key.0) + 8)?);
            }
        }
        let restore = KeyboardState {
            connection,
            modifiers: &held_keys,
            state: &state,
            text_keys: &text_keys,
            original_keys: &original_keys,
        };
        for &key in &held_keys {
            connection.xtest_fake_input(KEY_RELEASE_EVENT, key, 0, 0, 0, 0, 0)?;
        }
        connection.xkb_latch_lock_state(
            ID::USE_CORE_KBD.into(),
            u8::MAX.into(),
            ModMask::default(),
            false,
            state.locked_group,
            u8::MAX.into(),
            false,
            0,
        )?;
        for stroke in sequence {
            let key = u8::try_from(u32::from(stroke.key.0) + 8)?;
            if original_keys.contains(&key) {
                connection.xtest_fake_input(KEY_RELEASE_EVENT, key, 0, 0, 0, 0, 0)?;
            }
            for modifier in &stroke.modifiers {
                let code = u8::try_from(u32::from(modifier.0) + 8)?;
                connection.xtest_fake_input(KEY_PRESS_EVENT, code, 0, 0, 0, 0, 0)?;
            }
            connection.xtest_fake_input(KEY_PRESS_EVENT, key, 0, 0, 0, 0, 0)?;
            if !original_keys.contains(&key) {
                connection.xtest_fake_input(KEY_RELEASE_EVENT, key, 0, 0, 0, 0, 0)?;
            }
            for modifier in stroke.modifiers.iter().rev() {
                let code = u8::try_from(u32::from(modifier.0) + 8)?;
                connection.xtest_fake_input(KEY_RELEASE_EVENT, code, 0, 0, 0, 0, 0)?;
            }
        }
        restore.modifiers()?;
        std::mem::forget(restore);
        Ok(())
    })?;
    connection.sync()?;
    Ok(())
}

struct Mapping<'a> {
    connection: &'a RustConnection,
    first: u8,
    min: u8,
    max: u8,
    original: Vec<KeySymMap>,
    changed: Cell<bool>,
}

impl Mapping<'_> {
    fn replace(&self, symbols: Vec<KeySymMap>) -> Result<(), Error> {
        let count = u8::try_from(symbols.len())?;
        let total = symbols.iter().map(|key| key.syms.len()).sum::<usize>();
        // XKB preserves the type and group metadata of untouched keys. The
        // core ChangeKeyboardMapping request reconstructs and changes them.
        self.connection
            .send_trait_request_without_reply(SetMapRequest {
                device_spec: ID::USE_CORE_KBD.into(),
                flags: SetMapFlags::default(),
                min_key_code: self.min,
                max_key_code: self.max,
                first_type: 0,
                n_types: 0,
                first_key_sym: self.first,
                n_key_syms: count,
                total_syms: u16::try_from(total)?,
                first_key_action: 0,
                n_key_actions: 0,
                total_actions: 0,
                first_key_behavior: 0,
                n_key_behaviors: 0,
                total_key_behaviors: 0,
                first_key_explicit: 0,
                n_key_explicit: 0,
                total_key_explicit: 0,
                first_mod_map_key: 0,
                n_mod_map_keys: 0,
                total_mod_map_keys: 0,
                first_v_mod_map_key: 0,
                n_v_mod_map_keys: 0,
                total_v_mod_map_keys: 0,
                virtual_mods: VMod::default(),
                values: std::borrow::Cow::Owned(SetMapAux::default().syms(symbols)),
            })?
            .check()?;
        Ok(())
    }

    fn restore(&self) -> Result<(), Error> {
        if self.changed.get() {
            self.replace(self.original.clone())?;
            self.changed.set(false);
        }
        Ok(())
    }
}

impl Drop for Mapping<'_> {
    fn drop(&mut self) {
        if let Err(error) = self.restore() {
            tracing::error!(%error, "could not restore X11 Unicode scratch keys");
        }
    }
}

struct KeyboardState<'a> {
    connection: &'a RustConnection,
    modifiers: &'a [u8],
    state: &'a GetStateReply,
    text_keys: &'a [u8],
    original_keys: &'a [u8],
}

impl KeyboardState<'_> {
    fn modifiers(&self) -> Result<(), Error> {
        for &key in self.modifiers.iter().rev() {
            self.connection
                .xtest_fake_input(KEY_PRESS_EVENT, key, 0, 0, 0, 0, 0)?;
        }
        self.connection.xkb_latch_lock_state(
            ID::USE_CORE_KBD.into(),
            u8::MAX.into(),
            self.state.locked_mods,
            true,
            self.state.locked_group,
            ModMask::default(),
            false,
            0,
        )?;
        self.connection.flush()?;
        Ok(())
    }

    fn recover(&self) -> Result<(), Error> {
        for &key in self.text_keys.iter().rev() {
            self.connection
                .xtest_fake_input(KEY_RELEASE_EVENT, key, 0, 0, 0, 0, 0)?;
        }
        for &key in self.original_keys {
            self.connection
                .xtest_fake_input(KEY_PRESS_EVENT, key, 0, 0, 0, 0, 0)?;
        }
        self.modifiers()
    }
}

impl Drop for KeyboardState<'_> {
    fn drop(&mut self) {
        if let Err(error) = self.recover() {
            tracing::error!(%error, "could not restore X11 keys after Type Text");
        }
    }
}

fn keysym(ch: char) -> u32 {
    match ch {
        '\u{20}'..='\u{ff}' => u32::from(ch),
        _ => 0x0100_0000 | u32::from(ch),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spare_keys_stay_distinct_until_the_next_batch() {
        let native = || {
            Some(vec![Stroke {
                key: KeyCode::KEY_A,
                modifiers: vec![],
            }])
        };
        let runs = batches(
            "a中😀中a文",
            vec![native(), None, None, None, native(), None],
            &[230, 248],
        )
        .unwrap();
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].symbols, [(230, 0x0100_4e2d), (248, 0x0101_f600)]);
        assert_eq!(runs[1].symbols, [(230, 0x0100_6587)]);
        assert_eq!(
            runs[0]
                .characters
                .iter()
                .map(|s| s[0].key.0)
                .collect::<Vec<_>>(),
            [30, 222, 240, 222, 30]
        );
        assert_eq!(runs[1].characters[0][0].key.0, 222);
        assert!(
            batches("a", vec![native()], &[]).unwrap()[0]
                .symbols
                .is_empty()
        );
        let error = batches("a中", vec![native(), None], &[]).err().unwrap();
        assert!(error.to_string().contains("no unpressed, unmapped key"));
    }
}
