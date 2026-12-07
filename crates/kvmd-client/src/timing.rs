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
        }
    }
}
