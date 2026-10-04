//! Seat plumbing: neutral input events plus keysym/button mapping.
//!
//! The app's state implements the sctk seat traits and forwards into
//! `InputState`; draining its events keeps seat boilerplate one-liners.

use smithay_client_toolkit::seat::keyboard::KeyEvent;
use smithay_client_toolkit::seat::keyboard::Keysym;
use smithay_client_toolkit::seat::pointer::{
    AxisScroll, PointerEvent, PointerEventKind, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Escape,
    Enter,
    Space,
    Tab,
    Backspace,
    ArrowLeft,
    ArrowRight,
    ArrowUp,
    ArrowDown,
    PageUp,
    PageDown,
    Home,
    End,
    Char(char),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerButton {
    Left,
    Right,
    Middle,
    Other,
}

#[derive(Clone, Copy, Debug)]
pub enum InputEvent {
    PointerMove { x: f32, y: f32 },
    PointerButton { button: PointerButton, pressed: bool },
    /// Wayland convention: `dy` positive = scroll down, `dx` positive = right.
    Scroll { dx: f32, dy: f32 },
    Key { key: Key, pressed: bool },
}

#[derive(Debug, Default)]
pub struct InputState {
    pub pointer: Option<(f32, f32)>,
}

impl InputState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Map a keyboard press/release into a neutral event.
    pub fn key_event(event: &KeyEvent, pressed: bool) -> Option<InputEvent> {
        map_key(event).map(|key| InputEvent::Key { key, pressed })
    }

    /// Map one pointer frame (may hold several events) into neutral events.
    pub fn pointer_events(&mut self, events: &[PointerEvent]) -> Vec<InputEvent> {
        let mut out = Vec::with_capacity(events.len());
        for ev in events {
            let (x, y) = (ev.position.0 as f32, ev.position.1 as f32);
            match &ev.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                    self.pointer = Some((x, y));
                    out.push(InputEvent::PointerMove { x, y });
                }
                PointerEventKind::Press { button, .. } => {
                    out.push(InputEvent::PointerButton {
                        button: map_button(*button),
                        pressed: true,
                    });
                }
                PointerEventKind::Release { button, .. } => {
                    out.push(InputEvent::PointerButton {
                        button: map_button(*button),
                        pressed: false,
                    });
                }
                PointerEventKind::Axis {
                    horizontal,
                    vertical,
                    ..
                } => {
                    let (dx, dy) = (axis_value(horizontal), axis_value(vertical));
                    if dx != 0.0 || dy != 0.0 {
                        out.push(InputEvent::Scroll { dx, dy });
                    }
                }
                PointerEventKind::Leave { .. } => {}
            }
        }
        out
    }
}

fn axis_value(a: &AxisScroll) -> f32 {
    if a.is_none() {
        0.0
    } else if a.discrete != 0 {
        a.discrete as f32 * 15.0
    } else {
        a.absolute as f32
    }
}

fn map_button(code: u32) -> PointerButton {
    match code {
        BTN_LEFT => PointerButton::Left,
        BTN_RIGHT => PointerButton::Right,
        BTN_MIDDLE => PointerButton::Middle,
        _ => PointerButton::Other,
    }
}

fn map_key(event: &KeyEvent) -> Option<Key> {
    let key = match event.keysym {
        Keysym::Escape => Key::Escape,
        Keysym::Return | Keysym::KP_Enter => Key::Enter,
        Keysym::space => Key::Space,
        Keysym::Tab => Key::Tab,
        Keysym::BackSpace => Key::Backspace,
        Keysym::Left => Key::ArrowLeft,
        Keysym::Right => Key::ArrowRight,
        Keysym::Up => Key::ArrowUp,
        Keysym::Down => Key::ArrowDown,
        Keysym::Page_Up => Key::PageUp,
        Keysym::Page_Down => Key::PageDown,
        Keysym::Home => Key::Home,
        Keysym::End => Key::End,
        _ => {
            return event
                .utf8
                .as_deref()
                .and_then(|s| s.chars().next())
                .filter(|c| !c.is_control())
                .map(Key::Char);
        }
    };
    Some(key)
}
