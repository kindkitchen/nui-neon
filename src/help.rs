//! Filterable `?` shortcut help popup reflecting each viewer's effective decoration.

use ratatui::{
    Frame,
    crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    layout::{Position, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Clear, Paragraph},
};

use crate::{decoration::Decoration, keys, line_input, ui::display_key};

#[derive(Default)]
pub struct Popup {
    query: String,
    caret: Option<usize>,
    editing: bool,
    first: usize,
}

impl Popup {
    /// Returns false when the popup closes.
    pub fn key(&mut self, key: &KeyEvent, d: &Decoration) -> bool {
        if key.kind == KeyEventKind::Release {
            return true;
        }
        let notation = keys::notation(key).unwrap_or_default();
        if notation == "esc" || (!self.editing && d.binds("help", &notation)) {
            return false;
        }
        if self.editing {
            if notation == "enter" {
                self.editing = false;
            } else if line_input::key(&mut self.query, &mut self.caret, key) {
                self.first = 0;
            }
        } else if notation == "/" {
            self.editing = true;
        } else if key.modifiers == KeyModifiers::NONE {
            let delta = match key.code {
                KeyCode::Up | KeyCode::Char('k') => -1,
                KeyCode::Down | KeyCode::Char('j') => 1,
                KeyCode::PageUp => -10,
                KeyCode::PageDown => 10,
                KeyCode::Home => isize::MIN,
                KeyCode::End => isize::MAX,
                _ => 0,
            };
            self.first = self
                .first
                .saturating_add_signed(delta)
                .min(self.rows(d).len().saturating_sub(1));
        }
        true
    }

    pub fn paste(&mut self, text: &str) {
        if self.editing && line_input::insert(&mut self.query, &mut self.caret, text) {
            self.first = 0;
        }
    }

    fn rows(&self, d: &Decoration) -> Vec<(String, String)> {
        let terms = self.query.to_lowercase();
        let mut rows: Vec<_> = d
            .bindings()
            .filter(|(_, keys)| !keys.is_empty())
            .map(|(action, keys)| {
                let mut keys = keys
                    .iter()
                    .map(|k| display_key(k))
                    .collect::<Vec<_>>()
                    .join(" / ");
                if action == "split-merge" {
                    keys.push_str(" then Enter");
                }
                (keys, description(action))
            })
            .collect();
        let prefix = d.hint("split");
        if prefix != "unbound" {
            let prefix = display_key(prefix);
            for (key, action) in [
                ("s / v", "Split focused pane top/bottom or left/right"),
                ("h / j / k / l", "Focus split pane left / down / up / right"),
                ("r / x", "Rename / delete focused pane"),
                ("y", "Copy and display saved Pi session ID"),
            ] {
                rows.push((format!("{prefix} then {key}"), action.into()));
            }
        }
        rows.push(("Click pane or frame".into(), "Focus pane".into()));
        rows.push((
            display_key(keys::PASSTHROUGH_KEY),
            "Toggle keyboard pass-through".into(),
        ));
        let chord = display_key(keys::NORMAL_KEY);
        if d.gestures.double_escape_ms != 0 {
            rows.push((format!("{chord} twice"), "Open or raise navigation".into()));
        }
        if d.gestures.hold_escape_ms != 0 {
            rows.push((
                format!("Hold {chord}"),
                "Open navigation from the main pane".into(),
            ));
        }
        rows.push(("Drag border".into(), "Resize a split or container".into()));
        rows.push((
            "Drag across text".into(),
            "Select and copy terminal output".into(),
        ));
        rows.retain(|(key, label)| {
            let text = format!("{key} {label}").to_lowercase();
            terms.split_whitespace().all(|word| text.contains(word))
        });
        rows
    }

    pub fn draw(&self, frame: &mut Frame, d: &Decoration) {
        let screen = frame.area();
        let w = screen.width.min(78);
        let h = screen.height.min(26);
        if w < 4 || h < 4 {
            return;
        }
        let area = Rect::new(
            screen.x + (screen.width - w) / 2,
            screen.y + (screen.height - h) / 2,
            w,
            h,
        );
        let block = Block::bordered()
            .title(" Shortcut help ")
            .title_bottom(" /: filter · ↑↓: scroll · Esc: close ")
            .border_style(Style::new().fg(d.theme.accent));
        let inner = block.inner(area);
        frame.render_widget(Clear, area);
        frame.render_widget(block, area);
        let (query, caret) =
            line_input::view(&self.query, self.caret, inner.width.saturating_sub(2));
        frame.buffer_mut().set_stringn(
            inner.x,
            inner.y,
            format!("/ {query}"),
            usize::from(inner.width),
            d.theme.active,
        );
        if self.editing && inner.width > 2 {
            frame.set_cursor_position(Position::new(inner.x + 2 + caret, inner.y));
        }
        let list = Rect::new(inner.x, inner.y + 1, inner.width, inner.height - 1);
        let height = usize::from(list.height);
        let rows = self.rows(d);
        let start = self.first.min(rows.len().saturating_sub(height));
        let lines: Vec<_> = if rows.is_empty() {
            vec![Line::styled("No matching shortcuts", d.theme.muted)]
        } else {
            rows.iter()
                .skip(start)
                .take(height)
                .map(|(key, label)| {
                    Line::from(vec![
                        Span::styled(
                            key,
                            Style::new().fg(d.theme.accent).add_modifier(Modifier::BOLD),
                        ),
                        Span::raw("  "),
                        Span::raw(label),
                    ])
                })
                .collect()
        };
        frame.render_widget(Paragraph::new(lines), list);
    }
}

fn description(action: &str) -> String {
    let label = match action {
        "edit-config" => "Edit global decoration in fullscreen editor",
        "navigation" => "Open or close tabbed Navigation Visualization (Search)",
        "panel" => "Toggle container showing navigation",
        "direct-tree" => "Open Tree navigation layout directly",
        "direct-fs" => "Open Filesystem navigation layout directly",
        "direct-list" => "Open List navigation layout directly",
        "direct-visits" => "Open Visits navigation layout directly",
        "previous-tab" => "Switch to previous navigation layout tab",
        "next-tab" => "Switch to next navigation layout tab",
        "toggle-focus" => "Toggle query vs results (Search) or cycle sub-view (Visits)",
        "reorder-down" => "Reorder hovered item down",
        "reorder-up" => "Reorder hovered item up",
        "sort-cycle" => "Cycle sort mode (List / Visits)",
        "sort-reverse" => "Reverse sort direction (List)",
        "toggle-frame" => "Toggle pane mode vs frame mode (List)",
        "select" => "Select / unselect item for shelf",
        "cut" => "Cut references to shelf",
        "copy-ref" => "Copy live reference to shelf",
        "clone" => "Clone pane to shelf (fresh process)",
        "paste-after" => "Paste shelf items after target",
        "paste-before" => "Paste shelf items before target",
        "unlink" => "Unlink reference from manual layout (keeps pane)",
        "remove" => "Delete pane from state or remove group",
        "stop" => "Stop pane process (keeps pane & refs)",
        "help" => "Open filterable shortcut help",
        "normal" => "Leave Insert mode",
        "insert" => "Enter Insert mode",
        "send-escape" => "Send Escape to program without changing mode",
        "split" => "Open split/pane command prefix",
        "split-fullscreen" => "Toggle viewer-only fullscreen for focused split pane",
        "split-detach" => "Detach focused pane from split frame",
        "split-merge" => "Merge marked pane into target pane/frame",
        "scroll-up" => "Scroll pane history up one page",
        "scroll-down" => "Scroll pane history down one page",
        "vimcp" => "Vimcp: freeze whole view for copy",
        "vimcp-block" => "Vimcp: freeze whole view with rectangular selection",
        "vimcp-terminal" => "Vimcp: copy from focused pane terminal and scrollback",
        "group-start" => "Jump to top/parent group in Tree",
        "group-end" => "Jump to active pane in Tree",
        "detach" => "Disconnect this client only",
        "quit" => "Stop server and all panes/clients in catalog",
        _ => {
            if let Some(name) = action.strip_prefix("container:") {
                return format!("Toggle {name} container");
            }
            return action.replace('-', " ");
        }
    };
    label.into()
}
