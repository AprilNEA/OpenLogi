//! Releases everything at the end, so a wedged run cannot leave the mouse
//! captured. Scroll in both phases: the direction must flip at the marker, and
//! horizontal (thumb-wheel) scrolling must be untouched in either.
//!
//! Two phases rather than one because a single window cannot tell an applied
//! inversion from a desktop that was already scrolling that way.
//!
//! ```sh
//! cargo run --example invert_scroll -p openlogi-hook -- 20
//! ```
//!
//! Linux permissions are the same as `print_events`: read access to
//! `/dev/input/eventN` and read/write access to `/dev/uinput`.

#[cfg(any(target_os = "linux", target_os = "macos"))]
use openlogi_device_registry::UsbId;

// Gated on `main` rather than the crate, so `cargo build --all-targets` still
// finds a `main` on the platforms that cannot run this (E0601).
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn main() {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use openlogi_hook::{EventDisposition, Hook, HookEvent, MouseEvent, ScrollInversion};

    let seconds: u64 = std::env::args()
        .nth(1)
        .and_then(|a| a.parse().ok())
        .unwrap_or(20);

    if !openlogi_hook::SOFTWARE_SCROLL_INVERSION {
        println!("software scroll inversion is not available on this platform");
        return;
    }

    // Every source seen scrolling in phase A is reversed in phase B.
    let seen = Arc::new(Mutex::new(ScrollInversion::default()));
    let recorder = Arc::clone(&seen);
    let hook = match Hook::start(move |event| {
        if let HookEvent::Mouse(MouseEvent::Scroll {
            delta,
            from_trackpad,
            device,
        }) = &event
        {
            println!(
                "scroll {delta:?} trackpad={from_trackpad} device={:?}",
                device.as_ref().and_then(|d| d.product_name.as_deref())
            );
            let ids = device.as_ref().and_then(|d| {
                Some(UsbId {
                    vendor: u16::try_from(d.vendor_id?).ok()?,
                    product: u16::try_from(d.product_id?).ok()?,
                })
            });
            if let (Some(usb), Ok(mut seen)) = (ids, recorder.try_lock()) {
                seen.insert(usb);
            }
        }
        EventDisposition::PassThrough
    }) {
        Ok(hook) => hook,
        Err(e) => {
            eprintln!("could not start the hook: {e}");
            return;
        }
    };

    openlogi_hook::set_scroll_inversion(ScrollInversion::default());
    println!("=== PHASE A ({seconds}s): inversion OFF — scroll and note the direction");
    std::thread::sleep(Duration::from_secs(seconds));

    let sources = seen.lock().map_or_default(|seen| seen.clone());
    openlogi_hook::set_scroll_inversion(sources);
    println!("=== PHASE B ({seconds}s): inversion ON — scroll again; it must be the opposite");
    std::thread::sleep(Duration::from_secs(seconds));

    openlogi_hook::set_scroll_inversion(ScrollInversion::default());
    println!("=== done — releasing the grab");
    hook.stop();
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn main() {
    println!("software scroll inversion is not available on this platform");
}
