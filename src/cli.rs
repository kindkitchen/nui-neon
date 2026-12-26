//! CLI parsing, interactive `--repl` command builder, and command dispatch.

use std::{
    env, fs,
    io::{self, Write},
    path::{Component, Path, PathBuf},
};

use ratatui::{
    crossterm::event::{self, Event, KeyCode, KeyEventKind},
    style::Style,
    text::Line,
    widgets::{Block, List, ListItem, ListState},
};

use crate::{app, client, config, ipc::Request, kdl_codec, lifecycle, state::State};

pub const USAGE: &str = "\
nui-neon: terminal multiplexer driven by authoritative KDL state

usage: nui-neon [--state <state.kdl>] [--config <dir>] [--profile <name>]
                [--repl] [command] [--apply]

commands:
  attach [<target>]  connect; attach to pane, frame, or layout group (default)
                     inside a pane, switch the viewer that last typed there
  call <command>     inside a pane, run a decoration command (e.g. `t`)
  list               list panes, layouts, and connected clients
  reload             reload global/profile decoration and Lua plugins
  config [path|show|init|check] inspect, create (--apply), or validate config
  skill              print bundled agent skill as Markdown
  pi-extension       print bundled Pi/Noopi notification extension source
  kill [--apply]     observe, or stop coordinator, all panes, and clients
  server             run coordinator in the foreground
  install [<version>] [--apply] install crate via Cargo
  update [<version>] [--apply] [--relaunch]
                     replace managed binary and stop old servers
  uninstall [--apply] remove managed binary and wipe data (alias: remove)
  help               show this help
  --version          show executable version

--repl builds a command interactively (j/k or arrows, Enter, Esc) and asks
Apply? (N/y). Only lowercase y executes (even if --apply was passed).

State: $XDG_STATE_HOME/nui-neon/state.kdl (~/.local/state/nui-neon/state.kdl).
Decoration: $XDG_CONFIG_HOME/nui-neon (~/.config/nui-neon).
Ctrl+Alt+/ opens tabbed Navigation Visualization; Ctrl+Alt+, edits config.
";

const COMMANDS: [&str; 15] = [
    "attach",
    "call",
    "list",
    "reload",
    "config",
    "skill",
    "pi-extension",
    "kill",
    "server",
    "install",
    "update",
    "uninstall",
    "remove",
    "help",
    "version",
];

pub struct Options {
    pub state: PathBuf,
    pub config: PathBuf,
    pub profile: Option<String>,
    pub words: Vec<String>,
    pub repl: bool,
    pub apply: bool,
    pub relaunch: bool,
}

fn home() -> PathBuf {
    env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

pub fn default_state() -> PathBuf {
    if let Some(path) = env::var_os("NUI_NEON_STATE") {
        return path.into();
    }
    env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".local/state"))
        .join("nui-neon/state.kdl")
}

fn default_config() -> PathBuf {
    if let Some(path) = env::var_os("NUI_NEON_CONFIG") {
        return path.into();
    }
    env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".config"))
        .join("nui-neon")
}

pub fn absolute(path: &Path) -> Result<PathBuf, String> {
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        env::current_dir()
            .map_err(|error| error.to_string())?
            .join(path)
    };
    let mut normalized = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                normalized.pop();
            }
            Component::CurDir => {}
            part => normalized.push(part.as_os_str()),
        }
    }
    let mut ancestor = normalized.clone();
    let mut tail = Vec::new();
    while !ancestor.exists() {
        tail.push(
            ancestor
                .file_name()
                .ok_or("path has no existing ancestor")?
                .to_os_string(),
        );
        if !ancestor.pop() {
            return Err("path has no existing ancestor".into());
        }
    }
    let mut resolved = ancestor.canonicalize().map_err(|error| error.to_string())?;
    for part in tail.iter().rev() {
        resolved.push(part);
    }
    Ok(resolved)
}

impl Options {
    pub fn parse(args: Vec<String>) -> Result<Options, String> {
        let mut options = Options {
            state: default_state(),
            config: default_config(),
            profile: None,
            words: Vec::new(),
            repl: false,
            apply: false,
            relaunch: false,
        };
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            let (flag, inline) = arg
                .split_once('=')
                .map_or((arg.as_str(), None), |(flag, value)| {
                    (flag, Some(value.to_string()))
                });
            match flag {
                "--state" | "--config" | "--profile" => {
                    let value = inline
                        .or_else(|| args.next())
                        .filter(|value| !value.is_empty())
                        .ok_or_else(|| format!("{flag} needs a value"))?;
                    match flag {
                        "--state" => options.state = value.into(),
                        "--config" => options.config = value.into(),
                        _ => options.profile = Some(value),
                    }
                }
                "--repl" if inline.is_none() => options.repl = true,
                "--apply" if inline.is_none() => options.apply = true,
                "--relaunch" if inline.is_none() => options.relaunch = true,
                "-V" | "--version" => {
                    options.words = vec!["version".into()];
                    return Ok(options);
                }
                "-h" | "--help" => {
                    options.words = vec!["help".into()];
                    return Ok(options);
                }
                _ if arg.starts_with('-') => return Err(format!("unknown option {arg}")),
                _ => options.words.push(arg),
            }
        }
        if matches!(
            options.words.first().map(String::as_str),
            Some("install" | "update" | "uninstall" | "remove")
        ) {
            options.state = lifecycle::path(&options.state)?;
            options.config = lifecycle::path(&options.config)?;
        } else {
            options.state = absolute(&options.state)?;
            options.config = absolute(&options.config)?;
        }
        if options
            .profile
            .as_ref()
            .is_some_and(|name| !crate::decoration::valid_profile(name))
        {
            return Err("invalid profile name".into());
        }
        options.validate()?;
        Ok(options)
    }

    fn validate(&self) -> Result<(), String> {
        let command = self.words.first().map(String::as_str);
        if self.relaunch && command != Some("update") && !(self.repl && command.is_none()) {
            return Err("--relaunch is only for update".into());
        }
        let Some(command) = command else {
            return Ok(());
        };
        if !COMMANDS.contains(&command) {
            return Err(format!("unknown command {command}; use help"));
        }
        let (minimum, maximum) = match command {
            "attach" | "install" | "update" | "config" => (1, 2),
            "call" => (2, 2),
            _ => (1, 1),
        };
        if self.words.len() > maximum {
            return Err(format!("unexpected argument(s) for {command}"));
        }
        if self.words.len() < minimum {
            return Err(format!("{command} needs an argument"));
        }
        if command == "config"
            && let Some(action) = self.words.get(1)
            && !config::ACTIONS.contains(&action.as_str())
        {
            return Err(format!(
                "unknown config action {action}; use path, show, init or check"
            ));
        }
        Ok(())
    }
}

pub fn load_state(options: &Options) -> Result<State, String> {
    if !options.state.exists() {
        return Ok(State::default());
    }
    let text = fs::read_to_string(&options.state).map_err(|e| e.to_string())?;
    kdl_codec::decode(&text)
}

/// Pane ID when running inside a pane belonging to this catalog.
pub(crate) fn inside(options: &Options) -> Result<Option<u64>, String> {
    let same = env::var_os("NUI_NEON_STATE").and_then(|p| absolute(Path::new(&p)).ok())
        == Some(options.state.clone());
    if !same {
        return Ok(None);
    }
    let pane_id = env::var("NUI_NEON_PANE")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .ok_or("missing NUI_NEON_PANE identity")?;
    Ok(Some(pane_id))
}

pub fn run(mut options: Options) -> Result<(), String> {
    if options.repl && !complete(&mut options)? {
        return Ok(());
    }
    let command = options
        .words
        .first()
        .map(String::as_str)
        .unwrap_or("attach");
    match command {
        "help" => print!("{USAGE}"),
        "version" => println!("nui-neon {}", env!("CARGO_PKG_VERSION")),
        "pi-extension" => print!("{}", crate::agent::EXTENSION),
        "skill" => print!("{}", include_str!("../skills/nui-neon/SKILL.md")),
        "config" => {
            return config::run(
                options.words.get(1).map_or("path", String::as_str),
                &options,
            );
        }
        "install" | "update" | "uninstall" | "remove" => return lifecycle::run(command, &options),
        "server" => {
            return crate::server::serve(options.state.clone(), options.config.clone());
        }
        "attach" => {
            let target = options.words.get(1).cloned();
            if let Some(from_pane) = inside(&options)? {
                let stream = client::connect(&options.state).map_err(|e| e.to_string())?;
                let result = client::control(
                    stream,
                    Request::Switch {
                        target,
                        from_pane,
                        cwd: env::current_dir().ok().map(|d| d.display().to_string()),
                    },
                )?;
                println!("{result}");
            } else {
                if !std::io::IsTerminal::is_terminal(&io::stdin()) {
                    return Err("attach needs a terminal".into());
                }
                return client::attach(client::start(&options)?, &options, target);
            }
        }
        "call" => {
            let from_pane = inside(&options)?.ok_or("call runs inside a pane of this catalog")?;
            let stream = client::connect(&options.state).map_err(|e| e.to_string())?;
            let result = client::control(
                stream,
                Request::Call {
                    name: options.words[1].clone(),
                    from_pane,
                },
            )?;
            if !result.is_empty() {
                println!("{result}");
            }
        }
        "list" => match client::connect(&options.state) {
            Ok(stream) => print!("{}", client::control(stream, Request::List)?),
            Err(_) => print!("{}", app::describe(&load_state(&options)?)),
        },
        "reload" => {
            let stream =
                client::connect(&options.state).map_err(|_| "no server to reload".to_string())?;
            println!("{}", client::control(stream, Request::Reload)?);
        }
        "kill" => match client::connect(&options.state) {
            Ok(stream) => println!(
                "{}",
                client::control(
                    stream,
                    Request::Kill {
                        apply: options.apply
                    }
                )?
            ),
            Err(_) => println!("no server running for {}", options.state.display()),
        },
        _ => unreachable!(),
    }
    Ok(())
}

fn complete(options: &mut Options) -> Result<bool, String> {
    if !std::io::IsTerminal::is_terminal(&io::stdin()) {
        return Err("--repl needs a terminal".into());
    }
    loop {
        if options.words.is_empty() {
            let commands: Vec<String> = COMMANDS
                .into_iter()
                .filter(|c| *c != "call")
                .map(str::to_string)
                .collect();
            let Some(index) = choose("Command", &commands)? else {
                return Ok(false);
            };
            options.words.push(commands[index].clone());
        }
        if options.words == ["config"] {
            let actions: Vec<String> = config::ACTIONS.iter().map(|a| (*a).to_string()).collect();
            let Some(index) = choose("Config action", &actions)? else {
                options.words.clear();
                continue;
            };
            options.words.push(actions[index].clone());
        }
        if options.words == ["attach"] {
            let state = load_state(options)?;
            let mut choices: Vec<String> = state
                .panes
                .iter()
                .map(|p| p.name.clone().unwrap_or_else(|| p.id.to_string()))
                .collect();
            choices.push("(default pane)".into());
            let Some(index) = choose("Target", &choices)? else {
                options.words.clear();
                continue;
            };
            if index + 1 < choices.len() {
                options.words.push(choices[index].clone());
            }
        }
        break;
    }
    options.validate()?;
    println!(
        "nui-neon --state {:?} --config {:?}{} {}{}{}",
        options.state,
        options.config,
        options
            .profile
            .as_ref()
            .map(|name| format!(" --profile {name:?}"))
            .unwrap_or_default(),
        options
            .words
            .iter()
            .map(|w| format!("{w:?}"))
            .collect::<Vec<_>>()
            .join(" "),
        if matches!(
            options.words[0].as_str(),
            "kill" | "install" | "update" | "uninstall" | "remove"
        ) {
            " --apply"
        } else {
            ""
        },
        if options.relaunch { " --relaunch" } else { "" }
    );
    if options.relaunch {
        println!("Restarts this catalog after install; its running pane programs stop.");
    } else if options.words[0] == "kill" {
        println!("Stops coordinator, all panes, and all connected clients in this catalog.");
    } else if matches!(options.words[0].as_str(), "uninstall" | "remove") {
        println!("Permanently wipes managed executable, decoration, state, and app data.");
    }
    let answer = prompt("Apply? (N/y) ")?;
    if answer != "y" {
        println!("Cancelled.");
        return Ok(false);
    }
    options.apply = true;
    Ok(true)
}

fn prompt(label: &str) -> Result<String, String> {
    print!("{label}");
    io::stdout().flush().map_err(|e| e.to_string())?;
    let mut input = String::new();
    io::stdin()
        .read_line(&mut input)
        .map_err(|e| e.to_string())?;
    Ok(input.trim().to_string())
}

fn choose(title: &str, choices: &[String]) -> Result<Option<usize>, String> {
    let mut terminal = ratatui::try_init().map_err(|e| e.to_string())?;
    let result = (|| {
        let mut selected = 0;
        loop {
            terminal
                .draw(|frame| {
                    let items: Vec<ListItem> = choices
                        .iter()
                        .map(|choice| ListItem::new(Line::raw(choice)))
                        .collect();
                    let list = List::new(items)
                        .block(Block::bordered().title(format!(
                            "{title} · j/k ↑/↓ · enter choose · esc back/cancel"
                        )))
                        .highlight_style(Style::new().reversed())
                        .highlight_symbol("› ");
                    frame.render_stateful_widget(
                        list,
                        frame.area(),
                        &mut ListState::default().with_selected(Some(selected)),
                    );
                })
                .map_err(|e| e.to_string())?;
            if let Event::Key(key) = event::read().map_err(|e| e.to_string())? {
                if key.kind == KeyEventKind::Release {
                    continue;
                }
                match key.code {
                    KeyCode::Down | KeyCode::Char('j') => selected = (selected + 1) % choices.len(),
                    KeyCode::Up | KeyCode::Char('k') => {
                        selected = (selected + choices.len() - 1) % choices.len()
                    }
                    KeyCode::Enter => return Ok(Some(selected)),
                    KeyCode::Esc => return Ok(None),
                    _ => {}
                }
            }
        }
    })();
    ratatui::restore();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(words: &[&str]) -> Result<Options, String> {
        Options::parse(words.iter().map(|w| (*w).to_string()).collect())
    }

    #[test]
    fn validates_cli_flags_and_commands() {
        assert!(parse(&["--state"]).is_err());
        assert!(parse(&["--unknown"]).is_err());
        assert!(parse(&["list", "extra"]).is_err());
        assert!(parse(&["call"]).is_err());
        assert!(parse(&["call", "t"]).is_ok());
        assert!(parse(&["config"]).is_ok());
        assert!(parse(&["config", "init", "--apply"]).is_ok());
        assert!(parse(&["config", "bogus"]).is_err());
        assert!(parse(&["skill"]).is_ok());
        assert!(parse(&["pi-extension"]).is_ok());
        assert!(parse(&["--profile", "../escape"]).is_err());
        assert!(parse(&["--relaunch"]).is_err());
        let upd = parse(&["update", "0.1.0", "--apply", "--relaunch"]).unwrap();
        assert!(upd.relaunch && upd.apply);
    }
}
