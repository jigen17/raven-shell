//! Point, Size, Rect, Insets — f32 for layout, u32 variants for pixels.

#[derive(Clone, Copy, Debug, PartialEq, Default)]
#[repr(C)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

impl Point {
    pub const ZERO: Self = Self { x: 0.0, y: 0.0 };

    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    pub fn lerp(a: Self, b: Self, t: f32) -> Self {
        Self {
            x: a.x + (b.x - a.x) * t,
            y: a.y + (b.y - a.y) * t,
        }
    }

    pub fn to_px(self) -> PxPoint {
        PxPoint::new(self.x.round() as u32, self.y.round() as u32)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Default)]
#[repr(C)]
pub struct Size {
    pub w: f32,
    pub h: f32,
}

impl Size {
    pub const ZERO: Self = Self { w: 0.0, h: 0.0 };

    pub const fn new(w: f32, h: f32) -> Self {
        Self { w, h }
    }

    pub fn area(self) -> f32 {
        self.w * self.h
    }

    pub fn aspect(self) -> f32 {
        if self.h == 0.0 {
            0.0
        } else {
            self.w / self.h
        }
    }

    pub fn to_px(self) -> PxSize {
        PxSize::new(self.w.round() as u32, self.h.round() as u32)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Default)]
#[repr(C)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const ZERO: Self = Self {
        x: 0.0,
        y: 0.0,
        w: 0.0,
        h: 0.0,
    };

    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub const fn from_pos_size(pos: Point, size: Size) -> Self {
        Self {
            x: pos.x,
            y: pos.y,
            w: size.w,
            h: size.h,
        }
    }

    pub fn size(self) -> Size {
        Size::new(self.w, self.h)
    }

    pub fn right(self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(self) -> f32 {
        self.y + self.h
    }

    pub fn center(self) -> Point {
        Point::new(self.x + self.w * 0.5, self.y + self.h * 0.5)
    }

    pub fn contains(self, p: Point) -> bool {
        p.x >= self.x && p.x < self.right() && p.y >= self.y && p.y < self.bottom()
    }

    pub fn intersects(self, other: Rect) -> bool {
        self.x < other.right()
            && other.x < self.right()
            && self.y < other.bottom()
            && other.y < self.bottom()
    }

    pub fn intersection(self, other: Rect) -> Option<Rect> {
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = self.right().min(other.right());
        let y1 = self.bottom().min(other.bottom());
        if x1 > x0 && y1 > y0 {
            Some(Rect::new(x0, y0, x1 - x0, y1 - y0))
        } else {
            None
        }
    }

    pub fn translate(self, dx: f32, dy: f32) -> Self {
        Self {
            x: self.x + dx,
            y: self.y + dy,
            ..self
        }
    }

    pub fn inflate(self, insets: Insets) -> Self {
        Self {
            x: self.x - insets.left,
            y: self.y - insets.top,
            w: self.w + insets.horizontal(),
            h: self.h + insets.vertical(),
        }
    }

    pub fn shrink(self, insets: Insets) -> Self {
        self.inflate(Insets {
            top: -insets.top,
            right: -insets.right,
            bottom: -insets.bottom,
            left: -insets.left,
        })
    }

    pub fn centered_in(self, outer: Rect) -> Self {
        Self {
            x: outer.x + (outer.w - self.w) * 0.5,
            y: outer.y + (outer.h - self.h) * 0.5,
            ..self
        }
    }

    pub fn to_px(self) -> PxRect {
        PxRect::new(
            self.x.round() as u32,
            self.y.round() as u32,
            self.w.round() as u32,
            self.h.round() as u32,
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[repr(C)]
pub struct PxPoint {
    pub x: u32,
    pub y: u32,
}

impl PxPoint {
    pub const ZERO: Self = Self { x: 0, y: 0 };

    pub const fn new(x: u32, y: u32) -> Self {
        Self { x, y }
    }

    pub fn to_f32(self) -> Point {
        Point::new(self.x as f32, self.y as f32)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[repr(C)]
pub struct PxSize {
    pub w: u32,
    pub h: u32,
}

impl PxSize {
    pub const ZERO: Self = Self { w: 0, h: 0 };

    pub const fn new(w: u32, h: u32) -> Self {
        Self { w, h }
    }

    pub fn to_f32(self) -> Size {
        Size::new(self.w as f32, self.h as f32)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[repr(C)]
pub struct PxRect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

impl PxRect {
    pub const ZERO: Self = Self {
        x: 0,
        y: 0,
        w: 0,
        h: 0,
    };

    pub const fn new(x: u32, y: u32, w: u32, h: u32) -> Self {
        Self { x, y, w, h }
    }

    pub fn right(self) -> u32 {
        self.x.saturating_add(self.w)
    }

    pub fn bottom(self) -> u32 {
        self.y.saturating_add(self.h)
    }

    pub fn contains(self, p: PxPoint) -> bool {
        p.x >= self.x && p.x < self.right() && p.y >= self.y && p.y < self.bottom()
    }

    pub fn intersection(self, other: PxRect) -> Option<PxRect> {
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = self.right().min(other.right());
        let y1 = self.bottom().min(other.bottom());
        if x1 > x0 && y1 > y0 {
            Some(PxRect::new(x0, y0, x1 - x0, y1 - y0))
        } else {
            None
        }
    }

    pub fn to_f32(self) -> Rect {
        Rect::new(
            self.x as f32,
            self.y as f32,
            self.w as f32,
            self.h as f32,
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Insets {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

impl Insets {
    pub const ZERO: Self = Self {
        top: 0.0,
        right: 0.0,
        bottom: 0.0,
        left: 0.0,
    };

    pub const fn uniform(all: f32) -> Self {
        Self {
            top: all,
            right: all,
            bottom: all,
            left: all,
        }
    }

    pub const fn new(top: f32, right: f32, bottom: f32, left: f32) -> Self {
        Self {
            top,
            right,
            bottom,
            left,
        }
    }

    pub fn horizontal(self) -> f32 {
        self.left + self.right
    }

    pub fn vertical(self) -> f32 {
        self.top + self.bottom
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rect_hit_and_overlap() {
        let r = Rect::new(10.0, 10.0, 100.0, 50.0);
        assert!(r.contains(Point::new(10.0, 10.0)));
        assert!(!r.contains(Point::new(110.0, 10.0)));
        assert!(r.intersects(Rect::new(100.0, 50.0, 10.0, 10.0)));
        assert!(!r.intersects(Rect::new(111.0, 61.0, 10.0, 10.0)));
        let hit = r.intersection(Rect::new(50.0, 0.0, 200.0, 20.0)).unwrap();
        assert_eq!(hit, Rect::new(50.0, 10.0, 60.0, 10.0));
    }

    #[test]
    fn rect_centers_and_inflate() {
        let r = Rect::new(0.0, 0.0, 100.0, 60.0);
        assert_eq!(r.center(), Point::new(50.0, 30.0));
        let p = r.shrink(Insets::uniform(10.0));
        assert_eq!(p, Rect::new(10.0, 10.0, 80.0, 40.0));
        let c = Rect::new(0.0, 0.0, 10.0, 10.0).centered_in(r);
        assert_eq!(c, Rect::new(45.0, 25.0, 10.0, 10.0));
    }

    #[test]
    fn px_round_trip() {
        let r = Rect::new(1.4, 2.6, 3.5, 4.49);
        assert_eq!(r.to_px(), PxRect::new(1, 3, 4, 4));
        assert_eq!(PxRect::new(1, 2, 3, 4).to_f32(), Rect::new(1.0, 2.0, 3.0, 4.0));
    }
}
