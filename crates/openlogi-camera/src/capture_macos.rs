//! AVFoundation camera capture: a one-shot snapshot and a live frame stream.
//!
//! Both open an `AVCaptureSession` on the chosen camera and read BGRA frames
//! through an `AVCaptureVideoDataOutput` delegate. Frames are kept in gpui's
//! native **BGRA** order so the preview uploads them with no channel swap; the
//! snapshot path swaps to RGBA once when it encodes the PNG. Capturing (unlike
//! enumeration) needs Camera permission *and* an app bundle carrying
//! `NSCameraUsageDescription`; from an unbundled binary macOS denies access,
//! which surfaces as [`CaptureError::AccessDenied`].
//!
//! A preview streams at the [`StreamMode`] it is handed, when the camera lists
//! any (see [`stream_modes`]): the format and frame duration are set on the
//! device itself, and the preview keeps the device's configuration lock until
//! it ends. That lock is what makes the mode real: a session that does not
//! hold it resets the device to its preset's format at `startRunning` (1080p
//! at 24 fps by default), whatever was set before. The mode belongs to the
//! preview alone. The device object is shared by every process and keeps the
//! last format anyone set, but an application that opens the camera sets its
//! own, so nothing here is a setting for other applications to inherit.
//!
//! The bindings are `objc2-av-foundation`, `objc2-core-media` and
//! `objc2-core-video`, with **`Retained<T>` for every retained object**
//! (session / output / delegate), so ownership is leak-proof by construction
//! rather than hand-balanced `retain`/`release`. The frame
//! delegate is an `NSObject` subclass declared with [`define_class!`] (the same
//! macro the agent's tray target uses); its one ivar is the owning session's
//! [`FrameSink`], and it is driven on a background dispatch queue, so it
//! inherits `NSObject`'s any-thread kind and needs no main-thread affinity (no
//! `MainThreadMarker`) — AVFoundation's session start/stop and its
//! sample-buffer callback are all off-main.

#![expect(
    unsafe_code,
    reason = "AVFoundation / CoreMedia / CoreVideo capture FFI"
)]
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchQueueAttr};
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyObject, Bool, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AnyThread, DefinedClass, define_class, msg_send};
use objc2_av_foundation::{
    AVAuthorizationStatus, AVCaptureConnection, AVCaptureDevice, AVCaptureDeviceInput,
    AVCaptureOutput, AVCaptureSession, AVCaptureSessionPreset1280x720, AVCaptureVideoDataOutput,
    AVCaptureVideoDataOutputSampleBufferDelegate,
};
use objc2_core_foundation::{CFRunLoop, kCFRunLoopDefaultMode};
use objc2_core_media::{CMSampleBuffer, CMTime};
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow,
    CVPixelBufferGetHeight, CVPixelBufferGetWidth, CVPixelBufferLockBaseAddress,
    CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress, kCVPixelBufferPixelFormatTypeKey,
    kCVPixelFormatType_32BGRA, kCVReturnSuccess,
};
use objc2_foundation::{NSDictionary, NSNumber, NSString};

pub use crate::capture_types::{CaptureError, Frame};
use crate::macos::formats::{self, FrameTiming, Selection};
use crate::macos::video_media_type;
use crate::{StreamMode, StreamModes};

/// One session's frame plumbing: the delegate writes, the owning [`Session`] /
/// [`CameraStream`] reads. Owned per session — the Windows and Linux backends
/// already model this per stream — so which session a frame belongs to is
/// carried by ownership: two live sessions (a preview plus a snapshot, or an
/// in-flight delegate callback from a session being replaced) can never stamp
/// frames into each other's slot or clobber each other's decimation target.
struct FrameSink {
    /// The most recent frame the delegate decoded, behind an `Arc` so the
    /// preview's poll hands out a cheap refcount bump instead of copying the
    /// whole buffer.
    latest: Mutex<Option<Arc<Frame>>>,
    /// Increments on every delivered frame, so a poller can tell a new frame
    /// from a repeat without comparing pixel buffers.
    generation: AtomicU64,
    /// Target max width for delegate downsampling (0 = full resolution).
    /// A preview on the fixed 720p preset sets this so a camera that streams
    /// wider than asked decimates down in one strided pass instead of copying
    /// (and uploading) pixels the preview does not need. A preview at a chosen
    /// mode leaves it 0: the size picked is the size shown.
    target_width: AtomicU32,
}

impl FrameSink {
    /// Publish `pixels`, locking their memory for the read.
    fn store(&self, pixels: &CVPixelBuffer) {
        // SAFETY: a live pixel buffer; the lock is released below.
        let locked =
            unsafe { CVPixelBufferLockBaseAddress(pixels, CVPixelBufferLockFlags::ReadOnly) };
        if locked != kCVReturnSuccess {
            return;
        }
        // SAFETY: the base address is locked until the unlock below.
        let frame = unsafe { copy_frame(pixels, self.target_width.load(Ordering::Relaxed)) };
        // SAFETY: pairs the successful lock above, with the same flags.
        unsafe { CVPixelBufferUnlockBaseAddress(pixels, CVPixelBufferLockFlags::ReadOnly) };
        if let Some(frame) = frame
            && let Ok(mut slot) = self.latest.lock()
        {
            *slot = Some(Arc::new(frame));
            self.generation.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Copy `pixels` into a tightly-packed frame, decimated to at most
/// `target_width` (0 = full resolution).
///
/// # Safety
/// `pixels` is a 32BGRA buffer whose base address is locked for the call.
unsafe fn copy_frame(pixels: &CVPixelBuffer, target_width: u32) -> Option<Frame> {
    let base = CVPixelBufferGetBaseAddress(pixels).cast::<u8>();
    let bytes_per_row = CVPixelBufferGetBytesPerRow(pixels);
    let width = CVPixelBufferGetWidth(pixels);
    let height = CVPixelBufferGetHeight(pixels);
    let target = target_width as usize;
    let step = if target > 0 && width > target {
        width.div_ceil(target)
    } else {
        1
    };
    let out_w = width / step;
    let out_h = height / step;
    if base.is_null() || out_w == 0 || out_h == 0 {
        return None;
    }
    let mut bgra = vec![0u8; out_w * out_h * 4];
    let dst = bgra.as_mut_ptr();
    for oy in 0..out_h {
        // SAFETY: `oy * step < height`, so the row starts inside the buffer.
        let row = unsafe { base.add(oy * step * bytes_per_row) };
        if step == 1 {
            // Source is already BGRA (kCVPixelFormatType_32BGRA) — one memcpy
            // per row, skipping any driver row padding.
            // SAFETY: a row holds at least `width * 4` bytes, `out_w == width`,
            // and `bgra` holds `out_h` rows of `out_w * 4`.
            unsafe {
                std::ptr::copy_nonoverlapping(row, dst.add(oy * out_w * 4), out_w * 4);
            }
        } else {
            for ox in 0..out_w {
                let out = (oy * out_w + ox) * 4;
                // SAFETY: `ox * step < width` and `out` is a whole pixel inside
                // `bgra`.
                unsafe {
                    std::ptr::copy_nonoverlapping(row.add(ox * step * 4), dst.add(out), 4);
                }
            }
        }
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "CoreVideo reports sensor-sized dimensions, divided down again by `step`"
    )]
    let frame = Frame {
        width: out_w as u32,
        height: out_h as u32,
        bgra,
    };
    Some(frame)
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and `FrameDelegate` does
    // not implement `Drop`. Its one ivar is an `Arc<FrameSink>` (`Send + Sync`)
    // and its one method touches only that sink, so it is safe to use from the
    // background dispatch queue AVFoundation drives it on (default any-thread
    // kind, no `thread_kind`).
    #[unsafe(super(NSObject))]
    #[name = "OLCameraFrameDelegate"]
    #[ivars = Arc<FrameSink>]
    struct FrameDelegate;

    // SAFETY: `NSObjectProtocol` has no requirements of its own.
    unsafe impl NSObjectProtocol for FrameDelegate {}

    // SAFETY: the one method has the signature the protocol declares for it.
    unsafe impl AVCaptureVideoDataOutputSampleBufferDelegate for FrameDelegate {
        /// Copies the sample buffer's BGRA pixels (optionally decimated) into
        /// its session's [`FrameSink`].
        #[unsafe(method(captureOutput:didOutputSampleBuffer:fromConnection:))]
        fn did_output(
            &self,
            _output: &AVCaptureOutput,
            sample: &CMSampleBuffer,
            _connection: &AVCaptureConnection,
        ) {
            // SAFETY: a live sample buffer delivered by AVFoundation.
            if let Some(pixels) = unsafe { sample.image_buffer() } {
                self.ivars().store(&pixels);
            }
        }
    }
);

impl FrameDelegate {
    fn new(sink: Arc<FrameSink>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(sink);
        // SAFETY: `init` initializes our freshly-allocated NSObject subclass and
        // returns it (the two-phase construction objc2's `define_class!` uses).
        unsafe { msg_send![super(this), init] }
    }
}

/// Current Camera authorization: `Some(true)` usable, `Some(false)` denied,
/// `None` undetermined (caller should request access).
fn authorization() -> Option<bool> {
    // SAFETY: the video media type is one the call accepts; others raise.
    let status = unsafe { AVCaptureDevice::authorizationStatusForMediaType(video_media_type()?) };
    match status {
        AVAuthorizationStatus::Authorized => Some(true),
        AVAuthorizationStatus::Denied | AVAuthorizationStatus::Restricted => Some(false),
        _ => None,
    }
}

/// Fire the Camera-permission prompt; `answer` runs on an arbitrary queue.
fn prompt_for_access(answer: impl Fn(bool) + Send + 'static) {
    let Some(media_type) = video_media_type() else {
        return;
    };
    let handler = RcBlock::new(move |granted: Bool| answer(granted.as_bool()));
    // SAFETY: the video media type is one the call accepts. AVFoundation copies
    // the block, which is `Send`, so it outlives `handler`.
    unsafe {
        AVCaptureDevice::requestAccessForMediaType_completionHandler(media_type, &handler);
    }
}

/// Request Camera access and block until the user answers (or `timeout`).
fn request_access(timeout: Duration) -> bool {
    let answered = std::sync::Arc::new(Mutex::new(None::<bool>));
    let sink = answered.clone();
    prompt_for_access(move |granted| {
        if let Ok(mut slot) = sink.lock() {
            *slot = Some(granted);
        }
    });
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(slot) = answered.lock()
            && let Some(granted) = *slot
        {
            return granted;
        }
        if Instant::now() >= deadline {
            return false;
        }
        run_loop_tick(0.05);
    }
}

/// Ensure the process may use the camera, requesting access if undetermined.
fn ensure_access() -> Result<(), CaptureError> {
    match authorization() {
        Some(true) => Ok(()),
        None if request_access(Duration::from_secs(30)) => Ok(()),
        _ => Err(CaptureError::AccessDenied),
    }
}

/// Whether the process currently holds Camera permission, without prompting.
/// Lets the GUI start a preview only when access is already granted (so it never
/// blocks the UI thread on the permission dialog).
#[must_use]
pub fn camera_access_granted() -> bool {
    matches!(authorization(), Some(true))
}

/// Fire the system Camera-permission prompt without blocking; poll
/// [`camera_authorization`] to observe the outcome.
pub fn request_camera_access() {
    prompt_for_access(|_granted| {});
}

/// Current Camera permission as a tri-state, without prompting. Lets the
/// Settings window distinguish Denied from not-yet-asked.
#[must_use]
pub fn camera_authorization() -> crate::CameraAuthorization {
    match authorization() {
        Some(true) => crate::CameraAuthorization::Granted,
        Some(false) => crate::CameraAuthorization::Denied,
        None => crate::CameraAuthorization::Undetermined,
    }
}

/// Pump the current thread's run loop briefly so AVFoundation callbacks fire.
fn run_loop_tick(seconds: f64) {
    // SAFETY: reads a constant CoreFoundation exports and never changes.
    let mode = unsafe { kCFRunLoopDefaultMode };
    // `false`: do not return early after the first handled source.
    CFRunLoop::run_in_mode(mode, seconds, false);
}

fn device_with_unique_id(unique_id: &str) -> Option<Retained<AVCaptureDevice>> {
    // SAFETY: a lookup by a live string, which accepts any contents.
    unsafe { AVCaptureDevice::deviceWithUniqueID(&NSString::from_str(unique_id)) }
}

/// A running capture session. Frames flow to the delegate on a background
/// dispatch queue and land in this session's own [`FrameSink`]; dropping the
/// session stops it. The `Retained` fields keep the output + delegate alive
/// for the session's life (the session references them, but we hold owning
/// handles for clarity).
struct Session {
    handle: Retained<AVCaptureSession>,
    _output: Retained<AVCaptureVideoDataOutput>,
    _delegate: Retained<FrameDelegate>,
    sink: Arc<FrameSink>,
    /// The device's configuration lock, held for as long as the session runs
    /// when a stream mode was set (see [`DeviceLock`]). It is a field, so it
    /// is released *after* [`Drop for Session`](Session) has stopped the
    /// session: the format the camera is left at is the one the stream used.
    _format_lock: Option<DeviceLock>,
}

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: a live session outside any begin/commit configuration pair.
        unsafe { self.handle.stopRunning() };
    }
}

/// The exclusive configuration lock on a capture device
/// (`lockForConfiguration:`), released on drop.
///
/// A session's own `startRunning` resets a device it does not hold the lock on
/// to the session preset's format (1080p at 24 fps for the default `High`),
/// discarding the format and frame duration set a moment earlier. Measured on
/// a StreamCam: a 1080p / 60 fps request delivered 24 fps at 1080p, and a 720p
/// request delivered 1080p, until the lock was kept for the whole session, after
/// which every requested mode arrived exactly (59.7 and 5.0 fps at both sizes).
/// So whoever sets a stream mode keeps this guard until the stream ends.
///
/// The cost is what Apple documents for holding it: no other process can change
/// the camera's format meanwhile, and only for as long as the preview is open.
struct DeviceLock {
    device: Retained<AVCaptureDevice>,
}

impl DeviceLock {
    /// Take the lock on `device`, which fails when another process (or an
    /// earlier session of this one) holds it.
    fn acquire(device: &Retained<AVCaptureDevice>) -> Result<Self, CaptureError> {
        // SAFETY: a live device; `Drop` below pairs the unlock.
        unsafe { device.lockForConfiguration() }
            .map_err(|_| CaptureError::Setup("device configuration lock".into()))?;
        Ok(Self {
            device: Retained::clone(device),
        })
    }
}

impl Drop for DeviceLock {
    fn drop(&mut self) {
        // SAFETY: this guard took the lock in `acquire` and releases it once.
        unsafe { self.device.unlockForConfiguration() };
    }
}

/// What a session is opened for.
#[derive(Clone, Copy)]
enum Purpose {
    /// One full-resolution frame, at whatever the camera streams by default.
    Snapshot,
    /// The live preview: mirrored. It opens at the given mode when the camera
    /// lists any, with `None` asking for the camera's default; a camera that
    /// lists none keeps the 720p preset, with frames capped at its width.
    Preview(Option<StreamMode>),
}

/// The modes the camera with `unique_id` can stream at.
///
/// Reads the device's format list only — no capture session, so no Camera
/// permission. A camera whose formats name no frame rate lists nothing, which
/// callers read as "nothing to choose".
///
/// # Errors
/// [`CaptureError::NotFound`] when no camera has that id.
pub fn stream_modes(unique_id: &str) -> Result<StreamModes, CaptureError> {
    // An explicit pool: AVFoundation autoreleases internally, and a caller
    // thread with no run loop drains none on its own.
    autoreleasepool(|_| {
        let device = device_with_unique_id(unique_id).ok_or(CaptureError::NotFound)?;
        Ok(formats::offered(&crate::macos::device_formats(&device)))
    })
}

/// Make `selection` the device's active format and frame duration, and return
/// the configuration lock that keeps it so.
///
/// `device` must already be an input of `session`: the properties are set
/// together between the session's `beginConfiguration` and `commitConfiguration`,
/// which is how AVFoundation documents changing them. The returned lock must
/// outlive the session's `startRunning` (see [`DeviceLock`]): without it the
/// session puts the device back on its preset's format.
/// (`AVCaptureSessionPresetInputPriority`, the preset that would say otherwise,
/// does not exist on macOS, and setting the format on an attached device is
/// not enough on its own, as measured.)
fn activate_format(
    session: &AVCaptureSession,
    device: &Retained<AVCaptureDevice>,
    selection: &Selection,
) -> Result<DeviceLock, CaptureError> {
    // SAFETY: a live session; the commit below runs on every path, including
    // an error from the closure.
    unsafe { session.beginConfiguration() };
    let result = DeviceLock::acquire(device).and_then(|lock| {
        set_format(device, selection, &lock)?;
        Ok(lock)
    });
    // SAFETY: pairs the `beginConfiguration` above.
    unsafe { session.commitConfiguration() };
    result
}

/// Write `selection`'s format and frame duration to `device`, which `_lock`
/// proves this caller has locked for configuration.
fn set_format(
    device: &AVCaptureDevice,
    selection: &Selection,
    _lock: &DeviceLock,
) -> Result<(), CaptureError> {
    // A duration outside the active format's range raises an
    // `NSInvalidArgumentException`, which Rust cannot unwind through: the
    // durations below come from the format's own range or from a rate inside it
    // (see `formats::FrameTiming`), and every index is looked up in the live
    // arrays.
    let stale = || CaptureError::Setup("camera formats changed".into());
    // SAFETY: a property read on a live device.
    let listed = unsafe { device.formats() };
    let format = listed.iter().nth(selection.format).ok_or_else(stale)?;
    // SAFETY: an immutable property of a live format.
    let ranges = unsafe { format.videoSupportedFrameRateRanges() };
    let range = ranges.iter().nth(selection.range).ok_or_else(stale)?;

    let (min_duration, max_duration) = match selection.timing {
        FrameTiming::Reported => (
            // SAFETY: an immutable property of a live range.
            unsafe { range.minFrameDuration() },
            // SAFETY: as above.
            unsafe { range.maxFrameDuration() },
        ),
        FrameTiming::Rate(fps) => {
            let timescale = i32::try_from(fps).map_err(|_| stale())?;
            // SAFETY: a pure function of its arguments, with no precondition.
            let duration = unsafe { CMTime::new(1, timescale) };
            (duration, duration)
        }
    };

    // SAFETY: `_lock` holds the configuration lock, and the device lists `format`.
    unsafe { device.setActiveFormat(&format) };
    // SAFETY: locked as above; the duration is inside the active format's range.
    unsafe { device.setActiveVideoMinFrameDuration(min_duration) };
    // SAFETY: as above.
    unsafe { device.setActiveVideoMaxFrameDuration(max_duration) };
    Ok(())
}

/// Point a preview at `requested`'s frame size and rate (or the camera's
/// default), or at the fixed 720p preset when the camera lists no modes.
///
/// 720p is sharp on a Retina-scale preview (the 480pt box is 960 physical
/// pixels wide) while still a fraction of the native 1080p per-frame copy and
/// texture upload.
fn set_preview_format(
    session: &AVCaptureSession,
    device: &Retained<AVCaptureDevice>,
    requested: Option<StreamMode>,
) -> Result<PreviewFormat, CaptureError> {
    let listed = crate::macos::device_formats(device);
    if let Some(selection) = formats::choose(&listed, requested) {
        tracing::debug!(mode = %selection.mode, "camera preview mode");
        return Ok(PreviewFormat {
            lock: Some(activate_format(session, device, &selection)?),
            // The size the user picked reaches the preview as it is: a stride
            // decimation of a 1080p frame would hand over 960x540, which is
            // less than the 720p it is meant to beat.
            max_width: 0,
        });
    }
    // SAFETY: reads a constant AVFoundation exports and never changes.
    let preset = unsafe { AVCaptureSessionPreset1280x720 };
    // SAFETY: a query on a live session.
    if unsafe { session.canSetSessionPreset(preset) } {
        // SAFETY: the session just accepted this preset.
        unsafe { session.setSessionPreset(preset) };
    }
    Ok(PreviewFormat {
        lock: None,
        // A camera that ignores the preset and streams wider is decimated down.
        max_width: PRESET_PREVIEW_WIDTH,
    })
}

/// What [`set_preview_format`] leaves a preview session with.
struct PreviewFormat {
    /// The configuration lock a chosen mode needs held while the session runs
    /// (see [`DeviceLock`]); the preset fallback needs none.
    lock: Option<DeviceLock>,
    /// The widest frame the preview keeps, in pixels (0 = as delivered).
    max_width: u32,
}

/// The preview's frame width under the fixed 720p preset.
const PRESET_PREVIEW_WIDTH: u32 = 1280;

/// Authorize, wire up, and start a capture session on `unique_id`. Frames
/// begin arriving in the returned session's [`FrameSink`] shortly after this
/// returns.
fn open_session(unique_id: &str, purpose: Purpose) -> Result<Session, CaptureError> {
    ensure_access()?;
    let device = device_with_unique_id(unique_id).ok_or(CaptureError::NotFound)?;
    let preview = matches!(purpose, Purpose::Preview(_));
    // Frames are kept as delivered until the preview's format says otherwise
    // (below), which is also what a snapshot keeps.
    let sink = Arc::new(FrameSink {
        latest: Mutex::new(None),
        generation: AtomicU64::new(0),
        target_width: AtomicU32::new(0),
    });

    // SAFETY: a plain initializer.
    let session = unsafe { AVCaptureSession::new() };
    // SAFETY: a live device.
    let input = unsafe { AVCaptureDeviceInput::deviceInputWithDevice_error(&device) }
        .map_err(|_| CaptureError::Setup("AVCaptureDeviceInput".into()))?;
    // SAFETY: a query on a live session.
    if !unsafe { session.canAddInput(&input) } {
        return Err(CaptureError::Setup("session rejected input".into()));
    }
    // SAFETY: the session just accepted this input, and retains it.
    unsafe { session.addInput(&input) };

    // After `addInput`: the device must belong to the session for the
    // format set here to be applied. The lock it returns is kept for the
    // session's life (see `DeviceLock`); the early `return` below drops it,
    // which releases the device.
    let format_lock = match purpose {
        Purpose::Preview(requested) => {
            let format = set_preview_format(&session, &device, requested)?;
            sink.target_width.store(format.max_width, Ordering::Relaxed);
            format.lock
        }
        Purpose::Snapshot => None,
    };

    let delegate = FrameDelegate::new(Arc::clone(&sink));
    let output = bgra_output(&delegate);
    // SAFETY: a query on a live session.
    if !unsafe { session.canAddOutput(&output) } {
        return Err(CaptureError::Setup("session rejected output".into()));
    }
    // SAFETY: the session just accepted this output, and retains it.
    unsafe { session.addOutput(&output) };

    if preview {
        mirror(&output);
    }

    // SAFETY: a wired session outside any begin/commit configuration pair.
    unsafe { session.startRunning() };

    Ok(Session {
        handle: session,
        _output: output,
        _delegate: delegate,
        sink,
        _format_lock: format_lock,
    })
}

/// A video output that delivers BGRA frames to `delegate` on its own serial
/// queue, dropping frames that arrive late. The output holds its delegate
/// weakly: the caller keeps it alive.
fn bgra_output(delegate: &FrameDelegate) -> Retained<AVCaptureVideoDataOutput> {
    // SAFETY: a plain initializer.
    let output = unsafe { AVCaptureVideoDataOutput::new() };
    // SAFETY: reads a constant CoreVideo exports and never changes.
    let key: &NSString = unsafe { kCVPixelBufferPixelFormatTypeKey }.as_ref();
    let format = NSNumber::new_u32(kCVPixelFormatType_32BGRA);
    let settings = NSDictionary::<NSString, AnyObject>::from_slices(&[key], &[format.as_ref()]);
    // SAFETY: a pixel-format key with the `NSNumber` value it documents.
    unsafe { output.setVideoSettings(Some(&settings)) };
    // SAFETY: a property write on a live output.
    unsafe { output.setAlwaysDiscardsLateVideoFrames(true) };
    let queue = DispatchQueue::new("org.openlogi.camera", DispatchQueueAttr::SERIAL);
    // SAFETY: the queue is serial, as the call requires, and the delegate may
    // be driven from any thread.
    unsafe {
        output
            .setSampleBufferDelegate_queue(Some(ProtocolObject::from_ref(delegate)), Some(&queue));
    }
    output
}

/// Selfie-mirror the live preview (not snapshots): a webcam self-view is
/// expected to read like a mirror. The driver flips on the connection, so it
/// costs zero per-frame CPU and never alters the outbound camera feed.
fn mirror(output: &AVCaptureVideoDataOutput) {
    let Some(media_type) = video_media_type() else {
        return;
    };
    // SAFETY: a lookup on a live output.
    let Some(connection) = (unsafe { output.connectionWithMediaType(media_type) }) else {
        return;
    };
    // SAFETY: a property read on a live connection.
    if unsafe { connection.isVideoMirroringSupported() } {
        // SAFETY: mirroring is supported, and must not be automatic when set.
        unsafe { connection.setAutomaticallyAdjustsVideoMirroring(false) };
        // SAFETY: as above.
        unsafe { connection.setVideoMirrored(true) };
    }
}

/// Capture a single full-resolution [`Frame`] (BGRA) from the camera with
/// `unique_id`.
///
/// # Errors
/// [`CaptureError::AccessDenied`] when Camera permission isn't (and can't be)
/// granted, [`CaptureError::NotFound`] for an unknown id, [`CaptureError::Timeout`]
/// when no frame arrives, or [`CaptureError::Setup`] on AVFoundation errors.
pub fn capture_frame(unique_id: &str, timeout: Duration) -> Result<Frame, CaptureError> {
    let session = open_session(unique_id, Purpose::Snapshot)?;
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(mut slot) = session.sink.latest.lock()
            && let Some(frame) = slot.take()
        {
            return Ok(Arc::unwrap_or_clone(frame));
        }
        if Instant::now() >= deadline {
            return Err(CaptureError::Timeout);
        }
        run_loop_tick(0.03);
    }
}

/// A live preview stream. Holds the session open; [`CameraStream::latest_frame`]
/// returns the most recent frame each time it's polled. Dropping it stops the
/// camera.
pub struct CameraStream {
    session: Session,
}

impl CameraStream {
    /// The most recently delivered frame, or `None` before the first arrives.
    /// Returns a shared [`Arc`] so polling at preview rate never copies the
    /// pixel buffer.
    #[must_use]
    pub fn latest_frame(&self) -> Option<Arc<Frame>> {
        self.session
            .sink
            .latest
            .lock()
            .ok()
            .and_then(|slot| slot.clone())
    }

    /// Take the most recent frame out of the slot (the next delivered frame
    /// refills it). A sole consumer that unwraps the [`Arc`] gets the pixel
    /// buffer without copying it.
    #[must_use]
    pub fn take_frame(&self) -> Option<Arc<Frame>> {
        self.session
            .sink
            .latest
            .lock()
            .ok()
            .and_then(|mut slot| slot.take())
    }

    /// A counter that increments on every delivered frame, so the preview can
    /// skip rebuilding its texture when no new frame has arrived.
    #[must_use]
    pub fn frame_generation(&self) -> u64 {
        self.session.sink.generation.load(Ordering::Relaxed)
    }
}

/// Start a live capture stream on the camera with `unique_id`.
///
/// The stream opens at `mode` when the camera [lists](stream_modes) it, and
/// otherwise at the camera's default mode (the one nearest 1280×720 at 30 fps);
/// `None` asks for that default. A camera that lists no modes streams at its
/// fixed 720p preset.
///
/// # Errors
/// Same as [`capture_frame`], minus `Timeout` (frames are polled, not awaited);
/// plus [`CaptureError::Setup`] when the camera refuses the chosen format.
pub fn start_stream(
    unique_id: &str,
    mode: Option<StreamMode>,
) -> Result<CameraStream, CaptureError> {
    Ok(CameraStream {
        session: open_session(unique_id, Purpose::Preview(mode))?,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{self, TryRecvError};

    use dispatch2::DispatchObject;

    use super::*;

    #[test]
    fn the_sample_queue_lives_exactly_as_long_as_its_output() {
        let delegate = FrameDelegate::new(Arc::new(FrameSink {
            latest: Mutex::new(None),
            generation: AtomicU64::new(0),
            target_width: AtomicU32::new(0),
        }));
        let (released, on_release) = mpsc::channel();
        // The pool drains what the framework autoreleases, so the output and
        // its queue are not kept past the drops below.
        autoreleasepool(|_| {
            let output = bgra_output(&delegate);
            // SAFETY: a property read on a live output.
            let queue = unsafe { output.sampleBufferCallbackQueue() }.expect("a sample queue");
            queue.set_finalizer(move || {
                let _ = released.send(());
            });
            drop(queue);
            assert_eq!(on_release.try_recv(), Err(TryRecvError::Empty));
        });
        // The finalizer runs asynchronously, on the queue's target queue.
        let outcome = on_release.recv_timeout(Duration::from_secs(5));
        assert_eq!(outcome, Ok(()), "the queue outlived its output");
    }
}
