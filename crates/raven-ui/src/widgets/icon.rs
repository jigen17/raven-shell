//! Icon widget and its per-panel texture store.
//!
//! An [`Icon`] names an icon-theme entry (or points straight at a file);
//! [`ImageStore`] turns that into pixels on *this* panel's renderer. The
//! store is per-panel because a [`TextureId`] is only meaningful on the
//! [`UiRenderer`] that allocated it — what's shared is the icon index and
//! the on-disk thumbnail cache, not the GPU objects.
//!
//! Decoding never happens here: [`ImageStore::take_pending`] hands work to
//! the shell's worker pool and [`ImageStore::apply`] receives the result,
//! so painting never blocks on a file.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use raven_core::color::Color;
use raven_core::geometry::Rect;
use raven_decode::DecodedImage;
use raven_gfx::{upload_rgba, DrawList, GfxContext, TextureId, UiRenderer};

use super::image::{Fit, Image};

/// Where an icon's pixels come from.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum IconSource {
    /// A name in the shared XDG icon theme (`Icon=` in a .desktop file, or
    /// a freedesktop icon name like `dialog-password`).
    Name(String),
    /// A file on disk, bypassing the theme — wallpaper thumbnails and
    /// album art arrive this way.
    Path(PathBuf),
}

impl From<&str> for IconSource {
    fn from(name: &str) -> Self {
        Self::Name(name.to_string())
    }
}

impl From<String> for IconSource {
    fn from(name: String) -> Self {
        Self::Name(name)
    }
}

impl From<PathBuf> for IconSource {
    fn from(path: PathBuf) -> Self {
        Self::Path(path)
    }
}

impl From<&Path> for IconSource {
    fn from(path: &Path) -> Self {
        Self::Path(path.to_path_buf())
    }
}

/// How a source gets decoded — card art and theme icons want different
/// sizes, filters and SVG handling.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ImageKind {
    /// Card art: longest side [`CARD_MAX`], composited over black, cached
    /// to disk as a PNG so the next open is a small read.
    Card,
    /// Theme icon: longest side [`ICON_MAX`], alpha preserved, SVG
    /// rasterised — never flattened, it sits on a coloured tile.
    Icon,
}

/// Longest card side — matches the picker's expanded card at hidpi.
pub const CARD_MAX: u32 = 640;
/// Longest icon side — drawn at ~64 logical px, 128 covers hidpi.
pub const ICON_MAX: u32 = 128;

/// One piece of work for a decode worker: what to decode, and where the
/// result should land.
pub struct PendingImage {
    pub source: IconSource,
    pub path: PathBuf,
    pub kind: ImageKind,
}

enum Slot {
    /// Queued, not yet handed to a worker.
    Pending,
    /// Handed out; a worker owns it.
    Loading,
    Ready { tex: TextureId, aspect: f32 },
    /// No file, or the decode failed — don't ask again.
    Failed,
}

/// Per-panel cache from [`IconSource`] to a GPU texture, with the
/// pending/loading lifecycle so a paint never blocks.
///
/// Keeps at most [`ImageStore::cap`] decoded images, evicting the ones not
/// painted for the longest — a thousand-wallpaper library can't pin a
/// thousand textures in VRAM.
pub struct ImageStore {
    kind: ImageKind,
    slots: HashMap<IconSource, Slot>,
    /// Monotonic paint stamp per source, for eviction order.
    touched: HashMap<IconSource, u64>,
    clock: u64,
    cap: usize,
}

impl ImageStore {
    /// Card art (the picker): [`CARD_MAX`] decode, 96 textures resident.
    pub fn cards() -> Self {
        Self::new(ImageKind::Card, 96)
    }

    /// Theme icons (the launcher, the polkit dialog): [`ICON_MAX`] decode,
    /// 512 textures resident — a full app grid fits with room to spare.
    pub fn icons() -> Self {
        Self::new(ImageKind::Icon, 512)
    }

    fn new(kind: ImageKind, cap: usize) -> Self {
        Self {
            kind,
            slots: HashMap::new(),
            touched: HashMap::new(),
            clock: 0,
            cap,
        }
    }

    /// Texture for `source` if it's decoded, and the aspect it was decoded
    /// at. Marks the source painted, pushing it back in the eviction order.
    pub fn get(&mut self, source: &IconSource) -> Option<(TextureId, f32)> {
        self.clock += 1;
        self.touched.insert(source.clone(), self.clock);
        match self.slots.get(source) {
            Some(Slot::Ready { tex, aspect }) => Some((*tex, *aspect)),
            _ => None,
        }
    }

    /// The image for `source` as a ready-to-paint [`Image`], or a missing
    /// one — callers draw a fallback underneath and this lands on top.
    pub fn image(&mut self, source: &IconSource, fit: Fit, tint: Color) -> Image {
        match self.get(source) {
            Some((tex, aspect)) => Image::new(tex, aspect).fit(fit).tint(tint),
            None => Image::missing().fit(fit).tint(tint),
        }
    }

    /// Queue `source` for decoding if it isn't already known. Idempotent:
    /// asking again for a ready or failed source is free. A theme name is
    /// resolved later, in [`take_pending`](Self::take_pending) — a store
    /// that only ever holds paths then never builds the icon index.
    pub fn want(&mut self, source: &IconSource) {
        if !self.slots.contains_key(source) {
            self.slots.insert(source.clone(), Slot::Pending);
        }
    }

    /// How many decodes are in flight on workers right now.
    pub fn loading_count(&self) -> usize {
        self.slots
            .values()
            .filter(|s| matches!(s, Slot::Loading))
            .count()
    }

    /// Did this store hand out `source` to a worker? The shell uses it to
    /// route a finished decode to the one panel that asked for it.
    pub fn owns(&self, source: &IconSource) -> bool {
        matches!(self.slots.get(source), Some(Slot::Loading))
    }

    /// Claim the next decode: marks the slot `Loading` and returns the
    /// source, its resolved file and the decode kind. Picks the
    /// least-recently-painted pending source, so the cards on screen fill
    /// in before the tails.
    ///
    /// The icon index is consulted only for a [`Name`](IconSource::Name) —
    /// a store holding wallpaper paths never pays for the theme scan.
    pub fn take_pending(&mut self) -> Option<PendingImage> {
        loop {
            let best = self
                .slots
                .iter()
                .filter(|(_, s)| matches!(s, Slot::Pending))
                .min_by_key(|(src, _)| self.touched.get(*src).copied().unwrap_or(0))
                .map(|(src, _)| src.clone())?;
            self.clock += 1;
            let now = self.clock;
            let path = match &best {
                IconSource::Path(path) => path.clone(),
                IconSource::Name(name) => match raven_decode::global_index().get(name) {
                    Some(path) => path,
                    None => {
                        // Theme never knew the name; skip it and keep looking.
                        self.slots.insert(best, Slot::Failed);
                        continue;
                    }
                },
            };
            self.slots.insert(best.clone(), Slot::Loading);
            self.touched.insert(best.clone(), now);
            return Some(PendingImage {
                source: best,
                path,
                kind: self.kind,
            });
        }
    }

    /// Apply a finished decode: GPU upload on the main thread, then evict
    /// if the cache is over its cap. A source this store never handed out
    /// — a result routed here by mistake, or one addressed to a panel that
    /// has since been torn down — is dropped rather than uploaded.
    pub fn apply(
        &mut self,
        ctx: &GfxContext,
        renderer: &mut UiRenderer,
        source: IconSource,
        result: Result<DecodedImage, String>,
    ) {
        if !matches!(self.slots.get(&source), Some(Slot::Loading)) {
            return;
        }
        let slot = match result {
            Ok(img) => {
                let aspect = img.aspect();
                match upload_rgba(ctx, &img, "image store") {
                    Ok((view, _)) => Slot::Ready {
                        tex: renderer.register_texture(&view),
                        aspect,
                    },
                    Err(e) => {
                        log::warn!("image upload {}: {e}", source_debug(&source));
                        Slot::Failed
                    }
                }
            }
            Err(e) => {
                log::debug!("image decode {}: {e}", source_debug(&source));
                Slot::Failed
            }
        };
        self.slots.insert(source.clone(), slot);
        self.clock += 1;
        self.touched.insert(source, self.clock);
        self.evict(renderer);
    }

    /// Drop ready textures that haven't been painted recently, once over
    /// the cap. Pending and loading slots are never evicted — a worker
    /// owns them and will call [`apply`].
    fn evict(&mut self, renderer: &mut UiRenderer) {
        while self.slots.len() > self.cap {
            let Some(victim) = self
                .slots
                .iter()
                .filter(|(_, s)| matches!(s, Slot::Ready { .. }))
                .min_by_key(|(src, _)| self.touched.get(*src).copied().unwrap_or(0))
                .map(|(src, _)| src.clone())
            else {
                return;
            };
            if let Some(Slot::Ready { tex, .. }) = self.slots.remove(&victim) {
                renderer.unregister_texture(tex);
            }
            self.touched.remove(&victim);
        }
    }
}

fn source_debug(source: &IconSource) -> String {
    match source {
        IconSource::Name(name) => name.clone(),
        IconSource::Path(path) => path.display().to_string(),
    }
}

/// A themed icon: an [`Image`] behind a name and/or an explicit file.
///
/// Give it a `name` and the store looks it up in the shared XDG icon
/// theme; give it a `source` and that file wins outright, so a caller can
/// override a theme lookup with a specific path without a second widget.
pub struct Icon {
    name: Option<String>,
    source: Option<PathBuf>,
    fit: Fit,
    tint: Color,
}

impl Default for Icon {
    fn default() -> Self {
        Self::new()
    }
}

impl Icon {
    pub fn new() -> Self {
        Self {
            name: None,
            source: None,
            fit: Fit::Contain,
            tint: Color::WHITE,
        }
    }

    /// Look this name up in the icon theme.
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// Draw this file instead — wins over [`name`](Icon::name).
    pub fn source(mut self, path: impl Into<PathBuf>) -> Self {
        self.source = Some(path.into());
        self
    }

    pub fn fit(mut self, fit: Fit) -> Self {
        self.fit = fit;
        self
    }

    pub fn tint(mut self, tint: Color) -> Self {
        self.tint = tint;
        self
    }

    /// The store key: the explicit file if there is one, else the name.
    pub fn key(&self) -> Option<IconSource> {
        if let Some(path) = &self.source {
            return Some(IconSource::Path(path.clone()));
        }
        self.name.as_ref().map(|n| IconSource::Name(n.clone()))
    }

    /// Draw into `rect`, or nothing at all if the icon isn't decoded yet —
    /// so callers can paint a fallback first and let this land on top.
    pub fn paint(&self, list: &mut DrawList, store: &mut ImageStore, rect: Rect) {
        let Some(key) = self.key() else {
            return;
        };
        store.want(&key);
        store.image(&key, self.fit, self.tint).paint(list, rect);
    }

    /// Like [`paint`](Icon::paint), but the icon is centred and shrunk to
    /// fit inside `rect` at its natural aspect.
    pub fn paint_contained(&self, list: &mut DrawList, store: &mut ImageStore, rect: Rect) {
        let Some(key) = self.key() else {
            return;
        };
        store.want(&key);
        store.image(&key, Fit::Contain, self.tint).paint(list, rect);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_source_beats_name() {
        let icon = Icon::new()
            .name("firefox")
            .source("/tmp/override.png");
        assert_eq!(
            icon.key(),
            Some(IconSource::Path(PathBuf::from("/tmp/override.png")))
        );

        let icon = Icon::new().name("firefox");
        assert_eq!(icon.key(), Some(IconSource::Name("firefox".into())));

        assert_eq!(Icon::new().key(), None);
    }

    #[test]
    fn take_pending_is_least_recently_painted_first() {
        let dir = std::env::temp_dir().join(format!("raven-store-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a.png");
        let b = dir.join("b.png");
        std::fs::write(&a, []).unwrap();
        std::fs::write(&b, []).unwrap();

        let mut store = ImageStore::cards();
        let sa = IconSource::Path(a.clone());
        let sb = IconSource::Path(b.clone());
        store.want(&sa);
        store.want(&sb);
        // Paint `b`, so `a` is older and should be handed out first.
        store.get(&sb);
        store.get(&sb);

        let first = store.take_pending().expect("work queued");
        assert_eq!(first.source, sa);
        assert_eq!(first.path, a);
        assert_eq!(first.kind, ImageKind::Card);
        assert_eq!(store.loading_count(), 1);

        let second = store.take_pending().expect("work queued");
        assert_eq!(second.source, sb);
        assert!(store.take_pending().is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn failed_and_ready_sources_are_never_handed_out_again() {
        let mut store = ImageStore::icons();
        // A name the index doesn't know: never handed out, never retried.
        store.want(&IconSource::Name("definitely-not-an-icon".into()));
        assert!(store.take_pending().is_none());

        let dir = std::env::temp_dir().join(format!("raven-store2-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("x.png");
        std::fs::write(&p, []).unwrap();
        let src = IconSource::Path(p.clone());
        store.want(&src);
        let job = store.take_pending().expect("work queued");
        // A decode that failed: stays failed, never re-queued.
        store.slots.insert(job.source, Slot::Failed);
        assert!(store.take_pending().is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
