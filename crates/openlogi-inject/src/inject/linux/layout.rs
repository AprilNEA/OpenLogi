//! The keyboard layout that decides which key types a shortcut's character.
//!
//! uinput carries key positions, and the display server turns them into
//! characters with its own keymap. A chord written `Ctrl+Z` therefore has to
//! press the key that types `z` under the user's layout: the US position of `Z`
//! types `y` on QWERTZ and `w` on AZERTY (#2524).
//!
//! The keymap and the active layout in it come from the Wayland compositor
//! ([`wayland`]) or, without one, from the X server ([`x11`]). Both are read for
//! every chord, so a layout switch applies to the next one. Without either, a
//! key keeps its US position. One that does not answer is another matter: a
//! guess could send a different shortcut, so the last layout it reported counts
//! ([`reader`]).

mod reader;
mod typing;
pub(super) mod wayland;
mod x11;

pub(super) use typing::{Stroke, text_plan, x11_text_plan};

use std::sync::LazyLock;
use std::time::Duration;

use evdev::KeyCode;
use openlogi_core::binding::KeyboardUsage;
use xkbcommon::xkb;

use reader::{KeyTable, LayoutReader};

/// XKB keycodes are evdev codes offset by 8, under Wayland and X11 alike.
const EVDEV_OFFSET: u16 = 8;

/// A key, and the modifiers that make it type the wanted character.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct LayoutKey {
    pub(in super::super) code: KeyCode,
    pub(in super::super) modifiers: Vec<KeyCode>,
}

/// The keymap of the session and the index of the layout active in it.
struct ActiveKeymap {
    keymap: xkb::Keymap,
    layout: xkb::LayoutIndex,
}

/// The keys whose character a layout decides. The keypad is left out: it types
/// `-` and `/` on every layout, but a chord that names them means the main keys.
#[rustfmt::skip]
const TYPING_KEYS: &[KeyCode] = &[
    KeyCode::KEY_A, KeyCode::KEY_B, KeyCode::KEY_C, KeyCode::KEY_D,
    KeyCode::KEY_E, KeyCode::KEY_F, KeyCode::KEY_G, KeyCode::KEY_H,
    KeyCode::KEY_I, KeyCode::KEY_J, KeyCode::KEY_K, KeyCode::KEY_L,
    KeyCode::KEY_M, KeyCode::KEY_N, KeyCode::KEY_O, KeyCode::KEY_P,
    KeyCode::KEY_Q, KeyCode::KEY_R, KeyCode::KEY_S, KeyCode::KEY_T,
    KeyCode::KEY_U, KeyCode::KEY_V, KeyCode::KEY_W, KeyCode::KEY_X,
    KeyCode::KEY_Y, KeyCode::KEY_Z,
    KeyCode::KEY_0, KeyCode::KEY_1, KeyCode::KEY_2, KeyCode::KEY_3,
    KeyCode::KEY_4, KeyCode::KEY_5, KeyCode::KEY_6, KeyCode::KEY_7,
    KeyCode::KEY_8, KeyCode::KEY_9,
    KeyCode::KEY_MINUS,      KeyCode::KEY_EQUAL,     KeyCode::KEY_LEFTBRACE,
    KeyCode::KEY_RIGHTBRACE, KeyCode::KEY_BACKSLASH, KeyCode::KEY_SEMICOLON,
    KeyCode::KEY_APOSTROPHE, KeyCode::KEY_GRAVE,     KeyCode::KEY_COMMA,
    KeyCode::KEY_DOT,        KeyCode::KEY_SLASH,     KeyCode::KEY_102ND,
    KeyCode::KEY_RO,         KeyCode::KEY_YEN,
];

/// The keys a layout or an XKB option turns into `AltGr`, the usual one first.
/// Neo has it on Caps Lock and the key left of Enter.
const ALT_GR_KEYS: &[KeyCode] = &[
    KeyCode::KEY_RIGHTALT,
    KeyCode::KEY_CAPSLOCK,
    KeyCode::KEY_BACKSLASH,
    KeyCode::KEY_102ND,
    KeyCode::KEY_RIGHTCTRL,
    KeyCode::KEY_RIGHTMETA,
    KeyCode::KEY_LEFTMETA,
    KeyCode::KEY_LEFTALT,
    KeyCode::KEY_COMPOSE,
];

pub(in super::super) trait LayoutLookup {
    /// The key that types `ch` under the user's layouts. `None` when none of
    /// them types it, or when the session has no keymap.
    fn layout_key(&self, ch: char) -> Result<Option<LayoutKey>, LayoutUnknown>;
}

/// The session has a layout, but has not reported it yet.
#[derive(Debug, PartialEq, Eq)]
pub(in super::super) struct LayoutUnknown;

/// The display server or the session bus did not answer.
#[derive(Debug, PartialEq, Eq)]
struct TimedOut;

/// The layout the desktop session applies to the injector's keys.
///
/// X keeps a keymap per device ([`x11`]), so the injector has to exist before
/// its layout is read: until then only the core keyboard's could be, and the
/// first chord would go out on another one.
pub(in super::super) struct InjectorLayout<L> {
    pub(in super::super) create_injector: fn(),
    pub(in super::super) session: L,
}

impl<L: LayoutLookup> LayoutLookup for InjectorLayout<L> {
    fn layout_key(&self, ch: char) -> Result<Option<LayoutKey>, LayoutUnknown> {
        (self.create_injector)();
        self.session.layout_key(ch)
    }
}

/// The layout of the running desktop session.
pub(in super::super) struct SessionLayout;

impl LayoutLookup for SessionLayout {
    fn layout_key(&self, ch: char) -> Result<Option<LayoutKey>, LayoutUnknown> {
        LAYOUT_READER.as_ref().ok_or(LayoutUnknown)?.layout_key(ch)
    }
}

/// How long a chord waits for the layout.
const CHORD_PATIENCE: Duration = Duration::from_millis(250);

/// How long a Wayland or D-Bus request may take. A chord has long gone on by
/// then, but a late answer still serves the next one.
pub(super) const SERVER_TIMEOUT: Duration = Duration::from_secs(1);

static LAYOUT_READER: LazyLock<Option<LayoutReader>> = LazyLock::new(|| {
    LayoutReader::spawn(CHORD_PATIENCE, read_layout)
        .map_err(|e| tracing::warn!("no thread to read the keyboard layout: {e}"))
        .ok()
});

/// Blocks on the display server, so only [`LayoutReader`] calls it.
fn read_layout() -> Result<KeyTable, TimedOut> {
    let keymap = match wayland::active_keymap()? {
        Some(keymap) => Some(keymap),
        None => x11::active_keymap(),
    };
    Ok(keymap.map_or_else(KeyTable::new, |keymap| keymap.key_table()))
}

impl ActiveKeymap {
    fn key_table(&self) -> KeyTable {
        (0..=u8::MAX)
            .filter_map(|code| KeyboardUsage::try_new(code).ok()?.ascii_char())
            .filter_map(|ch| Some((ch, self.key_typing(ch)?)))
            .collect()
    }

    /// An app that gets a key without a Latin letter, as from a Russian layout,
    /// matches the chord by the letter that key has in another layout of the
    /// keymap. So the other layouts are asked for what the active one lacks.
    fn key_typing(&self, ch: char) -> Option<LayoutKey> {
        self.key_in(self.layout, ch).or_else(|| {
            (0..self.keymap.num_layouts())
                .filter(|&layout| layout != self.layout)
                .find_map(|layout| self.key_on(layout, &[], |sym| types(sym, ch)))
                .map(|code| LayoutKey {
                    code,
                    modifiers: Vec::new(),
                })
        })
    }

    fn key_in(&self, layout: xkb::LayoutIndex, ch: char) -> Option<LayoutKey> {
        let mut levels = vec![Vec::new(), vec![KeyCode::KEY_LEFTSHIFT]];
        if let Some(alt_gr) = self.alt_gr(layout) {
            levels.push(vec![alt_gr]);
            levels.push(vec![KeyCode::KEY_LEFTSHIFT, alt_gr]);
        }
        let find = |wanted: &dyn Fn(xkb::Keysym) -> bool| {
            levels.iter().find_map(|modifiers| {
                self.key_on(layout, modifiers, wanted)
                    .map(|code| LayoutKey {
                        code,
                        modifiers: modifiers.clone(),
                    })
            })
        };
        let mut key = find(&|sym| types(sym, ch)).or_else(|| find(&|sym| types_dead(sym, ch)))?;
        // AZERTY types digits only with Shift, but apps match `Ctrl+1` by the
        // digit row itself, and `Ctrl+Shift+1` is another chord there.
        if digit_row_key(ch) == Some(key.code) {
            key.modifiers.clear();
        }
        Some(key)
    }

    fn alt_gr(&self, layout: xkb::LayoutIndex) -> Option<KeyCode> {
        let state = self.state(layout, &[]);
        ALT_GR_KEYS.iter().copied().find(|&code| {
            matches!(
                state.key_get_one_sym(xkb_keycode(code)),
                xkb::Keysym::ISO_Level3_Shift | xkb::Keysym::ISO_Level3_Latch
            )
        })
    }

    fn key_on(
        &self,
        layout: xkb::LayoutIndex,
        modifiers: &[KeyCode],
        wanted: impl Fn(xkb::Keysym) -> bool,
    ) -> Option<KeyCode> {
        let state = self.state(layout, modifiers);
        TYPING_KEYS
            .iter()
            .copied()
            .find(|&code| wanted(state.key_get_one_sym(xkb_keycode(code))))
    }

    fn state(&self, layout: xkb::LayoutIndex, modifiers: &[KeyCode]) -> xkb::State {
        let mut state = xkb::State::new(&self.keymap);
        state.update_mask(0, 0, 0, 0, 0, layout);
        for &code in modifiers {
            state.update_key(xkb_keycode(code), xkb::KeyDirection::Down);
        }
        state
    }
}

fn types(sym: xkb::Keysym, ch: char) -> bool {
    xkb::keysym_to_utf32(sym) == u32::from(ch)
}

/// A layout may have a character only as a dead key. That is then the key a user
/// presses for the chord.
fn types_dead(sym: xkb::Keysym, ch: char) -> bool {
    match ch {
        '`' => sym == xkb::Keysym::dead_grave,
        '\'' => sym == xkb::Keysym::dead_acute,
        _ => false,
    }
}

fn digit_row_key(ch: char) -> Option<KeyCode> {
    Some(match ch {
        '1' => KeyCode::KEY_1,
        '2' => KeyCode::KEY_2,
        '3' => KeyCode::KEY_3,
        '4' => KeyCode::KEY_4,
        '5' => KeyCode::KEY_5,
        '6' => KeyCode::KEY_6,
        '7' => KeyCode::KEY_7,
        '8' => KeyCode::KEY_8,
        '9' => KeyCode::KEY_9,
        '0' => KeyCode::KEY_0,
        _ => return None,
    })
}

fn xkb_keycode(code: KeyCode) -> xkb::Keycode {
    xkb::Keycode::new(u32::from(code.0 + EVDEV_OFFSET))
}

#[cfg(test)]
mod tests {
    use evdev::KeyCode;
    use xkbcommon::xkb;

    use super::super::KEY_CAPABILITIES;
    use super::{ALT_GR_KEYS, ActiveKeymap, LayoutKey, TYPING_KEYS};

    const SHIFT: &[KeyCode] = &[KeyCode::KEY_LEFTSHIFT];
    const ALT_GR: &[KeyCode] = &[KeyCode::KEY_RIGHTALT];

    fn keymap(layouts: &str, variants: &str, layout: xkb::LayoutIndex) -> ActiveKeymap {
        let keymap = xkb::Keymap::new_from_names(
            &xkb::Context::new(xkb::CONTEXT_NO_FLAGS),
            "evdev",
            "pc105",
            layouts,
            variants,
            None,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
        .expect("the test layout must be installed");
        ActiveKeymap { keymap, layout }
    }

    fn assert_typed(keymap: &ActiveKeymap, ch: char, code: KeyCode, modifiers: &[KeyCode]) {
        assert_eq!(
            keymap.key_typing(ch),
            Some(LayoutKey {
                code,
                modifiers: modifiers.to_vec()
            }),
            "{} {ch}",
            keymap.keymap.layout_get_name(keymap.layout)
        );
    }

    /// #2524: `Ctrl+Z` reached apps as Ctrl+Y on QWERTZ and Ctrl+W on AZERTY.
    #[test]
    fn letters_follow_the_layout() {
        for (layout, ch, key) in [
            ("us", 'z', KeyCode::KEY_Z),
            ("de", 'z', KeyCode::KEY_Y),
            ("de", 'y', KeyCode::KEY_Z),
            ("de", 'c', KeyCode::KEY_C),
            ("de", '-', KeyCode::KEY_SLASH),
            ("gb", '\\', KeyCode::KEY_102ND),
        ] {
            assert_typed(&keymap(layout, "", 0), ch, key, &[]);
        }
    }

    #[test]
    fn azerty_letters_follow_every_azerty_layout() {
        for (layout, variant) in [
            ("fr", ""),
            ("fr", "oss"),
            ("fr", "latin9"),
            ("fr", "nodeadkeys"),
            ("fr", "azerty"),
            ("fr", "afnor"),
            ("be", ""),
        ] {
            let keymap = keymap(layout, variant, 0);
            for (ch, key) in [
                ('a', KeyCode::KEY_Q),
                ('q', KeyCode::KEY_A),
                ('z', KeyCode::KEY_W),
                ('w', KeyCode::KEY_Z),
                ('m', KeyCode::KEY_SEMICOLON),
                ('c', KeyCode::KEY_C),
            ] {
                assert_typed(&keymap, ch, key, &[]);
            }
        }
    }

    /// At the US position, `Ctrl+/` reached apps as Ctrl+! on AZERTY and as
    /// Ctrl+- (zoom out) on QWERTZ, and `Ctrl+[` as Ctrl+Ü.
    #[test]
    fn punctuation_takes_the_modifier_the_layout_needs() {
        for (layout, ch, key, modifiers) in [
            ("fr", '.', KeyCode::KEY_COMMA, SHIFT),
            ("fr", '/', KeyCode::KEY_DOT, SHIFT),
            ("fr", '[', KeyCode::KEY_5, ALT_GR),
            ("fr", '\\', KeyCode::KEY_8, ALT_GR),
            ("de", '/', KeyCode::KEY_7, SHIFT),
            ("de", '=', KeyCode::KEY_0, SHIFT),
            ("de", ';', KeyCode::KEY_COMMA, SHIFT),
            ("de", '\'', KeyCode::KEY_BACKSLASH, SHIFT),
            ("de", '[', KeyCode::KEY_8, ALT_GR),
            ("de", ']', KeyCode::KEY_9, ALT_GR),
            ("de", '\\', KeyCode::KEY_MINUS, ALT_GR),
        ] {
            assert_typed(&keymap(layout, "", 0), ch, key, modifiers);
        }
    }

    /// AZERTY types digits with Shift and Lithuanian with `AltGr`. Programmer
    /// Dvorak has them on other keys of the row, so there the key alone would be
    /// another digit's.
    #[test]
    fn a_digit_on_its_own_key_takes_no_modifier() {
        for layout in ["us", "de", "fr", "lt"] {
            assert_typed(&keymap(layout, "", 0), '1', KeyCode::KEY_1, &[]);
        }
        assert_typed(&keymap("us", "dvp", 0), '1', KeyCode::KEY_5, SHIFT);
    }

    /// Neo has its `AltGr` on Caps Lock.
    #[test]
    fn alt_gr_is_the_key_the_layout_says() {
        assert_typed(
            &keymap("de", "neo", 0),
            '[',
            KeyCode::KEY_E,
            &[KeyCode::KEY_CAPSLOCK],
        );
    }

    #[test]
    fn a_dead_key_counts_when_no_key_types_the_character() {
        assert_typed(&keymap("us", "intl", 0), '`', KeyCode::KEY_GRAVE, ALT_GR);
        assert_typed(&keymap("de", "", 0), '`', KeyCode::KEY_EQUAL, SHIFT);
    }

    #[test]
    fn the_active_layout_decides() {
        assert_typed(&keymap("us,fr", "", 0), 'z', KeyCode::KEY_Z, &[]);
        assert_typed(&keymap("us,fr", "", 1), 'z', KeyCode::KEY_W, &[]);
    }

    /// Russian types no Latin letter, and apps then look at the other layout.
    #[test]
    fn a_letter_the_active_layout_lacks_comes_from_another() {
        assert_typed(&keymap("fr,ru", "", 1), 'z', KeyCode::KEY_W, &[]);
        assert_typed(&keymap("us,ru", "", 1), 'z', KeyCode::KEY_Z, &[]);
        assert_eq!(keymap("ru", "", 0).key_typing('z'), None);
    }

    #[test]
    fn the_table_has_every_character_a_chord_can_name() {
        let table = keymap("de", "", 0).key_table();
        for ch in ('a'..='z').chain('0'..='9').chain("-=[]\\;'`,./".chars()) {
            assert!(table.contains_key(&ch), "{ch}");
        }
        assert!(!keymap("ru", "", 0).key_table().contains_key(&'z'));
    }

    /// The kernel drops a key the virtual device never registered.
    #[test]
    fn every_key_a_layout_needs_is_registered() {
        for key in TYPING_KEYS.iter().chain(ALT_GR_KEYS) {
            assert!(KEY_CAPABILITIES.contains(key), "{key:?} not registered");
        }
    }
}
