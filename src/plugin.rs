//! Lua 5.4 plugin runtime (`mlua`).
//!
//! A plugin returns a table with optional fields:
//! - `navigation_layouts`: `{ [name] = function(state, layout) -> { columns = { ... } } }`
//! - `view_layouts`: `{ [name] = function(view) -> { areas = { ... }, draw = { ... } } }`
//! - `keys`: `{ view = { [key] = fn(state, client) }, navigate = { [key] = fn(state, client) } }`
//! - `update`: `function(state) -> state?` (global and state decoration only; never profiles)

use std::{cell::RefCell, collections::BTreeMap, rc::Rc, str::FromStr, sync::Arc};

use mlua::{
    Function, HookTriggers, Lua, LuaSerdeExt, MultiValue, Table, Value, Variadic,
    serde::ser::Options as SerializeOptions,
};
use ratatui::{
    layout::Rect,
    style::{Color, Modifier, Style},
};

use crate::{
    state::{RefTarget, State},
    view_layout::{Draw, ViewInput, ViewPlacement},
};

#[derive(Clone, Debug, serde::Serialize)]
pub struct ClientContext {
    pub id: u64,
    pub view: Option<RefTarget>,
    pub profile: Option<String>,
    pub navigation: Option<NavContext>,
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct NavContext {
    pub tab: String,
    pub focus_pane: Option<u64>,
}

/// Output of a custom plugin `navigation_layouts` provider.
#[derive(Clone, Debug, Default)]
pub struct PluginNavColumn {
    pub title: String,
    pub items: Vec<PluginNavItem>,
}

#[derive(Clone, Debug)]
pub struct PluginNavItem {
    pub label: String,
    pub sub: String,
    pub target: RefTarget,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Source {
    pub path: String,
    code: Option<Arc<str>>,
}

impl Source {
    pub fn new(path: String) -> Self {
        Self { path, code: None }
    }

    pub fn capture(&mut self) -> Result<(), String> {
        self.code = Some(
            std::fs::read_to_string(&self.path)
                .map_err(|error| format!("plugin {}: {error}", self.path))?
                .into(),
        );
        Ok(())
    }
}

pub struct Plugins {
    lua: Lua,
    loaded: Vec<(String, Table)>,
    sources: Vec<Source>,
    notices: Rc<RefCell<Vec<String>>>,
    shell: String,
    pub theme: BTreeMap<&'static str, String>,
    pub client: Option<ClientContext>,
}

impl Plugins {
    pub fn new(shell: String) -> Self {
        let notices = Rc::default();
        Self {
            lua: vm(&notices, &shell),
            loaded: Vec::new(),
            sources: Vec::new(),
            notices,
            shell,
            theme: BTreeMap::new(),
            client: None,
        }
    }

    pub fn sync(&mut self, sources: &[Source]) -> Result<(), String> {
        if self.sources == sources {
            return Ok(());
        }
        let notices = Rc::default();
        let lua = vm(&notices, &self.shell);
        let mut loaded = Vec::new();
        for source in sources {
            let code = source
                .code
                .as_deref()
                .ok_or("plugin source was not captured")?;
            let plugin = bounded(&lua, || {
                let table = lua
                    .load(code)
                    .set_name(format!("@{}", source.path))
                    .eval::<Table>()?;
                check_exports(&table)?;
                Ok(table)
            })
            .map_err(|error| format!("plugin {}: {error}", source.path))?;
            loaded.push((source.path.clone(), plugin));
        }
        self.lua = lua;
        self.loaded = loaded;
        self.notices = notices;
        self.sources = sources.to_vec();
        Ok(())
    }

    /// Evaluate a custom `navigation_layouts` provider for `kind`.
    pub fn navigation_layout(
        &self,
        provider: &str,
        state: &State,
        layout_name: &str,
    ) -> Result<Option<Vec<PluginNavColumn>>, String> {
        for (plugin, table) in self.loaded.iter().rev() {
            let found = table
                .get::<Option<Table>>("navigation_layouts")
                .ok()
                .flatten()
                .and_then(|t| t.get::<Option<Function>>(provider).ok().flatten());
            if let Some(func) = found {
                return bounded(&self.lua, || {
                    let st = to_lua(&self.lua, state)?;
                    let layout_tbl = self
                        .lua
                        .create_table_from([("name", layout_name), ("kind", provider)])?;
                    let res: Table = func.call((st, layout_tbl))?;
                    let mut columns = Vec::new();
                    if let Some(cols) = res.get::<Option<Table>>("columns")? {
                        for col in cols.sequence_values::<Table>() {
                            let col = col?;
                            let title: String = col
                                .get::<Option<String>>("title")?
                                .unwrap_or_else(|| layout_name.to_string());
                            let mut items = Vec::new();
                            if let Some(rows) = col.get::<Option<Table>>("items")? {
                                for row in rows.sequence_values::<Table>() {
                                    let row = row?;
                                    let label: String = row.get("label")?;
                                    let sub: String =
                                        row.get::<Option<String>>("sub")?.unwrap_or_default();
                                    let target =
                                        if let Some(pid) = row.get::<Option<u64>>("pane")? {
                                            RefTarget::Pane(pid)
                                        } else if let Some(fid) = row.get::<Option<u64>>("frame")? {
                                            RefTarget::Frame(fid)
                                        } else {
                                            continue;
                                        };
                                    items.push(PluginNavItem { label, sub, target });
                                }
                            }
                            columns.push(PluginNavColumn { title, items });
                        }
                    }
                    Ok(columns)
                })
                .map(Some)
                .map_err(|e| format!("plugin {plugin}, navigation_layout {provider}: {e}"));
            }
        }
        Ok(None)
    }

    pub fn view_layout(&self, name: &str, view: &ViewInput) -> Option<ViewPlacement> {
        match self.checked_view_layout(name, view) {
            Ok(Some(p)) => Some(p),
            Ok(None) => {
                self.notice(format!("unknown view layout {name}"));
                None
            }
            Err(error) => {
                self.notice(error);
                None
            }
        }
    }

    pub fn checked_view_layout(
        &self,
        name: &str,
        view: &ViewInput,
    ) -> Result<Option<ViewPlacement>, String> {
        for (plugin, table) in self.loaded.iter().rev() {
            let found = table
                .get::<Option<Table>>("view_layouts")
                .ok()
                .flatten()
                .and_then(|t| t.get::<Option<Function>>(name).ok().flatten());
            if let Some(func) = found {
                return bounded(&self.lua, || self.place_view(&func, view))
                    .map(Some)
                    .map_err(|e| format!("plugin {plugin}, view_layout {name}: {e}"));
            }
        }
        Ok(None)
    }

    fn place_view(&self, func: &Function, view: &ViewInput) -> mlua::Result<ViewPlacement> {
        let lua = &self.lua;
        let panes = lua.create_table()?;
        for (i, (id, name)) in view.panes.iter().enumerate() {
            let entry = lua.create_table()?;
            entry.set("id", *id)?;
            entry.set("name", name.as_str())?;
            panes.set(i + 1, entry)?;
        }
        let arg = lua.create_table()?;
        arg.set("area", area_table(lua, view.area)?)?;
        arg.set("active", view.active + 1)?;
        arg.set("panes", panes)?;
        arg.set("theme", lua.to_value(&self.theme)?)?;
        let res: Table = func.call(arg)?;
        let mut placement = ViewPlacement {
            areas: vec![None; view.panes.len()],
            draws: Vec::new(),
        };
        if let Some(areas) = res.get::<Option<Table>>("areas")? {
            for (i, slot) in placement.areas.iter_mut().enumerate() {
                if let Some(t) = areas.get::<Option<Table>>(i + 1)? {
                    *slot = Some(Rect::new(
                        number(&t, "x")?,
                        number(&t, "y")?,
                        number(&t, "w")?,
                        number(&t, "h")?,
                    ));
                }
            }
        }
        if let Some(draws) = res.get::<Option<Table>>("draw")? {
            for draw in draws.sequence_values::<Table>() {
                let draw = draw?;
                placement.draws.push(Draw {
                    x: number(&draw, "x")?,
                    y: number(&draw, "y")?,
                    text: draw.get("text")?,
                    style: style(draw.get("style")?)?,
                    width: u16::MAX,
                });
            }
        }
        Ok(placement)
    }

    pub fn key(&self, mode: &str, key: &str, state: &State) -> Option<Result<State, String>> {
        let (plugin, func) = self.loaded.iter().rev().find_map(|(plugin, table)| {
            let keys = table.get::<Option<Table>>("keys").ok()??;
            let bound = keys.get::<Option<Table>>(mode).ok()??;
            Some((plugin, bound.get::<Option<Function>>(key).ok()??))
        })?;
        Some(
            to_lua(&self.lua, &self.client)
                .and_then(|ctx| self.transform(&func, state, ctx))
                .map_err(|error| format!("plugin {plugin}, key {key}: {error}")),
        )
    }

    pub fn update(&self, mut state: State) -> Result<State, String> {
        for (plugin, table) in &self.loaded {
            if let Ok(Some(func)) = table.get::<Option<Function>>("update") {
                let activities = state.activities.clone();
                state = self
                    .transform(&func, &state, Value::Nil)
                    .map_err(|error| format!("plugin {plugin}, update: {error}"))?;
                state.activities = activities;
            }
        }
        Ok(state)
    }

    fn transform(&self, func: &Function, state: &State, ctx: Value) -> mlua::Result<State> {
        let activities = state.activities.clone();
        let lua_state = to_lua(&self.lua, state)?;
        let next: Value = bounded(&self.lua, || func.call((lua_state.clone(), ctx)))?;
        let mut out: State = self
            .lua
            .from_value(if next.is_nil() { lua_state } else { next })?;
        out.activities = activities;
        Ok(out)
    }

    pub fn take_notices(&self) -> Vec<String> {
        std::mem::take(&mut self.notices.borrow_mut())
    }

    fn notice(&self, text: String) {
        self.notices.borrow_mut().push(text);
    }
}

fn bounded<T>(lua: &Lua, call: impl FnOnce() -> mlua::Result<T>) -> mlua::Result<T> {
    lua.set_hook(
        HookTriggers::new().every_nth_instruction(1_000_000),
        |_, _| {
            Err(mlua::Error::runtime(
                "plugin exceeded its instruction limit",
            ))
        },
    )?;
    let result = call();
    lua.remove_hook();
    result
}

fn check_exports(table: &Table) -> mlua::Result<()> {
    table.get::<Option<Function>>("update")?;
    for section in ["navigation_layouts", "view_layouts"] {
        if let Some(sub) = table.get::<Option<Table>>(section)? {
            for pair in sub.pairs::<String, Function>() {
                pair?;
            }
        }
    }
    if let Some(keys) = table.get::<Option<Table>>("keys")? {
        for mode in keys.pairs::<String, Table>() {
            let (mode, bindings) = mode?;
            if !matches!(mode.as_str(), "view" | "navigate") {
                return Err(mlua::Error::runtime(format!("unknown key mode {mode}")));
            }
            for binding in bindings.pairs::<String, Function>() {
                let (key, _) = binding?;
                if crate::keys::canonical(&key).as_deref() != Some(&key) {
                    return Err(mlua::Error::runtime(format!(
                        "non-canonical plugin key {key}"
                    )));
                }
            }
        }
    }
    Ok(())
}

fn vm(notices: &Rc<RefCell<Vec<String>>>, shell: &str) -> Lua {
    let lua = Lua::new();
    globals(&lua, notices.clone(), shell).expect("nui globals are valid Lua");
    lua
}

fn sync_state_table(lua: &Lua, dst: &Table, state: &State) -> mlua::Result<()> {
    if let Value::Table(fresh) = to_lua(lua, state)? {
        for key in [
            "panes",
            "frames",
            "layouts",
            "containers",
            "clients",
            "next_pane",
            "next_frame",
        ] {
            dst.set(key, fresh.get::<Value>(key)?)?;
        }
    }
    Ok(())
}

fn globals(lua: &Lua, notices: Rc<RefCell<Vec<String>>>, shell: &str) -> mlua::Result<()> {
    let nui = lua.create_table()?;
    nui.set("shell", shell)?;

    nui.set(
        "next_id",
        lua.create_function(|lua, state: Value| {
            let mut st: State = lua.from_value(state)?;
            Ok(st.alloc_pane_id())
        })?,
    )?;

    let default_shell = shell.to_string();
    nui.set(
        "create_pane",
        lua.create_function(move |lua, (state_val, opts): (Value, Option<Table>)| {
            let mut st: State = lua.from_value(state_val.clone())?;
            let (name, command, args, cwd) = match opts {
                Some(t) => {
                    let name = t.get::<Option<String>>("name")?;
                    let cmd = t
                        .get::<Option<String>>("command")?
                        .unwrap_or_else(|| default_shell.clone());
                    let args = t.get::<Option<Vec<String>>>("args")?.unwrap_or_default();
                    let cwd = t.get::<Option<String>>("cwd")?;
                    (name, cmd, args, cwd)
                }
                None => (None, default_shell.clone(), Vec::new(), None),
            };
            let id = st.create_pane(name, command, args, cwd, true);
            if let Value::Table(tbl) = &state_val {
                sync_state_table(lua, tbl, &st)?;
                return Ok(MultiValue::from_iter([
                    Value::Table(tbl.clone()),
                    Value::Integer(id as i64),
                ]));
            }
            Ok(MultiValue::from_iter([
                to_lua(lua, &st)?,
                Value::Integer(id as i64),
            ]))
        })?,
    )?;

    nui.set(
        "remove_pane",
        lua.create_function(|lua, (state_val, pane_id): (Value, u64)| {
            let mut st: State = lua.from_value(state_val.clone())?;
            st.remove_pane(pane_id);
            if let Value::Table(tbl) = &state_val {
                sync_state_table(lua, tbl, &st)?;
                return Ok(Value::Table(tbl.clone()));
            }
            to_lua(lua, &st)
        })?,
    )?;

    nui.set(
        "stop_pane",
        lua.create_function(|lua, (state_val, pane_id): (Value, u64)| {
            let mut st: State = lua.from_value(state_val.clone())?;
            st.stop_pane(pane_id);
            if let Value::Table(tbl) = &state_val {
                sync_state_table(lua, tbl, &st)?;
                return Ok(Value::Table(tbl.clone()));
            }
            to_lua(lua, &st)
        })?,
    )?;

    nui.set(
        "rename_pane",
        lua.create_function(|lua, (state_val, pane_id, name): (Value, u64, String)| {
            let mut st: State = lua.from_value(state_val.clone())?;
            st.rename_pane(pane_id, &name)
                .map_err(mlua::Error::runtime)?;
            if let Value::Table(tbl) = &state_val {
                sync_state_table(lua, tbl, &st)?;
                return Ok(Value::Table(tbl.clone()));
            }
            to_lua(lua, &st)
        })?,
    )?;

    nui.set(
        "focus",
        lua.create_function(|lua, (state_val, client_id, target): (Value, u64, Table)| {
            let mut st: State = lua.from_value(state_val.clone())?;
            let view = if let Some(pid) = target.get::<Option<u64>>("pane")? {
                Some(RefTarget::Pane(pid))
            } else {
                target.get::<Option<u64>>("frame")?.map(RefTarget::Frame)
            };
            if let (Some(view), Some(client)) = (view, st.client_mut(client_id)) {
                client.view = Some(view);
                if let RefTarget::Pane(pid) = view {
                    client.active_pane = Some(pid);
                }
            }
            st.normalize().map_err(mlua::Error::runtime)?;
            if let Value::Table(tbl) = &state_val {
                sync_state_table(lua, tbl, &st)?;
                return Ok(Value::Table(tbl.clone()));
            }
            to_lua(lua, &st)
        })?,
    )?;

    lua.globals().set("nui", nui)?;

    let print = lua.create_function(move |_, values: Variadic<Value>| {
        let texts: Vec<String> = values
            .iter()
            .map(|value| value.to_string().unwrap_or_else(|_| format!("{value:?}")))
            .collect();
        notices.borrow_mut().push(texts.join("\t"));
        Ok(())
    })?;
    lua.globals().set("print", print)
}

fn to_lua<T: serde::Serialize>(lua: &Lua, value: &T) -> mlua::Result<Value> {
    lua.to_value_with(
        value,
        SerializeOptions::new()
            .serialize_none_to_null(false)
            .serialize_unit_to_null(false),
    )
}

fn area_table(lua: &Lua, area: Rect) -> mlua::Result<Table> {
    lua.create_table_from([
        ("x", area.x),
        ("y", area.y),
        ("w", area.width),
        ("h", area.height),
    ])
}

fn number(table: &Table, key: &str) -> mlua::Result<u16> {
    let value: f64 = table.get(key)?;
    Ok(value.clamp(0.0, u16::MAX as f64) as u16)
}

fn style(table: Option<Table>) -> mlua::Result<Style> {
    let Some(table) = table else {
        return Ok(Style::new());
    };
    let color = |key: &str| -> mlua::Result<Option<Color>> {
        let Some(name) = table.get::<Option<String>>(key)? else {
            return Ok(None);
        };
        Color::from_str(&name)
            .map(Some)
            .map_err(|_| mlua::Error::runtime(format!("{name} is no color")))
    };
    let mut style = Style::new();
    if let Some(fg) = color("fg")? {
        style = style.fg(fg);
    }
    if let Some(bg) = color("bg")? {
        style = style.bg(bg);
    }
    for (key, modifier) in [
        ("bold", Modifier::BOLD),
        ("dim", Modifier::DIM),
        ("italic", Modifier::ITALIC),
        ("underline", Modifier::UNDERLINED),
        ("reversed", Modifier::REVERSED),
    ] {
        if table.get::<Option<bool>>(key)?.unwrap_or(false) {
            style = style.add_modifier(modifier);
        }
    }
    Ok(style)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Status;

    #[test]
    fn bundled_example_plugin_works_end_to_end() {
        let mut src = Source::new("plugins/example.lua".into());
        src.capture().unwrap();
        let mut plugins = Plugins::new("/bin/sh".into());
        plugins.sync(&[src]).unwrap();

        let mut s = crate::state::tests::sample();
        // navigation_layouts.by_program
        let cols = plugins
            .navigation_layout("by_program", &s, "by-program")
            .unwrap()
            .unwrap();
        assert_eq!(cols.len(), 1);
        assert_eq!(cols[0].items.len(), 3);

        // view_layouts.columns
        let view = ViewInput {
            area: Rect::new(0, 0, 80, 24),
            active: 0,
            panes: vec![(1, "editor".into()), (2, "server".into())],
        };
        let p = plugins
            .checked_view_layout("columns", &view)
            .unwrap()
            .unwrap();
        assert_eq!(p.areas.len(), 2);

        // keys.navigate.n creates a new pane via nui.create_pane
        let next = plugins.key("navigate", "n", &s).unwrap().unwrap();
        assert_eq!(next.panes.len(), 4);
        assert_eq!(plugins.take_notices(), ["created pane 4"]);

        // update hook removes panes exited with code 0
        s.pane_mut(2).unwrap().status = Status::Exited;
        s.pane_mut(2).unwrap().exit = Some(0);
        let updated = plugins.update(s).unwrap();
        assert!(updated.pane(2).is_none());
    }
}
