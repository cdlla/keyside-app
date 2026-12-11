//! Keeps the picture live when frames arrive faster than they can be shown, by skipping old ones. This happens on
//! a slow machine, and whenever macOS slows the app down because nobody can see its window. Without it every frame
//! would wait its turn in memory, and the picture would play through all of them before it got to the present.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use gst::prelude::*;
use tracing::debug;

/// How many H.264 frames may wait for the decoder: enough for the network to stutter for a second or so.
const MAX_WAITING: u32 = 45;
/// The wait is over when this few are left.
const CAUGHT_UP: u32 = 2;
/// How often to ask for a keyframe until it comes.
const ASK_EVERY: Duration = Duration::from_secs(1);

/// Decides which H.264 frames to skip. A frame builds on the ones before it, so once one is skipped, so are all
/// until the next keyframe. A PiKVM may send none for many seconds, so it has to be asked for.
#[derive(Debug, Default)]
struct Skipper {
    skipping: bool,
    /// When the keyframe was last asked for, while skipping.
    asked: Option<Instant>,
}

impl Skipper {
    /// Whether to skip a frame that arrives while `waiting` others wait.
    fn skips(&mut self, key: bool, waiting: u32) -> bool {
        if waiting >= MAX_WAITING {
            self.skipping = true;
        } else if key && waiting <= CAUGHT_UP {
            *self = Self::default();
        }
        self.skipping
    }

    /// Whether to ask for a keyframe now, while `waiting` frames wait. Not before there is room for it, or it would
    /// be skipped too.
    fn asks(&mut self, waiting: u32, now: Instant) -> bool {
        let due = self.asked.is_none_or(|at| now.duration_since(at) >= ASK_EVERY);
        let ask = self.skipping && waiting <= CAUGHT_UP && due;
        if ask {
            self.asked = Some(now);
        }
        ask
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

/// To go between `h264parse` and a decoder: holds up to [`MAX_WAITING`] frames, then skips to a keyframe, which it
/// asks for with `ask` (from a GStreamer thread).
pub(crate) fn recent_h264(ask: impl Fn() + Send + Sync + 'static) -> Result<gst::Element> {
    fn lock(skipper: &Mutex<Skipper>) -> MutexGuard<'_, Skipper> {
        skipper.lock().unwrap_or_else(PoisonError::into_inner)
    }
    let queue = queue()?;
    let (sink, src) = (queue.static_pad("sink"), queue.static_pad("src"));
    let (skipper, ask) = (Arc::new(Mutex::new(Skipper::default())), Arc::new(ask));
    let (s, a) = (skipper.clone(), ask.clone());
    sink.context("queue has no sink pad")?.add_probe(gst::PadProbeType::BUFFER, move |pad, info| {
        let (Some(buffer), Some(queue)) = (info.buffer(), pad.parent_element()) else {
            return gst::PadProbeReturn::Ok;
        };
        let key = !buffer.flags().contains(gst::BufferFlags::DELTA_UNIT);
        let waiting = waiting(&queue);
        let mut skipper = lock(&s);
        let before = skipper.skipping;
        let skip = skipper.skips(key, waiting);
        let asks = skipper.asks(waiting, Instant::now());
        drop(skipper);
        if skip != before {
            debug!("{} H.264 frames, {waiting} waiting", if skip { "skipping" } else { "showing" });
        }
        if asks {
            a();
        }
        if skip { gst::PadProbeReturn::Drop } else { gst::PadProbeReturn::Ok }
    });
    // The screen may go still meanwhile: then nothing more arrives, and the last frame that leaves has to ask.
    src.context("queue has no src pad")?.add_probe(gst::PadProbeType::BUFFER, move |pad, _| {
        if let Some(queue) = pad.parent_element()
            && lock(&skipper).asks(waiting(&queue), Instant::now())
        {
            ask();
        }
        gst::PadProbeReturn::Ok
    });
    Ok(queue)
}

/// How many frames are in `queue`.
fn waiting(queue: &gst::Element) -> u32 {
    queue.property("current-level-buffers")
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

    #[test]
    fn a_keyframe_is_asked_for_once_there_is_room_until_it_comes() {
        let (mut s, start) = (Skipper::default(), Instant::now());
        assert!(!s.asks(0, start), "nothing is being skipped");
        assert!(s.skips(false, MAX_WAITING));
        assert!(!s.asks(MAX_WAITING, start), "it would be skipped too");
        assert!(s.asks(CAUGHT_UP, start));
        assert!(!s.asks(0, start + ASK_EVERY / 2), "it may be on its way");
        assert!(s.asks(0, start + ASK_EVERY), "it may be lost");
        assert!(!s.skips(true, 0));
        assert!(!s.asks(0, start + ASK_EVERY * 9));
        // The next time is a new one.
        assert!(s.skips(false, MAX_WAITING));
        assert!(s.asks(0, start + ASK_EVERY));
    }
}
