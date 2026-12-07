//! Binary `/api/ws` input messages (spec §4.3).

/// A mouse button, with the wire names the web UI uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    Back,
    Forward,
}

/// An input event ready to be encoded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InputEvent {
    Key { code: &'static str, pressed: bool },
    Button { button: MouseButton, pressed: bool },
    MoveAbs { x: i16, y: i16 },
    MoveRel { deltas: Vec<(i8, i8)>, squash: bool },
    Wheel { dx: i8, dy: i8 },
}

/// Ping sent as a binary websocket message; the server answers `[0xFF]`.
pub const PING: &[u8] = &[0x00];

impl MouseButton {
    /// The button name the kvmd binary protocol uses.
    pub fn wire_name(self) -> &'static str {
        match self {
            MouseButton::Left => "left",
            MouseButton::Right => "right",
            MouseButton::Middle => "middle",
            MouseButton::Back => "up",
            MouseButton::Forward => "down",
        }
    }

    /// Maps a GDK button number (1-based, as GTK reports it) to a button.
    pub fn from_gdk_button(n: u32) -> Option<MouseButton> {
        match n {
            1 => Some(MouseButton::Left),
            2 => Some(MouseButton::Middle),
            3 => Some(MouseButton::Right),
            8 => Some(MouseButton::Back),
            9 => Some(MouseButton::Forward),
            _ => None,
        }
    }
}

/// Encodes an input event as a binary `/api/ws` message (spec §4.3).
pub fn encode(ev: &InputEvent) -> Vec<u8> {
    match ev {
        InputEvent::Key { code, pressed } => {
            let mut out = vec![1, u8::from(*pressed)];
            out.extend_from_slice(code.as_bytes());
            out
        }
        InputEvent::Button { button, pressed } => {
            let mut out = vec![2, u8::from(*pressed)];
            out.extend_from_slice(button.wire_name().as_bytes());
            out
        }
        InputEvent::MoveAbs { x, y } => {
            let mut out = vec![3];
            out.extend_from_slice(&x.to_be_bytes());
            out.extend_from_slice(&y.to_be_bytes());
            out
        }
        InputEvent::MoveRel { deltas, squash } => {
            let mut out = vec![4, u8::from(*squash)];
            out.extend(deltas.iter().flat_map(|(dx, dy)| [*dx as u8, *dy as u8]));
            out
        }
        InputEvent::Wheel { dx, dy } => vec![5, 0, *dx as u8, *dy as u8],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use InputEvent::*;

    #[test]
    fn encodes_like_the_web_ui() {
        assert_eq!(encode(&Key { code: "KeyA", pressed: true }), [&[1u8, 1][..], &b"KeyA"[..]].concat());
        assert_eq!(encode(&Key { code: "KeyA", pressed: false }), [&[1u8, 0][..], &b"KeyA"[..]].concat());
        assert_eq!(
            encode(&Button { button: MouseButton::Left, pressed: true }),
            [&[2u8, 1][..], &b"left"[..]].concat()
        );
        assert_eq!(encode(&Button { button: MouseButton::Back, pressed: false }), [&[2u8, 0][..], &b"up"[..]].concat());
        assert_eq!(encode(&MoveAbs { x: -32768, y: 32767 }), vec![3, 0x80, 0x00, 0x7F, 0xFF]);
        assert_eq!(encode(&MoveAbs { x: 0, y: -1 }), vec![3, 0, 0, 0xFF, 0xFF]);
        assert_eq!(
            encode(&MoveRel { deltas: vec![(5, -3), (-127, 127)], squash: true }),
            vec![4, 1, 5, 0xFD, 0x81, 0x7F]
        );
        assert_eq!(encode(&Wheel { dx: 0, dy: -5 }), vec![5, 0, 0, 0xFB]);
    }

    #[test]
    fn gdk_buttons() {
        assert_eq!(MouseButton::from_gdk_button(1), Some(MouseButton::Left));
        assert_eq!(MouseButton::from_gdk_button(2), Some(MouseButton::Middle));
        assert_eq!(MouseButton::from_gdk_button(3), Some(MouseButton::Right));
        assert_eq!(MouseButton::from_gdk_button(8), Some(MouseButton::Back));
        assert_eq!(MouseButton::from_gdk_button(9), Some(MouseButton::Forward));
        assert_eq!(MouseButton::from_gdk_button(4), None);
    }

    #[test]
    fn wire_names() {
        assert_eq!(MouseButton::Right.wire_name(), "right");
        assert_eq!(MouseButton::Middle.wire_name(), "middle");
        assert_eq!(MouseButton::Back.wire_name(), "up");
        assert_eq!(MouseButton::Forward.wire_name(), "down");
    }

    #[test]
    fn ping_is_a_zero_byte() {
        assert_eq!(PING, &[0x00]);
    }
}
