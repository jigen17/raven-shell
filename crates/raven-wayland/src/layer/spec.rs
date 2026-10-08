//! The config-file shape of [`LayerOpts`]: what actually gets
//! (de)serialized. `layer` and `namespace` are required, the rest default
//! to "fullscreen background-style".

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::names::{Edge, KeyboardName, LayerName};
use super::opts::LayerOpts;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LayerSpec {
    layer: LayerName,
    namespace: String,
    #[serde(default)]
    size: (u32, u32),
    #[serde(default = "full_anchor")]
    anchor: Vec<Edge>,
    /// Defaults to -1 so it matches [`LayerOpts::fullscreen`].
    #[serde(default = "default_zone")]
    exclusive_zone: i32,
    #[serde(default)]
    keyboard: KeyboardName,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    margin: Option<(i32, i32, i32, i32)>,
}

fn full_anchor() -> Vec<Edge> {
    vec![Edge::Top, Edge::Bottom, Edge::Left, Edge::Right]
}

fn default_zone() -> i32 {
    -1
}

impl From<LayerSpec> for LayerOpts {
    fn from(s: LayerSpec) -> Self {
        Self {
            layer: s.layer.into(),
            namespace: s.namespace,
            size: s.size,
            anchor: Edge::to_anchor(&s.anchor),
            exclusive_zone: s.exclusive_zone,
            keyboard: s.keyboard.into(),
            margin: s.margin,
        }
    }
}

impl From<&LayerOpts> for LayerSpec {
    fn from(o: &LayerOpts) -> Self {
        Self {
            layer: o.layer.into(),
            namespace: o.namespace.clone(),
            size: o.size,
            anchor: Edge::from_anchor(o.anchor),
            exclusive_zone: o.exclusive_zone,
            keyboard: o.keyboard.into(),
            margin: o.margin,
        }
    }
}

impl<'de> Deserialize<'de> for LayerOpts {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        LayerSpec::deserialize(d).map(LayerOpts::from)
    }
}

impl Serialize for LayerOpts {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        LayerSpec::from(self).serialize(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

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
        assert_eq!(opts.anchor, LayerOpts::FULL_ANCHOR);
        assert_eq!(opts.exclusive_zone, -1);
        assert_eq!(opts.keyboard, KeyboardInteractivity::None);
        assert_eq!(opts.margin, None);
    }

    #[test]
    fn default_table_matches_fullscreen_preset() {
        let from_toml: LayerOpts =
            toml::from_str("layer = \"background\"\nnamespace = \"w\"").unwrap();
        let preset = LayerOpts::fullscreen(Layer::Background, "w");
        assert_eq!(from_toml.size, preset.size);
        assert_eq!(from_toml.anchor, preset.anchor);
        assert_eq!(from_toml.exclusive_zone, preset.exclusive_zone);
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

        let back: LayerOpts = toml::from_str(&toml::to_string(&opts).unwrap()).unwrap();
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
        let res: Result<LayerOpts, _> =
            toml::from_str("layer = \"top\"\nnamespace = \"raven-bar\"\nbogus = 1");
        assert!(res.is_err());
    }

    #[test]
    fn bad_layer_name_rejected() {
        let res: Result<LayerOpts, _> = toml::from_str("layer = \"side\"\nnamespace = \"x\"");
        assert!(res.is_err());
    }

    #[test]
    fn empty_anchor_is_allowed() {
        let opts: LayerOpts =
            toml::from_str("layer = \"overlay\"\nnamespace = \"raven-pop\"\nanchor = []").unwrap();
        assert_eq!(opts.anchor, Anchor::empty());
    }
}
