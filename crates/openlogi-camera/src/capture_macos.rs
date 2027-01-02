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
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicU64, Ordering};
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
use crate::capture_types::{copy_strided_bgra, strided_bgra_span};
use crate::macos::formats::{self, FrameTiming, Selection};
use crate::macos::video_media_type;
use crate::{CameraAuthorization, StreamMode, StreamModes};

/// Owned per session, so which session a frame belongs to is carried by
/// ownership: two live sessions (a preview plus a snapshot, or an in-flight
/// delegate callback from a session being replaced) can never stamp frames into
/// each other's slot or clobber each other's decimation target.
struct FrameSink {
    /// Behind an `Arc` so the preview's poll hands out a cheap refcount bump
    /// instead of copying the whole buffer.
    latest: Mutex<Option<Arc<Frame>>>,
    /// Lets a poller tell a new frame from a repeat without comparing pixel
    /// buffers.
    generation: AtomicU64,
    /// A preview on the fixed 720p preset sets this so a
    /// camera that streams wider than asked decimates down in one strided pass
    /// instead of copying (and uploading) pixels the preview does not need. A
    /// preview at a chosen mode leaves it unset: the size picked is the size shown.
    target_width: Option<NonZeroU32>,
}

impl FrameSink {
    fn store(&self, pixels: &CVPixelBuffer) {
        // SAFETY: a live pixel buffer; the lock is released below.
        let locked =
            unsafe { CVPixelBufferLockBaseAddress(pixels, CVPixelBufferLockFlags::ReadOnly) };
        if locked != kCVReturnSuccess {
            return;
        }
        // SAFETY: the base address is locked until the unlock below.
        let frame = unsafe { copy_frame(pixels, self.target_width) };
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

/// An absent `target_width` keeps full resolution.
///
/// # Safety
/// `pixels` is a 32BGRA buffer whose base address is locked for the call.
unsafe fn copy_frame(pixels: &CVPixelBuffer, target_width: Option<NonZeroU32>) -> Option<Frame> {
    let base = CVPixelBufferGetBaseAddress(pixels).cast::<u8>();
    let bytes_per_row = CVPixelBufferGetBytesPerRow(pixels);
    let width = CVPixelBufferGetWidth(pixels);
    let height = CVPixelBufferGetHeight(pixels);
    // SAFETY: `pixels` is locked for the call and exposes `width x height`
    // 32BGRA pixels at `bytes_per_row` stride when `base` is non-null.
    unsafe { copy_frame_from_raw(base, width, height, bytes_per_row, target_width) }
}

/// Validates raw pixel-buffer geometry before forming a slice and copying.
///
/// # Safety
/// When `base` is non-null and `strided_bgra_span(width, height, bytes_per_row)`
/// returns `Some((_, required))`, `base` must be valid for reads of `required`
/// bytes for the duration of the call.
unsafe fn copy_frame_from_raw(
    base: *const u8,
    width: usize,
    height: usize,
    bytes_per_row: usize,
    target_width: Option<NonZeroU32>,
) -> Option<Frame> {
    if base.is_null() {
        return None;
    }
    let (_, required) = strided_bgra_span(width, height, bytes_per_row)?;
    // SAFETY: caller guarantees `base` is readable for `required` bytes when
    // geometry is valid, and `strided_bgra_span` checked `required <= isize::MAX`.
    let src = unsafe { std::slice::from_raw_parts(base, required) };
    copy_strided_bgra(src, width, height, bytes_per_row, target_width)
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

/// Never prompts. Lets the Settings window distinguish denied from not-yet-asked.
#[must_use]
pub fn camera_authorization() -> CameraAuthorization {
    let Some(media_type) = video_media_type() else {
        return CameraAuthorization::Undetermined;
    };
    // SAFETY: the video media type is one the call accepts; others raise.
    let status = unsafe { AVCaptureDevice::authorizationStatusForMediaType(media_type) };
    match status {
        AVAuthorizationStatus::Authorized => CameraAuthorization::Granted,
        AVAuthorizationStatus::Denied | AVAuthorizationStatus::Restricted => {
            CameraAuthorization::Denied
        }
        _ => CameraAuthorization::Undetermined,
    }
}

/// `answer` runs on an arbitrary queue.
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

/// Blocks until the user answers (or `timeout`).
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

fn ensure_access() -> Result<(), CaptureError> {
    match camera_authorization() {
        CameraAuthorization::Granted => Ok(()),
        CameraAuthorization::Undetermined if request_access(Duration::from_secs(30)) => Ok(()),
        _ => Err(CaptureError::AccessDenied),
    }
}

/// Never prompts, so the GUI can start a preview only when access is already
/// granted and never blocks the UI thread on the permission dialog.
#[must_use]
pub fn camera_access_granted() -> bool {
    camera_authorization() == CameraAuthorization::Granted
}

/// Does not block; poll [`camera_authorization`] to observe the outcome.
pub fn request_camera_access() {
    prompt_for_access(|_granted| {});
}

/// Pump the current thread's run loop briefly so AVFoundation callbacks fire.
fn run_loop_tick(seconds: f64) {
    // SAFETY: reads a constant CoreFoundation exports and never changes.
    let mode = unsafe { kCFRunLoopDefaultMode };
    // `false`: do not return early after the first handled source.
    CFRunLoop::run_in_mode(mode, seconds, false);
}

fn device_with_unique_id(unique_id: &crate::CameraId) -> Option<Retained<AVCaptureDevice>> {
    // SAFETY: a lookup by a live string, which accepts any contents.
    unsafe { AVCaptureDevice::deviceWithUniqueID(&NSString::from_str(unique_id.as_ref())) }
}

/// The `Retained` fields keep the output + delegate alive for the session's
/// life.
struct Session {
    handle: Retained<AVCaptureSession>,
    _output: Retained<AVCaptureVideoDataOutput>,
    _delegate: Retained<FrameDelegate>,
    sink: Arc<FrameSink>,
    /// Held for as long as the session runs when a stream mode was set (see
    /// [`DeviceLock`]). It is a field, so it is released *after* [`Drop for
    /// Session`](Session) has stopped the session: the format the camera is left at
    /// is the one the stream used.
    _format_lock: Option<DeviceLock>,
}

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: a live session outside any begin/commit configuration pair.
        unsafe { self.handle.stopRunning() };
    }
}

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
    /// Fails when another process (or an earlier session of this one) holds the
    /// lock.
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

#[derive(Clone, Copy)]
enum Purpose {
    /// At whatever the camera streams by default.
    Snapshot,
    /// `None` asks for the camera's default mode; a camera that lists no modes
    /// keeps the 720p preset, with frames capped at its width.
    Preview(Option<StreamMode>),
}

/// Reads the device's format list only — no capture session, so no Camera
/// permission. A camera whose formats name no frame rate lists nothing, which
/// callers read as "nothing to choose".
///
/// # Errors
/// [`CaptureError::NotFound`] when no camera has that id.
pub fn stream_modes(unique_id: &crate::CameraId) -> Result<StreamModes, CaptureError> {
    // An explicit pool: AVFoundation autoreleases internally, and a caller
    // thread with no run loop drains none on its own.
    autoreleasepool(|_| {
        let device = device_with_unique_id(unique_id).ok_or(CaptureError::NotFound)?;
        Ok(formats::offered(&crate::macos::device_formats(&device)))
    })
}

/// `device` must already be an input of `session`: the properties are set
/// together between the session's `beginConfiguration` and
/// `commitConfiguration`, which is how AVFoundation documents changing them.
/// The returned lock must outlive the session's `startRunning` (see
/// [`DeviceLock`]). (`AVCaptureSessionPresetInputPriority`, the preset that
/// would keep the session off the device's format, does not exist on macOS, and
/// setting the format on an attached device is not enough on its own, as
/// measured.)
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

/// `_lock` proves this caller has locked `device` for configuration.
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

/// The fallback preset for a camera that lists no modes is 720p: sharp on a
/// Retina-scale preview (the 480pt box is 960 physical pixels wide) while still
/// a fraction of the native 1080p per-frame copy and texture upload.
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
            max_width: None,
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
        max_width: NonZeroU32::new(PRESET_PREVIEW_WIDTH),
    })
}

struct PreviewFormat {
    /// A chosen mode needs the lock held while the session runs (see
    /// [`DeviceLock`]); the preset fallback needs none.
    lock: Option<DeviceLock>,
    /// In pixels; absent means as delivered.
    max_width: Option<NonZeroU32>,
}

const PRESET_PREVIEW_WIDTH: u32 = 1280;

/// Frames begin arriving in the returned session's [`FrameSink`] shortly after
/// this returns.
fn open_session(unique_id: &crate::CameraId, purpose: Purpose) -> Result<Session, CaptureError> {
    ensure_access()?;
    let device = device_with_unique_id(unique_id).ok_or(CaptureError::NotFound)?;
    let preview = matches!(purpose, Purpose::Preview(_));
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

    // After `addInput`: the device must belong to the session for the format set
    // here to be applied. The early `return` below drops the lock, which releases
    // the device.
    let format = match purpose {
        Purpose::Preview(requested) => set_preview_format(&session, &device, requested)?,
        Purpose::Snapshot => PreviewFormat {
            lock: None,
            max_width: None,
        },
    };
    let format_lock = format.lock;
    let sink = Arc::new(FrameSink {
        latest: Mutex::new(None),
        generation: AtomicU64::new(0),
        target_width: format.max_width,
    });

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

/// The output holds its delegate weakly: the caller keeps it alive.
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

/// A webcam self-view is expected to read like a mirror. The driver flips on
/// the connection, so it costs zero per-frame CPU and never alters the outbound
/// camera feed.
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

/// # Errors
/// [`CaptureError::AccessDenied`] when Camera permission isn't (and can't be)
/// granted, [`CaptureError::NotFound`] for an unknown id, [`CaptureError::Timeout`]
/// when no frame arrives, or [`CaptureError::Setup`] on AVFoundation errors.
pub fn capture_frame(
    unique_id: &crate::CameraId,
    timeout: Duration,
) -> Result<Frame, CaptureError> {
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

/// Dropping it stops the camera.
pub struct CameraStream {
    session: Session,
}

impl CameraStream {
    /// A sole consumer that unwraps the [`Arc`] gets the pixel buffer without
    /// copying it.
    #[must_use]
    pub fn take_frame(&self) -> Option<Arc<Frame>> {
        self.session
            .sink
            .latest
            .lock()
            .ok()
            .and_then(|mut slot| slot.take())
    }

    /// Lets the preview skip rebuilding its texture when no new frame has arrived.
    #[must_use]
    pub fn frame_generation(&self) -> u64 {
        self.session.sink.generation.load(Ordering::Relaxed)
    }
}

/// `None`, or a `mode` the camera does not list, opens the camera's default
/// mode (the one nearest 1280×720 at 30 fps). A camera that lists no modes
/// streams at its fixed 720p preset.
///
/// # Errors
/// Same as [`capture_frame`], minus `Timeout` (frames are polled, not awaited);
/// plus [`CaptureError::Setup`] when the camera refuses the chosen format.
pub fn start_stream(
    unique_id: &crate::CameraId,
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
            target_width: None,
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

    #[test]
    fn copy_frame_rejects_short_source_stride() {
        let buf = [0xAAu8; 32];
        // SAFETY: `strided_bgra_span` rejects null and short strides before any read.
        assert!(unsafe { copy_frame_from_raw(std::ptr::null(), 2, 2, 8, None) }.is_none());
        // SAFETY: `bytes_per_row` (12) < `width * 4` (16), so no pointer dereference occurs.
        assert!(unsafe { copy_frame_from_raw(buf.as_ptr(), 4, 2, 12, None) }.is_none());
        // SAFETY: `10x2` at `target_width = 2` yields `out_h = 0` after `strided_bgra_span` passes;
        // provide full 80-byte buffer so the slice precondition holds.
        let wide = [0xBBu8; 80];
        assert!(
            unsafe { copy_frame_from_raw(wide.as_ptr(), 10, 2, 40, NonZeroU32::new(2)) }.is_none()
        );
    }

    #[test]
    fn copy_frame_copies_padded_and_downsampled_rows() {
        // Padded 2x2 frame (12-byte stride, 4 padding bytes per row).
        let padded: [u8; 20] = [
            1, 2, 3, 4, 5, 6, 7, 8, 0xFE, 0xFE, 0xFE, 0xFE, // row 0 + pad
            9, 10, 11, 12, 13, 14, 15, 16, // row 1 (no trailing pad required)
        ];
        // SAFETY: `padded` has exact required span `(2 - 1) * 12 + 8 = 20` bytes.
        let full =
            unsafe { copy_frame_from_raw(padded.as_ptr(), 2, 2, 12, None) }.expect("padded frame");
        assert_eq!(full.width, 2);
        assert_eq!(full.height, 2);
        assert_eq!(
            full.bgra,
            vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]
        );

        // Downsampled 4x4 padded frame (20-byte stride, `target_width = 2` -> `step = 2`).
        let stride = 20usize;
        let mut src = vec![0xCCu8; 4 * stride];
        for y in 0..4u8 {
            for x in 0..4u8 {
                let off = usize::from(y) * stride + usize::from(x) * 4;
                src[off..off + 4].copy_from_slice(&[x, y, 0x80, 0xFF]);
            }
        }
        // SAFETY: `src` holds all `4 * 20` bytes (`>= required = 76`).
        let decimated =
            unsafe { copy_frame_from_raw(src.as_ptr(), 4, 4, stride, NonZeroU32::new(2)) }
                .expect("downsampled frame");
        assert_eq!(decimated.width, 2);
        assert_eq!(decimated.height, 2);
        assert_eq!(
            decimated.bgra,
            vec![
                0, 0, 0x80, 0xFF, 2, 0, 0x80, 0xFF, // out row 0
                0, 2, 0x80, 0xFF, 2, 2, 0x80, 0xFF, // out row 1
            ]
        );
    }
}
