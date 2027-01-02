use thiserror::Error;

/// Tightly-packed BGRA8 (`width * height * 4` bytes) — gpui's native texture
/// order, so the preview uploads it without a channel swap.
#[derive(Clone)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

/// Checked byte length of a tightly-packed non-empty BGRA8 frame
/// (`width * height * 4`), bounded by `isize::MAX` so it can back a `Vec<u8>`
/// and pointer offsets without overflow.
#[cfg(any(test, target_os = "linux", target_os = "macos", target_os = "windows"))]
pub(crate) fn bgra_byte_len(width: u32, height: u32) -> Option<usize> {
    if width == 0 || height == 0 {
        return None;
    }
    let bytes = usize::try_from(width)
        .ok()?
        .checked_mul(usize::try_from(height).ok()?)?
        .checked_mul(4)?;
    isize::try_from(bytes).is_ok().then_some(bytes)
}

/// Checked `(row_bytes, required_src_bytes)` for a non-empty strided BGRA8
/// source buffer (`stride >= width * 4`), verifying that
/// `(height - 1) * stride + row_bytes` fits in `isize` so row pointer
/// arithmetic cannot overflow.
#[cfg(any(test, target_os = "macos", target_os = "windows"))]
pub(crate) fn strided_bgra_span(
    width: usize,
    height: usize,
    stride: usize,
) -> Option<(usize, usize)> {
    if width == 0 || height == 0 {
        return None;
    }
    let row_bytes = width.checked_mul(4)?;
    if stride < row_bytes {
        return None;
    }
    let required = (height - 1).checked_mul(stride)?.checked_add(row_bytes)?;
    isize::try_from(required)
        .is_ok()
        .then_some((row_bytes, required))
}

/// Why a capture attempt failed.
#[derive(Debug, Clone, Error)]
pub enum CaptureError {
    /// Also when this process can't request permission (e.g. an unbundled macOS
    /// binary with no `NSCameraUsageDescription`).
    #[error(
        "camera access denied — grant Camera permission \
         (on macOS, run inside an app bundle with NSCameraUsageDescription)"
    )]
    AccessDenied,
    /// No camera matched the requested unique id.
    #[error("no camera matched that id")]
    NotFound,
    /// The session ran but produced no frame within the timeout.
    #[error("camera produced no frame in time")]
    Timeout,
    /// Another application using the camera is one possible cause, not a certainty.
    #[error("camera resources are unavailable; another application may be using the camera")]
    ResourcesUnavailable,
    /// A platform capture object failed to construct.
    #[error("capture setup failed: {0}")]
    Setup(String),
    /// Capture has no backend on this platform.
    #[error("camera capture is not implemented on this platform")]
    Unsupported,
}

#[cfg(test)]
mod tests {
    use super::{CaptureError, bgra_byte_len, strided_bgra_span};

    #[test]
    fn resources_unavailable_does_not_assert_another_application_owns_the_camera() {
        assert_eq!(
            CaptureError::ResourcesUnavailable.to_string(),
            "camera resources are unavailable; another application may be using the camera"
        );
    }

    #[test]
    fn bgra_byte_len_computes_packed_size_and_rejects_empty_dimensions() {
        assert_eq!(bgra_byte_len(2, 1), Some(8));
        assert_eq!(bgra_byte_len(1920, 1080), Some(1920 * 1080 * 4));
        assert_eq!(bgra_byte_len(0, 0), None);
        assert_eq!(bgra_byte_len(0, 100), None);
        assert_eq!(bgra_byte_len(100, 0), None);
    }

    #[test]
    fn bgra_byte_len_rejects_overflowing_and_over_isize_dimensions() {
        assert_eq!(bgra_byte_len(0x8000_8000, 0xFFFF_0001), None);
        assert_eq!(bgra_byte_len(0x8000_0000, 0x8000_0000), None);
        assert_eq!(bgra_byte_len(0x4000_0000, 0x8000_0000), None);
        assert_eq!(bgra_byte_len(u32::MAX, u32::MAX), None);
    }

    #[test]
    fn strided_bgra_span_computes_tight_and_padded_spans() {
        assert_eq!(strided_bgra_span(2, 2, 12), Some((8, 20)));
        assert_eq!(strided_bgra_span(2, 1, 8), Some((8, 8)));
        assert_eq!(strided_bgra_span(2, 1, usize::MAX), Some((8, 8)));
    }

    #[test]
    fn strided_bgra_span_rejects_empty_short_stride_and_overflow() {
        let half = 1usize << (usize::BITS / 2);
        assert_eq!(strided_bgra_span(0, 2, 8), None);
        assert_eq!(strided_bgra_span(2, 0, 8), None);
        assert_eq!(strided_bgra_span(2, 2, 7), None);
        assert_eq!(strided_bgra_span(2, 2, 0), None);
        // `width * 4` overflows `usize`.
        assert_eq!(strided_bgra_span(usize::MAX / 4 + 1, 1, usize::MAX), None);
        // `(height - 1) * stride` overflows `usize` (wraps to 0 in release).
        assert_eq!(strided_bgra_span(16, half + 1, half), None);
        // `(height - 1) * stride + row_bytes` overflows `usize`.
        assert_eq!(strided_bgra_span(16, 2, usize::MAX - 32), None);
        assert_eq!(strided_bgra_span(half / 4, half, half), None);
        // Fits in `usize`, exceeds `isize::MAX`.
        assert_eq!(strided_bgra_span(1, 2, isize::MAX.cast_unsigned()), None);
    }
}
