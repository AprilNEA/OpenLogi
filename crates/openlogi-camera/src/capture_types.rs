#[cfg(any(test, target_os = "macos"))]
use std::num::NonZeroU32;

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

/// Copies a strided 32BGRA pixel buffer into a tightly-packed [`Frame`],
/// optionally decimating rows and columns so the output width stays within
/// `target_width`. Returns `None` if geometry or stride is invalid or `src` is
/// shorter than the required strided span.
#[cfg(any(test, target_os = "macos"))]
pub(crate) fn copy_strided_bgra(
    src: &[u8],
    width: usize,
    height: usize,
    bytes_per_row: usize,
    target_width: Option<NonZeroU32>,
) -> Option<Frame> {
    let (src_row_bytes, required) = strided_bgra_span(width, height, bytes_per_row)?;
    if src.len() < required {
        return None;
    }
    let step = target_width.map_or(1, |target| width.div_ceil(target.get() as usize).max(1));
    let out_w = width / step;
    let out_h = height / step;
    let out_width = u32::try_from(out_w).ok()?;
    let out_height = u32::try_from(out_h).ok()?;
    let out_bytes = bgra_byte_len(out_width, out_height)?;
    let mut bgra = vec![0u8; out_bytes];
    for oy in 0..out_h {
        let row_start = oy * step * bytes_per_row;
        let row = &src[row_start..row_start + src_row_bytes];
        if step == 1 {
            let dst_start = oy * src_row_bytes;
            bgra[dst_start..dst_start + src_row_bytes].copy_from_slice(row);
        } else {
            for ox in 0..out_w {
                let src_px = ox * step * 4;
                let dst_px = (oy * out_w + ox) * 4;
                bgra[dst_px..dst_px + 4].copy_from_slice(&row[src_px..src_px + 4]);
            }
        }
    }
    Some(Frame {
        width: out_width,
        height: out_height,
        bgra,
    })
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
    use std::num::NonZeroU32;

    use super::{CaptureError, bgra_byte_len, copy_strided_bgra, strided_bgra_span};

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

    #[test]
    fn copy_strided_bgra_rejects_short_source_stride_and_empty_downsampled_height() {
        let buf = vec![0xAAu8; 64];
        // Short stride (`bytes_per_row < width * 4`): fails if `strided_bgra_span` is removed.
        assert!(copy_strided_bgra(&buf, 4, 2, 12, None).is_none());
        // Source shorter than required strided span `(height - 1) * stride + width * 4`.
        assert!(copy_strided_bgra(&buf[..19], 2, 2, 12, None).is_none());
        // Downsampling `10x2` to `target_width = 2` gives `step = 5`, `out_h = 0`:
        // fails if `bgra_byte_len` is removed.
        let wide = vec![0xBBu8; 80];
        assert!(copy_strided_bgra(&wide, 10, 2, 40, NonZeroU32::new(2)).is_none());
    }

    #[test]
    fn copy_strided_bgra_copies_complete_padded_frame() {
        // 2x2 frame with 12-byte stride (8 pixel bytes + 4 canary padding bytes per row).
        let src: [u8; 24] = [
            1, 2, 3, 4, 5, 6, 7, 8, 0xFE, 0xFE, 0xFE, 0xFE, // row 0 + pad
            9, 10, 11, 12, 13, 14, 15, 16, 0xFD, 0xFD, 0xFD, 0xFD, // row 1 + pad
        ];
        // Exact required span is `(2 - 1) * 12 + 8 = 20` bytes (last row needs no trailing pad).
        let frame = copy_strided_bgra(&src[..20], 2, 2, 12, None).expect("padded frame");
        assert_eq!(frame.width, 2);
        assert_eq!(frame.height, 2);
        assert_eq!(
            frame.bgra,
            vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]
        );
    }

    #[test]
    fn copy_strided_bgra_downsamples_complete_padded_frame() {
        // 4x4 frame with 20-byte stride (16 pixel bytes + 4 canary padding bytes per row).
        // Each pixel is `[x, y, 0x80, 0xFF]`.
        let stride = 20usize;
        let mut src = vec![0xCCu8; 4 * stride];
        for y in 0..4u8 {
            for x in 0..4u8 {
                let off = usize::from(y) * stride + usize::from(x) * 4;
                src[off..off + 4].copy_from_slice(&[x, y, 0x80, 0xFF]);
            }
        }
        // `target_width = 2` -> `step = 2`, output is 2x2 sampling `(0,0),(2,0),(0,2),(2,2)`.
        let frame =
            copy_strided_bgra(&src, 4, 4, stride, NonZeroU32::new(2)).expect("downsampled frame");
        assert_eq!(frame.width, 2);
        assert_eq!(frame.height, 2);
        assert_eq!(
            frame.bgra,
            vec![
                0, 0, 0x80, 0xFF, 2, 0, 0x80, 0xFF, // out row 0
                0, 2, 0x80, 0xFF, 2, 2, 0x80, 0xFF, // out row 1
            ]
        );
    }
}
