//! Bridges session frames into the GStreamer pipeline.

use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use bytes::Bytes;
use kvmd_client::media::FrameSink;
use kvmd_client::session::{FrameReporter, LegId};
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

/// Pushes frames and reports each one to the session as seen, for the leg last announced by
/// `StreamStarting`. Both are set from outside once known. Stands in for a probe on the video sink until the
/// pipeline reports frames itself.
pub struct ReportingPusher {
    pusher: FramePusher,
    reporter: Arc<OnceLock<FrameReporter>>,
    leg: Arc<Mutex<Option<LegId>>>,
}

impl ReportingPusher {
    pub fn new(pusher: FramePusher, reporter: Arc<OnceLock<FrameReporter>>, leg: Arc<Mutex<Option<LegId>>>) -> Self {
        Self { pusher, reporter, leg }
    }
}

impl FrameSink for ReportingPusher {
    fn frame(&mut self, kind: FrameKind, data: Bytes) {
        self.pusher.frame(kind, data);
        let leg = *self.leg.lock().unwrap_or_else(PoisonError::into_inner);
        if let (Some(r), Some(leg)) = (self.reporter.get(), leg) {
            r.seen(leg);
        }
    }
}
