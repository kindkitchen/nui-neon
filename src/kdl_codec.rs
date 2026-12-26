//! Authoritative KDL state codec (`state version=1 { ... }`).

use std::collections::HashSet;

use kdl::{KdlDocument, KdlEntry, KdlNode, KdlValue};

use crate::{
    activity::Activities,
    agent::PiSession,
    state::{
        Axis, ClientPresence, Container, ContainerShows, Containers, Edge, Frame, Layout,
        LayoutKind, Layouts, ListConfig, ListMode, ListSort, NavPresence, Pane, RefTarget,
        SPLIT_DEFAULT_SHARE, STATE_VERSION, SortDirection, Split, State, Status, Tile, TreeEntry,
        TreeGroup, VisitTally, VisitsConfig, VisitsView,
    },
};

/// Ergonomic KDL node builder.
pub struct Node(pub KdlNode);

pub fn node(name: &str) -> Node {
    Node(KdlNode::new(name))
}

impl Node {
    pub fn arg(mut self, value: impl Into<KdlValue>) -> Self {
        self.0.push(KdlEntry::new(value));
        self
    }

    pub fn prop(mut self, name: &str, value: impl Into<KdlValue>) -> Self {
        self.0.push(KdlEntry::new_prop(name, value));
        self
    }

    pub fn option(self, name: &str, value: Option<impl Into<KdlValue>>) -> Self {
        match value {
            Some(v) => self.prop(name, v),
            None => self,
        }
    }

    pub fn child(mut self, child: KdlNode) -> Self {
        self.0
            .children_mut()
            .get_or_insert_with(KdlDocument::new)
            .nodes_mut()
            .push(child);
        self
    }
}

pub fn children(n: &KdlNode) -> &[KdlNode] {
    n.children().map_or(&[], KdlDocument::nodes)
}

pub fn arg(n: &KdlNode) -> Result<&str, String> {
    n.get(0)
        .and_then(KdlValue::as_string)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("{} needs a string argument", n.name().value()))
}

pub fn positive(value: Option<&KdlValue>, name: &str) -> Result<u64, String> {
    value
        .and_then(KdlValue::as_integer)
        .and_then(|n| u64::try_from(n).ok())
        .filter(|&n| n > 0)
        .ok_or_else(|| format!("{name} must be a positive integer"))
}

pub fn optional_string<'a>(
    value: Option<&'a KdlValue>,
    name: &str,
) -> Result<Option<&'a str>, String> {
    value
        .map(|v| {
            v.as_string()
                .ok_or_else(|| format!("{name} must be a string"))
        })
        .transpose()
}

pub fn check(
    n: &KdlNode,
    expected: &str,
    props: &[&str],
    allowed_children: &[&str],
    arity: usize,
) -> Result<(), String> {
    if n.name().value() != expected {
        return Err(format!("expected {expected}, got {}", n.name().value()));
    }
    let mut seen_props = HashSet::new();
    let mut args = 0usize;
    for entry in n.entries() {
        match entry.name() {
            Some(prop) => {
                let key = prop.value();
                if !props.contains(&key) {
                    return Err(format!("{expected}: unknown property {key}"));
                }
                if !seen_props.insert(key) {
                    return Err(format!("{expected}: duplicate property {key}"));
                }
            }
            None => args += 1,
        }
    }
    if args != arity {
        return Err(format!(
            "{expected}: expected {arity} argument(s), got {args}"
        ));
    }
    for child in children(n) {
        let cname = child.name().value();
        if !allowed_children.contains(&cname) {
            return Err(format!("{expected}: unknown child node {cname}"));
        }
    }
    Ok(())
}

/// Encode full authoritative `State` into formatted KDL text.
pub fn encode(state: &State) -> String {
    let mut root = node("state").prop("version", state.version as i128);
    let max_pane = state.panes.iter().map(|p| p.id).max().unwrap_or(0);
    if state.next_pane > max_pane + 1 {
        root = root.prop("next-pane", state.next_pane as i128);
    }
    let max_frame = state.frames.iter().map(|f| f.id).max().unwrap_or(0);
    if state.next_frame > max_frame + 1 {
        root = root.prop("next-frame", state.next_frame as i128);
    }

    // panes
    let mut panes_node = node("panes");
    for pane in &state.panes {
        panes_node = panes_node.child(encode_pane(pane));
    }
    root = root.child(panes_node.0);

    // frames
    if !state.frames.is_empty() {
        let mut frames_node = node("frames");
        for frame in &state.frames {
            frames_node = frames_node.child(encode_frame(frame));
        }
        root = root.child(frames_node.0);
    }

    // layouts
    root = root.child(encode_layouts(&state.layouts));

    // containers
    root = root.child(encode_containers(&state.containers));

    // activities
    root = root.child(state.activities.encode());

    // clients (ephemeral presence)
    if !state.clients.is_empty() {
        let mut clients_node = node("clients");
        for client in &state.clients {
            clients_node = clients_node.child(encode_client(client));
        }
        root = root.child(clients_node.0);
    }

    let mut doc = KdlDocument::new();
    doc.nodes_mut().push(root.0);
    doc.autoformat();
    doc.to_string()
}

fn encode_pane(p: &Pane) -> KdlNode {
    let mut n = node("pane")
        .arg(p.id as i128)
        .option("name", p.name.as_deref())
        .prop("command", p.command.as_str())
        .option("cwd", p.cwd.as_deref())
        .option(
            "status",
            (p.status != Status::Running).then(|| p.status.name()),
        )
        .option("exit", p.exit.map(i128::from))
        .option("pid", p.pid.map(i128::from))
        .option("program", p.program.as_deref())
        .option("title", p.title.as_deref());
    if let Some(pi) = &p.pi_session {
        n = n
            .prop("pi-session", pi.id.as_str())
            .prop("pi-command", pi.command.as_str());
    }
    if !p.args.is_empty() {
        let mut args_node = node("args");
        for a in &p.args {
            args_node = args_node.arg(a.as_str());
        }
        n = n.child(args_node.0);
    }
    n.0
}

fn encode_frame(f: &Frame) -> KdlNode {
    let mut n = node("frame")
        .arg(f.id as i128)
        .option("layout", f.layout.as_deref())
        .option("active", f.active.map(i128::from));
    n = n.child(encode_tile(&f.root));
    n.0
}

fn encode_tile(tile: &Tile) -> KdlNode {
    match tile {
        Tile::Leaf(id) => node("leaf").arg(*id as i128).0,
        Tile::Split(split) => {
            node("split")
                .arg(split.axis.name())
                .option(
                    "share",
                    (split.share != SPLIT_DEFAULT_SHARE).then_some(i128::from(split.share)),
                )
                .child(encode_tile(&split.first))
                .child(encode_tile(&split.second))
                .0
        }
    }
}

fn encode_ref(target: RefTarget) -> KdlNode {
    match target {
        RefTarget::Pane(id) => node("ref").prop("pane", id as i128).0,
        RefTarget::Frame(id) => node("ref").prop("frame", id as i128).0,
    }
}

fn encode_tree_entry(entry: &TreeEntry) -> KdlNode {
    match entry {
        TreeEntry::Ref(target) => encode_ref(*target),
        TreeEntry::Group(group) => {
            let mut n = node("group")
                .arg(group.name.as_str())
                .option("role", group.role.as_deref())
                .prop("active", group.active as i128 + 1);
            for item in &group.items {
                n = n.child(encode_tree_entry(item));
            }
            n.0
        }
    }
}

fn encode_layouts(layouts: &Layouts) -> KdlNode {
    let mut root = node("layouts").prop("active", layouts.active.as_str());
    for layout in &layouts.items {
        let mut n = node("layout")
            .arg(layout.name.as_str())
            .prop("kind", layout.kind.kind_name());
        match &layout.kind {
            LayoutKind::Search
            | LayoutKind::Fs
            | LayoutKind::Notifications
            | LayoutKind::Plugin { .. } => {}
            LayoutKind::Tree { active, items } => {
                if *active > 0 {
                    n = n.prop("active", *active as i128 + 1);
                }
                for item in items {
                    n = n.child(encode_tree_entry(item));
                }
            }
            LayoutKind::List(cfg) => {
                n = n
                    .prop("sort", cfg.sort.name())
                    .prop("direction", cfg.direction.name())
                    .prop("mode", cfg.mode.name());
                if !cfg.order.is_empty() {
                    let mut order = node("order");
                    for r in &cfg.order {
                        order = order.child(encode_ref(*r));
                    }
                    n = n.child(order.0);
                }
            }
            LayoutKind::Visits(cfg) => {
                n = n.prop("view", cfg.view.name());
                if !cfg.recent.is_empty() {
                    let mut recent = node("recent");
                    for r in &cfg.recent {
                        recent = recent.child(encode_ref(*r));
                    }
                    n = n.child(recent.0);
                }
                for tally in &cfg.tallies {
                    if tally.count == 0 && tally.duration_ms == 0 && tally.member.is_none() {
                        continue;
                    }
                    let mut t = match tally.target {
                        RefTarget::Pane(id) => node("tally").prop("pane", id as i128),
                        RefTarget::Frame(id) => node("tally").prop("frame", id as i128),
                    };
                    t = t
                        .option("member", tally.member.map(i128::from))
                        .option("count", (tally.count != 1).then_some(tally.count as i128))
                        .option(
                            "duration-ms",
                            (tally.duration_ms > 0).then_some(tally.duration_ms as i128),
                        );
                    n = n.child(t.0);
                }
            }
        }
        root = root.child(n.0);
    }
    root.0
}

fn encode_containers(containers: &Containers) -> KdlNode {
    let mut root = node("containers");
    for c in &containers.0 {
        let mut n = node("container")
            .arg(c.name.as_str())
            .prop("edge", c.edge.name());
        if c.edge.is_horizontal() {
            n = n.prop("height", i128::from(c.percent()));
            if let Some(w) = c.width {
                n = n.prop("width", i128::from(w));
            }
        } else {
            n = n.prop("width", i128::from(c.percent()));
            if let Some(h) = c.height {
                n = n.prop("height", i128::from(h));
            }
        }
        if let Some(border) = c.border {
            n = n.prop("border", border);
        }
        let shows = match &c.shows {
            ContainerShows::Navigation => "navigation",
            ContainerShows::Empty => "empty",
            ContainerShows::Layout(name) => name.as_str(),
        };
        n = n.prop("shows", shows);
        root = root.child(n.0);
    }
    root.0
}

fn encode_client(c: &ClientPresence) -> KdlNode {
    let mut n = node("client")
        .arg(c.id as i128)
        .option("profile", c.profile.as_deref());
    match c.view {
        Some(RefTarget::Pane(id)) => {
            n = n.prop("view-pane", id as i128);
        }
        Some(RefTarget::Frame(id)) => {
            n = n.prop("view-frame", id as i128);
            if let Some(active) = c.active_pane {
                n = n.prop("active-pane", active as i128);
            }
        }
        None => {}
    }
    if !c.overlays.is_empty() {
        let mut ov = node("overlays");
        for name in &c.overlays {
            ov = ov.arg(name.as_str());
        }
        n = n.child(ov.0);
    }
    if let Some(nav) = &c.navigation {
        let mut nav_node = node("navigation")
            .prop("tab", nav.tab.as_str())
            .option("open", nav.open.then_some(true))
            .option("fullscreen", nav.fullscreen.then_some(true));
        match nav.focus {
            Some(RefTarget::Pane(id)) => nav_node = nav_node.prop("focus-pane", id as i128),
            Some(RefTarget::Frame(id)) => nav_node = nav_node.prop("focus-frame", id as i128),
            None => {}
        }
        n = n.child(nav_node.0);
    }
    if let Some(msg) = &c.message {
        n = n.child(node("message").arg(msg.as_str()).0);
    }
    n.0
}

/// Decode KDL text into validated, normalized `State`.
pub fn decode(text: &str) -> Result<State, String> {
    let doc: KdlDocument = text.parse().map_err(|e| format!("state: {e}"))?;
    let nodes = doc.nodes();
    if nodes.len() != 1 || nodes[0].name().value() != "state" {
        return Err("state file must contain a single top-level `state` node".into());
    }
    let root = &nodes[0];
    check(
        root,
        "state",
        &["version", "next-pane", "next-frame"],
        &[
            "panes",
            "frames",
            "layouts",
            "containers",
            "activities",
            "clients",
        ],
        0,
    )?;
    let version = root
        .get("version")
        .map(|v| positive(Some(v), "version"))
        .transpose()?
        .unwrap_or(STATE_VERSION);
    if version != STATE_VERSION {
        return Err(format!("unsupported state version {version}"));
    }
    let next_pane = root
        .get("next-pane")
        .map(|v| positive(Some(v), "next-pane"))
        .transpose()?
        .unwrap_or(1);
    let next_frame = root
        .get("next-frame")
        .map(|v| positive(Some(v), "next-frame"))
        .transpose()?
        .unwrap_or(1);

    let mut state = State {
        version,
        next_pane,
        next_frame,
        ..State::default()
    };
    let mut seen_blocks = HashSet::new();
    for block in children(root) {
        let name = block.name().value();
        if !seen_blocks.insert(name) {
            return Err(format!("duplicate {name} block in state"));
        }
        match name {
            "panes" => state.panes = decode_panes(block)?,
            "frames" => state.frames = decode_frames(block)?,
            "layouts" => state.layouts = decode_layouts(block)?,
            "containers" => state.containers = decode_containers(block)?,
            "activities" => state.activities = Activities::decode(block)?,
            "clients" => state.clients = decode_clients(block)?,
            _ => unreachable!(),
        }
    }
    state.normalize()?;
    Ok(state)
}

fn decode_panes(n: &KdlNode) -> Result<Vec<Pane>, String> {
    check(n, "panes", &[], &["pane"], 0)?;
    let mut panes = Vec::new();
    for p in children(n) {
        check(
            p,
            "pane",
            &[
                "name",
                "command",
                "cwd",
                "status",
                "exit",
                "pid",
                "program",
                "title",
                "pi-session",
                "pi-command",
            ],
            &["args"],
            1,
        )?;
        let id = positive(p.get(0), "pane id")?;
        let command = optional_string(p.get("command"), "command")?
            .ok_or_else(|| format!("pane {id}: missing command"))?
            .to_string();
        let name = optional_string(p.get("name"), "name")?.map(str::to_string);
        let cwd = optional_string(p.get("cwd"), "cwd")?.map(str::to_string);
        let status = match optional_string(p.get("status"), "status")? {
            None => Status::Running,
            Some(s) => Status::parse(s).ok_or_else(|| format!("pane {id}: unknown status {s}"))?,
        };
        let exit = p
            .get("exit")
            .map(|v| {
                v.as_integer()
                    .and_then(|x| i32::try_from(x).ok())
                    .ok_or_else(|| format!("pane {id}: invalid exit code"))
            })
            .transpose()?;
        let pid = p
            .get("pid")
            .map(|v| {
                v.as_integer()
                    .and_then(|x| u32::try_from(x).ok())
                    .filter(|&x| x > 0)
                    .ok_or_else(|| format!("pane {id}: invalid pid"))
            })
            .transpose()?;
        let program = optional_string(p.get("program"), "program")?.map(str::to_string);
        let title = optional_string(p.get("title"), "title")?.map(str::to_string);
        let pi_id = optional_string(p.get("pi-session"), "pi-session")?;
        let pi_cmd = optional_string(p.get("pi-command"), "pi-command")?;
        let pi_session = match (pi_id, pi_cmd) {
            (Some(sid), Some(cmd)) => {
                let pi = PiSession {
                    command: cmd.to_string(),
                    id: sid.to_string(),
                };
                pi.validate().map_err(|e| format!("pane {id}: {e}"))?;
                Some(pi)
            }
            (Some(sid), None) => {
                let pi = PiSession {
                    command: "pi".into(),
                    id: sid.to_string(),
                };
                pi.validate().map_err(|e| format!("pane {id}: {e}"))?;
                Some(pi)
            }
            (None, Some(_)) => {
                return Err(format!("pane {id}: pi-command requires pi-session"));
            }
            (None, None) => None,
        };
        let mut args = Vec::new();
        let arg_nodes = children(p);
        if arg_nodes.len() > 1 {
            return Err(format!("pane {id}: duplicate args node"));
        }
        if let Some(an) = arg_nodes.first() {
            let count = an.entries().iter().filter(|e| e.name().is_none()).count();
            check(an, "args", &[], &[], count)?;
            for entry in an.entries() {
                let s = entry
                    .value()
                    .as_string()
                    .ok_or_else(|| format!("pane {id}: args must be strings"))?;
                args.push(s.to_string());
            }
        }
        panes.push(Pane {
            id,
            name,
            command,
            args,
            cwd,
            status,
            exit,
            pid,
            program,
            title,
            pi_session,
        });
    }
    Ok(panes)
}

fn decode_frames(n: &KdlNode) -> Result<Vec<Frame>, String> {
    check(n, "frames", &[], &["frame"], 0)?;
    let mut frames = Vec::new();
    for f in children(n) {
        check(f, "frame", &["layout", "active"], &["split", "leaf"], 1)?;
        let id = positive(f.get(0), "frame id")?;
        let layout = optional_string(f.get("layout"), "layout")?.map(str::to_string);
        let active = f
            .get("active")
            .map(|v| positive(Some(v), "active"))
            .transpose()?;
        let tiles = children(f);
        if tiles.len() != 1 {
            return Err(format!(
                "frame {id}: must contain exactly one root split or leaf"
            ));
        }
        let root = decode_tile(&tiles[0])?;
        frames.push(Frame {
            id,
            layout,
            active,
            root,
        });
    }
    Ok(frames)
}

fn decode_tile(n: &KdlNode) -> Result<Tile, String> {
    match n.name().value() {
        "leaf" => {
            check(n, "leaf", &[], &[], 1)?;
            Ok(Tile::Leaf(positive(n.get(0), "leaf pane id")?))
        }
        "split" => {
            check(n, "split", &["share"], &["split", "leaf"], 1)?;
            let axis_str = arg(n)?;
            let axis =
                Axis::parse(axis_str).ok_or_else(|| format!("unknown split axis {axis_str}"))?;
            let share = n
                .get("share")
                .map(|v| {
                    v.as_integer()
                        .and_then(|x| u16::try_from(x).ok())
                        .filter(|x| (1..1000).contains(x))
                        .ok_or_else(|| "split share must be 1..=999".to_string())
                })
                .transpose()?
                .unwrap_or(SPLIT_DEFAULT_SHARE);
            let kids = children(n);
            if kids.len() != 2 {
                return Err("split must have exactly two children".into());
            }
            Ok(Tile::Split(Box::new(Split {
                axis,
                share,
                first: decode_tile(&kids[0])?,
                second: decode_tile(&kids[1])?,
            })))
        }
        other => Err(format!("expected split or leaf, got {other}")),
    }
}

fn decode_ref(n: &KdlNode) -> Result<RefTarget, String> {
    check(n, "ref", &["pane", "frame"], &[], 0)?;
    match (n.get("pane"), n.get("frame")) {
        (Some(v), None) => Ok(RefTarget::Pane(positive(Some(v), "ref pane")?)),
        (None, Some(v)) => Ok(RefTarget::Frame(positive(Some(v), "ref frame")?)),
        _ => Err("ref needs exactly one of pane=<id> or frame=<id>".into()),
    }
}

fn decode_tree_entry(n: &KdlNode) -> Result<TreeEntry, String> {
    match n.name().value() {
        "ref" => Ok(TreeEntry::Ref(decode_ref(n)?)),
        "group" => {
            check(n, "group", &["role", "active"], &["group", "ref"], 1)?;
            let name = arg(n)?.to_string();
            let role = optional_string(n.get("role"), "role")?.map(str::to_string);
            let active = n
                .get("active")
                .map(|v| positive(Some(v), "active").map(|x| x as usize - 1))
                .transpose()?
                .unwrap_or(0);
            let mut items = Vec::new();
            for c in children(n) {
                items.push(decode_tree_entry(c)?);
            }
            Ok(TreeEntry::Group(TreeGroup {
                name,
                role,
                active,
                items,
            }))
        }
        other => Err(format!("tree layout: unexpected child {other}")),
    }
}

fn decode_layouts(n: &KdlNode) -> Result<Layouts, String> {
    check(n, "layouts", &["active"], &["layout"], 0)?;
    let active = optional_string(n.get("active"), "layouts active")?
        .unwrap_or("search")
        .to_string();
    let mut items = Vec::new();
    for l in children(n) {
        let name = arg(l)?.to_string();
        let kind_str = optional_string(l.get("kind"), "layout kind")?
            .ok_or_else(|| format!("layout {name}: missing kind"))?;
        let kind = match kind_str {
            "search" => {
                check(l, "layout", &["kind"], &[], 1)?;
                LayoutKind::Search
            }
            "fs" => {
                check(l, "layout", &["kind"], &[], 1)?;
                LayoutKind::Fs
            }
            "notifications" => {
                check(l, "layout", &["kind"], &[], 1)?;
                LayoutKind::Notifications
            }
            "tree" => {
                check(l, "layout", &["kind", "active"], &["group", "ref"], 1)?;
                let active_idx = l
                    .get("active")
                    .map(|v| positive(Some(v), "active").map(|x| x as usize - 1))
                    .transpose()?
                    .unwrap_or(0);
                let mut entries = Vec::new();
                for c in children(l) {
                    entries.push(decode_tree_entry(c)?);
                }
                LayoutKind::Tree {
                    active: active_idx,
                    items: entries,
                }
            }
            "list" | "ls-all" => {
                check(
                    l,
                    "layout",
                    &["kind", "sort", "direction", "mode"],
                    &["order"],
                    1,
                )?;
                let sort = match optional_string(l.get("sort"), "list sort")? {
                    None => ListSort::default(),
                    Some(s) => ListSort::parse(s)
                        .ok_or_else(|| format!("layout {name}: unknown sort {s}"))?,
                };
                let direction = match optional_string(l.get("direction"), "list direction")? {
                    None => SortDirection::default(),
                    Some(s) => SortDirection::parse(s)
                        .ok_or_else(|| format!("layout {name}: unknown direction {s}"))?,
                };
                let mode = match optional_string(l.get("mode"), "list mode")? {
                    None => ListMode::default(),
                    Some(s) => ListMode::parse(s)
                        .ok_or_else(|| format!("layout {name}: unknown mode {s}"))?,
                };
                let mut order = Vec::new();
                for child in children(l) {
                    check(child, "order", &[], &["ref"], 0)?;
                    for r in children(child) {
                        order.push(decode_ref(r)?);
                    }
                }
                LayoutKind::List(ListConfig {
                    sort,
                    direction,
                    mode,
                    order,
                })
            }
            "visits" => {
                check(l, "layout", &["kind", "view"], &["recent", "tally"], 1)?;
                let view = match optional_string(l.get("view"), "visits view")? {
                    None => VisitsView::default(),
                    Some(s) => VisitsView::parse(s)
                        .ok_or_else(|| format!("layout {name}: unknown view {s}"))?,
                };
                let mut recent = Vec::new();
                let mut tallies = Vec::new();
                for child in children(l) {
                    match child.name().value() {
                        "recent" => {
                            check(child, "recent", &[], &["ref"], 0)?;
                            for r in children(child) {
                                recent.push(decode_ref(r)?);
                            }
                        }
                        "tally" => {
                            check(
                                child,
                                "tally",
                                &["pane", "frame", "member", "count", "duration-ms"],
                                &[],
                                0,
                            )?;
                            let target = match (child.get("pane"), child.get("frame")) {
                                (Some(v), None) => {
                                    RefTarget::Pane(positive(Some(v), "tally pane")?)
                                }
                                (None, Some(v)) => {
                                    RefTarget::Frame(positive(Some(v), "tally frame")?)
                                }
                                _ => {
                                    return Err(
                                        "tally needs exactly one of pane=<id> or frame=<id>".into(),
                                    );
                                }
                            };
                            let member = child
                                .get("member")
                                .map(|v| positive(Some(v), "tally member"))
                                .transpose()?;
                            let count = child
                                .get("count")
                                .map(|v| positive(Some(v), "tally count"))
                                .transpose()?
                                .unwrap_or(1);
                            let duration_ms = child
                                .get("duration-ms")
                                .map(|v| {
                                    v.as_integer()
                                        .and_then(|x| u64::try_from(x).ok())
                                        .ok_or("duration-ms must be nonnegative")
                                })
                                .transpose()?
                                .unwrap_or(0);
                            tallies.push(VisitTally {
                                target,
                                member,
                                count,
                                duration_ms,
                            });
                        }
                        _ => unreachable!(),
                    }
                }
                LayoutKind::Visits(VisitsConfig {
                    view,
                    recent,
                    tallies,
                })
            }
            custom => {
                check(l, "layout", &["kind"], &[], 1)?;
                LayoutKind::Plugin {
                    provider: custom.to_string(),
                }
            }
        };
        items.push(Layout { name, kind });
    }
    Ok(Layouts { active, items })
}

fn decode_containers(n: &KdlNode) -> Result<Containers, String> {
    check(n, "containers", &[], &["container"], 0)?;
    let mut containers = Vec::new();
    for c in children(n) {
        check(
            c,
            "container",
            &["edge", "height", "width", "shows", "border"],
            &[],
            1,
        )?;
        let name = arg(c)?.to_string();
        let edge_str = optional_string(c.get("edge"), "container edge")?
            .ok_or_else(|| format!("container {name}: missing edge"))?;
        let edge = Edge::parse(edge_str)
            .ok_or_else(|| format!("container {name}: invalid edge {edge_str}"))?;
        let pct = |key: &str| -> Result<Option<u16>, String> {
            c.get(key)
                .map(|v| {
                    v.as_integer()
                        .and_then(|x| u16::try_from(x).ok())
                        .filter(|x| (1..=100).contains(x))
                        .ok_or_else(|| format!("container {name}: {key} must be 1..=100"))
                })
                .transpose()
        };
        let height = pct("height")?;
        let width = pct("width")?;
        let shows = match optional_string(c.get("shows"), "container shows")? {
            None | Some("empty") => ContainerShows::Empty,
            Some("navigation") => ContainerShows::Navigation,
            Some(layout) => ContainerShows::Layout(layout.to_string()),
        };
        let border = c
            .get("border")
            .map(|v| {
                v.as_bool()
                    .ok_or_else(|| format!("container {name}: border must be boolean"))
            })
            .transpose()?;
        containers.push(Container {
            name,
            edge,
            height,
            width,
            shows,
            border,
        });
    }
    Ok(Containers(containers))
}

fn decode_clients(n: &KdlNode) -> Result<Vec<ClientPresence>, String> {
    check(n, "clients", &[], &["client"], 0)?;
    let mut clients = Vec::new();
    for c in children(n) {
        check(
            c,
            "client",
            &["profile", "view-pane", "view-frame", "active-pane"],
            &["overlays", "navigation", "message"],
            1,
        )?;
        let id = positive(c.get(0), "client id")?;
        let profile = optional_string(c.get("profile"), "client profile")?.map(str::to_string);
        let view = match (c.get("view-pane"), c.get("view-frame")) {
            (Some(v), None) => Some(RefTarget::Pane(positive(Some(v), "view-pane")?)),
            (None, Some(v)) => Some(RefTarget::Frame(positive(Some(v), "view-frame")?)),
            (None, None) => None,
            (Some(_), Some(_)) => {
                return Err(format!(
                    "client {id}: set view-pane or view-frame, not both"
                ));
            }
        };
        let active_pane = c
            .get("active-pane")
            .map(|v| positive(Some(v), "active-pane"))
            .transpose()?;
        let mut overlays = Vec::new();
        let mut navigation = None;
        let mut message = None;
        for child in children(c) {
            match child.name().value() {
                "overlays" => {
                    let arity = child
                        .entries()
                        .iter()
                        .filter(|e| e.name().is_none())
                        .count();
                    check(child, "overlays", &[], &[], arity)?;
                    for entry in child.entries() {
                        let name = entry
                            .value()
                            .as_string()
                            .filter(|s| !s.is_empty())
                            .ok_or("overlays takes container names")?;
                        if !overlays.iter().any(|existing| existing == name) {
                            overlays.push(name.to_string());
                        }
                    }
                }
                "navigation" => {
                    check(
                        child,
                        "navigation",
                        &["tab", "open", "fullscreen", "focus-pane", "focus-frame"],
                        &[],
                        0,
                    )?;
                    let tab = optional_string(child.get("tab"), "navigation tab")?
                        .unwrap_or("search")
                        .to_string();
                    let open = child
                        .get("open")
                        .map(|v| v.as_bool().ok_or("navigation open must be boolean"))
                        .transpose()?
                        .unwrap_or(false);
                    let fullscreen = child
                        .get("fullscreen")
                        .map(|v| v.as_bool().ok_or("navigation fullscreen must be boolean"))
                        .transpose()?
                        .unwrap_or(false);
                    let focus = match (child.get("focus-pane"), child.get("focus-frame")) {
                        (Some(v), None) => Some(RefTarget::Pane(positive(Some(v), "focus-pane")?)),
                        (None, Some(v)) => {
                            Some(RefTarget::Frame(positive(Some(v), "focus-frame")?))
                        }
                        (None, None) => None,
                        (Some(_), Some(_)) => {
                            return Err(
                                "navigation: set focus-pane or focus-frame, not both".into()
                            );
                        }
                    };
                    navigation = Some(NavPresence {
                        tab,
                        open,
                        fullscreen,
                        focus,
                    });
                }
                "message" => {
                    check(child, "message", &[], &[], 1)?;
                    message = Some(arg(child)?.to_string());
                }
                _ => unreachable!(),
            }
        }
        clients.push(ClientPresence {
            id,
            profile,
            view,
            active_pane,
            overlays,
            navigation,
            message,
        });
    }
    Ok(clients)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_readme_example_and_round_trips() {
        let readme_kdl = r#"
state version=1 {
    panes {
        pane 1 name="editor" command="/bin/zsh" cwd="/home/me/app" pid=4242 program="nvim" title="src/main.rs" pi-session="session-1" pi-command="pi"
        pane 2 name="monitor" command="htop" status=stopped {
            args "-d" "10"
        }
        pane 3 name="server" command="/bin/zsh" cwd="/home/me/app/api" pid=4310 program="cargo"
    }

    frames {
        frame 1 {
            split vertical share=600 {
                leaf 1
                leaf 2
            }
        }
    }

    layouts active="search" {
        layout "search" kind=search
        layout "tree" kind=tree {
            group "main" role=session active=1 {
                group "dev" role=workspace active=1 {
                    group "code" role=window active=1 {
                        ref frame=1
                        ref pane=3
                    }
                }
            }
        }
        layout "fs" kind=fs
        layout "list" kind=list sort=fs direction=asc mode=frame
        layout "visits" kind=visits view=recent {
            recent { ref frame=1; ref pane=3 }
        }
        layout "notices" kind=notifications
    }

    containers {
        container top edge=top height=50 shows=navigation
        container bottom edge=bottom height=35 shows="visits"
        container left edge=left width=35 shows="notices"
        container right edge=right width=35 shows="list"
    }

    activities {
        activity Welcome builtin=welcome
        activity Vimcp builtin=vimcp
        activity Notification builtin=notification
        activity GitStatus builtin=git-status
        activity PiLastSession builtin=pi-last-session-by-pane {
            command pi
        }
        on pi-session { run PiLastSession }
        on pane-created { run Welcome; run GitStatus }
        on vimcp { run Vimcp }
        on vimcp-block { run Vimcp }
        on vimcp-terminal { run Vimcp }
        on notice { run Notification }
    }

    clients {
        client 7 profile="work" view-frame=1 active-pane=1 {
            overlays "top"
            navigation tab="tree" focus-pane=1
            message "the last notice"
        }
        client 8 view-pane=3
    }
}
"#;
        let state = decode(readme_kdl).unwrap();
        assert_eq!(state.panes.len(), 3);
        assert_eq!(state.panes[0].pi_session.as_ref().unwrap().id, "session-1");
        assert_eq!(state.panes[1].args, ["-d", "10"]);
        assert_eq!(state.frames.len(), 1);
        assert_eq!(state.layouts.items.len(), 6);
        assert_eq!(state.containers.0.len(), 4);
        assert_eq!(state.clients.len(), 2);
        let reencoded = encode(&state);
        assert_eq!(decode(&reencoded).unwrap(), state);
    }

    #[test]
    fn explicit_empty_activities_runs_none() {
        let kdl = "state version=1 { panes { pane 1 command=\"/bin/sh\" }; activities {} }";
        let state = decode(kdl).unwrap();
        assert!(!state.activities.tracks_git());
        assert!(!state.activities.tracks_pi("pi"));
    }
}
