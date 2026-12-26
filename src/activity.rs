//! State-defined activities: built-in behaviors and non-blocking external scripts
//! routed per trigger event in declaration order.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    process::{Command, Stdio},
};

use kdl::KdlNode;

use crate::{
    agent::PiSession,
    kdl_codec::{arg, check, children, node},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PiCommand {
    pub name: String,
    pub adapter: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    Builtin(Builtin),
    Script(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Builtin {
    Welcome,
    Vimcp,
    Notification,
    GitStatus,
    PiLastSession(Vec<PiCommand>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Activities {
    pub definitions: BTreeMap<String, Kind>,
    pub routes: BTreeMap<String, Vec<String>>,
}

impl Default for Activities {
    fn default() -> Self {
        let mut a = Self {
            definitions: BTreeMap::new(),
            routes: BTreeMap::new(),
        };
        a.definitions
            .insert("Welcome".into(), Kind::Builtin(Builtin::Welcome));
        a.definitions
            .insert("Vimcp".into(), Kind::Builtin(Builtin::Vimcp));
        a.definitions
            .insert("Notification".into(), Kind::Builtin(Builtin::Notification));
        a.definitions
            .insert("GitStatus".into(), Kind::Builtin(Builtin::GitStatus));
        a.definitions.insert(
            "PiLastSession".into(),
            Kind::Builtin(Builtin::PiLastSession(vec![PiCommand {
                name: "pi".into(),
                adapter: None,
            }])),
        );
        a.routes
            .insert("pi-session".into(), vec!["PiLastSession".into()]);
        a.routes.insert(
            "pane-created".into(),
            vec!["Welcome".into(), "GitStatus".into()],
        );
        a.routes.insert("vimcp".into(), vec!["Vimcp".into()]);
        a.routes.insert("vimcp-block".into(), vec!["Vimcp".into()]);
        a.routes
            .insert("vimcp-terminal".into(), vec!["Vimcp".into()]);
        a.routes
            .insert("notice".into(), vec!["Notification".into()]);
        a
    }
}

impl Activities {
    pub fn empty() -> Self {
        Self {
            definitions: BTreeMap::new(),
            routes: BTreeMap::new(),
        }
    }

    pub fn handlers<'a>(&'a self, event: &str) -> impl Iterator<Item = (&'a str, &'a Kind)> {
        self.routes
            .get(event)
            .into_iter()
            .flatten()
            .filter_map(|name| Some((name.as_str(), self.definitions.get(name)?)))
    }

    pub fn has_builtin(&self, event: &str, check_kind: impl Fn(&Builtin) -> bool) -> bool {
        self.handlers(event)
            .any(|(_, kind)| matches!(kind, Kind::Builtin(b) if check_kind(b)))
    }

    pub fn tracks_git(&self) -> bool {
        self.has_builtin("pane-created", |b| matches!(b, Builtin::GitStatus))
    }

    pub fn tracks_pi(&self, command: &str) -> bool {
        self.handlers("pi-session").any(|(_, kind)| match kind {
            Kind::Builtin(Builtin::PiLastSession(commands)) => {
                commands.iter().any(|c| c.name == command)
            }
            _ => false,
        })
    }

    pub fn pi_launchers(&self) -> BTreeSet<String> {
        let mut names = BTreeSet::new();
        for (_, kind) in self.handlers("pi-session") {
            if let Kind::Builtin(Builtin::PiLastSession(commands)) = kind {
                for cmd in commands {
                    if cmd.adapter.as_deref() == Some("pi") {
                        names.insert(cmd.name.clone());
                    }
                }
            }
        }
        names
    }

    pub fn encode(&self) -> KdlNode {
        let mut root = node("activities");
        for (name, kind) in &self.definitions {
            let entry = match kind {
                Kind::Builtin(Builtin::Welcome) => node("activity")
                    .arg(name.as_str())
                    .prop("builtin", "welcome"),
                Kind::Builtin(Builtin::Vimcp) => {
                    node("activity").arg(name.as_str()).prop("builtin", "vimcp")
                }
                Kind::Builtin(Builtin::Notification) => node("activity")
                    .arg(name.as_str())
                    .prop("builtin", "notification"),
                Kind::Builtin(Builtin::GitStatus) => node("activity")
                    .arg(name.as_str())
                    .prop("builtin", "git-status"),
                Kind::Builtin(Builtin::PiLastSession(commands)) => {
                    let mut n = node("activity")
                        .arg(name.as_str())
                        .prop("builtin", "pi-last-session-by-pane");
                    for cmd in commands {
                        let mut c = node("command").arg(cmd.name.as_str());
                        if let Some(adapter) = &cmd.adapter {
                            c = c.prop("adapter", adapter.as_str());
                        }
                        n = n.child(c.0);
                    }
                    n
                }
                Kind::Script(path) => node("activity")
                    .arg(name.as_str())
                    .prop("script", path.as_str()),
            };
            root = root.child(entry.0);
        }
        for (event, runs) in &self.routes {
            let mut on = node("on").arg(event.as_str());
            for run in runs {
                on = on.child(node("run").arg(run.as_str()).0);
            }
            root = root.child(on.0);
        }
        root.0
    }

    pub fn decode(n: &KdlNode) -> Result<Self, String> {
        check(n, "activities", &[], &["activity", "on"], 0)?;
        let mut out = Self::empty();
        for child in children(n) {
            match child.name().value() {
                "activity" => {
                    let name = arg(child)?.to_string();
                    let builtin = child.get("builtin").and_then(|v| v.as_string());
                    let script = child.get("script").and_then(|v| v.as_string());
                    if builtin.is_some() == script.is_some() {
                        return Err(format!(
                            "activity {name} needs exactly one of builtin=... or script=..."
                        ));
                    }
                    let kind = if let Some(b) = builtin {
                        let allowed_children: &[&str] = if b == "pi-last-session-by-pane" {
                            &["command"]
                        } else {
                            &[]
                        };
                        check(child, "activity", &["builtin"], allowed_children, 1)?;
                        match b {
                            "welcome" => Kind::Builtin(Builtin::Welcome),
                            "vimcp" => Kind::Builtin(Builtin::Vimcp),
                            "notification" => Kind::Builtin(Builtin::Notification),
                            "git-status" => Kind::Builtin(Builtin::GitStatus),
                            "pi-last-session-by-pane" => {
                                let mut commands = Vec::new();
                                for c in children(child) {
                                    check(c, "command", &["adapter"], &[], 1)?;
                                    let cmd_name = arg(c)?;
                                    if !crate::decoration::valid_command(cmd_name) {
                                        return Err(format!("invalid Pi command name {cmd_name}"));
                                    }
                                    let adapter = match c.get("adapter") {
                                        None => None,
                                        Some(v) => match v.as_string() {
                                            Some("pi") => Some("pi".to_string()),
                                            _ => {
                                                return Err(
                                                    "activity command adapter must be \"pi\""
                                                        .into(),
                                                );
                                            }
                                        },
                                    };
                                    commands.push(PiCommand {
                                        name: cmd_name.into(),
                                        adapter,
                                    });
                                }
                                Kind::Builtin(Builtin::PiLastSession(commands))
                            }
                            other => return Err(format!("unknown builtin activity {other}")),
                        }
                    } else {
                        check(child, "activity", &["script"], &[], 1)?;
                        let path = script.unwrap();
                        if path.is_empty() {
                            return Err(format!("activity {name} needs a script path"));
                        }
                        Kind::Script(path.to_string())
                    };
                    if out.definitions.insert(name.clone(), kind).is_some() {
                        return Err(format!("duplicate activity {name}"));
                    }
                }
                "on" => {
                    check(child, "on", &[], &["run"], 1)?;
                    let event = arg(child)?.to_string();
                    let runs = out.routes.entry(event).or_default();
                    for run in children(child) {
                        check(run, "run", &[], &[], 1)?;
                        runs.push(arg(run)?.to_string());
                    }
                }
                _ => unreachable!(),
            }
        }
        Ok(out)
    }
}

/// Launch an external activity script without blocking the coordinator loop.
pub fn launch(
    path: &str,
    state_path: &Path,
    config_path: &Path,
    event: &str,
    pane: Option<u64>,
    pi_session: Option<&PiSession>,
) -> Result<(), String> {
    let base = state_path.parent().unwrap_or(Path::new("."));
    let file = if let Some(rest) = path.strip_prefix("~/") {
        std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(rest)
    } else {
        base.join(path)
    };
    let mut cmd = Command::new(&file);
    cmd.env("NUI_NEON_STATE", state_path)
        .env("NUI_NEON_CONFIG", config_path)
        .env("NUI_NEON_EVENT", event);
    if let Some(pane_id) = pane {
        cmd.env("NUI_NEON_PANE", pane_id.to_string());
    } else {
        cmd.env_remove("NUI_NEON_PANE");
    }
    if let Some(report) = pi_session {
        cmd.env("NUI_NEON_PI_COMMAND", &report.command)
            .env("NUI_NEON_PI_SESSION_ID", &report.id);
    } else {
        cmd.env_remove("NUI_NEON_PI_COMMAND")
            .env_remove("NUI_NEON_PI_SESSION_ID");
    }
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .map_err(|e| format!("activity {}: {e}", file.display()))?;
    std::thread::spawn(move || match child.wait() {
        Ok(status) if status.success() => {}
        Ok(status) => eprintln!("warning: activity {}: {status}", file.display()),
        Err(error) => eprintln!("warning: activity {}: {error}", file.display()),
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_default_and_custom_activities() {
        let def = Activities::default();
        let encoded = def.encode();
        let decoded = Activities::decode(&encoded).unwrap();
        assert_eq!(decoded, def);
        assert!(decoded.tracks_git());
        assert!(decoded.tracks_pi("pi"));
        assert!(!decoded.tracks_pi("noopi"));

        let text = r#"activities {
            activity Track builtin=pi-last-session-by-pane {
                command pi
                command work-pi adapter=pi
            }
            activity Log script="./log.sh"
            on pi-session { run Track }
            on pane-created { run Log }
        }"#;
        let doc: kdl::KdlDocument = text.parse().unwrap();
        let parsed = Activities::decode(&doc.nodes()[0]).unwrap();
        assert!(parsed.tracks_pi("work-pi"));
        assert!(parsed.pi_launchers().contains("work-pi"));
        assert!(!parsed.pi_launchers().contains("pi"));
        assert!(!parsed.tracks_git());
        assert_eq!(Activities::decode(&parsed.encode()).unwrap(), parsed);
    }
}
