//! Frame and pane view geometry: binary split tree layout, divider grips,
//! pane title frames, directional neighbor focus, and Lua `view_layouts` placement.

use ratatui::{
    layout::{Position, Rect},
    style::Style,
};

use crate::state::{Axis, Divider, Frame, RefTarget, SPLIT_WHOLE, State, Tile};

#[derive(Clone, Debug)]
pub struct Draw {
    pub x: u16,
    pub y: u16,
    pub text: String,
    pub style: Style,
    pub width: u16,
}

#[derive(Clone, Debug)]
pub struct ShownPane {
    pub pane_id: u64,
    pub area: Rect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaneChrome {
    pub title: Rect,
    pub body: Rect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Grip {
    pub divider: Divider,
    pub axis: Axis,
    pub area: Rect,
    pub line: Rect,
}

impl Grip {
    pub fn share_at(&self, p: Position) -> u16 {
        let (pos, origin, extent) = match self.axis {
            Axis::Horizontal => (p.y, self.area.y, self.area.height),
            Axis::Vertical => (p.x, self.area.x, self.area.width),
        };
        let usable = extent.saturating_sub(1).max(1);
        let first = pos
            .saturating_sub(origin)
            .clamp(1, usable.saturating_sub(1).max(1));
        ((u32::from(first) * u32::from(SPLIT_WHOLE)) / u32::from(usable))
            .clamp(1, u32::from(SPLIT_WHOLE - 1)) as u16
    }
}

#[derive(Clone, Debug)]
pub struct ViewInput {
    pub area: Rect,
    pub active: usize,
    pub panes: Vec<(u64, String)>,
}

#[derive(Clone, Debug)]
pub struct ViewPlacement {
    pub areas: Vec<Option<Rect>>,
    pub draws: Vec<Draw>,
}

#[derive(Clone, Debug, Default)]
pub struct Scene {
    pub panes: Vec<ShownPane>,
    pub grips: Vec<Grip>,
    pub draws: Vec<Draw>,
}

impl Scene {
    pub fn is_split(&self) -> bool {
        self.panes.len() > 1
    }

    /// A single visible pane adds no title bar; multiple panes show thin 1-row headers.
    pub fn chrome(&self, shown: &ShownPane) -> PaneChrome {
        if self.panes.len() > 1 && shown.area.height >= 2 {
            PaneChrome {
                title: Rect {
                    height: 1,
                    ..shown.area
                },
                body: Rect {
                    y: shown.area.y + 1,
                    height: shown.area.height - 1,
                    ..shown.area
                },
            }
        } else {
            PaneChrome {
                title: Rect::ZERO,
                body: shown.area,
            }
        }
    }

    pub fn pane_at(&self, p: Position) -> Option<&ShownPane> {
        self.panes.iter().find(|s| s.area.contains(p))
    }

    pub fn grip_at(&self, p: Position) -> Option<&Grip> {
        self.grips.iter().find(|g| g.line.contains(p))
    }

    /// Find the closest visible pane in direction `(dx, dy)` from `from_pane`.
    pub fn neighbor(&self, from_pane: u64, dx: i32, dy: i32) -> Option<u64> {
        let cur = self.panes.iter().find(|p| p.pane_id == from_pane)?;
        let cx = i32::from(cur.area.x) * 2 + i32::from(cur.area.width);
        let cy = i32::from(cur.area.y) * 2 + i32::from(cur.area.height);
        self.panes
            .iter()
            .filter(|p| p.pane_id != from_pane)
            .filter_map(|p| {
                let px = i32::from(p.area.x) * 2 + i32::from(p.area.width);
                let py = i32::from(p.area.y) * 2 + i32::from(p.area.height);
                let (ddx, ddy) = (px - cx, py - cy);
                let primary = ddx * dx + ddy * dy;
                if primary <= 0 {
                    return None;
                }
                let cross = (ddx * dy - ddy * dx).abs();
                Some((primary + cross * 2, p.pane_id))
            })
            .min_by_key(|(dist, _)| *dist)
            .map(|(_, id)| id)
    }
}

pub fn build_scene(
    state: &State,
    view: Option<RefTarget>,
    active_pane: Option<u64>,
    area: Rect,
    fullscreen: bool,
    mut custom: impl FnMut(&str, &ViewInput) -> Option<ViewPlacement>,
) -> Scene {
    if area.is_empty() {
        return Scene::default();
    }
    let Some(view) = view else {
        return Scene::default();
    };
    if fullscreen {
        let pid = active_pane.or_else(|| state.resolve_pane(view));
        return match pid {
            Some(pane_id) => Scene {
                panes: vec![ShownPane { pane_id, area }],
                ..Scene::default()
            },
            None => Scene::default(),
        };
    }
    match view {
        RefTarget::Pane(pane_id) => Scene {
            panes: vec![ShownPane { pane_id, area }],
            ..Scene::default()
        },
        RefTarget::Frame(frame_id) => {
            let Some(frame) = state.frame(frame_id) else {
                return Scene::default();
            };
            if let Some(layout_name) = frame.layout.as_deref() {
                let leaves = frame.panes();
                let active_id = active_pane
                    .filter(|id| frame.contains(*id))
                    .unwrap_or_else(|| frame.active_pane());
                let active_idx = leaves.iter().position(|id| *id == active_id).unwrap_or(0);
                let input = ViewInput {
                    area,
                    active: active_idx,
                    panes: leaves
                        .iter()
                        .map(|&id| {
                            let label = state
                                .pane(id)
                                .map_or_else(|| format!("pane-{id}"), crate::state::Pane::label);
                            (id, label)
                        })
                        .collect(),
                };
                if let Some(placement) = custom(layout_name, &input) {
                    let mut scene = Scene {
                        draws: placement.draws,
                        ..Scene::default()
                    };
                    for (&pane_id, slot) in leaves.iter().zip(placement.areas) {
                        if let Some(r) = slot {
                            let r = r.intersection(area);
                            if !r.is_empty() {
                                scene.panes.push(ShownPane { pane_id, area: r });
                            }
                        }
                    }
                    if !scene.panes.is_empty() {
                        return scene;
                    }
                }
            }
            let mut scene = Scene::default();
            layout_tile(frame, &frame.root, area, &mut scene);
            scene
        }
    }
}

fn layout_tile(frame: &Frame, tile: &Tile, area: Rect, scene: &mut Scene) {
    if area.is_empty() {
        return;
    }
    match tile {
        Tile::Leaf(pane_id) => {
            scene.panes.push(ShownPane {
                pane_id: *pane_id,
                area,
            });
        }
        Tile::Split(split) => {
            let extent = match split.axis {
                Axis::Horizontal => area.height,
                Axis::Vertical => area.width,
            };
            if extent < 3 {
                // Too small for two panes + divider: show the first leaf.
                layout_tile(frame, &split.first, area, scene);
                return;
            }
            let usable = extent - 1;
            let first_len = ((u32::from(usable) * u32::from(split.share)) / u32::from(SPLIT_WHOLE))
                .clamp(1, u32::from(usable - 1)) as u16;
            let second_len = usable - first_len;
            let (first_area, line, second_area) = match split.axis {
                Axis::Horizontal => (
                    Rect::new(area.x, area.y, area.width, first_len),
                    Rect::new(area.x, area.y + first_len, area.width, 1),
                    Rect::new(area.x, area.y + first_len + 1, area.width, second_len),
                ),
                Axis::Vertical => (
                    Rect::new(area.x, area.y, first_len, area.height),
                    Rect::new(area.x + first_len, area.y, 1, area.height),
                    Rect::new(area.x + first_len + 1, area.y, second_len, area.height),
                ),
            };
            scene.grips.push(Grip {
                divider: split.divider(frame.id),
                axis: split.axis,
                area,
                line,
            });
            layout_tile(frame, &split.first, first_area, scene);
            layout_tile(frame, &split.second, second_area, scene);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_and_finds_directional_neighbors() {
        let mut s = crate::state::tests::sample();
        let (fid, p4) = s.split_pane(1, Axis::Vertical, "/bin/sh").unwrap();
        let scene = build_scene(
            &s,
            Some(RefTarget::Frame(fid)),
            Some(1),
            Rect::new(0, 0, 81, 24),
            false,
            |_, _| None,
        );
        assert_eq!(scene.panes.len(), 2);
        assert_eq!(scene.grips.len(), 1);
        assert_eq!(scene.neighbor(1, 1, 0), Some(p4));
        assert_eq!(scene.neighbor(p4, -1, 0), Some(1));
        assert!(scene.chrome(&scene.panes[0]).title.height == 1);
    }
}
