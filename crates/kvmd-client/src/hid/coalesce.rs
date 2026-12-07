//! Coalesces bursts of absolute pointer moves into the latest one.

use crate::hid::event::InputEvent;

/// Holds back the latest absolute move; any other event flushes it first.
#[derive(Debug, Default)]
pub struct Coalescer {
    pending: Option<InputEvent>,
}

impl Coalescer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Queues an absolute move (replacing any pending one), or returns the pending move
    /// followed by `ev` for any other event.
    pub fn push(&mut self, ev: InputEvent) -> Vec<InputEvent> {
        match ev {
            InputEvent::MoveAbs { .. } => {
                self.pending = Some(ev);
                Vec::new()
            }
            other => {
                let mut out: Vec<InputEvent> = self.pending.take().into_iter().collect();
                out.push(other);
                out
            }
        }
    }

    /// Returns and clears the pending absolute move, if any.
    pub fn flush(&mut self) -> Option<InputEvent> {
        self.pending.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hid::event::{InputEvent, MouseButton};

    #[test]
    fn keeps_only_latest_move_and_flushes_before_other_events() {
        use InputEvent::*;
        let mut c = Coalescer::new();
        assert_eq!(c.push(MoveAbs { x: 1, y: 1 }), vec![]);
        assert_eq!(c.push(MoveAbs { x: 2, y: 2 }), vec![]);
        assert_eq!(c.flush(), Some(MoveAbs { x: 2, y: 2 }));
        assert_eq!(c.flush(), None);
        c.push(MoveAbs { x: 3, y: 3 });
        assert_eq!(
            c.push(Button { button: MouseButton::Left, pressed: true }),
            vec![MoveAbs { x: 3, y: 3 }, Button { button: MouseButton::Left, pressed: true }]
        );
        assert_eq!(c.push(Key { code: "KeyA", pressed: true }), vec![Key { code: "KeyA", pressed: true }]);
    }
}
