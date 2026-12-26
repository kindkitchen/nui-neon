//! Single-process PTY runtime: one serialized PTY owner per pane in state.
//! Emulates modern terminal capabilities (kitty disambiguate, modifyOtherKeys,
//! DEC 1004/2026/2031, OSC 4/9/10/11/52/777, CSI ? 996 n, DECRQM, 10,000-row scrollback).

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    io::{ErrorKind, Read, Write},
    num::NonZeroU16,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::Sender,
    },
    thread,
    time::{Duration, Instant},
};

use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use serde::{Deserialize, Serialize};

use crate::{
    app::Event,
    keys,
    state::{Fact, Observation, Pane, State, Status},
};

pub type Screen = Arc<Mutex<vt100::Parser<Replies>>>;
type Effects = Arc<Mutex<Vec<(u64, Effect)>>>;
type Writer = Arc<Mutex<Box<dyn Write + Send>>>;

pub trait Screens {
    fn screen_of(&self, pane_id: u64) -> Option<&Screen>;
}

impl Screens for Runtime {
    fn screen_of(&self, pane_id: u64) -> Option<&Screen> {
        self.screen(pane_id)
    }
}

const GRACE: Duration = Duration::from_secs(2);
const SYNC: Duration = Duration::from_millis(200);
const HOLD: usize = 4 << 20;
const SYNC_BEGIN: &[u8] = b"\x1b[?2026h";
const SYNC_END: &[u8] = b"\x1b[?2026l";

// Keep `<state>.bin` launchers ahead of user PATH additions after Nushell config loads.
const NUSHELL_PATH: &str = r#"
if ($env.NUI_NEON_PI_EXTENSION? | is-not-empty) {
    let bin = ($env.NUI_NEON_PI_EXTENSION | path dirname)
    let path = ($env.PATH? | default [])
    let entries = if ($path | describe) == 'string' { $path | split row ':' } else { $path }
    $env.PATH = ($entries | where {|entry| $entry != $bin } | prepend $bin)
}
"#;

fn interactive_nushell(pane: &Pane) -> bool {
    if Path::new(&pane.command)
        .file_name()
        .and_then(|name| name.to_str())
        != Some("nu")
    {
        return false;
    }
    let mut args = pane.args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-i" | "--interactive" | "-l" | "--login" | "-n" | "--no-config-file"
            | "--no-history" | "--no-std-lib" => {}
            "--config" | "--env-config" | "--config-home" if args.next().is_some() => {}
            _ => return false,
        }
    }
    true
}

pub const PROGRESS: Duration = Duration::from_secs(15);
const MAX_TEXT: usize = 1024;
const MAX_COPY: usize = 1 << 20;
pub const HISTORY: usize = 10_000;
const WHEEL: i64 = 3;

#[derive(Clone, Copy)]
pub enum Scroll {
    Wheel { up: bool, at: (u16, u16) },
    Page { up: bool },
}

impl Scroll {
    fn delta(self, height: u16) -> i64 {
        let (up, rows) = match self {
            Self::Wheel { up, .. } => (up, WHEEL),
            Self::Page { up } => (up, i64::from(height.saturating_sub(1).max(1))),
        };
        if up { -rows } else { rows }
    }
}

const RESETS: [&[u8]; 2] = [b"\x1bc", b"\x1b[3J"];
static RUNS: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Palette {
    pub scheme: Option<u8>,
    pub colors: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    Bell,
    Agent(crate::agent::Signal),
    Copy(Vec<u8>),
    Notify(Vec<u8>),
}

pub struct Runtime {
    processes: HashMap<u64, Process>,
    events: Sender<Event>,
    pub pending: Arc<AtomicBool>,
    pub size: (u16, u16),
    generation: u64,
    pub state_path: Option<PathBuf>,
    pub config_path: Option<PathBuf>,
    pub bin_path: Option<PathBuf>,
    retiring: Vec<Arc<AtomicBool>>,
    palette: Arc<Mutex<Palette>>,
    effects: Effects,
}

struct Process {
    screen: Screen,
    size: (u16, u16),
    live: Option<Live>,
}

struct Live {
    generation: u64,
    pid: Option<u32>,
    ended: Arc<AtomicBool>,
    master: Box<dyn MasterPty + Send>,
    writer: Writer,
    killer: Box<dyn ChildKiller + Send + Sync>,
}

impl Runtime {
    pub fn new(events: Sender<Event>, size: (u16, u16)) -> Runtime {
        Runtime {
            processes: HashMap::new(),
            events,
            pending: Arc::default(),
            size,
            generation: 0,
            state_path: None,
            config_path: None,
            bin_path: None,
            retiring: Vec::new(),
            palette: Arc::default(),
            effects: Arc::default(),
        }
    }

    pub fn reconcile(&mut self, state: &State) -> Vec<Fact> {
        let mut panes: Vec<&Pane> = state.panes.iter().collect();
        panes.sort_by_key(|p| p.id);
        self.retiring.retain(|ended| !ended.load(Ordering::Acquire));
        let retiring = &mut self.retiring;
        self.processes.retain(|id, process| {
            let kept = panes.iter().any(|p| p.id == *id);
            if !kept && let Some(ended) = process.stop() {
                retiring.push(ended);
            }
            kept
        });
        let mut facts = Vec::new();
        for pane in panes {
            let running = self.running(pane.id);
            match pane.status {
                Status::Running if !running => {
                    if let Err(error) = self.spawn(pane) {
                        facts.push(Fact::Failed(pane.id, error));
                        continue;
                    }
                }
                Status::Stopped | Status::Exited if running => {
                    if let Some(process) = self.processes.get_mut(&pane.id)
                        && let Some(ended) = process.stop()
                    {
                        self.retiring.push(ended);
                    }
                }
                _ => {}
            }
            let pid = self.live(pane.id).and_then(|live| live.pid);
            if pane.pid != pid {
                facts.push(Fact::Pid(pane.id, pid));
            }
        }
        facts
    }

    pub fn spawn(&mut self, pane: &Pane) -> Result<(), String> {
        let (rows, cols) = self
            .processes
            .get(&pane.id)
            .map_or(self.size, |process| process.size);
        let pair = native_pty_system()
            .openpty(pty_size(rows, cols))
            .map_err(|error| error.to_string())?;
        let mut command = CommandBuilder::new(&pane.command);
        command.args(&pane.args);
        match pane.cwd.as_deref().filter(|cwd| Path::new(cwd).is_dir()) {
            Some(cwd) => command.cwd(cwd),
            None => {
                if let Some(home) = std::env::var_os("HOME") {
                    command.cwd(home);
                }
            }
        }
        command.env("TERM", "xterm-256color");
        command.env("TERM_PROGRAM", "nui-neon");
        command.env_remove("TERM_PROGRAM_VERSION");
        if let Some(state_path) = &self.state_path {
            command.env("NUI_NEON_STATE", state_path);
            command.env("NUI_NEON_PANE", pane.id.to_string());
        } else {
            command.env_remove("NUI_NEON_STATE");
            command.env_remove("NUI_NEON_PANE");
        }
        if let Some(config) = &self.config_path {
            command.env("NUI_NEON_CONFIG", config);
        } else {
            command.env_remove("NUI_NEON_CONFIG");
        }
        if let Some(bin) = &self.bin_path {
            if interactive_nushell(pane) {
                command.args(["--execute", NUSHELL_PATH]);
            }
            command.env(
                "NUI_NEON_PI_EXTENSION",
                bin.join(crate::agent::EXTENSION_FILE),
            );
            let path = std::env::var_os("PATH").unwrap_or_default();
            let paths = std::iter::once(bin.clone()).chain(std::env::split_paths(&path));
            if let Ok(path) = std::env::join_paths(paths) {
                command.env("PATH", path);
            }
        } else {
            command.env_remove("NUI_NEON_PI_EXTENSION");
        }
        let mut child = pair.slave.spawn_command(command).map_err(|error| {
            let error = error.to_string();
            let reason = if error.contains("No viable candidates") {
                "not found"
            } else {
                error.lines().next().unwrap_or_default()
            };
            format!("{}: {reason}", pane.command)
        })?;
        drop(pair.slave);
        let reader = pair
            .master
            .try_clone_reader()
            .map_err(|error| error.to_string())?;
        let writer: Writer = Arc::new(Mutex::new(
            pair.master
                .take_writer()
                .map_err(|error| error.to_string())?,
        ));
        self.generation += 1;
        let generation = self.generation;
        let screen: Screen = Arc::new(Mutex::new(vt100::Parser::new_with_callbacks(
            dimension(rows),
            dimension(cols),
            0,
            Replies::new(self.palette.clone()),
        )));
        let output = Output {
            screen: screen.clone(),
            writer: writer.clone(),
            effects: self.effects.clone(),
            pane_id: pane.id,
        };
        let (events, pending) = (self.events.clone(), self.pending.clone());
        let is_editor = self.state_path.is_none();
        thread::spawn(move || read(reader, output, events, pending, is_editor));
        let (events, id, pid, killer) = (
            self.events.clone(),
            pane.id,
            child.process_id(),
            child.clone_killer(),
        );
        let ended = Arc::new(AtomicBool::new(false));
        let waited = ended.clone();
        thread::spawn(move || {
            let code = child.wait().map_or(-1, |status| status.exit_code() as i32);
            waited.store(true, Ordering::Release);
            let _ = events.send(Event::Exited {
                editor: is_editor,
                pane_id: id,
                generation,
                code,
            });
        });
        let live = Live {
            generation,
            pid,
            ended,
            master: pair.master,
            writer,
            killer,
        };
        self.processes.insert(
            pane.id,
            Process {
                screen,
                size: (rows, cols),
                live: Some(live),
            },
        );
        Ok(())
    }

    pub fn exited(&mut self, id: u64, generation: u64) -> bool {
        let Some(process) = self.processes.get_mut(&id) else {
            return false;
        };
        if process
            .live
            .as_ref()
            .is_none_or(|live| live.generation != generation)
        {
            return false;
        }
        process.live = None;
        true
    }

    fn live(&self, id: u64) -> Option<&Live> {
        self.processes.get(&id)?.live.as_ref()
    }

    pub fn running(&self, id: u64) -> bool {
        self.live(id).is_some()
    }

    pub fn screen(&self, id: u64) -> Option<&Screen> {
        self.processes.get(&id).map(|process| &process.screen)
    }

    pub fn write(&self, id: u64, bytes: &[u8]) {
        if let Some(live) = self.live(id) {
            let mut writer = lock(&live.writer);
            let _ = writer.write_all(bytes).and_then(|()| writer.flush());
        }
    }

    pub fn paste(&self, id: u64, text: &str) {
        let text = text.replace("\r\n", "\r").replace('\n', "\r");
        if self
            .screen(id)
            .is_some_and(|s| lock(s).screen().bracketed_paste())
        {
            self.write(id, format!("\x1b[200~{text}\x1b[201~").as_bytes());
        } else {
            self.write(id, text.as_bytes());
        }
    }

    pub fn scroll(&self, id: u64, height: u16, mark: Option<Mark>, input: Scroll) -> Option<Mark> {
        let parser = lock(self.screen(id)?);
        let screen = parser.screen();
        let history = &parser.callbacks().history;
        let mark = mark.filter(|m| history.has_mark(*m));
        let view = history.viewport(screen, height, mark);
        if let Scroll::Wheel { up, at: (x, y) } = input
            && !view.pinned
            && let Some(bytes) = wheel_input(&parser, up, (x, y.saturating_add(view.screen_top())))
        {
            drop(parser);
            self.write(id, &bytes);
            return mark;
        }
        if screen.alternate_screen() {
            mark
        } else {
            let delta = input.delta(height);
            let top = view.top.saturating_add_signed(delta).max(view.oldest);
            (top < view.live || (top > view.live && delta < 0)).then(|| history.mark(top))
        }
    }

    pub fn keys(&self, id: u64) -> keys::Mode {
        self.screen(id).map_or_else(keys::Mode::default, |screen| {
            let parser = lock(screen);
            parser.callbacks().keys(parser.screen())
        })
    }

    pub fn resize(&mut self, id: u64, rows: u16, cols: u16) {
        let size = (rows.max(1), cols.max(1));
        let Some(process) = self.processes.get_mut(&id) else {
            return;
        };
        if process.size == size {
            return;
        }
        process.size = size;
        lock(&process.screen).set_size(dimension(size.0), dimension(size.1));
        if let Some(live) = &process.live {
            let _ = live.master.resize(pty_size(size.0, size.1));
        }
    }

    pub fn paint(&self, palette: &Palette) {
        let before = std::mem::replace(&mut *lock(&self.palette), palette.clone());
        let Some(scheme) = palette.scheme.filter(|_| before.scheme.is_some()) else {
            return;
        };
        if before.scheme == Some(scheme) {
            return;
        }
        for (id, process) in &self.processes {
            if lock(&process.screen).callbacks().scheme_reports {
                self.write(*id, format!("\x1b[?997;{scheme}n").as_bytes());
            }
        }
    }

    pub fn focus(&self, id: u64, focused: bool) {
        let Some(screen) = self.screen(id) else {
            return;
        };
        let reports = {
            let mut parser = lock(screen);
            let callbacks = parser.callbacks_mut();
            callbacks.bell &= !focused;
            callbacks.focus_reports
        };
        if reports {
            self.write(id, if focused { b"\x1b[I" } else { b"\x1b[O" });
        }
    }

    pub fn ring(&self, id: u64) {
        if let Some(screen) = self.screen(id) {
            lock(screen).callbacks_mut().bell = true;
        }
    }

    pub fn take_effects(&self) -> Vec<(u64, Effect)> {
        std::mem::take(&mut *lock(&self.effects))
    }

    pub fn release(&self) -> bool {
        let mut released = false;
        for (id, process) in &self.processes {
            let Some(live) = &process.live else {
                continue;
            };
            let due = lock(&process.screen)
                .callbacks()
                .held_since
                .is_some_and(|since| since.elapsed() >= SYNC);
            if due {
                let output = Output {
                    screen: process.screen.clone(),
                    writer: live.writer.clone(),
                    effects: self.effects.clone(),
                    pane_id: *id,
                };
                released |= output.emulate(&[], false);
            }
        }
        released
    }

    pub fn foreground(&self, id: u64) -> Option<i32> {
        let live = self.live(id)?;
        live.master
            .process_group_leader()
            .filter(|&pid| pid > 0)
            .or(live.pid.map(|pid| pid as i32))
    }

    pub fn observe(&self, id: u64) -> Option<Observation> {
        let pid = self.foreground(id)?;
        let title = self
            .screen(id)
            .and_then(|screen| lock(screen).callbacks().title.clone());
        Some(Observation {
            program: process::name(pid),
            cwd: process::cwd(pid),
            title,
        })
    }

    pub fn shutdown(&mut self) {
        for process in self.processes.values_mut() {
            if let Some(ended) = process.stop() {
                self.retiring.push(ended);
            }
        }
        let deadline = Instant::now() + GRACE + Duration::from_secs(1);
        while self
            .retiring
            .iter()
            .any(|ended| !ended.load(Ordering::Acquire))
            && Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(10));
        }
        self.retiring.retain(|ended| !ended.load(Ordering::Acquire));
    }
}

impl Process {
    fn stop(&mut self) -> Option<Arc<AtomicBool>> {
        let mut live = self.live.take()?;
        let _ = live.killer.kill();
        let waited = live.ended.clone();
        if let Some(pid) = live.pid {
            let ended = waited.clone();
            thread::spawn(move || {
                thread::sleep(GRACE);
                if !ended.load(Ordering::Acquire) {
                    // SAFETY: signal our own unreaped child process.
                    unsafe { libc::kill(pid as i32, libc::SIGKILL) };
                }
            });
        }
        Some(waited)
    }
}

struct Output {
    screen: Screen,
    writer: Writer,
    effects: Effects,
    pane_id: u64,
}

impl Output {
    fn emulate(&self, bytes: &[u8], end: bool) -> bool {
        let (shown, replies, effects) = {
            let mut parser = lock(&self.screen);
            let shown = feed(&mut parser, bytes, end);
            let callbacks = parser.callbacks_mut();
            (
                shown,
                std::mem::take(&mut callbacks.replies),
                std::mem::take(&mut callbacks.effects),
            )
        };
        if !replies.is_empty() {
            let mut writer = lock(&self.writer);
            let _ = writer.write_all(&replies).and_then(|()| writer.flush());
        }
        if !effects.is_empty() {
            let id = self.pane_id;
            lock(&self.effects).extend(effects.into_iter().map(|effect| (id, effect)));
        }
        shown
    }
}

fn read(
    mut reader: Box<dyn Read + Send>,
    output: Output,
    events: Sender<Event>,
    pending: Arc<AtomicBool>,
    editor: bool,
) {
    let notify =
        || pending.swap(true, Ordering::AcqRel) || events.send(Event::Output { editor }).is_ok();
    let mut buffer = [0; 16 * 1024];
    loop {
        let count = match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => count,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        if output.emulate(&buffer[..count], false) && !notify() {
            return;
        }
    }
    if output.emulate(&[], true) {
        notify();
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn feed(parser: &mut vt100::Parser<Replies>, bytes: &[u8], end: bool) -> bool {
    let callbacks = parser.callbacks_mut();
    let mut input = std::mem::take(&mut callbacks.held);
    input.extend_from_slice(bytes);
    let mut since = callbacks.held_since.take();
    let mut at = 0;
    let mut shown = false;
    while at < input.len() {
        let rest = &input[at..];
        let taken = match since {
            Some(began) => match find(rest, SYNC_END) {
                Some(found) => {
                    since = None;
                    found + SYNC_END.len()
                }
                None if end || began.elapsed() >= SYNC || rest.len() > HOLD => {
                    since = None;
                    rest.len()
                }
                None => break,
            },
            None => match find(rest, SYNC_BEGIN) {
                Some(found) => {
                    since = Some(Instant::now());
                    found + SYNC_BEGIN.len()
                }
                None => rest.len(),
            },
        };
        process(parser, &rest[..taken]);
        at += taken;
        shown = true;
    }
    if since.is_some_and(|began| at == input.len() && (end || began.elapsed() >= SYNC)) {
        since = None;
    }
    let callbacks = parser.callbacks_mut();
    callbacks.held = input.split_off(at);
    callbacks.held_since = since;
    shown
}

fn process(parser: &mut vt100::Parser<Replies>, bytes: &[u8]) {
    let begun = std::mem::take(&mut parser.callbacks_mut().begun);
    let mut rest = bytes;
    let mut before = begun.as_slice();
    loop {
        let ends = RESETS.iter().enumerate().filter_map(|(kind, sequence)| {
            let end = match sequence.strip_prefix(before) {
                Some(remaining) if !before.is_empty() && rest.starts_with(remaining) => {
                    Some(remaining.len())
                }
                _ => find(rest, sequence).map(|found| found + sequence.len()),
            };
            end.map(|end| (end, kind))
        });
        let Some((end, kind)) = ends.min() else {
            break;
        };
        parser.process(&rest[..end]);
        let callbacks = parser.callbacks_mut();
        match kind {
            0 => callbacks.reset(),
            _ => callbacks.history.clear(),
        }
        rest = &rest[end..];
        before = &[];
    }
    parser.process(rest);
    let length = begun.len() + bytes.len();
    let longest = RESETS
        .iter()
        .map(|sequence| sequence.len() - 1)
        .max()
        .unwrap_or(0);
    let end: Vec<u8> = begun
        .iter()
        .chain(bytes)
        .skip(length.saturating_sub(longest))
        .copied()
        .collect();
    parser.callbacks_mut().begun = (0..end.len())
        .map(|start| &end[start..])
        .find(|end| {
            RESETS
                .iter()
                .any(|sequence| sequence.len() > end.len() && sequence.starts_with(end))
        })
        .unwrap_or_default()
        .to_vec();
}

#[derive(Default)]
pub struct History {
    run: u64,
    rows: VecDeque<Arc<str>>,
    count: u64,
    clears: u64,
    scratch: String,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mark {
    run: u64,
    count: u64,
    clears: u64,
}

impl Mark {
    pub fn advance(self, rows: u16) -> Self {
        Self {
            count: self.count + u64::from(rows),
            ..self
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Viewport {
    top: u64,
    oldest: u64,
    screen: u64,
    live: u64,
    pub pinned: bool,
}

impl Viewport {
    pub fn top(self) -> u64 {
        self.top
    }

    pub fn history_offset(self) -> usize {
        self.screen.saturating_sub(self.top) as usize
    }

    pub fn screen_top(self) -> u16 {
        self.top.saturating_sub(self.screen) as u16
    }

    pub fn position(self) -> (u64, u64) {
        (
            self.top - self.oldest,
            self.live.max(self.top) - self.oldest,
        )
    }
}

fn live_top(screen: &vt100::Screen, height: u16) -> u16 {
    let (row, _) = screen.cursor_position();
    (row + 1)
        .saturating_sub(height)
        .min(screen.size().0.get().saturating_sub(height))
}

impl History {
    fn keep(&mut self) {
        if self.rows.len() == HISTORY {
            self.rows.pop_front();
        }
        self.rows.push_back(self.scratch.as_str().into());
        self.count += 1;
    }

    fn clear(&mut self) {
        self.rows.clear();
        self.clears += 1;
    }

    pub fn since(&self, mark: Option<Mark>) -> (bool, u64, impl Iterator<Item = &str>) {
        let mark = mark.filter(|mark| mark.run == self.run);
        let cleared = mark.is_some_and(|mark| mark.clears != self.clears);
        let kept = self.count - self.rows.len() as u64;
        let after = mark.map_or(kept, |mark| mark.count.max(kept));
        let rows = self.rows.iter().skip((after - kept) as usize);
        (cleared, after, rows.map(|row| &**row))
    }

    pub fn mark(&self, count: u64) -> Mark {
        Mark {
            run: self.run,
            count,
            clears: self.clears,
        }
    }

    pub fn count(&self) -> u64 {
        self.count
    }

    pub fn has_mark(&self, mark: Mark) -> bool {
        self.run == mark.run && self.clears == mark.clears
    }

    pub fn viewport(&self, screen: &vt100::Screen, height: u16, mark: Option<Mark>) -> Viewport {
        let oldest = self.count - self.rows.len() as u64;
        let live = self.count + u64::from(live_top(screen, height));
        let last = self.count + u64::from(screen.size().0.get().saturating_sub(height));
        let mark = mark.filter(|m| !screen.alternate_screen() && self.has_mark(*m));
        let top = mark.map_or(live, |m| m.count.clamp(oldest, last));
        Viewport {
            top,
            oldest,
            screen: self.count,
            live,
            pinned: mark.is_some(),
        }
    }

    pub fn recent_rows(&self) -> impl Iterator<Item = &str> {
        self.rows.iter().rev().map(Arc::as_ref)
    }

    pub fn freeze_rows(&self, limit: usize) -> Vec<Arc<str>> {
        self.rows
            .iter()
            .skip(self.rows.len().saturating_sub(limit))
            .cloned()
            .collect()
    }

    pub fn rows_from(&self, offset: usize) -> impl Iterator<Item = &str> {
        self.rows
            .iter()
            .skip(self.rows.len().saturating_sub(offset))
            .map(|row| &**row)
    }
}

#[derive(Default)]
pub struct Replies {
    pub replies: Vec<u8>,
    pub title: Option<String>,
    keyboard: [Vec<u8>; 2],
    modify_other_keys: u8,
    pub focus_reports: bool,
    pub scheme_reports: bool,
    held: Vec<u8>,
    held_since: Option<Instant>,
    begun: Vec<u8>,
    pub history: History,
    pub bell: bool,
    pub progress: Option<(u8, u8, Instant)>,
    effects: Vec<Effect>,
    palette: Arc<Mutex<Palette>>,
}

const KEYBOARD_STACK: usize = 16;

impl Replies {
    fn new(palette: Arc<Mutex<Palette>>) -> Replies {
        Replies {
            palette,
            history: History {
                run: RUNS.fetch_add(1, Ordering::Relaxed),
                ..History::default()
            },
            ..Replies::default()
        }
    }

    pub fn keys(&self, screen: &vt100::Screen) -> keys::Mode {
        keys::Mode {
            application_cursor: screen.application_cursor(),
            kitty: self.flags(screen.alternate_screen()),
            modify_other_keys: self.modify_other_keys,
        }
    }

    fn flags(&self, alternate: bool) -> u8 {
        self.keyboard[alternate as usize]
            .last()
            .copied()
            .unwrap_or(0)
    }

    pub fn progress(&self) -> Option<(u8, u8)> {
        self.progress
            .filter(|(_, _, at)| at.elapsed() < PROGRESS)
            .map(|(state, percent, _)| (state, percent))
    }

    fn reset(&mut self) {
        self.keyboard = Default::default();
        self.modify_other_keys = 0;
        self.focus_reports = false;
        self.scheme_reports = false;
        self.progress = None;
    }

    fn keyboard(&mut self, screen: &vt100::Screen, operation: u8, first: u16, second: u16) {
        let alternate = screen.alternate_screen();
        if !alternate {
            self.keyboard[1].clear();
        }
        let stack = &mut self.keyboard[alternate as usize];
        let flags = first as u8 & keys::DISAMBIGUATE;
        match operation {
            b'>' => {
                if stack.len() == KEYBOARD_STACK {
                    stack.remove(0);
                }
                stack.push(flags);
            }
            b'<' => {
                let count = (first as usize).max(1);
                stack.truncate(stack.len().saturating_sub(count));
            }
            _ => {
                if stack.is_empty() {
                    stack.push(0);
                }
                let top = stack.last_mut().unwrap();
                *top = match second {
                    2 => *top | flags,
                    3 => *top & !flags,
                    _ => flags,
                };
            }
        }
    }

    fn mode(&self, screen: &vt100::Screen, mode: u16) -> u8 {
        let set = match mode {
            1 => screen.application_cursor(),
            25 => !screen.hide_cursor(),
            47 | 1047 | 1049 => screen.alternate_screen(),
            1004 => self.focus_reports,
            2004 => screen.bracketed_paste(),
            2026 => self.held_since.is_some(),
            2031 => self.scheme_reports,
            _ => return 0,
        };
        if set { 1 } else { 2 }
    }

    fn color(&mut self, name: &str) {
        if let Some(value) = lock(&self.palette).colors.get(name) {
            self.replies
                .extend(format!("\x1b]{name};{value}\x07").into_bytes());
        }
    }
}

fn plain(parts: &[&[u8]]) -> String {
    let text = parts
        .iter()
        .map(|part| String::from_utf8_lossy(part))
        .collect::<Vec<_>>()
        .join(";");
    text.chars()
        .filter(|c| !c.is_control())
        .take(MAX_TEXT)
        .collect()
}

impl vt100::Callbacks for Replies {
    fn audible_bell(&mut self, _: &mut vt100::Screen) {
        self.effects.push(Effect::Bell);
    }

    fn set_window_title(&mut self, _: &mut vt100::Screen, title: &[u8]) {
        let title = String::from_utf8_lossy(title).trim().to_string();
        self.title = (!title.is_empty()).then_some(title);
    }

    fn copy_to_clipboard(&mut self, _: &mut vt100::Screen, ty: &[u8], data: &[u8]) {
        if data.len() <= MAX_COPY {
            let mut copy = b"\x1b]52;".to_vec();
            copy.extend_from_slice(ty);
            copy.push(b';');
            copy.extend_from_slice(data);
            copy.push(0x07);
            self.effects.push(Effect::Copy(copy));
        }
    }

    fn unhandled_csi(
        &mut self,
        screen: &mut vt100::Screen,
        intermediate: Option<u8>,
        next: Option<u8>,
        params: &[&[u16]],
        c: char,
    ) {
        let param = |i: usize| {
            params
                .get(i)
                .and_then(|param| param.first())
                .copied()
                .unwrap_or(0)
        };
        let first = param(0);
        match (intermediate, next, c) {
            (None, None, 'n') if first == 6 => {
                let (row, col) = screen.cursor_position();
                self.replies
                    .extend(format!("\x1b[{};{}R", row + 1, col + 1).into_bytes());
            }
            (None, None, 'n') if first == 5 => self.replies.extend(b"\x1b[0n"),
            (None, None, 'c') if first == 0 => self.replies.extend(b"\x1b[?62;22c"),
            (Some(b'?'), None, 'u') => {
                let flags = self.flags(screen.alternate_screen());
                self.replies.extend(format!("\x1b[?{flags}u").into_bytes());
            }
            (Some(operation @ (b'>' | b'<' | b'=')), None, 'u') => {
                self.keyboard(screen, operation, first, param(1));
            }
            (Some(b'>'), None, 'm') if first == 4 || params.len() <= 1 && first == 0 => {
                self.modify_other_keys = (param(1) as u8).min(2);
            }
            (Some(b'?'), None, 'h' | 'l') => {
                for mode in params.iter().filter_map(|param| param.first()) {
                    match mode {
                        1004 => self.focus_reports = c == 'h',
                        2031 => self.scheme_reports = c == 'h',
                        _ => {}
                    }
                }
            }
            (Some(b'?'), None, 'n') if first == 996 => {
                if let Some(scheme) = lock(&self.palette).scheme {
                    self.replies
                        .extend(format!("\x1b[?997;{scheme}n").into_bytes());
                }
            }
            (Some(b'?'), Some(b'$'), 'p') => {
                let value = self.mode(screen, first);
                self.replies
                    .extend(format!("\x1b[?{first};{value}$y").into_bytes());
            }
            _ => {}
        }
    }

    fn on_scroll(&mut self, row: vt100::capture::RowContents<'_>, alternate: bool) {
        if !alternate {
            let history = &mut self.history;
            history.scratch.clear();
            let _ = row.write_formatted_basic(&mut history.scratch, &mut Default::default());
            history.keep();
        }
    }

    fn unhandled_osc(&mut self, _: &mut vt100::Screen, params: &[&[u8]]) {
        match params {
            [number @ (b"10" | b"11"), asked @ ..] => {
                let first = if *number == b"10" { 10 } else { 11 };
                for (i, _) in asked
                    .iter()
                    .enumerate()
                    .filter(|(_, value)| **value == b"?")
                {
                    if first + i <= 11 {
                        self.color(&(first + i).to_string());
                    }
                }
            }
            [b"4", pairs @ ..] => {
                for pair in pairs.chunks(2) {
                    if let [index, b"?"] = pair
                        && let Ok(index) = std::str::from_utf8(index)
                        && index.parse::<u8>().is_ok()
                    {
                        self.color(&format!("4;{index}"));
                    }
                }
            }
            [b"777", b"nui-agent", provider, data] => match crate::agent::read(provider, data) {
                Ok(signal) => self.effects.push(Effect::Agent(signal)),
                Err(error) => eprintln!("warning: nui-neon Pi adapter: {error}"),
            },
            [b"9", b"4", rest @ ..] => {
                let number = |i: usize| {
                    rest.get(i)
                        .and_then(|n| std::str::from_utf8(n).ok()?.parse::<u8>().ok())
                        .unwrap_or(0)
                };
                let (state, percent) = (number(0), number(1).min(100));
                self.progress = (state != 0).then(|| (state, percent, Instant::now()));
                self.effects.push(Effect::Notify(
                    format!("\x1b]9;4;{state};{percent}\x07").into_bytes(),
                ));
            }
            [b"9", text @ ..] if !text.is_empty() => {
                let text = plain(text);
                self.effects
                    .push(Effect::Notify(format!("\x1b]9;{text}\x07").into_bytes()));
            }
            [b"777", b"notify", text @ ..] => {
                let text = plain(text);
                self.effects.push(Effect::Notify(
                    format!("\x1b]777;notify;{text}\x07").into_bytes(),
                ));
            }
            _ => {}
        }
    }
}

fn wheel_input(parser: &vt100::Parser<Replies>, up: bool, at: (u16, u16)) -> Option<Vec<u8>> {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use vt100::{MouseProtocolEncoding, MouseProtocolMode};

    let screen = parser.screen();
    if screen.mouse_protocol_mode() != MouseProtocolMode::None {
        let (rows, cols) = screen.size();
        if at.0 >= cols.get() || at.1 >= rows.get() {
            return None;
        }
        let (button, x, y) = (
            64 + u32::from(!up),
            u32::from(at.0) + 1,
            u32::from(at.1) + 1,
        );
        let encoding = screen.mouse_protocol_encoding();
        if encoding == MouseProtocolEncoding::Sgr {
            return Some(format!("\x1b[<{button};{x};{y}M").into_bytes());
        }
        let mut bytes = b"\x1b[M".to_vec();
        for n in [button, x, y].map(|n| n + 32) {
            if encoding == MouseProtocolEncoding::Utf8 {
                bytes.extend(char::from_u32(n)?.encode_utf8(&mut [0; 4]).as_bytes());
            } else {
                bytes.push(u8::try_from(n).ok()?);
            }
        }
        Some(bytes)
    } else if screen.alternate_screen() {
        let arrow = KeyEvent::new(
            if up { KeyCode::Up } else { KeyCode::Down },
            KeyModifiers::NONE,
        );
        Some(keys::encode(&arrow, parser.callbacks().keys(screen)).repeat(WHEEL as usize))
    } else {
        None
    }
}

fn pty_size(rows: u16, cols: u16) -> PtySize {
    PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
    }
}

fn dimension(n: u16) -> NonZeroU16 {
    NonZeroU16::new(n).unwrap_or(NonZeroU16::MIN)
}

pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

mod process {
    #[cfg(target_os = "macos")]
    pub fn name(pid: i32) -> Option<String> {
        let mut buffer = [0u8; 256];
        // SAFETY: buffer length matches passed size.
        let length =
            unsafe { libc::proc_name(pid, buffer.as_mut_ptr().cast(), buffer.len() as u32) };
        (length > 0).then(|| String::from_utf8_lossy(&buffer[..length as usize]).into_owned())
    }

    #[cfg(target_os = "macos")]
    pub fn cwd(pid: i32) -> Option<String> {
        let mut info = std::mem::MaybeUninit::<libc::proc_vnodepathinfo>::zeroed();
        let size = std::mem::size_of::<libc::proc_vnodepathinfo>() as libc::c_int;
        // SAFETY: buffer has exact size of proc_vnodepathinfo.
        let written = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDVNODEPATHINFO,
                0,
                info.as_mut_ptr().cast(),
                size,
            )
        };
        if written != size {
            return None;
        }
        // SAFETY: proc_pidinfo wrote the full structure.
        let info = unsafe { info.assume_init() };
        let path: Vec<u8> = info
            .pvi_cdir
            .vip_path
            .as_flattened()
            .iter()
            .take_while(|&&c| c != 0)
            .map(|&c| c as u8)
            .collect();
        (!path.is_empty()).then(|| String::from_utf8_lossy(&path).into_owned())
    }

    #[cfg(target_os = "linux")]
    pub fn name(pid: i32) -> Option<String> {
        let name = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
        Some(name.trim_end().to_string())
    }

    #[cfg(target_os = "linux")]
    pub fn cwd(pid: i32) -> Option<String> {
        let path = std::fs::read_link(format!("/proc/{pid}/cwd")).ok()?;
        Some(path.to_string_lossy().into_owned())
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    pub fn name(_: i32) -> Option<String> {
        None
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    pub fn cwd(_: i32) -> Option<String> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn emulator() -> (vt100::Parser<Replies>, Arc<Mutex<Palette>>) {
        let palette = Arc::new(Mutex::new(Palette::default()));
        let size = NonZeroU16::new(5).unwrap();
        let parser = vt100::Parser::new_with_callbacks(
            size,
            size.saturating_mul(size),
            0,
            Replies::new(palette.clone()),
        );
        (parser, palette)
    }

    fn answer(parser: &mut vt100::Parser<Replies>, bytes: &str) -> String {
        feed(parser, bytes.as_bytes(), false);
        String::from_utf8(std::mem::take(&mut parser.callbacks_mut().replies)).unwrap()
    }

    #[test]
    fn negotiates_kitty_modify_other_keys_colors_and_effects() {
        let (mut parser, palette) = emulator();
        assert_eq!(answer(&mut parser, "\x1b[>7u\x1b[?u"), "\x1b[?1u");
        assert_eq!(
            parser.callbacks().keys(parser.screen()).kitty,
            keys::DISAMBIGUATE
        );
        *lock(&palette) = Palette {
            scheme: Some(1),
            colors: BTreeMap::from([("11".into(), "rgb:00/00/00".into())]),
        };
        assert_eq!(
            answer(&mut parser, "\x1b]11;?\x07\x1b[?996n"),
            "\x1b]11;rgb:00/00/00\x07\x1b[?997;1n"
        );
        answer(&mut parser, "\x07\x1b]9;4;1;55\x07");
        assert_eq!(parser.callbacks().progress(), Some((1, 55)));
        assert_eq!(parser.callbacks().effects.len(), 2);
    }
}
