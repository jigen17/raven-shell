//! [`WindowOpts`]: a pure description of how a floating window should
//! start life, like [`super::LayerOpts`] is for layer surfaces.

use smithay_client_toolkit::shell::xdg::window::WindowDecorations;

/// What a floating window should look like at creation.
#[derive(Debug, Clone)]
pub struct WindowOpts {
    pub title: String,
    pub app_id: String,
    /// (0, 0) lets the compositor pick.
    pub size: (u32, u32),
    pub min_size: Option<(u32, u32)>,
    pub max_size: Option<(u32, u32)>,
    pub decorations: WindowDecorations,
    /// Start maximized/fullscreen flags can be set by the app itself
    /// after creation (they are async toggles, not creation options).
    pub maximized: bool,
    pub fullscreen: bool,
}

impl WindowOpts {
    /// Plain client-decorated window.
    pub fn simple(title: &str, app_id: &str, size: (u32, u32)) -> Self {
        Self {
            title: title.into(),
            app_id: app_id.into(),
            size,
            min_size: None,
            max_size: None,
            decorations: WindowDecorations::ClientOnly,
            maximized: false,
            fullscreen: false,
        }
    }

    pub fn with_min_size(mut self, w: u32, h: u32) -> Self {
        self.min_size = Some((w, h));
        self
    }

    pub fn with_max_size(mut self, w: u32, h: u32) -> Self {
        self.max_size = Some((w, h));
        self
    }

    pub fn with_decorations(mut self, d: WindowDecorations) -> Self {
        self.decorations = d;
        self
    }
}
