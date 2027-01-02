//! Text differs from shortcuts: digits need their level, dead keys need a sequence,
//! and another group's Latin fallback would type the wrong character.

use std::collections::HashMap;
use std::ffi::OsString;
use std::io;

use evdev::KeyCode;
use xkbcommon::xkb::{self, compose};

use super::{ActiveKeymap, TYPING_KEYS, xkb_keycode};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::inject::linux) struct Stroke {
    pub(in crate::inject::linux) modifiers: Vec<KeyCode>,
    pub(in crate::inject::linux) key: KeyCode,
}

pub(in crate::inject::linux) struct TextPlan<Character> {
    pub(in crate::inject::linux) characters: Vec<Character>,
    pub(in crate::inject::linux) modifier_keys: Vec<KeyCode>,
}

pub(in crate::inject::linux) fn text_plan(
    text: &str,
    caps: bool,
) -> io::Result<TextPlan<Vec<Stroke>>> {
    let (active, known_group) = super::wayland::text_keymap()
        .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?
        .ok_or_else(|| io::Error::other("the compositor supplied no text keymap"))?;
    let table = compose_table()?;
    let characters = plan(&active, known_group, caps, &table, text)?;
    Ok(TextPlan {
        characters,
        modifier_keys: modifier_keys(&active),
    })
}

fn modifier_keys(active: &ActiveKeymap) -> Vec<KeyCode> {
    super::super::KEY_CAPABILITIES
        .iter()
        .copied()
        .filter(|&key| {
            (0..active.keymap.num_layouts()).any(|group| {
                let mut state = active.state(group, &[]);
                state.update_key(xkb_keycode(key), xkb::KeyDirection::Down);
                state.serialize_mods(xkb::STATE_MODS_DEPRESSED) != 0
            })
        })
        .collect()
}

pub(in crate::inject::linux) fn x11_text_plan(
    text: &str,
) -> io::Result<TextPlan<Option<Vec<Stroke>>>> {
    let active = super::x11::text_keymap()
        .ok_or_else(|| io::Error::other("the X server supplied no text keymap"))?;
    Ok(TextPlan {
        characters: mapped_characters(&active, false, &compose_table()?, text),
        modifier_keys: modifier_keys(&active),
    })
}

fn compose_table() -> io::Result<compose::Table> {
    let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
        .into_iter()
        .filter_map(std::env::var_os)
        .find(|value| !value.is_empty())
        .unwrap_or_else(|| OsString::from("C.UTF-8"));
    compose::Table::new_from_locale(
        &xkb::Context::new(xkb::CONTEXT_NO_FLAGS),
        &locale,
        compose::COMPILE_NO_FLAGS,
    )
    .map_err(|()| io::Error::other("the locale's compose table is unavailable"))
}

fn plan(
    active: &ActiveKeymap,
    known_group: bool,
    caps: bool,
    table: &compose::Table,
    text: &str,
) -> io::Result<Vec<Vec<Stroke>>> {
    let result = mapped_characters(active, caps, table, text)
        .into_iter()
        .zip(text.chars())
        .map(|(sequence, ch)| {
            sequence.ok_or_else(|| {
                io::Error::other(format!(
                    "active layout cannot type U+{:04X}; entire text rejected",
                    u32::from(ch)
                ))
            })
        })
        .collect::<io::Result<Vec<_>>>()?;
    if !known_group {
        for group in 0..active.keymap.num_layouts() {
            let other = ActiveKeymap {
                keymap: active.keymap.clone(),
                layout: group,
            };
            let other = mapped_characters(&other, caps, table, text)
                .into_iter()
                .collect::<Option<Vec<_>>>();
            if other.as_ref() != Some(&result) {
                return Err(io::Error::other(
                    "the active layout group is unknown and the layouts disagree on the text's keystrokes; entire text rejected",
                ));
            }
        }
    }
    Ok(result)
}

fn mapped_characters(
    active: &ActiveKeymap,
    caps: bool,
    table: &compose::Table,
    text: &str,
) -> Vec<Option<Vec<Stroke>>> {
    let mut levels = vec![vec![], vec![KeyCode::KEY_LEFTSHIFT]];
    if let Some(altgr) = active.alt_gr(active.layout) {
        levels.push(vec![altgr]);
        levels.push(vec![KeyCode::KEY_LEFTSHIFT, altgr]);
    }
    let state = active.state(active.layout, &[]);
    if let Some(&level5) = super::super::KEY_CAPABILITIES
        .iter()
        .find(|&&key| state.key_get_one_sym(xkb_keycode(key)) == xkb::Keysym::ISO_Level5_Shift)
    {
        levels.extend(levels.clone().into_iter().map(|mut modifiers| {
            modifiers.push(level5);
            modifiers
        }));
    }
    let mut candidates = Vec::new();
    let mut map = HashMap::new();
    for modifiers in levels {
        let mut state = xkb::State::new(&active.keymap);
        let lock = active.keymap.mod_get_index(xkb::MOD_NAME_CAPS);
        let locked = if caps && lock != xkb::MOD_INVALID {
            1 << lock
        } else {
            0
        };
        state.update_mask(0, 0, locked, 0, 0, active.layout);
        for &key in &modifiers {
            state.update_key(xkb_keycode(key), xkb::KeyDirection::Down);
        }
        for &key in TYPING_KEYS.iter().chain(super::super::KEY_CAPABILITIES) {
            let sym = state.key_get_one_sym(xkb_keycode(key));
            if candidates.iter().any(|(seen, _)| *seen == sym) {
                continue;
            }
            let stroke = Stroke {
                modifiers: modifiers.clone(),
                key,
            };
            if let Some(ch) =
                char::from_u32(xkb::keysym_to_utf32(sym)).filter(|ch| !ch.is_control())
            {
                map.entry(ch).or_insert_with(|| vec![stroke.clone()]);
            }
            candidates.push((sym, stroke));
        }
    }
    let mut compose = compose::State::new(table, compose::STATE_NO_FLAGS);
    add_composed(&candidates, &mut compose, &mut Vec::new(), &mut map);
    text.chars()
        .map(|ch| match ch {
            '\n' | '\r' => Some(vec![Stroke {
                modifiers: vec![],
                key: KeyCode::KEY_ENTER,
            }]),
            '\t' => Some(vec![Stroke {
                modifiers: vec![],
                key: KeyCode::KEY_TAB,
            }]),
            _ => map.get(&ch).cloned(),
        })
        .collect()
}

fn add_composed(
    candidates: &[(xkb::Keysym, Stroke)],
    compose: &mut compose::State,
    prefix: &mut Vec<usize>,
    map: &mut HashMap<char, Vec<Stroke>>,
) {
    for (index, (sym, _)) in candidates.iter().enumerate() {
        compose.reset();
        for &previous in prefix.iter() {
            compose.feed(candidates[previous].0);
        }
        // Modifier keysyms ignored by compose must not create recursive cycles.
        if compose.feed(*sym) == compose::FeedResult::Ignored {
            continue;
        }
        prefix.push(index);
        match compose.status() {
            compose::Status::Composed => {
                if let Some(output) = compose.utf8() {
                    let mut chars = output.chars();
                    if let Some(ch) = chars.next().filter(|_| chars.next().is_none()) {
                        map.entry(ch).or_insert_with(|| {
                            prefix.iter().map(|&i| candidates[i].1.clone()).collect()
                        });
                    }
                }
            }
            compose::Status::Composing => add_composed(candidates, compose, prefix, map),
            compose::Status::Nothing | compose::Status::Cancelled => {}
        }
        prefix.pop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typing(layout: &str, variant: &str, group: u32, caps: bool, text: &str) -> Vec<Vec<Stroke>> {
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let keymap = xkb::Keymap::new_from_names(
            &context,
            "evdev",
            "pc105",
            layout,
            variant,
            None,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
        .unwrap();
        let table = compose::Table::new_from_locale(&context, "C.UTF-8".as_ref(), 0).unwrap();
        plan(
            &ActiveKeymap {
                keymap,
                layout: group,
            },
            true,
            caps,
            &table,
            text,
        )
        .unwrap()
    }

    #[test]
    fn text_uses_the_active_groups_shift_altgr_and_dead_keys() {
        for (layout, variant, group, text, expected) in [
            (
                "us",
                "",
                0,
                "aA",
                vec![vec![(30, vec![])], vec![(30, vec![42])]],
            ),
            (
                "de",
                "",
                0,
                "z@",
                vec![vec![(21, vec![])], vec![(16, vec![100])]],
            ),
            (
                "fr",
                "",
                0,
                "a1",
                vec![vec![(16, vec![])], vec![(2, vec![42])]],
            ),
            ("us,fr", "", 1, "z", vec![vec![(17, vec![])]]),
            (
                "us",
                "intl",
                0,
                "ế",
                // XCompose accepts acute, circumflex, e for U+1EBF.
                vec![vec![(40, vec![]), (7, vec![42]), (18, vec![])]],
            ),
        ] {
            let actual: Vec<Vec<_>> = typing(layout, variant, group, false, text)
                .iter()
                .map(|sequence| {
                    sequence
                        .iter()
                        .map(|s| (s.key.0, s.modifiers.iter().map(|k| k.0).collect::<Vec<_>>()))
                        .collect()
                })
                .collect();
            assert_eq!(actual, expected, "{layout} {variant} {text}");
        }
    }

    #[test]
    fn caps_lock_inverts_letter_shift_without_changing_punctuation() {
        let result = typing("us", "", 0, true, "aA!");
        assert_eq!(result[0][0].modifiers, [KeyCode::KEY_LEFTSHIFT]);
        assert!(result[1][0].modifiers.is_empty());
        assert_eq!(result[2][0].modifiers, [KeyCode::KEY_LEFTSHIFT]);
        assert_eq!(result[2][0].key, KeyCode::KEY_1);
    }

    #[test]
    fn unknown_groups_must_agree_and_untypable_text_is_rejected_whole() {
        let context = xkb::Context::new(0);
        let active = ActiveKeymap {
            keymap: xkb::Keymap::new_from_names(&context, "evdev", "pc105", "us,fr", "", None, 0)
                .unwrap(),
            layout: 0,
        };
        let table = compose::Table::new_from_locale(&context, "C.UTF-8".as_ref(), 0).unwrap();
        let common = plan(&active, false, false, &table, "x\n\t").unwrap();
        assert_eq!(
            common
                .iter()
                .map(|sequence| sequence[0].key.0)
                .collect::<Vec<_>>(),
            [45, 28, 15]
        );
        let error = plan(&active, false, false, &table, "xz").unwrap_err();
        assert!(error.to_string().contains("layouts disagree"));
        for text in ["prefix中", "prefix😀"] {
            let error = plan(&active, true, false, &table, text).unwrap_err();
            assert!(error.to_string().contains("entire text rejected"));
        }
    }
}
