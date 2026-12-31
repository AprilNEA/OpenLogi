# Pair a wireless device

Open **Add Device**, put your device in pairing mode, and choose the receiver
you want to use. Use a Bolt receiver for a Bolt device and a Unifying receiver
for a Unifying device. OpenLogi shows the receiver name and the last four
characters of its identifier so you can distinguish connected receivers.

![Add Device with two synthetic receivers](images/pairing-receiver-selection.png)

For Bolt, select the discovered device and follow the authentication instructions.
Unifying waits for a compatible device to connect after you choose the receiver.

The receiver sets two time limits by itself. It searches for 30 seconds: pick
your device before that ends. Once a passkey is shown, it waits 30 seconds for
you to enter it. Add Device counts both down, and when a session fails as one
of them ends it says so under the receiver's error. **Try again** starts a new
30 seconds.

The countdown starts when Add Device first sees the step, so it can be a moment
off the receiver's own clock, and by more if OpenLogi reconnects to a pairing
that is already under way. Both limits were measured on a Bolt receiver with a
keyboard passkey; the same 30 seconds is assumed for click passkeys and for
Unifying receivers.

**Try again** uses the same receiver, including after closing and reopening Add
Device. If it was unplugged, reconnect it or choose **Change receiver**. The
receiver list becomes available after the previous session finishes cancelling.
OpenLogi never redirects a retry to another connected receiver. If a receiver
cannot be identified yet, OpenLogi automatically retries the identity read and
enables its row when identification succeeds. Reconnect it if the problem persists.

Bluetooth pairing is managed by the operating system, outside this receiver flow.
