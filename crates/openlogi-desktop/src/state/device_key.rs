use std::borrow::Borrow;

/// Only ever made from a config key by
/// [`DeviceRecord::device_key`](super::devices::DeviceRecord::device_key), so a
/// plain `String` computed for some unrelated purpose (a display name, a model
/// key, an inventory key, a capture id) can't be passed to a per-device map by
/// accident.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, derive_more::Display)]
pub(crate) struct DeviceKey(String);

impl DeviceKey {
    pub(super) fn of_record(config_key: &str) -> Self {
        Self(config_key.to_owned())
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

/// Most reads have a borrowed config key on hand already and have no reason to
/// allocate a throwaway `DeviceKey` just to look something up.
impl Borrow<str> for DeviceKey {
    fn borrow(&self) -> &str {
        &self.0
    }
}

/// Tests name devices that no record stands for.
#[cfg(test)]
impl From<&str> for DeviceKey {
    fn from(key: &str) -> Self {
        Self(key.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::DeviceKey;
    use std::collections::BTreeMap;

    #[test]
    fn borrowed_str_lookup_finds_an_owned_key() {
        let mut map = BTreeMap::new();
        map.insert(DeviceKey::from("2b034"), 7);
        assert_eq!(map.get("2b034"), Some(&7));
        assert_eq!(map.get("missing"), None);
    }

    #[test]
    fn equality_and_ordering_are_value_based() {
        let (a, again) = (DeviceKey::from("a"), DeviceKey::from("a"));
        assert_eq!(a, again);
        assert_ne!(DeviceKey::from("a"), DeviceKey::from("b"));
        assert!(DeviceKey::from("a") < DeviceKey::from("b"));
    }
}
