//! Timing knobs of the sessions, overridable in tests.

use std::time::Duration;

#[derive(Clone, Copy, Debug)]
pub struct Timing {
    pub ping_every: Duration,
    pub move_flush_every: Duration,
    pub backoff_unit: Duration,
    pub stable_after: Duration,
    pub media_max_missed: u32,
    pub input_max_missed: u32,
    pub janus_keepalive: Duration,
    pub first_frame_timeout: Duration,
    pub webrtc_first_frame_timeout: Duration,
    /// How often a WebRTC leg asks for a keyframe between its answer and its first frame.
    pub webrtc_key_every: Duration,
    pub live_nudge_after: Duration,
    /// After a streamer reset, how long before the same stream kind starts again.
    pub streamer_reset_settle: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Timing {
            ping_every: Duration::from_secs(1),
            move_flush_every: Duration::from_millis(10),
            backoff_unit: Duration::from_secs(1),
            stable_after: Duration::from_secs(30),
            media_max_missed: 5,
            input_max_missed: 15,
            janus_keepalive: Duration::from_secs(25),
            first_frame_timeout: Duration::from_secs(5),
            webrtc_first_frame_timeout: Duration::from_secs(10),
            webrtc_key_every: Duration::from_secs(1),
            live_nudge_after: Duration::from_secs(10),
            streamer_reset_settle: Duration::from_secs(3),
        }
    }
}
