use std::sync::Arc;

use raven_core::geometry::Rect;
use raven_gfx::{configure_surface, pick_present_mode, DrawList, GfxContext, UiRenderer};
use raven_services::dbus::power::PowerState;
use raven_services::{ClockState, SysInfo};
use raven_ui::{text, Theme};
use smithay_client_toolkit::shell::wlr_layer::{Anchor, Layer, LayerSurface};
use smithay_client_toolkit::shell::WaylandSurface;
use wayland_client::Connection;

pub const HEIGHT: u32 = 30;

const PREWARM: &str = "0123456789:/% ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz,-";

pub fn layer_opts() -> raven_wayland::layer::LayerOpts {
    raven_wayland::layer::LayerOpts::edge(
        Layer::Top,
        "raven-bar",
        Anchor::TOP | Anchor::LEFT | Anchor::RIGHT,
        HEIGHT,
    )
}

pub struct Bar {
    pub layer: LayerSurface,
    pub layer_id: raven_wayland::layer::LayerId,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    ctx: Arc<GfxContext>,
    ui_renderer: UiRenderer,
    pub size: (u32, u32),
    pub configured: bool,
    pub frame_pending: bool,
    pub needs_redraw: bool,
    elapsed: f32,
    font_px: f32,
    font_small: f32,
    font: &'static str,
}

impl Bar {
    pub fn create(
        conn: &Connection,
        layer: LayerSurface,
        layer_id: raven_wayland::layer::LayerId,
    ) -> Result<Self, String> {
        let instance = GfxContext::new_instance();
        let (display, window) = raven_wayland::raw_handles(conn, layer.wl_surface());
        let surface = unsafe { GfxContext::create_surface(&instance, display, window) }
            .map_err(|e| e.to_string())?;
        let ctx =
            GfxContext::init(instance, &surface, wgpu::PowerPreference::LowPower).map_err(|e| e.to_string())?;
        let format = ctx.surface_format(&surface);
        let caps = surface.get_capabilities(&ctx.adapter);
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: 1,
            height: 1,
            present_mode: pick_present_mode(&caps),
            alpha_mode: wgpu::CompositeAlphaMode::Auto,
            view_formats: vec![],
            desired_maximum_frame_latency: 3,
        };
        let ui_renderer = UiRenderer::new(ctx.clone(), format);
        let theme = Theme::material();
        let mut bar = Self {
            layer,
            layer_id,
            surface,
            config,
            ctx,
            ui_renderer,
            size: (0, 0),
            configured: false,
            frame_pending: false,
            needs_redraw: true,
            elapsed: 0.0,
            font_px: theme.font_size,
            font_small: theme.font_size_small,
            font: theme.font,
        };
        bar.prewarm();
        Ok(bar)
    }

    pub fn configure(&mut self, size: (u32, u32), force: bool) {
        let (w, h) = (size.0.max(1), size.1.max(1));
        let rebuild = force || !self.configured || self.config.width != w || self.config.height != h;
        self.size = (w, h);
        self.config.width = w;
        self.config.height = h;
        if rebuild && !configure_surface(&self.surface, &self.ctx, &mut self.config) {
            log::warn!("bar configure skipped (surface lost)");
            return;
        }
        self.configured = true;
        self.needs_redraw = true;
    }

    pub fn tick(&mut self, dt: f32) {
        self.elapsed += dt;
        if self.elapsed >= 1.0 {
            self.elapsed = 0.0;
            self.needs_redraw = true;
        }
    }

    pub fn on_frame(&mut self) {
        self.frame_pending = false;
    }

    pub fn paint(
        &self,
        list: &mut DrawList,
        theme: &Theme,
        clock: &ClockState,
        sys: &SysInfo,
        power: &PowerState,
    ) {
        if !self.configured {
            return;
        }
        let (w, h) = (self.size.0 as f32, self.size.1 as f32);
        list.fill_rect(Rect::new(0.0, 0.0, w, h), theme.background, 0.0);
        list.stroke_rect(Rect::new(0.0, h - 1.0, w, 1.0), theme.border, 0.0, 1.0);

        let mid_y = (h - self.font_px) * 0.5;
        let third = w / 3.0;

        let time = &clock.time;
        let tw = text::width(time, self.font_px, self.font, text::Weight::Regular);
        let tx = third + (third - tw) * 0.5;
        text::draw(
            list,
            time,
            tx,
            mid_y,
            self.font_px,
            theme.text,
            self.font,
            text::Weight::Regular,
        );

        let date = format!("{} {}", clock.weekday, clock.date);
        let dw = text::width(&date, self.font_small, self.font, text::Weight::Regular);
        text::draw(
            list,
            &date,
            tx + tw + 12.0,
            mid_y + self.font_px - self.font_small + 2.0,
            dw.max(0.0),
            theme.text_dim,
            self.font,
            text::Weight::Regular,
        );

        let labels = metric_labels(sys, battery(power));
        let mut x = w - 14.0;
        for label in labels.iter().rev() {
            let lw = text::width(label, self.font_small, self.font, text::Weight::Regular);
            x -= lw;
            text::draw(
                list,
                label,
                x,
                mid_y + self.font_px - self.font_small + 2.0,
                self.font_small,
                theme.text_dim,
                self.font,
                text::Weight::Regular,
            );
            x -= 18.0;
        }
    }

    pub fn draw(&mut self, cmds: &[raven_gfx::DrawCmd]) -> Result<(), wgpu::SurfaceError> {
        text::flush(&mut self.ui_renderer);
        let frame = self.surface.get_current_texture()?;
        let view = frame.texture.create_view(&Default::default());
        let mut encoder = self
            .ctx
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("bar encoder"),
            });
        self.ui_renderer.render(&mut encoder, &view, self.size, cmds);
        self.ctx.queue.submit([encoder.finish()]);
        frame.present();
        Ok(())
    }

    fn prewarm(&mut self) {
        text::prewarm(
            &mut self.ui_renderer,
            PREWARM,
            self.font_px,
            self.font,
            text::Weight::Regular,
        );
        text::prewarm(
            &mut self.ui_renderer,
            PREWARM,
            self.font_small,
            self.font,
            text::Weight::Regular,
        );
    }
}

fn pct(f: f32) -> u32 {
    (f * 100.0).round() as u32
}

fn battery(power: &PowerState) -> Option<u32> {
    let dev = power
        .devices
        .iter()
        .find(|d| d.present && d.power_supply)?;
    Some(dev.percentage.round() as u32)
}

fn metric_labels(sys: &SysInfo, battery: Option<u32>) -> Vec<String> {
    let mut labels = vec![
        format!("RAM {}%", pct(sys.ram_fraction)),
        format!("CPU {}%", pct(sys.cpu_fraction)),
        format!("DISK {}%", pct(sys.disk_fraction)),
    ];
    if let Some(p) = battery {
        labels.push(format!("BAT {}%", p));
    }
    labels
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pct_rounds_to_whole_percent() {
        assert_eq!(pct(0.0), 0);
        assert_eq!(pct(0.424), 42);
        assert_eq!(pct(0.425), 43);
        assert_eq!(pct(1.0), 100);
    }

    #[test]
    fn labels_cover_ram_cpu_disk_and_battery() {
        let sys = SysInfo {
            ram_fraction: 0.5,
            cpu_fraction: 0.25,
            disk_fraction: 0.75,
            ..Default::default()
        };
        let labels = metric_labels(&sys, Some(87));
        assert_eq!(labels[0], "RAM 50%");
        assert_eq!(labels[1], "CPU 25%");
        assert_eq!(labels[2], "DISK 75%");
        assert_eq!(labels[3], "BAT 87%");
    }

    #[test]
    fn battery_is_skipped_without_a_supply() {
        let sys = SysInfo::default();
        let labels = metric_labels(&sys, None);
        assert_eq!(labels.len(), 3);
    }
}
