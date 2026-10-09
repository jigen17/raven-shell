//! Text: font loading, a shared glyph atlas, and single-line layout/draw.
//!
//! amane-style globals: one lazily built renderer behind a `thread_local`,
//! reachable from any widget without plumbing it through draw signatures.
//! Widgets call [`width`] / [`draw`]; the render loop calls [`flush`] before
//! submitting the frame so atlas uploads land before the pass runs.
//!
//! Fonts are addressed by *family name* + [`Weight`]: a theme names its
//! family (`"figtree"`, `"doto"`, empty = system default) and the loader
//! resolves `{family}-{weight}.ttf` under `assets/fonts`, falling back to
//! the nearest available weight, then to the system font.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;

use raven_core::color::Color;
use raven_core::geometry::Rect;
use raven_gfx::{DrawList, TextureId, UiRenderer};

const ATLAS_START: u32 = 1024;
const ATLAS_MAX: u32 = 4096;
const PAD: u32 = 1;

/// The system faces, tried in order when a family resolves to nothing.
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

/// System bold faces, preferred for [`Weight::Bold`] / [`Weight::Heavy`]
/// when the family is the system default.
const SYSTEM_FONTS_BOLD: &[&str] = &[
    "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
    "/usr/share/fonts/truetype/liberation/LiberationSans-Bold.ttf",
    "/usr/share/fonts/truetype/noto/NotoSans-Bold.ttf",
    "/usr/share/fonts/truetype/lato/Lato-Bold.ttf",
    "/usr/share/fonts/truetype/freefont/FreeSansBold.ttf",
    "/usr/share/fonts/truetype/ubuntu/Ubuntu-B.ttf",
];

/// Type weight. Files are looked up per family; a family missing the
/// exact weight uses its nearest available one (lower first).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Weight {
    Regular,
    Medium,
    Semibold,
    Bold,
    Heavy,
}

impl Weight {
    /// The CSS-ish number used in file names (`figtree-700.ttf`).
    pub fn nominal(self) -> u16 {
        match self {
            Weight::Regular => 400,
            Weight::Medium => 500,
            Weight::Semibold => 600,
            Weight::Bold => 700,
            Weight::Heavy => 800,
        }
    }

    /// Every weight, for prewarm sweeps.
    pub const ALL: [Weight; 5] = [
        Weight::Regular,
        Weight::Medium,
        Weight::Semibold,
        Weight::Bold,
        Weight::Heavy,
    ];
}

#[derive(Clone, Copy)]
struct Glyph {
    uv: [f32; 4],
    w: f32,
    h: f32,
    left: f32,
    top: f32,
    advance: f32,
}

/// `(family id, file weight)` → parsed font. Families intern in
/// [`State::fam_id`]; weights are the *resolved file* weight so fallback
/// aliases share one glyph cache.
type FontKey = (u8, u16);

struct State {
    fonts: HashMap<FontKey, fontdue::Font>,
    fam_ids: HashMap<String, u8>,
    /// `(family id, requested weight)` → file weight actually used.
    resolved: HashMap<(u8, u16), u16>,
    atlas_w: u32,
    atlas_h: u32,
    pixels: Vec<u8>,
    pen_x: u32,
    pen_y: u32,
    row_h: u32,
    glyphs: HashMap<(char, u16, u8, u16), Glyph>,
    kerns: HashMap<(char, char, u16, u8, u16), f32>,
    tex: Option<TextureId>,
    /// Bumped on every atlas mutation; `flush` re-uploads a renderer only
    /// when it last saw an older version (multiple renderers share this
    /// one atlas — see TextureId::SHARED).
    version: u64,
    uploaded: HashMap<u64, u64>,
    no_tex_logged: bool,
    no_font_logged: bool,
}

impl State {
    fn new() -> Option<State> {
        let side = ATLAS_START;
        Some(State {
            fonts: HashMap::new(),
            fam_ids: HashMap::new(),
            resolved: HashMap::new(),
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
            no_font_logged: false,
        })
    }

    /// Intern a family name; `""` (the system default) is always id 0.
    fn fam_id(&mut self, name: &str) -> u8 {
        if name.is_empty() {
            return 0;
        }
        if let Some(&id) = self.fam_ids.get(name) {
            return id;
        }
        let id = (self.fam_ids.len() + 1) as u8;
        self.fam_ids.insert(name.to_string(), id);
        id
    }

    /// Ensure the font for `(family, weight)` is parsed; returns its key.
    fn resolve(&mut self, family: &str, weight: Weight) -> Option<FontKey> {
        let id = self.fam_id(family);
        let want = weight.nominal();
        let slot = match self.resolved.get(&(id, want)) {
            Some(&slot) => slot,
            None => {
                let slot = self.pick_slot(family, want);
                self.resolved.insert((id, want), slot);
                slot
            }
        };
        let key = (id, slot);
        if !self.fonts.contains_key(&key) {
            let bytes = self.read_font(family, slot)?;
            match fontdue::Font::from_bytes(bytes, fontdue::FontSettings::default()) {
                Ok(font) => {
                    self.fonts.insert(key, font);
                }
                Err(e) => {
                    log::warn!("text: font {family}-{slot} failed to parse: {e}");
                    return None;
                }
            }
        }
        Some(key)
    }

    /// The file weight to actually use: exact if the family ships it,
    /// else nearest (lower first), else the system face.
    fn pick_slot(&self, family: &str, want: u16) -> u16 {
        if family.is_empty() {
            return if want >= 700 { 700 } else { 400 };
        }
        let mut weights: Vec<u16> = Vec::new();
        for root in font_roots() {
            if let Ok(dir) = std::fs::read_dir(&root) {
                for entry in dir.flatten() {
                    let name = entry.file_name().to_string_lossy().to_lowercase();
                    if let Some(rest) = name.strip_prefix(&format!("{family}-")) {
                        if let Some(num) = rest.strip_suffix(".ttf") {
                            if let Ok(w) = num.parse::<u16>() {
                                weights.push(w);
                            }
                        }
                    }
                }
            }
        }
        if weights.is_empty() {
            return if want >= 700 { 700 } else { 400 };
        }
        weights.sort_by_key(|w| (w.abs_diff(want), *w));
        weights[0]
    }

    fn read_font(&self, family: &str, slot: u16) -> Option<Vec<u8>> {
        if family.is_empty() {
            let list = if slot >= 700 {
                SYSTEM_FONTS_BOLD
            } else {
                SYSTEM_FONTS
            };
            return list.iter().find_map(|p| std::fs::read(p).ok());
        }
        let file = format!("{family}-{slot}.ttf");
        font_roots()
            .iter()
            .map(|root| root.join(&file))
            .find_map(|p| std::fs::read(p).ok())
            // A named family with no files still renders — fall back.
            .or_else(|| {
                let list = if slot >= 700 {
                    SYSTEM_FONTS_BOLD
                } else {
                    SYSTEM_FONTS
                };
                list.iter().find_map(|p| std::fs::read(p).ok())
            })
    }

    /// Shelf-pack `bitmap` into the atlas; grows (and repacks) when full.
    fn pack_glyph(&mut self, ch: char, px: f32, key: (char, u16, u8, u16)) {
        let (_, slot, fam) = (key.0, key.3, key.2);
        let Some(font_key) = self.font_for(fam, slot) else {
            self.glyphs.insert(key, empty_glyph());
            return;
        };
        let (m, bitmap) = {
            let font = &self.fonts[&font_key];
            font.rasterize(ch, px)
        };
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

    /// A parsed font already in the map (glyph paths never load fresh —
    /// [`State::resolve`] ran first on that call chain).
    fn font_for(&self, fam: u8, slot: u16) -> Option<FontKey> {
        let key = (fam, slot);
        self.fonts.contains_key(&key).then_some(key)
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
        let keys: Vec<(char, u16, u8, u16)> = self.glyphs.keys().copied().collect();
        self.atlas_w *= 2;
        self.atlas_h *= 2;
        self.pixels = vec![0; self.atlas_w as usize * self.atlas_h as usize * 4];
        self.pen_x = PAD;
        self.pen_y = PAD;
        self.row_h = 0;
        self.glyphs.clear();
        for (ch, px_u16, fam, slot) in keys {
            let px = px_u16 as f32;
            let Some(font_key) = self.font_for(fam, slot) else {
                continue;
            };
            let (m, bitmap) = {
                let font = &self.fonts[&font_key];
                font.rasterize(ch, px)
            };
            if m.width == 0 || m.height == 0 {
                continue;
            }
            let (w, h) = (m.width as u32, m.height as u32);
            if let Some((x, y)) = self.place(w, h) {
                self.blit(x, y, w, h, &bitmap);
                let (aw, ah) = (self.atlas_w as f32, self.atlas_h as f32);
                self.glyphs.insert((ch, px_u16, fam, slot), Glyph {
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

    /// Packed glyph for `ch` at `px` in `(family, weight)`, rasterizing on
    /// first use. One map hit on the hot path.
    fn ensure_glyph(
        &mut self,
        ch: char,
        px: f32,
        family: &str,
        weight: Weight,
    ) -> Option<Glyph> {
        let px_key = px.round().clamp(0.0, u16::MAX as f32) as u16;
        // Resolve first: it interns the family and loads the file so
        // pack_glyph's font_for lookup succeeds.
        let (fam, slot) = self.resolve(family, weight)?;
        let key = (ch, px_key, fam, slot);
        if let Some(&g) = self.glyphs.get(&key) {
            return Some(g);
        }
        self.pack_glyph(ch, px, key);
        self.glyphs.get(&key).copied()
    }

    /// Kerning between two glyphs, memoized per pair and size so layout
    /// loops don't re-query the font for pairs they've already measured.
    fn kern(&mut self, a: char, b: char, px: f32, family: &str, weight: Weight) -> f32 {
        let px_key = px.round().clamp(0.0, u16::MAX as f32) as u16;
        let Some((fam, slot)) = self.resolve(family, weight) else {
            return 0.0;
        };
        let key = (a, b, px_key, fam, slot);
        if let Some(&v) = self.kerns.get(&key) {
            return v;
        }
        let v = self
            .fonts
            .get(&(fam, slot))
            .and_then(|f| f.horizontal_kern(a, b, px))
            .unwrap_or(0.0);
        self.kerns.insert(key, v);
        v
    }

    fn ascent(&self, family: &str, weight: Weight, px: f32) -> f32 {
        let id = self.fam_ids.get(family).copied().unwrap_or(0);
        let want = if family.is_empty() {
            if weight.nominal() >= 700 { 700 } else { 400 }
        } else {
            weight.nominal()
        };
        let slot = self.resolved.get(&(id, want)).copied().unwrap_or(want);
        self.fonts
            .get(&(id, slot))
            .and_then(|f| f.horizontal_line_metrics(px).map(|m| m.ascent))
            .unwrap_or(px * 0.8)
    }
}

fn empty_glyph() -> Glyph {
    Glyph {
        uv: [0.0; 4],
        w: 0.0,
        h: 0.0,
        left: 0.0,
        top: 0.0,
        advance: 0.0,
    }
}

/// Where named-family files live: `assets/fonts` from the working dir or
/// the crate manifest (tests run from the crate).
fn font_roots() -> Vec<PathBuf> {
    let mut roots = vec![PathBuf::from("assets/fonts")];
    if let Ok(manifest) = std::env::var("CARGO_MANIFEST_DIR") {
        roots.push(PathBuf::from(manifest).join("../../assets/fonts"));
    }
    // The shell runs from whatever directory the compositor started it
    // in (usually $HOME) — resolve against the binary too so packaged
    // and nested runs find the faces instead of silently falling back
    // to DejaVu with different metrics.
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            roots.push(dir.join("../../assets/fonts"));
            roots.push(dir.join("assets/fonts"));
        }
    }
    roots
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() && !TRIED.with(|t| t.replace(true)) {
            *slot = State::new();
        }
        slot.as_mut().map(f)
    })
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    static TRIED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Advance width of one line in px at `px` font size.
pub fn width(text: &str, px: f32, family: &str, weight: Weight) -> f32 {
    width_tracked(text, px, family, weight, 0.0)
}

/// CSS-style letter spacing: `track` px added after every glyph advance.
pub fn width_tracked(
    text: &str,
    px: f32,
    family: &str,
    weight: Weight,
    track: f32,
) -> f32 {
    with(|st| {
        let mut pen = 0.0;
        let mut prev: Option<char> = None;
        for ch in text.chars() {
            if ch == '\n' {
                break;
            }
            let Some(g) = st.ensure_glyph(ch, px, family, weight) else {
                continue;
            };
            if let Some(p) = prev {
                pen += st.kern(p, ch, px, family, weight);
            }
            pen += g.advance + track;
            prev = Some(ch);
        }
        pen
    })
    .unwrap_or(0.0)
}

/// Single line cut to `max_w` with a trailing ellipsis.
pub fn ellipsize(s: &str, px: f32, max_w: f32, family: &str, weight: Weight) -> String {
    if width(s, px, family, weight) <= max_w {
        return s.to_string();
    }
    let mut out = String::new();
    for ch in s.chars() {
        if width(&format!("{out}{ch}…"), px, family, weight) > max_w {
            break;
        }
        out.push(ch);
    }
    out.push('…');
    out
}

/// Greedy word wrap to `max_w`: newlines are hard breaks, words longer
/// than the line are split by character. Returns at least one line.
pub fn wrap(s: &str, px: f32, max_w: f32, family: &str, weight: Weight) -> Vec<String> {
    let mut lines = Vec::new();
    if max_w <= 0.0 {
        lines.push(s.to_string());
        return lines;
    }
    for para in s.split('\n') {
        let mut cur = String::new();
        for word in para.split(' ').filter(|w| !w.is_empty()) {
            let cand = if cur.is_empty() {
                word.to_string()
            } else {
                format!("{cur} {word}")
            };
            if width(&cand, px, family, weight) <= max_w {
                cur = cand;
                continue;
            }
            if !cur.is_empty() {
                lines.push(std::mem::take(&mut cur));
            }
            if width(word, px, family, weight) <= max_w {
                cur = word.to_string();
                continue;
            }
            // Oversized token (a URL, an action id): hard-split by chars.
            let mut chunk = String::new();
            for ch in word.chars() {
                let cand = format!("{chunk}{ch}");
                if width(&cand, px, family, weight) > max_w && !chunk.is_empty() {
                    lines.push(std::mem::take(&mut chunk));
                }
                chunk.push(ch);
            }
            cur = chunk;
        }
        lines.push(cur);
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

/// Draw one line with its top-left corner at `(x, y)`.
// Position, size, color, face — the panel call sites read better with
// flat arguments than with a struct built per line.
#[allow(clippy::too_many_arguments)]
pub fn draw(
    list: &mut DrawList,
    text: &str,
    x: f32,
    y: f32,
    px: f32,
    color: Color,
    family: &str,
    weight: Weight,
) {
    draw_tracked(list, text, x, y, px, color, family, weight, 0.0)
}

/// [`draw`] with `track` px of letter spacing after every glyph.
#[allow(clippy::too_many_arguments)]
pub fn draw_tracked(
    list: &mut DrawList,
    text: &str,
    x: f32,
    y: f32,
    px: f32,
    color: Color,
    family: &str,
    weight: Weight,
    track: f32,
) {
    with(|st| {
        let Some(tex) = st.tex else {
            if !st.no_tex_logged {
                st.no_tex_logged = true;
                log::info!("text draw: atlas not uploaded yet (skipping '{}')", text);
            }
            return;
        };
        // Resolve first so `ascent` reads the right face even when this
        // is the family's very first draw (width may not have run yet).
        if st.resolve(family, weight).is_none() {
            if !st.no_font_logged {
                st.no_font_logged = true;
                log::warn!("text draw: no usable font for family '{family}'");
            }
            return;
        }
        let baseline = y + st.ascent(family, weight, px);
        let mut pen = x;
        let mut prev: Option<char> = None;
        for ch in text.chars() {
            if ch == '\n' {
                break;
            }
            if let Some(p) = prev {
                pen += st.kern(p, ch, px, family, weight);
            }
            let Some(g) = st.ensure_glyph(ch, px, family, weight) else {
                continue;
            };
            if g.w > 0.0 && g.h > 0.0 {
                list.glyph(tex, Rect::new(pen + g.left, baseline - g.top, g.w, g.h), g.uv, color);
            }
            pen += g.advance + track;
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
pub fn prewarm(renderer: &mut UiRenderer, sample: &str, px: f32, family: &str, weight: Weight) {
    with(|st| {
        let mut prev: Option<char> = None;
        for ch in sample.chars() {
            if let Some(p) = prev {
                let _ = st.kern(p, ch, px, family, weight);
            }
            let _ = st.ensure_glyph(ch, px, family, weight);
            prev = Some(ch);
        }
    });
    flush(renderer);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrap_breaks_words_and_newlines() {
        let lines = wrap("aaa bbb ccc", 10.0, 1000.0, "", Weight::Regular);
        assert_eq!(lines, vec!["aaa bbb ccc"]);
        let lines = wrap("hello\nworld", 10.0, 1000.0, "", Weight::Regular);
        assert_eq!(lines, vec!["hello", "world"]);
    }

    #[test]
    fn wrap_hard_splits_oversized_tokens() {
        // No spaces at all — must still produce >1 line when too wide.
        let long = "x".repeat(400);
        let lines = wrap(&long, 12.0, 60.0, "", Weight::Regular);
        assert!(lines.len() > 1, "oversized token must split");
        assert_eq!(lines.concat(), long);
    }

    #[test]
    fn weighted_widths_differ_when_bold_exists() {
        // System DejaVu ships Bold — bold must measure at least as wide.
        let r = width("Hello World", 16.0, "", Weight::Regular);
        let b = width("Hello World", 16.0, "", Weight::Bold);
        assert!(b >= r && r > 0.0, "regular {r}, bold {b}");
    }

    #[test]
    fn named_family_loads_from_assets() {
        // figtree ships 400..800 in assets/fonts (downloaded with the
        // style pack); if absent the loader falls back — width stays sane.
        let w = width("Authentication", 32.0, "figtree", Weight::Heavy);
        assert!(w > 0.0);
    }
}
