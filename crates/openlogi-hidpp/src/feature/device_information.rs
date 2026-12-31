//! Implements the `DeviceInformation` feature (ID `0x0003`) that provides some
//! general information about the device.

#[cfg(test)]
mod tests;

use num_enum::{FromPrimitive, IntoPrimitive};
use openlogi_hidpp_derive::Feature;

use crate::{feature::FeatureEndpoint, nibble::U4, protocol::v20::Hidpp20Error};

/// `None` when either nibble is outside `0..=9`, which means the device sent
/// something that is not BCD at all.
fn packed_bcd_u8(bcd: u8) -> Option<u8> {
    let digit_0 = U4::from_hi(bcd).to_lo();
    let digit_1 = U4::from_lo(bcd).to_lo();
    (digit_0 <= 9 && digit_1 <= 9).then_some(digit_0 * 10 + digit_1)
}

fn packed_bcd_u16(bcd: u16) -> Option<u16> {
    let high = u16::from(packed_bcd_u8((bcd >> 8) as u8)?);
    let low = u16::from(packed_bcd_u8((bcd & 0xff) as u8)?);
    Some(high * 100 + low)
}

const FOUR_DIGIT_MAX: u16 = 9999;

/// The spec sends packed BCD, but some firmware sends the number in binary: a
/// G502 LIGHTSPEED's Softdevice reports build `0x00a9`. Logi Options+ accepts
/// both. Its `Feature0003FirmwareInfo::convertToBCDIfNeeded` keeps a field
/// whose four nibbles are all decimal digits, and otherwise reads the field as
/// a binary number capped at 9999. This does the same, so a binary build of
/// `0x00a9` decodes as 169 instead of failing the whole entity.
fn four_digit_field(field: u16) -> u16 {
    packed_bcd_u16(field).unwrap_or_else(|| field.min(FOUR_DIGIT_MAX))
}

/// Implements the `DeviceInformation` / `0x0003` feature.
#[derive(Clone, Feature)]
#[creatable(id = 0x0003, version = 0)]
pub struct DeviceInformationFeature {
    endpoint: FeatureEndpoint,
}

impl DeviceInformationFeature {
    /// Retrieves general information about the device and its capabilities.
    pub async fn get_device_info(&self) -> Result<DeviceInformation, Hidpp20Error> {
        let payload = self.endpoint.call(0, [0; 3]).await?.extend_payload();

        Ok(DeviceInformation {
            entity_count: payload[0],
            unit_id: [payload[1], payload[2], payload[3], payload[4]],
            transport: DeviceTransport::from_bits_retain(payload[6]),
            model_id: [
                u16::from_be_bytes([payload[7], payload[8]]),
                u16::from_be_bytes([payload[9], payload[10]]),
                u16::from_be_bytes([payload[11], payload[12]]),
            ],
            extended_model_id: payload[13],
            capabilities: DeviceInformationCapabilities::from(payload[14]),
        })
    }

    /// `entity_index` is bound by [`DeviceInformation::entity_count`].
    pub async fn get_fw_info(
        &self,
        entity_index: u8,
    ) -> Result<DeviceEntityFirmwareInfo, Hidpp20Error> {
        let payload = self
            .endpoint
            .call(1, [entity_index, 0x00, 0x00])
            .await?
            .extend_payload();
        DeviceEntityFirmwareInfo::from_payload(&payload)
    }

    /// This function was added in feature version 4 and will likely result in
    /// an [`v20::ErrorType::InvalidFunctionId`](crate::protocol::v20::ErrorType::InvalidFunctionId)
    /// error for older versions, so
    /// [`DeviceInformationCapabilities::serial_number`] should be verified
    /// before calling.
    pub async fn get_serial_number(&self) -> Result<String, Hidpp20Error> {
        let payload = self.endpoint.call(2, [0; 3]).await?.extend_payload();

        String::from_utf8(payload[..12].to_vec()).map_err(|_| Hidpp20Error::UnsupportedResponse)
    }
}

/// Device information from [`DeviceInformationFeature::get_device_info`].
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub struct DeviceInformation {
    /// Number of entities [`DeviceInformationFeature::get_fw_info`] can describe.
    pub entity_count: u8,

    /// A 4-byte random value serving as a unique identifier (among all devices
    /// with the same [`Self::model_id`]) for the unit.
    ///
    /// This field was added in feature version 1 and will always be `0` for
    /// older versions.
    pub unit_id: [u8; 4],

    /// This field was added in feature version 1 and will always be `0` for
    /// older versions.
    pub transport: DeviceTransport,

    /// The application PIDs of the different transport protocols supported by
    /// the device, as stated in [`Self::transport`]: one 16-bit PID each,
    /// limiting the total amount of supported transport protocols to three.
    ///
    /// This field was added in feature version 1 and will always be `0` for
    /// older versions.
    pub model_id: [u16; 3],

    /// An 8-bit value representing an additional configurable attribute for a
    /// given [`Self::model_id`], set on the production line. This could be the
    /// color of the device.
    ///
    /// This field was added in feature version 2 and will always be `0` for
    /// older versions.
    pub extended_model_id: u8,

    /// This field was added in feature version 4 together with the serial
    /// number retrieval function. All capabilities will be flagged as
    /// unsupported for older versions.
    pub capabilities: DeviceInformationCapabilities,
}

bitflags::bitflags! {
    /// One given device can only support up to three transport protocols at a
    /// time.
    #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
    #[cfg_attr(feature = "serde", derive(serde::Serialize))]
    pub struct DeviceTransport: u8 {
        /// The device supports USB.
        const USB = 1 << 3;

        /// The device supports eQuad, the protocol used by the Unifying
        /// Receiver.
        const E_QUAD = 1 << 2;

        /// The device supports Bluetooth Low Energy as used by the Bolt
        /// Receiver.
        const BTLE = 1 << 1;

        /// The device supports Bluetooth.
        const BLUETOOTH = 1 << 0;
    }
}

/// Which additional capabilities this feature supports.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[non_exhaustive]
pub struct DeviceInformationCapabilities {
    /// This field was added in feature version 4 and will always be `false` for
    /// older versions.
    pub serial_number: bool,
}

impl From<u8> for DeviceInformationCapabilities {
    fn from(value: u8) -> Self {
        Self {
            serial_number: value & 1 != 0,
        }
    }
}

/// Firmware of one entity, from [`DeviceInformationFeature::get_fw_info`].
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[non_exhaustive]
pub struct DeviceEntityFirmwareInfo {
    /// The type of the described entity.
    pub entity_type: DeviceEntityType,

    /// A 3-letter prefix for the firmware name.
    pub firmware_prefix: String,

    /// The high two digits of the four-digit version field. The protocol sends
    /// packed BCD, which this implementation decodes. A field that is not BCD
    /// is read as binary instead, capped at 9999, as Logi Options+ does.
    pub firmware_number: u8,

    /// The low two digits of the field [`Self::firmware_number`] comes from.
    pub revision: u8,

    /// The firmware build, decoded like [`Self::firmware_number`].
    pub build: u16,

    /// Exactly one entity will be active at any given time.
    pub active: bool,

    /// Bytes 9 to 15 of the reply, exactly as the device sent them.
    ///
    /// Logitech's 2012 HID++ 2.0 draft calls this region
    /// `transportLayer_Specific_info`, and Logi Options+ 2.8 keeps it as one
    /// raw seven-byte value. Its meaning depends on the entity and the link,
    /// so this field does not interpret it. [`Self::transport_pid`] reads a
    /// PID out of it only where the evidence supports one.
    pub transport_specific_info: [u8; 7],
}

impl DeviceEntityFirmwareInfo {
    /// Logitech's `0x0003` version 1 document names bytes 9 and 10 `trPid`,
    /// big-endian: the USB PID over USB, the Bluetooth PID over Bluetooth,
    /// the eQuad ID over eQuad. That document defines only entity types 0 to
    /// 2, and a wired G502 LIGHTSPEED shows the field is not universal: its
    /// running main application reports its USB PID there, but its dormant
    /// bootloader reports a different one. So only the active
    /// [`DeviceEntityType::MainApplication`] entity yields a PID.
    #[must_use]
    pub fn transport_pid(&self) -> Option<u16> {
        let [high, low, ..] = self.transport_specific_info;
        (self.active && self.entity_type == DeviceEntityType::MainApplication)
            .then_some(u16::from_be_bytes([high, low]))
    }

    fn from_payload(payload: &[u8; 16]) -> Result<Self, Hidpp20Error> {
        // The version is one four-digit field, as Options+ reads it: number
        // and revision are its high and low two digits. A binary version is
        // split the same way, so `0x010a` (266) reads as 02.66.
        let version = four_digit_field(u16::from_be_bytes([payload[4], payload[5]]));
        let firmware_number =
            u8::try_from(version / 100).map_err(|_| Hidpp20Error::UnsupportedResponse)?;
        let revision =
            u8::try_from(version % 100).map_err(|_| Hidpp20Error::UnsupportedResponse)?;
        Ok(Self {
            entity_type: DeviceEntityType::from(payload[0]),
            firmware_prefix: String::from_utf8(payload[1..=3].to_vec())
                .map_err(|_| Hidpp20Error::UnsupportedResponse)?,
            firmware_number,
            revision,
            build: four_digit_field(u16::from_be_bytes([payload[6], payload[7]])),
            active: payload[8] & 1 != 0,
            transport_specific_info: [
                payload[9],
                payload[10],
                payload[11],
                payload[12],
                payload[13],
                payload[14],
                payload[15],
            ],
        })
    }
}

/// Logitech's 2012 HID++ 2.0 draft defines 0 to 2 and groups 3 to 15 as
/// "other". This crate names the types it knows; any other value decodes as
/// [`Self::Other`] instead of failing the whole entity.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, IntoPrimitive, FromPrimitive)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[non_exhaustive]
#[repr(u8)]
pub enum DeviceEntityType {
    /// Main application firmware entity.
    MainApplication = 0,
    /// Bootloader firmware entity.
    Bootloader = 1,
    /// Hardware entity.
    Hardware = 2,
    /// Touchpad firmware/entity.
    Touchpad = 3,
    /// Optical sensor entity.
    OpticalSensor = 4,
    /// Bluetooth SoftDevice entity.
    Softdevice = 5,
    /// RF companion MCU entity.
    RfCompanionMcu = 6,
    /// Factory application firmware entity.
    FactoryApplication = 7,
    /// RGB custom effect entity.
    RgbCustomEffect = 8,
    /// Motor drive entity.
    MotorDrive = 9,
    /// An entity type without a name here, holding the type byte as reported.
    #[num_enum(catch_all)]
    Other(u8),
}
