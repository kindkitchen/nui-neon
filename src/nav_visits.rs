//! Visits Navigation Layout (`visits`): frame-scoped usage history with three views
//! (`recent` / last-visited up to 20, `most` / most-visited, `longest` / active duration).

use std::{cmp::Reverse, time::Instant};

use crate::state::{LayoutKind, RefTarget, State, VISITS_RECENT_LIMIT, VisitsConfig, VisitsView};

#[derive(Clone, Copy, Debug)]
pub struct RankedVisit {
    pub target: RefTarget,
    pub count: u64,
    pub duration_ms: u64,
}

/// Per-client active visit clock (not serialized; only completed duration is persisted in state).
#[derive(Clone, Debug, Default)]
pub struct VisitClock {
    pub current: Option<(RefTarget, Instant)>,
}

impl VisitClock {
    /// Record switching to `pane_id` (mapped to its canonical Frame or standalone Pane).
    /// Switching between panes inside the SAME split frame updates `member` without
    /// adding a visit, reordering recency, or resetting the timer.
    pub fn record(&mut self, state: &mut State, pane_id: Option<u64>, now: Instant) -> bool {
        let target = pane_id.map(|pid| state.canonical_target(pid));
        let same = self.current.map(|(t, _)| t) == target;
        if same {
            if let (Some(pid), Some(RefTarget::Frame(fid))) = (pane_id, target) {
                if let Some(frame) = state.frame_mut(fid) {
                    frame.active = Some(pid);
                }
                for layout in &mut state.layouts.items {
                    if let LayoutKind::Visits(cfg) = &mut layout.kind {
                        cfg.tally_mut(RefTarget::Frame(fid)).member = Some(pid);
                    }
                }
            }
            return false;
        }
        // Flush elapsed time for previous target.
        if let Some((old, since)) = self.current.take() {
            let elapsed = now
                .saturating_duration_since(since)
                .as_millis()
                .min(u128::from(u64::MAX)) as u64;
            for layout in &mut state.layouts.items {
                if let LayoutKind::Visits(cfg) = &mut layout.kind {
                    let tally = cfg.tally_mut(old);
                    tally.duration_ms = tally.duration_ms.saturating_add(elapsed);
                }
            }
        }
        if let Some(target) = target {
            self.current = Some((target, now));
            for layout in &mut state.layouts.items {
                if let LayoutKind::Visits(cfg) = &mut layout.kind {
                    let tally = cfg.tally_mut(target);
                    tally.count = tally.count.saturating_add(1);
                    if let (Some(pid), RefTarget::Frame(_)) = (pane_id, target) {
                        tally.member = Some(pid);
                    }
                    cfg.recent.retain(|t| *t != target);
                    cfg.recent.insert(0, target);
                    cfg.recent.truncate(VISITS_RECENT_LIMIT);
                }
            }
        }
        true
    }

    pub fn flush(&mut self, state: &mut State, now: Instant) {
        if let Some((cur, since)) = self.current {
            let elapsed = now
                .saturating_duration_since(since)
                .as_millis()
                .min(u128::from(u64::MAX)) as u64;
            for layout in &mut state.layouts.items {
                if let LayoutKind::Visits(cfg) = &mut layout.kind {
                    let tally = cfg.tally_mut(cur);
                    tally.duration_ms = tally.duration_ms.saturating_add(elapsed);
                }
            }
            self.current = Some((cur, now));
        }
    }
}

pub fn ranked(cfg: &VisitsConfig, clock: &VisitClock, now: Instant) -> Vec<RankedVisit> {
    let live = clock.current.map(|(t, since)| {
        let ms = now
            .saturating_duration_since(since)
            .as_millis()
            .min(u128::from(u64::MAX)) as u64;
        (t, ms)
    });
    let row = |target: RefTarget| {
        let tally = cfg.tally(target).copied().unwrap_or_default();
        let extra = live.filter(|(t, _)| *t == target).map_or(0, |(_, ms)| ms);
        RankedVisit {
            target,
            count: tally.count,
            duration_ms: tally.duration_ms.saturating_add(extra),
        }
    };
    if cfg.view == VisitsView::Recent {
        return cfg.recent.iter().copied().map(row).collect();
    }
    let mut rows: Vec<RankedVisit> = cfg.tallies.iter().map(|t| row(t.target)).collect();
    let key = |r: &RankedVisit| {
        let recency = cfg
            .recent
            .iter()
            .position(|t| *t == r.target)
            .unwrap_or(VISITS_RECENT_LIMIT);
        let weight = if cfg.view == VisitsView::Most {
            r.count
        } else {
            r.duration_ms
        };
        let (kind_ord, id) = match r.target {
            RefTarget::Pane(id) => (0u8, id),
            RefTarget::Frame(id) => (1u8, id),
        };
        (Reverse(weight), recency, kind_ord, id)
    };
    rows.sort_by_cached_key(key);
    rows.truncate(VISITS_RECENT_LIMIT);
    rows
}

/// Reorder the `recent` list only (`J`/`K`). No-op on `most` / `longest`.
pub fn reorder_recent(cfg: &mut VisitsConfig, selected: usize, delta: isize) -> usize {
    if cfg.view != VisitsView::Recent || cfg.recent.len() < 2 || selected >= cfg.recent.len() {
        return selected;
    }
    let next = selected
        .saturating_add_signed(delta)
        .min(cfg.recent.len().saturating_sub(1));
    if selected != next {
        cfg.recent.swap(selected, next);
    }
    next
}

pub fn format_duration(ms: u64) -> String {
    let secs = ms / 1000;
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m {:02}s", secs / 60, secs % 60)
    } else {
        format!("{}h {:02}m", secs / 3600, (secs % 3600) / 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Axis;
    use std::time::Duration;

    #[test]
    fn switching_inside_split_frame_preserves_visit_count_order_and_timer() {
        let mut s = crate::state::tests::sample();
        let (_fid, p4) = s.split_pane(1, Axis::Vertical, "/bin/sh").unwrap();
        let start = Instant::now();
        let mut clock = VisitClock::default();
        assert!(clock.record(&mut s, Some(2), start));
        assert!(clock.record(&mut s, Some(1), start + Duration::from_secs(2)));
        // Switching to split sibling p4 does NOT reorder or add a visit.
        assert!(!clock.record(&mut s, Some(p4), start + Duration::from_secs(5)));
        let LayoutKind::Visits(cfg) = &s.layouts.by_name("visits").unwrap().kind else {
            panic!()
        };
        assert_eq!(cfg.recent, [RefTarget::Frame(1), RefTarget::Pane(2)]);
        assert_eq!(cfg.tally(RefTarget::Frame(1)).unwrap().count, 1);
        assert_eq!(cfg.tally(RefTarget::Frame(1)).unwrap().member, Some(p4));
        let rows = ranked(cfg, &clock, start + Duration::from_secs(7));
        assert_eq!(rows[0].duration_ms, 5000);
    }
}
