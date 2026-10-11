//! Immediate-mode interaction state: one `Ui` per surface, fed events from
//! the shell each frame; widgets read it and report clicks/changes.

pub mod button;
pub mod icon;
pub mod image;
pub mod list;
pub mod progress;
pub mod slider;
pub mod text_input;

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
/// Exactly one widget id owns the press at a time; focus is a single slot
/// claimed through [`Ui::focus`] and read back through [`Ui::is_focused`].
pub struct Ui {
    pub pointer: Point,
    pub held: bool,
    pub scroll: f32,
    pressed: bool,
    released: bool,
    keys: Vec<Key>,
    active: Option<u64>,
    focused: Option<u64>,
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
            focused: None,
        }
    }

    /// Clear per-frame edges; call once before dispatching the frame's events.
    /// A press whose release was missed (widget gone, event dropped) is let
    /// go here instead of being held forever.
    pub fn begin_frame(&mut self) {
        self.pressed = false;
        self.released = false;
        self.scroll = 0.0;
        self.keys.clear();
        if !self.held {
            self.active = None;
        }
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

    /// Keys that went down this frame, in arrival order.
    pub fn keys(&self) -> &[Key] {
        &self.keys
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

    /// Claim the focus slot for `id`. One slot: focusing steals from
    /// whoever held it.
    pub fn focus(&mut self, id: u64) {
        self.focused = Some(id);
    }

    /// Release the focus slot.
    pub fn blur(&mut self) {
        self.focused = None;
    }

    pub fn is_focused(&self, id: u64) -> bool {
        self.focused == Some(id)
    }
}
