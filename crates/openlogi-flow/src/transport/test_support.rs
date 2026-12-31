use std::net::{Ipv4Addr, SocketAddr};

use quinn::{Connection, Endpoint};

use super::{EndpointLimits, MachineIdentity, PeerTrust, quic_configs};
use crate::generated as proto;

pub(crate) fn localhost() -> SocketAddr {
    SocketAddr::from((Ipv4Addr::LOCALHOST, 0))
}

/// The endpoint fills the nonce.
pub(crate) fn hello(identity: &MachineIdentity) -> proto::Hello {
    proto::Hello {
        proto_min: 1,
        proto_max: 1,
        public_key: identity.public_key().as_bytes().to_vec(),
        machine_name: "transport-test".to_owned(),
        app_version: "test".to_owned(),
        ..Default::default()
    }
}

pub(crate) struct StalledDial {
    _endpoint: Endpoint,
    _connection: Connection,
}

/// Never opens the control stream.
pub(crate) async fn stalled_dial(
    identity: &MachineIdentity,
    trust: PeerTrust,
    address: SocketAddr,
) -> StalledDial {
    let (_, client_config) = quic_configs(identity, trust, &EndpointLimits::default()).unwrap();
    let endpoint = Endpoint::client(localhost()).unwrap();
    let connection = endpoint
        .connect_with(client_config, address, "openlogi-flow")
        .unwrap()
        .await
        .unwrap();
    StalledDial {
        _endpoint: endpoint,
        _connection: connection,
    }
}
