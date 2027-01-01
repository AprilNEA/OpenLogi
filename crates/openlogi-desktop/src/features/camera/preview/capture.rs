//! Tests substitute capture resources, not the view's lifecycle, permission
//! subscription, texture handling or tasks.

use std::sync::Arc;
use std::time::Duration;

use openlogi_camera::{
    CameraId, CameraStream, CaptureError, Frame, StreamMode, StreamModes, UsbLink,
};

pub(super) trait Capture {
    fn access_granted(&self) -> bool;
    /// How long a dropped stream's camera needs before it can be opened again
    /// without the open stalling the caller.
    fn release_delay(&self) -> Duration;
    /// Cheap enough to read on the UI thread, because no backend takes the
    /// camera to answer: where listing them would (Windows), they are what the
    /// camera's latest open read, so ask after [`Capture::start_stream`]. Empty
    /// when the platform backend lists none.
    fn stream_modes(&self, target: &CameraId) -> Result<StreamModes, CaptureError>;
    /// As the last scan found it. Answers from memory, so it is cheap on the UI
    /// thread; `None` where the platform cannot tell.
    fn usb_link(&self, target: &CameraId) -> Option<UsbLink>;
    /// The backend resolves `mode` against the modes it opens the camera with,
    /// and opens at its default when the camera does not offer it or it is
    /// `None`.
    fn start_stream(
        &self,
        target: &CameraId,
        mode: Option<StreamMode>,
    ) -> Result<Box<dyn PreviewStream>, CaptureError>;
}

pub(super) trait PreviewStream {
    fn frame_generation(&self) -> u64;
    fn take_frame(&self) -> Option<Arc<Frame>>;
}

pub(super) struct SystemCapture;

impl Capture for SystemCapture {
    fn access_granted(&self) -> bool {
        openlogi_camera::camera_access_granted()
    }

    fn release_delay(&self) -> Duration {
        openlogi_camera::RELEASE_DELAY
    }

    fn stream_modes(&self, target: &CameraId) -> Result<StreamModes, CaptureError> {
        openlogi_camera::stream_modes(target)
    }

    fn usb_link(&self, target: &CameraId) -> Option<UsbLink> {
        openlogi_camera::usb_link(target)
    }

    fn start_stream(
        &self,
        target: &CameraId,
        mode: Option<StreamMode>,
    ) -> Result<Box<dyn PreviewStream>, CaptureError> {
        openlogi_camera::start_stream(target, mode)
            .map(|stream| Box::new(stream) as Box<dyn PreviewStream>)
    }
}

impl PreviewStream for CameraStream {
    fn frame_generation(&self) -> u64 {
        self.frame_generation()
    }

    fn take_frame(&self) -> Option<Arc<Frame>> {
        self.take_frame()
    }
}
