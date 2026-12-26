//! Thin terminal client: raw input in, rendered frames out.
//! Holds no local state copy or PTY children so disconnecting never stops panes.

use std::{
    ffi::CStr,
    fs::OpenOptions,
    io::{self, Write},
    os::{
        fd::RawFd,
        unix::{fs::OpenOptionsExt, net::UnixStream, process::CommandExt},
    },
    path::Path,
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicI32, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use crossterm::{
    cursor::Show,
    event::{DisableBracketedPaste, EnableBracketedPaste, Event},
    execute, terminal,
};

use crate::{
    cli::Options,
    input::{Decoder, Input},
    ipc::{self, Request, Response},
    runtime::Palette,
    store::{mkdir, suffixed},
};

const SETUP: &[u8] = b"\x1b[22;2t\x1b[>7u\x1b[?1004h\x1b[?2031h";
const TEARDOWN: &[u8] =
    b"\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b]22;default\x07\x1b[<u\x1b[?1004l\x1b[?2031l\x1b[23;2t";
const MODIFY_OTHER_KEYS: &[u8] = b"\x1b[>4;2m";
const MODIFY_OTHER_KEYS_OFF: &[u8] = b"\x1b[>4;0m";
const ALTERNATE_SCREEN: &[u8] = b"\x1b[?1049h\x1b[>7u";
const MAIN_SCREEN: &[u8] = b"\x1b[<u\x1b[?1049l";
const ESCAPE: Duration = Duration::from_millis(25);

static MODIFYING: AtomicBool = AtomicBool::new(false);
static ALTERNATE: AtomicBool = AtomicBool::new(false);
static RESIZED: AtomicI32 = AtomicI32::new(-1);

extern "C" fn resized(_: libc::c_int) {
    let fd = RESIZED.load(Ordering::Relaxed);
    if fd >= 0 {
        // SAFETY: write is async-signal-safe; non-blocking pipe.
        unsafe { libc::write(fd, [1u8].as_ptr().cast(), 1) };
    }
}

fn colors() -> Vec<u8> {
    let mut questions = b"\x1b]10;?\x07\x1b]11;?\x07".to_vec();
    for index in 0..16 {
        questions.extend(format!("\x1b]4;{index};?\x07").into_bytes());
    }
    questions.extend(b"\x1b[c");
    questions
}

fn tell(bytes: &[u8]) {
    let mut out = io::stdout().lock();
    let _ = out.write_all(bytes).and_then(|()| out.flush());
}

pub fn connect(state: &Path) -> io::Result<UnixStream> {
    UnixStream::connect(ipc::socket_path(state))
}

pub fn start(options: &Options) -> Result<UnixStream, String> {
    if let Ok(stream) = connect(&options.state) {
        return Ok(stream);
    }
    mkdir(options.state.parent().ok_or("state has no parent")?)?;
    let log_path = suffixed(&options.state, ".server.log");
    let log = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(&log_path)
        .map_err(|error| error.to_string())?;
    let mut command = Command::new(std::env::current_exe().map_err(|error| error.to_string())?);
    command.args([
        "--state",
        options.state.to_str().ok_or("non-UTF8 state path")?,
        "--config",
        options.config.to_str().ok_or("non-UTF8 config path")?,
        "server",
    ]);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log);
    // SAFETY: setsid is async-signal-safe; detach daemon from client TTY.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    }
    let mut child = command.spawn().map_err(|error| error.to_string())?;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(stream) = connect(&options.state) {
            return Ok(stream);
        }
        if let Some(status) = child.try_wait().map_err(|error| error.to_string())? {
            for _ in 0..25 {
                if let Ok(stream) = connect(&options.state) {
                    return Ok(stream);
                }
                thread::sleep(Duration::from_millis(40));
            }
            return Err(format!(
                "server exited ({status}); see {}",
                log_path.display()
            ));
        }
        if Instant::now() >= deadline {
            return Err(format!("server did not start; see {}", log_path.display()));
        }
        thread::sleep(Duration::from_millis(40));
    }
}

fn exchange(stream: &mut UnixStream, request: Request) -> io::Result<Response> {
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    ipc::send(stream, &request)?;
    ipc::receive(stream)
}

pub fn control(mut stream: UnixStream, request: Request) -> Result<String, String> {
    match exchange(&mut stream, request).map_err(|error| error.to_string())? {
        Response::Result(result) => result,
        _ => Err("unexpected server response".into()),
    }
}

pub fn prepare_relaunch(state: &Path, binary: &Path, from_pane: u64) -> Result<UnixStream, String> {
    let mut stream =
        connect(state).map_err(|error| format!("cannot reach this catalog: {error}"))?;
    match exchange(&mut stream, Request::PrepareRelaunch { from_pane }) {
        Ok(Response::RelaunchReady(path)) if path == binary => Ok(stream),
        Ok(Response::RelaunchReady(path)) => Err(format!(
            "the server uses {} but this pane would install {}; use the same Cargo install root",
            path.display(),
            binary.display(),
        )),
        Ok(Response::Result(Err(error))) => Err(error),
        _ => {
            Err("the running server could not prepare a relaunch; update from outside first".into())
        }
    }
}

struct TerminalGuard;
impl TerminalGuard {
    fn enter(rows: u16) -> Result<Self, String> {
        terminal::enable_raw_mode().map_err(|error| error.to_string())?;
        let guard = TerminalGuard;
        execute!(io::stdout(), EnableBracketedPaste).map_err(|error| error.to_string())?;
        let mut questions = vec![b'\n'; usize::from(rows.saturating_sub(1))];
        questions.extend(SETUP);
        questions.extend(b"\x1b[?u\x1b[?996n");
        questions.extend(colors());
        tell(&questions);
        Ok(guard)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        if ALTERNATE.swap(false, Ordering::Relaxed) {
            tell(MAIN_SCREEN);
        }
        tell(TEARDOWN);
        if MODIFYING.load(Ordering::Relaxed) {
            tell(MODIFY_OTHER_KEYS_OFF);
        }
        tell(ipc::CLEAR);
        let _ = execute!(io::stdout(), Show, DisableBracketedPaste);
        let _ = terminal::disable_raw_mode();
    }
}

fn tty() -> Option<String> {
    let mut name = [0 as libc::c_char; 256];
    // SAFETY: ttyname_r writes NUL-terminated string into buffer.
    let failed = unsafe { libc::ttyname_r(libc::STDOUT_FILENO, name.as_mut_ptr(), name.len()) };
    (failed == 0).then(|| {
        // SAFETY: succeeded, so buffer is NUL-terminated.
        unsafe { CStr::from_ptr(name.as_ptr()) }
            .to_string_lossy()
            .into_owned()
    })
}

fn resizes() -> Result<RawFd, String> {
    let mut fds = [0; 2];
    // SAFETY: valid descriptors and async-signal-safe SIGWINCH handler.
    unsafe {
        if libc::pipe(fds.as_mut_ptr()) != 0 {
            return Err(io::Error::last_os_error().to_string());
        }
        for fd in fds {
            libc::fcntl(fd, libc::F_SETFL, libc::O_NONBLOCK);
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
        }
        RESIZED.store(fds[1], Ordering::Relaxed);
        libc::signal(libc::SIGWINCH, resized as *const () as libc::sighandler_t);
    }
    Ok(fds[0])
}

struct Talk {
    asked: usize,
    kitty: bool,
    palette: Palette,
    sent: Option<Palette>,
}

impl Talk {
    fn answer(&mut self, input: Input) -> Option<Request> {
        match input {
            Input::Event(event) => return Some(Request::Input(event)),
            Input::Keyboard(flags) => {
                self.kitty = flags != 0;
                return Some(Request::Keyboard(flags));
            }
            Input::Color(name, value) => {
                self.palette.colors.insert(name, value);
            }
            Input::Scheme(scheme) => {
                self.palette.scheme = Some(scheme);
                if self.asked == 0 {
                    self.asked += 1;
                    tell(&colors());
                }
            }
            Input::Attributes => {
                self.asked = self.asked.saturating_sub(1);
                if self.asked == 0 {
                    if !self.kitty && !MODIFYING.swap(true, Ordering::Relaxed) {
                        tell(MODIFY_OTHER_KEYS);
                    }
                    let told = self.palette.scheme.is_some() || !self.palette.colors.is_empty();
                    if told && self.sent.as_ref() != Some(&self.palette) {
                        self.sent = Some(self.palette.clone());
                        return Some(Request::Colors(self.palette.clone()));
                    }
                }
            }
        }
        None
    }
}

fn listen(mut stream: UnixStream, resized: RawFd, mut size: (u16, u16)) {
    let mut decoder = Decoder::default();
    let mut talk = Talk {
        asked: 1,
        kitty: false,
        palette: Palette::default(),
        sent: None,
    };
    let mut buffer = [0u8; 16 * 1024];
    loop {
        let timeout = if decoder.pending() {
            ESCAPE.as_millis() as libc::c_int
        } else {
            250
        };
        let mut fds = [
            libc::pollfd {
                fd: libc::STDIN_FILENO,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: resized,
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: two valid pollfd structs.
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout) };
        if ready < 0 {
            continue;
        }
        let mut inputs = Vec::new();
        if fds[1].revents != 0 {
            // SAFETY: valid buffer for pipe drain.
            while unsafe { libc::read(resized, buffer.as_mut_ptr().cast(), buffer.len()) } > 0 {}
        }
        if let Ok(now @ (cols, rows)) = terminal::size()
            && now != size
        {
            size = now;
            inputs.push(Input::Event(Event::Resize(cols, rows)));
        }
        if fds[0].revents != 0 {
            // SAFETY: valid buffer for stdin read.
            let count =
                unsafe { libc::read(libc::STDIN_FILENO, buffer.as_mut_ptr().cast(), buffer.len()) };
            match count {
                0 => return,
                count if count > 0 => inputs.extend(decoder.feed(&buffer[..count as usize])),
                _ if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted => {}
                _ => return,
            }
        } else if ready == 0 {
            inputs.extend(decoder.flush());
        }
        for input in inputs {
            if let Some(request) = talk.answer(input)
                && ipc::send(&mut stream, &request).is_err()
            {
                return;
            }
        }
    }
}

pub fn attach(
    mut stream: UnixStream,
    options: &Options,
    target: Option<String>,
) -> Result<(), String> {
    let (cols, rows) = terminal::size().map_err(|error| error.to_string())?;
    let request = Request::Attach {
        version: ipc::VERSION,
        release: ipc::RELEASE.into(),
        target,
        profile: options.profile.clone(),
        config: options.config.clone(),
        cwd: std::env::current_dir()
            .ok()
            .map(|path| path.display().to_string()),
        size: (rows, cols),
        tty: tty(),
    };
    ipc::send(&mut stream, &request).map_err(|error| error.to_string())?;
    let mismatch = match ipc::receive(&mut stream).map_err(|error| error.to_string())? {
        Response::Ready { version, .. } if version == ipc::VERSION => None,
        Response::Ready { .. } => Some(ipc::PROTOCOL_MISMATCH.into()),
        Response::Result(Err(error))
            if error.starts_with(ipc::PROTOCOL_MISMATCH)
                || error.starts_with(ipc::RELEASE_MISMATCH) =>
        {
            Some(error)
        }
        Response::Result(Err(error)) => return Err(error),
        _ => return Err("unexpected attach response".into()),
    };
    if let Some(error) = mismatch {
        return Err(format!(
            "{error}. Client release {} needs a matching server. To upgrade this catalog, \
             run `nui-neon kill --apply` with the same --state, then attach again. \
             This stops running pane programs.",
            ipc::RELEASE
        ));
    }
    let guard = TerminalGuard::enter(rows)?;
    crate::server::signals();
    let resized = resizes()?;
    let input = stream.try_clone().map_err(|error| error.to_string())?;
    thread::spawn(move || listen(input, resized, (cols, rows)));
    let (sent, received) = mpsc::sync_channel(8);
    thread::spawn(move || {
        while let Ok(response) = ipc::receive::<Response>(&mut stream) {
            if sent.send(response).is_err() {
                break;
            }
        }
    });
    loop {
        if crate::server::stopped() {
            return Ok(());
        }
        match received.recv_timeout(Duration::from_millis(50)) {
            Ok(Response::Frame(bytes)) => {
                let mut out = io::stdout().lock();
                out.write_all(&bytes)
                    .and_then(|()| out.flush())
                    .map_err(|error| error.to_string())?;
            }
            Ok(Response::Screen(alternate)) => {
                if ALTERNATE.swap(alternate, Ordering::Relaxed) != alternate {
                    tell(if alternate {
                        ALTERNATE_SCREEN
                    } else {
                        MAIN_SCREEN
                    });
                }
            }
            Ok(Response::Relaunch(relaunch)) => {
                drop(guard);
                return restart(options, relaunch);
            }
            Ok(Response::Closed) | Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
            Ok(Response::Result(Err(error))) => return Err(error),
            _ => {}
        }
    }
}

fn restart(options: &Options, relaunch: ipc::Relaunch) -> Result<(), String> {
    let mut command = Command::new(&relaunch.binary);
    command
        .arg("--state")
        .arg(&options.state)
        .arg("--config")
        .arg(&options.config);
    if let Some(profile) = relaunch.profile {
        command.args(["--profile", &profile]);
    }
    command.arg("attach");
    if let Some(target) = relaunch.target {
        command.arg(target);
    }
    let error = command.exec();
    Err(format!(
        "cannot relaunch {}: {error}",
        relaunch.binary.display()
    ))
}
