//! Layered KDL decoration: global -> profile -> state (`<state>.decoration.kdl`).
//! Configuration lives strictly separate from authoritative state.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
    str::FromStr,
};

use kdl::{KdlDocument, KdlNode, KdlValue};
use ratatui::style::Color;

use crate::{
    config::{self, File, Mode, Plan, Stamp},
    gestures::Gestures,
    kdl_codec::{arg, check, children, node},
    keys,
    plugin::{Plugins, Source},
    state::State,
};

const CONFIG_KEY: &str = "ctrl-alt-,";
const NAV_KEY: &str = "ctrl-alt-/";

pub const ACTIONS: &[(&str, &[&str])] = &[
    ("edit-config", &[CONFIG_KEY]),
    ("navigation", &[NAV_KEY]),
    ("panel", &["ctrl-alt-super-space"]),
    ("container:left", &["ctrl-alt-h"]),
    ("container:bottom", &["ctrl-alt-j"]),
    ("container:top", &["ctrl-alt-k"]),
    ("container:right", &["ctrl-alt-l"]),
    ("direct-tree", &["ctrl-alt-t"]),
    ("direct-fs", &["ctrl-alt-f"]),
    ("direct-list", &["ctrl-alt-\\"]),
    ("direct-visits", &["ctrl-alt-b"]),
    ("left", &["h", "left"]),
    ("right", &["l", "right"]),
    ("next", &["j", "down"]),
    ("previous", &["k", "up"]),
    ("previous-tab", &["[", "alt-left"]),
    ("next-tab", &["]", "alt-right"]),
    ("toggle-focus", &["tab"]),
    ("reorder-down", &["J"]),
    ("reorder-up", &["K"]),
    ("sort-cycle", &["o"]),
    ("sort-reverse", &["O"]),
    ("toggle-frame", &["f"]),
    ("select", &["space"]),
    ("cut", &["d"]),
    ("copy-ref", &["y"]),
    ("clone", &["Y"]),
    ("paste-after", &["p"]),
    ("paste-before", &["P"]),
    ("insert", &[keys::INSERT_KEY]),
    ("normal", &[keys::NORMAL_KEY]),
    ("send-escape", &["alt-esc"]),
    ("help", &["?"]),
    ("split", &["ctrl-alt-p"]),
    ("split-fullscreen", &["ctrl-alt-enter"]),
    ("split-detach", &["ctrl-alt-m"]),
    ("split-merge", &["m"]),
    ("add", &["a"]),
    ("rename", &["r"]),
    ("unlink", &["u"]),
    ("remove", &["x"]),
    ("stop", &["s"]),
    ("search", &["/"]),
    ("enter", &["enter"]),
    ("back", &["esc"]),
    ("detach", &["q"]),
    ("quit", &["Q"]),
    ("restart", &["enter"]),
    ("scroll-up", &["ctrl-alt-pageup"]),
    ("scroll-down", &["ctrl-alt-pagedown"]),
    ("vimcp", &["ctrl-alt-v"]),
    ("vimcp-block", &["ctrl-alt-shift-v"]),
    ("vimcp-terminal", &["ctrl-alt-super-v"]),
    ("select-text", &["v", "ctrl-alt-d"]),
    ("select-block", &["V", "ctrl-alt-shift-v"]),
    ("copy-text", &["y"]),
    ("group-start", &["home", "ctrl-a", "ctrl-alt-left"]),
    ("group-end", &["end", "ctrl-e", "ctrl-alt-right"]),
];

pub fn key_block(global: bool) -> String {
    let n = ACTIONS
        .iter()
        .filter(|(action, _)| global || *action != "edit-config")
        .fold(node("keys"), |n, (name, keys)| {
            n.child(keys.iter().fold(node(name), |n, k| n.arg(*k)).0)
        });
    let mut doc = KdlDocument::new();
    doc.nodes_mut().push(n.0);
    doc.autoformat();
    doc.to_string()
}

fn global_action(action: &str) -> bool {
    matches!(
        action,
        "edit-config"
            | "navigation"
            | "panel"
            | "direct-tree"
            | "direct-fs"
            | "direct-list"
            | "direct-visits"
            | "vimcp"
            | "vimcp-block"
            | "vimcp-terminal"
    ) || action.starts_with("container:")
}

const COMMANDS: [(&str, &[&str]); 1] = [("panel", &["t"])];

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layer {
    pub keys: BTreeMap<String, Vec<String>>,
    pub commands: BTreeMap<String, Vec<String>>,
    pub theme: BTreeMap<String, String>,
    pub gestures: BTreeMap<String, u64>,
    pub icons: Option<Icons>,
    pub plugins: Vec<Source>,
    pub editor: Option<config::Editor>,
    pub tree_columns: Option<[u16; 5]>,
    pub mouse: Option<bool>,
}

#[derive(Clone, Debug)]
pub struct Theme {
    pub accent: Color,
    pub active: Color,
    pub muted: Color,
    pub notice: Color,
    pub error: Color,
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            accent: Color::Blue,
            active: Color::Green,
            muted: Color::DarkGray,
            notice: Color::Yellow,
            error: Color::Red,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Icons {
    #[default]
    Nerd,
    Plain,
}

impl Icons {
    fn parse(name: &str) -> Option<Self> {
        match name {
            "nerd" => Some(Self::Nerd),
            "plain" => Some(Self::Plain),
            _ => None,
        }
    }

    pub fn folder(self) -> &'static str {
        match self {
            Self::Nerd => "\u{f07b}",
            Self::Plain => "▸",
        }
    }

    pub fn terminal(self) -> &'static str {
        match self {
            Self::Nerd => "\u{e795}",
            Self::Plain => "$",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Decoration {
    keys: BTreeMap<String, Vec<String>>,
    commands: BTreeMap<String, Vec<String>>,
    pub theme: Theme,
    pub gestures: Gestures,
    pub icons: Icons,
    pub tree_columns: [u16; 5],
    pub mouse: bool,
    pub plugins: Vec<Source>,
}

fn defaults(actions: &[(&str, &[&str])]) -> BTreeMap<String, Vec<String>> {
    actions
        .iter()
        .map(|(action, names)| {
            (
                (*action).to_string(),
                names.iter().map(|n| (*n).to_string()).collect(),
            )
        })
        .collect()
}

impl Default for Decoration {
    fn default() -> Self {
        Self {
            keys: defaults(ACTIONS),
            commands: defaults(&COMMANDS),
            theme: Theme::default(),
            gestures: Gestures::default(),
            icons: Icons::default(),
            tree_columns: [2, 3, 4, 5, 10],
            mouse: true,
            plugins: Vec::new(),
        }
    }
}

impl Decoration {
    fn overlay(&mut self, layer: &Layer) {
        self.keys.extend(layer.keys.clone());
        if let Some(mouse) = layer.mouse {
            self.mouse = mouse;
        }
        if let Some(columns) = layer.tree_columns {
            self.tree_columns = columns;
        }
        self.commands.extend(layer.commands.clone());
        for (name, value) in &layer.gestures {
            match name.as_str() {
                "double-escape-ms" => self.gestures.double_escape_ms = *value,
                "hold-escape-ms" => self.gestures.hold_escape_ms = *value,
                _ => unreachable!(),
            }
        }
        for (name, value) in &layer.theme {
            let color = Color::from_str(value).expect("validated color");
            match name.as_str() {
                "accent" => self.theme.accent = color,
                "active" => self.theme.active = color,
                "muted" => self.theme.muted = color,
                "notice" => self.theme.notice = color,
                "error" => self.theme.error = color,
                _ => unreachable!(),
            }
        }
        if let Some(icons) = layer.icons {
            self.icons = icons;
        }
        for source in &layer.plugins {
            self.plugins.retain(|known| known.path != source.path);
            self.plugins.push(source.clone());
        }
    }

    pub fn binds(&self, action: &str, key: &str) -> bool {
        self.keys
            .get(action)
            .is_some_and(|bound| bound.iter().any(|k| k == key))
    }

    pub fn calls(&self, action: &str, name: &str) -> bool {
        self.commands
            .get(action)
            .is_some_and(|names| names.iter().any(|n| n == name))
    }

    pub fn container_key(&self, key: &str) -> Option<&str> {
        self.container_bindings().find_map(|(name, keys)| {
            if keys.iter().any(|k| k == key) {
                name.strip_prefix("container:")
            } else {
                None
            }
        })
    }

    fn container_bindings(&self) -> impl Iterator<Item = (&str, &[String])> {
        self.keys
            .iter()
            .filter(|(name, _)| name.starts_with("container:"))
            .map(|(name, keys)| (name.as_str(), keys.as_slice()))
    }

    pub fn bindings(&self) -> impl Iterator<Item = (&str, &[String])> {
        ACTIONS
            .iter()
            .filter(|(name, _)| !name.starts_with("container:"))
            .filter_map(|(name, _)| Some((*name, self.keys.get(*name)?.as_slice())))
            .chain(self.container_bindings())
    }

    pub fn hint(&self, action: &str) -> &str {
        self.keys
            .get(action)
            .and_then(|keys| keys.first())
            .map(String::as_str)
            .unwrap_or("unbound")
    }

    pub fn lua_theme(&self) -> BTreeMap<&'static str, String> {
        [
            ("accent", self.theme.accent),
            ("active", self.theme.active),
            ("muted", self.theme.muted),
            ("notice", self.theme.notice),
            ("error", self.theme.error),
        ]
        .into_iter()
        .map(|(key, color)| (key, color.to_string()))
        .collect()
    }

    fn validate_keys(&self) -> Result<(), String> {
        let mode = |name: &str, local: &[&str], uses_global: bool| {
            let mut used: BTreeMap<&str, &str> = BTreeMap::new();
            for (action, keys) in self.bindings() {
                if matches!(action, "edit-config" | "navigation")
                    || local.contains(&action)
                    || (uses_global && global_action(action))
                {
                    for key in keys {
                        if let Some(other) = used.insert(key.as_str(), action) {
                            let (reserved, local_act) = if global_action(action) {
                                (action, other)
                            } else {
                                (other, action)
                            };
                            let default_local = ACTIONS.iter().any(|(candidate, defs)| {
                                *candidate == local_act
                                    && self.keys[local_act]
                                        .iter()
                                        .map(String::as_str)
                                        .eq(defs.iter().copied())
                            });
                            if global_action(reserved) && !global_action(local_act) && default_local
                            {
                                used.insert(key.as_str(), reserved);
                            } else {
                                return Err(format!(
                                    "{name}: {key} binds both {other} and {action}"
                                ));
                            }
                        }
                    }
                }
            }
            Ok(())
        };
        let view = [
            "restart",
            "scroll-up",
            "scroll-down",
            "split",
            "split-fullscreen",
            "split-detach",
            "send-escape",
        ];
        mode("terminal insert", &[&view[..], &["normal"]].concat(), true)?;
        mode(
            "terminal normal",
            &[&view[..], &["insert", "help"]].concat(),
            true,
        )?;
        mode(
            "navigation",
            &[
                "left",
                "right",
                "next",
                "previous",
                "previous-tab",
                "next-tab",
                "toggle-focus",
                "reorder-down",
                "reorder-up",
                "sort-cycle",
                "sort-reverse",
                "toggle-frame",
                "select",
                "cut",
                "copy-ref",
                "clone",
                "paste-after",
                "paste-before",
                "add",
                "rename",
                "unlink",
                "remove",
                "stop",
                "search",
                "enter",
                "back",
                "detach",
                "quit",
                "split-merge",
                "group-start",
                "group-end",
                "help",
            ],
            true,
        )?;
        mode(
            "Vimcp",
            &[
                "back",
                "left",
                "right",
                "next",
                "previous",
                "select-text",
                "select-block",
                "copy-text",
                "help",
            ],
            false,
        )
    }
}

impl Layer {
    pub fn decode(text: &str, base: &Path) -> Result<Layer, String> {
        let doc: KdlDocument = text
            .parse()
            .map_err(|error| format!("decoration: {error}"))?;
        let mut layer = Layer::default();
        let mut blocks = std::collections::HashSet::new();
        for n in doc.nodes() {
            let name = n.name().value();
            if [
                "keys",
                "commands",
                "theme",
                "icons",
                "gestures",
                "tree-columns",
                "mouse",
                "editor",
            ]
            .contains(&name)
                && !blocks.insert(name)
            {
                return Err(format!("duplicate {name} block"));
            }
            match name {
                "keys" => {
                    layer.keys = actions(n, ACTIONS, |key| {
                        keys::canonical(key).ok_or_else(|| format!("{key} is not a key"))
                    })?;
                }
                "commands" => {
                    layer.commands = actions(n, &COMMANDS, |name| {
                        valid_command(name)
                            .then(|| name.to_string())
                            .ok_or_else(|| format!("{name} is not a command name"))
                    })?;
                }
                "theme" => {
                    let names = ["accent", "active", "muted", "notice", "error"];
                    check(n, "theme", &names, &[], 0)?;
                    for entry in n.entries() {
                        let k = entry.name().unwrap().value();
                        let color = entry
                            .value()
                            .as_string()
                            .ok_or("a theme color must be a string")?;
                        Color::from_str(color).map_err(|_| format!("{color} is not a color"))?;
                        layer.theme.insert(k.into(), color.into());
                    }
                }
                "gestures" => {
                    check(
                        n,
                        "gestures",
                        &["double-escape-ms", "hold-escape-ms"],
                        &[],
                        0,
                    )?;
                    for entry in n.entries() {
                        let k = entry.name().unwrap().value();
                        let ms = entry
                            .value()
                            .as_integer()
                            .and_then(|v| u64::try_from(v).ok())
                            .filter(|v| *v <= 60_000)
                            .ok_or_else(|| format!("{k} must be an integer from 0 to 60000"))?;
                        layer.gestures.insert(k.into(), ms);
                    }
                }
                "mouse" => {
                    check(n, "mouse", &[], &[], 1)?;
                    layer.mouse = Some(match arg(n)? {
                        "selection" => true,
                        "outer" => false,
                        _ => return Err("mouse: use selection or outer".into()),
                    });
                }
                "tree-columns" => {
                    check(n, "tree-columns", &[], &[], 5)?;
                    let mut columns = [0u16; 5];
                    for (i, c) in columns.iter_mut().enumerate() {
                        *c = n
                            .get(i)
                            .and_then(KdlValue::as_integer)
                            .and_then(|v| u16::try_from(v).ok())
                            .filter(|v| *v > 0)
                            .ok_or("tree-columns needs five positive weights")?;
                    }
                    layer.tree_columns = Some(columns);
                }
                "icons" => {
                    check(n, "icons", &[], &[], 1)?;
                    let name = n
                        .get(0)
                        .and_then(KdlValue::as_string)
                        .ok_or("icons take a name: nerd or plain")?;
                    layer.icons = Some(
                        Icons::parse(name)
                            .ok_or_else(|| format!("{name} is not icons: nerd or plain"))?,
                    );
                }
                "editor" => {
                    let entries = n.entries().iter().filter(|e| e.name().is_none());
                    check(n, "editor", &["shell"], &[], entries.clone().count())?;
                    let shell = n
                        .get("shell")
                        .map(|v| v.as_bool().ok_or("editor shell must be boolean"))
                        .transpose()?
                        .unwrap_or(false);
                    let mut words = entries.map(|entry| {
                        entry
                            .value()
                            .as_string()
                            .filter(|s| !s.contains('\0'))
                            .map(str::to_owned)
                            .ok_or("editor needs a command and optional string arguments")
                    });
                    let program = words
                        .next()
                        .transpose()?
                        .filter(|s| !s.trim().is_empty())
                        .ok_or("editor needs a command")?;
                    if shell && !valid_command(&program) {
                        return Err(
                            "editor with shell=#true needs a simple name, like lazyvim".into()
                        );
                    }
                    layer.editor = Some(config::Editor {
                        program,
                        args: words.collect::<Result<_, _>>()?,
                        shell,
                    });
                }
                "plugin" => {
                    check(n, "plugin", &[], &[], 1)?;
                    let path = arg(n)?;
                    let resolved = match path.strip_prefix("~/") {
                        Some(rest) => {
                            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(rest)
                        }
                        None => base.join(path),
                    };
                    layer
                        .plugins
                        .push(Source::new(resolved.to_string_lossy().into_owned()));
                }
                other => return Err(format!("unknown decoration node {other}")),
            }
        }
        Ok(layer)
    }

    pub fn checked(text: &str, base: &Path, global: bool) -> Result<Layer, String> {
        let mut layer = Self::decode(text, base)?;
        if !global && layer.keys.contains_key("edit-config") {
            return Err("edit-config belongs in the global config".into());
        }
        if let Some(editor) = &layer.editor {
            if !global {
                return Err("editor belongs in the global config".into());
            }
            editor.check(base)?;
        }
        for source in &mut layer.plugins {
            source.capture()?;
        }
        Plugins::new(crate::shell()).sync(&layer.plugins)?;
        Ok(layer)
    }
}

fn actions(
    n: &KdlNode,
    known: &[(&str, &[&str])],
    value: impl Fn(&str) -> Result<String, String>,
) -> Result<BTreeMap<String, Vec<String>>, String> {
    let block = n.name().value();
    let mut names: Vec<&str> = known.iter().map(|(name, _)| *name).collect();
    if block == "keys" {
        names.extend(
            children(n)
                .iter()
                .map(|c| c.name().value())
                .filter(|s| s.strip_prefix("container:").is_some_and(|n| !n.is_empty())),
        );
    }
    check(n, block, &[], &names, 0)?;
    let mut map = BTreeMap::new();
    for binding in children(n) {
        let action = binding.name().value();
        let arity = binding
            .entries()
            .iter()
            .filter(|e| e.name().is_none())
            .count();
        check(binding, action, &[], &[], arity)?;
        let bound: Vec<String> = binding
            .entries()
            .iter()
            .map(|entry| {
                let s = entry
                    .value()
                    .as_string()
                    .ok_or_else(|| format!("{block}: {action} takes strings"))?;
                value(s)
            })
            .collect::<Result<_, String>>()?;
        if map.insert(action.to_string(), bound).is_some() {
            return Err(format!("{block}: duplicate action {action}"));
        }
    }
    Ok(map)
}

pub fn valid_command(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with(['.', '-'])
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.+".contains(c))
}

pub fn valid_profile(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}

#[derive(Clone)]
pub struct Library {
    pub root: PathBuf,
    pub global_text: String,
    global: Layer,
    profiles: HashMap<String, Layer>,
}

pub struct Prepared {
    pub library: Library,
    plans: Vec<Plan>,
}

impl Prepared {
    pub fn accept(self) -> Result<(Library, Vec<String>), String> {
        let mut warnings = Vec::new();
        for plan in self.plans {
            plan.accept()?;
            warnings.extend(plan.warning);
        }
        Ok((self.library, warnings))
    }
}

impl Library {
    pub fn prepare(root: PathBuf, mode: Mode) -> Result<Prepared, String> {
        Self::prepare_checked(root, mode, |_| Ok(()))
    }

    pub fn prepare_checked(
        root: PathBuf,
        mode: Mode,
        check_fn: impl Fn(&Library) -> Result<(), String>,
    ) -> Result<Prepared, String> {
        let empty = Layer::default();
        let base = Library {
            root,
            global_text: String::new(),
            global: Layer::default(),
            profiles: HashMap::new(),
        };
        let global = File::global(&base.root).plan(mode, |layer| {
            let trial = Library {
                global: layer.clone(),
                ..base.clone()
            };
            trial.validate(&empty)?;
            check_fn(&trial)
        })?;
        let mut library = Library {
            global_text: global.text.clone(),
            global: global.layer.clone(),
            ..base
        };
        let mut plans = vec![global];
        for (name, file) in config::profiles(&library.root)? {
            let plan = file.plan(mode, |layer| {
                let mut trial = library.clone();
                trial.profiles.insert(name.clone(), layer.clone());
                trial.validate(&empty)?;
                check_fn(&trial)
            })?;
            library.profiles.insert(name, plan.layer.clone());
            plans.push(plan);
        }
        Ok(Prepared { library, plans })
    }

    pub fn history_stamp(root: &Path) -> Result<Vec<(PathBuf, Stamp)>, String> {
        std::iter::once(File::global(root))
            .chain(config::profiles(root)?.into_values())
            .map(|file| Ok((file.path.clone(), file.stamp(false)?)))
            .collect()
    }

    pub fn editor(&self) -> Option<&config::Editor> {
        self.global.editor.as_ref()
    }

    pub fn is_config_key(&self, key: &str) -> bool {
        self.global
            .keys
            .get("edit-config")
            .map_or_else(|| key == CONFIG_KEY, |keys| keys.iter().any(|k| k == key))
    }

    pub fn edit(&self) -> Result<config::Edit, String> {
        File::global(&self.root).edit(&self.global_text, self.global.editor.is_some())
    }

    pub fn edited(&self, edit: &config::Edit, text: String) -> Result<Prepared, String> {
        if self.global_text != edit.base {
            return Err("active config changed while the editor was open".into());
        }
        let plan = File::global(&self.root).edited(edit, text)?;
        let library = Library {
            global: plan.layer.clone(),
            global_text: plan.text.clone(),
            ..self.clone()
        };
        library.validate(&Layer::default())?;
        Ok(Prepared {
            library,
            plans: vec![plan],
        })
    }

    pub fn validate(&self, state_layer: &Layer) -> Result<(), String> {
        for profile in std::iter::once(None).chain(self.profiles.keys().map(|p| Some(p.as_str()))) {
            let d = self.effective(profile, state_layer)?;
            d.validate_keys().map_err(|error| match profile {
                Some(name) => format!("profile {name}: {error}"),
                None => error,
            })?;
        }
        Ok(())
    }

    pub fn effective(
        &self,
        profile: Option<&str>,
        state_layer: &Layer,
    ) -> Result<Decoration, String> {
        let mut decoration = Decoration::default();
        decoration.overlay(&self.global);
        if let Some(name) = profile {
            decoration.overlay(
                self.profiles.get(name).ok_or_else(|| {
                    format!("unknown profile {name}; profiles load at start/reload")
                })?,
            );
        }
        decoration.overlay(state_layer);
        Ok(decoration)
    }

    pub fn validate_state(
        &self,
        state_layer: &Layer,
        state: &State,
        shell: &str,
    ) -> Result<(), String> {
        self.validate(state_layer)?;
        let mut hooks = Plugins::new(shell.into());
        hooks.sync(&self.hooks(state_layer))?;
        let mut copy = hooks.update(state.clone())?;
        copy.normalize()?;
        Ok(())
    }

    pub fn commands(&self, state_layer: &Layer) -> BTreeSet<String> {
        std::iter::once(None)
            .chain(self.profiles.keys().map(|n| Some(n.as_str())))
            .filter_map(|p| self.effective(p, state_layer).ok())
            .flat_map(|d| d.commands.into_values().flatten())
            .collect()
    }

    /// Automatic `update` hooks run only from global and state layers (never profiles).
    pub fn hooks(&self, state_layer: &Layer) -> Vec<Source> {
        let mut d = Decoration::default();
        d.overlay(&self.global);
        d.overlay(state_layer);
        d.plugins
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layers_override_cleanly_and_validate_defaults() {
        let d = Decoration::default();
        d.validate_keys().unwrap();
        let l = |text| Layer::decode(text, Path::new("/cfg")).unwrap();
        let lib = Library {
            root: PathBuf::new(),
            global_text: String::new(),
            global: l("keys { panel f1 }\ntheme accent=red\nicons plain\ntree-columns 1 2 3 4 5"),
            profiles: HashMap::from([("work".into(), l("theme accent=green\nicons nerd"))]),
        };
        let eff = lib.effective(Some("work"), &Layer::default()).unwrap();
        assert!(eff.binds("panel", "f1"));
        assert_eq!(eff.theme.accent, Color::Green);
        assert_eq!(eff.icons, Icons::Nerd);
        assert_eq!(eff.tree_columns, [1, 2, 3, 4, 5]);
    }
}
