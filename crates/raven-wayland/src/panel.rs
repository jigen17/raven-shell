//! Layer-surface configuration shared by the wallpaper daemon and the shell's
//! panels. The app creates the surface via sctk's `LayerShell` and applies a
//! [`LayerOpts`] to it; this keeps the sctk generic bounds out of this crate.
//!
//! [`LayerOpts`] (de)serializes directly as one config table — `layer` and
//! `namespace` required, everything else defaulted — so a `[bar]`-style TOML
//! section can deserialize straight into the opts the app applies.

use serde::{Deserialize, Serialize};
use smithay_client_toolkit::shell::wlr_layer::{
    Anchor, KeyboardInteractivity, Layer, LayerSurface,
};

/// [`Layer`] as a config string: `background`, `bottom`, `top`, `overlay`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LayerName {
    Background,
    Bottom,
    Top,
    Overlay,
}

impl From<LayerName> for Layer {
    fn from(n: LayerName) -> Self {
        match n {
            LayerName::Background => Layer::Background,
            LayerName::Bottom => Layer::Bottom,
            LayerName::Top => Layer::Top,
            LayerName::Overlay => Layer::Overlay,
        }
    }
}

#[allow(unreachable_patterns)]
impl From<Layer> for LayerName {
    fn from(l: Layer) -> Self {
        match l {
            Layer::Background => LayerName::Background,
            Layer::Bottom => LayerName::Bottom,
            Layer::Top => LayerName::Top,
            Layer::Overlay => LayerName::Overlay,
            _ => LayerName::Top,
        }
    }
}

/// One anchor edge as a config string: `top`, `bottom`, `left`, `right`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Edge {
    Top,
    Bottom,
    Left,
    Right,
}

/// [`KeyboardInteractivity`] as a config string: `none`, `on_demand`,
/// `exclusive`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyboardName {
    #[default]
    None,
    OnDemand,
    Exclusive,
}

impl From<KeyboardName> for KeyboardInteractivity {
    fn from(n: KeyboardName) -> Self {
        match n {
            KeyboardName::None => KeyboardInteractivity::None,
            KeyboardName::OnDemand => KeyboardInteractivity::OnDemand,
            KeyboardName::Exclusive => KeyboardInteractivity::Exclusive,
        }
    }
}

#[allow(unreachable_patterns)]
impl From<KeyboardInteractivity> for KeyboardName {
    fn from(k: KeyboardInteractivity) -> Self {
        match k {
            KeyboardInteractivity::None => KeyboardName::None,
            KeyboardInteractivity::OnDemand => KeyboardName::OnDemand,
            KeyboardInteractivity::Exclusive => KeyboardName::Exclusive,
            _ => KeyboardName::None,
        }
    }
}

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
    /// Fullscreen layer over the whole output — wallpaper, lock screen.
    pub fn fullscreen(layer: Layer, namespace: &str) -> Self {
        Self {
            layer,
            namespace: namespace.to_string(),
            size: (0, 0),
            anchor: Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT,
            exclusive_zone: -1,
            keyboard: KeyboardInteractivity::None,
            margin: None,
        }
    }

    /// Edge strip — status bar, dock. `height` claims that much space.
    pub fn edge(layer: Layer, namespace: &str, anchor: Anchor, height: u32) -> Self {
        Self {
            layer,
            namespace: namespace.to_string(),
            size: (0, height),
            anchor,
            exclusive_zone: height as i32,
            keyboard: KeyboardInteractivity::None,
            margin: None,
        }
    }

    /// Centered fixed-size surface — launcher, picker, OSD popups.
    pub fn popup(layer: Layer, namespace: &str, size: (u32, u32)) -> Self {
        Self {
            layer,
            namespace: namespace.to_string(),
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

    fn spec(&self) -> LayerSpec {
        let mut anchor = Vec::new();
        if self.anchor.contains(Anchor::TOP) {
            anchor.push(Edge::Top);
        }
        if self.anchor.contains(Anchor::BOTTOM) {
            anchor.push(Edge::Bottom);
        }
        if self.anchor.contains(Anchor::LEFT) {
            anchor.push(Edge::Left);
        }
        if self.anchor.contains(Anchor::RIGHT) {
            anchor.push(Edge::Right);
        }
        LayerSpec {
            layer: self.layer.into(),
            namespace: self.namespace.clone(),
            size: self.size,
            anchor,
            exclusive_zone: self.exclusive_zone,
            keyboard: self.keyboard.into(),
            margin: self.margin,
        }
    }
}

/// The config-file shape of [`LayerOpts`]: what gets (de)serialized.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LayerSpec {
    layer: LayerName,
    namespace: String,
    #[serde(default = "full_size")]
    size: (u32, u32),
    #[serde(default = "full_anchor")]
    anchor: Vec<Edge>,
    #[serde(default)]
    exclusive_zone: i32,
    #[serde(default)]
    keyboard: KeyboardName,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    margin: Option<(i32, i32, i32, i32)>,
}

fn full_size() -> (u32, u32) {
    (0, 0)
}

fn full_anchor() -> Vec<Edge> {
    vec![Edge::Top, Edge::Bottom, Edge::Left, Edge::Right]
}

impl From<LayerSpec> for LayerOpts {
    fn from(s: LayerSpec) -> Self {
        let mut anchor = Anchor::empty();
        for e in s.anchor {
            anchor |= match e {
                Edge::Top => Anchor::TOP,
                Edge::Bottom => Anchor::BOTTOM,
                Edge::Left => Anchor::LEFT,
                Edge::Right => Anchor::RIGHT,
            };
        }
        Self {
            layer: s.layer.into(),
            namespace: s.namespace,
            size: s.size,
            anchor,
            exclusive_zone: s.exclusive_zone,
            keyboard: s.keyboard.into(),
            margin: s.margin,
        }
    }
}

impl<'de> Deserialize<'de> for LayerOpts {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        LayerSpec::deserialize(deserializer).map(LayerOpts::from)
    }
}

impl Serialize for LayerOpts {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        self.spec().serialize(serializer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minimal_table_defaults_to_fullscreen() {
        let opts: LayerOpts = toml::from_str(
            r#"
layer = "background"
namespace = "raven-wallpaper"
"#,
        )
        .unwrap();
        assert_eq!(opts.layer, Layer::Background);
        assert_eq!(opts.namespace, "raven-wallpaper");
        assert_eq!(opts.size, (0, 0));
        assert_eq!(
            opts.anchor,
            Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT
        );
        assert_eq!(opts.exclusive_zone, 0);
        assert_eq!(opts.keyboard, KeyboardInteractivity::None);
        assert_eq!(opts.margin, None);
    }

    #[test]
    fn bar_table_round_trips() {
        let src = r#"
layer = "top"
namespace = "raven-bar"
size = [0, 30]
anchor = ["top", "left", "right"]
exclusive_zone = 30
keyboard = "on_demand"
margin = [4, 4, 0, 4]
"#;
        let opts: LayerOpts = toml::from_str(src).unwrap();
        assert_eq!(opts.layer, Layer::Top);
        assert_eq!(opts.size, (0, 30));
        assert_eq!(opts.anchor, Anchor::TOP | Anchor::LEFT | Anchor::RIGHT);
        assert_eq!(opts.exclusive_zone, 30);
        assert_eq!(opts.keyboard, KeyboardInteractivity::OnDemand);
        assert_eq!(opts.margin, Some((4, 4, 0, 4)));

        let text = toml::to_string(&opts).unwrap();
        let back: LayerOpts = toml::from_str(&text).unwrap();
        assert_eq!(back.layer, opts.layer);
        assert_eq!(back.namespace, opts.namespace);
        assert_eq!(back.size, opts.size);
        assert_eq!(back.anchor, opts.anchor);
        assert_eq!(back.exclusive_zone, opts.exclusive_zone);
        assert_eq!(back.keyboard, opts.keyboard);
        assert_eq!(back.margin, opts.margin);
    }

    #[test]
    fn rejects_unknown_field() {
        let res: Result<LayerOpts, _> = toml::from_str(
            r#"
layer = "top"
namespace = "raven-bar"
bogus = 1
"#,
        );
        assert!(res.is_err());
    }

    #[test]
    fn bad_layer_name_rejected() {
        let res: Result<LayerOpts, _> =
            toml::from_str("layer = \"side\"\nnamespace = \"x\"");
        assert!(res.is_err());
    }

    #[test]
    fn empty_anchor_is_allowed() {
        let opts: LayerOpts = toml::from_str(
            r#"
layer = "overlay"
namespace = "raven-pop"
anchor = []
"#,
        )
        .unwrap();
        assert_eq!(opts.anchor, Anchor::empty());
    }
}
