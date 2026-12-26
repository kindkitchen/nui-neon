//! Framed local Unix domain socket transport and outer-terminal diff renderer.
//! Clients send events, never stale replacement states.

use std::{
    fs,
    io::{self, Read, Write},
    net::Shutdown,
    os::unix::{fs::MetadataExt, net::UnixStream},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        mpsc::{self, Sender, SyncSender},
    },
    thread,
    time::Duration,
};

use ratatui::{
    Frame, Terminal, TerminalOptions, Viewport,
    backend::CrosstermBackend,
    buffer::{Buffer, Cell},
    layout::Rect,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::{
    app::Event,
    runtime::{Palette, lock},
    store::mkdir,
};

pub const VERSION: u32 = 1;
pub const RELEASE: &str = env!("CARGO_PKG_VERSION");
pub const PROTOCOL_MISMATCH: &str = "client/server protocol mismatch";
pub const RELEASE_MISMATCH: &str = "client/server release mismatch";
const MAX_MESSAGE: usize = 8 * 1024 * 1024;
/// Clears the screen without pushing blank rows into outer terminal scrollback.
pub const CLEAR: &[u8] = b"\x1b[m\x1b[H\x1b[J";
const PUSHED_BYTES: usize = 64 << 10;
const PUSHED_ROWS: usize = 128;

#[derive(Debug, Serialize, Deserialize)]
pub enum Request {
    Attach {
        version: u32,
        #[serde(default)]
        release: String,
        target: Option<String>,
        profile: Option<String>,
        config: PathBuf,
        cwd: Option<String>,
        size: (u16, u16),
        #[serde(default)]
        tty: Option<String>,
    },
    Input(crossterm::event::Event),
    Keyboard(u16),
    Colors(Palette),
    Switch {
        target: Option<String>,
        from_pane: u64,
        cwd: Option<String>,
    },
    Call {
        name: String,
        from_pane: u64,
    },
    List,
    Reload,
    Kill {
        apply: bool,
    },
    PrepareRelaunch {
        from_pane: u64,
    },
    Relaunch,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Relaunch {
    pub binary: PathBuf,
    pub target: Option<String>,
    pub profile: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum Response {
    Ready { version: u32, client: u64 },
    Frame(Vec<u8>),
    Screen(bool),
    Result(Result<String, String>),
    RelaunchReady(PathBuf),
    Relaunch(Relaunch),
    Closed,
}

pub fn check_attach(version: u32, release: &str) -> Result<(), String> {
    if version != VERSION {
        return Err(format!("{PROTOCOL_MISMATCH}; server release is {RELEASE}"));
    }
    if release != RELEASE {
        return Err(format!(
            "{RELEASE_MISMATCH}: client {release}, server {RELEASE}"
        ));
    }
    Ok(())
}

pub fn send<T: Serialize>(writer: &mut impl Write, value: &T) -> io::Result<()> {
    let bytes = serde_json::to_vec(value).map_err(io::Error::other)?;
    if bytes.len() > MAX_MESSAGE {
        return Err(io::Error::other("message too large"));
    }
    writer.write_all(&(bytes.len() as u32).to_be_bytes())?;
    writer.write_all(&bytes)?;
    writer.flush()
}

pub fn receive<T: DeserializeOwned>(reader: &mut impl Read) -> io::Result<T> {
    let mut length = [0; 4];
    reader.read_exact(&mut length)?;
    let length = u32::from_be_bytes(length) as usize;
    if length > MAX_MESSAGE {
        return Err(io::Error::other("message too large"));
    }
    let mut bytes = vec![0; length];
    reader.read_exact(&mut bytes)?;
    serde_json::from_slice(&bytes).map_err(io::Error::other)
}

pub fn socket_path(state: &Path) -> PathBuf {
    let hash = state
        .as_os_str()
        .as_encoded_bytes()
        .iter()
        .fold(0xcbf29ce484222325u64, |hash, byte| {
            (hash ^ *byte as u64).wrapping_mul(0x100000001b3)
        });
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    // SAFETY: geteuid has no preconditions.
    base.join(format!("nui-neon-{}", unsafe { libc::geteuid() }))
        .join(format!("{hash:016x}.sock"))
}

pub fn prepare_socket(path: &Path) -> Result<(), String> {
    let parent = path.parent().ok_or("socket has no parent")?;
    mkdir(parent)?;
    let metadata = fs::symlink_metadata(parent).map_err(|error| error.to_string())?;
    if !metadata.is_dir()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o077 != 0
    {
        return Err(format!(
            "{} must be a private directory owned by this user",
            parent.display()
        ));
    }
    if path.as_os_str().as_encoded_bytes().len() >= 104 {
        return Err("socket path too long; use a shorter XDG_RUNTIME_DIR".into());
    }
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.to_string()),
    }
}

#[derive(Clone, Default)]
pub struct FrameWriter(Arc<Mutex<Vec<u8>>>);
impl Write for FrameWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        lock(&self.0).extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub struct Render {
    pub terminal: Terminal<CrosstermBackend<FrameWriter>>,
    output: FrameWriter,
    size: (u16, u16),
    shown: Buffer,
    alternate: bool,
    history: usize,
    synchronized: bool,
}

impl Render {
    pub fn new(rows: u16, cols: u16) -> Result<Self, String> {
        Self::open((rows, cols), CLEAR.to_vec())
    }

    fn open(size: (u16, u16), bytes: Vec<u8>) -> Result<Self, String> {
        let output = FrameWriter(Arc::new(Mutex::new(bytes)));
        let area = area(size.0, size.1);
        let terminal = Terminal::with_options(
            CrosstermBackend::new(output.clone()),
            TerminalOptions {
                viewport: Viewport::Fixed(area),
            },
        )
        .map_err(|error| error.to_string())?;
        Ok(Self {
            terminal,
            output,
            size,
            shown: Buffer::empty(area),
            alternate: false,
            history: 0,
            synchronized: false,
        })
    }

    fn reopen(&mut self, size: (u16, u16), mut bytes: Vec<u8>) -> Result<(), String> {
        bytes.extend(CLEAR);
        let render = Self::open(size, bytes)?;
        *self = Self {
            alternate: self.alternate,
            history: self.history,
            ..render
        };
        Ok(())
    }

    pub fn resize(&mut self, rows: u16, cols: u16) -> Result<(), String> {
        let mut bytes = Vec::new();
        if !self.alternate {
            let back = usize::from(rows.saturating_sub(self.size.0)).min(self.history);
            if back > 0 {
                bytes.extend(b"\x1b[9999H");
                bytes.resize(bytes.len() + back, b'\n');
            }
        }
        self.reopen((rows, cols), bytes)
    }

    pub fn cells(&self) -> &Buffer {
        &self.shown
    }

    pub fn alternate(&self) -> bool {
        self.alternate
    }

    pub fn switch(&mut self, alternate: bool) -> Result<(), String> {
        self.alternate = alternate;
        self.reopen(self.size, Vec::new())
    }

    pub fn forget(&mut self) {
        lock(&self.output.0).extend_from_slice(b"\x1b[3J");
        self.history = 0;
    }

    pub fn push<'a>(&mut self, rows: impl IntoIterator<Item = &'a str>) -> usize {
        let mut bytes: Vec<u8> = Vec::new();
        let mut count = 0;
        for row in rows {
            if bytes.len() >= PUSHED_BYTES || count >= PUSHED_ROWS {
                break;
            }
            let row = vt100::capture::basic_formatted_rows(row, self.size.1.max(1))
                .next()
                .unwrap_or_default();
            bytes.extend(b"\x1b[H\x1b[2K");
            bytes.extend(row.as_bytes());
            bytes.extend(b"\x1b[m\x1b[9999H\n");
            count += 1;
        }
        if count == 0 {
            return 0;
        }
        let mut output = lock(&self.output.0);
        if !std::mem::replace(&mut self.synchronized, true) {
            output.extend(b"\x1b[?2026h");
        }
        output.extend(b"\x1b[?25l\x1b[m");
        output.extend(bytes);
        drop(output);
        self.history = self.history.saturating_add(count);
        self.scroll(count);
        count
    }

    fn scroll(&mut self, rows: usize) {
        let width = usize::from(self.shown.area.width);
        let content = &mut self.shown.content;
        let gone = rows.saturating_mul(width).min(content.len());
        content.drain(..gone);
        content.resize(content.len() + gone, Cell::EMPTY);
        self.terminal
            .current_buffer_mut()
            .content
            .clone_from_slice(content);
        self.terminal.swap_buffers();
    }

    pub fn draw(&mut self, render: impl FnOnce(&mut Frame)) -> io::Result<()> {
        let frame = self.terminal.draw(render)?;
        self.shown.clone_from(frame.buffer);
        Ok(())
    }

    pub fn take(&mut self) -> Vec<u8> {
        let mut output = lock(&self.output.0);
        if std::mem::take(&mut self.synchronized) {
            output.extend(b"\x1b[?2026l");
        }
        std::mem::take(&mut *output)
    }
}

fn area(rows: u16, cols: u16) -> Rect {
    Rect::new(0, 0, cols.clamp(1, 500), rows.clamp(1, 250))
}

pub struct Peer {
    outgoing: SyncSender<Response>,
    socket: UnixStream,
    pub render: Option<Render>,
    writer: Option<thread::JoinHandle<()>>,
}

impl Peer {
    pub fn spawn(id: u64, stream: UnixStream, events: Sender<Event>) -> Result<Peer, String> {
        stream
            .set_nonblocking(false)
            .map_err(|error| error.to_string())?;
        let mut reader = stream.try_clone().map_err(|error| error.to_string())?;
        let mut writer = stream.try_clone().map_err(|error| error.to_string())?;
        writer
            .set_write_timeout(Some(Duration::from_secs(5)))
            .map_err(|error| error.to_string())?;
        let (outgoing, replies) = mpsc::sync_channel(8);
        let input = events.clone();
        thread::spawn(move || {
            while let Ok(request) = receive(&mut reader) {
                if input.send(Event::Request(id, request)).is_err() {
                    break;
                }
            }
            let _ = input.send(Event::Disconnected(id));
        });
        let writer_thread = thread::spawn(move || {
            for response in replies {
                let closing = matches!(
                    response,
                    Response::Result(_) | Response::Relaunch(_) | Response::Closed
                );
                if send(&mut writer, &response).is_err() || closing {
                    break;
                }
            }
            let _ = writer.shutdown(Shutdown::Both);
            let _ = events.send(Event::Disconnected(id));
        });
        Ok(Peer {
            outgoing,
            socket: stream,
            render: None,
            writer: Some(writer_thread),
        })
    }

    pub fn send(&self, response: Response) -> bool {
        self.outgoing.try_send(response).is_ok()
    }

    pub fn finish(&mut self, response: Response) {
        if !self.send(response) {
            let _ = self.socket.shutdown(Shutdown::Both);
        }
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
    }
}

impl Drop for Peer {
    fn drop(&mut self) {
        let _ = self.socket.shutdown(Shutdown::Both);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_framing_and_version_checks() {
        let mut bytes = Vec::new();
        send(&mut bytes, &Request::Kill { apply: false }).unwrap();
        assert!(matches!(
            receive::<Request>(&mut bytes.as_slice()).unwrap(),
            Request::Kill { apply: false }
        ));
        assert!(check_attach(VERSION, RELEASE).is_ok());
        assert!(
            check_attach(VERSION + 1, RELEASE)
                .unwrap_err()
                .starts_with(PROTOCOL_MISMATCH)
        );
        assert!(
            check_attach(VERSION, "0.0.0")
                .unwrap_err()
                .starts_with(RELEASE_MISMATCH)
        );
    }
}
