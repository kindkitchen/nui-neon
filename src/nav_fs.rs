//! Filesystem Navigation Layout (`fs`): dynamic grouping of all panes by running directory (`cwd`).
//! Merges single-path intermediate folders, uses shared common root, lists folders alphabetically
//! before panes, puts unknown-cwd panes at the top, and keeps cursor by path as shells `cd`.

use std::path::{Component, Path, PathBuf};

use crate::state::State;

pub struct FsTree {
    nodes: Vec<Node>,
}

struct Node {
    parent: Option<usize>,
    children: Vec<usize>,
    item: FsItem,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FsItem {
    Folder(PathBuf),
    Pane(u64),
}

type Leaf<'a> = (u64, Vec<Component<'a>>);

impl FsTree {
    pub fn build(state: &State) -> Self {
        let leaves: Vec<Leaf> = state
            .panes
            .iter()
            .map(|p| {
                let path = p
                    .cwd
                    .as_deref()
                    .filter(|c| !c.is_empty())
                    .map_or_else(Vec::new, |cwd| Path::new(cwd).components().collect());
                (p.id, path)
            })
            .collect();
        let known: Vec<&[Component]> = leaves
            .iter()
            .map(|(_, path)| path.as_slice())
            .filter(|path| !path.is_empty())
            .collect();
        let shared = known
            .iter()
            .map(|path| common(known[0], path))
            .min()
            .unwrap_or(0);
        let root = known
            .first()
            .map_or_else(PathBuf::new, |path| path[..shared].iter().collect());
        let mut tree = Self {
            nodes: vec![Node {
                parent: None,
                children: Vec::new(),
                item: FsItem::Folder(root),
            }],
        };
        tree.grow(0, shared, leaves);
        tree
    }

    fn grow(&mut self, parent: usize, depth: usize, leaves: Vec<Leaf>) {
        let (unknown, with_path): (Vec<Leaf>, Vec<Leaf>) =
            leaves.into_iter().partition(|(_, path)| path.is_empty());
        let (here, deeper): (Vec<Leaf>, Vec<Leaf>) = with_path
            .into_iter()
            .partition(|(_, path)| path.len() <= depth);

        // Panes with unknown directory appear at the top of root.
        for (pid, _) in unknown {
            self.push(parent, FsItem::Pane(pid));
        }

        let mut groups: Vec<Vec<Leaf>> = Vec::new();
        for leaf in deeper {
            match groups.iter_mut().find(|g| g[0].1[depth] == leaf.1[depth]) {
                Some(g) => g.push(leaf),
                None => groups.push(vec![leaf]),
            }
        }
        groups.sort_by_cached_key(|g| {
            let name = g[0].1[depth].as_os_str().to_string_lossy().into_owned();
            (name.to_lowercase(), name)
        });
        for group in groups {
            let shared = group
                .iter()
                .map(|(_, path)| common(&group[0].1, path))
                .min()
                .unwrap_or(depth + 1);
            let path = group[0].1[..shared].iter().collect();
            let node = self.push(parent, FsItem::Folder(path));
            self.grow(node, shared, group);
        }
        for (pid, _) in here {
            self.push(parent, FsItem::Pane(pid));
        }
    }

    fn push(&mut self, parent: usize, item: FsItem) -> usize {
        self.nodes.push(Node {
            parent: Some(parent),
            children: Vec::new(),
            item,
        });
        let idx = self.nodes.len() - 1;
        self.nodes[parent].children.push(idx);
        idx
    }

    pub fn item(&self, node: usize) -> &FsItem {
        &self.nodes[node].item
    }

    pub fn parent(&self, node: usize) -> Option<usize> {
        self.nodes[node].parent
    }

    pub fn children(&self, node: usize) -> &[usize] {
        &self.nodes[node].children
    }

    pub fn folder_path(&self, node: usize) -> Option<String> {
        match self.item(node) {
            FsItem::Folder(p) => Some(p.to_string_lossy().into_owned()),
            FsItem::Pane(_) => None,
        }
    }

    pub fn leaf(&self, pane_id: u64) -> Option<usize> {
        self.nodes
            .iter()
            .position(|n| n.item == FsItem::Pane(pane_id))
    }

    pub fn chain(&self, mut node: usize) -> Vec<usize> {
        let mut chain = Vec::new();
        while let Some(parent) = self.parent(node) {
            chain.push(node);
            node = parent;
        }
        chain.reverse();
        chain
    }

    pub fn first_pane(&self, mut node: usize) -> Option<u64> {
        while let Some(&child) = self.children(node).first() {
            node = child;
        }
        match self.item(node) {
            FsItem::Pane(id) => Some(*id),
            FsItem::Folder(_) => None,
        }
    }

    pub fn name(&self, node: usize, home: Option<&Path>) -> String {
        let parent = self.parent(node).map(|p| self.item(p));
        let (FsItem::Folder(path), Some(FsItem::Folder(parent))) = (self.item(node), parent) else {
            return String::new();
        };
        match home.filter(|h| path.starts_with(h) && !parent.starts_with(h)) {
            Some(h) => tilde(path, Some(h)),
            None => path
                .strip_prefix(parent)
                .unwrap_or(path)
                .display()
                .to_string(),
        }
    }

    pub fn title(&self, node: usize, home: Option<&Path>) -> String {
        match self.item(node) {
            FsItem::Folder(path) => {
                if path.as_os_str().is_empty() {
                    "?".into()
                } else {
                    tilde(path, home)
                }
            }
            FsItem::Pane(_) => String::new(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FsCursor {
    pub pane_id: Option<u64>,
    pub folder: Option<String>,
}

pub struct FsView {
    pub tree: FsTree,
    pub chain: Vec<usize>,
    pub hovered: usize,
}

impl FsView {
    pub fn build(state: &State, cursor: &FsCursor) -> Option<Self> {
        let tree = FsTree::build(state);
        let pane_id = cursor
            .pane_id
            .filter(|id| state.pane(*id).is_some())
            .or_else(|| state.panes.first().map(|p| p.id))?;
        let leaf = tree.leaf(pane_id)?;
        let chain = tree.chain(leaf);
        if chain.is_empty() {
            return None;
        }
        let last = chain.len() - 1;
        let hovered = cursor.folder.as_deref().map_or(last, |folder| {
            let folder = Path::new(folder);
            chain
                .iter()
                .position(|&node| match tree.item(node) {
                    FsItem::Folder(path) => !folder.starts_with(path) || folder == path,
                    FsItem::Pane(_) => true,
                })
                .unwrap_or(last)
        });
        Some(Self {
            tree,
            chain,
            hovered,
        })
    }

    pub fn node(&self) -> usize {
        self.chain[self.hovered]
    }

    pub fn center(&self) -> usize {
        self.tree.parent(self.node()).unwrap_or(0)
    }

    pub fn next(&self) -> Option<usize> {
        self.chain.get(self.hovered + 1).copied()
    }
}

pub fn step(state: &State, cursor: &mut FsCursor, delta: isize) {
    let Some(view) = FsView::build(state, cursor) else {
        return;
    };
    let list = view.tree.children(view.center());
    if list.is_empty() {
        return;
    }
    let idx = list.iter().position(|&n| n == view.node()).unwrap_or(0);
    let next_idx = idx
        .saturating_add_signed(delta)
        .min(list.len().saturating_sub(1));
    let node = list[next_idx];
    if let Some(pid) = view.tree.first_pane(node) {
        cursor.pane_id = Some(pid);
        cursor.folder = view.tree.folder_path(node);
    }
}

pub fn inward(state: &State, cursor: &mut FsCursor) {
    if let Some(view) = FsView::build(state, cursor)
        && let Some(next) = view.next()
    {
        cursor.folder = view.tree.folder_path(next);
    }
}

pub fn outward(state: &State, cursor: &mut FsCursor) {
    if let Some(view) = FsView::build(state, cursor)
        && view.hovered > 0
    {
        cursor.folder = view.tree.folder_path(view.center());
    }
}

/// Returns `Some(pane_id)` when Enter opens a pane; returns `None` when stepping into a folder.
pub fn enter(state: &State, cursor: &mut FsCursor) -> Option<u64> {
    let view = FsView::build(state, cursor)?;
    match view.next() {
        Some(next) => {
            cursor.folder = view.tree.folder_path(next);
            None
        }
        None => match view.tree.item(view.node()) {
            FsItem::Pane(id) => Some(*id),
            FsItem::Folder(_) => view.tree.first_pane(view.node()),
        },
    }
}

pub fn tilde(path: &Path, home: Option<&Path>) -> String {
    match home.and_then(|home| path.strip_prefix(home).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

pub fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|h| h.is_absolute())
}

fn common(a: &[Component], b: &[Component]) -> usize {
    a.iter().zip(b).take_while(|(a, b)| a == b).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_merges_single_paths_and_puts_unknown_at_top() {
        let mut s = crate::state::tests::sample();
        s.pane_mut(1).unwrap().cwd = Some("/home/me/nui/neon".into());
        s.pane_mut(2).unwrap().cwd = Some("/home/me/nui/web/src".into());
        s.pane_mut(3).unwrap().cwd = None;
        let tree = FsTree::build(&s);
        assert_eq!(tree.title(0, None), "/home/me/nui");
        let kids = tree.children(0);
        // Unknown cwd pane 3 is at top, followed by sorted folders `neon`, `web/src`.
        assert_eq!(tree.item(kids[0]), &FsItem::Pane(3));
        assert_eq!(tree.name(kids[1], None), "neon");
        assert_eq!(tree.name(kids[2], None), "web/src");
    }
}
