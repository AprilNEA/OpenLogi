use thiserror::Error;

/// Tightly-packed BGRA8 (`width * height * 4` bytes) — gpui's native texture
/// order, so the preview uploads it without a channel swap.
#[derive(Clone)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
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
    use super::CaptureError;

    #[test]
    fn resources_unavailable_does_not_assert_another_application_owns_the_camera() {
        assert_eq!(
            CaptureError::ResourcesUnavailable.to_string(),
            "camera resources are unavailable; another application may be using the camera"
        );
    }
}
