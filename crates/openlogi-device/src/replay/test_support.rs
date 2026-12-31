//! Builders for synthetic replay nodes, channels, and exact wire exchanges.

use openlogi_device_registry::{HidUsage, UsbId};
use openlogi_fixture::{
    CassetteExchange, FIXTURE_SCHEMA_VERSION, HidCassette, ReportSupport, RequestMatch,
};

use super::{ChannelConnection, ReplayChannel};
use crate::{NodeId, NodeInfo};

/// A Logitech HID++ node with a caller-selected identity and product.
#[must_use]
pub fn node_info(id: NodeId, product_id: u16, name: &str) -> NodeInfo {
    NodeInfo {
        id,
        usb: UsbId::logitech(product_id),
        usage: HidUsage {
            page: 0xff00,
            id: 0x0002,
        },
        name: name.to_string(),
        manufacturer: Some("Logitech".to_string()),
        serial_number: None,
    }
}

/// A connected channel that accepts short and long HID++ reports.
#[must_use]
pub fn replay_channel(id: &str) -> ReplayChannel {
    ReplayChannel {
        id: id.to_string(),
        connection: ChannelConnection::Connected,
        report_support: ReportSupport::ShortAndLong,
    }
}

/// A current-schema cassette with short and long report support.
#[must_use]
pub fn cassette(name: &str, channel: &str, exchanges: Vec<CassetteExchange>) -> HidCassette {
    HidCassette {
        schema_version: FIXTURE_SCHEMA_VERSION,
        name: name.to_string(),
        channel: channel.to_string(),
        report_support: ReportSupport::ShortAndLong,
        exchanges,
    }
}

/// A required exchange whose complete request bytes must match.
#[must_use]
pub fn exact(request: Vec<u8>, response: Option<Vec<u8>>) -> CassetteExchange {
    CassetteExchange {
        request_match: RequestMatch::Exact,
        request,
        response,
        required: true,
    }
}

/// A required exact exchange that echoes the request as its reply.
#[must_use]
pub fn exact_echo(report: Vec<u8>) -> CassetteExchange {
    exact(report.clone(), Some(report))
}

/// A required HID++ 2.0 exchange that ignores only the software-ID nibble.
#[must_use]
pub fn h20(request: Vec<u8>, response: Vec<u8>) -> CassetteExchange {
    CassetteExchange {
        request_match: RequestMatch::Hidpp20,
        request,
        response: Some(response),
        required: true,
    }
}

/// A short report with an already-encoded function/software-ID byte.
#[must_use]
pub fn short(device: u8, feature: u8, function_byte: u8, payload: [u8; 3]) -> Vec<u8> {
    vec![
        0x10,
        device,
        feature,
        function_byte,
        payload[0],
        payload[1],
        payload[2],
    ]
}

/// A long report with an already-encoded function/software-ID byte.
#[must_use]
pub fn long(device: u8, feature: u8, function_byte: u8, payload: [u8; 16]) -> Vec<u8> {
    let mut report = vec![0x11, device, feature, function_byte];
    report.extend_from_slice(&payload);
    report
}

/// A short HID++ 2.0 report with a function number and software ID zero.
#[must_use]
pub fn hidpp20_short(device: u8, feature: u8, function: u8, payload: [u8; 3]) -> Vec<u8> {
    short(device, feature, function << 4, payload)
}

/// A long HID++ 2.0 report with a function number and software ID zero.
#[must_use]
pub fn hidpp20_long(device: u8, feature: u8, function: u8, payload: [u8; 16]) -> Vec<u8> {
    long(device, feature, function << 4, payload)
}
