//! Bridges session frames into the GStreamer pipeline.

use bytes::Bytes;
use kvmd_client::media::FrameSink;

use crate::video::FramePusher;

impl FrameSink for FramePusher {
    fn frame(&mut self, key: bool, data: Bytes) {
        self.push(key, data);
    }
}
