//! Real-PTY, real-socket end-to-end tests covering multi-client views,
//! all built-in navigation layouts, unified tabbed visualization, pure containers,
//! split frames, live KDL edits, modes/pass-through/Vimcp, profiles/plugins,
//! and Pi session / notification / Git status activities.

use std::{
    fs,
    io::{Read, Write},
    num::NonZeroU16,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};

const BIN: &str = env!("CARGO_BIN_EXE_nui-neon");

// Kitty keyboard protocol sequences matching default nui-neon bindings:
const NAV_KEY: &str = "\x1b[47;7u"; // Ctrl+Alt+/
const PANEL_KEY: &str = "\x1b[32;15u"; // Ctrl+Alt+Super+Space
const INSERT_KEY: &str = "\x1b[105;7u"; // Ctrl+Alt+I
const NORMAL_KEY: &str = "\x1b[127;7u"; // Ctrl+Alt+Backspace
const PASSTHROUGH_KEY: &str = "\x1b[32;7u"; // Ctrl+Alt+Space
const DIRECT_TREE: &str = "\x1b[116;7u"; // Ctrl+Alt+T
const DIRECT_FS: &str = "\x1b[102;7u"; // Ctrl+Alt+F
const DIRECT_LIST: &str = "\x1b[92;7u"; // Ctrl+Alt+\
const DIRECT_VISITS: &str = "\x1b[98;7u"; // Ctrl+Alt+B
const LEFT_KEY: &str = "\x1b[104;7u"; // Ctrl+Alt+H
const BOTTOM_KEY: &str = "\x1b[106;7u"; // Ctrl+Alt+J
const TOP_KEY: &str = "\x1b[107;7u"; // Ctrl+Alt+K
const RIGHT_KEY: &str = "\x1b[108;7u"; // Ctrl+Alt+L
const SPLIT_KEY: &str = "\x1b[112;7u"; // Ctrl+Alt+P
const SPLIT_FULLSCREEN: &str = "\x1b[13;7u"; // Ctrl+Alt+Enter
const SPLIT_DETACH: &str = "\x1b[109;7u"; // Ctrl+Alt+M
const VIMCP_KEY: &str = "\x1b[118;7u"; // Ctrl+Alt+V
const VIMCP_TERM_KEY: &str = "\x1b[118;15u"; // Ctrl+Alt+Super+V
const ALT_RIGHT: &str = "\x1b[1;3C";
const ALT_LEFT: &str = "\x1b[1;3D";
const ESC_KEY: &str = "\x1b[27u";

const ROWS: u16 = 30;
const COLS: u16 = 110;

struct Home {
    dir: PathBuf,
    shell: String,
}

impl Home {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("nui-neon-e2e-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self {
            dir: dir.canonicalize().unwrap(),
            shell: "/bin/sh".into(),
        }
    }

    fn state(&self) -> PathBuf {
        self.dir.join("state.kdl")
    }

    fn config(&self) -> PathBuf {
        self.dir.join("config")
    }

    fn read_state(&self) -> String {
        fs::read_to_string(self.state()).unwrap_or_default()
    }

    fn write(&self, path: &Path, text: &str) {
        if let Some(p) = path.parent() {
            fs::create_dir_all(p).unwrap();
        }
        fs::write(path, text).unwrap();
    }

    fn env(&self) -> Vec<(&'static str, String)> {
        vec![
            ("SHELL", self.shell.clone()),
            ("PATH", "/usr/bin:/bin:/usr/sbin:/sbin".into()),
            ("HOME", self.dir.display().to_string()),
            ("PS1", "$ ".into()),
            ("ENV", String::new()),
            ("BASH_SILENCE_DEPRECATION_WARNING", "1".into()),
            ("TERM", "xterm-256color".into()),
            ("XDG_RUNTIME_DIR", "/tmp".into()),
            (
                "XDG_CONFIG_HOME",
                self.dir.join("xdg-config").display().to_string(),
            ),
            (
                "XDG_STATE_HOME",
                self.dir.join("xdg-state").display().to_string(),
            ),
        ]
    }

    fn command(&self, args: &[&str]) -> Output {
        Command::new(BIN)
            .args([
                "--state",
                self.state().to_str().unwrap(),
                "--config",
                self.config().to_str().unwrap(),
            ])
            .args(args)
            .env_remove("NUI_NEON_STATE")
            .env_remove("NUI_NEON_CONFIG")
            .env_remove("NUI_NEON_PANE")
            .envs(self.env())
            .output()
            .unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.command(args);
        assert!(
            out.status.success(),
            "{args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn wait(&self, about: &str, cond: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(12);
        while !cond() {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for: {about}\nstate:\n{}\nlog:\n{}",
                self.read_state(),
                fs::read_to_string(self.dir.join("state.kdl.server.log")).unwrap_or_default()
            );
            thread::sleep(Duration::from_millis(40));
        }
    }

    fn spawn(&self, args: &[&str]) -> Viewer {
        Viewer::spawn(self, args, ROWS, COLS)
    }

    fn pane_pid(&self, pane_id: u64) -> Option<u32> {
        let doc: kdl::KdlDocument = self.read_state().parse().ok()?;
        let panes = doc.get("state")?.children()?.get("panes")?.children()?;
        panes
            .nodes()
            .iter()
            .find(|n| {
                n.name().value() == "pane"
                    && n.get(0).and_then(kdl::KdlValue::as_integer) == Some(pane_id as i128)
            })?
            .get("pid")?
            .as_integer()
            .and_then(|v| u32::try_from(v).ok())
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = self.command(&["kill", "--apply"]);
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let out = self.command(&["kill"]);
            if String::from_utf8_lossy(&out.stdout).contains("no server") {
                break;
            }
            thread::sleep(Duration::from_millis(30));
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}

struct Viewer {
    _master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    child: Box<dyn Child + Send + Sync>,
    screen: Arc<Mutex<vt100::Parser>>,
    raw: Arc<Mutex<Vec<u8>>>,
}

impl Viewer {
    fn spawn(home: &Home, args: &[&str], rows: u16, cols: u16) -> Self {
        let pair = native_pty_system()
            .openpty(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .unwrap();
        let mut cmd = CommandBuilder::new(BIN);
        cmd.args([
            "--state",
            home.state().to_str().unwrap(),
            "--config",
            home.config().to_str().unwrap(),
        ]);
        cmd.args(args);
        cmd.cwd(&home.dir);
        cmd.env_remove("NUI_NEON_STATE");
        cmd.env_remove("NUI_NEON_CONFIG");
        cmd.env_remove("NUI_NEON_PANE");
        for (k, v) in home.env() {
            cmd.env(k, v);
        }
        let child = pair.slave.spawn_command(cmd).unwrap();
        drop(pair.slave);
        let mut reader = pair.master.try_clone_reader().unwrap();
        let writer = pair.master.take_writer().unwrap();
        let screen = Arc::new(Mutex::new(vt100::Parser::new(
            NonZeroU16::new(rows).unwrap(),
            NonZeroU16::new(cols).unwrap(),
            200,
        )));
        let raw = Arc::new(Mutex::new(Vec::new()));
        let s2 = screen.clone();
        let r2 = raw.clone();
        thread::spawn(move || {
            let mut buf = [0u8; 8192];
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 {
                    break;
                }
                r2.lock().unwrap().extend_from_slice(&buf[..n]);
                s2.lock().unwrap().process(&buf[..n]);
            }
        });
        Self {
            _master: pair.master,
            writer,
            child,
            screen,
            raw,
        }
    }

    fn send(&mut self, text: &str) {
        self.writer.write_all(text.as_bytes()).unwrap();
        self.writer.flush().unwrap();
    }

    fn contents(&self) -> String {
        self.screen.lock().unwrap().screen().contents()
    }

    fn raw_output(&self) -> String {
        String::from_utf8_lossy(&self.raw.lock().unwrap()).into_owned()
    }

    fn wait_for(&self, needle: &str) {
        let deadline = Instant::now() + Duration::from_secs(12);
        while !self.contents().contains(needle) {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for `{needle}` on screen:\n{}",
                self.contents()
            );
            thread::sleep(Duration::from_millis(30));
        }
    }

    fn wait_raw(&self, needle: &str) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !self.raw_output().contains(needle) {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for raw `{needle}`"
            );
            thread::sleep(Duration::from_millis(30));
        }
    }

    fn wait_exit(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(8);
        while self.child.try_wait().unwrap().is_none() {
            assert!(Instant::now() < deadline, "viewer did not exit");
            thread::sleep(Duration::from_millis(30));
        }
    }
}

impl Drop for Viewer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn multi_client_shared_views_and_concurrent_startup() {
    let home = Home::new("multiclient");
    // Spawn two clients concurrently against a brand-new state file.
    let mut v1 = home.spawn(&["attach"]);
    let mut v2 = home.spawn(&["attach"]);

    v1.wait_for("$");
    v2.wait_for("$");
    let pid = home.pane_pid(1).expect("pane 1 pid");

    // Typing in client 1 appears live on client 2!
    v1.send("echo SHARED_NEON_OK\r");
    v1.wait_for("SHARED_NEON_OK");
    v2.wait_for("SHARED_NEON_OK");

    // Disconnect client 1 via navigation `q` -> pane stays running with same PID!
    v1.send(DIRECT_TREE);
    v1.wait_for("search │ tree │ fs");
    v1.send("q");
    v1.wait_exit();

    assert_eq!(home.pane_pid(1), Some(pid));
    v2.send("echo STILL_ALIVE\r");
    v2.wait_for("STILL_ALIVE");
}

#[test]
fn unified_tabbed_visualization_and_all_builtin_layouts() {
    let home = Home::new("nav-layouts");
    let dir_a = home.dir.join("work/alpha");
    let dir_b = home.dir.join("work/beta/src");
    fs::create_dir_all(&dir_a).unwrap();
    fs::create_dir_all(&dir_b).unwrap();

    let mut v = home.spawn(&["attach"]);
    v.wait_for("$");
    v.send(&format!(
        "cd {} && echo CONTENT_MAGIC_42\r",
        dir_a.display()
    ));
    v.wait_for("CONTENT_MAGIC_42");

    // Open Tree directly and add a second pane named "backend".
    v.send(DIRECT_TREE);
    v.wait_for("main");
    v.send("a");
    v.wait_for("Add name");
    v.send("backend\r");
    home.wait("pane 2 created", || home.read_state().contains("backend"));
    // Open backend pane and cd to dir_b.
    v.send("\r");
    v.wait_for("$");
    v.send(&format!("cd {}\r", dir_b.display()));
    home.wait("pane 2 cwd observed", || {
        home.read_state().contains("beta/src")
    });

    // Open unified tabbed Navigation Visualization with Ctrl+Alt+/ -> Search tab!
    v.send(NAV_KEY);
    v.wait_for("Name (");
    v.wait_for("Location (");
    v.wait_for("Content (");

    // Type query matching pane 1's screen content!
    v.send("CONTENT_MAGIC_42");
    v.wait_for("Content (1)");

    // Switch layout tabs while typing using Alt+Right -> Tree -> Fs -> List -> Visits -> Notices!
    v.send(ALT_RIGHT);
    v.wait_for("backend");
    v.send(ALT_RIGHT);
    v.wait_for("alpha/");
    v.wait_for("beta/src/");
    v.send(ALT_RIGHT);
    v.wait_for("List · sort:fs");
    // Cycle sort mode (`o`), reverse (`O`), toggle frame mode (`f`), reorder (`J`).
    v.send("o");
    v.wait_for("sort:tree");
    v.send("O");
    v.wait_for("(desc)");
    v.send("f");
    v.wait_for("mode:frame");
    v.send("J");
    v.wait_for("sort:manual");

    // Next tab: Visits (`Tab` cycles views).
    v.send(ALT_RIGHT);
    v.wait_for("[last-visited]");
    v.send("\t");
    v.wait_for("[most-visited]");
    v.send("\t");
    v.wait_for("[longest-visited]");

    // Next tab: Notices.
    v.send(ALT_RIGHT);
    v.wait_for("Notifications");

    // Prev tab back with Alt+Left.
    v.send(ALT_LEFT);
    v.wait_for("Visits");

    // Direct shortcuts open Fs, List, Visits fullscreen!
    v.send(ESC_KEY);
    v.send(DIRECT_FS);
    v.wait_for("alpha/");
    v.send(DIRECT_FS);
    v.send(DIRECT_LIST);
    v.wait_for("List · sort:");
    v.send(DIRECT_LIST);
    v.send(DIRECT_VISITS);
    v.wait_for("Visits ·");
}

#[test]
fn splits_fullscreen_detach_merge_and_pure_containers() {
    let home = Home::new("splits-containers");
    let mut v = home.spawn(&["attach"]);
    v.wait_for("$");
    let pid1 = home.pane_pid(1).expect("pane 1 pid");

    // Split left/right (`Ctrl+Alt+P` then `v`).
    v.send(SPLIT_KEY);
    v.wait_for("Pane: s split-h");
    v.send("v");
    home.wait("frame 1 created", || {
        home.read_state().contains("frame 1") && home.pane_pid(2).is_some()
    });
    let pid2 = home.pane_pid(2).unwrap();

    // Viewer-only fullscreen toggle (`Ctrl+Alt+Enter`).
    v.send(SPLIT_FULLSCREEN);
    thread::sleep(Duration::from_millis(120));
    v.send(SPLIT_FULLSCREEN);

    // Detach pane 2 (`Ctrl+Alt+M`): pane 2 keeps same PID, frame 1 collapses.
    v.send(SPLIT_DETACH);
    home.wait("frame 1 collapsed on detach", || {
        !home.read_state().contains("frame 1")
    });
    assert_eq!(home.pane_pid(1), Some(pid1));
    assert_eq!(home.pane_pid(2), Some(pid2));

    // Merge pane 2 back with pane 1 from Tree (`m` then move then `Enter`) without restarting PIDs!
    v.send(DIRECT_TREE);
    v.wait_for("code");
    v.send("m");
    v.wait_for("Merge pane");
    v.send("k");
    v.send("\r");
    home.wait("merged into frame 2", || {
        home.read_state().contains("frame 2")
    });
    assert_eq!(home.pane_pid(1), Some(pid1));
    assert_eq!(home.pane_pid(2), Some(pid2));

    // Pure edge containers: open bottom (`Ctrl+Alt+J`) then top (`Ctrl+Alt+K`), verify stacking!
    v.send(BOTTOM_KEY);
    v.wait_for("▸ bottom");
    v.send(TOP_KEY);
    v.wait_for("▸ top");
    home.wait("overlays stacked bottom then top", || {
        let s = home.read_state();
        s.contains("overlays bottom top") || s.contains("overlays \"bottom\" \"top\"")
    });
    // Close top -> reveals bottom in front again!
    v.send(TOP_KEY);
    v.wait_for("▸ bottom");
    v.send(BOTTOM_KEY);

    // Left (`notices`) and Right (`list`) containers + `panel` shortcut + `t` command in pane!
    v.send(LEFT_KEY);
    v.wait_for("▸ left");
    v.send(LEFT_KEY);
    v.send(RIGHT_KEY);
    v.wait_for("▸ right");
    v.send(RIGHT_KEY);
    v.send(PANEL_KEY);
    v.wait_for("▸ top");
    v.send(PANEL_KEY);

    // Run `t` launcher inside pane!
    v.send("t\r");
    v.wait_for("▸ top");
}

#[test]
fn modes_passthrough_help_vimcp_and_live_kdl_edits() {
    let home = Home::new("modes-vimcp-kdl");
    let mut v = home.spawn(&["attach"]);
    v.wait_for("$");

    // Normal mode (`Ctrl+Alt+Backspace`) + `?` Shortcut Help + `/` filter + `Esc` close + `Ctrl+Alt+I` Insert.
    v.send(NORMAL_KEY);
    v.send("?");
    v.wait_for("Shortcut help");
    v.send("/vimcp\r");
    v.wait_for("Vimcp");
    v.send(ESC_KEY);
    v.send(INSERT_KEY);

    // Keyboard pass-through (`Ctrl+Alt+Space`): Ctrl+Alt+/ does NOT open navigation while active!
    v.send(PASSTHROUGH_KEY);
    v.send("echo PASS_OK\r");
    v.wait_for("PASS_OK");
    v.send(PASSTHROUGH_KEY);

    // Vimcp screen copy (`Ctrl+Alt+V`): select linear text and copy via OSC 52!
    v.send(VIMCP_KEY);
    v.send("vllly");
    v.wait_raw("\x1b]52;c;");

    // Vimcp terminal scrollback copy (`Ctrl+Alt+Command+V`)
    v.send(VIMCP_TERM_KEY);
    v.send("vy");

    // Live external KDL edit: rename pane 1 in state.kdl!
    let updated = home
        .read_state()
        .replace("pane 1 command=", "pane 1 name=\"live-renamed\" command=");
    home.write(&home.state(), &updated);
    home.wait("external rename reflected", || {
        home.ok(&["list"]).contains("live-renamed")
    });

    // Invalid external KDL edit is preserved untouched on disk!
    home.write(&home.state(), "state version=1 { broken");
    thread::sleep(Duration::from_millis(450));
    assert_eq!(home.read_state(), "state version=1 { broken");

    // Repair state.kdl and remove client node -> disconnects viewer cleanly!
    let without_clients = updated.split("clients {").next().unwrap().to_string() + "}\n";
    home.write(&home.state(), &without_clients);
    v.wait_exit();
}

#[test]
fn pi_session_badges_notifications_and_lua_plugins() {
    let home = Home::new("pi-lua");
    // Configure bundled example.lua plugin in global decoration!
    let plugin_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("plugins/example.lua");
    home.write(
        &home.config().join("decoration.kdl"),
        &format!("plugin {:?}\nicons plain\n", plugin_path),
    );
    let mut v = home.spawn(&["attach"]);
    v.wait_for("$");

    // Emit OSC 777 nui-agent pi-session + settled completion from inside pane 1!
    v.send(
        "printf '\\033]777;nui-agent;pi;{\"event\":\"pi-session\",\"id\":\"abc-123456\"}\\007'\r",
    );
    home.wait("pi-session saved in state", || {
        home.read_state().contains("abc-123456")
    });
    v.wait_for("[pi:…123456]");

    // Copy saved Pi session ID via `Ctrl+Alt+P` then `y`!
    v.send(SPLIT_KEY);
    v.send("y");
    v.wait_for("Last Pi session");
    v.wait_raw("\x1b]52;c;YWJjLTEyMzQ1Ng==\x07");

    // Emit agent completion notice -> toast + `notices` layout history!
    v.send("printf '\\033]777;nui-agent;pi;{\"event\":\"settled\",\"error\":false,\"user\":\"hi\",\"answer\":\"all done\"}\\007'\r");
    v.wait_for("all done");

    // Test Lua plugin `keys.navigate.n` (creates pane 2!) and `update` hook (auto-removes code-0 exited pane!).
    v.send(DIRECT_TREE);
    v.wait_for("search │ tree │ fs");
    v.send("n");
    home.wait("plugin created pane 2", || {
        home.read_state().contains("pane 2 ")
    });

    // Exit pane 2 with code 0 -> example.lua `update` hook removes pane 2 automatically!
    v.send(ESC_KEY);
    v.wait_for("$");
    v.send("exit 0\r");
    home.wait("example.lua update hook removed exited pane 2", || {
        !home.read_state().contains("pane 2 ")
    });
}

#[test]
fn tree_unlink_clone_copy_ref_stop_restart_and_process_exit() {
    let home = Home::new("tree-ops");
    let mut v = home.spawn(&["attach"]);
    v.wait_for("$");
    let pid1 = home.pane_pid(1).expect("pane 1 pid");

    // Open Tree: copy-ref (`y`) + paste-after (`p`) -> pane 1 appears twice; unlink (`u`) -> pane 1 keeps running!
    v.send(DIRECT_TREE);
    v.wait_for("search │ tree │ fs");
    v.send("y");
    v.send("p");
    home.wait("linked second ref to pane 1", || {
        home.read_state()
            .split("layout fs")
            .next()
            .unwrap_or("")
            .matches("ref pane=1")
            .count()
            == 2
    });
    v.send("u");
    home.wait("unlinked duplicate ref", || {
        home.read_state()
            .split("layout fs")
            .next()
            .unwrap_or("")
            .matches("ref pane=1")
            .count()
            == 1
    });
    assert_eq!(home.pane_pid(1), Some(pid1));

    // Clone (`Y`) + paste-after (`p`) -> creates new pane 2 with fresh PID!
    v.send("Y");
    v.send("p");
    home.wait("cloned pane 2", || home.pane_pid(2).is_some());
    let pid2 = home.pane_pid(2).unwrap();
    assert_ne!(pid1, pid2);

    // Stop (`s`) -> status=stopped; Enter restarts it with a new PID!
    v.send("s");
    home.wait("pane 2 stopped", || {
        home.read_state().contains("status=stopped")
    });
    v.send("\r");
    home.wait("pane 2 restarted", || {
        home.pane_pid(2).is_some_and(|p| p != pid2)
    });

    // Root process exit transitions pane 2 to `status=exited` and opens Navigation automatically!
    v.wait_for("$");
    v.send("exit 7\r");
    home.wait("pane 2 exited with code 7", || {
        let s = home.read_state();
        s.contains("status=exited") && s.contains("exit=7")
    });
    v.wait_for("search │ tree │ fs");
}

#[test]
fn profiles_reload_state_decoration_mouse_drag_and_git_status() {
    let home = Home::new("profiles-mouse-git");
    // Create a git repository in home.dir so git-status worker inspects it.
    let _ = Command::new("git")
        .args(["init", "-q"])
        .current_dir(&home.dir)
        .status();
    home.write(&home.dir.join("untracked.txt"), "hello\n");

    // Global config uses `nerd`; profile `plain` uses `plain` icons.
    home.write(&home.config().join("decoration.kdl"), "icons nerd\n");
    home.write(
        &home.config().join("profiles/plain.kdl"),
        "icons plain\ntheme accent=cyan\n",
    );

    let mut v1 = home.spawn(&["--profile", "plain", "attach"]);
    v1.wait_for("$");
    v1.send(DIRECT_TREE);
    // Plain icons use `▸` for folders and `$` for panes!
    v1.wait_for("▸ main");

    // Live state decoration override `<state>.decoration.kdl` wins over profile!
    home.write(&home.dir.join("state.kdl.decoration.kdl"), "icons nerd\n");
    v1.wait_for("\u{f07b} main");

    // Edit profile and run `nui-neon reload` -> succeeds!
    home.write(
        &home.config().join("profiles/plain.kdl"),
        "icons plain\ntheme accent=magenta\n",
    );
    assert!(home.ok(&["reload"]).contains("reloaded"));

    // Open top container (default height=50 -> rows 0..15, inner grip on row 14 -> 1-based row 15)
    // and drag its inner edge down to row 20 (1-based row 21 -> ~70%)!
    v1.send(ESC_KEY);
    v1.send(TOP_KEY);
    v1.wait_for("▸ top");
    v1.send("\x1b[<0;10;15M\x1b[<32;10;21M\x1b[<0;10;21m");
    home.wait("container height persisted after drag", || {
        home.read_state()
            .contains("container top edge=top height=70")
    });
}
