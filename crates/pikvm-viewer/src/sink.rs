//! Bridges session frames into the GStreamer pipeline.

use bytes::Bytes;
use kvmd_client::media::FrameSink;
use kvmd_client::session::LegId;
use kvmd_client::stream::{FrameKind, StreamKind};
use tracing::warn;

use crate::video::FramePusher;

impl FrameSink for FramePusher {
    /// Switches the video branch on the session's thread, before the leg's first frame. Frames are reported
    /// to the session (see `VideoPipeline::set_frame_reporter`) by the branch built here.
    fn begin_leg(&mut self, kind: StreamKind, leg: LegId) {
        if let Err(e) = self.set_branch(kind, leg) {
            warn!("can't show {kind:?} video: {e}");
        }
    }

    fn frame(&mut self, kind: FrameKind, data: Bytes) {
        match kind {
            FrameKind::H264 { key } => self.push(key, data),
            FrameKind::Jpeg => self.push_jpeg(data),
        }
    }
}
