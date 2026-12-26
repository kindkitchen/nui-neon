//! Authoritative state model for nui-neon.
//!
//! 1. State is the single source of truth.
//! 2. Pane is the atomic primitive (1 pane = 1 terminal process declaration).
//! 3. Frames are optional saved binary split trees over pane IDs.
//! 4. Navigation Layouts are persisted, reference-only maps over panes and frames.
//! 5. Containers are pure edge-anchored overlay placements (no embedded terminal rows).
//! 6. Clients are ephemeral connected viewer presence.

use std::collections::{HashMap, HashSet};

use ratatui::layout::{Position, Rect};
use serde::{Deserialize, Serialize};

use crate::{activity::Activities, agent::PiSession};

pub const STATE_VERSION: u64 = 1;
pub const SPLIT_WHOLE: u16 = 1000;
pub const SPLIT_DEFAULT_SHARE: u16 = 500;
pub const VISITS_RECENT_LIMIT: usize = 20;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    #[default]
    Running,
    Stopped,
    Exited,
}

impl Status {
    pub fn name(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Stopped => "stopped",
            Self::Exited => "exited",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "running" => Some(Self::Running),
            "stopped" => Some(Self::Stopped),
            "exited" => Some(Self::Exited),
            _ => None,
        }
    }
}

/// Atomic primitive: one unique declaration owning one terminal process.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Pane {
    pub id: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub command: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    pub status: Status,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pi_session: Option<PiSession>,
}

impl Default for Pane {
    fn default() -> Self {
        Self {
            id: 0,
            name: None,
            command: "/bin/sh".into(),
            args: Vec::new(),
            cwd: None,
            status: Status::Running,
            exit: None,
            pid: None,
            program: None,
            title: None,
            pi_session: None,
        }
    }
}

impl Pane {
    pub fn new(id: u64, command: impl Into<String>, cwd: Option<String>) -> Self {
        Self {
            id,
            command: command.into(),
            cwd,
            status: Status::Running,
            ..Self::default()
        }
    }

    /// Display label: explicit name, else runtime title/program, else command basename.
    pub fn label(&self) -> String {
        if let Some(name) = self.name.as_deref().filter(|s| !s.is_empty()) {
            return name.to_string();
        }
        if let Some(program) = self.program.as_deref().filter(|s| !s.is_empty()) {
            return program.to_string();
        }
        if let Some(title) = self.title.as_deref().filter(|s| !s.is_empty()) {
            return title.to_string();
        }
        let base = std::path::Path::new(&self.command)
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.command);
        if base.is_empty() {
            format!("pane-{}", self.id)
        } else {
            base.to_string()
        }
    }
}

/// Runtime observations fed back into state as facts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Observation {
    pub program: Option<String>,
    pub cwd: Option<String>,
    pub title: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fact {
    Pid(u64, Option<u32>),
    Failed(u64, String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Axis {
    /// Top and bottom split, separated by a horizontal line.
    Horizontal,
    /// Left and right split, separated by a vertical line.
    Vertical,
}

impl Axis {
    pub fn name(self) -> &'static str {
        match self {
            Self::Horizontal => "horizontal",
            Self::Vertical => "vertical",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "horizontal" => Some(Self::Horizontal),
            "vertical" => Some(Self::Vertical),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tile {
    Leaf(u64),
    Split(Box<Split>),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Split {
    pub axis: Axis,
    /// Share of usable extent going to `first`, in thousandths (1..=999).
    pub share: u16,
    pub first: Tile,
    pub second: Tile,
}

/// Uniquely identifies one split divider inside a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Divider {
    pub frame: u64,
    pub first: u64,
    pub second: u64,
}

impl Tile {
    pub fn first_pane(&self) -> u64 {
        match self {
            Self::Leaf(id) => *id,
            Self::Split(s) => s.first.first_pane(),
        }
    }

    pub fn contains(&self, pane: u64) -> bool {
        match self {
            Self::Leaf(id) => *id == pane,
            Self::Split(s) => s.contains(pane),
        }
    }

    pub fn visit(&self, f: &mut impl FnMut(u64)) {
        match self {
            Self::Leaf(id) => f(*id),
            Self::Split(s) => s.visit(f),
        }
    }

    pub fn panes(&self) -> Vec<u64> {
        let mut out = Vec::new();
        self.visit(&mut |id| out.push(id));
        out
    }

    pub fn insert(&mut self, target: u64, new_pane: u64, axis: Axis) -> bool {
        match self {
            Self::Leaf(id) if *id == target => {
                *self = Self::Split(Box::new(Split::new(axis, target, new_pane)));
                true
            }
            Self::Leaf(_) => false,
            Self::Split(s) => s.insert(target, new_pane, axis),
        }
    }

    pub fn keep(self, pred: &impl Fn(u64) -> bool) -> Option<Self> {
        match self {
            Self::Leaf(id) => pred(id).then_some(Self::Leaf(id)),
            Self::Split(s) => s.keep(pred),
        }
    }

    pub fn resize(&mut self, key: Divider, share: u16) -> bool {
        match self {
            Self::Leaf(_) => false,
            Self::Split(s) => s.resize(key, share),
        }
    }

    pub fn validate(&self, depth: u8) -> Result<(), String> {
        if depth >= 64 {
            return Err("split nesting is too deep".into());
        }
        match self {
            Self::Leaf(id) if *id == 0 => Err("split leaf needs a positive pane id".into()),
            Self::Leaf(_) => Ok(()),
            Self::Split(s) => s.validate(depth),
        }
    }
}

impl Split {
    pub fn new(axis: Axis, first: u64, second: u64) -> Self {
        Self {
            axis,
            share: SPLIT_DEFAULT_SHARE,
            first: Tile::Leaf(first),
            second: Tile::Leaf(second),
        }
    }

    pub fn contains(&self, pane: u64) -> bool {
        self.first.contains(pane) || self.second.contains(pane)
    }

    pub fn visit(&self, f: &mut impl FnMut(u64)) {
        self.first.visit(f);
        self.second.visit(f);
    }

    pub fn divider(&self, frame: u64) -> Divider {
        Divider {
            frame,
            first: self.first.first_pane(),
            second: self.second.first_pane(),
        }
    }

    fn insert(&mut self, target: u64, new_pane: u64, axis: Axis) -> bool {
        self.first.insert(target, new_pane, axis) || self.second.insert(target, new_pane, axis)
    }

    fn keep(self, pred: &impl Fn(u64) -> bool) -> Option<Tile> {
        match (self.first.keep(pred), self.second.keep(pred)) {
            (Some(first), Some(second)) => Some(Tile::Split(Box::new(Self {
                axis: self.axis,
                share: self.share,
                first,
                second,
            }))),
            (a, b) => a.or(b),
        }
    }

    fn resize(&mut self, key: Divider, share: u16) -> bool {
        if self.divider(key.frame) == key {
            self.share = share;
            true
        } else {
            self.first.resize(key, share) || self.second.resize(key, share)
        }
    }

    fn validate(&self, depth: u8) -> Result<(), String> {
        if !(1..SPLIT_WHOLE).contains(&self.share) {
            return Err("split share must be 1 to 999".into());
        }
        self.first.validate(depth + 1)?;
        self.second.validate(depth + 1)
    }
}

/// Saved composition of pane references for viewing multiple panes together.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Frame {
    pub id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active: Option<u64>,
    pub root: Tile,
}

impl Frame {
    pub fn panes(&self) -> Vec<u64> {
        self.root.panes()
    }

    pub fn contains(&self, pane: u64) -> bool {
        self.root.contains(pane)
    }

    pub fn active_pane(&self) -> u64 {
        self.active
            .filter(|id| self.contains(*id))
            .unwrap_or_else(|| self.root.first_pane())
    }
}

/// A reference to either a standalone Pane or a saved Frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RefTarget {
    Pane(u64),
    Frame(u64),
}

/// Manual group or reference entry inside a `tree` navigation layout.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TreeEntry {
    Group(TreeGroup),
    Ref(RefTarget),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TreeGroup {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// 0-based active child index (encoded as 1-based `active=` in KDL).
    #[serde(default)]
    pub active: usize,
    #[serde(default)]
    pub items: Vec<TreeEntry>,
}

impl TreeGroup {
    pub fn new(name: impl Into<String>, role: Option<String>) -> Self {
        Self {
            name: name.into(),
            role,
            active: 0,
            items: Vec::new(),
        }
    }

    pub fn normalize(&mut self, panes: &HashSet<u64>, frames: &HashSet<u64>) {
        self.items.retain_mut(|entry| match entry {
            TreeEntry::Ref(RefTarget::Pane(id)) => panes.contains(id),
            TreeEntry::Ref(RefTarget::Frame(id)) => frames.contains(id),
            TreeEntry::Group(group) => {
                group.normalize(panes, frames);
                true
            }
        });
        if self.items.is_empty() {
            self.active = 0;
        } else {
            self.active = self.active.min(self.items.len() - 1);
        }
    }

    pub fn replace_ref(&mut self, from: RefTarget, to: RefTarget) -> bool {
        let mut changed = false;
        for entry in &mut self.items {
            match entry {
                TreeEntry::Ref(target) if *target == from => {
                    *target = to;
                    changed = true;
                }
                TreeEntry::Group(group) => {
                    changed |= group.replace_ref(from, to);
                }
                TreeEntry::Ref(_) => {}
            }
        }
        // Deduplicate immediate sibling refs when a pane merges into a frame already referenced.
        let mut seen = HashSet::new();
        let before = self.items.len();
        self.items.retain(|entry| match entry {
            TreeEntry::Ref(target) => seen.insert(*target),
            TreeEntry::Group(_) => true,
        });
        if self.items.len() != before {
            changed = true;
            if !self.items.is_empty() {
                self.active = self.active.min(self.items.len() - 1);
            } else {
                self.active = 0;
            }
        }
        changed
    }

    pub fn insert_after_ref(&mut self, anchor: RefTarget, new_ref: RefTarget) -> bool {
        for i in 0..self.items.len() {
            match &mut self.items[i] {
                TreeEntry::Ref(target) if *target == anchor => {
                    self.items.insert(i + 1, TreeEntry::Ref(new_ref));
                    return true;
                }
                TreeEntry::Group(group) => {
                    if group.insert_after_ref(anchor, new_ref) {
                        return true;
                    }
                }
                TreeEntry::Ref(_) => {}
            }
        }
        false
    }

    pub fn remove_ref_everywhere(&mut self, target: RefTarget) {
        self.items.retain_mut(|entry| match entry {
            TreeEntry::Ref(r) => *r != target,
            TreeEntry::Group(group) => {
                group.remove_ref_everywhere(target);
                true
            }
        });
        if self.items.is_empty() {
            self.active = 0;
        } else {
            self.active = self.active.min(self.items.len() - 1);
        }
    }

    /// Append a ref into the active deepest group (or this group if it directly holds refs).
    pub fn append_ref_deep(&mut self, target: RefTarget) {
        if let Some(TreeEntry::Group(child)) = self.items.get_mut(self.active) {
            child.append_ref_deep(target);
        } else if let Some(TreeEntry::Group(child)) = self
            .items
            .iter_mut()
            .find(|e| matches!(e, TreeEntry::Group(_)))
        {
            child.append_ref_deep(target);
        } else {
            self.items.push(TreeEntry::Ref(target));
            self.active = self.items.len() - 1;
        }
    }

    /// Collect paths of group names leading to each referenced target.
    pub fn collect_paths(&self, prefix: &mut Vec<String>, out: &mut Vec<(Vec<String>, RefTarget)>) {
        prefix.push(self.name.clone());
        for entry in &self.items {
            match entry {
                TreeEntry::Ref(target) => out.push((prefix.clone(), *target)),
                TreeEntry::Group(group) => group.collect_paths(prefix, out),
            }
        }
        prefix.pop();
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ListSort {
    #[default]
    Fs,
    Tree,
    Name,
    Manual,
}

impl ListSort {
    pub const ALL: [Self; 4] = [Self::Fs, Self::Tree, Self::Name, Self::Manual];

    pub fn name(self) -> &'static str {
        match self {
            Self::Fs => "fs",
            Self::Tree => "tree",
            Self::Name => "name",
            Self::Manual => "manual",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "fs" => Some(Self::Fs),
            "tree" => Some(Self::Tree),
            "name" => Some(Self::Name),
            "manual" => Some(Self::Manual),
            _ => None,
        }
    }

    pub fn next(self) -> Self {
        let i = Self::ALL.iter().position(|x| *x == self).unwrap_or(0);
        Self::ALL[(i + 1) % Self::ALL.len()]
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SortDirection {
    #[default]
    Asc,
    Desc,
}

impl SortDirection {
    pub fn name(self) -> &'static str {
        match self {
            Self::Asc => "asc",
            Self::Desc => "desc",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "asc" => Some(Self::Asc),
            "desc" => Some(Self::Desc),
            _ => None,
        }
    }

    pub fn flip(self) -> Self {
        match self {
            Self::Asc => Self::Desc,
            Self::Desc => Self::Asc,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ListMode {
    #[default]
    Pane,
    Frame,
}

impl ListMode {
    pub fn name(self) -> &'static str {
        match self {
            Self::Pane => "pane",
            Self::Frame => "frame",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "pane" => Some(Self::Pane),
            "frame" => Some(Self::Frame),
            _ => None,
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            Self::Pane => Self::Frame,
            Self::Frame => Self::Pane,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListConfig {
    pub sort: ListSort,
    pub direction: SortDirection,
    pub mode: ListMode,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub order: Vec<RefTarget>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VisitsView {
    #[default]
    Recent,
    Most,
    Longest,
}

impl VisitsView {
    pub const ALL: [Self; 3] = [Self::Recent, Self::Most, Self::Longest];

    pub fn name(self) -> &'static str {
        match self {
            Self::Recent => "recent",
            Self::Most => "most",
            Self::Longest => "longest",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Recent => "last-visited",
            Self::Most => "most-visited",
            Self::Longest => "longest-visited",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "recent" | "last-visited" => Some(Self::Recent),
            "most" | "most-visited" => Some(Self::Most),
            "longest" | "long-visited" | "longest-visited" => Some(Self::Longest),
            _ => None,
        }
    }

    pub fn next(self) -> Self {
        let i = Self::ALL.iter().position(|x| *x == self).unwrap_or(0);
        Self::ALL[(i + 1) % Self::ALL.len()]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VisitTally {
    pub target: RefTarget,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member: Option<u64>,
    pub count: u64,
    pub duration_ms: u64,
}

impl Default for VisitTally {
    fn default() -> Self {
        Self {
            target: RefTarget::Pane(0),
            member: None,
            count: 0,
            duration_ms: 0,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VisitsConfig {
    pub view: VisitsView,
    #[serde(default)]
    pub recent: Vec<RefTarget>,
    #[serde(default)]
    pub tallies: Vec<VisitTally>,
}

impl VisitsConfig {
    pub fn tally_mut(&mut self, target: RefTarget) -> &mut VisitTally {
        if let Some(pos) = self.tallies.iter().position(|t| t.target == target) {
            return &mut self.tallies[pos];
        }
        self.tallies.push(VisitTally {
            target,
            member: None,
            count: 0,
            duration_ms: 0,
        });
        self.tallies.last_mut().unwrap()
    }

    pub fn tally(&self, target: RefTarget) -> Option<&VisitTally> {
        self.tallies.iter().find(|t| t.target == target)
    }

    pub fn normalize(&mut self, panes: &HashSet<u64>, frames: &HashMap<u64, &Frame>) {
        let valid = |t: &RefTarget| match t {
            RefTarget::Pane(id) => panes.contains(id),
            RefTarget::Frame(id) => frames.contains_key(id),
        };
        let mut seen = HashSet::new();
        self.recent.retain(|t| valid(t) && seen.insert(*t));
        self.recent.truncate(VISITS_RECENT_LIMIT);
        let mut seen_tally = HashSet::new();
        self.tallies.retain_mut(|tally| {
            if !valid(&tally.target) || !seen_tally.insert(tally.target) {
                return false;
            }
            if let RefTarget::Frame(fid) = tally.target
                && let Some(member) = tally.member
                && !frames.get(&fid).is_some_and(|f| f.contains(member))
            {
                tally.member = None;
            }
            true
        });
        // Ensure every item in `recent` has a tally entry.
        for &target in &self.recent {
            if self.tallies.iter().all(|t| t.target != target) {
                self.tallies.push(VisitTally {
                    target,
                    member: None,
                    count: 1,
                    duration_ms: 0,
                });
            }
        }
    }

    pub fn replace_target(&mut self, from: RefTarget, to: RefTarget) {
        for r in &mut self.recent {
            if *r == from {
                *r = to;
            }
        }
        let mut seen = HashSet::new();
        self.recent.retain(|r| seen.insert(*r));
        if let Some(old_pos) = self.tallies.iter().position(|t| t.target == from) {
            let old = self.tallies.remove(old_pos);
            let dst = self.tally_mut(to);
            dst.count = dst.count.saturating_add(old.count);
            dst.duration_ms = dst.duration_ms.saturating_add(old.duration_ms);
            if dst.member.is_none() {
                dst.member = old.member;
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum LayoutKind {
    Search,
    Tree {
        #[serde(default)]
        active: usize,
        #[serde(default)]
        items: Vec<TreeEntry>,
    },
    Fs,
    List(ListConfig),
    Visits(VisitsConfig),
    Notifications,
    Plugin {
        provider: String,
    },
}

impl LayoutKind {
    pub fn kind_name(&self) -> &str {
        match self {
            Self::Search => "search",
            Self::Tree { .. } => "tree",
            Self::Fs => "fs",
            Self::List(_) => "list",
            Self::Visits(_) => "visits",
            Self::Notifications => "notifications",
            Self::Plugin { provider } => provider,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Layout {
    pub name: String,
    #[serde(flatten)]
    pub kind: LayoutKind,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Layouts {
    pub active: String,
    pub items: Vec<Layout>,
}

impl Default for Layouts {
    fn default() -> Self {
        Self {
            active: "search".into(),
            items: vec![
                Layout {
                    name: "search".into(),
                    kind: LayoutKind::Search,
                },
                Layout {
                    name: "tree".into(),
                    kind: LayoutKind::Tree {
                        active: 0,
                        items: Vec::new(),
                    },
                },
                Layout {
                    name: "fs".into(),
                    kind: LayoutKind::Fs,
                },
                Layout {
                    name: "list".into(),
                    kind: LayoutKind::List(ListConfig::default()),
                },
                Layout {
                    name: "visits".into(),
                    kind: LayoutKind::Visits(VisitsConfig::default()),
                },
                Layout {
                    name: "notices".into(),
                    kind: LayoutKind::Notifications,
                },
            ],
        }
    }
}

impl Layouts {
    pub fn by_name(&self, name: &str) -> Option<&Layout> {
        self.items.iter().find(|l| l.name == name)
    }

    pub fn by_name_mut(&mut self, name: &str) -> Option<&mut Layout> {
        self.items.iter_mut().find(|l| l.name == name)
    }

    pub fn first_of_kind(&self, kind: &str) -> Option<&Layout> {
        self.items.iter().find(|l| l.kind.kind_name() == kind)
    }

    pub fn index_of(&self, name: &str) -> Option<usize> {
        self.items.iter().position(|l| l.name == name)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Edge {
    Top,
    Bottom,
    Left,
    Right,
}

impl Edge {
    pub fn name(self) -> &'static str {
        match self {
            Self::Top => "top",
            Self::Bottom => "bottom",
            Self::Left => "left",
            Self::Right => "right",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "top" => Some(Self::Top),
            "bottom" => Some(Self::Bottom),
            "left" => Some(Self::Left),
            "right" => Some(Self::Right),
            _ => None,
        }
    }

    pub fn is_horizontal(self) -> bool {
        matches!(self, Self::Top | Self::Bottom)
    }

    pub fn default_percent(self) -> u16 {
        match self {
            Self::Top => 50,
            Self::Bottom | Self::Left | Self::Right => 35,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ContainerShows {
    Navigation,
    Layout(String),
    Empty,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Container {
    pub name: String,
    pub edge: Edge,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u16>,
    pub shows: ContainerShows,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub border: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Chrome {
    pub edge: Edge,
    pub inner: Rect,
    pub title: Rect,
    pub line: Option<Rect>,
}

impl Container {
    pub fn border(&self) -> bool {
        self.border.unwrap_or(true)
    }

    pub fn percent(&self) -> u16 {
        if self.edge.is_horizontal() {
            self.height.unwrap_or_else(|| self.edge.default_percent())
        } else {
            self.width.unwrap_or_else(|| self.edge.default_percent())
        }
        .clamp(1, 100)
    }

    pub fn set_percent(&mut self, percent: u16) {
        let percent = percent.clamp(1, 100);
        if self.edge.is_horizontal() {
            self.height = Some(percent);
        } else {
            self.width = Some(percent);
        }
    }

    pub fn resize_axis(&self) -> Axis {
        if self.edge.is_horizontal() {
            Axis::Horizontal
        } else {
            Axis::Vertical
        }
    }

    pub fn area(&self, screen: Rect) -> Rect {
        let pct = self.percent();
        let scale = |size: u16| {
            ((u32::from(size) * u32::from(pct) / 100) as u16)
                .clamp(1, size.max(1))
                .min(size)
        };
        let (w, h) = if self.edge.is_horizontal() {
            (screen.width, scale(screen.height))
        } else {
            (scale(screen.width), screen.height)
        };
        let x = if self.edge == Edge::Right {
            screen.right().saturating_sub(w)
        } else {
            screen.x
        };
        let y = if self.edge == Edge::Bottom {
            screen.bottom().saturating_sub(h)
        } else {
            screen.y
        };
        Rect::new(x, y, w, h)
    }

    pub fn chrome(&self, area: Rect) -> Chrome {
        let border = u16::from(self.border());
        let Rect {
            x,
            y,
            width: w,
            height: h,
        } = area;
        let (line, body) = match self.edge {
            Edge::Top => {
                let n = border.min(h.saturating_sub(1));
                (Rect::new(x, y + h - n, w, n), Rect::new(x, y, w, h - n))
            }
            Edge::Bottom => {
                let n = border.min(h);
                (Rect::new(x, y, w, n), Rect::new(x, y + n, w, h - n))
            }
            Edge::Left => {
                let n = border.min(w);
                (Rect::new(x + w - n, y, n, h), Rect::new(x, y, w - n, h))
            }
            Edge::Right => {
                let n = border.min(w);
                (Rect::new(x, y, n, h), Rect::new(x + n, y, w - n, h))
            }
        };
        let line = (!line.is_empty()).then_some(line);
        let (title, inner) = match line {
            Some(line) if self.edge == Edge::Bottom => (line, body),
            _ => {
                let n = body.height.min(1);
                let title = Rect { height: n, ..body };
                (
                    title,
                    Rect::new(body.x, body.y + n, body.width, body.height - n),
                )
            }
        };
        Chrome {
            edge: self.edge,
            inner,
            title,
            line,
        }
    }

    pub fn grip(&self, at: Rect, p: Position) -> bool {
        at.contains(p)
            && match self.edge {
                Edge::Top => p.y == at.bottom().saturating_sub(1),
                Edge::Bottom => p.y == at.y,
                Edge::Left => p.x == at.right().saturating_sub(1),
                Edge::Right => p.x == at.x,
            }
    }

    pub fn percent_at(&self, area: Rect, p: Position) -> u16 {
        let (cells, size) = match self.edge {
            Edge::Top => ((p.y + 1).saturating_sub(area.y), area.height),
            Edge::Bottom => (area.bottom().saturating_sub(p.y), area.height),
            Edge::Left => ((p.x + 1).saturating_sub(area.x), area.width),
            Edge::Right => (area.right().saturating_sub(p.x), area.width),
        };
        (u32::from(cells) * 100)
            .div_ceil(u32::from(size.max(1)))
            .clamp(1, 100) as u16
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Containers(pub Vec<Container>);

impl Default for Containers {
    fn default() -> Self {
        Self(vec![
            Container {
                name: "top".into(),
                edge: Edge::Top,
                height: Some(50),
                width: None,
                shows: ContainerShows::Navigation,
                border: None,
            },
            Container {
                name: "bottom".into(),
                edge: Edge::Bottom,
                height: Some(35),
                width: None,
                shows: ContainerShows::Layout("visits".into()),
                border: None,
            },
            Container {
                name: "left".into(),
                edge: Edge::Left,
                height: None,
                width: Some(35),
                shows: ContainerShows::Layout("notices".into()),
                border: None,
            },
            Container {
                name: "right".into(),
                edge: Edge::Right,
                height: None,
                width: Some(35),
                shows: ContainerShows::Layout("list".into()),
                border: None,
            },
        ])
    }
}

impl Containers {
    pub fn named(&self, name: &str) -> Option<&Container> {
        self.0.iter().find(|c| c.name == name)
    }

    pub fn named_mut(&mut self, name: &str) -> Option<&mut Container> {
        self.0.iter_mut().find(|c| c.name == name)
    }

    pub fn first_navigation(&self) -> Option<&Container> {
        self.0
            .iter()
            .find(|c| matches!(c.shows, ContainerShows::Navigation))
    }

    pub fn areas<'a>(&'a self, screen: Rect, open: &[String]) -> Vec<(&'a Container, Rect)> {
        open.iter()
            .filter_map(|name| {
                let c = self.named(name)?;
                Some((c, c.area(screen)))
            })
            .collect()
    }
}

/// Ephemeral presence of a connected viewer inside state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NavPresence {
    pub tab: String,
    #[serde(default)]
    pub open: bool,
    #[serde(default)]
    pub fullscreen: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus: Option<RefTarget>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientPresence {
    pub id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<RefTarget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_pane: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overlays: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub navigation: Option<NavPresence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl ClientPresence {
    pub fn raise_overlay(&mut self, name: &str) {
        self.overlays.retain(|n| n != name);
        self.overlays.push(name.into());
    }

    pub fn toggle_overlay(&mut self, name: &str) -> bool {
        if self.overlays.last().map(String::as_str) == Some(name) {
            self.overlays.pop();
            false
        } else {
            self.raise_overlay(name);
            true
        }
    }

    pub fn front_overlay(&self) -> Option<&str> {
        self.overlays.last().map(String::as_str)
    }
}

/// The complete authoritative KDL state of a nui-neon catalog.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    pub version: u64,
    pub panes: Vec<Pane>,
    pub frames: Vec<Frame>,
    pub layouts: Layouts,
    pub containers: Containers,
    #[serde(skip)]
    pub activities: Activities,
    pub clients: Vec<ClientPresence>,
    /// Monotonic high-water marks so deleted IDs are never automatically reused.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub next_pane: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub next_frame: u64,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

impl Default for State {
    fn default() -> Self {
        Self {
            version: STATE_VERSION,
            panes: Vec::new(),
            frames: Vec::new(),
            layouts: Layouts::default(),
            containers: Containers::default(),
            activities: Activities::default(),
            clients: Vec::new(),
            next_pane: 1,
            next_frame: 1,
        }
    }
}

impl State {
    /// Ensure at least one pane exists and bootstrap default tree hierarchy on first start.
    pub fn bootstrap(&mut self, shell: &str, cwd: Option<String>) -> u64 {
        if let Some(first) = self.panes.first() {
            return first.id;
        }
        let id = self.alloc_pane_id();
        self.panes.push(Pane::new(id, shell, cwd));
        // Classic Session -> Workspace -> Window -> Pane as the default `tree` layout.
        if let Some(Layout {
            kind: LayoutKind::Tree { items, active },
            ..
        }) = self.layouts.by_name_mut("tree")
            && items.is_empty()
        {
            let mut window = TreeGroup::new("code", Some("window".into()));
            window.items.push(TreeEntry::Ref(RefTarget::Pane(id)));
            let mut workspace = TreeGroup::new("dev", Some("workspace".into()));
            workspace.items.push(TreeEntry::Group(window));
            let mut session = TreeGroup::new("main", Some("session".into()));
            session.items.push(TreeEntry::Group(workspace));
            items.push(TreeEntry::Group(session));
            *active = 0;
        }
        id
    }

    pub fn alloc_pane_id(&mut self) -> u64 {
        let max_id = self.panes.iter().map(|p| p.id).max().unwrap_or(0);
        let id = self.next_pane.max(max_id + 1).max(1);
        self.next_pane = id + 1;
        id
    }

    pub fn alloc_frame_id(&mut self) -> u64 {
        let max_id = self.frames.iter().map(|f| f.id).max().unwrap_or(0);
        let id = self.next_frame.max(max_id + 1).max(1);
        self.next_frame = id + 1;
        id
    }

    pub fn pane(&self, id: u64) -> Option<&Pane> {
        self.panes.iter().find(|p| p.id == id)
    }

    pub fn pane_mut(&mut self, id: u64) -> Option<&mut Pane> {
        self.panes.iter_mut().find(|p| p.id == id)
    }

    pub fn frame(&self, id: u64) -> Option<&Frame> {
        self.frames.iter().find(|f| f.id == id)
    }

    pub fn frame_mut(&mut self, id: u64) -> Option<&mut Frame> {
        self.frames.iter_mut().find(|f| f.id == id)
    }

    pub fn frame_of_pane(&self, pane_id: u64) -> Option<&Frame> {
        self.frames.iter().find(|f| f.contains(pane_id))
    }

    pub fn client(&self, id: u64) -> Option<&ClientPresence> {
        self.clients.iter().find(|c| c.id == id)
    }

    pub fn client_mut(&mut self, id: u64) -> Option<&mut ClientPresence> {
        self.clients.iter_mut().find(|c| c.id == id)
    }

    /// Resolve a RefTarget to a concrete pane ID (using frame's active pane for frames).
    pub fn resolve_pane(&self, target: RefTarget) -> Option<u64> {
        match target {
            RefTarget::Pane(id) => self.pane(id).map(|p| p.id),
            RefTarget::Frame(fid) => {
                let frame = self.frame(fid)?;
                let active = frame.active_pane();
                self.pane(active).map(|p| p.id)
            }
        }
    }

    /// Canonical frame or pane target for a pane ID (for frame-mode lists & visits).
    pub fn canonical_target(&self, pane_id: u64) -> RefTarget {
        if let Some(frame) = self.frame_of_pane(pane_id) {
            RefTarget::Frame(frame.id)
        } else {
            RefTarget::Pane(pane_id)
        }
    }

    /// Display label for a frame (joining its leaf pane labels).
    pub fn frame_label(&self, frame_id: u64) -> String {
        let Some(frame) = self.frame(frame_id) else {
            return format!("frame-{frame_id}");
        };
        let names: Vec<String> = frame
            .panes()
            .into_iter()
            .filter_map(|pid| self.pane(pid).map(Pane::label))
            .collect();
        if names.is_empty() {
            format!("frame-{frame_id}")
        } else {
            names.join(" + ")
        }
    }

    pub fn target_label(&self, target: RefTarget) -> String {
        match target {
            RefTarget::Pane(id) => self
                .pane(id)
                .map_or_else(|| format!("pane-{id}"), Pane::label),
            RefTarget::Frame(id) => self.frame_label(id),
        }
    }

    /// Resolve an attach target string (pane id, pane name, frame id, or tree group name).
    pub fn find_target(&self, query: &str) -> Option<RefTarget> {
        if let Ok(id) = query.parse::<u64>()
            && self.pane(id).is_some()
        {
            return Some(self.canonical_target(id));
        }
        if let Some(pane) = self.panes.iter().find(|p| p.name.as_deref() == Some(query)) {
            return Some(self.canonical_target(pane.id));
        }
        if let Some(rest) = query.strip_prefix("frame:")
            && let Ok(fid) = rest.parse::<u64>()
            && self.frame(fid).is_some()
        {
            return Some(RefTarget::Frame(fid));
        }
        // Search tree layout group names, descending into the group's active descendant.
        for layout in &self.layouts.items {
            if let LayoutKind::Tree { items, .. } = &layout.kind
                && let Some(target) = find_group_target(items, query)
            {
                return Some(target);
            }
        }
        None
    }

    /// Validate and normalize invariants after external edits, deletions, or plugin hooks.
    pub fn normalize(&mut self) -> Result<(), String> {
        if self.version == 0 {
            self.version = STATE_VERSION;
        }
        if self.version != STATE_VERSION {
            return Err(format!("unsupported state version {}", self.version));
        }
        let mut pane_ids = HashSet::new();
        for pane in &mut self.panes {
            if pane.id == 0 || !pane_ids.insert(pane.id) {
                return Err(format!("invalid or duplicate pane id {}", pane.id));
            }
            if pane.command.trim().is_empty() {
                return Err(format!("pane {} needs a command", pane.id));
            }
            if let Some(pi) = &pane.pi_session {
                pi.validate()
                    .map_err(|e| format!("pane {}: {e}", pane.id))?;
            }
        }
        let max_pane = self.panes.iter().map(|p| p.id).max().unwrap_or(0);
        self.next_pane = self.next_pane.max(max_pane + 1).max(1);

        // Validate and collapse frames whose panes disappeared.
        let mut frame_ids = HashSet::new();
        let mut pane_in_frame = HashSet::new();
        let mut collapsed_frames: Vec<(u64, Option<u64>)> = Vec::new();
        let mut kept_frames = Vec::new();
        for mut frame in std::mem::take(&mut self.frames) {
            if frame.id == 0 || !frame_ids.insert(frame.id) {
                return Err(format!("invalid or duplicate frame id {}", frame.id));
            }
            frame.root.validate(0)?;
            let mut local = HashSet::new();
            let mut dup = false;
            frame.root.visit(&mut |pid| {
                if !local.insert(pid) {
                    dup = true;
                }
            });
            if dup {
                return Err(format!("frame {} contains duplicate pane leaf", frame.id));
            }
            match frame.root.keep(&|pid| pane_ids.contains(&pid)) {
                Some(Tile::Split(split)) => {
                    for pid in split.first.panes().into_iter().chain(split.second.panes()) {
                        if !pane_in_frame.insert(pid) {
                            return Err(format!("pane {pid} appears in multiple frames"));
                        }
                    }
                    let root = Tile::Split(split);
                    if let Some(active) = frame.active
                        && !root.contains(active)
                    {
                        frame.active = Some(root.first_pane());
                    }
                    frame.root = root;
                    kept_frames.push(frame);
                }
                Some(Tile::Leaf(survivor)) => {
                    collapsed_frames.push((frame.id, Some(survivor)));
                }
                None => {
                    collapsed_frames.push((frame.id, None));
                }
            }
        }
        self.frames = kept_frames;
        let max_frame = self.frames.iter().map(|f| f.id).max().unwrap_or(0);
        self.next_frame = self.next_frame.max(max_frame + 1).max(1);

        // Apply collapsed-frame remappings to layouts and clients.
        for (fid, survivor) in collapsed_frames {
            match survivor {
                Some(pid) => {
                    self.replace_ref_everywhere(RefTarget::Frame(fid), RefTarget::Pane(pid))
                }
                None => self.remove_ref_everywhere(RefTarget::Frame(fid)),
            }
        }

        // Normalize layouts.
        if self.layouts.items.is_empty() {
            self.layouts = Layouts::default();
        }
        let mut layout_names = HashSet::new();
        for layout in &self.layouts.items {
            if layout.name.is_empty() || !layout_names.insert(layout.name.clone()) {
                return Err(format!("invalid or duplicate layout name {}", layout.name));
            }
        }
        if !layout_names.contains(&self.layouts.active) {
            self.layouts.active = self.layouts.items[0].name.clone();
        }

        let valid_frames: HashSet<u64> = self.frames.iter().map(|f| f.id).collect();
        let frame_lookup: HashMap<u64, &Frame> = self.frames.iter().map(|f| (f.id, f)).collect();
        for layout in &mut self.layouts.items {
            match &mut layout.kind {
                LayoutKind::Tree { active, items } => {
                    items.retain_mut(|entry| match entry {
                        TreeEntry::Ref(RefTarget::Pane(id)) => pane_ids.contains(id),
                        TreeEntry::Ref(RefTarget::Frame(id)) => valid_frames.contains(id),
                        TreeEntry::Group(group) => {
                            group.normalize(&pane_ids, &valid_frames);
                            true
                        }
                    });
                    if items.is_empty() {
                        *active = 0;
                    } else {
                        *active = (*active).min(items.len() - 1);
                    }
                }
                LayoutKind::List(cfg) => {
                    let mut seen = HashSet::new();
                    cfg.order.retain(|r| {
                        let ok = match r {
                            RefTarget::Pane(id) => pane_ids.contains(id),
                            RefTarget::Frame(id) => valid_frames.contains(id),
                        };
                        ok && seen.insert(*r)
                    });
                }
                LayoutKind::Visits(cfg) => {
                    cfg.normalize(&pane_ids, &frame_lookup);
                }
                _ => {}
            }
        }

        // Validate containers.
        let mut container_names = HashSet::new();
        for container in &self.containers.0 {
            if container.name.is_empty() || !container_names.insert(container.name.clone()) {
                return Err(format!("duplicate container {}", container.name));
            }
            if let Some(h) = container.height
                && !(1..=100).contains(&h)
            {
                return Err(format!(
                    "container {} height must be 1..=100",
                    container.name
                ));
            }
            if let Some(w) = container.width
                && !(1..=100).contains(&w)
            {
                return Err(format!(
                    "container {} width must be 1..=100",
                    container.name
                ));
            }
        }

        // Normalize clients.
        let fallback_pane = self.panes.first().map(|p| p.id);
        let fallback_view = fallback_pane.map(|pid| self.canonical_target(pid));
        for client in &mut self.clients {
            client
                .overlays
                .retain(|name| container_names.contains(name));
            // Resolve view target.
            let view_ok = match client.view {
                Some(RefTarget::Pane(pid)) => {
                    if pane_ids.contains(&pid) {
                        // If pane became part of a frame, keep viewing its frame or pane cleanly.
                        if let Some(frame) = self.frames.iter().find(|f| f.contains(pid)) {
                            client.view = Some(RefTarget::Frame(frame.id));
                            client.active_pane = Some(pid);
                        } else {
                            client.active_pane = Some(pid);
                        }
                        true
                    } else {
                        false
                    }
                }
                Some(RefTarget::Frame(fid)) => {
                    if let Some(frame) = self.frames.iter().find(|f| f.id == fid) {
                        let active = client
                            .active_pane
                            .filter(|pid| frame.contains(*pid))
                            .unwrap_or_else(|| frame.active_pane());
                        client.active_pane = Some(active);
                        true
                    } else {
                        false
                    }
                }
                None => false,
            };
            if !view_ok {
                client.view = fallback_view;
                client.active_pane = fallback_view.and_then(|v| match v {
                    RefTarget::Pane(pid) => Some(pid),
                    RefTarget::Frame(fid) => self
                        .frames
                        .iter()
                        .find(|f| f.id == fid)
                        .map(Frame::active_pane),
                });
            }
            if let Some(nav) = &mut client.navigation {
                if !layout_names.contains(&nav.tab) {
                    nav.tab = self.layouts.active.clone();
                }
                if let Some(focus) = nav.focus {
                    let ok = match focus {
                        RefTarget::Pane(id) => pane_ids.contains(&id),
                        RefTarget::Frame(id) => valid_frames.contains(&id),
                    };
                    if !ok {
                        nav.focus = client.view;
                    }
                }
            }
        }
        Ok(())
    }

    pub fn replace_ref_everywhere(&mut self, from: RefTarget, to: RefTarget) {
        for layout in &mut self.layouts.items {
            match &mut layout.kind {
                LayoutKind::Tree { items, active } => {
                    for entry in items.iter_mut() {
                        match entry {
                            TreeEntry::Ref(r) if *r == from => *r = to,
                            TreeEntry::Group(g) => {
                                g.replace_ref(from, to);
                            }
                            TreeEntry::Ref(_) => {}
                        }
                    }
                    let mut seen = HashSet::new();
                    items.retain(|e| match e {
                        TreeEntry::Ref(r) => seen.insert(*r),
                        TreeEntry::Group(_) => true,
                    });
                    if !items.is_empty() {
                        *active = (*active).min(items.len() - 1);
                    }
                }
                LayoutKind::List(cfg) => {
                    for r in &mut cfg.order {
                        if *r == from {
                            *r = to;
                        }
                    }
                    let mut seen = HashSet::new();
                    cfg.order.retain(|r| seen.insert(*r));
                }
                LayoutKind::Visits(cfg) => cfg.replace_target(from, to),
                _ => {}
            }
        }
        for client in &mut self.clients {
            if client.view == Some(from) {
                client.view = Some(to);
            }
            if let Some(nav) = &mut client.navigation
                && nav.focus == Some(from)
            {
                nav.focus = Some(to);
            }
        }
    }

    pub fn remove_ref_everywhere(&mut self, target: RefTarget) {
        for layout in &mut self.layouts.items {
            match &mut layout.kind {
                LayoutKind::Tree { items, active } => {
                    items.retain_mut(|entry| match entry {
                        TreeEntry::Ref(r) => *r != target,
                        TreeEntry::Group(g) => {
                            g.remove_ref_everywhere(target);
                            true
                        }
                    });
                    if items.is_empty() {
                        *active = 0;
                    } else {
                        *active = (*active).min(items.len() - 1);
                    }
                }
                LayoutKind::List(cfg) => cfg.order.retain(|r| *r != target),
                LayoutKind::Visits(cfg) => {
                    cfg.recent.retain(|r| *r != target);
                    cfg.tallies.retain(|t| t.target != target);
                }
                _ => {}
            }
        }
    }

    /// Create a new pane and append a reference to the first tree layout (if one exists).
    pub fn create_pane(
        &mut self,
        name: Option<String>,
        command: String,
        args: Vec<String>,
        cwd: Option<String>,
        link_tree: bool,
    ) -> u64 {
        let id = self.alloc_pane_id();
        self.panes.push(Pane {
            id,
            name: name.filter(|s| !s.is_empty()),
            command,
            args,
            cwd,
            status: Status::Running,
            ..Pane::default()
        });
        if link_tree {
            for layout in &mut self.layouts.items {
                if let LayoutKind::Tree { items, active } = &mut layout.kind {
                    if let Some(TreeEntry::Group(group)) = items.get_mut(*active) {
                        group.append_ref_deep(RefTarget::Pane(id));
                    } else if let Some(TreeEntry::Group(group)) =
                        items.iter_mut().find(|e| matches!(e, TreeEntry::Group(_)))
                    {
                        group.append_ref_deep(RefTarget::Pane(id));
                    } else {
                        items.push(TreeEntry::Ref(RefTarget::Pane(id)));
                        *active = items.len() - 1;
                    }
                    break;
                }
            }
        }
        id
    }

    /// Clone a pane: fresh process with original command, args, cwd, and no saved Pi session badge.
    pub fn clone_pane(&mut self, source_id: u64) -> Option<u64> {
        let src = self.pane(source_id)?.clone();
        let id = self.alloc_pane_id();
        self.panes.push(Pane {
            id,
            name: src.name,
            command: src.command,
            args: src.args,
            cwd: src.cwd,
            status: Status::Running,
            exit: None,
            pid: None,
            program: None,
            title: None,
            pi_session: None,
        });
        Some(id)
    }

    /// Remove a pane completely from state, collapsing frames and clearing all layout references.
    pub fn remove_pane(&mut self, pane_id: u64) -> bool {
        let before = self.panes.len();
        self.panes.retain(|p| p.id != pane_id);
        if self.panes.len() == before {
            return false;
        }
        self.remove_ref_everywhere(RefTarget::Pane(pane_id));
        let _ = self.normalize();
        true
    }

    pub fn stop_pane(&mut self, pane_id: u64) -> bool {
        let Some(pane) = self.pane_mut(pane_id) else {
            return false;
        };
        pane.status = Status::Stopped;
        pane.pid = None;
        true
    }

    pub fn restart_pane(&mut self, pane_id: u64) -> bool {
        let Some(pane) = self.pane_mut(pane_id) else {
            return false;
        };
        if pane.status == Status::Running {
            return false;
        }
        pane.status = Status::Running;
        pane.exit = None;
        pane.pid = None;
        true
    }

    pub fn rename_pane(&mut self, pane_id: u64, name: &str) -> Result<(), String> {
        let pane = self
            .pane_mut(pane_id)
            .ok_or_else(|| format!("pane {pane_id} not found"))?;
        let trimmed = name.trim();
        pane.name = (!trimmed.is_empty()).then(|| trimmed.to_string());
        Ok(())
    }

    /// Split `pane_id` along `axis`, creating a new pane in the same cwd and placing both in a Frame.
    /// Returns `(frame_id, new_pane_id)`.
    pub fn split_pane(
        &mut self,
        pane_id: u64,
        axis: Axis,
        shell: &str,
    ) -> Result<(u64, u64), String> {
        let cwd = self.pane(pane_id).ok_or("pane is gone")?.cwd.clone();
        let new_id = self.alloc_pane_id();
        self.panes.push(Pane::new(new_id, shell, cwd));
        if let Some(frame) = self.frames.iter_mut().find(|f| f.contains(pane_id)) {
            let fid = frame.id;
            frame.root.insert(pane_id, new_id, axis);
            frame.active = Some(new_id);
            Ok((fid, new_id))
        } else {
            let fid = self.alloc_frame_id();
            self.frames.push(Frame {
                id: fid,
                layout: None,
                active: Some(new_id),
                root: Tile::Split(Box::new(Split::new(axis, pane_id, new_id))),
            });
            self.replace_ref_everywhere(RefTarget::Pane(pane_id), RefTarget::Frame(fid));
            Ok((fid, new_id))
        }
    }

    /// Detach `pane_id` from its split frame, keeping its running process intact.
    pub fn detach_split(&mut self, pane_id: u64) -> Result<bool, String> {
        let Some(pos) = self.frames.iter().position(|f| f.contains(pane_id)) else {
            return Ok(false);
        };
        let fid = self.frames[pos].id;
        let old_root = self.frames[pos].root.clone();
        match old_root.keep(&|pid| pid != pane_id) {
            Some(Tile::Split(split)) => {
                let root = Tile::Split(split);
                self.frames[pos].root = root;
                if self.frames[pos].active == Some(pane_id) {
                    self.frames[pos].active = Some(self.frames[pos].root.first_pane());
                }
                self.insert_after_in_trees(RefTarget::Frame(fid), RefTarget::Pane(pane_id));
            }
            Some(Tile::Leaf(survivor)) => {
                self.frames.remove(pos);
                self.replace_ref_everywhere(RefTarget::Frame(fid), RefTarget::Pane(survivor));
                self.insert_after_in_trees(RefTarget::Pane(survivor), RefTarget::Pane(pane_id));
            }
            None => {
                self.frames.remove(pos);
                self.remove_ref_everywhere(RefTarget::Frame(fid));
            }
        }
        Ok(true)
    }

    /// Merge `source_pane` into `target` as a vertical (left/right) split without restarting processes.
    pub fn merge_pane(
        &mut self,
        source_pane: u64,
        target: RefTarget,
    ) -> Result<(u64, u64), String> {
        if self.pane(source_pane).is_none() {
            return Err("source pane is gone".into());
        }
        let target_pane = self.resolve_pane(target).ok_or("target pane is gone")?;
        if source_pane == target_pane {
            return Err("choose another pane as the split target".into());
        }
        if let Some(f) = self.frame_of_pane(source_pane)
            && f.contains(target_pane)
        {
            return Err("panes are already in the same split frame".into());
        }
        // Detach source from any existing frame without dropping its process.
        let _ = self.detach_split(source_pane)?;
        // Remove standalone source refs from layouts so it now lives inside the merged frame.
        self.remove_ref_everywhere(RefTarget::Pane(source_pane));
        let fid = if let Some(frame) = self.frames.iter_mut().find(|f| f.contains(target_pane)) {
            let fid = frame.id;
            frame.root.insert(target_pane, source_pane, Axis::Vertical);
            frame.active = Some(source_pane);
            fid
        } else {
            let fid = self.alloc_frame_id();
            self.frames.push(Frame {
                id: fid,
                layout: None,
                active: Some(source_pane),
                root: Tile::Split(Box::new(Split::new(
                    Axis::Vertical,
                    target_pane,
                    source_pane,
                ))),
            });
            self.replace_ref_everywhere(RefTarget::Pane(target_pane), RefTarget::Frame(fid));
            fid
        };
        Ok((fid, source_pane))
    }

    pub fn resize_split(&mut self, key: Divider, share: u16) -> bool {
        if !(1..SPLIT_WHOLE).contains(&share) {
            return false;
        }
        self.frame_mut(key.frame)
            .is_some_and(|frame| frame.root.resize(key, share))
    }

    fn insert_after_in_trees(&mut self, anchor: RefTarget, new_ref: RefTarget) {
        for layout in &mut self.layouts.items {
            if let LayoutKind::Tree { items, .. } = &mut layout.kind {
                for i in 0..items.len() {
                    match &mut items[i] {
                        TreeEntry::Ref(r) if *r == anchor => {
                            items.insert(i + 1, TreeEntry::Ref(new_ref));
                            break;
                        }
                        TreeEntry::Group(g) => {
                            if g.insert_after_ref(anchor, new_ref) {
                                break;
                            }
                        }
                        TreeEntry::Ref(_) => {}
                    }
                }
            }
        }
    }

    /// Collect the first tree group path for every pane or frame (used by Search and List `tree` sort).
    pub fn tree_paths(&self) -> HashMap<RefTarget, Vec<String>> {
        let mut map = HashMap::new();
        for layout in &self.layouts.items {
            if let LayoutKind::Tree { items, .. } = &layout.kind {
                let mut pairs = Vec::new();
                let mut prefix = Vec::new();
                for entry in items {
                    match entry {
                        TreeEntry::Ref(t) => pairs.push((Vec::new(), *t)),
                        TreeEntry::Group(g) => g.collect_paths(&mut prefix, &mut pairs),
                    }
                }
                for (path, target) in pairs {
                    map.entry(target).or_insert_with(|| path.clone());
                    if let RefTarget::Frame(fid) = target
                        && let Some(frame) = self.frame(fid)
                    {
                        for pid in frame.panes() {
                            map.entry(RefTarget::Pane(pid))
                                .or_insert_with(|| path.clone());
                        }
                    }
                }
            }
        }
        map
    }
}

fn find_group_target(items: &[TreeEntry], name: &str) -> Option<RefTarget> {
    for entry in items {
        if let TreeEntry::Group(group) = entry {
            if group.name == name {
                return active_descendant(group);
            }
            if let Some(found) = find_group_target(&group.items, name) {
                return Some(found);
            }
        }
    }
    None
}

pub fn active_descendant(group: &TreeGroup) -> Option<RefTarget> {
    if let Some(entry) = group.items.get(group.active) {
        match entry {
            TreeEntry::Ref(t) => return Some(*t),
            TreeEntry::Group(child) => {
                if let Some(t) = active_descendant(child) {
                    return Some(t);
                }
            }
        }
    }
    for entry in &group.items {
        match entry {
            TreeEntry::Ref(t) => return Some(*t),
            TreeEntry::Group(child) => {
                if let Some(t) = active_descendant(child) {
                    return Some(t);
                }
            }
        }
    }
    None
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn sample() -> State {
        let mut s = State::default();
        let p1 = s.bootstrap("/bin/sh", Some("/home/me/app".into()));
        s.pane_mut(p1).unwrap().name = Some("editor".into());
        let p2 = s.create_pane(
            Some("server".into()),
            "/bin/sh".into(),
            Vec::new(),
            Some("/home/me/app/api".into()),
            true,
        );
        let p3 = s.create_pane(
            Some("logs".into()),
            "/bin/sh".into(),
            Vec::new(),
            Some("/home/me/dotfiles".into()),
            true,
        );
        assert_eq!((p1, p2, p3), (1, 2, 3));
        s.normalize().unwrap();
        s
    }

    #[test]
    fn split_merge_detach_and_delete_preserve_invariants() {
        let mut s = sample();
        let (fid, p4) = s.split_pane(1, Axis::Vertical, "/bin/sh").unwrap();
        assert_eq!((fid, p4), (1, 4));
        assert_eq!(s.frame(1).unwrap().panes(), [1, 4]);
        // Merging pane 2 into frame 1 adds it without restarting processes.
        let (fid2, _) = s.merge_pane(2, RefTarget::Frame(1)).unwrap();
        assert_eq!(fid2, 1);
        assert_eq!(s.frame(1).unwrap().panes().len(), 3);
        // Detaching pane 4 keeps frame 1 with [1, 2].
        assert!(s.detach_split(4).unwrap());
        assert_eq!(s.frame(1).unwrap().panes(), [1, 2]);
        // Removing pane 2 collapses frame 1 back into standalone pane 1.
        assert!(s.remove_pane(2));
        assert!(s.frames.is_empty());
        // Deleted pane ID 2 is never reused.
        let p5 = s.create_pane(None, "/bin/sh".into(), Vec::new(), None, false);
        assert_eq!(p5, 5);
    }

    #[test]
    fn container_stores_height_and_width_separately() {
        let mut c = Containers::default();
        let top = c.named_mut("top").unwrap();
        top.set_percent(70);
        assert_eq!(top.height, Some(70));
        assert_eq!(top.width, None);
        // Moving to left falls back to default width 35 while keeping height 70.
        top.edge = Edge::Left;
        assert_eq!(top.percent(), 35);
        top.set_percent(42);
        assert_eq!((top.height, top.width), (Some(70), Some(42)));
    }
}
