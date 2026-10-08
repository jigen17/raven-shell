//! [`LayerOpts`]: a pure description of how a layer surface should look.

use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer, LayerSurface};

/// What a layer surface should look like.
#[derive(Debug, Clone)]
pub struct LayerOpts {
    pub layer: Layer,
    pub namespace: String,
    /// (0, 0) + full anchor = exactly the output size (wallpaper style).
    pub size: (u32, u32),
    pub anchor: Anchor,
    /// -1 ignores other surfaces' zones; panels use their height to push
    /// clients down.
    pub exclusive_zone: i32,
    pub keyboard: KeyboardInteractivity,
    /// top, right, bottom, left.
    pub margin: Option<(i32, i32, i32, i32)>,
}

impl LayerOpts {
    pub(super) const FULL_ANCHOR: Anchor = Anchor::TOP
        .union(Anchor::BOTTOM)
        .union(Anchor::LEFT)
        .union(Anchor::RIGHT);

    // ---- presets ---------------------------------------------------------

    /// Fullscreen layer over the whole output: wallpaper, lock backdrop.
    pub fn fullscreen(layer: Layer, namespace: &str) -> Self {
        Self::base(layer, namespace, (0, 0), Self::FULL_ANCHOR, -1)
    }

    /// Edge strip: status bar, dock. `height` claims that much space.
    pub fn edge(layer: Layer, namespace: &str, anchor: Anchor, height: u32) -> Self {
        Self::base(layer, namespace, (0, height), anchor, height as i32)
    }

    /// Centered fixed-size surface: launcher, picker, OSD popups.
    pub fn popup(layer: Layer, namespace: &str, size: (u32, u32)) -> Self {
        Self::base(layer, namespace, size, Anchor::empty(), 0)
    }

    fn base(layer: Layer, namespace: &str, size: (u32, u32), anchor: Anchor, zone: i32) -> Self {
        Self {
            layer,
            namespace: namespace.to_string(),
            size,
            anchor,
            exclusive_zone: zone,
            keyboard: KeyboardInteractivity::None,
            margin: None,
        }
    }

    // ---- builder-style tweaks -------------------------------------------

    pub fn with_keyboard(mut self, keyboard: KeyboardInteractivity) -> Self {
        self.keyboard = keyboard;
        self
    }

    pub fn with_margin(mut self, top: i32, right: i32, bottom: i32, left: i32) -> Self {
        self.margin = Some((top, right, bottom, left));
        self
    }

    // ---- applying --------------------------------------------------------

    /// Apply every field to a layer surface (does not commit).
    pub fn apply(&self, surface: &LayerSurface) {
        surface.set_size(self.size.0, self.size.1);
        surface.set_anchor(self.anchor);
        surface.set_exclusive_zone(self.exclusive_zone);
        surface.set_keyboard_interactivity(self.keyboard);
        if let Some((top, right, bottom, left)) = self.margin {
            surface.set_margin(top, right, bottom, left);
        }
    }
}
