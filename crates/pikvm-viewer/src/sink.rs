//! Bridges session frames into the GStreamer pipeline.

use bytes::Bytes;
use kvmd_client::media::FrameSink;
use kvmd_client::stream::FrameKind;

use crate::video::FramePusher;

impl FrameSink for FramePusher {
    fn frame(&mut self, kind: FrameKind, data: Bytes) {
        match kind {
            FrameKind::H264 { key } => self.push(key, data),
            FrameKind::Jpeg => tracing::debug!("dropping JPEG frame (not supported yet)"),
        }
    }
}
