//! Tree Navigation Layout (`tree`): manual hierarchical grouping of pane and frame
//! references with arbitrary depth, yazi-style columns, shelf cut/copy-ref/clone/paste,
//! unlink vs delete, rename, create, and manual reordering.

use std::collections::HashSet;

use crate::state::{LayoutKind, RefTarget, State, TreeEntry, TreeGroup, active_descendant};

/// Path of 0-based indices into a `tree` layout's `items` (non-empty when pointing to an entry).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct TreePath(pub Vec<usize>);

impl TreePath {
    pub fn depth(&self) -> usize {
        self.0.len()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShelfMode {
    Cut,
    CopyRef,
    ClonePane,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Shelf {
    pub selected: Vec<TreePath>,
    pub layout_name: String,
    pub mode: Option<ShelfMode>,
}

impl Shelf {
    pub fn is_empty(&self) -> bool {
        self.selected.is_empty() && self.mode.is_none()
    }

    pub fn clear(&mut self) {
        self.selected.clear();
        self.mode = None;
    }

    pub fn toggle_select(&mut self, layout_name: &str, path: TreePath) {
        if self.layout_name != layout_name {
            self.selected.clear();
            self.layout_name = layout_name.to_string();
        }
        self.mode = None;
        if let Some(pos) = self.selected.iter().position(|p| p == &path) {
            self.selected.remove(pos);
        } else {
            self.selected.push(path);
        }
    }

    pub fn mark(&mut self, layout_name: &str, current: TreePath, mode: ShelfMode) {
        if self.layout_name != layout_name || self.selected.is_empty() {
            self.layout_name = layout_name.to_string();
            self.selected = vec![current];
        }
        self.mode = Some(mode);
    }
}

pub fn items_of<'a>(state: &'a State, layout_name: &str) -> Option<&'a [TreeEntry]> {
    match &state.layouts.by_name(layout_name)?.kind {
        LayoutKind::Tree { items, .. } => Some(items),
        _ => None,
    }
}

pub fn items_of_mut<'a>(
    state: &'a mut State,
    layout_name: &str,
) -> Option<(&'a mut usize, &'a mut Vec<TreeEntry>)> {
    match &mut state.layouts.by_name_mut(layout_name)?.kind {
        LayoutKind::Tree { active, items } => Some((active, items)),
        _ => None,
    }
}

pub fn entry_at<'a>(items: &'a [TreeEntry], path: &TreePath) -> Option<&'a TreeEntry> {
    let mut list = items;
    let mut current: Option<&TreeEntry> = None;
    for &idx in &path.0 {
        let entry = list.get(idx)?;
        current = Some(entry);
        list = match entry {
            TreeEntry::Group(g) => &g.items,
            TreeEntry::Ref(_) => &[],
        };
    }
    current
}

pub fn entry_at_mut<'a>(items: &'a mut [TreeEntry], path: &TreePath) -> Option<&'a mut TreeEntry> {
    if path.0.is_empty() {
        return None;
    }
    let mut list = items;
    let last = path.0.len() - 1;
    for &idx in &path.0[..last] {
        match list.get_mut(idx)? {
            TreeEntry::Group(g) => list = &mut g.items,
            TreeEntry::Ref(_) => return None,
        }
    }
    list.get_mut(path.0[last])
}

pub fn sibling_list<'a>(items: &'a [TreeEntry], parent: &[usize]) -> Option<&'a [TreeEntry]> {
    let mut list = items;
    for &idx in parent {
        match list.get(idx)? {
            TreeEntry::Group(g) => list = &g.items,
            TreeEntry::Ref(_) => return None,
        }
    }
    Some(list)
}

pub fn sibling_list_mut<'a>(
    items: &'a mut Vec<TreeEntry>,
    parent: &[usize],
) -> Option<&'a mut Vec<TreeEntry>> {
    let mut list = items;
    for &idx in parent {
        match list.get_mut(idx)? {
            TreeEntry::Group(g) => list = &mut g.items,
            TreeEntry::Ref(_) => return None,
        }
    }
    Some(list)
}

/// Normalize a cursor path against the current tree layout, falling back to active chain.
pub fn normalize_cursor(state: &State, layout_name: &str, cursor: &mut TreePath) {
    let Some(items) = items_of(state, layout_name) else {
        cursor.0.clear();
        return;
    };
    if items.is_empty() {
        cursor.0.clear();
        return;
    }
    // Truncate/clamp existing path to valid indices.
    let mut valid = Vec::new();
    let mut list = items;
    for &idx in &cursor.0 {
        if list.is_empty() {
            break;
        }
        let clamped = idx.min(list.len() - 1);
        valid.push(clamped);
        match &list[clamped] {
            TreeEntry::Group(g) => list = &g.items,
            TreeEntry::Ref(_) => break,
        }
    }
    if valid.is_empty() {
        // Descend along active indices to the active leaf/ref.
        let active_root = match &state.layouts.by_name(layout_name).unwrap().kind {
            LayoutKind::Tree { active, .. } => (*active).min(items.len() - 1),
            _ => 0,
        };
        valid.push(active_root);
        let mut list = &items[active_root];
        while let TreeEntry::Group(g) = list {
            if g.items.is_empty() {
                break;
            }
            let idx = g.active.min(g.items.len() - 1);
            valid.push(idx);
            list = &g.items[idx];
        }
    }
    cursor.0 = valid;
}

/// Find the path to a specific `RefTarget` (or pane inside a referenced frame).
pub fn find_target_path(state: &State, layout_name: &str, target: RefTarget) -> Option<TreePath> {
    let items = items_of(state, layout_name)?;
    let mut path = Vec::new();
    if search_path(state, items, target, &mut path) {
        Some(TreePath(path))
    } else {
        None
    }
}

fn search_path(
    state: &State,
    items: &[TreeEntry],
    target: RefTarget,
    path: &mut Vec<usize>,
) -> bool {
    for (i, entry) in items.iter().enumerate() {
        path.push(i);
        match entry {
            TreeEntry::Ref(r) => {
                let matched = *r == target
                    || match (*r, target) {
                        (RefTarget::Frame(fid), RefTarget::Pane(pid)) => {
                            state.frame(fid).is_some_and(|f| f.contains(pid))
                        }
                        _ => false,
                    };
                if matched {
                    return true;
                }
            }
            TreeEntry::Group(g) => {
                if search_path(state, &g.items, target, path) {
                    return true;
                }
            }
        }
        path.pop();
    }
    false
}

/// Update `active` indices along the cursor path so rearrangements remember active children.
pub fn sync_active(state: &mut State, layout_name: &str, cursor: &TreePath) {
    let Some((root_active, items)) = items_of_mut(state, layout_name) else {
        return;
    };
    let Some(&first) = cursor.0.first() else {
        return;
    };
    if first < items.len() {
        *root_active = first;
    }
    let mut list = items.as_mut_slice();
    for (&idx, &next_idx) in cursor.0.iter().zip(cursor.0.iter().skip(1)) {
        if let Some(TreeEntry::Group(g)) = list.get_mut(idx) {
            if next_idx < g.items.len() {
                g.active = next_idx;
            }
            list = &mut g.items;
        } else {
            break;
        }
    }
}

pub fn step_vertical(state: &mut State, layout_name: &str, cursor: &mut TreePath, delta: isize) {
    normalize_cursor(state, layout_name, cursor);
    let Some(items) = items_of(state, layout_name) else {
        return;
    };
    if cursor.0.is_empty() {
        return;
    }
    let parent = &cursor.0[..cursor.0.len() - 1];
    let Some(siblings) = sibling_list(items, parent) else {
        return;
    };
    if siblings.is_empty() {
        return;
    }
    let last = cursor.0.last_mut().unwrap();
    *last = last
        .saturating_add_signed(delta)
        .min(siblings.len().saturating_sub(1));
    sync_active(state, layout_name, cursor);
}

pub fn step_left(state: &State, layout_name: &str, cursor: &mut TreePath) {
    normalize_cursor(state, layout_name, cursor);
    if cursor.0.len() > 1 {
        cursor.0.pop();
    }
}

pub fn step_right(state: &mut State, layout_name: &str, cursor: &mut TreePath) {
    normalize_cursor(state, layout_name, cursor);
    let next_child = {
        let Some(items) = items_of(state, layout_name) else {
            return;
        };
        match entry_at(items, cursor) {
            Some(TreeEntry::Group(g)) if !g.items.is_empty() => {
                Some(g.active.min(g.items.len() - 1))
            }
            _ => None,
        }
    };
    if let Some(idx) = next_child {
        cursor.0.push(idx);
        sync_active(state, layout_name, cursor);
    }
}

/// `StartLine` / `Home`: jump to top-level / parent group.
pub fn jump_start(state: &State, layout_name: &str, cursor: &mut TreePath) {
    normalize_cursor(state, layout_name, cursor);
    if cursor.0.len() > 1 {
        cursor.0.truncate(1);
    }
}

/// `EndLine` / `End`: descend down active children to the active pane/frame reference.
pub fn jump_end(state: &mut State, layout_name: &str, cursor: &mut TreePath) {
    normalize_cursor(state, layout_name, cursor);
    loop {
        let next = {
            let Some(items) = items_of(state, layout_name) else {
                break;
            };
            match entry_at(items, cursor) {
                Some(TreeEntry::Group(g)) if !g.items.is_empty() => {
                    Some(g.active.min(g.items.len() - 1))
                }
                _ => None,
            }
        };
        match next {
            Some(idx) => cursor.0.push(idx),
            None => break,
        }
    }
    sync_active(state, layout_name, cursor);
}

/// Resolve the currently hovered tree entry to a target (descending active children for groups).
pub fn hovered_target(state: &State, layout_name: &str, cursor: &TreePath) -> Option<RefTarget> {
    let items = items_of(state, layout_name)?;
    match entry_at(items, cursor)? {
        TreeEntry::Ref(t) => Some(*t),
        TreeEntry::Group(g) => active_descendant(g),
    }
}

/// Reorder hovered item up (`-1`) or down (`+1`) within its parent group (persisted in state).
pub fn reorder(state: &mut State, layout_name: &str, cursor: &mut TreePath, delta: isize) -> bool {
    normalize_cursor(state, layout_name, cursor);
    if cursor.0.is_empty() {
        return false;
    }
    let parent = cursor.0[..cursor.0.len() - 1].to_vec();
    let idx = *cursor.0.last().unwrap();
    let Some((_, items)) = items_of_mut(state, layout_name) else {
        return false;
    };
    let Some(list) = sibling_list_mut(items, &parent) else {
        return false;
    };
    if list.len() < 2 {
        return false;
    }
    let next = idx
        .saturating_add_signed(delta)
        .min(list.len().saturating_sub(1));
    if idx == next {
        return false;
    }
    list.swap(idx, next);
    *cursor.0.last_mut().unwrap() = next;
    sync_active(state, layout_name, cursor);
    true
}

/// Unlink (`u`): removes ONLY the reference from this tree layout, keeping the pane alive in state.
pub fn unlink(
    state: &mut State,
    layout_name: &str,
    cursor: &mut TreePath,
) -> Result<String, String> {
    normalize_cursor(state, layout_name, cursor);
    if cursor.0.is_empty() {
        return Err("nothing to unlink".into());
    }
    let parent = cursor.0[..cursor.0.len() - 1].to_vec();
    let idx = *cursor.0.last().unwrap();
    let Some((_, items)) = items_of_mut(state, layout_name) else {
        return Err("not a tree layout".into());
    };
    let Some(list) = sibling_list_mut(items, &parent) else {
        return Err("invalid tree path".into());
    };
    match list.get(idx) {
        Some(TreeEntry::Ref(_)) => {
            list.remove(idx);
            normalize_cursor(state, layout_name, cursor);
            Ok("unlinked reference".into())
        }
        Some(TreeEntry::Group(_)) => {
            list.remove(idx);
            normalize_cursor(state, layout_name, cursor);
            Ok("removed group (panes kept in state)".into())
        }
        None => Err("nothing to unlink".into()),
    }
}

/// Delete (`x`): deletes a pane from state (stops process & removes everywhere),
/// or removes a group (unlinking references without deleting panes referenced elsewhere).
pub fn delete_hovered(
    state: &mut State,
    layout_name: &str,
    cursor: &mut TreePath,
) -> Result<String, String> {
    normalize_cursor(state, layout_name, cursor);
    if cursor.0.is_empty() {
        return Err("nothing to remove".into());
    }
    let entry = items_of(state, layout_name)
        .and_then(|items| entry_at(items, cursor))
        .cloned()
        .ok_or("nothing to remove")?;
    match entry {
        TreeEntry::Ref(RefTarget::Pane(pid)) => {
            state.remove_pane(pid);
            normalize_cursor(state, layout_name, cursor);
            Ok(format!("deleted pane {pid}"))
        }
        TreeEntry::Ref(RefTarget::Frame(fid)) => {
            let panes = state
                .frame(fid)
                .map(crate::state::Frame::panes)
                .unwrap_or_default();
            for pid in panes {
                state.remove_pane(pid);
            }
            normalize_cursor(state, layout_name, cursor);
            Ok(format!("deleted frame {fid}"))
        }
        TreeEntry::Group(group) => {
            // Remove the group from this layout; keep any panes still referenced elsewhere.
            let mut candidate_panes = Vec::new();
            collect_group_panes(state, &group, &mut candidate_panes);
            let parent = cursor.0[..cursor.0.len() - 1].to_vec();
            let idx = *cursor.0.last().unwrap();
            if let Some((_, items)) = items_of_mut(state, layout_name)
                && let Some(list) = sibling_list_mut(items, &parent)
                && idx < list.len()
            {
                list.remove(idx);
            }
            // Panes NOT referenced anywhere else in manual layouts stay alive? README:
            // "Deleting a group in a manual layout removes that group (unlinking its
            // references without deleting panes referenced elsewhere, unless confirmed)."
            // So removing the group cleanly unlinks its refs without killing shared panes!
            let _ = candidate_panes;
            normalize_cursor(state, layout_name, cursor);
            Ok(format!("removed group {}", group.name))
        }
    }
}

fn collect_group_panes(state: &State, group: &TreeGroup, out: &mut Vec<u64>) {
    for entry in &group.items {
        match entry {
            TreeEntry::Ref(RefTarget::Pane(pid)) => out.push(*pid),
            TreeEntry::Ref(RefTarget::Frame(fid)) => {
                if let Some(f) = state.frame(*fid) {
                    out.extend(f.panes());
                }
            }
            TreeEntry::Group(child) => collect_group_panes(state, child, out),
        }
    }
}

/// Create a new group or pane at the current cursor level.
pub fn add_at(
    state: &mut State,
    layout_name: &str,
    cursor: &mut TreePath,
    name: Option<String>,
    shell: &str,
    cwd: Option<String>,
) -> Result<u64, String> {
    normalize_cursor(state, layout_name, cursor);
    let hovered = items_of(state, layout_name)
        .and_then(|items| entry_at(items, cursor))
        .cloned();
    match hovered {
        Some(TreeEntry::Group(g)) => {
            // Create a sibling group with a fresh pane nested inside at matching depth.
            let depth = group_leaf_depth(&g);
            let pane_id = state.create_pane(None, shell.into(), Vec::new(), cwd, false);
            let mut inner = TreeEntry::Ref(RefTarget::Pane(pane_id));
            let roles = ["window", "workspace", "session"];
            for d in 0..depth.saturating_sub(1) {
                let role = roles.get(d).map(|s| (*s).to_string());
                let auto = format!("group-{}", state.panes.len() + d + 1);
                let mut child = TreeGroup::new(auto, role);
                child.items.push(inner);
                inner = TreeEntry::Group(child);
            }
            let group_name = name
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| format!("group-{}", state.panes.len()));
            let mut new_group = TreeGroup::new(group_name, g.role.clone());
            new_group.items.push(inner);

            let parent = cursor.0[..cursor.0.len() - 1].to_vec();
            let idx = *cursor.0.last().unwrap();
            if let Some((_, items)) = items_of_mut(state, layout_name)
                && let Some(list) = sibling_list_mut(items, &parent)
            {
                list.insert(idx + 1, TreeEntry::Group(new_group));
                *cursor.0.last_mut().unwrap() = idx + 1;
            }
            sync_active(state, layout_name, cursor);
            Ok(pane_id)
        }
        Some(TreeEntry::Ref(_)) | None => {
            let pane_name = name.filter(|s| !s.trim().is_empty()).or_else(|| {
                Some(format!(
                    "pane-{}",
                    state.next_pane.max(state.panes.len() as u64 + 1)
                ))
            });
            let pane_id = state.create_pane(pane_name, shell.into(), Vec::new(), cwd, false);
            if cursor.0.is_empty() {
                if let Some((_, items)) = items_of_mut(state, layout_name) {
                    items.push(TreeEntry::Ref(RefTarget::Pane(pane_id)));
                    cursor.0 = vec![items.len() - 1];
                }
            } else {
                let parent = cursor.0[..cursor.0.len() - 1].to_vec();
                let idx = *cursor.0.last().unwrap();
                if let Some((_, items)) = items_of_mut(state, layout_name)
                    && let Some(list) = sibling_list_mut(items, &parent)
                {
                    list.insert(idx + 1, TreeEntry::Ref(RefTarget::Pane(pane_id)));
                    *cursor.0.last_mut().unwrap() = idx + 1;
                }
            }
            sync_active(state, layout_name, cursor);
            Ok(pane_id)
        }
    }
}

fn group_leaf_depth(group: &TreeGroup) -> usize {
    match group.items.first() {
        Some(TreeEntry::Group(child)) => 1 + group_leaf_depth(child),
        _ => 1,
    }
}

/// Rename the hovered group or pane (pane rename updates everywhere in state!).
pub fn rename_at(
    state: &mut State,
    layout_name: &str,
    cursor: &TreePath,
    new_name: &str,
) -> Result<(), String> {
    let trimmed = new_name.trim();
    if trimmed.is_empty() {
        return Err("name cannot be empty".into());
    }
    let target = items_of(state, layout_name)
        .and_then(|items| entry_at(items, cursor))
        .cloned()
        .ok_or("nothing selected to rename")?;
    match target {
        TreeEntry::Group(_) => {
            if let Some((_, items)) = items_of_mut(state, layout_name)
                && let Some(TreeEntry::Group(g)) = entry_at_mut(items, cursor)
            {
                g.name = trimmed.to_string();
                return Ok(());
            }
            Err("group not found".into())
        }
        TreeEntry::Ref(r) => {
            let pid = state.resolve_pane(r).ok_or("pane not found")?;
            state.rename_pane(pid, trimmed)
        }
    }
}

/// Paste shelf items after (`before = false`) or before (`before = true`) the hovered item
/// (or at end/start when hovering a group).
pub fn paste(
    state: &mut State,
    dest_layout: &str,
    cursor: &mut TreePath,
    shelf: &mut Shelf,
    before: bool,
) -> Result<String, String> {
    let Some(mode) = shelf.mode else {
        return Err("nothing on shelf (use d, y, or Y first)".into());
    };
    if shelf.selected.is_empty() {
        return Err("nothing selected on shelf".into());
    }
    normalize_cursor(state, dest_layout, cursor);

    // Snapshot entries from source layout.
    let src_layout = shelf.layout_name.clone();
    let mut paths = shelf.selected.clone();
    // Deduplicate and sort source paths.
    paths.sort_by(|a, b| a.0.cmp(&b.0));
    paths.dedup();

    let mut entries = Vec::new();
    if let Some(src_items) = items_of(state, &src_layout) {
        for p in &paths {
            if let Some(e) = entry_at(src_items, p) {
                entries.push(e.clone());
            }
        }
    }
    if entries.is_empty() {
        shelf.clear();
        return Err("shelf items are gone".into());
    }

    // Clone creates brand-new panes (fresh processes, no Pi session badge).
    let produced: Vec<TreeEntry> = match mode {
        ShelfMode::Cut | ShelfMode::CopyRef => entries,
        ShelfMode::ClonePane => entries
            .into_iter()
            .filter_map(|e| clone_entry(state, e))
            .collect(),
    };

    // Determine destination list and insertion index.
    let dest_is_group = items_of(state, dest_layout)
        .and_then(|items| entry_at(items, cursor))
        .is_some_and(|e| matches!(e, TreeEntry::Group(_)));
    let pasting_refs = produced.iter().all(|e| matches!(e, TreeEntry::Ref(_)));

    let (mut dest_parent, mut dest_idx) = if cursor.0.is_empty() {
        (Vec::new(), 0)
    } else if dest_is_group && pasting_refs {
        // Paste inside the hovered group (at start if `before`, end if `after`).
        let len = match items_of(state, dest_layout).and_then(|i| entry_at(i, cursor)) {
            Some(TreeEntry::Group(g)) => g.items.len(),
            _ => 0,
        };
        (cursor.0.clone(), if before { 0 } else { len })
    } else {
        let parent = cursor.0[..cursor.0.len() - 1].to_vec();
        let idx = *cursor.0.last().unwrap();
        (parent, if before { idx } else { idx + 1 })
    };

    // For Cut, remove source entries in reverse path order and adjust destination if same parent.
    if mode == ShelfMode::Cut {
        // Guard against pasting a group inside itself.
        if src_layout == dest_layout && paths.iter().any(|p| dest_parent.starts_with(&p.0)) {
            return Err("cannot move a group inside itself".into());
        }
        let mut rev = paths.clone();
        rev.sort_by(|a, b| b.0.cmp(&a.0));
        if let Some((_, src_items)) = items_of_mut(state, &src_layout) {
            for p in &rev {
                if p.0.is_empty() {
                    continue;
                }
                let p_parent = &p.0[..p.0.len() - 1];
                let p_idx = *p.0.last().unwrap();
                if src_layout == dest_layout {
                    if p_parent == dest_parent.as_slice() && p_idx < dest_idx {
                        dest_idx = dest_idx.saturating_sub(1);
                    } else if dest_parent.len() > p_parent.len()
                        && dest_parent[..p_parent.len()] == *p_parent
                        && p_idx < dest_parent[p_parent.len()]
                    {
                        dest_parent[p_parent.len()] -= 1;
                    }
                }
                if let Some(list) = sibling_list_mut(src_items, p_parent)
                    && p_idx < list.len()
                {
                    list.remove(p_idx);
                }
            }
        }
    }

    // Insert produced entries at destination.
    let count = produced.len();
    if let Some((_, items)) = items_of_mut(state, dest_layout)
        && let Some(list) = sibling_list_mut(items, &dest_parent)
    {
        let at = dest_idx.min(list.len());
        for (offset, entry) in produced.into_iter().enumerate() {
            list.insert(at + offset, entry);
        }
        let mut new_cursor = dest_parent;
        new_cursor.push(at);
        cursor.0 = new_cursor;
    }
    sync_active(state, dest_layout, cursor);

    let verb = match mode {
        ShelfMode::Cut => {
            shelf.clear();
            "moved"
        }
        ShelfMode::CopyRef => "linked",
        ShelfMode::ClonePane => "cloned",
    };
    Ok(format!("{verb} {count} item(s)"))
}

fn clone_entry(state: &mut State, entry: TreeEntry) -> Option<TreeEntry> {
    match entry {
        TreeEntry::Ref(RefTarget::Pane(pid)) => {
            let cloned = state.clone_pane(pid)?;
            Some(TreeEntry::Ref(RefTarget::Pane(cloned)))
        }
        TreeEntry::Ref(RefTarget::Frame(fid)) => {
            let frame = state.frame(fid)?.clone();
            let mut remap = std::collections::HashMap::new();
            for pid in frame.panes() {
                let new_pid = state.clone_pane(pid)?;
                remap.insert(pid, new_pid);
            }
            let new_fid = state.alloc_frame_id();
            let new_root = remap_tile(&frame.root, &remap);
            let new_active = frame.active.and_then(|a| remap.get(&a).copied());
            state.frames.push(crate::state::Frame {
                id: new_fid,
                layout: frame.layout,
                active: new_active,
                root: new_root,
            });
            Some(TreeEntry::Ref(RefTarget::Frame(new_fid)))
        }
        TreeEntry::Group(mut g) => {
            let mut new_items = Vec::new();
            for child in g.items {
                if let Some(c) = clone_entry(state, child) {
                    new_items.push(c);
                }
            }
            g.items = new_items;
            Some(TreeEntry::Group(g))
        }
    }
}

fn remap_tile(
    tile: &crate::state::Tile,
    map: &std::collections::HashMap<u64, u64>,
) -> crate::state::Tile {
    match tile {
        crate::state::Tile::Leaf(id) => crate::state::Tile::Leaf(map[id]),
        crate::state::Tile::Split(s) => crate::state::Tile::Split(Box::new(crate::state::Split {
            axis: s.axis,
            share: s.share,
            first: remap_tile(&s.first, map),
            second: remap_tile(&s.second, map),
        })),
    }
}

/// Build the yazi-style columns visible for a tree layout & cursor.
/// Each column is `(title, entries, selected_index, is_focused, column_parent_path)`.
pub struct TreeColumn<'a> {
    pub title: String,
    pub entries: &'a [TreeEntry],
    pub selected: usize,
    pub focused: bool,
    pub parent_path: Vec<usize>,
}

pub fn columns<'a>(state: &'a State, layout_name: &str, cursor: &TreePath) -> Vec<TreeColumn<'a>> {
    let Some(root_items) = items_of(state, layout_name) else {
        return Vec::new();
    };
    if root_items.is_empty() {
        return vec![TreeColumn {
            title: layout_name.to_string(),
            entries: root_items,
            selected: 0,
            focused: true,
            parent_path: Vec::new(),
        }];
    }
    let mut cols = Vec::new();
    let mut list = root_items;
    let mut title = layout_name.to_string();
    let mut parent = Vec::new();
    let mut seen_depth = 0usize;

    for &idx in &cursor.0 {
        if list.is_empty() {
            break;
        }
        let sel = idx.min(list.len() - 1);
        seen_depth += 1;
        let focused = seen_depth == cursor.0.len();
        cols.push(TreeColumn {
            title: title.clone(),
            entries: list,
            selected: sel,
            focused,
            parent_path: parent.clone(),
        });
        parent.push(sel);
        match &list[sel] {
            TreeEntry::Group(g) => {
                title = g.name.clone();
                list = &g.items;
            }
            TreeEntry::Ref(_) => {
                list = &[];
                break;
            }
        }
    }
    // Also show one lookahead column for the hovered group's children.
    if !list.is_empty() {
        let sel = match entry_at(root_items, cursor) {
            Some(TreeEntry::Group(g)) => g.active.min(list.len() - 1),
            _ => 0,
        };
        cols.push(TreeColumn {
            title,
            entries: list,
            selected: sel,
            focused: false,
            parent_path: parent,
        });
    }
    cols
}

/// Set of pane IDs selected on shelf (for highlighting).
pub fn selected_paths_in<'a>(shelf: &'a Shelf, layout_name: &str) -> HashSet<&'a TreePath> {
    if shelf.layout_name == layout_name {
        shelf.selected.iter().collect()
    } else {
        HashSet::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unlink_keeps_pane_while_delete_removes_it_everywhere() {
        let mut s = crate::state::tests::sample();
        let mut cursor = TreePath(vec![0, 0, 0, 0]);
        let mut shelf = Shelf::default();
        // Copy reference of pane 1 and paste after it -> pane 1 appears twice.
        shelf.mark("tree", cursor.clone(), ShelfMode::CopyRef);
        paste(&mut s, "tree", &mut cursor, &mut shelf, false).unwrap();
        assert_eq!(cursor, TreePath(vec![0, 0, 0, 1]));
        // Unlink the second reference: pane 1 still exists in state!
        unlink(&mut s, "tree", &mut cursor).unwrap();
        assert!(s.pane(1).is_some());
        // Clone pane 1: creates brand-new pane 4 with no pi_session.
        s.pane_mut(1).unwrap().pi_session = Some(crate::agent::PiSession {
            command: "pi".into(),
            id: "sess-1".into(),
        });
        cursor = TreePath(vec![0, 0, 0, 0]);
        shelf.clear();
        shelf.mark("tree", cursor.clone(), ShelfMode::ClonePane);
        paste(&mut s, "tree", &mut cursor, &mut shelf, false).unwrap();
        assert_eq!(s.panes.len(), 4);
        assert!(s.pane(4).unwrap().pi_session.is_none());
        // Delete pane 4: removes from state completely.
        delete_hovered(&mut s, "tree", &mut cursor).unwrap();
        assert!(s.pane(4).is_none());
    }
}
