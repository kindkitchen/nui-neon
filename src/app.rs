//! Single-owner coordinator: authoritative state, PTY runtime, clients,
//! tabbed Navigation Visualization, pure containers, layered decoration,
//! Lua plugins, activities, Vimcp, and fullscreen settings editor.

use std::{
    collections::{BTreeSet, HashMap},
    fs,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    sync::{atomic::Ordering, mpsc::Sender},
    time::{Duration, Instant},
};

use crossterm::event::{
    Event as TermEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};
use ratatui::{
    buffer::Buffer,
    layout::{Position, Rect},
    widgets::Clear,
};

use crate::{
    activity::{self, Builtin, Kind as ActivityKind},
    agent::{self, Event as AgentEvent, Signal as AgentSignal},
    config::{self, Edit, File as ConfigFile, Mode as ConfigMode, Stamp},
    decoration::{Decoration, Layer, Library},
    gestures::{Action as GestureAction, NavigationKey},
    git_status, help,
    ipc::{self, Peer, Relaunch, Render, Request, Response},
    kdl_codec, keys, lifecycle, line_input,
    nav_fs::{self, FsCursor, FsView},
    nav_list,
    nav_tree::{self, Shelf, ShelfMode, TreePath},
    nav_visits::{self, VisitClock},
    notification::{Alert, Notices},
    plugin::{ClientContext, NavContext, PluginNavColumn, Plugins},
    runtime::{Effect, Mark, Palette, Runtime, Scroll, lock},
    search::{self, Results, SearchState},
    state::{
        Axis, ClientPresence, ContainerShows, Fact, LayoutKind, NavPresence, Pane, RefTarget,
        State, Status,
    },
    store::{Store, mkdir, suffixed},
    ui::{self, NavDrawCtx, PaneBadges},
    view_layout::{self, Scene},
    visual::{self, Snapshot, Visual},
};

const PI_TIP_DURATION: Duration = Duration::from_secs(4);
const EDITOR_PANE_ID: u64 = 1;

pub enum Event {
    Request(u64, Request),
    Output {
        editor: bool,
    },
    Exited {
        editor: bool,
        pane_id: u64,
        generation: u64,
        code: i32,
    },
    Disconnected(u64),
}

enum NavPrompt {
    Add {
        layout: String,
        text: String,
        caret: Option<usize>,
    },
    Rename {
        layout: String,
        pane_id: Option<u64>,
        text: String,
        caret: Option<usize>,
    },
}

enum PanePrompt {
    Rename {
        pane_id: u64,
        text: String,
        caret: Option<usize>,
    },
    Delete {
        pane_id: u64,
    },
}

enum CopyTarget {
    Screen(Buffer),
    Terminal {
        pane_id: u64,
        snapshot: Box<Snapshot>,
    },
}

struct VimcpSession {
    visual: Visual,
    target: CopyTarget,
}

enum DragState {
    Container {
        name: String,
    },
    Split {
        grip: view_layout::Grip,
    },
    Select {
        visual: Visual,
        target: Box<CopyTarget>,
        pointer: Position,
    },
}

struct SettingsEditor {
    edit: Edit,
    runtime: Runtime,
}

struct ClientState {
    peer: Peer,
    size: (u16, u16),
    profile: Option<String>,
    decoration: Decoration,
    plugins: Plugins,
    insert_mode: bool,
    passthrough: bool,
    fullscreen: bool,
    split_prefix: bool,
    pane_prompt: Option<PanePrompt>,
    gesture: NavigationKey,
    help: Option<help::Popup>,
    vimcp: Option<VimcpSession>,
    welcome: Option<(String, String)>,
    notices: Notices,
    pi_tip: Option<(String, Instant)>,
    scrolls: HashMap<u64, Mark>,
    pushed_history: HashMap<u64, Mark>,
    visit_clock: VisitClock,
    // Per-client navigation cursors & queries:
    search: SearchState,
    search_results: Results,
    tree_cursors: HashMap<String, TreePath>,
    fs_cursor: FsCursor,
    list_focus: Option<RefTarget>,
    visits_selected: usize,
    plugin_col: usize,
    plugin_row: usize,
    shelf: Shelf,
    merge_source: Option<u64>,
    nav_prompt: Option<NavPrompt>,
    // Layout & mouse tracking from last frame:
    last_scene: Scene,
    badge_hits: Vec<(Rect, String)>,
    pointer: Option<Position>,
    cursor_shape: &'static str,
    drag: Option<DragState>,
    editor: Option<SettingsEditor>,
    /// Extra bytes (OSC 52, cursor shape, notifications, etc.) queued for next frame.
    extra_out: Vec<u8>,
    dirty: bool,
    mouse_enabled: bool,
    palette: Palette,
}

struct PendingRelaunch {
    control_peer_id: u64,
    viewer_id: u64,
    binary: PathBuf,
}

pub struct App {
    pub quit: bool,
    store: Store,
    config_root: PathBuf,
    events: Sender<Event>,
    shell: String,
    state: State,
    runtime: Runtime,
    library: Library,
    state_deco_file: ConfigFile,
    state_deco_layer: Layer,
    state_deco_stamp: Option<Stamp>,
    history_stamp: Vec<(PathBuf, Stamp)>,
    hooks: Plugins,
    git: git_status::Watcher,
    peers: HashMap<u64, Peer>,
    clients: HashMap<u64, ClientState>,
    last_typed_by: HashMap<u64, u64>,
    bin_commands: BTreeSet<String>,
    pending_relaunch: Option<PendingRelaunch>,
    relaunch_handoff: Option<(Peer, Relaunch)>,
    state_dirty: bool,
}

pub fn describe(state: &State) -> String {
    let mut out = String::new();
    out.push_str(&format!("panes ({}):\n", state.panes.len()));
    for p in &state.panes {
        let cwd = p.cwd.as_deref().unwrap_or("-");
        let pid = p.pid.map(|n| format!(" pid={n}")).unwrap_or_default();
        out.push_str(&format!(
            "  {}  {}  [{}]{}  {}\n",
            p.id,
            p.label(),
            p.status.name(),
            pid,
            cwd
        ));
    }
    out.push_str(&format!("layouts ({}): ", state.layouts.items.len()));
    out.push_str(
        &state
            .layouts
            .items
            .iter()
            .map(|l| format!("{}({})", l.name, l.kind.kind_name()))
            .collect::<Vec<_>>()
            .join(", "),
    );
    out.push('\n');
    out.push_str(&format!("clients ({}):\n", state.clients.len()));
    for c in &state.clients {
        let view = match c.view {
            Some(RefTarget::Pane(id)) => format!("pane {id}"),
            Some(RefTarget::Frame(id)) => format!("frame {id}"),
            None => "none".into(),
        };
        let prof = c
            .profile
            .as_deref()
            .map(|p| format!(" profile={p}"))
            .unwrap_or_default();
        out.push_str(&format!("  client {}  {}{}\n", c.id, view, prof));
    }
    out
}

impl App {
    pub fn open(
        mut store: Store,
        config_root: PathBuf,
        events: Sender<Event>,
        shell: String,
    ) -> Result<Self, String> {
        let mut state = match store.load()? {
            Some(text) => kdl_codec::decode(&text)?,
            None => State::default(),
        };
        // Clients are ephemeral and discarded across server restarts.
        state.clients.clear();
        for p in &mut state.panes {
            p.pid = None;
        }
        state.normalize()?;

        let (library, _warnings) =
            Library::prepare(config_root.clone(), ConfigMode::Start)?.accept()?;
        let history_stamp = Library::history_stamp(&config_root).unwrap_or_default();

        let state_deco_file = ConfigFile::other(suffixed(store.path(), ".decoration.kdl"));
        let state_deco_plan = state_deco_file.plan(ConfigMode::StateLive, |layer| {
            library.validate_state(layer, &state, &shell)
        })?;
        let state_deco_layer = state_deco_plan.layer.clone();
        let _ = state_deco_plan.accept();
        let state_deco_stamp = state_deco_file.stamp(true).ok();

        let mut hooks = Plugins::new(shell.clone());
        let _ = hooks.sync(&library.hooks(&state_deco_layer));

        let bin_dir = suffixed(store.path(), ".bin");
        let mut runtime = Runtime::new(events.clone(), (24, 80));
        runtime.state_path = Some(store.path().to_path_buf());
        runtime.config_path = Some(config_root.clone());
        runtime.bin_path = Some(bin_dir);

        let mut app = Self {
            quit: false,
            store,
            config_root,
            events,
            shell,
            state,
            runtime,
            library,
            state_deco_file,
            state_deco_layer,
            state_deco_stamp,
            history_stamp,
            hooks,
            git: git_status::Watcher::default(),
            peers: HashMap::new(),
            clients: HashMap::new(),
            last_typed_by: HashMap::new(),
            bin_commands: BTreeSet::new(),
            pending_relaunch: None,
            relaunch_handoff: None,
            state_dirty: false,
        };
        app.sync_bin()?;
        app.reconcile_and_save();
        Ok(app)
    }

    pub fn accept(&mut self, id: u64, peer: Peer) {
        self.peers.insert(id, peer);
    }

    pub fn take_relaunch(&mut self) -> Option<(Peer, Relaunch)> {
        self.relaunch_handoff.take()
    }

    pub fn shutdown(&mut self) {
        let now = Instant::now();
        for c in self.clients.values_mut() {
            c.visit_clock.flush(&mut self.state, now);
            if let Some(mut ed) = c.editor.take() {
                ed.runtime.shutdown();
            }
            c.peer.finish(Response::Closed);
        }
        self.clients.clear();
        self.peers.clear();
        self.state.clients.clear();
        self.runtime.shutdown();
        for p in &mut self.state.panes {
            p.pid = None;
        }
        let _ = self.store.save(&kdl_codec::encode(&self.state));
    }

    pub fn poll_gestures(&mut self) {
        let now = Instant::now();
        let ids: Vec<u64> = self.clients.keys().copied().collect();
        for id in ids {
            let fired = self
                .clients
                .get_mut(&id)
                .is_some_and(|c| c.gesture.poll(c.decoration.gestures, now));
            if fired {
                self.open_or_raise_navigation(id);
            }
        }
    }

    pub fn handle(&mut self, event: Event) {
        match event {
            Event::Request(peer_id, req) => self.handle_request(peer_id, req),
            Event::Output { editor } => {
                if editor {
                    for c in self.clients.values_mut() {
                        if let Some(ed) = &c.editor {
                            ed.runtime.pending.store(false, Ordering::Release);
                            c.dirty = true;
                        }
                    }
                } else {
                    self.runtime.pending.store(false, Ordering::Release);
                    self.process_effects();
                    self.mark_all_dirty();
                }
            }
            Event::Exited {
                editor,
                pane_id,
                generation,
                code,
            } => {
                if editor {
                    self.handle_editor_exit(pane_id, generation);
                } else {
                    self.handle_pane_exit(pane_id, generation, code);
                }
            }
            Event::Disconnected(id) => self.disconnect(id),
        }
    }

    pub fn tick(&mut self) {
        let now = Instant::now();
        self.poll_external_state();
        self.poll_decoration();
        self.observe_panes();
        if self.runtime.release() {
            self.mark_all_dirty();
        }
        self.process_effects();
        if self
            .git
            .poll(self.state.activities.tracks_git(), self.state.panes.iter())
        {
            self.mark_all_dirty();
        }
        // Expire toasts, Pi tips, and handle mouse edge auto-scroll.
        let ids: Vec<u64> = self.clients.keys().copied().collect();
        for id in ids {
            if let Some(c) = self.clients.get_mut(&id) {
                if c.notices.expire(now) {
                    c.dirty = true;
                }
                if c.pi_tip.as_ref().is_some_and(|(_, exp)| *exp <= now) {
                    c.pi_tip = None;
                    c.dirty = true;
                }
                if let Some(DragState::Select {
                    visual,
                    target,
                    pointer,
                }) = &mut c.drag
                    && let CopyTarget::Terminal { snapshot, .. } = target.as_mut()
                {
                    let step = if pointer.y <= snapshot.area.y {
                        -1
                    } else if pointer.y + 1 >= snapshot.area.bottom() {
                        1
                    } else {
                        0
                    };
                    if step != 0 && snapshot.scroll(step) {
                        visual.point(snapshot.point(*pointer), snapshot.bounds());
                        c.dirty = true;
                    }
                }
            }
        }
        if self.state_dirty {
            self.reconcile_and_save();
        }
    }

    fn handle_request(&mut self, peer_id: u64, req: Request) {
        match req {
            Request::Attach {
                version,
                release,
                target,
                profile,
                config: _,
                cwd,
                size,
                tty: _,
            } => {
                let Some(mut peer) = self.peers.remove(&peer_id) else {
                    return;
                };
                if let Err(err) = ipc::check_attach(version, &release) {
                    peer.finish(Response::Result(Err(err)));
                    return;
                }
                let decoration = match self
                    .library
                    .effective(profile.as_deref(), &self.state_deco_layer)
                {
                    Ok(d) => d,
                    Err(err) => {
                        peer.finish(Response::Result(Err(err)));
                        return;
                    }
                };
                let mut plugins = Plugins::new(self.shell.clone());
                plugins.theme = decoration.lua_theme();
                if let Err(err) = plugins.sync(&decoration.plugins) {
                    peer.finish(Response::Result(Err(err)));
                    return;
                }
                let render = match Render::new(size.0, size.1) {
                    Ok(r) => r,
                    Err(err) => {
                        peer.finish(Response::Result(Err(err)));
                        return;
                    }
                };
                peer.render = Some(render);

                // Ensure at least one pane exists.
                let mut created_pane = None;
                if self.state.panes.is_empty() {
                    let pid = self.state.bootstrap(&self.shell, cwd.clone());
                    created_pane = Some(pid);
                }
                let view = if let Some(target_str) = target {
                    if let Some(found) = self.state.find_target(&target_str) {
                        found
                    } else {
                        let pid = self.state.create_pane(
                            Some(target_str),
                            self.shell.clone(),
                            Vec::new(),
                            cwd.clone(),
                            true,
                        );
                        created_pane = Some(pid);
                        RefTarget::Pane(pid)
                    }
                } else {
                    let first = self.state.panes[0].id;
                    self.state.canonical_target(first)
                };
                let active_pane = self.state.resolve_pane(view);
                let stopped_or_exited = active_pane
                    .and_then(|pid| self.state.pane(pid))
                    .is_some_and(|p| p.status != Status::Running);

                let nav_presence = if stopped_or_exited {
                    Some(NavPresence {
                        tab: self.state.layouts.active.clone(),
                        open: true,
                        fullscreen: false,
                        focus: Some(view),
                    })
                } else {
                    None
                };

                self.state.clients.push(ClientPresence {
                    id: peer_id,
                    profile: profile.clone(),
                    view: Some(view),
                    active_pane,
                    overlays: Vec::new(),
                    navigation: nav_presence,
                    message: None,
                });

                let mut client_state = ClientState {
                    peer,
                    size,
                    profile,
                    decoration,
                    plugins,
                    insert_mode: true,
                    passthrough: false,
                    fullscreen: false,
                    split_prefix: false,
                    pane_prompt: None,
                    gesture: NavigationKey::default(),
                    help: None,
                    vimcp: None,
                    welcome: None,
                    notices: Notices::default(),
                    pi_tip: None,
                    scrolls: HashMap::new(),
                    pushed_history: HashMap::new(),
                    visit_clock: VisitClock::default(),
                    search: SearchState::open(),
                    search_results: Default::default(),
                    tree_cursors: HashMap::new(),
                    fs_cursor: FsCursor {
                        pane_id: active_pane,
                        folder: None,
                    },
                    list_focus: Some(view),
                    visits_selected: 0,
                    plugin_col: 0,
                    plugin_row: 0,
                    shelf: Shelf::default(),
                    merge_source: None,
                    nav_prompt: None,
                    last_scene: Scene::default(),
                    badge_hits: Vec::new(),
                    pointer: None,
                    cursor_shape: "default",
                    drag: None,
                    editor: None,
                    extra_out: Vec::new(),
                    dirty: true,
                    mouse_enabled: false,
                    palette: Palette::default(),
                };
                client_state
                    .visit_clock
                    .record(&mut self.state, active_pane, Instant::now());
                if stopped_or_exited {
                    client_state.search_results =
                        search::matches(&self.state, &self.runtime, &client_state.search.query);
                }
                client_state.peer.send(Response::Ready {
                    version: ipc::VERSION,
                    client: peer_id,
                });
                self.clients.insert(peer_id, client_state);
                if let Some(pid) = active_pane {
                    self.last_typed_by.entry(pid).or_insert(peer_id);
                }
                if let Some(pid) = created_pane {
                    self.trigger_pane_created(pid, Some(peer_id));
                }
                self.reconcile_and_save();
                self.sync_pane_sizes(peer_id);
            }
            Request::Input(ev) => {
                self.handle_input(peer_id, ev);
            }
            Request::Keyboard(flags) => {
                if let Some(c) = self.clients.get_mut(&peer_id) {
                    c.gesture.events = flags & 2 != 0;
                }
            }
            Request::Colors(palette) => {
                if let Some(c) = self.clients.get_mut(&peer_id) {
                    c.palette = palette.clone();
                }
                self.runtime.paint(&palette);
            }
            Request::Switch {
                target,
                from_pane,
                cwd,
            } => {
                let res = self.handle_switch(target, from_pane, cwd);
                if let Some(mut peer) = self.peers.remove(&peer_id) {
                    peer.finish(Response::Result(res));
                }
            }
            Request::Call { name, from_pane } => {
                let res = self.handle_call(&name, from_pane);
                if let Some(mut peer) = self.peers.remove(&peer_id) {
                    peer.finish(Response::Result(res));
                }
            }
            Request::List => {
                let text = describe(&self.state);
                if let Some(mut peer) = self.peers.remove(&peer_id) {
                    peer.finish(Response::Result(Ok(text)));
                }
            }
            Request::Reload => {
                let res = self.reload_decoration();
                if let Some(mut peer) = self.peers.remove(&peer_id) {
                    peer.finish(Response::Result(res));
                }
            }
            Request::Kill { apply } => {
                let msg = if apply {
                    self.quit = true;
                    format!(
                        "stopping nui-neon ({} pane(s), {} client(s))",
                        self.state.panes.len(),
                        self.clients.len()
                    )
                } else {
                    format!(
                        "running nui-neon with {} pane(s) and {} client(s); add --apply to stop",
                        self.state.panes.len(),
                        self.clients.len()
                    )
                };
                if let Some(mut peer) = self.peers.remove(&peer_id) {
                    peer.finish(Response::Result(Ok(msg)));
                }
            }
            Request::PrepareRelaunch { from_pane } => {
                let Some(viewer_id) = self.viewer_for_pane(from_pane) else {
                    if let Some(mut peer) = self.peers.remove(&peer_id) {
                        peer.finish(Response::Result(Err(
                            "no connected viewer for this pane".into()
                        )));
                    }
                    return;
                };
                match lifecycle::managed_binary() {
                    Ok(binary) => {
                        self.pending_relaunch = Some(PendingRelaunch {
                            control_peer_id: peer_id,
                            viewer_id,
                            binary: binary.clone(),
                        });
                        if let Some(peer) = self.peers.get(&peer_id) {
                            peer.send(Response::RelaunchReady(binary));
                        }
                    }
                    Err(err) => {
                        if let Some(mut peer) = self.peers.remove(&peer_id) {
                            peer.finish(Response::Result(Err(err)));
                        }
                    }
                }
            }
            Request::Relaunch => {
                let Some(pending) = self
                    .pending_relaunch
                    .take()
                    .filter(|p| p.control_peer_id == peer_id)
                else {
                    if let Some(mut peer) = self.peers.remove(&peer_id) {
                        peer.finish(Response::Result(Err("relaunch not prepared".into())));
                    }
                    return;
                };
                if let Some(mut viewer_state) = self.clients.remove(&pending.viewer_id) {
                    let target = self
                        .state
                        .client(pending.viewer_id)
                        .and_then(|cp| cp.active_pane)
                        .map(|pid| pid.to_string());
                    let relaunch = Relaunch {
                        binary: pending.binary,
                        target,
                        profile: viewer_state.profile.clone(),
                    };
                    if let Some(mut ed) = viewer_state.editor.take() {
                        ed.runtime.shutdown();
                    }
                    self.relaunch_handoff = Some((viewer_state.peer, relaunch));
                    self.quit = true;
                    if let Some(mut ctrl) = self.peers.remove(&peer_id) {
                        ctrl.finish(Response::Result(Ok("relaunching".into())));
                    }
                } else if let Some(mut ctrl) = self.peers.remove(&peer_id) {
                    ctrl.finish(Response::Result(Err(
                        "initiating viewer disconnected".into()
                    )));
                }
            }
        }
    }

    fn viewer_for_pane(&self, pane_id: u64) -> Option<u64> {
        if let Some(&cid) = self.last_typed_by.get(&pane_id)
            && self.clients.contains_key(&cid)
        {
            return Some(cid);
        }
        self.state
            .clients
            .iter()
            .find(|c| c.active_pane == Some(pane_id) && self.clients.contains_key(&c.id))
            .or_else(|| {
                self.state
                    .clients
                    .iter()
                    .find(|c| self.clients.contains_key(&c.id))
            })
            .map(|c| c.id)
    }

    fn handle_switch(
        &mut self,
        target: Option<String>,
        from_pane: u64,
        cwd: Option<String>,
    ) -> Result<String, String> {
        let cid = self
            .viewer_for_pane(from_pane)
            .ok_or("no connected client found for this pane")?;
        let dest = if let Some(name) = target {
            if let Some(found) = self.state.find_target(&name) {
                found
            } else {
                let pid =
                    self.state
                        .create_pane(Some(name), self.shell.clone(), Vec::new(), cwd, true);
                self.trigger_pane_created(pid, Some(cid));
                RefTarget::Pane(pid)
            }
        } else {
            self.state
                .panes
                .first()
                .map(|p| self.state.canonical_target(p.id))
                .ok_or("no panes in state")?
        };
        self.focus_client(cid, dest, true);
        self.reconcile_and_save();
        Ok(format!("switched to {}", self.state.target_label(dest)))
    }

    fn handle_call(&mut self, name: &str, from_pane: u64) -> Result<String, String> {
        let cid = self
            .viewer_for_pane(from_pane)
            .ok_or("no connected client found for this pane")?;
        let matches = self
            .clients
            .get(&cid)
            .is_some_and(|c| c.decoration.calls("panel", name));
        if matches {
            self.toggle_panel_action(cid);
            self.reconcile_and_save();
            Ok(String::new())
        } else {
            Err(format!(
                "command `{name}` is not bound in this client's profile"
            ))
        }
    }

    fn disconnect(&mut self, id: u64) {
        self.peers.remove(&id);
        if let Some(mut c) = self.clients.remove(&id) {
            c.visit_clock.flush(&mut self.state, Instant::now());
            if let Some(mut ed) = c.editor.take() {
                ed.runtime.shutdown();
            }
            self.state.clients.retain(|cp| cp.id != id);
            self.last_typed_by.retain(|_, cid| *cid != id);
            self.state_dirty = true;
        }
        if self
            .pending_relaunch
            .as_ref()
            .is_some_and(|p| p.control_peer_id == id || p.viewer_id == id)
        {
            self.pending_relaunch = None;
        }
    }

    fn handle_input(&mut self, cid: u64, ev: TermEvent) {
        if !self.clients.contains_key(&cid) {
            return;
        }
        match ev {
            TermEvent::Resize(cols, rows) => {
                if let Some(c) = self.clients.get_mut(&cid) {
                    c.size = (rows, cols);
                    c.vimcp = None;
                    c.drag = None;
                    if let Some(render) = &mut c.peer.render {
                        let _ = render.resize(rows, cols);
                    }
                    if let Some(ed) = &mut c.editor {
                        ed.runtime.resize(EDITOR_PANE_ID, rows, cols);
                    }
                    c.dirty = true;
                }
                self.sync_pane_sizes(cid);
            }
            TermEvent::FocusGained | TermEvent::FocusLost => {
                let gained = matches!(ev, TermEvent::FocusGained);
                if let Some(pid) = self.state.client(cid).and_then(|cp| cp.active_pane) {
                    self.runtime.focus(pid, gained);
                }
                if let Some(c) = self.clients.get_mut(&cid) {
                    c.dirty = true;
                }
            }
            TermEvent::Mouse(mouse) => {
                self.handle_mouse(cid, mouse);
            }
            TermEvent::Paste(text) => {
                self.handle_paste(cid, &text);
            }
            TermEvent::Key(key) => {
                self.handle_key(cid, key);
            }
        }
    }

    fn handle_paste(&mut self, cid: u64, text: &str) {
        let Some(c) = self.clients.get_mut(&cid) else {
            return;
        };
        if c.passthrough {
            if let Some(ed) = &c.editor {
                ed.runtime.paste(EDITOR_PANE_ID, text);
            } else if let Some(pid) = self.state.client(cid).and_then(|cp| cp.active_pane) {
                c.scrolls.remove(&pid);
                self.runtime.paste(pid, text);
            }
            c.dirty = true;
            return;
        }
        if let Some(help) = &mut c.help {
            help.paste(text);
            c.dirty = true;
            return;
        }
        if let Some(ed) = &c.editor {
            ed.runtime.paste(EDITOR_PANE_ID, text);
            c.dirty = true;
            return;
        }
        if let Some(prompt) = &mut c.nav_prompt {
            match prompt {
                NavPrompt::Add {
                    text: buf, caret, ..
                }
                | NavPrompt::Rename {
                    text: buf, caret, ..
                } => {
                    line_input::insert(buf, caret, text);
                }
            }
            c.dirty = true;
            return;
        }
        if let Some(PanePrompt::Rename {
            text: buf, caret, ..
        }) = &mut c.pane_prompt
        {
            line_input::insert(buf, caret, text);
            c.dirty = true;
            return;
        }
        if let Some(tab_name) = self.active_nav_layout_name(cid)
            && matches!(
                self.state.layouts.by_name(&tab_name).map(|l| &l.kind),
                Some(LayoutKind::Search)
            )
            && let Some(c) = self.clients.get_mut(&cid)
            && c.search.editing
        {
            if line_input::insert(&mut c.search.query, &mut c.search.caret, text) {
                c.search_results = search::matches(&self.state, &self.runtime, &c.search.query);
                c.search.reset_selection(&c.search_results);
            }
            c.dirty = true;
            return;
        }
        if let Some(c) = self.clients.get_mut(&cid)
            && c.insert_mode
            && let Some(pid) = self.state.client(cid).and_then(|cp| cp.active_pane)
        {
            c.scrolls.remove(&pid);
            self.last_typed_by.insert(pid, cid);
            self.runtime.paste(pid, text);
            c.dirty = true;
        }
    }

    fn handle_key(&mut self, cid: u64, key: KeyEvent) {
        let notation = keys::notation(&key).unwrap_or_default();

        // 1. Reserved keyboard pass-through toggle (`Ctrl+Alt+Space`).
        if key.kind != KeyEventKind::Release && notation == keys::PASSTHROUGH_KEY {
            if let Some(c) = self.clients.get_mut(&cid) {
                c.passthrough = !c.passthrough;
                let msg = if c.passthrough {
                    "keyboard pass-through ON (Ctrl+Alt+Space to exit)"
                } else {
                    "keyboard pass-through OFF"
                };
                if let Some(cp) = self.state.client_mut(cid) {
                    cp.message = Some(msg.into());
                }
                c.dirty = true;
            }
            return;
        }

        // 2. If pass-through is active, send all keys straight to editor or focused pane.
        if self.clients.get(&cid).is_some_and(|c| c.passthrough) {
            if key.kind == KeyEventKind::Release {
                return;
            }
            if let Some(c) = self.clients.get_mut(&cid) {
                if let Some(ed) = &c.editor {
                    let bytes = keys::encode(&key, ed.runtime.keys(EDITOR_PANE_ID));
                    ed.runtime.write(EDITOR_PANE_ID, &bytes);
                } else if let Some(pid) = self.state.client(cid).and_then(|cp| cp.active_pane) {
                    c.scrolls.remove(&pid);
                    self.last_typed_by.insert(pid, cid);
                    let bytes = keys::encode(&key, self.runtime.keys(pid));
                    self.runtime.write(pid, &bytes);
                }
                c.dirty = true;
            }
            return;
        }

        // 3. Dismiss Welcome on first non-release keypress WITHOUT eating the key!
        if key.kind != KeyEventKind::Release
            && let Some(c) = self.clients.get_mut(&cid)
            && c.welcome.take().is_some()
        {
            c.dirty = true;
        }

        // 4. Shortcut help popup captures all input when open.
        if self.clients.get(&cid).is_some_and(|c| c.help.is_some()) {
            if let Some(c) = self.clients.get_mut(&cid) {
                let d = c.decoration.clone();
                if let Some(help) = &mut c.help
                    && !help.key(&key, &d)
                {
                    c.help = None;
                }
                c.dirty = true;
            }
            return;
        }

        // 5. Fullscreen settings editor captures all keys (except pass-through handled above).
        if self.clients.get(&cid).is_some_and(|c| c.editor.is_some()) {
            if key.kind == KeyEventKind::Release {
                return;
            }
            if let Some(c) = self.clients.get_mut(&cid)
                && let Some(ed) = &c.editor
            {
                let bytes = keys::encode(&key, ed.runtime.keys(EDITOR_PANE_ID));
                ed.runtime.write(EDITOR_PANE_ID, &bytes);
                c.dirty = true;
            }
            return;
        }

        // 6. Vimcp mode.
        if self.clients.get(&cid).is_some_and(|c| c.vimcp.is_some()) {
            if key.kind != KeyEventKind::Release {
                self.handle_vimcp_key(cid, &key, &notation);
            }
            return;
        }

        // 7. Navigation gestures (Ctrl+Alt+Backspace double-press in view/containers, hold in view).
        let nav_open = self.is_nav_popup_open(cid);
        let has_overlay = self
            .state
            .client(cid)
            .is_some_and(|cp| !cp.overlays.is_empty());
        let allow_double = !nav_open;
        let allow_hold = !nav_open && !has_overlay;
        let gesture_action = self.clients.get_mut(&cid).map_or(GestureAction::Pass, |c| {
            let settings = c.decoration.gestures;
            c.gesture
                .key(&key, allow_double, allow_hold, settings, Instant::now())
        });
        match gesture_action {
            GestureAction::Open => {
                self.open_or_raise_navigation(cid);
                return;
            }
            GestureAction::Consume => return,
            GestureAction::Pass => {}
        }

        if key.kind == KeyEventKind::Release {
            return;
        }

        let Some(d) = self.clients.get(&cid).map(|c| c.decoration.clone()) else {
            return;
        };

        // 8. Global shortcuts usable anywhere.
        if self.library.is_config_key(&notation) {
            self.open_settings_editor(cid);
            return;
        }
        if d.binds("navigation", &notation) {
            self.toggle_nav_popup(cid, None, false);
            return;
        }
        if d.binds("vimcp", &notation) {
            self.trigger_vimcp(cid, "vimcp", false, false);
            return;
        }
        if d.binds("vimcp-block", &notation) {
            self.trigger_vimcp(cid, "vimcp-block", true, false);
            return;
        }
        if d.binds("vimcp-terminal", &notation) {
            self.trigger_vimcp(cid, "vimcp-terminal", false, true);
            return;
        }

        let in_prompt = self.clients.get(&cid).is_some_and(|c| {
            c.nav_prompt.is_some()
                || c.pane_prompt.is_some()
                || (self.active_nav_layout_name(cid).is_some_and(|n| {
                    matches!(
                        self.state.layouts.by_name(&n).map(|l| &l.kind),
                        Some(LayoutKind::Search)
                    )
                }) && c.search.editing)
        });

        if !in_prompt {
            if d.binds("panel", &notation) {
                self.toggle_panel_action(cid);
                return;
            }
            if let Some(cname) = d.container_key(&notation) {
                let cname = cname.to_string();
                self.toggle_container(cid, &cname);
                return;
            }
            for (action, kind) in [
                ("direct-tree", "tree"),
                ("direct-fs", "fs"),
                ("direct-list", "list"),
                ("direct-visits", "visits"),
            ] {
                if d.binds(action, &notation) {
                    let tab = self
                        .state
                        .layouts
                        .first_of_kind(kind)
                        .map(|l| l.name.clone())
                        .unwrap_or_else(|| kind.to_string());
                    self.toggle_nav_popup(cid, Some(tab), true);
                    return;
                }
            }
        }

        // 9. Route to active Navigation surface (popup or front container) OR Main Pane View.
        if self.active_nav_layout_name(cid).is_some() {
            self.handle_nav_key(cid, &key, &notation, &d);
        } else {
            self.handle_pane_key(cid, &key, &notation, &d);
        }
    }

    fn is_nav_popup_open(&self, cid: u64) -> bool {
        self.state
            .client(cid)
            .and_then(|cp| cp.navigation.as_ref())
            .is_some_and(|n| n.open)
    }

    /// Returns the name of the Navigation Layout currently receiving input (if popup or container is open).
    fn active_nav_layout_name(&self, cid: u64) -> Option<String> {
        let cp = self.state.client(cid)?;
        if let Some(nav) = &cp.navigation
            && nav.open
        {
            return Some(nav.tab.clone());
        }
        let front = cp.front_overlay()?;
        let container = self.state.containers.named(front)?;
        match &container.shows {
            ContainerShows::Navigation => {
                let tab = cp
                    .navigation
                    .as_ref()
                    .map(|n| n.tab.clone())
                    .unwrap_or_else(|| self.state.layouts.active.clone());
                Some(tab)
            }
            ContainerShows::Layout(name) => Some(name.clone()),
            ContainerShows::Empty => None,
        }
    }

    /// Whether the currently focused navigation surface displays the full tabbed visualization.
    fn active_nav_is_tabbed(&self, cid: u64) -> bool {
        let Some(cp) = self.state.client(cid) else {
            return false;
        };
        if cp.navigation.as_ref().is_some_and(|n| n.open) {
            return true;
        }
        cp.front_overlay()
            .and_then(|name| self.state.containers.named(name))
            .is_some_and(|c| matches!(c.shows, ContainerShows::Navigation))
    }

    fn toggle_nav_popup(&mut self, cid: u64, tab: Option<String>, fullscreen: bool) {
        let target_tab = tab.unwrap_or_else(|| {
            self.state
                .layouts
                .first_of_kind("search")
                .map(|l| l.name.clone())
                .unwrap_or_else(|| self.state.layouts.active.clone())
        });
        let closing = self
            .state
            .client(cid)
            .and_then(|cp| cp.navigation.as_ref())
            .is_some_and(|n| n.open && (!fullscreen || (n.fullscreen && n.tab == target_tab)));
        if closing {
            if let Some(cp) = self.state.client_mut(cid)
                && let Some(nav) = &mut cp.navigation
            {
                nav.open = false;
                nav.fullscreen = false;
            }
            if let Some(c) = self.clients.get_mut(&cid) {
                c.nav_prompt = None;
                c.merge_source = None;
                c.dirty = true;
            }
        } else {
            let current_view = self.state.client(cid).and_then(|cp| cp.view);
            if let Some(cp) = self.state.client_mut(cid) {
                cp.navigation = Some(NavPresence {
                    tab: target_tab.clone(),
                    open: true,
                    fullscreen,
                    focus: current_view,
                });
            }
            self.prepare_nav_tab(cid, &target_tab);
        }
        self.state_dirty = true;
        self.mark_dirty(cid);
    }

    fn toggle_panel_action(&mut self, cid: u64) {
        if let Some(container) = self.state.containers.first_navigation() {
            let name = container.name.clone();
            self.toggle_container(cid, &name);
        } else {
            self.toggle_nav_popup(cid, None, false);
        }
    }

    fn toggle_container(&mut self, cid: u64, name: &str) {
        if self.state.containers.named(name).is_none() {
            self.set_client_message(cid, format!("unknown container {name}"));
            return;
        }
        // Close standalone popup when toggling an edge container.
        if let Some(cp) = self.state.client_mut(cid) {
            if let Some(nav) = &mut cp.navigation {
                nav.open = false;
                nav.fullscreen = false;
            }
            let opened = cp.toggle_overlay(name);
            if opened && let Some(tab) = self.active_nav_layout_name(cid) {
                self.prepare_nav_tab(cid, &tab);
            }
        }
        self.state_dirty = true;
        self.mark_dirty(cid);
    }

    fn open_or_raise_navigation(&mut self, cid: u64) {
        if let Some(container) = self.state.containers.first_navigation() {
            let name = container.name.clone();
            if let Some(cp) = self.state.client_mut(cid) {
                cp.raise_overlay(&name);
            }
            if let Some(tab) = self.active_nav_layout_name(cid) {
                self.prepare_nav_tab(cid, &tab);
            }
            self.state_dirty = true;
            self.mark_dirty(cid);
        } else if !self.is_nav_popup_open(cid) {
            self.toggle_nav_popup(cid, None, false);
        }
    }

    fn prepare_nav_tab(&mut self, cid: u64, tab_name: &str) {
        let Some(layout) = self.state.layouts.by_name(tab_name).cloned() else {
            return;
        };
        let active_pane = self.state.client(cid).and_then(|cp| cp.active_pane);
        let view = self.state.client(cid).and_then(|cp| cp.view);
        if let Some(c) = self.clients.get_mut(&cid) {
            match &layout.kind {
                LayoutKind::Search => {
                    c.search.editing = true;
                    c.search_results = search::matches(&self.state, &self.runtime, &c.search.query);
                    c.search.reset_selection(&c.search_results);
                }
                LayoutKind::Tree { .. } => {
                    let entry = c.tree_cursors.entry(layout.name.clone()).or_default();
                    if entry.0.is_empty()
                        && let Some(v) = view
                        && let Some(p) = nav_tree::find_target_path(&self.state, &layout.name, v)
                    {
                        *entry = p;
                    }
                    nav_tree::normalize_cursor(&self.state, &layout.name, entry);
                }
                LayoutKind::Fs => {
                    if c.fs_cursor.pane_id.is_none()
                        || c.fs_cursor
                            .pane_id
                            .is_some_and(|id| self.state.pane(id).is_none())
                    {
                        c.fs_cursor.pane_id = active_pane;
                        c.fs_cursor.folder = None;
                    }
                }
                LayoutKind::List(_) => {
                    if c.list_focus.is_none() {
                        c.list_focus = view;
                    }
                }
                LayoutKind::Visits(_) => {
                    c.visits_selected = 0;
                }
                LayoutKind::Notifications | LayoutKind::Plugin { .. } => {}
            }
            c.dirty = true;
        }
    }

    fn switch_nav_tab(&mut self, cid: u64, delta: isize) {
        let len = self.state.layouts.items.len();
        if len == 0 {
            return;
        }
        let current = self
            .active_nav_layout_name(cid)
            .unwrap_or_else(|| self.state.layouts.active.clone());
        let idx = self.state.layouts.index_of(&current).unwrap_or(0);
        let next_idx = (idx as isize + delta).rem_euclid(len as isize) as usize;
        let next_name = self.state.layouts.items[next_idx].name.clone();
        self.state.layouts.active = next_name.clone();
        if let Some(cp) = self.state.client_mut(cid) {
            match &mut cp.navigation {
                Some(nav) => nav.tab = next_name.clone(),
                None => {
                    cp.navigation = Some(NavPresence {
                        tab: next_name.clone(),
                        open: false,
                        fullscreen: false,
                        focus: cp.view,
                    });
                }
            }
        }
        self.prepare_nav_tab(cid, &next_name);
        self.state_dirty = true;
        self.mark_dirty(cid);
    }

    fn close_active_nav(&mut self, cid: u64) {
        if let Some(cp) = self.state.client_mut(cid) {
            if cp.navigation.as_ref().is_some_and(|n| n.open) {
                if let Some(nav) = &mut cp.navigation {
                    nav.open = false;
                    nav.fullscreen = false;
                }
            } else {
                cp.overlays.pop();
            }
        }
        if let Some(c) = self.clients.get_mut(&cid) {
            c.nav_prompt = None;
            c.merge_source = None;
            c.dirty = true;
        }
        self.state_dirty = true;
        self.mark_dirty(cid);
    }

    fn handle_nav_key(&mut self, cid: u64, key: &KeyEvent, notation: &str, d: &Decoration) {
        // 1. Inline prompt inside navigation (add / rename).
        if self
            .clients
            .get(&cid)
            .is_some_and(|c| c.nav_prompt.is_some())
        {
            self.handle_nav_prompt_key(cid, key);
            return;
        }

        // 2. Tab switching (`[` / `]` / `Alt+Left` / `Alt+Right`) works EVEN while typing in Search!
        if self.active_nav_is_tabbed(cid) {
            if d.binds("previous-tab", notation) {
                self.switch_nav_tab(cid, -1);
                return;
            }
            if d.binds("next-tab", notation) {
                self.switch_nav_tab(cid, 1);
                return;
            }
        }

        let Some(tab_name) = self.active_nav_layout_name(cid) else {
            return;
        };
        let Some(layout_kind) = self
            .state
            .layouts
            .by_name(&tab_name)
            .map(|l| l.kind.clone())
        else {
            return;
        };

        // 3. Search tab query editing takes literal keys (except Tab / Enter / Esc / Up / Down).
        if matches!(layout_kind, LayoutKind::Search) {
            let editing = self.clients.get(&cid).is_some_and(|c| c.search.editing);
            if editing {
                if d.binds("toggle-focus", notation) {
                    if let Some(c) = self.clients.get_mut(&cid) {
                        c.search.editing = false;
                        c.dirty = true;
                    }
                    return;
                }
                if d.binds("back", notation) {
                    self.close_active_nav(cid);
                    return;
                }
                if d.binds("enter", notation) {
                    let hit = self
                        .clients
                        .get(&cid)
                        .and_then(|c| c.search.hit(&c.search_results).cloned());
                    if let Some(h) = hit {
                        self.open_target_from_nav(cid, h.target);
                    }
                    return;
                }
                if key.code == KeyCode::Down || key.code == KeyCode::Up {
                    let delta = if key.code == KeyCode::Down { 1 } else { -1 };
                    if let Some(c) = self.clients.get_mut(&cid) {
                        c.search.step(0, delta, &c.search_results);
                        c.dirty = true;
                    }
                    return;
                }
                if let Some(c) = self.clients.get_mut(&cid) {
                    if line_input::key(&mut c.search.query, &mut c.search.caret, key) {
                        c.search_results =
                            search::matches(&self.state, &self.runtime, &c.search.query);
                        c.search.reset_selection(&c.search_results);
                    }
                    c.dirty = true;
                }
                return;
            }
        }

        // 4. Help popup (`?`).
        if d.binds("help", notation) {
            if let Some(c) = self.clients.get_mut(&cid) {
                c.help = Some(help::Popup::default());
                c.dirty = true;
            }
            return;
        }

        // 5. Escape: cancel merge -> clear shelf -> close navigation.
        if d.binds("back", notation) {
            if let Some(c) = self.clients.get_mut(&cid) {
                if c.merge_source.take().is_some() {
                    c.dirty = true;
                    return;
                }
                if !c.shelf.is_empty() {
                    c.shelf.clear();
                    c.dirty = true;
                    return;
                }
            }
            self.close_active_nav(cid);
            return;
        }

        // 6. Detach (`q`) & Shutdown (`Q`).
        if d.binds("detach", notation) {
            if let Some(mut c) = self.clients.remove(&cid) {
                c.visit_clock.flush(&mut self.state, Instant::now());
                c.peer.finish(Response::Closed);
            }
            self.state.clients.retain(|cp| cp.id != cid);
            self.state_dirty = true;
            return;
        }
        if d.binds("quit", notation) {
            self.quit = true;
            return;
        }

        // 7. Lua plugin `keys.navigate` handler.
        if self.try_plugin_key(cid, "navigate", notation, &tab_name) {
            return;
        }

        // 8. Jump to Search (`/`).
        if d.binds("search", notation) {
            if matches!(layout_kind, LayoutKind::Search) {
                if let Some(c) = self.clients.get_mut(&cid) {
                    c.search.editing = true;
                    c.dirty = true;
                }
                return;
            } else if let Some(search_tab) = self.state.layouts.first_of_kind("search") {
                let name = search_tab.name.clone();
                let is_tabbed = self.active_nav_is_tabbed(cid);
                if let Some(cp) = self.state.client_mut(cid) {
                    match &mut cp.navigation {
                        Some(nav) => {
                            nav.tab = name.clone();
                            if !is_tabbed {
                                nav.open = true;
                            }
                        }
                        None => {
                            cp.navigation = Some(NavPresence {
                                tab: name.clone(),
                                open: !is_tabbed,
                                fullscreen: false,
                                focus: cp.view,
                            });
                        }
                    }
                }
                self.prepare_nav_tab(cid, &name);
                self.state_dirty = true;
                return;
            }
        }

        // 9. Merge (`m`) works from any layout that hovers a pane!
        if d.binds("split-merge", notation)
            && let Some(pid) = self.hovered_pane_in_nav(cid, &tab_name)
            && let Some(c) = self.clients.get_mut(&cid)
        {
            c.merge_source = Some(pid);
            c.dirty = true;
            return;
        }

        // 10. Common pane operations (`a`, `r`, `s`, `x`) across layouts (plus Tree-specific ops).
        if d.binds("add", notation) {
            if let Some(c) = self.clients.get_mut(&cid) {
                c.nav_prompt = Some(NavPrompt::Add {
                    layout: tab_name,
                    text: String::new(),
                    caret: None,
                });
                c.dirty = true;
            }
            return;
        }
        if d.binds("rename", notation) {
            let initial = self.hovered_rename_initial(cid, &tab_name);
            let pane_id = if matches!(layout_kind, LayoutKind::Tree { .. }) {
                None
            } else {
                self.hovered_pane_in_nav(cid, &tab_name)
            };
            if let Some(c) = self.clients.get_mut(&cid) {
                c.nav_prompt = Some(NavPrompt::Rename {
                    layout: tab_name,
                    pane_id,
                    text: initial,
                    caret: None,
                });
                c.dirty = true;
            }
            return;
        }
        if d.binds("stop", notation) {
            if let Some(pid) = self.hovered_pane_in_nav(cid, &tab_name) {
                self.state.stop_pane(pid);
                self.refresh_search_all();
                self.reconcile_and_save();
            }
            return;
        }

        // 11. Layout-specific dispatch.
        match layout_kind {
            LayoutKind::Search => {
                if d.binds("toggle-focus", notation) {
                    if let Some(c) = self.clients.get_mut(&cid) {
                        c.search.editing = true;
                        c.dirty = true;
                    }
                } else if d.binds("left", notation) {
                    if let Some(c) = self.clients.get_mut(&cid) {
                        c.search.step(-1, 0, &c.search_results);
                        c.dirty = true;
                    }
                } else if d.binds("right", notation) {
                    if let Some(c) = self.clients.get_mut(&cid) {
                        c.search.step(1, 0, &c.search_results);
                        c.dirty = true;
                    }
                } else if d.binds("next", notation) {
                    if let Some(c) = self.clients.get_mut(&cid) {
                        c.search.step(0, 1, &c.search_results);
                        c.dirty = true;
                    }
                } else if d.binds("previous", notation) {
                    if let Some(c) = self.clients.get_mut(&cid) {
                        c.search.step(0, -1, &c.search_results);
                        c.dirty = true;
                    }
                } else if d.binds("enter", notation) {
                    let hit = self
                        .clients
                        .get(&cid)
                        .and_then(|c| c.search.hit(&c.search_results).cloned());
                    if let Some(h) = hit {
                        self.open_target_from_nav(cid, h.target);
                    }
                } else if d.binds("remove", notation)
                    && let Some(pid) = self.hovered_pane_in_nav(cid, &tab_name)
                {
                    self.state.remove_pane(pid);
                    self.refresh_search_all();
                    self.reconcile_and_save();
                }
            }
            LayoutKind::Tree { .. } => {
                self.handle_tree_key(cid, &tab_name, notation, d);
            }
            LayoutKind::Fs => {
                if d.binds("next", notation) {
                    if let Some(c) = self.clients.get_mut(&cid) {
                        nav_fs::step(&self.state, &mut c.fs_cursor, 1);
                        c.dirty = true;
                    }
                } else if d.binds("previous", notation) {
                    if let Some(c) = self.clients.get_mut(&cid) {
                        nav_fs::step(&self.state, &mut c.fs_cursor, -1);
                        c.dirty = true;
                    }
                } else if d.binds("left", notation) {
                    if let Some(c) = self.clients.get_mut(&cid) {
                        nav_fs::outward(&self.state, &mut c.fs_cursor);
                        c.dirty = true;
                    }
                } else if d.binds("right", notation) {
                    if let Some(c) = self.clients.get_mut(&cid) {
                        nav_fs::inward(&self.state, &mut c.fs_cursor);
                        c.dirty = true;
                    }
                } else if d.binds("enter", notation) {
                    let chosen = self
                        .clients
                        .get_mut(&cid)
                        .and_then(|c| nav_fs::enter(&self.state, &mut c.fs_cursor));
                    if let Some(pid) = chosen {
                        let target = self.state.canonical_target(pid);
                        self.open_target_from_nav(cid, target);
                    } else {
                        self.mark_dirty(cid);
                    }
                } else if d.binds("remove", notation)
                    && let Some(pid) = self.hovered_pane_in_nav(cid, &tab_name)
                {
                    self.state.remove_pane(pid);
                    self.refresh_search_all();
                    self.reconcile_and_save();
                }
            }
            LayoutKind::List(mut cfg) => {
                let focus = self.clients.get(&cid).and_then(|c| c.list_focus);
                let table = nav_list::build(&self.state, &cfg, focus);
                if d.binds("next", notation) || d.binds("previous", notation) {
                    let delta = if d.binds("next", notation) { 1 } else { -1 };
                    let next = table
                        .selected
                        .saturating_add_signed(delta)
                        .min(table.rows.len().saturating_sub(1));
                    if let Some(row) = table.rows.get(next)
                        && let Some(c) = self.clients.get_mut(&cid)
                    {
                        c.list_focus = Some(row.target);
                        c.dirty = true;
                    }
                } else if d.binds("sort-cycle", notation) {
                    cfg.sort = cfg.sort.next();
                    self.set_list_cfg(&tab_name, cfg);
                } else if d.binds("sort-reverse", notation) {
                    cfg.direction = cfg.direction.flip();
                    self.set_list_cfg(&tab_name, cfg);
                } else if d.binds("toggle-frame", notation) {
                    cfg.mode = cfg.mode.toggle();
                    self.set_list_cfg(&tab_name, cfg);
                } else if d.binds("reorder-down", notation) || d.binds("reorder-up", notation) {
                    let delta = if d.binds("reorder-down", notation) {
                        1
                    } else {
                        -1
                    };
                    let moved = nav_list::reorder(&self.state, &mut cfg, focus, delta);
                    if let Some(c) = self.clients.get_mut(&cid) {
                        c.list_focus = moved;
                    }
                    self.set_list_cfg(&tab_name, cfg);
                } else if d.binds("unlink", notation) {
                    if let Some(row) = table.rows.get(table.selected) {
                        cfg.order.retain(|t| *t != row.target);
                        self.set_list_cfg(&tab_name, cfg);
                    }
                } else if d.binds("remove", notation) {
                    if let Some(row) = table.rows.get(table.selected) {
                        self.state.remove_pane(row.pane_id);
                        self.refresh_search_all();
                        self.reconcile_and_save();
                    }
                } else if d.binds("enter", notation)
                    && let Some(row) = table.rows.get(table.selected)
                {
                    self.open_target_from_nav(cid, row.target);
                }
            }
            LayoutKind::Visits(mut cfg) => {
                let now = Instant::now();
                let clock = self
                    .clients
                    .get(&cid)
                    .map(|c| c.visit_clock.clone())
                    .unwrap_or_default();
                let rows = nav_visits::ranked(&cfg, &clock, now);
                let sel = self
                    .clients
                    .get(&cid)
                    .map_or(0, |c| c.visits_selected)
                    .min(rows.len().saturating_sub(1));
                if d.binds("toggle-focus", notation) || d.binds("sort-cycle", notation) {
                    cfg.view = cfg.view.next();
                    if let Some(c) = self.clients.get_mut(&cid) {
                        c.visits_selected = 0;
                    }
                    self.set_visits_cfg(&tab_name, cfg);
                } else if d.binds("next", notation) || d.binds("previous", notation) {
                    let delta = if d.binds("next", notation) { 1 } else { -1 };
                    if let Some(c) = self.clients.get_mut(&cid) {
                        c.visits_selected = sel
                            .saturating_add_signed(delta)
                            .min(rows.len().saturating_sub(1));
                        c.dirty = true;
                    }
                } else if d.binds("reorder-down", notation) || d.binds("reorder-up", notation) {
                    let delta = if d.binds("reorder-down", notation) {
                        1
                    } else {
                        -1
                    };
                    let next = nav_visits::reorder_recent(&mut cfg, sel, delta);
                    if let Some(c) = self.clients.get_mut(&cid) {
                        c.visits_selected = next;
                    }
                    self.set_visits_cfg(&tab_name, cfg);
                } else if d.binds("unlink", notation) {
                    if let Some(r) = rows.get(sel) {
                        cfg.recent.retain(|t| *t != r.target);
                        self.set_visits_cfg(&tab_name, cfg);
                    }
                } else if d.binds("remove", notation) {
                    if let Some(r) = rows.get(sel)
                        && let Some(pid) = self.state.resolve_pane(r.target)
                    {
                        self.state.remove_pane(pid);
                        self.refresh_search_all();
                        self.reconcile_and_save();
                    }
                } else if d.binds("enter", notation)
                    && let Some(r) = rows.get(sel)
                {
                    // Entering a frame restores its last focused member pane.
                    if let RefTarget::Frame(fid) = r.target
                        && let Some(member) = cfg.tally(r.target).and_then(|t| t.member)
                        && let Some(frame) = self.state.frame_mut(fid)
                        && frame.contains(member)
                    {
                        frame.active = Some(member);
                    }
                    self.open_target_from_nav(cid, r.target);
                }
            }
            LayoutKind::Notifications => {
                if d.binds("next", notation) {
                    if let Some(c) = self.clients.get_mut(&cid) {
                        c.notices.step(1);
                        c.dirty = true;
                    }
                } else if d.binds("previous", notation) {
                    if let Some(c) = self.clients.get_mut(&cid) {
                        c.notices.step(-1);
                        c.dirty = true;
                    }
                } else if d.binds("enter", notation)
                    && let Some(pid) = self
                        .clients
                        .get(&cid)
                        .and_then(|c| c.notices.selected_pane())
                {
                    let target = self.state.canonical_target(pid);
                    self.open_target_from_nav(cid, target);
                }
            }
            LayoutKind::Plugin { provider } => {
                let cols = self
                    .clients
                    .get(&cid)
                    .and_then(|c| {
                        c.plugins
                            .navigation_layout(&provider, &self.state, &tab_name)
                            .ok()
                            .flatten()
                    })
                    .unwrap_or_default();
                if cols.is_empty() {
                    return;
                }
                if let Some(c) = self.clients.get_mut(&cid) {
                    c.plugin_col = c.plugin_col.min(cols.len() - 1);
                    let row_len = cols[c.plugin_col].items.len();
                    if d.binds("left", notation) {
                        c.plugin_col = c.plugin_col.saturating_sub(1);
                        c.plugin_row = 0;
                    } else if d.binds("right", notation) {
                        c.plugin_col = (c.plugin_col + 1).min(cols.len() - 1);
                        c.plugin_row = 0;
                    } else if d.binds("next", notation) {
                        c.plugin_row = c
                            .plugin_row
                            .saturating_add(1)
                            .min(row_len.saturating_sub(1));
                    } else if d.binds("previous", notation) {
                        c.plugin_row = c.plugin_row.saturating_sub(1);
                    } else if d.binds("enter", notation)
                        && let Some(item) = cols[c.plugin_col].items.get(c.plugin_row)
                    {
                        let target = item.target;
                        self.open_target_from_nav(cid, target);
                        return;
                    }
                    c.dirty = true;
                }
            }
        }
    }

    fn handle_tree_key(&mut self, cid: u64, layout_name: &str, notation: &str, d: &Decoration) {
        let mut cursor = self
            .clients
            .get(&cid)
            .and_then(|c| c.tree_cursors.get(layout_name).cloned())
            .unwrap_or_default();
        nav_tree::normalize_cursor(&self.state, layout_name, &mut cursor);

        if d.binds("next", notation) {
            nav_tree::step_vertical(&mut self.state, layout_name, &mut cursor, 1);
            self.state_dirty = true;
        } else if d.binds("previous", notation) {
            nav_tree::step_vertical(&mut self.state, layout_name, &mut cursor, -1);
            self.state_dirty = true;
        } else if d.binds("left", notation) {
            nav_tree::step_left(&self.state, layout_name, &mut cursor);
        } else if d.binds("right", notation) {
            nav_tree::step_right(&mut self.state, layout_name, &mut cursor);
            self.state_dirty = true;
        } else if d.binds("group-start", notation) {
            nav_tree::jump_start(&self.state, layout_name, &mut cursor);
        } else if d.binds("group-end", notation) {
            nav_tree::jump_end(&mut self.state, layout_name, &mut cursor);
            self.state_dirty = true;
        } else if d.binds("reorder-down", notation) {
            if nav_tree::reorder(&mut self.state, layout_name, &mut cursor, 1) {
                self.state_dirty = true;
            }
        } else if d.binds("reorder-up", notation) {
            if nav_tree::reorder(&mut self.state, layout_name, &mut cursor, -1) {
                self.state_dirty = true;
            }
        } else if d.binds("select", notation) {
            if !cursor.0.is_empty()
                && let Some(c) = self.clients.get_mut(&cid)
            {
                c.shelf.toggle_select(layout_name, cursor.clone());
            }
        } else if d.binds("cut", notation) {
            if !cursor.0.is_empty()
                && let Some(c) = self.clients.get_mut(&cid)
            {
                c.shelf.mark(layout_name, cursor.clone(), ShelfMode::Cut);
            }
        } else if d.binds("copy-ref", notation) {
            if !cursor.0.is_empty()
                && let Some(c) = self.clients.get_mut(&cid)
            {
                c.shelf
                    .mark(layout_name, cursor.clone(), ShelfMode::CopyRef);
            }
        } else if d.binds("clone", notation) {
            if !cursor.0.is_empty()
                && let Some(c) = self.clients.get_mut(&cid)
            {
                c.shelf
                    .mark(layout_name, cursor.clone(), ShelfMode::ClonePane);
            }
        } else if d.binds("paste-after", notation) || d.binds("paste-before", notation) {
            let before = d.binds("paste-before", notation);
            let mut shelf = self
                .clients
                .get(&cid)
                .map(|c| c.shelf.clone())
                .unwrap_or_default();
            match nav_tree::paste(
                &mut self.state,
                layout_name,
                &mut cursor,
                &mut shelf,
                before,
            ) {
                Ok(msg) => {
                    if let Some(c) = self.clients.get_mut(&cid) {
                        c.shelf = shelf;
                    }
                    self.set_client_message(cid, msg);
                    self.refresh_search_all();
                    self.reconcile_and_save();
                }
                Err(err) => self.set_client_message(cid, err),
            }
        } else if d.binds("unlink", notation) {
            match nav_tree::unlink(&mut self.state, layout_name, &mut cursor) {
                Ok(msg) => {
                    self.set_client_message(cid, msg);
                    self.refresh_search_all();
                    self.reconcile_and_save();
                }
                Err(err) => self.set_client_message(cid, err),
            }
        } else if d.binds("remove", notation) {
            match nav_tree::delete_hovered(&mut self.state, layout_name, &mut cursor) {
                Ok(msg) => {
                    self.set_client_message(cid, msg);
                    self.refresh_search_all();
                    self.reconcile_and_save();
                }
                Err(err) => self.set_client_message(cid, err),
            }
        } else if d.binds("enter", notation)
            && let Some(target) = nav_tree::hovered_target(&self.state, layout_name, &cursor)
        {
            if let Some(c) = self.clients.get_mut(&cid) {
                c.tree_cursors.insert(layout_name.to_string(), cursor);
            }
            self.open_target_from_nav(cid, target);
            return;
        }

        if let Some(c) = self.clients.get_mut(&cid) {
            c.tree_cursors.insert(layout_name.to_string(), cursor);
            c.dirty = true;
        }
        if self.state_dirty {
            self.reconcile_and_save();
        }
    }

    fn handle_nav_prompt_key(&mut self, cid: u64, key: &KeyEvent) {
        let Some(mut prompt) = self.clients.get_mut(&cid).and_then(|c| c.nav_prompt.take()) else {
            return;
        };
        match key.code {
            KeyCode::Esc => {
                // In `tree`, Esc during Add accepts automatic names (`group-N` / `pane-N`).
                if let NavPrompt::Add { layout, .. } = prompt
                    && matches!(
                        self.state.layouts.by_name(&layout).map(|l| &l.kind),
                        Some(LayoutKind::Tree { .. })
                    )
                {
                    let cwd = self.hovered_cwd(cid, &layout);
                    let mut cursor = self
                        .clients
                        .get(&cid)
                        .and_then(|c| c.tree_cursors.get(&layout).cloned())
                        .unwrap_or_default();
                    if let Ok(pid) = nav_tree::add_at(
                        &mut self.state,
                        &layout,
                        &mut cursor,
                        None,
                        &self.shell,
                        cwd,
                    ) {
                        if let Some(c) = self.clients.get_mut(&cid) {
                            c.tree_cursors.insert(layout, cursor);
                        }
                        self.trigger_pane_created(pid, Some(cid));
                        self.refresh_search_all();
                        self.reconcile_and_save();
                    }
                }
                self.mark_dirty(cid);
            }
            KeyCode::Enter => {
                match prompt {
                    NavPrompt::Add { layout, text, .. } => {
                        let name = (!text.trim().is_empty()).then(|| text.trim().to_string());
                        let cwd = self.hovered_cwd(cid, &layout);
                        let pid = if matches!(
                            self.state.layouts.by_name(&layout).map(|l| &l.kind),
                            Some(LayoutKind::Tree { .. })
                        ) {
                            let mut cursor = self
                                .clients
                                .get(&cid)
                                .and_then(|c| c.tree_cursors.get(&layout).cloned())
                                .unwrap_or_default();
                            match nav_tree::add_at(
                                &mut self.state,
                                &layout,
                                &mut cursor,
                                name,
                                &self.shell,
                                cwd,
                            ) {
                                Ok(id) => {
                                    if let Some(c) = self.clients.get_mut(&cid) {
                                        c.tree_cursors.insert(layout, cursor);
                                    }
                                    Some(id)
                                }
                                Err(err) => {
                                    self.set_client_message(cid, err);
                                    None
                                }
                            }
                        } else {
                            Some(self.state.create_pane(
                                name,
                                self.shell.clone(),
                                Vec::new(),
                                cwd,
                                true,
                            ))
                        };
                        if let Some(pid) = pid {
                            self.trigger_pane_created(pid, Some(cid));
                            self.refresh_search_all();
                            self.reconcile_and_save();
                        }
                    }
                    NavPrompt::Rename {
                        layout,
                        pane_id,
                        text,
                        ..
                    } => {
                        let res = if let Some(pid) = pane_id {
                            self.state.rename_pane(pid, &text)
                        } else {
                            let cursor = self
                                .clients
                                .get(&cid)
                                .and_then(|c| c.tree_cursors.get(&layout).cloned())
                                .unwrap_or_default();
                            nav_tree::rename_at(&mut self.state, &layout, &cursor, &text)
                        };
                        if let Err(err) = res {
                            self.set_client_message(cid, err);
                        } else {
                            self.refresh_search_all();
                            self.reconcile_and_save();
                        }
                    }
                }
                self.mark_dirty(cid);
            }
            _ => {
                match &mut prompt {
                    NavPrompt::Add { text, caret, .. } | NavPrompt::Rename { text, caret, .. } => {
                        line_input::key(text, caret, key);
                    }
                }
                if let Some(c) = self.clients.get_mut(&cid) {
                    c.nav_prompt = Some(prompt);
                    c.dirty = true;
                }
            }
        }
    }

    fn open_target_from_nav(&mut self, cid: u64, target: RefTarget) {
        // If a merge source is marked (`m` then `Enter`), merge instead of just focusing!
        if let Some(source) = self
            .clients
            .get_mut(&cid)
            .and_then(|c| c.merge_source.take())
        {
            match self.state.merge_pane(source, target) {
                Ok((fid, active_pid)) => {
                    self.focus_client(cid, RefTarget::Frame(fid), true);
                    if let Some(cp) = self.state.client_mut(cid) {
                        cp.active_pane = Some(active_pid);
                    }
                    self.close_active_nav(cid);
                    self.reconcile_and_save();
                    self.sync_pane_sizes(cid);
                }
                Err(err) => {
                    self.set_client_message(cid, err);
                    self.mark_dirty(cid);
                }
            }
            return;
        }
        // Restart stopped/exited pane when opened via Enter from navigation.
        if let Some(pid) = self.state.resolve_pane(target)
            && self
                .state
                .pane(pid)
                .is_some_and(|p| p.status != Status::Running)
        {
            self.state.restart_pane(pid);
        }
        self.focus_client(cid, target, true);
        self.close_active_nav(cid);
        self.reconcile_and_save();
        self.sync_pane_sizes(cid);
    }

    fn focus_client(&mut self, cid: u64, target: RefTarget, record_visit: bool) {
        let resolved = match target {
            RefTarget::Pane(pid) => {
                if let Some(f) = self.state.frame_of_pane(pid) {
                    (RefTarget::Frame(f.id), Some(pid))
                } else {
                    (RefTarget::Pane(pid), Some(pid))
                }
            }
            RefTarget::Frame(fid) => {
                let active = self.state.frame(fid).map(crate::state::Frame::active_pane);
                (RefTarget::Frame(fid), active)
            }
        };
        let old_pane = self.state.client(cid).and_then(|cp| cp.active_pane);
        if let Some(cp) = self.state.client_mut(cid) {
            cp.view = Some(resolved.0);
            cp.active_pane = resolved.1;
        }
        if let (RefTarget::Frame(fid), Some(pid)) = resolved
            && let Some(frame) = self.state.frame_mut(fid)
        {
            frame.active = Some(pid);
        }
        if old_pane != resolved.1 {
            if let Some(old) = old_pane {
                self.runtime.focus(old, false);
            }
            if let Some(new) = resolved.1 {
                self.runtime.focus(new, true);
            }
        }
        if record_visit && let Some(c) = self.clients.get_mut(&cid) {
            c.fullscreen = false;
            c.visit_clock
                .record(&mut self.state, resolved.1, Instant::now());
            c.dirty = true;
        }
        self.state_dirty = true;
    }

    fn handle_pane_key(&mut self, cid: u64, key: &KeyEvent, notation: &str, d: &Decoration) {
        // 1. Inline pane prompt (`Ctrl+Alt+P` then `r` / `x`).
        if let Some(mut prompt) = self
            .clients
            .get_mut(&cid)
            .and_then(|c| c.pane_prompt.take())
        {
            match &mut prompt {
                PanePrompt::Rename {
                    pane_id,
                    text,
                    caret,
                } => match key.code {
                    KeyCode::Esc => {}
                    KeyCode::Enter => {
                        if let Err(err) = self.state.rename_pane(*pane_id, text) {
                            self.set_client_message(cid, err);
                        } else {
                            self.refresh_search_all();
                            self.reconcile_and_save();
                        }
                    }
                    _ => {
                        line_input::key(text, caret, key);
                        if let Some(c) = self.clients.get_mut(&cid) {
                            c.pane_prompt = Some(prompt);
                        }
                    }
                },
                PanePrompt::Delete { pane_id } => match key.code {
                    KeyCode::Esc => {}
                    KeyCode::Enter => {
                        self.state.remove_pane(*pane_id);
                        self.refresh_search_all();
                        self.reconcile_and_save();
                    }
                    _ => {
                        if let Some(c) = self.clients.get_mut(&cid) {
                            c.pane_prompt = Some(prompt);
                        }
                    }
                },
            }
            self.mark_dirty(cid);
            return;
        }

        // 2. Split prefix (`Ctrl+Alt+P` then `s`/`v`/`h`/`j`/`k`/`l`/arrows/`r`/`x`/`y`).
        if self.clients.get(&cid).is_some_and(|c| c.split_prefix) {
            if let Some(c) = self.clients.get_mut(&cid) {
                c.split_prefix = false;
                c.dirty = true;
            }
            let Some(pid) = self.state.client(cid).and_then(|cp| cp.active_pane) else {
                return;
            };
            match key.code {
                KeyCode::Char('s') => {
                    if let Ok((fid, new_id)) =
                        self.state.split_pane(pid, Axis::Horizontal, &self.shell)
                    {
                        self.focus_client(cid, RefTarget::Frame(fid), false);
                        if let Some(cp) = self.state.client_mut(cid) {
                            cp.active_pane = Some(new_id);
                        }
                        self.trigger_pane_created(new_id, Some(cid));
                        self.reconcile_and_save();
                        self.sync_pane_sizes(cid);
                    }
                }
                KeyCode::Char('v') => {
                    if let Ok((fid, new_id)) =
                        self.state.split_pane(pid, Axis::Vertical, &self.shell)
                    {
                        self.focus_client(cid, RefTarget::Frame(fid), false);
                        if let Some(cp) = self.state.client_mut(cid) {
                            cp.active_pane = Some(new_id);
                        }
                        self.trigger_pane_created(new_id, Some(cid));
                        self.reconcile_and_save();
                        self.sync_pane_sizes(cid);
                    }
                }
                KeyCode::Char('h') | KeyCode::Left => self.focus_split_neighbor(cid, pid, -1, 0),
                KeyCode::Char('l') | KeyCode::Right => self.focus_split_neighbor(cid, pid, 1, 0),
                KeyCode::Char('k') | KeyCode::Up => self.focus_split_neighbor(cid, pid, 0, -1),
                KeyCode::Char('j') | KeyCode::Down => self.focus_split_neighbor(cid, pid, 0, 1),
                KeyCode::Char('r') => {
                    let initial = self
                        .state
                        .pane(pid)
                        .and_then(|p| p.name.clone())
                        .unwrap_or_default();
                    if let Some(c) = self.clients.get_mut(&cid) {
                        c.pane_prompt = Some(PanePrompt::Rename {
                            pane_id: pid,
                            text: initial,
                            caret: None,
                        });
                    }
                }
                KeyCode::Char('x') => {
                    if let Some(c) = self.clients.get_mut(&cid) {
                        c.pane_prompt = Some(PanePrompt::Delete { pane_id: pid });
                    }
                }
                KeyCode::Char('y') => {
                    if let Some(pi) = self
                        .state
                        .pane(pid)
                        .and_then(|p| p.pi_session.as_ref())
                        .filter(|pi| self.state.activities.tracks_pi(&pi.command))
                        .cloned()
                    {
                        self.copy_pi_session(cid, &pi.id);
                    } else {
                        self.set_client_message(cid, "no saved Pi session on this pane".into());
                    }
                }
                _ => {}
            }
            return;
        }

        // 3. Split & scroll & mode actions.
        if d.binds("split", notation) {
            if let Some(c) = self.clients.get_mut(&cid) {
                c.split_prefix = true;
                c.dirty = true;
            }
            return;
        }
        if d.binds("split-fullscreen", notation) {
            if let Some(c) = self.clients.get_mut(&cid) {
                c.fullscreen = !c.fullscreen;
                c.dirty = true;
            }
            self.sync_pane_sizes(cid);
            return;
        }
        if d.binds("split-detach", notation) {
            if let Some(pid) = self.state.client(cid).and_then(|cp| cp.active_pane)
                && self.state.detach_split(pid).unwrap_or(false)
            {
                self.focus_client(cid, RefTarget::Pane(pid), true);
                self.reconcile_and_save();
                self.sync_pane_sizes(cid);
            }
            return;
        }
        if d.binds("scroll-up", notation) || d.binds("scroll-down", notation) {
            let up = d.binds("scroll-up", notation);
            if let Some(pid) = self.state.client(cid).and_then(|cp| cp.active_pane) {
                self.scroll_pane(cid, pid, Scroll::Page { up });
            }
            return;
        }
        if d.binds("send-escape", notation) {
            if let Some(pid) = self.state.client(cid).and_then(|cp| cp.active_pane) {
                let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
                let bytes = keys::encode(&esc, self.runtime.keys(pid));
                self.runtime.write(pid, &bytes);
            }
            return;
        }

        let insert = self.clients.get(&cid).is_some_and(|c| c.insert_mode);
        if insert && d.binds("normal", notation) {
            if let Some(c) = self.clients.get_mut(&cid) {
                c.insert_mode = false;
                c.dirty = true;
            }
            return;
        }
        if !insert {
            if d.binds("insert", notation) {
                if let Some(c) = self.clients.get_mut(&cid) {
                    c.insert_mode = true;
                    c.dirty = true;
                }
                return;
            }
            if d.binds("help", notation) {
                if let Some(c) = self.clients.get_mut(&cid) {
                    c.help = Some(help::Popup::default());
                    c.dirty = true;
                }
                return;
            }
            if self.try_plugin_key(cid, "view", notation, &self.state.layouts.active.clone()) {
                return;
            }
        }

        // 4. Restart stopped/exited focused pane on `restart` (`Enter`).
        let Some(pid) = self.state.client(cid).and_then(|cp| cp.active_pane) else {
            return;
        };
        if self
            .state
            .pane(pid)
            .is_some_and(|p| p.status != Status::Running)
            && d.binds("restart", notation)
        {
            self.state.restart_pane(pid);
            self.reconcile_and_save();
            self.sync_pane_sizes(cid);
            return;
        }

        // 5. In Insert mode, forward key to focused pane PTY!
        if insert {
            if let Some(c) = self.clients.get_mut(&cid) {
                c.scrolls.remove(&pid);
                c.dirty = true;
            }
            let prev_typer = self.last_typed_by.insert(pid, cid);
            if prev_typer != Some(cid) {
                if let Some(pal) = self.clients.get(&cid).map(|c| c.palette.clone())
                    && (pal.scheme.is_some() || !pal.colors.is_empty())
                {
                    self.runtime.paint(&pal);
                }
                self.sync_pane_sizes(cid);
            }
            let bytes = keys::encode(key, self.runtime.keys(pid));
            self.runtime.write(pid, &bytes);
        }
    }

    fn focus_split_neighbor(&mut self, cid: u64, from_pane: u64, dx: i32, dy: i32) {
        let neighbor = self
            .clients
            .get(&cid)
            .and_then(|c| c.last_scene.neighbor(from_pane, dx, dy));
        if let Some(next_pid) = neighbor {
            let target = self.state.canonical_target(next_pid);
            self.focus_client(cid, target, true);
            if let Some(cp) = self.state.client_mut(cid) {
                cp.active_pane = Some(next_pid);
            }
            if let RefTarget::Frame(fid) = target
                && let Some(f) = self.state.frame_mut(fid)
            {
                f.active = Some(next_pid);
            }
            self.reconcile_and_save();
        }
    }

    fn scroll_pane(&mut self, cid: u64, pane_id: u64, scroll: Scroll) {
        let height = self
            .clients
            .get(&cid)
            .and_then(|c| {
                c.last_scene
                    .panes
                    .iter()
                    .find(|p| p.pane_id == pane_id)
                    .map(|s| c.last_scene.chrome(s).body.height)
            })
            .unwrap_or_else(|| self.clients.get(&cid).map_or(24, |c| c.size.0));
        let mark = self
            .clients
            .get(&cid)
            .and_then(|c| c.scrolls.get(&pane_id).copied());
        let next = self.runtime.scroll(pane_id, height, mark, scroll);
        if let Some(c) = self.clients.get_mut(&cid) {
            match next {
                Some(m) => {
                    c.scrolls.insert(pane_id, m);
                }
                None => {
                    c.scrolls.remove(&pane_id);
                }
            }
            c.dirty = true;
        }
    }

    fn handle_mouse(&mut self, cid: u64, mouse: MouseEvent) {
        let p = Position::new(mouse.column, mouse.row);
        let screen = self
            .clients
            .get(&cid)
            .map_or(Rect::ZERO, |c| Rect::new(0, 0, c.size.1, c.size.0));
        if let Some(c) = self.clients.get_mut(&cid) {
            c.pointer = Some(p);
        }

        // Handle active drags first!
        match mouse.kind {
            MouseEventKind::Drag(MouseButton::Left) => {
                if let Some(c) = self.clients.get_mut(&cid)
                    && let Some(drag) = &mut c.drag
                {
                    match drag {
                        DragState::Container { name } => {
                            let name = name.clone();
                            if let Some(container) = self.state.containers.named_mut(&name) {
                                let pct = container.percent_at(screen, p);
                                container.set_percent(pct);
                                c.dirty = true;
                            }
                            return;
                        }
                        DragState::Split { grip } => {
                            let share = grip.share_at(p);
                            let div = grip.divider;
                            if self.state.resize_split(div, share) {
                                c.dirty = true;
                            }
                            return;
                        }
                        DragState::Select {
                            visual,
                            target,
                            pointer,
                        } => {
                            *pointer = p;
                            match target.as_ref() {
                                CopyTarget::Screen(buf) => visual.point(p, buf.area),
                                CopyTarget::Terminal { snapshot, .. } => {
                                    visual.point(snapshot.point(p), snapshot.bounds());
                                }
                            }
                            c.dirty = true;
                            return;
                        }
                    }
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                if let Some(drag) = self.clients.get_mut(&cid).and_then(|c| c.drag.take()) {
                    match drag {
                        DragState::Container { .. } | DragState::Split { .. } => {
                            self.reconcile_and_save();
                            self.sync_pane_sizes(cid);
                            self.mark_all_dirty();
                        }
                        DragState::Select { visual, target, .. } => {
                            let (copied, bookmark_update) = match target.as_ref() {
                                CopyTarget::Screen(buf) => (visual.text(buf), None),
                                CopyTarget::Terminal { pane_id, snapshot } => (
                                    snapshot.text(&visual),
                                    snapshot.bookmark().map(|b| (*pane_id, b)),
                                ),
                            };
                            if let Some((pid, bm)) = bookmark_update
                                && let Some(c) = self.clients.get_mut(&cid)
                            {
                                match bm {
                                    Some(m) => {
                                        c.scrolls.insert(pid, m);
                                    }
                                    None => {
                                        c.scrolls.remove(&pid);
                                    }
                                }
                            }
                            if let Some(text) = copied
                                && !text.is_empty()
                                && let Some(c) = self.clients.get_mut(&cid)
                            {
                                c.extra_out.extend(visual::clipboard(&text));
                                c.dirty = true;
                            }
                            self.mark_dirty(cid);
                        }
                    }
                    return;
                }
            }
            MouseEventKind::Moved => {
                self.update_hover_cursor(cid, screen, p);
                return;
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let up = matches!(mouse.kind, MouseEventKind::ScrollUp);
                if let Some(c) = self.clients.get_mut(&cid)
                    && let Some(v) = &mut c.vimcp
                {
                    if let CopyTarget::Terminal { snapshot, .. } = &mut v.target {
                        let step = if up { -3 } else { 3 };
                        if snapshot.scroll(step) {
                            v.visual.step(0, step, snapshot.bounds());
                            c.dirty = true;
                        }
                    }
                    return;
                }
                if self.active_nav_layout_name(cid).is_none()
                    && let Some(shown) = self
                        .clients
                        .get(&cid)
                        .and_then(|c| c.last_scene.pane_at(p).cloned())
                {
                    let chrome = self.clients[&cid].last_scene.chrome(&shown);
                    if chrome.body.contains(p) {
                        let rel = (p.x - chrome.body.x, p.y - chrome.body.y);
                        self.scroll_pane(cid, shown.pane_id, Scroll::Wheel { up, at: rel });
                    }
                }
                return;
            }
            MouseEventKind::Down(MouseButton::Left) => {}
            _ => return,
        }

        // Left button down:
        // 1. Toast click?
        if let Some(toast) = self.clients.get(&cid).and_then(|c| c.notices.current())
            && toast.area(screen).contains(p)
        {
            let src = toast.source_pane;
            if let Some(c) = self.clients.get_mut(&cid) {
                c.notices.dismiss();
                c.dirty = true;
            }
            if let Some(pid) = src {
                let target = self.state.canonical_target(pid);
                self.focus_client(cid, target, true);
                self.reconcile_and_save();
            }
            return;
        }

        // 2. Pi session badge click (copies ID without changing focus!).
        if let Some(id) = self.clients.get(&cid).and_then(|c| {
            c.badge_hits
                .iter()
                .rev()
                .find(|(r, _)| r.contains(p))
                .map(|(_, id)| id.clone())
        }) {
            self.copy_pi_session(cid, &id);
            return;
        }

        // 3. Container inner-edge drag (topmost container wins!).
        if let Some(overlays) = self.state.client(cid).map(|cp| cp.overlays.clone()) {
            for (container, area) in self
                .state
                .containers
                .areas(screen, &overlays)
                .into_iter()
                .rev()
            {
                if container.grip(area, p) {
                    let name = container.name.clone();
                    if let Some(c) = self.clients.get_mut(&cid) {
                        c.drag = Some(DragState::Container { name });
                        c.dirty = true;
                    }
                    return;
                }
            }
        }

        // 4. Plain view: split divider drag, pane focus click, or drag-to-copy!
        let nav_open = self.active_nav_layout_name(cid).is_some();
        if !nav_open {
            if let Some(grip) = self
                .clients
                .get(&cid)
                .and_then(|c| c.last_scene.grip_at(p).copied())
            {
                if let Some(c) = self.clients.get_mut(&cid) {
                    c.drag = Some(DragState::Split { grip });
                    c.dirty = true;
                }
                return;
            }
            if let Some(shown) = self
                .clients
                .get(&cid)
                .and_then(|c| c.last_scene.pane_at(p).cloned())
            {
                let chrome = self.clients[&cid].last_scene.chrome(&shown);
                if chrome.title.contains(p) {
                    // Clicking pane frame/title focuses that pane.
                    let target = self.state.canonical_target(shown.pane_id);
                    self.focus_client(cid, target, true);
                    if let Some(cp) = self.state.client_mut(cid) {
                        cp.active_pane = Some(shown.pane_id);
                    }
                    self.reconcile_and_save();
                    return;
                }
                if chrome.body.contains(p) {
                    // Start mouse drag selection (and focus pane if clicked inside a split!).
                    if self.state.client(cid).and_then(|cp| cp.active_pane) != Some(shown.pane_id) {
                        let target = self.state.canonical_target(shown.pane_id);
                        self.focus_client(cid, target, true);
                        if let Some(cp) = self.state.client_mut(cid) {
                            cp.active_pane = Some(shown.pane_id);
                        }
                    }
                    if let Some(screen_ref) = self.runtime.screen(shown.pane_id) {
                        let mark = self.clients[&cid].scrolls.get(&shown.pane_id).copied();
                        let snap = Snapshot::capture(screen_ref, chrome.body, mark);
                        let pos = snap.point(p);
                        let mut vis = Visual::new(pos);
                        vis.select(false);
                        if let Some(c) = self.clients.get_mut(&cid) {
                            c.drag = Some(DragState::Select {
                                visual: vis,
                                target: Box::new(CopyTarget::Terminal {
                                    pane_id: shown.pane_id,
                                    snapshot: Box::new(snap),
                                }),
                                pointer: p,
                            });
                            c.dirty = true;
                        }
                        return;
                    }
                }
            }
        }

        // 5. Fallback: screen buffer drag-to-copy over overlays or Vimcp!
        if let Some(c) = self.clients.get_mut(&cid)
            && let Some(render) = &c.peer.render
        {
            let buf = render.cells().clone();
            let mut vis = Visual::new(p);
            vis.point(p, buf.area);
            vis.select(false);
            c.drag = Some(DragState::Select {
                visual: vis,
                target: Box::new(CopyTarget::Screen(buf)),
                pointer: p,
            });
            c.dirty = true;
        }
    }

    fn update_hover_cursor(&mut self, cid: u64, screen: Rect, p: Position) {
        let mut shape = "default";
        if let Some(c) = self.clients.get(&cid) {
            if c.badge_hits.iter().any(|(r, _)| r.contains(p)) {
                shape = "pointer";
            } else if let Some(cp) = self.state.client(cid) {
                for (container, area) in self
                    .state
                    .containers
                    .areas(screen, &cp.overlays)
                    .into_iter()
                    .rev()
                {
                    if container.grip(area, p) {
                        shape = match container.resize_axis() {
                            Axis::Horizontal => "ns-resize",
                            Axis::Vertical => "ew-resize",
                        };
                        break;
                    }
                }
                if shape == "default"
                    && let Some(grip) = c.last_scene.grip_at(p)
                {
                    shape = match grip.axis {
                        Axis::Horizontal => "ns-resize",
                        Axis::Vertical => "ew-resize",
                    };
                }
            }
        }
        if let Some(c) = self.clients.get_mut(&cid)
            && c.cursor_shape != shape
        {
            c.cursor_shape = shape;
            c.extra_out
                .extend(format!("\x1b]22;{shape}\x07").into_bytes());
            c.dirty = true;
        }
    }

    fn trigger_vimcp(&mut self, cid: u64, event: &str, block: bool, terminal_mode: bool) {
        if !self
            .state
            .activities
            .has_builtin(event, |b| matches!(b, Builtin::Vimcp))
        {
            return;
        }
        // Run any external scripts routed on this vimcp event as well.
        let active_pane = self.state.client(cid).and_then(|cp| cp.active_pane);
        self.run_script_activities(event, active_pane, None);

        let Some(c) = self.clients.get_mut(&cid) else {
            return;
        };
        if let Some(existing) = &mut c.vimcp {
            existing.visual.select(block);
            c.dirty = true;
            return;
        }
        let session = if terminal_mode
            && let Some(pid) = active_pane
            && let Some(screen_ref) = self.runtime.screen(pid)
            && let Some(shown) = c.last_scene.panes.iter().find(|s| s.pane_id == pid)
        {
            let body = c.last_scene.chrome(shown).body;
            let mark = c.scrolls.get(&pid).copied();
            let snap = Snapshot::capture(screen_ref, body, mark);
            let mut vis = Visual::new(Position::new(0, snap.top));
            if block {
                vis.select(true);
            }
            VimcpSession {
                visual: vis,
                target: CopyTarget::Terminal {
                    pane_id: pid,
                    snapshot: Box::new(snap),
                },
            }
        } else {
            let Some(render) = &c.peer.render else {
                return;
            };
            let buf = render.cells().clone();
            let mut vis = Visual::new(Position::new(buf.area.x, buf.area.y));
            if block {
                vis.select(true);
            }
            VimcpSession {
                visual: vis,
                target: CopyTarget::Screen(buf),
            }
        };
        c.vimcp = Some(session);
        c.dirty = true;
    }

    fn handle_vimcp_key(&mut self, cid: u64, key: &KeyEvent, notation: &str) {
        let Some(d) = self.clients.get(&cid).map(|c| c.decoration.clone()) else {
            return;
        };
        if d.binds("help", notation) {
            if let Some(c) = self.clients.get_mut(&cid) {
                c.help = Some(help::Popup::default());
                c.dirty = true;
            }
            return;
        }
        let Some(c) = self.clients.get_mut(&cid) else {
            return;
        };
        let Some(v) = &mut c.vimcp else {
            return;
        };
        let bounds = match &v.target {
            CopyTarget::Screen(buf) => buf.area,
            CopyTarget::Terminal { snapshot, .. } => snapshot.bounds(),
        };
        if d.binds("back", notation) {
            if !v.visual.cancel() {
                c.vimcp = None;
            }
        } else if d.binds("select-text", notation) {
            v.visual.select(false);
        } else if d.binds("select-block", notation) {
            v.visual.select(true);
        } else if d.binds("copy-text", notation) {
            let text = match &v.target {
                CopyTarget::Screen(buf) => v.visual.text(buf),
                CopyTarget::Terminal { snapshot, .. } => snapshot.text(&v.visual),
            };
            if let Some(text) = text {
                c.extra_out.extend(visual::clipboard(&text));
                if let Some(cp) = self.state.client_mut(cid) {
                    cp.message = Some("copied to clipboard".into());
                }
            }
            c.vimcp = None;
        } else if d.binds("left", notation) {
            v.visual.step(-1, 0, bounds);
        } else if d.binds("right", notation) {
            v.visual.step(1, 0, bounds);
        } else if d.binds("previous", notation) {
            v.visual.step(0, -1, bounds);
        } else if d.binds("next", notation) {
            v.visual.step(0, 1, bounds);
        } else if d.binds("scroll-up", notation) || d.binds("scroll-down", notation) {
            let up = d.binds("scroll-up", notation);
            if let CopyTarget::Terminal { snapshot, .. } = &mut v.target {
                let page =
                    i16::try_from(snapshot.area.height.saturating_sub(1).max(1)).unwrap_or(1);
                let step = if up { -page } else { page };
                snapshot.scroll(step);
                v.visual.step(0, step, bounds);
            }
        } else if key.code == KeyCode::Home {
            v.visual
                .point(Position::new(bounds.x, v.visual.cursor.y), bounds);
        } else if key.code == KeyCode::End {
            v.visual.point(
                Position::new(bounds.right().saturating_sub(1), v.visual.cursor.y),
                bounds,
            );
        }
        if let Some(v) = &mut c.vimcp
            && let CopyTarget::Terminal { snapshot, .. } = &mut v.target
        {
            snapshot.reveal(v.visual.cursor);
        }
        c.dirty = true;
    }

    fn copy_pi_session(&mut self, cid: u64, id: &str) {
        if let Some(c) = self.clients.get_mut(&cid) {
            c.extra_out.extend(visual::clipboard(id));
            c.pi_tip = Some((id.to_string(), Instant::now() + PI_TIP_DURATION));
            c.dirty = true;
        }
    }

    fn open_settings_editor(&mut self, cid: u64) {
        let Some(size) = self.clients.get(&cid).map(|c| c.size) else {
            return;
        };
        let edit = match self.library.edit() {
            Ok(e) => e,
            Err(err) => {
                self.set_client_message(cid, err);
                return;
            }
        };
        let (program, args) =
            match config::editor_command(self.library.editor(), &self.config_root, &edit.path) {
                Ok(cmd) => cmd,
                Err(err) => {
                    self.set_client_message(cid, err);
                    return;
                }
            };
        let mut rt = Runtime::new(self.events.clone(), size);
        let pane = Pane {
            id: EDITOR_PANE_ID,
            command: program,
            args,
            cwd: Some(self.config_root.display().to_string()),
            ..Pane::default()
        };
        if let Err(err) = rt.spawn(&pane) {
            self.set_client_message(cid, format!("editor failed: {err}"));
            return;
        }
        if let Some(c) = self.clients.get_mut(&cid) {
            c.editor = Some(SettingsEditor { edit, runtime: rt });
            c.dirty = true;
        }
    }

    fn handle_editor_exit(&mut self, pane_id: u64, generation: u64) {
        let ids: Vec<u64> = self.clients.keys().copied().collect();
        for cid in ids {
            let exited = self
                .clients
                .get_mut(&cid)
                .and_then(|c| c.editor.as_mut())
                .is_some_and(|ed| ed.runtime.exited(pane_id, generation));
            if !exited {
                continue;
            }
            let Some(mut ed) = self.clients.get_mut(&cid).and_then(|c| c.editor.take()) else {
                continue;
            };
            ed.runtime.shutdown();
            match ed.edit.text() {
                Ok(Some(text)) => match self.library.edited(&ed.edit, text).and_then(|p| {
                    p.library
                        .validate_state(&self.state_deco_layer, &self.state, &self.shell)?;
                    p.accept()
                }) {
                    Ok((new_lib, _warnings)) => {
                        self.library = new_lib;
                        self.history_stamp =
                            Library::history_stamp(&self.config_root).unwrap_or_default();
                        self.apply_decoration_to_clients();
                        let _ = self.sync_bin();
                        self.set_client_message(cid, "global decoration updated".into());
                    }
                    Err(err) => {
                        ed.edit.keep();
                        self.warn_client(
                            cid,
                            format!(
                                "invalid config (kept draft at {}): {err}",
                                ed.edit.path.display()
                            ),
                        );
                    }
                },
                Ok(None) => {}
                Err(err) => self.warn_client(cid, err),
            }
            self.mark_dirty(cid);
        }
    }

    fn handle_pane_exit(&mut self, pane_id: u64, generation: u64, code: i32) {
        if !self.runtime.exited(pane_id, generation) {
            return;
        }
        let Some(pane) = self.state.pane_mut(pane_id) else {
            return;
        };
        if pane.status == Status::Stopped {
            pane.pid = None;
            self.state_dirty = true;
            return;
        }
        pane.status = Status::Exited;
        pane.exit = Some(code);
        pane.pid = None;

        // Open Navigation Visualization for clients viewing this pane with no overlays open.
        for cp in &mut self.state.clients {
            let viewing =
                cp.active_pane == Some(pane_id) || cp.view == Some(RefTarget::Pane(pane_id));
            let has_overlay =
                !cp.overlays.is_empty() || cp.navigation.as_ref().is_some_and(|n| n.open);
            if viewing && !has_overlay {
                let tab = self
                    .state
                    .layouts
                    .first_of_kind("tree")
                    .map(|l| l.name.clone())
                    .unwrap_or_else(|| self.state.layouts.active.clone());
                cp.navigation = Some(NavPresence {
                    tab,
                    open: true,
                    fullscreen: false,
                    focus: Some(RefTarget::Pane(pane_id)),
                });
            }
        }
        self.run_update_hooks();
        self.refresh_search_all();
        self.reconcile_and_save();
        self.mark_all_dirty();
    }

    fn trigger_pane_created(&mut self, pane_id: u64, initiating_client: Option<u64>) {
        let handlers: Vec<(String, ActivityKind)> = self
            .state
            .activities
            .handlers("pane-created")
            .map(|(n, k)| (n.to_string(), k.clone()))
            .collect();
        for (name, kind) in handlers {
            match kind {
                ActivityKind::Builtin(Builtin::Welcome) => {
                    if let Some(cid) = initiating_client
                        && let Some(c) = self.clients.get_mut(&cid)
                    {
                        c.welcome = Some((name, "pane-created".into()));
                        c.dirty = true;
                    }
                }
                ActivityKind::Script(path) => {
                    if let Err(err) = activity::launch(
                        &path,
                        self.store.path(),
                        &self.config_root,
                        "pane-created",
                        Some(pane_id),
                        None,
                    ) {
                        eprintln!("warning: {err}");
                    }
                }
                _ => {}
            }
        }
    }

    fn run_script_activities(
        &self,
        event: &str,
        pane_id: Option<u64>,
        pi_session: Option<&agent::PiSession>,
    ) {
        for (_, kind) in self.state.activities.handlers(event) {
            if let ActivityKind::Script(path) = kind
                && let Err(err) = activity::launch(
                    path,
                    self.store.path(),
                    &self.config_root,
                    event,
                    pane_id,
                    pi_session,
                )
            {
                eprintln!("warning: {err}");
            }
        }
    }

    fn process_effects(&mut self) {
        let effects = self.runtime.take_effects();
        if effects.is_empty() {
            return;
        }
        for (pane_id, effect) in effects {
            match effect {
                Effect::Bell => {
                    let focused_somewhere = self
                        .state
                        .clients
                        .iter()
                        .any(|cp| cp.active_pane == Some(pane_id));
                    if !focused_somewhere {
                        self.runtime.ring(pane_id);
                    }
                    if let Some(cid) = self.viewer_for_pane(pane_id)
                        && let Some(c) = self.clients.get_mut(&cid)
                    {
                        c.extra_out.push(0x07);
                        c.dirty = true;
                    }
                }
                Effect::Copy(osc52) => {
                    if let Some(cid) = self.viewer_for_pane(pane_id)
                        && let Some(c) = self.clients.get_mut(&cid)
                    {
                        c.extra_out.extend(osc52);
                        c.dirty = true;
                    }
                }
                Effect::Notify(seq) => {
                    if let Some(cid) = self.viewer_for_pane(pane_id)
                        && let Some(c) = self.clients.get_mut(&cid)
                    {
                        c.extra_out.extend(seq);
                        c.dirty = true;
                    }
                }
                Effect::Agent(signal) => match signal {
                    AgentSignal::PiSession(report) => {
                        if self.state.activities.tracks_pi(&report.command) {
                            if let Some(pane) = self.state.pane_mut(pane_id)
                                && pane.pi_session.as_ref() != Some(&report)
                            {
                                pane.pi_session = Some(report.clone());
                                self.state_dirty = true;
                            }
                            self.run_script_activities("pi-session", Some(pane_id), Some(&report));
                            self.mark_all_dirty();
                        }
                    }
                    AgentSignal::Agent { provider, event } => {
                        if let AgentEvent::Answer {
                            error,
                            user,
                            answer,
                        } = event
                        {
                            self.run_script_activities("notice", Some(pane_id), None);
                            if self
                                .state
                                .activities
                                .has_builtin("notice", |b| matches!(b, Builtin::Notification))
                            {
                                let alert = Alert {
                                    title: provider,
                                    error,
                                    user: Some(user),
                                    text: answer,
                                };
                                for c in self.clients.values_mut() {
                                    c.notices.push(alert.clone(), Some(pane_id));
                                    c.dirty = true;
                                }
                            }
                        }
                    }
                },
            }
        }
    }

    fn observe_panes(&mut self) {
        let mut changed = false;
        for pane in &mut self.state.panes {
            if pane.status != Status::Running {
                continue;
            }
            if let Some(obs) = self.runtime.observe(pane.id) {
                if obs.program.is_some() && pane.program != obs.program {
                    pane.program = obs.program;
                    changed = true;
                }
                if obs.cwd.is_some() && pane.cwd != obs.cwd {
                    pane.cwd = obs.cwd;
                    changed = true;
                }
                if obs.title.is_some() && pane.title != obs.title {
                    pane.title = obs.title;
                    changed = true;
                }
            }
        }
        if changed {
            self.state_dirty = true;
            self.refresh_search_all();
            self.mark_all_dirty();
        }
    }

    fn poll_external_state(&mut self) {
        let Some(poll) = self.store.poll() else {
            return;
        };
        let text = match poll {
            Ok(t) => t,
            Err(err) => {
                self.warn_all(err);
                return;
            }
        };
        let mut parsed = match kdl_codec::decode(&text) {
            Ok(s) => s,
            Err(err) => {
                self.store.reject();
                self.warn_all(format!("invalid external state.kdl: {err}"));
                return;
            }
        };
        // Honor external client edits: deleting a client node disconnects it!
        let remaining_clients: BTreeSet<u64> = parsed.clients.iter().map(|c| c.id).collect();
        let to_disconnect: Vec<u64> = self
            .clients
            .keys()
            .copied()
            .filter(|id| !remaining_clients.contains(id))
            .collect();
        for cid in to_disconnect {
            if let Some(mut c) = self.clients.remove(&cid) {
                c.peer.finish(Response::Closed);
            }
            self.last_typed_by.retain(|_, v| *v != cid);
        }
        // Drop any unknown client IDs from parsed state (ephemeral presence only for live clients).
        parsed
            .clients
            .retain(|cp| self.clients.contains_key(&cp.id));
        let _ = parsed.normalize();
        self.state = parsed;
        let _ = self.sync_bin();
        self.run_update_hooks();
        self.refresh_search_all();
        self.reconcile_and_save();
        for cid in self.clients.keys().copied().collect::<Vec<_>>() {
            self.sync_pane_sizes(cid);
        }
        self.mark_all_dirty();
    }

    fn poll_decoration(&mut self) {
        // 1. Live state-local decoration override `<state>.decoration.kdl`.
        if let Ok(stamp) = self.state_deco_file.stamp(true)
            && self.state_deco_stamp.as_ref() != Some(&stamp)
        {
            self.state_deco_stamp = Some(stamp);
            match self.state_deco_file.plan(ConfigMode::StateLive, |layer| {
                self.library.validate_state(layer, &self.state, &self.shell)
            }) {
                Ok(plan) => {
                    if let Some(warn) = &plan.warning {
                        self.warn_all(warn.clone());
                    }
                    self.state_deco_layer = plan.layer.clone();
                    let _ = plan.accept();
                    self.apply_decoration_to_clients();
                    let _ = self.sync_bin();
                }
                Err(err) => self.warn_all(err),
            }
        }
        // 2. Rollback detection when a numbered history file is deleted.
        if let Ok(stamp) = Library::history_stamp(&self.config_root)
            && stamp != self.history_stamp
        {
            self.history_stamp = stamp;
            if let Ok(prepared) = Library::prepare(self.config_root.clone(), ConfigMode::History)
                && let Ok((lib, _)) = prepared.accept()
            {
                self.library = lib;
                self.apply_decoration_to_clients();
                let _ = self.sync_bin();
            }
        }
    }

    fn reload_decoration(&mut self) -> Result<String, String> {
        let prepared =
            Library::prepare_checked(self.config_root.clone(), ConfigMode::Reload, |trial| {
                trial.validate_state(&self.state_deco_layer, &self.state, &self.shell)
            })?;
        let (lib, warnings) = prepared.accept()?;
        self.library = lib;
        self.history_stamp = Library::history_stamp(&self.config_root).unwrap_or_default();
        self.apply_decoration_to_clients();
        self.sync_bin()?;
        if warnings.is_empty() {
            Ok("reloaded decoration and plugins".into())
        } else {
            Ok(format!("reloaded with warnings: {}", warnings.join("; ")))
        }
    }

    fn apply_decoration_to_clients(&mut self) {
        let _ = self.hooks.sync(&self.library.hooks(&self.state_deco_layer));
        for c in self.clients.values_mut() {
            if let Ok(d) = self
                .library
                .effective(c.profile.as_deref(), &self.state_deco_layer)
            {
                c.plugins.theme = d.lua_theme();
                let _ = c.plugins.sync(&d.plugins);
                c.decoration = d;
                c.dirty = true;
            }
        }
    }

    fn sync_bin(&mut self) -> Result<(), String> {
        let Some(bin) = self.runtime.bin_path.clone() else {
            return Ok(());
        };
        mkdir(&bin)?;
        let ext_path = bin.join(agent::EXTENSION_FILE);
        fs::write(&ext_path, agent::EXTENSION).map_err(|e| e.to_string())?;
        let ext_str = ext_path.to_string_lossy().into_owned();

        let mut desired: BTreeSet<String> = BTreeSet::new();
        // Bundled `pi`, `noopi`, plus any custom `adapter=pi` activity commands.
        let mut agent_cmds: BTreeSet<String> =
            agent::NAMES.into_iter().map(str::to_string).collect();
        agent_cmds.extend(self.state.activities.pi_launchers());
        for cmd in &agent_cmds {
            let script = agent::launcher(cmd, &ext_str);
            let target = bin.join(cmd);
            fs::write(&target, script).map_err(|e| e.to_string())?;
            fs::set_permissions(&target, fs::Permissions::from_mode(0o700))
                .map_err(|e| e.to_string())?;
            desired.insert(cmd.clone());
        }

        // Decoration commands (`t`, etc.)
        let exe = std::env::current_exe()
            .map_err(|e| e.to_string())?
            .to_string_lossy()
            .into_owned();
        let deco_cmds = self.library.commands(&self.state_deco_layer);
        for cmd in deco_cmds {
            if agent_cmds.contains(&cmd) {
                continue;
            }
            let script = format!(
                "#!/bin/sh\nexec '{}' call '{}' \"$@\"\n",
                exe.replace('\'', "'\\''"),
                cmd
            );
            let target = bin.join(&cmd);
            fs::write(&target, script).map_err(|e| e.to_string())?;
            fs::set_permissions(&target, fs::Permissions::from_mode(0o700))
                .map_err(|e| e.to_string())?;
            desired.insert(cmd);
        }

        // Remove stale commands previously emitted.
        for old in self.bin_commands.difference(&desired) {
            let _ = fs::remove_file(bin.join(old));
        }
        self.bin_commands = desired;
        Ok(())
    }

    fn run_update_hooks(&mut self) {
        match self.hooks.update(self.state.clone()) {
            Ok(mut next) => {
                if next.normalize().is_ok() {
                    self.state = next;
                }
                for msg in self.hooks.take_notices() {
                    self.warn_all(msg);
                }
            }
            Err(err) => self.warn_all(err),
        }
    }

    fn try_plugin_key(&mut self, cid: u64, mode: &str, notation: &str, tab: &str) -> bool {
        let ctx = ClientContext {
            id: cid,
            view: self.state.client(cid).and_then(|cp| cp.view),
            profile: self.clients.get(&cid).and_then(|c| c.profile.clone()),
            navigation: Some(NavContext {
                tab: tab.to_string(),
                focus_pane: self.hovered_pane_in_nav(cid, tab),
            }),
        };
        let result = if let Some(c) = self.clients.get_mut(&cid) {
            c.plugins.client = Some(ctx);
            let res = c.plugins.key(mode, notation, &self.state);
            let notices = c.plugins.take_notices();
            (res, notices)
        } else {
            return false;
        };
        for msg in result.1 {
            self.set_client_message(cid, msg);
        }
        let Some(res) = result.0 else {
            return false;
        };
        match res {
            Ok(mut next) => match next.normalize() {
                Ok(()) => {
                    self.state = next;
                    self.run_update_hooks();
                    self.refresh_search_all();
                    self.reconcile_and_save();
                    self.mark_all_dirty();
                }
                Err(err) => self.warn_client(cid, err),
            },
            Err(err) => self.warn_client(cid, err),
        }
        true
    }

    fn reconcile_and_save(&mut self) {
        let _ = self.state.normalize();
        let facts = self.runtime.reconcile(&self.state);
        for fact in facts {
            match fact {
                Fact::Pid(id, pid) => {
                    if let Some(p) = self.state.pane_mut(id) {
                        p.pid = pid;
                    }
                }
                Fact::Failed(id, err) => {
                    if let Some(p) = self.state.pane_mut(id) {
                        p.status = Status::Exited;
                        p.exit = None;
                        p.pid = None;
                    }
                    self.warn_all(format!("pane {id}: {err}"));
                }
            }
        }
        let _ = self.store.save(&kdl_codec::encode(&self.state));
        self.state_dirty = false;
    }

    fn sync_pane_sizes(&mut self, cid: u64) {
        let Some(size) = self.clients.get(&cid).map(|c| c.size) else {
            return;
        };
        let fullscreen = self.clients.get(&cid).is_some_and(|c| c.fullscreen);
        let view = self.state.client(cid).and_then(|cp| cp.view);
        let active = self.state.client(cid).and_then(|cp| cp.active_pane);
        let area = Rect::new(0, 0, size.1, size.0);
        let scene = self.compute_scene(cid, view, active, area, fullscreen);
        for shown in &scene.panes {
            let body = scene.chrome(shown).body;
            if !body.is_empty()
                && self
                    .last_typed_by
                    .get(&shown.pane_id)
                    .is_none_or(|&owner| owner == cid)
            {
                self.runtime.resize(shown.pane_id, body.height, body.width);
            }
        }
    }

    fn compute_scene(
        &self,
        cid: u64,
        view: Option<RefTarget>,
        active: Option<u64>,
        area: Rect,
        fullscreen: bool,
    ) -> Scene {
        let client = self.clients.get(&cid);
        view_layout::build_scene(
            &self.state,
            view,
            active,
            area,
            fullscreen,
            |name, input| client.and_then(|c| c.plugins.view_layout(name, input)),
        )
    }

    pub fn draw(&mut self) {
        let now = Instant::now();
        let ids: Vec<u64> = self.clients.keys().copied().collect();
        for cid in ids {
            if !self.clients.get(&cid).is_some_and(|c| c.dirty) {
                continue;
            }
            let Some(cp) = self.state.client(cid).cloned() else {
                continue;
            };
            let screen_area = {
                let c = &self.clients[&cid];
                Rect::new(0, 0, c.size.1, c.size.0)
            };

            // 1. Settings editor fullscreen mode:
            if self.clients[&cid].editor.is_some() {
                let c = self.clients.get_mut(&cid).unwrap();
                c.dirty = false;
                let extra = std::mem::take(&mut c.extra_out);
                if let Some(render) = &mut c.peer.render {
                    let ed_rt = &c.editor.as_ref().unwrap().runtime;
                    let _ = render.draw(|frame| {
                        let area = frame.area();
                        if let Some(draw) = ui::draw_pane_terminal(
                            frame.buffer_mut(),
                            ed_rt,
                            EDITOR_PANE_ID,
                            area,
                            None,
                            false,
                        ) && let Some(cur) = draw.cursor
                        {
                            frame.set_cursor_position(cur);
                        }
                    });
                    let mut bytes = render.take();
                    bytes.extend(extra);
                    if !bytes.is_empty() {
                        c.peer.send(Response::Frame(bytes));
                    }
                }
                continue;
            }

            // 2. Sync outer terminal alternate screen & scrollback when viewing a single live pane cleanly.
            let nav_popup_open = cp.navigation.as_ref().is_some_and(|n| n.open);
            let single_live_pane = if !nav_popup_open
                && cp.overlays.is_empty()
                && self.clients[&cid].vimcp.is_none()
                && self.clients[&cid].help.is_none()
            {
                match cp.view {
                    Some(RefTarget::Pane(pid)) => Some(pid),
                    Some(RefTarget::Frame(_)) if self.clients[&cid].fullscreen => cp.active_pane,
                    _ => None,
                }
            } else {
                None
            };

            let want_alt = single_live_pane
                .and_then(|pid| self.runtime.screen(pid))
                .is_some_and(|s| lock(s).screen().alternate_screen());
            if let Some(c) = self.clients.get_mut(&cid)
                && c.peer
                    .render
                    .as_ref()
                    .is_some_and(|r| r.alternate() != want_alt)
            {
                c.peer.send(Response::Screen(want_alt));
                if let Some(render) = &mut c.peer.render {
                    let _ = render.switch(want_alt);
                }
            }

            // Sync main-screen scrollback rows to outer terminal (without duplicates).
            if !want_alt
                && let Some(pid) = single_live_pane
                && let Some(screen_ref) = self.runtime.screen(pid)
                && let Some(c) = self.clients.get_mut(&cid)
                && !c.scrolls.contains_key(&pid)
                && let Some(render) = &mut c.peer.render
            {
                let mark = c.pushed_history.get(&pid).copied();
                let parser = lock(screen_ref);
                let history = &parser.callbacks().history;
                let (cleared, after, rows) = history.since(mark);
                if cleared {
                    render.forget();
                }
                let pushed = render.push(rows);
                if pushed > 0 || cleared || mark.is_none() {
                    c.pushed_history
                        .insert(pid, history.mark(after + pushed as u64));
                }
            }

            // Compute main scene and plugin navigation columns before borrowing `render`.
            let scene = self.compute_scene(
                cid,
                cp.view,
                cp.active_pane,
                screen_area,
                self.clients[&cid].fullscreen,
            );
            let active_nav_tab = self.active_nav_layout_name(cid);
            let plugin_cols: Option<Vec<PluginNavColumn>> = active_nav_tab
                .as_deref()
                .and_then(|name| self.state.layouts.by_name(name))
                .and_then(|l| match &l.kind {
                    LayoutKind::Plugin { provider } => self.clients[&cid]
                        .plugins
                        .navigation_layout(provider, &self.state, &l.name)
                        .ok()
                        .flatten(),
                    _ => None,
                });

            let c = self.clients.get_mut(&cid).unwrap();
            c.dirty = false;
            c.last_scene = scene.clone();

            // Enable/disable outer SGR mouse reporting based on decoration (`mouse selection` vs `mouse outer`).
            let want_mouse = c.decoration.mouse
                || nav_popup_open
                || !cp.overlays.is_empty()
                || c.vimcp.is_some()
                || scene.is_split();
            if want_mouse != c.mouse_enabled {
                c.mouse_enabled = want_mouse;
                if want_mouse {
                    c.extra_out
                        .extend_from_slice(b"\x1b[?1000h\x1b[?1002h\x1b[?1003h\x1b[?1006h");
                } else {
                    c.extra_out
                        .extend_from_slice(b"\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l");
                }
            }

            // Focused pane title pass-through to outer terminal.
            let title_seq = cp
                .active_pane
                .and_then(|pid| self.state.pane(pid))
                .and_then(|p| p.title.as_deref().or(p.name.as_deref()))
                .map(|t| {
                    let clean: String = t.chars().filter(|ch| !ch.is_control()).take(128).collect();
                    format!("\x1b]2;{clean}\x07").into_bytes()
                });

            let extra = std::mem::take(&mut c.extra_out);
            let mut badge_hits = Vec::new();
            let d = c.decoration.clone();
            let hovered_grip = c
                .pointer
                .and_then(|pt| scene.grips.iter().position(|g| g.line.contains(pt)));
            let prompt_tuple: Option<(String, String, Option<usize>)> = match &c.nav_prompt {
                Some(NavPrompt::Add { text, caret, .. }) => {
                    Some(("Add name (Esc=auto)".into(), text.clone(), *caret))
                }
                Some(NavPrompt::Rename { text, caret, .. }) => {
                    Some(("Rename".into(), text.clone(), *caret))
                }
                None => None,
            };

            if let Some(render) = &mut c.peer.render {
                let _ = render.draw(|frame| {
                    let full = frame.area();
                    let mut badges = PaneBadges::new(&self.state.activities, &self.git);

                    // A. Main view
                    let main_cursor = !nav_popup_open
                        && cp.overlays.is_empty()
                        && c.vimcp.is_none()
                        && c.help.is_none()
                        && c.pane_prompt.is_none();
                    ui::draw_view(
                        frame,
                        &self.state,
                        &self.runtime,
                        &scene,
                        cp.active_pane,
                        main_cursor,
                        &d,
                        &c.scrolls,
                        &mut badges,
                        hovered_grip,
                    );

                    // A2. Inline pane prompt / split prefix hint
                    if c.split_prefix && full.height >= 1 {
                        let bar = Rect::new(full.x, full.bottom() - 1, full.width, 1);
                        frame.render_widget(Clear, bar);
                        frame.buffer_mut().set_stringn(
                            bar.x,
                            bar.y,
                            " Pane: s split-h · v split-v · hjkl focus · r rename · x delete · y copy Pi session ",
                            usize::from(bar.width),
                            ratatui::style::Style::new().fg(d.theme.accent).reversed(),
                        );
                    } else if let Some(pp) = &c.pane_prompt
                        && full.height >= 1
                    {
                        let bar = Rect::new(full.x, full.bottom() - 1, full.width, 1);
                        frame.render_widget(Clear, bar);
                        match pp {
                            PanePrompt::Rename { text, caret, .. } => {
                                let prefix = " Rename pane: ";
                                let pw = prefix.len() as u16;
                                frame.buffer_mut().set_stringn(
                                    bar.x,
                                    bar.y,
                                    prefix,
                                    usize::from(bar.width),
                                    d.theme.accent,
                                );
                                if bar.width > pw {
                                    let (sl, cx) = line_input::view(text, *caret, bar.width - pw);
                                    frame.buffer_mut().set_stringn(
                                        bar.x + pw,
                                        bar.y,
                                        sl,
                                        usize::from(bar.width - pw),
                                        d.theme.active,
                                    );
                                    frame.set_cursor_position(Position::new(bar.x + pw + cx, bar.y));
                                }
                            }
                            PanePrompt::Delete { pane_id } => {
                                frame.buffer_mut().set_stringn(
                                    bar.x,
                                    bar.y,
                                    format!(" Delete pane {pane_id}? Enter to confirm, Esc to cancel "),
                                    usize::from(bar.width),
                                    ratatui::style::Style::new().fg(d.theme.error).reversed(),
                                );
                            }
                        }
                    }

                    // B. Welcome overlay (dismissed on first keypress without eating it)
                    if let Some((name, event)) = &c.welcome {
                        ui::welcome(frame, full, name, event, &d);
                    }

                    // C. Pure edge-anchored containers (back to front)
                    let front_name = cp.front_overlay();
                    for (container, area) in self.state.containers.areas(full, &cp.overlays) {
                        let is_front = !nav_popup_open && front_name == Some(container.name.as_str());
                        let hot = c.pointer.is_some_and(|pt| container.grip(area, pt))
                            || matches!(&c.drag, Some(DragState::Container { name }) if name == &container.name);
                        let inner = ui::draw_container_chrome(frame, area, container, is_front, hot, &d);
                        badges.cover(area);
                        match &container.shows {
                            ContainerShows::Navigation => {
                                let tab = cp
                                    .navigation
                                    .as_ref()
                                    .map_or(self.state.layouts.active.as_str(), |n| n.tab.as_str());
                                let ctx = NavDrawCtx {
                                    state: &self.state,
                                    runtime: &self.runtime,
                                    decoration: &d,
                                    active_tab: tab,
                                    show_tabs: true,
                                    framed: false,
                                    active_input: is_front,
                                    search: &c.search,
                                    search_results: &c.search_results,
                                    tree_cursors: &c.tree_cursors,
                                    fs_cursor: &c.fs_cursor,
                                    list_focus: c.list_focus,
                                    visits_selected: c.visits_selected,
                                    visit_clock: &c.visit_clock,
                                    notices: &c.notices,
                                    plugin_cols: plugin_cols.as_deref(),
                                    plugin_col_idx: c.plugin_col,
                                    plugin_row_idx: c.plugin_row,
                                    shelf: &c.shelf,
                                    merge_source: c.merge_source,
                                    prompt: prompt_tuple
                                        .as_ref()
                                        .map(|(l, v, ca)| (l.as_str(), v.as_str(), *ca)),
                                    notice_line: cp.message.as_deref(),
                                    now,
                                };
                                ui::draw_navigation(frame, inner, &ctx, &mut badges);
                            }
                            ContainerShows::Layout(layout_name) => {
                                let ctx = NavDrawCtx {
                                    state: &self.state,
                                    runtime: &self.runtime,
                                    decoration: &d,
                                    active_tab: layout_name.as_str(),
                                    show_tabs: false,
                                    framed: false,
                                    active_input: is_front,
                                    search: &c.search,
                                    search_results: &c.search_results,
                                    tree_cursors: &c.tree_cursors,
                                    fs_cursor: &c.fs_cursor,
                                    list_focus: c.list_focus,
                                    visits_selected: c.visits_selected,
                                    visit_clock: &c.visit_clock,
                                    notices: &c.notices,
                                    plugin_cols: plugin_cols.as_deref(),
                                    plugin_col_idx: c.plugin_col,
                                    plugin_row_idx: c.plugin_row,
                                    shelf: &c.shelf,
                                    merge_source: c.merge_source,
                                    prompt: prompt_tuple
                                        .as_ref()
                                        .map(|(l, v, ca)| (l.as_str(), v.as_str(), *ca)),
                                    notice_line: cp.message.as_deref(),
                                    now,
                                };
                                ui::draw_navigation(frame, inner, &ctx, &mut badges);
                            }
                            ContainerShows::Empty => {
                                frame.buffer_mut().set_stringn(
                                    inner.x,
                                    inner.y,
                                    " (empty container)",
                                    usize::from(inner.width),
                                    d.theme.muted,
                                );
                            }
                        }
                    }

                    // D. Unified tabbed Navigation Visualization popup (`Ctrl+Alt+/` or direct shortcuts)
                    if let Some(nav) = &cp.navigation
                        && nav.open
                    {
                        let pop = ui::popup_area(full, nav.fullscreen);
                        let ctx = NavDrawCtx {
                            state: &self.state,
                            runtime: &self.runtime,
                            decoration: &d,
                            active_tab: &nav.tab,
                            show_tabs: true,
                            framed: !nav.fullscreen,
                            active_input: c.vimcp.is_none() && c.help.is_none(),
                            search: &c.search,
                            search_results: &c.search_results,
                            tree_cursors: &c.tree_cursors,
                            fs_cursor: &c.fs_cursor,
                            list_focus: c.list_focus,
                            visits_selected: c.visits_selected,
                            visit_clock: &c.visit_clock,
                            notices: &c.notices,
                            plugin_cols: plugin_cols.as_deref(),
                            plugin_col_idx: c.plugin_col,
                            plugin_row_idx: c.plugin_row,
                            shelf: &c.shelf,
                            merge_source: c.merge_source,
                            prompt: prompt_tuple
                                .as_ref()
                                .map(|(l, v, ca)| (l.as_str(), v.as_str(), *ca)),
                            notice_line: cp.message.as_deref(),
                            now,
                        };
                        ui::draw_navigation(frame, pop, &ctx, &mut badges);
                    }

                    // E. Active mouse drag selection overlay
                    if let Some(DragState::Select { visual, target, .. }) = &c.drag {
                        match target.as_ref() {
                            CopyTarget::Screen(buf) => visual.draw(frame, buf),
                            CopyTarget::Terminal { snapshot, .. } => snapshot.draw(frame, visual),
                        }
                    }

                    // F. Vimcp copy mode overlay
                    if let Some(v) = &c.vimcp {
                        match &v.target {
                            CopyTarget::Screen(buf) => v.visual.draw(frame, buf),
                            CopyTarget::Terminal { snapshot, .. } => {
                                snapshot.draw(frame, &v.visual);
                            }
                        }
                    }

                    // G. Pi session tip & badge hover highlight
                    if let Some((id, _)) = &c.pi_tip {
                        ui::pi_session_tip(frame, id, &d.theme);
                    }
                    badges.hover(frame.buffer_mut(), c.pointer, &d.theme);
                    badge_hits = badges.hits;

                    // H. Shortcut help popup
                    if let Some(help) = &c.help {
                        help.draw(frame, &d);
                    }

                    // I. Notification toast
                    if let Some(toast) = c.notices.current() {
                        let t_area = toast.area(full);
                        toast.draw(frame, t_area);
                    }
                });
                let mut bytes = render.take();
                if let Some(t) = title_seq {
                    bytes.extend(t);
                }
                bytes.extend(extra);
                if !bytes.is_empty() {
                    c.peer.send(Response::Frame(bytes));
                }
            }
            c.badge_hits = badge_hits;
        }
    }

    fn hovered_pane_in_nav(&self, cid: u64, tab_name: &str) -> Option<u64> {
        let layout = self.state.layouts.by_name(tab_name)?;
        let c = self.clients.get(&cid)?;
        match &layout.kind {
            LayoutKind::Search => c
                .search
                .hit(&c.search_results)
                .and_then(|h| self.state.resolve_pane(h.target)),
            LayoutKind::Tree { .. } => {
                let cursor = c.tree_cursors.get(tab_name)?;
                nav_tree::hovered_target(&self.state, tab_name, cursor)
                    .and_then(|t| self.state.resolve_pane(t))
            }
            LayoutKind::Fs => {
                FsView::build(&self.state, &c.fs_cursor).and_then(|v| v.tree.first_pane(v.node()))
            }
            LayoutKind::List(cfg) => {
                let table = nav_list::build(&self.state, cfg, c.list_focus);
                table.rows.get(table.selected).map(|r| r.pane_id)
            }
            LayoutKind::Visits(cfg) => {
                let rows = nav_visits::ranked(cfg, &c.visit_clock, Instant::now());
                let sel = c.visits_selected.min(rows.len().saturating_sub(1));
                rows.get(sel)
                    .and_then(|r| self.state.resolve_pane(r.target))
            }
            LayoutKind::Notifications => c.notices.selected_pane(),
            LayoutKind::Plugin { provider } => {
                let cols = c
                    .plugins
                    .navigation_layout(provider, &self.state, tab_name)
                    .ok()??;
                let col = cols.get(c.plugin_col.min(cols.len().saturating_sub(1)))?;
                let item = col
                    .items
                    .get(c.plugin_row.min(col.items.len().saturating_sub(1)))?;
                self.state.resolve_pane(item.target)
            }
        }
    }

    fn hovered_cwd(&self, cid: u64, tab_name: &str) -> Option<String> {
        let pid = self.hovered_pane_in_nav(cid, tab_name)?;
        self.runtime
            .observe(pid)
            .and_then(|o| o.cwd)
            .or_else(|| self.state.pane(pid)?.cwd.clone())
    }

    fn hovered_rename_initial(&self, cid: u64, tab_name: &str) -> String {
        if let Some(LayoutKind::Tree { items, .. }) =
            self.state.layouts.by_name(tab_name).map(|l| &l.kind)
            && let Some(cursor) = self
                .clients
                .get(&cid)
                .and_then(|c| c.tree_cursors.get(tab_name))
            && let Some(entry) = nav_tree::entry_at(items, cursor)
        {
            return match entry {
                crate::state::TreeEntry::Group(g) => g.name.clone(),
                crate::state::TreeEntry::Ref(r) => self
                    .state
                    .resolve_pane(*r)
                    .and_then(|pid| self.state.pane(pid)?.name.clone())
                    .unwrap_or_default(),
            };
        }
        self.hovered_pane_in_nav(cid, tab_name)
            .and_then(|pid| self.state.pane(pid)?.name.clone())
            .unwrap_or_default()
    }

    fn set_list_cfg(&mut self, tab_name: &str, cfg: crate::state::ListConfig) {
        if let Some(l) = self.state.layouts.by_name_mut(tab_name) {
            l.kind = LayoutKind::List(cfg);
        }
        self.reconcile_and_save();
        self.mark_all_dirty();
    }

    fn set_visits_cfg(&mut self, tab_name: &str, cfg: crate::state::VisitsConfig) {
        if let Some(l) = self.state.layouts.by_name_mut(tab_name) {
            l.kind = LayoutKind::Visits(cfg);
        }
        self.reconcile_and_save();
        self.mark_all_dirty();
    }

    fn refresh_search_all(&mut self) {
        for c in self.clients.values_mut() {
            c.search_results = search::matches(&self.state, &self.runtime, &c.search.query);
            c.dirty = true;
        }
    }

    fn set_client_message(&mut self, cid: u64, msg: String) {
        if let Some(cp) = self.state.client_mut(cid) {
            cp.message = Some(msg);
            self.state_dirty = true;
        }
        self.mark_dirty(cid);
    }

    fn warn_client(&mut self, cid: u64, msg: String) {
        if let Some(c) = self.clients.get_mut(&cid) {
            c.notices.push(Alert::warning(&msg), None);
            c.dirty = true;
        }
        self.set_client_message(cid, msg);
    }

    fn warn_all(&mut self, msg: String) {
        for c in self.clients.values_mut() {
            c.notices.push(Alert::warning(&msg), None);
            c.dirty = true;
        }
        for cp in &mut self.state.clients {
            cp.message = Some(msg.clone());
        }
    }

    fn mark_dirty(&mut self, cid: u64) {
        if let Some(c) = self.clients.get_mut(&cid) {
            c.dirty = true;
        }
    }

    fn mark_all_dirty(&mut self) {
        for c in self.clients.values_mut() {
            c.dirty = true;
        }
    }
}
