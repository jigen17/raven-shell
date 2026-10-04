//! Immediate-mode interaction state: one `Ui` per surface, fed events from
//! the shell each frame; widgets read it and report clicks/changes.

pub mod button;
pub mod list;
pub mod progress;
pub mod slider;

use raven_core::geometry::{Point, Rect};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerButton {
    Left,
    Right,
    Middle,
}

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

#[derive(Clone, Copy, Debug)]
pub enum Event {
    PointerMove(Point),
    PointerDown(Point, PointerButton),
    PointerUp(Point, PointerButton),
    Scroll(f32),
    KeyDown(Key),
    KeyUp(Key),
}

/// Frame-scoped input snapshot with press-capture (hot/active) semantics.
pub struct Ui {
    pub pointer: Point,
    pub held: bool,
    pub scroll: f32,
    pressed: bool,
    released: bool,
    keys: Vec<Key>,
    active: Option<u64>,
}

impl Default for Ui {
    fn default() -> Self {
        Self::new()
    }
}

impl Ui {
    pub fn new() -> Self {
        Self {
            pointer: Point::ZERO,
            held: false,
            scroll: 0.0,
            pressed: false,
            released: false,
            keys: Vec::new(),
            active: None,
        }
    }

    /// Clear per-frame edges; call once before dispatching the frame's events.
    pub fn begin_frame(&mut self) {
        self.pressed = false;
        self.released = false;
        self.scroll = 0.0;
        self.keys.clear();
    }

    pub fn event(&mut self, e: Event) {
        match e {
            Event::PointerMove(p) => self.pointer = p,
            Event::PointerDown(p, _) => {
                self.pointer = p;
                self.pressed = true;
                self.held = true;
            }
            Event::PointerUp(p, _) => {
                self.pointer = p;
                self.released = true;
                self.held = false;
            }
            Event::Scroll(dy) => self.scroll += dy,
            Event::KeyDown(k) => self.keys.push(k),
            Event::KeyUp(_) => {}
        }
    }

    pub fn hovered(&self, rect: Rect) -> bool {
        rect.contains(self.pointer)
    }

    /// Press began this frame.
    pub fn pressed(&self) -> bool {
        self.pressed
    }

    /// Press ended this frame.
    pub fn released(&self) -> bool {
        self.released
    }

    pub fn key_pressed(&self, key: Key) -> bool {
        self.keys.contains(&key)
    }

    /// Capture the press for `id` if the pointer is over `rect` and nothing
    /// else holds it. Returns whether `id` currently owns the press.
    pub fn capture(&mut self, id: u64, rect: Rect) -> bool {
        if self.pressed && self.active.is_none() && rect.contains(self.pointer) {
            self.active = Some(id);
        }
        self.active == Some(id)
    }

    /// Did a press that `id` captured end this frame inside `rect`?
    pub fn click(&mut self, id: u64, rect: Rect) -> bool {
        let clicked = self.released && self.active == Some(id) && rect.contains(self.pointer);
        if self.released && self.active == Some(id) {
            self.active = None;
        }
        clicked
    }

    pub fn is_active(&self, id: u64) -> bool {
        self.active == Some(id)
    }
}
