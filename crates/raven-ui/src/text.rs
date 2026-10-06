//! Text: font loading, a shared glyph atlas, and single-line layout/draw.
//!
//! amane-style globals: one lazily built renderer behind a `thread_local`,
//! reachable from any widget without plumbing it through draw signatures.
//! Widgets call [`width`] / [`draw`]; the render loop calls [`flush`] before
//! submitting the frame so atlas uploads land before the pass runs.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;

use raven_core::color::Color;
use raven_core::geometry::Rect;
use raven_gfx::{DrawList, TextureId, UiRenderer};

const ATLAS_START: u32 = 1024;
const ATLAS_MAX: u32 = 4096;
const PAD: u32 = 1;

const SYSTEM_FONTS: &[&str] = &[
    "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
    "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
    "/usr/share/fonts/truetype/lato/Lato-Regular.ttf",
    "/usr/share/fonts/truetype/droid/DroidSans.ttf",
    "/usr/share/fonts/truetype/ubuntu/Ubuntu-R.ttf",
    "/usr/share/fonts/truetype/freefont/FreeSans.ttf",
    "/usr/share/fonts/TTF/DejaVuSans.ttf",
    "/usr/share/fonts/DejaVuSans.ttf",
];

#[derive(Clone, Copy)]
struct Glyph {
    uv: [f32; 4],
    w: f32,
    h: f32,
    left: f32,
    top: f32,
    advance: f32,
}

struct State {
    font: fontdue::Font,
    atlas_w: u32,
    atlas_h: u32,
    pixels: Vec<u8>,
    pen_x: u32,
    pen_y: u32,
    row_h: u32,
    glyphs: HashMap<(char, u16), Glyph>,
    kerns: HashMap<(char, char, u16), f32>,
    tex: Option<TextureId>,
    /// Bumped on every atlas mutation; `flush` re-uploads a renderer only
    /// when it last saw an older version (multiple renderers share this
    /// one atlas — see TextureId::SHARED).
    version: u64,
    uploaded: HashMap<u64, u64>,
    no_tex_logged: bool,
}

impl State {
    fn load() -> Option<State> {
        let bytes = load_font_bytes()?;
        let font = fontdue::Font::from_bytes(bytes, fontdue::FontSettings::default()).ok()?;
        let side = ATLAS_START;
        Some(State {
            font,
            atlas_w: side,
            atlas_h: side,
            pixels: vec![0; (side * side * 4) as usize],
            pen_x: PAD,
            pen_y: PAD,
            row_h: 0,
            glyphs: HashMap::new(),
            kerns: HashMap::new(),
            tex: None,
            version: 0,
            uploaded: HashMap::new(),
            no_tex_logged: false,
        })
    }

    /// Shelf-pack `bitmap` into the atlas; grows (and repacks) when full.
    fn pack_glyph(&mut self, ch: char, px: f32, key: (char, u16)) {
        let (m, bitmap) = self.font.rasterize(ch, px);
        let advance = m.advance_width;
        if m.width == 0 || m.height == 0 {
            self.glyphs.insert(key, Glyph {
                uv: [0.0; 4],
                w: 0.0,
                h: 0.0,
                left: m.xmin as f32,
                top: 0.0,
                advance,
            });
            return;
        }
        let (w, h) = (m.width as u32, m.height as u32);
        let mut placed = self.place(w, h);
        if placed.is_none() && self.grow() {
            placed = self.place(w, h);
        }
        match placed {
            Some((x, y)) => {
                self.blit(x, y, w, h, &bitmap);
                self.version += 1;
                let (aw, ah) = (self.atlas_w as f32, self.atlas_h as f32);
                self.glyphs.insert(key, Glyph {
                    uv: [x as f32 / aw, y as f32 / ah, (x + w) as f32 / aw, (y + h) as f32 / ah],
                    w: w as f32,
                    h: h as f32,
                    left: m.xmin as f32,
                    top: (m.ymin + m.height as i32) as f32,
                    advance,
                });
            }
            None => {
                self.glyphs.insert(key, Glyph {
                    uv: [0.0; 4],
                    w: 0.0,
                    h: 0.0,
                    left: m.xmin as f32,
                    top: 0.0,
                    advance,
                });
            }
        }
    }

    fn place(&mut self, w: u32, h: u32) -> Option<(u32, u32)> {
        if self.pen_x + w + PAD > self.atlas_w {
            self.pen_x = PAD;
            self.pen_y += self.row_h;
            self.row_h = 0;
        }
        if self.pen_y + h + PAD > self.atlas_h {
            return None;
        }
        let pos = (self.pen_x, self.pen_y);
        self.pen_x += w + PAD;
        self.row_h = self.row_h.max(h + PAD);
        Some(pos)
    }

    fn grow(&mut self) -> bool {
        if self.atlas_h >= ATLAS_MAX {
            return false;
        }
        let keys: Vec<(char, u16)> = self.glyphs.keys().copied().collect();
        self.atlas_w *= 2;
        self.atlas_h *= 2;
        self.pixels = vec![0; (self.atlas_w * self.atlas_h * 4) as usize];
        self.pen_x = PAD;
        self.pen_y = PAD;
        self.row_h = 0;
        self.glyphs.clear();
        for (ch, px_u16) in keys {
            let px = px_u16 as f32;
            let (m, bitmap) = self.font.rasterize(ch, px);
            if m.width == 0 || m.height == 0 {
                continue;
            }
            let (w, h) = (m.width as u32, m.height as u32);
            if let Some((x, y)) = self.place(w, h) {
                self.blit(x, y, w, h, &bitmap);
                let (aw, ah) = (self.atlas_w as f32, self.atlas_h as f32);
                self.glyphs.insert((ch, px_u16), Glyph {
                    uv: [x as f32 / aw, y as f32 / ah, (x + w) as f32 / aw, (y + h) as f32 / ah],
                    w: w as f32,
                    h: h as f32,
                    left: m.xmin as f32,
                    top: (m.ymin + m.height as i32) as f32,
                    advance: m.advance_width,
                });
            }
        }
        self.version += 1;
        true
    }

    fn blit(&mut self, x: u32, y: u32, w: u32, h: u32, bitmap: &[u8]) {
        for row in 0..h {
            let src = (row * w) as usize;
            let dst = (((y + row) * self.atlas_w + x) * 4) as usize;
            for col in 0..w {
                let v = bitmap[src + col as usize];
                let d = dst + col as usize * 4;
                self.pixels[d] = v;
                self.pixels[d + 1] = v;
                self.pixels[d + 2] = v;
                self.pixels[d + 3] = v;
            }
        }
    }

    /// Packed glyph for `ch` at `px`, rasterizing on first use. One map hit
    /// on the hot path.
    fn ensure_glyph(&mut self, ch: char, px: f32) -> Option<Glyph> {
        let key = (ch, px.round().clamp(0.0, u16::MAX as f32) as u16);
        if let Some(&g) = self.glyphs.get(&key) {
            return Some(g);
        }
        self.pack_glyph(ch, px, key);
        self.glyphs.get(&key).copied()
    }

    /// Kerning between two glyphs, memoized per pair and size so layout
    /// loops don't re-query the font for pairs they've already measured.
    fn kern(&mut self, a: char, b: char, px: f32) -> f32 {
        let key = (a, b, px.round().clamp(0.0, u16::MAX as f32) as u16);
        if let Some(&v) = self.kerns.get(&key) {
            return v;
        }
        let v = self.font.horizontal_kern(a, b, px).unwrap_or(0.0);
        self.kerns.insert(key, v);
        v
    }

    fn ascent(&self, px: f32) -> f32 {
        self.font
            .horizontal_line_metrics(px)
            .map_or(px * 0.8, |m| m.ascent)
    }
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() && !TRIED.with(|t| t.replace(true)) {
            *slot = State::load();
            if slot.is_none() {
                log::warn!("text: no usable font found; text will not render");
            }
        }
        slot.as_mut().map(f)
    })
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    static TRIED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn load_font_bytes() -> Option<Vec<u8>> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    let mut roots = vec![PathBuf::from("assets/fonts")];
    if let Ok(manifest) = std::env::var("CARGO_MANIFEST_DIR") {
        roots.push(PathBuf::from(manifest).join("../../assets/fonts"));
    }
    for root in roots {
        if let Ok(dir) = std::fs::read_dir(&root) {
            let mut files: Vec<PathBuf> = dir
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    matches!(
                        p.extension().and_then(|e| e.to_str()),
                        Some("ttf") | Some("otf") | Some("ttc")
                    )
                })
                .collect();
            files.sort();
            candidates.extend(files);
        }
    }
    candidates.extend(SYSTEM_FONTS.iter().map(PathBuf::from));
    candidates.into_iter().find_map(|p| std::fs::read(p).ok())
}

/// Advance width of one line in px at `px` font size.
pub fn width(text: &str, px: f32) -> f32 {
    with(|st| {
        let mut pen = 0.0;
        let mut prev: Option<char> = None;
        for ch in text.chars() {
            if ch == '\n' {
                break;
            }
            let Some(g) = st.ensure_glyph(ch, px) else {
                continue;
            };
            if let Some(p) = prev {
                pen += st.kern(p, ch, px);
            }
            pen += g.advance;
            prev = Some(ch);
        }
        pen
    })
    .unwrap_or(0.0)
}

/// Draw one line with its top-left corner at `(x, y)`.
pub fn draw(list: &mut DrawList, text: &str, x: f32, y: f32, px: f32, color: Color) {
    with(|st| {
        let Some(tex) = st.tex else {
            if !st.no_tex_logged {
                st.no_tex_logged = true;
                log::info!("text draw: atlas not uploaded yet (skipping '{}')", text);
            }
            return;
        };
        let baseline = y + st.ascent(px);
        let mut pen = x;
        let mut prev: Option<char> = None;
        for ch in text.chars() {
            if ch == '\n' {
                break;
            }
            if let Some(p) = prev {
                pen += st.kern(p, ch, px);
            }
            let Some(g) = st.ensure_glyph(ch, px) else {
                continue;
            };
            if g.w > 0.0 && g.h > 0.0 {
                list.glyph(tex, Rect::new(pen + g.left, baseline - g.top, g.w, g.h), g.uv, color);
            }
            pen += g.advance;
            prev = Some(ch);
        }
    });
}

/// Upload the atlas to `renderer` when it holds an older version than the
/// shared state. Every surface's renderer flushes before it renders, so
/// each one converges on the current atlas at slot [`TextureId::SHARED`]
/// without the others having to know about it. Call once per frame before
/// the UI pass renders.
pub fn flush(renderer: &mut UiRenderer) {
    with(|st| {
        if st.uploaded.get(&renderer.rid()) == Some(&st.version) {
            return;
        }
        let id = renderer.upsert_rgba(
            Some(TextureId::SHARED),
            "text atlas",
            st.atlas_w,
            st.atlas_h,
            &st.pixels,
        );
        st.tex = Some(id);
        st.uploaded.insert(renderer.rid(), st.version);
        log::debug!(
            "text flush: atlas {}x{} uploaded (glyphs={}) id={:?}",
            st.atlas_w,
            st.atlas_h,
            st.glyphs.len(),
            id
        );
    });
}

/// Pack + upload `sample` now so later frames can draw it without a
/// one-frame gap (call when a surface that shows text opens).
pub fn prewarm(renderer: &mut UiRenderer, sample: &str, px: f32) {
    with(|st| {
        let mut prev: Option<char> = None;
        for ch in sample.chars() {
            if let Some(p) = prev {
                let _ = st.kern(p, ch, px);
            }
            let _ = st.ensure_glyph(ch, px);
            prev = Some(ch);
        }
    });
    flush(renderer);
}
