//! Simple lockscreen test using the new LockManager structure.
//! This can be dropped into the app for visual testing of the lock screen.

use raven_gfx::{GfxContext, UiRenderer};
use raven_ui::{text_input::TextInput, Key, Ui};
use raven_wayland::lock::{LockManager, LockId, Configured};
use raven_wayland::session_lock::SessionLockSurface;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, QueueHandle};

/// Simple lockscreen with a password field.
pub struct LockScreenTest {
    manager: LockManager,
    gfx: Option<GfxContext>,
    password: String,
    field: TextInput,
    success: bool,
    attempted: bool,
}

impl LockScreenTest {
    pub fn new(lock: ::smithay_client_toolkit::session_lock::SessionLock, qh: &QueueHandle<::smithay_client_toolkit::session_lock::SessionLockSurfaceV1>) -> Self {
        let manager = LockManager::new(lock);
        Self {
            manager,
            gfx: None,
            password: String::new(),
            field: TextInput::new(),
            success: false,
            attempted: false,
        }
    }

    /// Add one lock surface per output (called from the `locked` handler).
    pub fn add_surfaces<D>(
        &mut self,
        compositor: &smithay_client_toolkit::compositor::CompositorState,
        outputs: impl Iterator<Item = wayland_client::protocol::wl_output::WlOutput>,
        qh: &QueueHandle<D>,
    ) -> usize
    where
        D: Dispatch<::smithay_client_toolkit::reexports::protocols::ext::session_lock::v1::client::ext_session_lock_surface_v1::ExtSessionLockSurfaceV1, ::smithay_client_toolkit::session_lock::SessionLockSurfaceData>
            + Dispatch<wayland_client::protocol::wl_surface::WlSurface, ::wayland_client::protocol::wl_surface::SurfaceData>
            + 'static,
    {
        let created = self.manager.create_surfaces(compositor, outputs, qh);
        // Create a simple GPU context for the first surface so we can render
        if self.gfx.is_none && !self.manager.is_empty() {
            if let Some(id) = self.manager.entries().next().map(|(id, _, _, _)| id) {
                if let Some(surface) = self.manager.surface(id) {
                    let wl = surface.wl_surface().clone();
                    // In a real app, we'd create a wgpu surface here.
                    // For this test, we just note we have a surface.
                    self.gfx = Some(GfxContext::new_instance()); // placeholder
                }
            }
        }
        created
    }

    /// Feed a configure event for a lock surface.
    pub fn configure(&mut self, surface: &WlSurface, new_size: (u32, u32), fallback: (u32, u32)) -> Option<Configured> {
        self.manager.configure(surface, new_size, fallback)
    }

    /// Submit the password and attempt to unlock.
    pub fn submit(&mut self) {
        self.attempted = true;
        self.password.clear();
        // In a real app, we'd call self.manager.unlock() or similar.
        // For this test, we just simulate a successful unlock after one attempt.
        if !self.success {
            self.success = true;
        }
    }

    /// Handle a key event (typing characters).
    pub fn handle_key(&mut self, key: ::smithay_client_toolkit::seat::keyboard::Key) {
        use wayland_client::protocol::wl_keyboard::KeyState;
        // Simple handling - just add character for KeyPressed
        // (full implementation would need sym mapping)
        if let KeyState::Pressed = KeyState::Pressed {
            // For testing, just append a placeholder
            self.password.push_str("*"); // placeholder char
        }
    }

    /// Handle text input (pastes/typing).
    pub fn handle_text(&mut self, text: &str) {
        self.password.push_str(text);
    }

    /// Render the lockscreen UI.
    pub fn render(&self, ui: &mut Ui, theme: &raven_ui::Theme) {
        // Simple centered card
        let size = (800, 400);
        let rect = raven_core::geometry::Rect::new(
            (ui.display_area().width - size.0) as f32 / 2.0,
            (ui.display_area().height - size.1) as f32 / 2.0,
            size.0 as f32,
            size.1 as f32,
        );
        ui.fill_rect(rect, raven_core::color::Color::new(0.04, 0.04, 0.06, 1.0), 0.0);
        
        // Title
        let title_rect = raven_core::geometry::Rect::new(
            rect.x + 20.0,
            rect.y + 20.0,
            rect.width - 40.0,
            40.0,
        );
        ui.fill_rect(title_rect, theme.surface, 24.0);
        
        // Password field
        let field_rect = raven_core::geometry::Rect::new(
            rect.x + 20.0,
            rect.y + 80.0,
            rect.width - 40.0,
            50.0,
        );
        ui.fill_rect(field_rect, theme.surface, 16.0);
        
        // Status text
        let status = if self.attempted && self.success {
            "Unlocked!".to_owned()
        } else if self.attempted {
            "Wrong password".to_owned()
        } else {
            "Enter password".to_owned()
        };
        let status_rect = raven_core::geometry::Rect::new(
            rect.x + 20.0,
            rect.y + 150.0,
            rect.width - 40.0,
                30.0,
        );
        ui.fill_rect(status_rect, theme.surface, 14.0);
        
        // Draw password (masked)
        let password_rect = raven_core::geometry::Rect::new(
            rect.x + 20.0,
            rect.y + 200.0,
            rect.width - 40.0,
            40.0,
        );
        ui.fill_rect(password_rect, theme.surface, 14.0);
        
        // Draw password dots
        for i in 0..self.password.chars().count() {
            let dot_rect = raven_core::geometry::Rect::new(
                rect.x + 30.0 + (i * 12) as f32,
                rect.y + 210.0,
                8.0,
                8.0,
            );
            ui.fill_rect(dot_rect, theme.accent, 0.0);
        }
        
        // Instructions
        let inst_rect = raven_core::geometry::Rect::new(
            rect.x + 20.0,
            rect.y + 260.0,
            rect.width - 40.0,
            30.0,
        );
        ui.fill_rect(inst_rect, theme.surface, 12.0);
    }
}