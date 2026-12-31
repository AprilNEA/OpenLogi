use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::FunctionKey;
use crate::binding::Action;

/// `Fn` is absent: firmware-internal, never reported on non-function-row keys,
/// and so unusable as a trigger (function-key-remapper spec, Appendix A).
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "four independent modifier flags, as the OS reports them"
)]
pub struct KeyModifiers {
    /// Shift held.
    pub shift: bool,
    /// Control held.
    pub control: bool,
    /// Option/Alt held.
    pub option: bool,
    /// Command held.
    pub command: bool,
}

impl KeyModifiers {
    /// True when no modifiers are held.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        !self.shift && !self.control && !self.option && !self.command
    }
}

/// Serializes as its string form (via `Display`) so it can be a TOML map key:
/// `[keyboard.bindings]` keys are `[mod+]+key`, e.g. `"f1"` or
/// `"shift+cmd+f5"`.
///
/// A trigger requires a [`FunctionKey`], so an arbitrary virtual keycode cannot
/// become a binding:
///
/// ```compile_fail
/// use openlogi_core::config::{KeyModifiers, KeyTrigger};
/// let trigger = KeyTrigger { key: 0x7a, modifiers: KeyModifiers::default() };
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct KeyTrigger {
    /// The programmable function-row key.
    pub key: FunctionKey,
    /// Modifier mask that must also be held.
    pub modifiers: KeyModifiers,
}

impl Ord for KeyTrigger {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // Persisted binding rows follow virtual keycodes, not function-row order.
        (self.key.keycode(), self.modifiers).cmp(&(other.key.keycode(), other.modifiers))
    }
}

impl PartialOrd for KeyTrigger {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl std::fmt::Display for KeyTrigger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let modifiers = &self.modifiers;
        let mut separator = "";
        for (enabled, name) in [
            (modifiers.shift, "shift"),
            (modifiers.control, "control"),
            (modifiers.option, "option"),
            (modifiers.command, "command"),
        ] {
            if enabled {
                write!(f, "{separator}{name}")?;
                separator = "+";
            }
        }
        write!(f, "{separator}{}", self.key.name())
    }
}

impl Serialize for KeyTrigger {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}
impl<'de> Deserialize<'de> for KeyTrigger {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

/// Error returned by [`KeyTrigger`]'s `FromStr` impl.
#[derive(Debug, Error)]
#[error("invalid key trigger: {0}")]
pub struct ParseTriggerError(pub String);

impl std::str::FromStr for KeyTrigger {
    type Err = ParseTriggerError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let mut mods = KeyModifiers::default();
        let parts: Vec<&str> = s.split('+').map(str::trim).collect();
        if parts.is_empty() || parts.iter().any(|p| p.is_empty()) {
            return Err(ParseTriggerError("empty segment".into()));
        }
        let (mod_parts, key_part) = parts.split_at(parts.len() - 1);
        for part in mod_parts {
            match part.to_ascii_lowercase().as_str() {
                "shift" => mods.shift = true,
                "control" | "ctrl" => mods.control = true,
                "option" | "alt" => mods.option = true,
                "command" | "cmd" => mods.command = true,
                other => return Err(ParseTriggerError(format!("unknown modifier '{other}'"))),
            }
        }
        let key = key_part[0].to_ascii_lowercase();
        let key = FunctionKey::from_name(&key)
            .ok_or_else(|| ParseTriggerError(format!("unknown key '{key}'")))?;
        Ok(KeyTrigger {
            key,
            modifiers: mods,
        })
    }
}

/// The top-level `[keyboard]` table. Bindings are keyed by [`KeyTrigger`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyboardConfig {
    /// Function-key trigger → action map for the remapper.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub bindings: BTreeMap<KeyTrigger, Action>,
}
