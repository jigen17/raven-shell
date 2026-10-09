//! Declarative widget tree — amane's widget creation style, adapted to
//! raven's retained panels: typestate builders (`Rectangle::new().width(..).height(..)`),
//! a `Widget` trait, and a measure/place engine behind `Row` and `Column`.
//!
//! Panels build a tree per paint (a handful of nodes — nothing per-frame
//! survives; the panel's own state does), ask it for areas when hit-testing,
//! and draw it when presenting. Layout math lives here once instead of as
//! magic offsets in every panel.

use std::borrow::Cow;

use raven_core::color::Color;
use raven_core::geometry::Rect;
use raven_gfx::DrawList;

use crate::text;
use crate::theme::Theme;

/// How much room a widget wants along one axis.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Size {
    Fixed(f32),
    /// Stretch into whatever the parent hands down (leftover space, split
    /// evenly with the other `Parent` children on the same axis).
    Parent,
}

impl Size {
    fn resolve(self, parent: f32) -> f32 {
        match self {
            Size::Fixed(px) => px,
            Size::Parent => parent,
        }
    }
}

impl From<f32> for Size {
    fn from(px: f32) -> Self {
        Size::Fixed(px)
    }
}

/// Cross-axis alignment of children inside a flow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Align {
    #[default]
    Start,
    Center,
    End,
}

impl Align {
    fn offset(self, spare: f32) -> f32 {
        match self {
            Align::Start => 0.0,
            Align::Center => spare * 0.5,
            Align::End => spare,
        }
    }
}

/// Main-axis distribution of children inside a flow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Justify {
    #[default]
    Start,
    Center,
    End,
    /// First child at the start, last at the end, even space between.
    SpaceBetween,
}

impl Justify {
    /// `(lead, spread-per-gap)` carved out of the free space.
    fn spread(self, free: f32, n: usize) -> (f32, f32) {
        match self {
            Justify::Start => (0.0, 0.0),
            Justify::Center => (free * 0.5, 0.0),
            Justify::End => (free, 0.0),
            Justify::SpaceBetween if n > 1 => (0.0, free / (n - 1) as f32),
            Justify::SpaceBetween => (0.0, 0.0),
        }
    }
}

/// One node of the tree: how big it wants to be, how it draws itself into
/// an area, and (containers only) where its children land.
pub trait Widget {
    fn width(&self) -> Size;
    fn height(&self) -> Size;
    fn draw(&self, list: &mut DrawList, theme: &Theme, area: Rect);
    /// Where each direct child landed inside `area`; leaves return none.
    /// Panels walk this to locate interactive parts of a declarative tree.
    fn place(&self, _area: Rect) -> Vec<Rect> {
        Vec::new()
    }
    /// The i-th child (containers only), so a panel can keep walking down
    /// the tree to an interactive leaf's area. Leaves return none.
    fn child_at(&self, _i: usize) -> Option<&dyn Widget> {
        None
    }
}

/// Fixed vertical blank — spacing a `gap` can't express between two nodes.
pub struct Spacer {
    height: f32,
}

impl Spacer {
    pub fn new(height: f32) -> Self {
        Self { height }
    }
}

impl Widget for Spacer {
    fn width(&self) -> Size {
        Size::Parent
    }
    fn height(&self) -> Size {
        Size::Fixed(self.height)
    }
    fn draw(&self, _list: &mut DrawList, _theme: &Theme, _area: Rect) {}
}

const TEXT_LINE: f32 = 1.25;

/// Single line of text, ellipsized to its area at draw time — or a
/// wrapped block when built with [`Text::wrap`]. A line of text occupies
/// `1.25 × font size` of flow height (a wrapped block that many lines).
pub struct Text<'a> {
    content: Cow<'a, str>,
    size: Option<f32>,
    color: Option<Color>,
    align: Align,
    weight: crate::text::Weight,
    font: Option<&'static str>,
    wrap_w: Option<f32>,
    tracking: f32,
}

impl<'a> Text<'a> {
    pub fn new(content: impl Into<Cow<'a, str>>) -> Self {
        Self {
            content: content.into(),
            size: None,
            color: None,
            align: Align::Start,
            weight: crate::text::Weight::Regular,
            font: None,
            wrap_w: None,
            tracking: 0.0,
        }
    }

    pub fn size(mut self, px: f32) -> Self {
        self.size = Some(px);
        self
    }

    pub fn color(mut self, color: impl Into<Color>) -> Self {
        self.color = Some(color.into());
        self
    }

    /// Horizontal placement of the line inside its (usually wider) area.
    pub fn align(mut self, align: Align) -> Self {
        self.align = align;
        self
    }

    /// Type weight — themes pair this with their family.
    pub fn weight(mut self, weight: crate::text::Weight) -> Self {
        self.weight = weight;
        self
    }

    /// Draw in a specific family instead of the theme's (display faces).
    pub fn font(mut self, family: &'static str) -> Self {
        self.font = Some(family);
        self
    }

    /// Word-wrap at `w` px instead of ellipsizing: the block grows to as
    /// many lines as the wrap needs (hard breaks honored).
    pub fn wrap(mut self, w: f32) -> Self {
        self.wrap_w = Some(w);
        self
    }

    /// Letter spacing in px after each glyph (the mockups' tracked labels).
    pub fn tracking(mut self, px: f32) -> Self {
        self.tracking = px;
        self
    }

    fn px(&self) -> f32 {
        self.size.unwrap_or(16.0)
    }

    fn lines(&self, family: &str) -> Vec<Cow<'_, str>> {
        let px = self.px();
        match self.wrap_w {
            Some(w) => text::wrap(&self.content, px, w, family, self.weight)
                .into_iter()
                .map(Cow::Owned)
                .collect(),
            None => vec![Cow::Owned(text::ellipsize(
                &self.content,
                px,
                f32::MAX,
                family,
                self.weight,
            ))],
        }
    }
}

impl Widget for Text<'_> {
    fn width(&self) -> Size {
        Size::Parent
    }
    fn height(&self) -> Size {
        // Wrapped blocks must be built with `.font(theme.font)` — the
        // measure here can only see what the node itself carries.
        let n = self.lines(self.font.unwrap_or("")).len().max(1) as f32;
        Size::Fixed(self.px() * TEXT_LINE * n)
    }
    fn draw(&self, list: &mut DrawList, theme: &Theme, area: Rect) {
        let px = self.size.unwrap_or(theme.font_size);
        let family = self.font.unwrap_or(theme.font);
        let color = self.color.unwrap_or(theme.text);
        let lines = self.lines(family);
        let n = lines.len().max(1) as f32;
        let block = px * TEXT_LINE * n;
        let y0 = area.y + ((area.h - block) * 0.5).max(0.0);
        for (i, line) in lines.iter().enumerate() {
            let content = if self.wrap_w.is_none() {
                text::ellipsize(line, px, area.w, family, self.weight)
            } else {
                line.to_string()
            };
            let tw = text::width_tracked(&content, px, family, self.weight, self.tracking);
            let x = match self.align {
                Align::Start => area.x,
                Align::Center => area.x + (area.w - tw) * 0.5,
                Align::End => area.x + (area.w - tw).max(0.0),
            };
            text::draw_tracked(
                list,
                &content,
                x,
                y0 + i as f32 * px * TEXT_LINE,
                px,
                color,
                family,
                self.weight,
                self.tracking,
            );
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Direction {
    Row,
    Column,
}

/// The shared engine behind [`Row`] and [`Column`]: children are measured
/// upward (what they need) and placed downward (where they go).
struct Flow<'a> {
    direction: Direction,
    children: Vec<Box<dyn Widget + 'a>>,
    gap: f32,
    justify: Justify,
    align: Align,
    padding: f32,
}

impl<'a> Flow<'a> {
    fn new(direction: Direction) -> Self {
        Self {
            direction,
            children: Vec::new(),
            gap: 0.0,
            justify: Justify::default(),
            align: Align::default(),
            padding: 0.0,
        }
    }

    /// A child's size along the direction the flow grows in.
    fn along(&self, child: &dyn Widget) -> Size {
        match self.direction {
            Direction::Row => child.width(),
            Direction::Column => child.height(),
        }
    }

    /// A child's size across the direction the flow grows in.
    fn across(&self, child: &dyn Widget) -> Size {
        match self.direction {
            Direction::Row => child.height(),
            Direction::Column => child.width(),
        }
    }

    fn gap_total(&self) -> f32 {
        if self.children.is_empty() {
            0.0
        } else {
            self.gap * (self.children.len() - 1) as f32
        }
    }

    /// What the children need with no parent constraint: fixed children
    /// summed along the flow, the widest across it (or `Parent` if any
    /// child stretches that way).
    fn measure(&self, cross: bool) -> Size {
        let mut fixed = 0.0;
        let mut biggest: f32 = 0.0;
        let mut stretch = false;
        for child in &self.children {
            let size = if cross {
                self.across(child.as_ref())
            } else {
                self.along(child.as_ref())
            };
            match size {
                Size::Fixed(px) => {
                    fixed += px;
                    biggest = biggest.max(px);
                }
                Size::Parent => stretch = true,
            }
        }
        if cross {
            return if stretch {
                Size::Parent
            } else {
                Size::Fixed(biggest)
            };
        }
        // Parent children along the flow take their share at place time.
        Size::Fixed(if stretch {
            self.gap_total()
        } else {
            fixed + self.gap_total()
        })
    }

    /// The area with this flow's padding taken off.
    fn inner(&self, area: Rect) -> Rect {
        Rect::new(
            area.x + self.padding,
            area.y + self.padding,
            (area.w - self.padding * 2.0).max(0.0),
            (area.h - self.padding * 2.0).max(0.0),
        )
    }

    /// The share each `Parent` child along the flow gets: what the fixed
    /// children and gaps leave, split evenly.
    fn share(&self, inner: Rect) -> f32 {
        let mut used = self.gap_total();
        let mut filling = 0;
        for child in &self.children {
            match self.along(child.as_ref()) {
                Size::Fixed(px) => used += px,
                Size::Parent => filling += 1,
            }
        }
        if filling == 0 {
            return 0.0;
        }
        let available = match self.direction {
            Direction::Row => inner.w,
            Direction::Column => inner.h,
        };
        (available - used).max(0.0) / filling as f32
    }

    /// Where each child goes, one after another along the flow.
    fn place_in(&self, area: Rect) -> Vec<Rect> {
        let inset = self.inner(area);
        let (available, room) = match self.direction {
            Direction::Row => (inset.w, inset.h),
            Direction::Column => (inset.h, inset.w),
        };
        let share = self.share(inset);

        let mut used = self.gap_total();
        let mut sizes = Vec::with_capacity(self.children.len());
        for child in &self.children {
            let length = self.along(child.as_ref()).resolve(share);
            let thickness = self.across(child.as_ref()).resolve(room);
            used += length;
            sizes.push((length, thickness));
        }

        // Parent children already took the leftover, so this is 0 then;
        // negative when the children overflow (center/end spill past start).
        let free = available - used;
        let (lead, spread) = self.justify.spread(free, self.children.len());
        let step_gap = spread + self.gap;

        let mut current = lead;
        let mut areas = Vec::with_capacity(sizes.len());
        for (length, thickness) in sizes {
            let offset = self.align.offset(room - thickness);
            let rect = match self.direction {
                Direction::Row => {
                    Rect::new(inset.x + current, inset.y + offset, length, thickness)
                }
                Direction::Column => {
                    Rect::new(inset.x + offset, inset.y + current, thickness, length)
                }
            };
            areas.push(rect);
            current += length + step_gap;
        }
        areas
    }

    fn width(&self) -> Size {
        // width is the cross axis for a Column, the main axis for a Row
        self.measure(self.direction == Direction::Column)
    }

    fn height(&self) -> Size {
        self.measure(self.direction == Direction::Row)
    }

    fn draw(&self, list: &mut DrawList, theme: &Theme, area: Rect) {
        for (child, child_area) in self.children.iter().zip(self.place_in(area)) {
            child.draw(list, theme, child_area);
        }
    }
}

/// Horizontal flow. Children fill the width they're given unless their own
/// width is fixed; heights are theirs to declare.
pub struct Row<'a>(Flow<'a>);

impl<'a> Row<'a> {
    pub fn new() -> Self {
        Self(Flow::new(Direction::Row))
    }
    pub fn gap(mut self, gap: f32) -> Self {
        self.0.gap = gap;
        self
    }
    pub fn justify(mut self, justify: Justify) -> Self {
        self.0.justify = justify;
        self
    }
    pub fn align(mut self, align: Align) -> Self {
        self.0.align = align;
        self
    }
    pub fn padding(mut self, padding: f32) -> Self {
        self.0.padding = padding;
        self
    }
    pub fn child<W: Widget + 'a>(mut self, child: W) -> Self {
        self.0.children.push(Box::new(child));
        self
    }
}

impl Default for Row<'_> {
    fn default() -> Self {
        Self::new()
    }
}

impl Widget for Row<'_> {
    fn width(&self) -> Size {
        self.0.width()
    }
    fn height(&self) -> Size {
        self.0.height()
    }
    fn draw(&self, list: &mut DrawList, theme: &Theme, area: Rect) {
        self.0.draw(list, theme, area)
    }
    fn place(&self, area: Rect) -> Vec<Rect> {
        self.0.place_in(area)
    }
}

/// Vertical flow: children stack top to bottom with an optional gap.
pub struct Column<'a>(Flow<'a>);

impl<'a> Column<'a> {
    pub fn new() -> Self {
        Self(Flow::new(Direction::Column))
    }
    pub fn gap(mut self, gap: f32) -> Self {
        self.0.gap = gap;
        self
    }
    pub fn justify(mut self, justify: Justify) -> Self {
        self.0.justify = justify;
        self
    }
    pub fn align(mut self, align: Align) -> Self {
        self.0.align = align;
        self
    }
    pub fn padding(mut self, padding: f32) -> Self {
        self.0.padding = padding;
        self
    }
    pub fn child<W: Widget + 'a>(mut self, child: W) -> Self {
        self.0.children.push(Box::new(child));
        self
    }
}

impl Default for Column<'_> {
    fn default() -> Self {
        Self::new()
    }
}

impl Widget for Column<'_> {
    fn width(&self) -> Size {
        self.0.width()
    }
    fn height(&self) -> Size {
        self.0.height()
    }
    fn draw(&self, list: &mut DrawList, theme: &Theme, area: Rect) {
        self.0.draw(list, theme, area)
    }
    fn place(&self, area: Rect) -> Vec<Rect> {
        self.0.place_in(area)
    }
    fn child_at(&self, i: usize) -> Option<&dyn Widget> {
        self.0.children.get(i).map(|b| b.as_ref())
    }
}

// Typestate builder: `Rectangle::new()` can't be drawn until `.width(..)`
// and `.height(..)` were called — a missing size is a compile error, not a
// zero-sized widget. Order is fixed: width, then height.
pub struct RectangleNeedsWidth;

pub struct RectangleNeedsHeight {
    width: Size,
}

pub struct Rectangle<'a> {
    width: Size,
    height: Size,
    fill: Color,
    radius: f32,
    border_thickness: f32,
    border_color: Color,
    padding: f32,
    /// Cast the preset's elevation shadow (None when the style is flat).
    elevated: bool,
    child: Option<Box<dyn Widget + 'a>>,
}

impl<'a> Rectangle<'a> {
    #[allow(clippy::new_ret_no_self)]
    pub fn new() -> RectangleNeedsWidth {
        RectangleNeedsWidth
    }

    pub fn fill(mut self, fill: impl Into<Color>) -> Self {
        self.fill = fill.into();
        self
    }

    pub fn radius(mut self, radius: f32) -> Self {
        self.radius = radius;
        self
    }

    pub fn border(mut self, thickness: f32, color: impl Into<Color>) -> Self {
        self.border_thickness = thickness;
        self.border_color = color.into();
        self
    }

    /// Lift the card off the desktop with the preset's shadow — Material
    /// drops it, Nothing stays flat (the theme returns none), macOS hugs.
    pub fn elevated(mut self) -> Self {
        self.elevated = true;
        self
    }

    /// Space between the edges and the child, one number for every side.
    pub fn padding(mut self, padding: f32) -> Self {
        self.padding = padding;
        self
    }

    pub fn child<W: Widget + 'a>(mut self, child: W) -> Self {
        self.child = Some(Box::new(child));
        self
    }

    /// The wrapped child, so a panel can keep walking the tree (`place`)
    /// to find the area of an interactive leaf further down.
    pub fn child_widget(&self) -> Option<&dyn Widget> {
        self.child.as_deref()
    }
}

impl RectangleNeedsWidth {
    pub fn width(self, width: impl Into<Size>) -> RectangleNeedsHeight {
        RectangleNeedsHeight {
            width: width.into(),
        }
    }
}

impl RectangleNeedsHeight {
    pub fn height<'a>(self, height: impl Into<Size>) -> Rectangle<'a> {
        Rectangle {
            width: self.width,
            height: height.into(),
            fill: Color::TRANSPARENT,
            radius: 0.0,
            border_thickness: 0.0,
            border_color: Color::TRANSPARENT,
            padding: 0.0,
            elevated: false,
            child: None,
        }
    }
}

impl Widget for Rectangle<'_> {
    fn width(&self) -> Size {
        self.width
    }
    fn height(&self) -> Size {
        self.height
    }
    fn draw(&self, list: &mut DrawList, theme: &Theme, area: Rect) {
        let shadow = if self.elevated {
            theme.shadow_opt()
        } else {
            None
        };
        if shadow.is_some() || self.border_thickness > 0.0 {
            list.panel(
                area,
                self.fill,
                self.radius,
                self.border_thickness,
                self.border_color,
                shadow,
            );
        } else {
            list.fill_rect(area, self.fill, self.radius);
        }
        if let Some(child) = &self.child {
            let inset = Rect::new(
                area.x + self.padding,
                area.y + self.padding,
                (area.w - self.padding * 2.0).max(0.0),
                (area.h - self.padding * 2.0).max(0.0),
            );
            child.draw(list, theme, inset);
        }
    }
    fn place(&self, area: Rect) -> Vec<Rect> {
        match &self.child {
            None => Vec::new(),
            Some(_) => {
                let inset = Rect::new(
                    area.x + self.padding,
                    area.y + self.padding,
                    (area.w - self.padding * 2.0).max(0.0),
                    (area.h - self.padding * 2.0).max(0.0),
                );
                vec![inset]
            }
        }
    }
    fn child_at(&self, i: usize) -> Option<&dyn Widget> {
        match (i, &self.child) {
            (0, Some(child)) => Some(child.as_ref()),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A leaf with declared sizes — layout math never touches pixels.
    struct Block {
        w: Size,
        h: Size,
    }

    impl Block {
        fn fixed(w: f32, h: f32) -> Self {
            Self {
                w: Size::Fixed(w),
                h: Size::Fixed(h),
            }
        }
        fn stretch(h: f32) -> Self {
            Self {
                w: Size::Parent,
                h: Size::Fixed(h),
            }
        }
        fn fill() -> Self {
            Self {
                w: Size::Parent,
                h: Size::Parent,
            }
        }
    }

    impl Widget for Block {
        fn width(&self) -> Size {
            self.w
        }
        fn height(&self) -> Size {
            self.h
        }
        fn draw(&self, _list: &mut DrawList, _theme: &Theme, _area: Rect) {}
    }

    fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect::new(x, y, w, h)
    }

    #[test]
    fn typestate_size_is_required() {
        // This only compiles once width and height were both given.
        let r = Rectangle::new().width(40.0).height(20.0);
        let w: &dyn Widget = &r;
        assert_eq!(w.width(), Size::Fixed(40.0));
        assert_eq!(w.height(), Size::Fixed(20.0));
    }

    #[test]
    fn column_flows_down_with_gap() {
        let col = Column::new()
            .gap(10.0)
            .child(Block::fixed(100.0, 20.0))
            .child(Block::fixed(100.0, 30.0));
        let areas = col.place(rect(0.0, 0.0, 200.0, 200.0));
        assert_eq!(areas[0], rect(0.0, 0.0, 100.0, 20.0));
        assert_eq!(areas[1], rect(0.0, 30.0, 100.0, 30.0));
        // measured need: both heights plus one gap
        assert_eq!(col.height(), Size::Fixed(60.0));
    }

    #[test]
    fn row_flows_right() {
        let row = Row::new()
            .gap(5.0)
            .child(Block::fixed(40.0, 10.0))
            .child(Block::fixed(60.0, 10.0));
        let areas = row.place(rect(10.0, 10.0, 200.0, 50.0));
        assert_eq!(areas[0], rect(10.0, 10.0, 40.0, 10.0));
        assert_eq!(areas[1], rect(55.0, 10.0, 60.0, 10.0));
    }

    #[test]
    fn space_between_pins_both_ends() {
        let col = Column::new()
            .justify(Justify::SpaceBetween)
            .child(Block::fixed(100.0, 20.0))
            .child(Block::fixed(100.0, 30.0));
        let areas = col.place(rect(0.0, 0.0, 200.0, 100.0));
        assert_eq!(areas[0], rect(0.0, 0.0, 100.0, 20.0));
        assert_eq!(areas[1], rect(0.0, 70.0, 100.0, 30.0));
    }

    #[test]
    fn parent_children_split_the_leftover() {
        let col = Column::new().child(Block::fill()).child(Block::fill());
        let areas = col.place(rect(0.0, 0.0, 100.0, 100.0));
        assert_eq!(areas[0], rect(0.0, 0.0, 100.0, 50.0));
        assert_eq!(areas[1], rect(0.0, 50.0, 100.0, 50.0));
    }

    #[test]
    fn padding_insets_the_children() {
        // A stretching child gets what the padding leaves; a fixed one
        // keeps its size (overflow is allowed, like amane).
        let col = Column::new().padding(10.0).child(Block::stretch(20.0));
        let areas = col.place(rect(0.0, 0.0, 100.0, 100.0));
        assert_eq!(areas[0], rect(10.0, 10.0, 80.0, 20.0));
    }

    #[test]
    fn align_end_pushes_across_the_flow() {
        let col = Column::new()
            .align(Align::End)
            .child(Block::fixed(30.0, 10.0));
        let areas = col.place(rect(0.0, 0.0, 100.0, 100.0));
        assert_eq!(areas[0], rect(70.0, 0.0, 30.0, 10.0));
    }

    #[test]
    fn elevated_cards_cast_the_presets_shadow() {
        let card = Rectangle::new()
            .width(100.0)
            .height(50.0)
            .fill(Color::BLACK)
            .border(1.0, Color::WHITE)
            .elevated();
        let shadow_of = |theme: &Theme| {
            let mut list = DrawList::default();
            card.draw(&mut list, theme, rect(0.0, 0.0, 100.0, 50.0));
            match &list.cmds[0] {
                raven_gfx::DrawCmd::Rect(r) => r.shadow,
                other => panic!("expected a rect, got {other:?}"),
            }
        };
        let cast = shadow_of(&Theme::material());
        assert!(cast[3] > 0.0, "the default style casts a shadow");
        assert_eq!(
            shadow_of(&Theme::nothing()),
            [0.0; 4],
            "Nothing is flat — elevated asks, the style decides"
        );
    }

    #[test]
    fn empty_status_spacer_keeps_child_indices() {
        // Panels locate interactive leaves by index — the child count has
        // to be the same whether a status line shows or not.
        let with_status = Column::new()
            .child(Block::fixed(10.0, 10.0))
            .child(Block::fixed(10.0, 10.0));
        let idle = Column::new()
            .child(Block::fixed(10.0, 10.0))
            .child(Spacer::new(0.0));
        assert_eq!(
            with_status.place(rect(0.0, 0.0, 50.0, 50.0)).len(),
            idle.place(rect(0.0, 0.0, 50.0, 50.0)).len()
        );
    }
}
