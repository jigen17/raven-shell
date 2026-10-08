//! Config-string enums and their conversions to sctk types.

use serde::{Deserialize, Serialize};
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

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

impl Edge {
    const ALL: [(Edge, Anchor); 4] = [
        (Edge::Top, Anchor::TOP),
        (Edge::Bottom, Anchor::BOTTOM),
        (Edge::Left, Anchor::LEFT),
        (Edge::Right, Anchor::RIGHT),
    ];

    /// Fold a list of edges into an sctk [`Anchor`] bitset.
    pub fn to_anchor(edges: &[Edge]) -> Anchor {
        edges.iter().fold(Anchor::empty(), |acc, e| {
            acc | Self::ALL.iter().find(|(x, _)| x == e).map_or(Anchor::empty(), |(_, a)| *a)
        })
    }

    /// Split an [`Anchor`] bitset into edges (stable order: T, B, L, R).
    pub fn from_anchor(anchor: Anchor) -> Vec<Edge> {
        Self::ALL
            .iter()
            .filter(|(_, a)| anchor.contains(*a))
            .map(|(e, _)| *e)
            .collect()
    }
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
