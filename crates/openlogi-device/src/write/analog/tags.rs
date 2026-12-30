//! Reverse-engineered G HUB 39.1.2 tag bodies. ControlList slots and USB
//! keyboard usages are separate namespaces, even for the same key.
use super::Key;
use openlogi_core::{
    binding::KeyCombo,
    config::analog::{ActionMode, AnalogSettings, Distance, PriorityMode},
};
use std::collections::{BTreeMap, BTreeSet};

fn slot(keys: &[Key], spec: &str) -> Result<u8, String> {
    let name = spec.to_ascii_uppercase();
    let cid = name
        .strip_prefix("CID:")
        .and_then(|s| s.parse::<u16>().ok());
    keys.iter()
        .find(|k| {
            k.name.eq_ignore_ascii_case(&name)
                || Some(k.cid) == cid
                || (name == "ESC" && k.name == "G_LOGO")
                || (name == "MUTE" && k.name == "DIAL_RIGHT")
        })
        .map(|k| k.index)
        .ok_or_else(|| format!("unknown analog key {spec}"))
}

fn values<const MAX: u8>(
    keys: &[Key],
    global: Option<Distance<MAX>>,
    individual: &BTreeMap<String, Distance<MAX>>,
) -> Result<BTreeMap<u8, u8>, String> {
    let mut result = BTreeMap::new();
    for (name, value) in individual {
        if result.insert(slot(keys, name)?, value.tenths()).is_some() {
            return Err(format!("duplicate analog key {name}"));
        }
    }
    if let Some(default) = global {
        for key in keys {
            result.entry(key.index).or_insert_with(|| default.tenths());
        }
    }
    Ok(result)
}

fn header(count: usize) -> Result<Vec<u8>, String> {
    Ok(u16::try_from(count)
        .map_err(|_| "too many analog entries")?
        .to_be_bytes()
        .to_vec())
}

fn distances(entries: &BTreeMap<u8, u8>) -> Result<Vec<u8>, String> {
    let mut data = header(entries.len())?;
    for (&index, &value) in entries {
        data.extend([index, value]);
    }
    Ok(data)
}

fn usage(key: &str) -> Result<u8, String> {
    let code = match key {
        "CTRL_LEFT" => 0xe0,
        "SHIFT_LEFT" => 0xe1,
        "ALT_LEFT" => 0xe2,
        "GUI_WIN_LEFT" => 0xe3,
        "CTRL_RIGHT" => 0xe4,
        "SHIFT_RIGHT" => 0xe5,
        "ALT_RIGHT" => 0xe6,
        "GUI_WIN_RIGHT" => 0xe7,
        "CAPS_LOCK" => 0x39,
        "NON_US_BACKSLASH" => 0x64,
        "#" => 0x32,
        "GRAVE_ACCENT" => 0x35,
        "SCROLL_LOCK" => 0x47,
        "PAUSE" => 0x48,
        "MENU" => 0x65,
        _ => key
            .replace('_', "")
            .parse::<KeyCombo>()
            .ok()
            .filter(|c| c.modifiers().is_empty())
            .ok_or_else(|| format!("unsupported multi-action key {key}"))?
            .key()
            .code(),
    };
    Ok(code)
}

fn action(data: &mut Vec<u8>, spec: &str, events: [u8; 2]) -> Result<(), String> {
    let upper = spec.to_ascii_uppercase();
    let (modifier, key) = match upper.split_once('+') {
        None => (None, Some(usage(&upper)?)),
        Some((modifier, key)) => {
            if !matches!(modifier, "CTRL_LEFT" | "SHIFT_LEFT" | "ALT_LEFT") {
                return Err(format!("unsupported multi-action modifier {modifier}"));
            }
            (
                Some(usage(modifier)?),
                if key.is_empty() {
                    None
                } else {
                    let code = usage(key)?;
                    if (0xe0..=0xe7).contains(&code) {
                        return Err("only one modifier per multi-action is supported".into());
                    }
                    Some(code)
                },
            )
        }
    };
    for code in [modifier, key] {
        if let Some(code) = code {
            data.extend([0x80, 2, 0, code, events[0], events[1]]);
        } else {
            data.extend([0x90, 0, 0, 0, 0, 0]);
        }
    }
    Ok(())
}

pub(super) fn encode(
    keys: &[Key],
    settings: &AnalogSettings,
    max: u16,
) -> Result<[(u8, Vec<u8>); 4], String> {
    // Avoid a partial all-keys upload on an incomplete or misaddressed walk.
    if keys.is_empty() || keys.iter().map(|k| k.cid).collect::<BTreeSet<_>>().len() != keys.len() {
        return Err("expected a nonempty ControlList with distinct CIDs".into());
    }
    let act = values(keys, Some(settings.global_actuation), &settings.actuation)?;
    let rt = values(keys, settings.global_rt_distance, &settings.rt_distance)?;
    if act.values().chain(rt.values()).any(|&v| u16::from(v) > max) {
        return Err("distance exceeds device travel".into());
    }
    let mut priority = header(settings.key_priority.len())?;
    let mut paired = BTreeSet::new();
    for pair in &settings.key_priority {
        let a = slot(keys, &pair.keys[0])?;
        let b = slot(keys, &pair.keys[1])?;
        if a == b {
            return Err("priority pair needs two distinct keys".into());
        }
        paired.extend([a, b]);
        let mode = match pair.mode {
            PriorityMode::Distance => 0,
            PriorityMode::Last => 1,
            PriorityMode::First => 2,
            PriorityMode::Second => 3,
            PriorityMode::Neutral => 4,
        };
        priority.extend([a, b, mode, u8::from(pair.fully_pressed)]);
    }
    if settings.multi_action.len() > 50 {
        return Err("at most 50 multi-action keys".into());
    }
    let mut multi = header(settings.multi_action.len())?;
    let mut triggers = BTreeSet::new();
    for entry in &settings.multi_action {
        let index = slot(keys, &entry.key)?;
        if paired.contains(&index) {
            return Err(format!(
                "{} is in a priority pair and would ignore its multi-action",
                entry.key
            ));
        }
        if !triggers.insert(index) {
            return Err(format!("duplicate multi-action on {}", entry.key));
        }
        let p2 = entry.p2.tenths();
        if p2 < act[&index] + 2 || u16::from(p2) > max {
            return Err(format!(
                "{} needs P2 at least 0.2 mm deeper than P1 and within travel",
                entry.key
            ));
        }
        multi.extend([index, p2, if entry.second.is_some() { 4 } else { 2 }]);
        let first = match entry.mode {
            ActionMode::Combined => [0x12, 0x31],
            ActionMode::Alternate => [0x32, 0x32],
        };
        action(&mut multi, &entry.first, first)?;
        if let Some(second) = &entry.second {
            action(&mut multi, second, [0x20, 3])?;
        }
    }
    Ok([
        (0, distances(&act)?),
        (1, distances(&rt)?),
        (2, multi),
        (3, priority),
    ])
}
