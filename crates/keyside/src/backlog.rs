//! Keeps the picture live when frames arrive faster than they can be shown, by skipping old ones. This happens on
//! a slow machine, and whenever macOS slows the app down because nobody can see its window. Without it every frame
//! would wait its turn in memory, and the picture would play through all of them before it got to the present.

use std::sync::{Mutex, PoisonError};

use anyhow::{Context, Result};
use gst::prelude::*;
use tracing::debug;

/// How many H.264 frames may wait for the decoder: enough for the network to stutter for a second or so.
const MAX_WAITING: u32 = 45;
/// The wait is over when this few are left.
const CAUGHT_UP: u32 = 2;

/// Decides which H.264 frames to skip. A frame builds on the ones before it, so once one is skipped, so are all
/// until the next keyframe.
#[derive(Debug, Default)]
struct Skipper {
    skipping: bool,
}

impl Skipper {
    /// Whether to skip a frame that arrives while `waiting` others wait.
    fn skips(&mut self, key: bool, waiting: u32) -> bool {
        if waiting >= MAX_WAITING {
            self.skipping = true;
        } else if key && waiting <= CAUGHT_UP {
            self.skipping = false;
        }
        self.skipping
    }
}

/// A queue that hands its frames over on a thread of its own, and is only as long as it is told to be.
fn queue() -> Result<gst::Element> {
    Ok(gst::ElementFactory::make("queue")
        .property("max-size-buffers", 0u32)
        .property("max-size-bytes", 0u32)
        .property("max-size-time", 0u64)
        .build()?)
}

/// To go in front of a JPEG decoder: holds one image, the newest.
pub(crate) fn newest_jpeg() -> Result<gst::Element> {
    let queue = queue()?;
    queue.set_property("max-size-buffers", 1u32);
    queue.set_property_from_str("leaky", "downstream");
    Ok(queue)
}

/// To go between `h264parse` and a decoder: holds up to [`MAX_WAITING`] frames, then skips to a keyframe.
pub(crate) fn recent_h264() -> Result<gst::Element> {
    let queue = queue()?;
    let pad = queue.static_pad("sink").context("queue has no sink pad")?;
    let skipper = Mutex::new(Skipper::default());
    pad.add_probe(gst::PadProbeType::BUFFER, move |pad, info| {
        let (Some(buffer), Some(queue)) = (info.buffer(), pad.parent_element()) else {
            return gst::PadProbeReturn::Ok;
        };
        let key = !buffer.flags().contains(gst::BufferFlags::DELTA_UNIT);
        let waiting = queue.property::<u32>("current-level-buffers");
        let mut skipper = skipper.lock().unwrap_or_else(PoisonError::into_inner);
        let before = skipper.skipping;
        let skip = skipper.skips(key, waiting);
        if skip != before {
            debug!("{} H.264 frames, {waiting} waiting", if skip { "skipping" } else { "showing" });
        }
        if skip { gst::PadProbeReturn::Drop } else { gst::PadProbeReturn::Ok }
    });
    Ok(queue)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_skipped_while_the_decoder_keeps_up() {
        let mut s = Skipper::default();
        for i in 0..1000 {
            assert!(!s.skips(i % 30 == 0, i % MAX_WAITING));
        }
    }

    #[test]
    fn once_behind_everything_is_skipped_up_to_a_keyframe() {
        let mut s = Skipper::default();
        assert!(s.skips(false, MAX_WAITING));
        assert!(s.skips(false, 10), "there is room again, but the frame builds on a skipped one");
        assert!(s.skips(true, 10), "a keyframe, but there is still a lot to show before it");
        assert!(s.skips(false, 0));
        assert!(!s.skips(true, 0));
        assert!(!s.skips(false, 1));
    }

    #[test]
    fn a_keyframe_is_skipped_too_when_there_is_no_room() {
        let mut s = Skipper::default();
        assert!(s.skips(true, MAX_WAITING));
        assert!(!s.skips(true, CAUGHT_UP));
    }
}
