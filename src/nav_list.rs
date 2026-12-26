//! List Navigation Layout (`list` / `ls-all`): flat list of all panes or frames
//! with aligned directory or tree columns, persisted sort/direction/mode, and manual reordering.

use std::collections::HashMap;

use unicode_width::UnicodeWidthStr;

use crate::state::{ListConfig, ListMode, ListSort, RefTarget, SortDirection, State};

pub struct ListRow {
    pub target: RefTarget,
    pub pane_id: u64,
    pub label: String,
    pub group_badge: Option<String>,
    pub segments: Vec<String>,
}

pub struct ListTable {
    pub rows: Vec<ListRow>,
    pub selected: usize,
    widths: Vec<usize>,
}

impl ListTable {
    pub fn column_text(&self, index: usize) -> String {
        let segments = &self.rows[index].segments;
        if segments.is_empty() {
            return "?".into();
        }
        let mut out = String::new();
        for (i, seg) in segments.iter().enumerate() {
            if i != 0 {
                out.push('/');
            }
            out.extend(
                seg.chars()
                    .map(|c| if c.is_control() { '\u{fffd}' } else { c }),
            );
            let pad = self.widths[i].saturating_sub(seg.width());
            out.extend(std::iter::repeat_n(' ', pad));
        }
        out
    }
}

pub fn build(state: &State, cfg: &ListConfig, focus: Option<RefTarget>) -> ListTable {
    let tree_paths = state.tree_paths();
    let mut rows = Vec::new();
    let mut widths = Vec::new();

    match cfg.mode {
        ListMode::Pane => {
            for pane in &state.panes {
                let target = RefTarget::Pane(pane.id);
                let frame = state.frame_of_pane(pane.id);
                let group_badge = frame.map(|f| format!("╎{}", f.id));
                let segments = row_segments(cfg.sort, pane.cwd.as_deref(), tree_paths.get(&target));
                update_widths(&mut widths, &segments);
                rows.push(ListRow {
                    target,
                    pane_id: pane.id,
                    label: pane.label(),
                    group_badge,
                    segments,
                });
            }
        }
        ListMode::Frame => {
            let mut seen_frames = std::collections::HashSet::new();
            for pane in &state.panes {
                if let Some(frame) = state.frame_of_pane(pane.id) {
                    if !seen_frames.insert(frame.id) {
                        continue;
                    }
                    let target = RefTarget::Frame(frame.id);
                    let active_id = frame.active_pane();
                    let active_pane = state.pane(active_id).unwrap_or(pane);
                    let segments = row_segments(
                        cfg.sort,
                        active_pane.cwd.as_deref(),
                        tree_paths
                            .get(&target)
                            .or_else(|| tree_paths.get(&RefTarget::Pane(active_id))),
                    );
                    update_widths(&mut widths, &segments);
                    rows.push(ListRow {
                        target,
                        pane_id: active_id,
                        label: state.frame_label(frame.id),
                        group_badge: Some(format!("╎{}", frame.id)),
                        segments,
                    });
                } else {
                    let target = RefTarget::Pane(pane.id);
                    let segments =
                        row_segments(cfg.sort, pane.cwd.as_deref(), tree_paths.get(&target));
                    update_widths(&mut widths, &segments);
                    rows.push(ListRow {
                        target,
                        pane_id: pane.id,
                        label: pane.label(),
                        group_badge: None,
                        segments,
                    });
                }
            }
        }
    }

    let manual_rank: HashMap<RefTarget, usize> =
        cfg.order.iter().enumerate().map(|(i, &t)| (t, i)).collect();

    let desc = cfg.direction == SortDirection::Desc;
    rows.sort_by(|a, b| match cfg.sort {
        ListSort::Fs | ListSort::Tree => {
            let order = a
                .segments
                .len()
                .cmp(&b.segments.len())
                .then_with(|| a.segments.cmp(&b.segments))
                .then_with(|| a.label.to_lowercase().cmp(&b.label.to_lowercase()))
                .then_with(|| a.pane_id.cmp(&b.pane_id));
            a.segments
                .is_empty()
                .cmp(&b.segments.is_empty())
                .then(if desc { order.reverse() } else { order })
        }
        ListSort::Name => {
            let order = a
                .label
                .to_lowercase()
                .cmp(&b.label.to_lowercase())
                .then_with(|| a.label.cmp(&b.label))
                .then_with(|| a.pane_id.cmp(&b.pane_id));
            if desc { order.reverse() } else { order }
        }
        ListSort::Manual => {
            let ra = manual_rank.get(&a.target).copied().unwrap_or(usize::MAX);
            let rb = manual_rank.get(&b.target).copied().unwrap_or(usize::MAX);
            let order = ra.cmp(&rb).then_with(|| a.pane_id.cmp(&b.pane_id));
            if desc { order.reverse() } else { order }
        }
    });

    let selected = focus
        .and_then(|f| {
            rows.iter().position(|r| {
                r.target == f
                    || match f {
                        RefTarget::Pane(pid) => state.canonical_target(pid) == r.target,
                        RefTarget::Frame(fid) => {
                            state.frame(fid).is_some_and(|fr| fr.contains(r.pane_id))
                        }
                    }
            })
        })
        .unwrap_or(0);

    ListTable {
        rows,
        selected,
        widths,
    }
}

/// Reorder the selected item up (`-1`) or down (`+1`) in manual order, switching sort to `Manual`.
pub fn reorder(
    state: &State,
    cfg: &mut ListConfig,
    focus: Option<RefTarget>,
    delta: isize,
) -> Option<RefTarget> {
    let table = build(state, cfg, focus);
    if table.rows.len() < 2 {
        return table.rows.first().map(|r| r.target);
    }
    let idx = table.selected;
    let next = idx
        .saturating_add_signed(delta)
        .min(table.rows.len().saturating_sub(1));
    if idx == next {
        return Some(table.rows[idx].target);
    }
    let mut order: Vec<RefTarget> = table.rows.iter().map(|r| r.target).collect();
    order.swap(idx, next);
    if cfg.direction == SortDirection::Desc {
        order.reverse();
    }
    cfg.sort = ListSort::Manual;
    cfg.order = order;
    Some(table.rows[idx].target)
}

fn row_segments(sort: ListSort, cwd: Option<&str>, tree_path: Option<&Vec<String>>) -> Vec<String> {
    match sort {
        ListSort::Tree => tree_path.cloned().unwrap_or_default(),
        _ => path_segments(cwd),
    }
}

fn path_segments(cwd: Option<&str>) -> Vec<String> {
    let Some(cwd) = cwd.filter(|s| !s.is_empty()) else {
        return Vec::new();
    };
    let mut parts: Vec<_> = cwd
        .split('/')
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    if cwd.starts_with('/') {
        if let Some(first) = parts.first_mut() {
            first.insert(0, '/');
        } else {
            parts.push("/".into());
        }
    }
    parts
}

fn update_widths(widths: &mut Vec<usize>, segments: &[String]) {
    widths.resize(widths.len().max(segments.len()), 0);
    for (w, s) in widths.iter_mut().zip(segments) {
        *w = (*w).max(s.width());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Axis;

    #[test]
    fn sorts_by_fs_depth_then_name_and_collapses_frames_in_frame_mode() {
        let mut s = crate::state::tests::sample();
        s.pane_mut(1).unwrap().cwd = Some("/a/b".into());
        s.pane_mut(2).unwrap().cwd = Some("/a/b/c".into());
        s.pane_mut(3).unwrap().cwd = None;
        let _ = s.split_pane(1, Axis::Vertical, "/bin/sh").unwrap();

        let mut cfg = ListConfig::default();
        let t = build(&s, &cfg, None);
        assert_eq!(t.rows.len(), 4);
        // Unknown cwd stays last.
        assert_eq!(t.rows[3].pane_id, 3);
        assert_eq!(t.rows[0].group_badge.as_deref(), Some("╎1"));

        cfg.mode = ListMode::Frame;
        let tf = build(&s, &cfg, None);
        assert_eq!(tf.rows.len(), 3);
        assert!(tf.rows.iter().any(|r| r.target == RefTarget::Frame(1)));

        // Reorder switches to Manual and swaps positions.
        let moved = reorder(&s, &mut cfg, Some(tf.rows[0].target), 1);
        assert_eq!(cfg.sort, ListSort::Manual);
        assert_eq!(moved, Some(tf.rows[0].target));
        assert_eq!(build(&s, &cfg, moved).selected, 1);
    }
}
