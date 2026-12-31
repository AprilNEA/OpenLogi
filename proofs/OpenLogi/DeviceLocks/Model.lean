module

/-!
# Device access locks: model

The locks that a device read or write waits for, and the order in which it waits.

Rust sources, in `crates/openlogi-agent-core/src/`:

* `receiver_access.rs`: `ReceiverAccess`, the shared and exclusive device leases.
* `hardware/write_order.rs`: `WriteOrder`, one queue per setting and device.
* `hardware.rs`: `TransportTurns`, and the read and write paths that take the locks.
* `hardware/disable_keys.rs`: the Disable Keys path.

A setting uses exactly one of three acquisition orders:

* newest request wins (Fn lock, report rate): lease, setting turn, transport turn;
* strict request order (backlight, host name): queue slot, lease, transport turn;
* Disable Keys: queue slot, setting turn, lease, transport turn.

The model leaves out what the holder of an exclusive lease does while it holds the lease.
-/
