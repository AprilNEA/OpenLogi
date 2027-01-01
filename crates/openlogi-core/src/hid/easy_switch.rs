//! Easy-Switch host slots.

use std::fmt;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::error::WriteError;

/// A zero-based Easy-Switch slot, excluding the current-host sentinel `0xff`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "u8", into = "u8")]
pub struct HostSlot(u8);

impl HostSlot {
    /// Reject the protocol's current-host sentinel.
    #[must_use]
    pub const fn new(index: u8) -> Option<Self> {
        if index == u8::MAX {
            None
        } else {
            Some(Self(index))
        }
    }

    /// The zero-based index used on the wire and in configuration.
    #[must_use]
    pub const fn get(self) -> u8 {
        self.0
    }

    /// The one-based channel number printed on the device.
    #[must_use]
    pub const fn display_number(self) -> u8 {
        self.0 + 1
    }
}

/// The byte names the current host rather than an explicit slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("0xff names the current host, not an Easy-Switch slot")]
pub struct InvalidHostSlot;

impl TryFrom<u8> for HostSlot {
    type Error = InvalidHostSlot;

    fn try_from(index: u8) -> Result<Self, Self::Error> {
        Self::new(index).ok_or(InvalidHostSlot)
    }
}

impl From<HostSlot> for u8 {
    fn from(slot: HostSlot) -> Self {
        slot.get()
    }
}

impl fmt::Display for HostSlot {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.display_number().fmt(formatter)
    }
}

/// Logi Options+ 2.8 shows Bluetooth classic and Bluetooth Low Energy alike,
/// so they share one variant here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HostConnection {
    /// The device reports no bus for the slot.
    Unknown,
    /// A Unifying (eQuad) receiver.
    Unifying,
    /// A USB cable.
    Usb,
    /// Bluetooth, classic or Low Energy.
    Bluetooth,
    /// A Logi Bolt receiver.
    Bolt,
}

/// The values Logi Options+ 2.8 writes to and reads from `0x1815`. "No OS
/// recorded" is the absence of a [`HostOsInfo`], not a variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HostOsKind {
    /// Windows.
    Windows,
    /// Windows Embedded.
    WindowsEmbedded,
    /// Linux.
    Linux,
    /// ChromeOS.
    ChromeOs,
    /// Android.
    Android,
    /// macOS.
    MacOs,
    /// iOS or iPadOS.
    Ios,
    /// webOS.
    WebOs,
    /// Tizen.
    Tizen,
}

impl fmt::Display for HostOsKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Windows => "Windows",
            Self::WindowsEmbedded => "Windows Embedded",
            Self::Linux => "Linux",
            Self::ChromeOs => "ChromeOS",
            Self::Android => "Android",
            Self::MacOs => "macOS",
            Self::Ios => "iOS",
            Self::WebOs => "webOS",
            Self::Tizen => "Tizen",
        })
    }
}

/// The OS and version the computer on a slot recorded in the device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostOsInfo {
    /// The operating system.
    pub kind: HostOsKind,
    /// Major version.
    pub major: u8,
    /// Minor version.
    pub minor: u16,
    /// Patch version.
    pub patch: u16,
}

impl fmt::Display for HostOsInfo {
    /// As Logi Options+ shows it.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.major == 0 && self.minor == 0 {
            write!(f, "{}", self.kind)
        } else {
            write!(f, "{} {}.{}", self.kind, self.major, self.minor)
        }
    }
}

/// One Easy-Switch channel of a multi-host device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EasySwitchSlot {
    /// Zero-based slot index.
    pub index: HostSlot,
    /// Whether a computer is paired on the slot.
    pub paired: bool,
    /// How the slot reaches its computer.
    pub connection: HostConnection,
    /// `None` when the slot is empty, stores no name, or the device cannot
    /// report names.
    pub name: Option<String>,
    /// The longest name, in UTF-8 bytes, the device stores for the slot.
    pub name_max_len: u8,
    /// `None` when the slot is empty, records none, or the device cannot report
    /// it.
    pub os: Option<HostOsInfo>,
}

impl EasySwitchSlot {
    /// Validate an unmodified name against this slot's UTF-8 byte budget.
    pub fn validate_name(&self, name: &str) -> Result<(), WriteError> {
        if name.is_empty() || name.contains('\0') || name.len() > usize::from(self.name_max_len) {
            return Err(WriteError::HostNameRejected {
                max_len: self.name_max_len,
            });
        }
        Ok(())
    }
}

/// The Easy-Switch channels of a multi-host device, read from `0x1815`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EasySwitchHosts {
    /// The slot the device is talking to now, when it names one.
    pub current: Option<HostSlot>,
    /// Every slot, in index order.
    pub slots: Vec<EasySwitchSlot>,
    /// Whether the device lets software rename a slot's computer.
    pub can_rename: bool,
}

impl EasySwitchHosts {
    /// The slot at `index`, if the device has one.
    #[must_use]
    pub fn slot(&self, index: HostSlot) -> Option<&EasySwitchSlot> {
        self.slots.iter().find(|slot| slot.index == index)
    }

    /// The trimmed `name`, checked the way the device layer checks it.
    pub fn name_for<'a>(&self, index: HostSlot, name: &'a str) -> Result<&'a str, WriteError> {
        if !self.can_rename {
            return Err(WriteError::HostRenameUnsupported);
        }
        let slot = self
            .slot(index)
            .filter(|slot| slot.paired)
            .ok_or(WriteError::HostSlotEmpty { slot: index })?;
        let name = name.trim();
        slot.validate_name(name)?;
        Ok(name)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        EasySwitchHosts, EasySwitchSlot, HostConnection, HostOsInfo, HostOsKind, HostSlot,
        WriteError,
    };

    fn slot(index: u8, paired: bool) -> EasySwitchSlot {
        EasySwitchSlot {
            index: HostSlot::new(index).unwrap(),
            paired,
            connection: HostConnection::Bluetooth,
            name: paired.then(|| "Studio".to_owned()),
            name_max_len: 8,
            os: None,
        }
    }

    fn hosts(can_rename: bool) -> EasySwitchHosts {
        EasySwitchHosts {
            current: HostSlot::new(0),
            slots: vec![slot(0, true), slot(1, false)],
            can_rename,
        }
    }

    #[test]
    fn host_slots_exclude_the_sentinel_and_keep_zero_based_toml() {
        #[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
        struct Value {
            slot: HostSlot,
        }

        for index in [0, 1, 2, 253, 254] {
            let slot = HostSlot::try_from(index).unwrap();
            assert_eq!(slot.get(), index);
            assert_eq!(u16::from(slot.display_number()), u16::from(index) + 1);
            let text = format!("slot = {index}\n");
            assert_eq!(toml::from_str::<Value>(&text).unwrap(), Value { slot });
            assert_eq!(toml::to_string(&Value { slot }).unwrap(), text);
        }
        assert_eq!(HostSlot::new(255), None);
        HostSlot::try_from(255).expect_err("the current-host sentinel is not an explicit slot");
        toml::from_str::<Value>("slot = 255").expect_err("TOML must enforce the same invariant");
    }

    #[test]
    fn a_name_is_trimmed_and_must_fit_the_slot() {
        let hosts = hosts(true);
        assert_eq!(
            hosts.name_for(HostSlot::new(0).unwrap(), "  Laptop \n"),
            Ok("Laptop")
        );
        assert_eq!(
            hosts.name_for(HostSlot::new(0).unwrap(), "12345678"),
            Ok("12345678")
        );
        for rejected in ["", "   ", "123456789", "a\0b"] {
            assert_eq!(
                hosts.name_for(HostSlot::new(0).unwrap(), rejected),
                Err(WriteError::HostNameRejected { max_len: 8 }),
                "{rejected:?}"
            );
        }
        // Eight bytes, not eight characters: "ü" is two bytes in UTF-8.
        assert_eq!(
            hosts.name_for(HostSlot::new(0).unwrap(), "üüüüü"),
            Err(WriteError::HostNameRejected { max_len: 8 })
        );
    }

    #[test]
    fn only_a_paired_slot_of_a_renaming_device_takes_a_name() {
        assert_eq!(
            hosts(false).name_for(HostSlot::new(0).unwrap(), "Laptop"),
            Err(WriteError::HostRenameUnsupported)
        );
        assert_eq!(
            hosts(true).name_for(HostSlot::new(1).unwrap(), "Laptop"),
            Err(WriteError::HostSlotEmpty {
                slot: HostSlot::new(1).unwrap()
            })
        );
        assert_eq!(
            hosts(true).name_for(HostSlot::new(2).unwrap(), "Laptop"),
            Err(WriteError::HostSlotEmpty {
                slot: HostSlot::new(2).unwrap()
            })
        );
    }

    #[test]
    fn an_os_shows_major_and_minor_unless_both_are_zero() {
        let os = |major, minor| HostOsInfo {
            kind: HostOsKind::MacOs,
            major,
            minor,
            patch: 3,
        };
        assert_eq!(os(15, 2).to_string(), "macOS 15.2");
        assert_eq!(os(10, 0).to_string(), "macOS 10.0");
        assert_eq!(os(0, 0).to_string(), "macOS");
    }
}
