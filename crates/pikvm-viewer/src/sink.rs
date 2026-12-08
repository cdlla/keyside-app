//! Bridges session frames into the GStreamer pipeline.

use std::sync::{Arc, OnceLock};

use bytes::Bytes;
use kvmd_client::media::FrameSink;
use kvmd_client::session::FrameReporter;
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

/// Pushes frames and reports each one to the session as seen. The reporter is set once the session is
/// spawned. Stands in for a probe on the video sink until the pipeline reports frames itself.
pub struct ReportingPusher {
    pusher: FramePusher,
    reporter: Arc<OnceLock<FrameReporter>>,
}

impl ReportingPusher {
    pub fn new(pusher: FramePusher, reporter: Arc<OnceLock<FrameReporter>>) -> Self {
        Self { pusher, reporter }
    }
}

impl FrameSink for ReportingPusher {
    fn frame(&mut self, kind: FrameKind, data: Bytes) {
        self.pusher.frame(kind, data);
        if let Some(r) = self.reporter.get() {
            r.seen();
        }
    }
}
