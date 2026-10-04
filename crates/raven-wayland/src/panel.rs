//! Layer-surface configuration shared by the wallpaper daemon and the shell's
//! panels. The app creates the surface via sctk's `LayerShell` and applies a
//! [`LayerOpts`] to it; this keeps the sctk generic bounds out of this crate.

use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer, LayerSurface};

/// What a layer surface should look like.
#[derive(Debug, Clone)]
pub struct LayerOpts {
    pub layer: Layer,
    pub namespace: &'static str,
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
    /// Fullscreen layer over the whole output — wallpaper, lock screen.
    pub fn fullscreen(layer: Layer, namespace: &'static str) -> Self {
        Self {
            layer,
            namespace,
            size: (0, 0),
            anchor: Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT,
            exclusive_zone: -1,
            keyboard: KeyboardInteractivity::None,
            margin: None,
        }
    }

    /// Edge strip — status bar, dock. `height` claims that much space.
    pub fn edge(layer: Layer, namespace: &'static str, anchor: Anchor, height: u32) -> Self {
        Self {
            layer,
            namespace,
            size: (0, height),
            anchor,
            exclusive_zone: height as i32,
            keyboard: KeyboardInteractivity::None,
            margin: None,
        }
    }

    /// Centered fixed-size surface — launcher, picker, OSD popups.
    pub fn popup(layer: Layer, namespace: &'static str, size: (u32, u32)) -> Self {
        Self {
            layer,
            namespace,
            size,
            anchor: Anchor::empty(),
            exclusive_zone: 0,
            keyboard: KeyboardInteractivity::None,
            margin: None,
        }
    }

    /// Apply every field to a freshly created layer surface.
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
