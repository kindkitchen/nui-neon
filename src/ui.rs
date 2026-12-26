//! Ratatui rendering for main pane/frame views, split headers, Pi badges,
//! Git status bars, pure edge containers, unified tabbed Navigation Visualization,
//! Welcome overlay, and terminal screen/history decoding.

use std::{
    collections::{HashMap, HashSet},
    num::NonZeroU16,
    path::Path,
    time::Instant,
};

use ratatui::{
    Frame,
    buffer::Buffer,
    layout::{Constraint, Layout, Position, Rect},
    style::{Color, Modifier, Style, Stylize},
    text::{Line, Span},
    widgets::{Block, BorderType, Clear, Paragraph, Widget},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::{
    activity::Activities,
    agent::PiSession,
    decoration::{Decoration, Theme},
    git_status, line_input,
    nav_fs::{self, FsCursor, FsItem, FsView},
    nav_list,
    nav_tree::{self, Shelf, ShelfMode, TreePath},
    nav_visits::{self, VisitClock},
    notification::Notices,
    plugin::PluginNavColumn,
    runtime::{Mark, Screens, Viewport, lock},
    search::{self, Results, SearchState},
    state::{
        Axis, Container, Edge, LayoutKind, ListConfig, Pane, RefTarget, State, Status, TreeEntry,
        VisitsConfig, VisitsView,
    },
    view_layout::{Draw, Scene},
};

/// Visible Pi badges in the current frame for click & hover hit testing.
pub struct PaneBadges<'a> {
    activities: &'a Activities,
    git: &'a git_status::Watcher,
    pub hits: Vec<(Rect, String)>,
}

impl<'a> PaneBadges<'a> {
    pub fn new(activities: &'a Activities, git: &'a git_status::Watcher) -> Self {
        Self {
            activities,
            git,
            hits: Vec::new(),
        }
    }

    pub fn cover(&mut self, area: Rect) {
        self.hits.retain(|(rect, _)| !area.intersects(*rect));
    }

    pub fn hover(&self, buffer: &mut Buffer, pointer: Option<Position>, theme: &Theme) {
        let Some(p) = pointer else { return };
        let Some((hit, _)) = self.hits.iter().rev().find(|(area, _)| area.contains(p)) else {
            return;
        };
        let style = Style::new().fg(theme.active).bold().reversed().underlined();
        let width = usize::from(hit.width);
        let hint = if width >= 13 { "Click to copy" } else { "Copy" };
        if width < hint.len() {
            buffer.set_style(*hit, style);
        } else {
            buffer.set_string(hit.x, hit.y, format!("{hint:^width$}"), style);
        }
    }

    pub fn draw(
        &mut self,
        buffer: &mut Buffer,
        area: Rect,
        pane: Option<&Pane>,
        theme: &Theme,
        blocked: &[Rect],
    ) -> u16 {
        let Some(pane) = pane else { return 0 };
        let reserved = self.pi(buffer, area, pane.pi_session.as_ref(), theme, blocked);
        let room = Rect {
            width: area.width.saturating_sub(reserved),
            ..area
        };
        if let Some(status) = pane.cwd.as_deref().and_then(|cwd| self.git.get(cwd)) {
            reserved + git_bar(buffer, room, *status, theme, blocked)
        } else {
            reserved
        }
    }

    fn pi(
        &mut self,
        buffer: &mut Buffer,
        area: Rect,
        report: Option<&PiSession>,
        theme: &Theme,
        blocked: &[Rect],
    ) -> u16 {
        let Some(report) = report.filter(|r| self.activities.tracks_pi(&r.command)) else {
            return 0;
        };
        if area.is_empty() {
            return 0;
        }
        let n = report.id.len().saturating_sub(6);
        let suffix = &report.id[n..];
        let ellipsis = if n > 0 { "…" } else { "" };
        let command = if report.command.len() <= 12 {
            &report.command
        } else {
            "Pi"
        };
        let mut text = format!("[{command}:{ellipsis}{suffix}]");
        if text.width() > usize::from(area.width) {
            text = format!("[{ellipsis}{suffix}]");
        }
        if text.width() > usize::from(area.width) {
            text = if area.width >= 3 { "[…]" } else { "…" }.into();
        }
        let width = text.width() as u16;
        let hit = Rect::new(area.right() - width, area.y, width, 1);
        if blocked.iter().any(|rect| rect.intersects(hit)) {
            return 0;
        }
        Clear.render(hit, buffer);
        buffer.set_string(hit.x, hit.y, text, Style::new().fg(theme.accent).reversed());
        self.hits.push((hit, report.id.clone()));
        width
    }
}

fn git_bar(
    buffer: &mut Buffer,
    area: Rect,
    status: git_status::Status,
    theme: &Theme,
    blocked: &[Rect],
) -> u16 {
    let extra = u16::from(status.submodules);
    let width = area.width.saturating_sub(12 + extra).min(14);
    if area.is_empty() || width < 8 {
        return 0;
    }
    let bar = Rect::new(area.right() - width - extra, area.y, width + extra, 1);
    if blocked.iter().any(|r| r.intersects(bar))
        || (bar.x..bar.right()).any(|x| buffer[(x, bar.y)].symbol() != " ")
    {
        return 0;
    }
    let styles = [
        ("─", theme.muted),
        ("━", Color::Green),
        ("╍", Color::Green),
        ("━", Color::Blue),
        ("╍", Color::Blue),
        ("━", Color::Red),
        ("╍", Color::Red),
        ("╳", Color::Yellow),
    ];
    let mut x = bar.x;
    for ((symbol, color), count) in styles.into_iter().zip(status.widths(width.into())) {
        if count > 0 {
            buffer.set_string(x, bar.y, symbol.repeat(count), color);
            x += count as u16;
        }
    }
    if status.submodules {
        let (symbol, color) = if status.dirty_submodule {
            ("◆", theme.notice)
        } else {
            ("◇", theme.muted)
        };
        buffer.set_string(x, bar.y, symbol, color);
    }
    bar.width
}

#[allow(clippy::too_many_arguments)]
pub fn draw_view(
    frame: &mut Frame,
    state: &State,
    runtime: &impl Screens,
    scene: &Scene,
    active_pane: Option<u64>,
    cursor_visible: bool,
    d: &Decoration,
    scrolls: &HashMap<u64, Mark>,
    badges: &mut PaneBadges<'_>,
    hovered_grip: Option<usize>,
) -> HashMap<u64, Mark> {
    let mut tops = HashMap::new();
    for shown in &scene.panes {
        let chrome = scene.chrome(shown);
        let is_active = Some(shown.pane_id) == active_pane;
        let focused = cursor_visible && is_active;
        let pane_obj = state.pane(shown.pane_id);
        let buffer = frame.buffer_mut();
        if !chrome.title.is_empty() {
            let label = pane_obj
                .map(Pane::label)
                .unwrap_or_else(|| format!("pane-{}", shown.pane_id));
            pane_title(buffer, chrome.title, &label, is_active, &d.theme);
        }
        let scroll = scrolls.get(&shown.pane_id).copied();
        let view = draw_pane_terminal(buffer, runtime, shown.pane_id, chrome.body, scroll, false);
        if let Some(view) = view {
            tops.insert(shown.pane_id, view.top);
            if let Some(cursor) = view.cursor.filter(|_| focused) {
                frame.set_cursor_position(cursor);
            }
        } else if focused
            && !chrome.body.is_empty()
            && let Some(p) = pane_obj.filter(|p| p.status != Status::Running)
        {
            let (mut text, color) = pane_status(p, &d.theme);
            let key = d.hint("restart");
            if key != "unbound" {
                text.push_str(&format!(" · {}: restart", display_key(key)));
            }
            frame.buffer_mut().set_stringn(
                chrome.body.x,
                chrome.body.y,
                text,
                usize::from(chrome.body.width),
                color,
            );
        }
        let badge_area = if !chrome.title.is_empty() {
            chrome.title
        } else {
            Rect {
                height: chrome.body.height.min(1),
                ..chrome.body
            }
        };
        badges.draw(frame.buffer_mut(), badge_area, pane_obj, &d.theme, &[]);
    }
    let buffer = frame.buffer_mut();
    draw_custom(buffer, &scene.draws);
    for (idx, grip) in scene.grips.iter().enumerate() {
        let hot = hovered_grip == Some(idx);
        let symbol = match (grip.axis, hot) {
            (Axis::Horizontal, true) => "━",
            (Axis::Horizontal, false) => "─",
            (Axis::Vertical, true) => "┃",
            (Axis::Vertical, false) => "│",
        };
        let color = if hot { d.theme.accent } else { d.theme.muted };
        for y in grip.line.y..grip.line.bottom() {
            for x in grip.line.x..grip.line.right() {
                let cell = &mut buffer[(x, y)];
                cell.reset();
                cell.set_symbol(symbol).set_fg(color);
            }
        }
    }
    tops
}

pub fn pane_title(buffer: &mut Buffer, area: Rect, name: &str, active: bool, theme: &Theme) {
    if area.is_empty() {
        return;
    }
    Clear.render(area, buffer);
    let (line_sym, color) = if active {
        ("━", theme.active)
    } else {
        ("─", theme.muted)
    };
    buffer.set_stringn(
        area.x,
        area.y,
        line_sym.repeat(usize::from(area.width)),
        usize::from(area.width),
        color,
    );
    let mark = if active { "▸" } else { "·" };
    let style = if active {
        Style::new().fg(theme.active).bold()
    } else {
        Style::new().fg(theme.muted)
    };
    buffer.set_stringn(
        area.x,
        area.y,
        format!(" {mark} {name} "),
        usize::from(area.width),
        style,
    );
}

pub fn pi_session_tip(frame: &mut Frame, id: &str, theme: &Theme) -> Option<Rect> {
    let screen = frame.area();
    if screen.width < 3 || screen.height < 4 {
        return None;
    }
    let w = screen.width.min((id.len() as u16 + 2).max(23));
    let h = (id.len().div_ceil(usize::from(w - 2)) as u16 + 2).min(screen.height - 1);
    let area = Rect::new(screen.right() - w, screen.y + 1, w, h);
    let lines: Vec<_> = id
        .as_bytes()
        .chunks(usize::from(w - 2))
        .map(|part| Line::raw(std::str::from_utf8(part).expect("ASCII session id")))
        .collect();
    frame.render_widget(Clear, area);
    frame.render_widget(
        Paragraph::new(lines).block(
            Block::bordered()
                .title(" Last Pi session ")
                .border_style(Style::new().fg(theme.accent)),
        ),
        area,
    );
    Some(area)
}

/// Pure edge-anchored container chrome (no embedded terminal rows).
/// Returns the inner content `Rect`.
pub fn draw_container_chrome(
    frame: &mut Frame,
    area: Rect,
    container: &Container,
    front: bool,
    hot_edge: bool,
    d: &Decoration,
) -> Rect {
    frame.render_widget(Clear, area);
    let mark = if front { "▸" } else { "·" };
    let title = format!(" {mark} {} ", container.name);
    let style = if hot_edge {
        Style::new().fg(d.theme.active).bold()
    } else if front {
        Style::new().fg(d.theme.accent).bold()
    } else {
        Style::new().fg(d.theme.muted)
    };
    let chrome = container.chrome(area);
    let buffer = frame.buffer_mut();
    if let Some(line) = chrome.line {
        let thick = front || hot_edge;
        let symbol = match (chrome.edge, thick) {
            (Edge::Top | Edge::Bottom, true) => "━",
            (Edge::Top | Edge::Bottom, false) => "─",
            (Edge::Left | Edge::Right, true) => "┃",
            (Edge::Left | Edge::Right, false) => "│",
        };
        for position in line.positions() {
            buffer[position].set_symbol(symbol).set_style(style);
        }
    }
    if !chrome.title.is_empty() {
        let indent = u16::from(chrome.line == Some(chrome.title)).min(chrome.title.width);
        buffer.set_stringn(
            chrome.title.x + indent,
            chrome.title.y,
            title,
            usize::from(chrome.title.width - indent),
            style,
        );
    }
    chrome.inner
}

/// Context passed into Navigation Visualization rendering.
pub struct NavDrawCtx<'a, S: Screens> {
    pub state: &'a State,
    pub runtime: &'a S,
    pub decoration: &'a Decoration,
    pub active_tab: &'a str,
    pub show_tabs: bool,
    pub framed: bool,
    pub active_input: bool,
    pub search: &'a SearchState,
    pub search_results: &'a Results,
    pub tree_cursors: &'a HashMap<String, TreePath>,
    pub fs_cursor: &'a FsCursor,
    pub list_focus: Option<RefTarget>,
    pub visits_selected: usize,
    pub visit_clock: &'a VisitClock,
    pub notices: &'a Notices,
    pub plugin_cols: Option<&'a [PluginNavColumn]>,
    pub plugin_col_idx: usize,
    pub plugin_row_idx: usize,
    pub shelf: &'a Shelf,
    pub merge_source: Option<u64>,
    pub prompt: Option<(&'a str, &'a str, Option<usize>)>,
    pub notice_line: Option<&'a str>,
    pub now: Instant,
}

/// Compute centered framed popup area for `Ctrl+Alt+/`.
pub fn popup_area(screen: Rect, fullscreen: bool) -> Rect {
    if fullscreen || screen.width < 24 || screen.height < 10 {
        return screen;
    }
    let w = (u32::from(screen.width) * 88 / 100)
        .max(24)
        .min(u32::from(screen.width)) as u16;
    let h = (u32::from(screen.height) * 84 / 100)
        .max(10)
        .min(u32::from(screen.height)) as u16;
    Rect::new(
        screen.x + (screen.width - w) / 2,
        screen.y + (screen.height - h) / 2,
        w,
        h,
    )
}

pub fn draw_navigation<S: Screens>(
    frame: &mut Frame,
    area: Rect,
    ctx: &NavDrawCtx<'_, S>,
    badges: &mut PaneBadges<'_>,
) {
    if area.is_empty() {
        return;
    }
    frame.render_widget(Clear, area);
    badges.cover(area);
    let inner = if ctx.framed && area.width >= 4 && area.height >= 4 {
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .title(Line::styled(
                " Navigation ",
                Style::new().fg(ctx.decoration.theme.accent).bold(),
            ))
            .border_style(Style::new().fg(if ctx.active_input {
                ctx.decoration.theme.accent
            } else {
                ctx.decoration.theme.muted
            }));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        inner
    } else {
        area
    };
    if inner.is_empty() {
        return;
    }

    let tab_h = u16::from(ctx.show_tabs && inner.height >= 3);
    let footer_h = u16::from(inner.height >= 2 + tab_h);
    let body_h = inner.height.saturating_sub(tab_h + footer_h);

    let tab_area = Rect::new(inner.x, inner.y, inner.width, tab_h);
    let body_area = Rect::new(inner.x, inner.y + tab_h, inner.width, body_h);
    let footer_area = Rect::new(inner.x, inner.y + tab_h + body_h, inner.width, footer_h);

    if tab_h > 0 {
        draw_tab_bar(frame.buffer_mut(), tab_area, ctx);
    }

    if let Some(layout) = ctx.state.layouts.by_name(ctx.active_tab) {
        match &layout.kind {
            LayoutKind::Search => draw_search_tab(frame, body_area, ctx, badges),
            LayoutKind::Tree { .. } => draw_tree_tab(frame, body_area, &layout.name, ctx, badges),
            LayoutKind::Fs => draw_fs_tab(frame, body_area, ctx, badges),
            LayoutKind::List(cfg) => draw_list_tab(frame, body_area, cfg, ctx, badges),
            LayoutKind::Visits(cfg) => draw_visits_tab(frame, body_area, cfg, ctx, badges),
            LayoutKind::Notifications => draw_notices_tab(frame, body_area, ctx, badges),
            LayoutKind::Plugin { provider } => {
                draw_plugin_tab(frame, body_area, provider, ctx, badges);
            }
        }
    } else {
        frame.buffer_mut().set_stringn(
            body_area.x,
            body_area.y,
            format!(" unknown layout: {}", ctx.active_tab),
            usize::from(body_area.width),
            ctx.decoration.theme.error,
        );
    }

    if footer_h > 0 {
        draw_nav_footer(frame, footer_area, ctx);
    }
}

fn draw_tab_bar<S: Screens>(buffer: &mut Buffer, area: Rect, ctx: &NavDrawCtx<'_, S>) {
    let theme = &ctx.decoration.theme;
    let mut x = area.x;
    for (i, layout) in ctx.state.layouts.items.iter().enumerate() {
        if i > 0 && x < area.right() {
            buffer.set_stringn(x, area.y, "│", usize::from(area.right() - x), theme.muted);
            x = x.saturating_add(1);
        }
        if x >= area.right() {
            break;
        }
        let label = format!(" {} ", layout.name);
        let active = layout.name == ctx.active_tab;
        let style = if active {
            Style::new().fg(theme.accent).reversed().bold()
        } else {
            Style::new().fg(theme.muted)
        };
        let avail = usize::from(area.right() - x);
        buffer.set_stringn(x, area.y, &label, avail, style);
        x = x.saturating_add(label.width() as u16);
    }
    let hint = format!(
        " {} / {} tabs ",
        ctx.decoration.hint("previous-tab"),
        ctx.decoration.hint("next-tab")
    );
    let hw = hint.width() as u16;
    if area.right().saturating_sub(x) >= hw {
        buffer.set_string(
            area.right() - hw,
            area.y,
            hint,
            Style::new().fg(theme.muted),
        );
    }
}

fn draw_nav_footer<S: Screens>(frame: &mut Frame, area: Rect, ctx: &NavDrawCtx<'_, S>) {
    let d = ctx.decoration;
    let theme = &d.theme;
    if let Some((label, value, caret)) = ctx.prompt {
        let prefix = format!(" {label}: ");
        let pw = prefix.width() as u16;
        frame.buffer_mut().set_stringn(
            area.x,
            area.y,
            &prefix,
            usize::from(area.width),
            Style::new().fg(theme.accent).bold(),
        );
        if area.width > pw {
            let (slice, caret_x) = line_input::view(value, caret, area.width - pw);
            frame.buffer_mut().set_stringn(
                area.x + pw,
                area.y,
                slice,
                usize::from(area.width - pw),
                theme.active,
            );
            if ctx.active_input {
                frame.set_cursor_position(Position::new(area.x + pw + caret_x, area.y));
            }
        }
        return;
    }
    if let Some(source) = ctx.merge_source {
        let msg = format!(
            " Merge pane {source}: pick target and press {} ({}: cancel)",
            d.hint("enter"),
            d.hint("back")
        );
        frame.buffer_mut().set_stringn(
            area.x,
            area.y,
            msg,
            usize::from(area.width),
            Style::new().fg(theme.notice).bold(),
        );
        return;
    }
    if let Some(msg) = ctx.notice_line {
        frame.buffer_mut().set_stringn(
            area.x,
            area.y,
            format!(" {msg}"),
            usize::from(area.width),
            Style::new().fg(theme.notice),
        );
        return;
    }
    let hints = format!(
        " {}{}{}{} move · {} open · {} add · {} rename · {} unlink · {} del · {} stop · {} merge · {} detach · {} quit · {} help",
        d.hint("left"),
        d.hint("next"),
        d.hint("previous"),
        d.hint("right"),
        d.hint("enter"),
        d.hint("add"),
        d.hint("rename"),
        d.hint("unlink"),
        d.hint("remove"),
        d.hint("stop"),
        d.hint("split-merge"),
        d.hint("detach"),
        d.hint("quit"),
        d.hint("help"),
    );
    frame.buffer_mut().set_stringn(
        area.x,
        area.y,
        hints,
        usize::from(area.width),
        Style::new().fg(theme.muted),
    );
}

fn draw_search_tab<S: Screens>(
    frame: &mut Frame,
    area: Rect,
    ctx: &NavDrawCtx<'_, S>,
    badges: &mut PaneBadges<'_>,
) {
    if area.height < 2 {
        return;
    }
    let theme = &ctx.decoration.theme;
    let query_area = Rect::new(area.x, area.y, area.width, 1);
    let rest = Rect::new(area.x, area.y + 1, area.width, area.height - 1);

    let mode_tag = if ctx.search.editing { " / " } else { " › " };
    let (slice, caret_x) = line_input::view(
        &ctx.search.query,
        ctx.search.caret,
        query_area.width.saturating_sub(3),
    );
    frame.buffer_mut().set_stringn(
        query_area.x,
        query_area.y,
        mode_tag,
        3,
        Style::new().fg(theme.accent).bold(),
    );
    frame.buffer_mut().set_stringn(
        query_area.x + 3,
        query_area.y,
        slice,
        usize::from(query_area.width.saturating_sub(3)),
        if ctx.search.editing {
            Style::new().fg(theme.active)
        } else {
            Style::new()
        },
    );
    if ctx.active_input && ctx.search.editing && ctx.prompt.is_none() && query_area.width > 3 {
        frame.set_cursor_position(Position::new(query_area.x + 3 + caret_x, query_area.y));
    }

    // Split rest into 3 columns + live preview (when wide enough).
    let (cols_area, preview_area) = if rest.width >= 76 {
        let [left, right] =
            Layout::horizontal([Constraint::Percentage(68), Constraint::Percentage(32)])
                .areas(rest);
        (left, Some(right))
    } else if rest.height >= 12 {
        let [top, bot] =
            Layout::vertical([Constraint::Percentage(60), Constraint::Percentage(40)]).areas(rest);
        (top, Some(bot))
    } else {
        (rest, None)
    };

    let col_areas: [Rect; 3] = Layout::horizontal([
        Constraint::Ratio(1, 3),
        Constraint::Ratio(1, 3),
        Constraint::Ratio(1, 3),
    ])
    .areas(cols_area);

    for (col_idx, col_rect) in col_areas.into_iter().enumerate() {
        let hits = &ctx.search_results[col_idx];
        let focused_col = col_idx == ctx.search.column;
        let title = format!(" {} ({}) ", search::COLUMNS[col_idx], hits.len());
        let border_style = if focused_col && !ctx.search.editing {
            Style::new().fg(theme.accent).bold()
        } else if focused_col {
            Style::new().fg(theme.accent)
        } else {
            Style::new().fg(theme.muted)
        };
        let block = Block::bordered().title(title).border_style(border_style);
        let inner = block.inner(col_rect);
        frame.render_widget(block, col_rect);
        if inner.is_empty() {
            continue;
        }
        let sel = ctx.search.selected[col_idx].min(hits.len().saturating_sub(1));
        let rows_per_item = if inner.height >= 6 { 2 } else { 1 };
        let visible = usize::from(inner.height) / rows_per_item;
        let start = sel.saturating_add(1).saturating_sub(visible.max(1));
        let mut y = inner.y;
        for (i, hit) in hits.iter().enumerate().skip(start) {
            if y >= inner.bottom() {
                break;
            }
            let is_sel = focused_col && i == sel;
            let base = if is_sel {
                Style::new().fg(theme.accent).reversed().bold()
            } else {
                Style::new()
            };
            let hl = if is_sel {
                Style::new().fg(theme.notice).reversed().bold().underlined()
            } else {
                Style::new().fg(theme.notice).bold()
            };
            let primary_text = match col_idx {
                0 => hit.name.as_str(),
                1 => hit.cwd.as_deref().unwrap_or("?"),
                _ => hit.excerpt.as_deref().unwrap_or(hit.name.as_str()),
            };
            draw_highlighted(
                frame.buffer_mut(),
                inner.x,
                y,
                inner.width,
                primary_text,
                &hit.marked,
                base,
                hl,
            );
            y += 1;
            if rows_per_item == 2 && y < inner.bottom() {
                let sub = match col_idx {
                    0 => hit
                        .cwd
                        .as_deref()
                        .or((!hit.context.is_empty()).then_some(hit.context.as_str()))
                        .unwrap_or(hit.kind_tag),
                    _ => hit.name.as_str(),
                };
                frame.buffer_mut().set_stringn(
                    inner.x,
                    y,
                    format!(" {sub}"),
                    usize::from(inner.width),
                    Style::new().fg(theme.muted).dim(),
                );
                y += 1;
            }
        }
    }

    if let Some(p_area) = preview_area {
        let hovered_pane = ctx
            .search
            .hit(ctx.search_results)
            .and_then(|h| ctx.state.resolve_pane(h.target));
        draw_preview(frame, p_area, hovered_pane, ctx, badges);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_highlighted(
    buffer: &mut Buffer,
    x: u16,
    y: u16,
    width: u16,
    text: &str,
    marked: &[u32],
    base: Style,
    hl: Style,
) {
    if width == 0 {
        return;
    }
    let mark_set: HashSet<u32> = marked.iter().copied().collect();
    // Fill row background if reversed
    buffer.set_style(Rect::new(x, y, width, 1), base);
    let mut cx = x;
    let right = x + width;
    for (idx, g) in text.graphemes(true).enumerate() {
        let gw = g.width() as u16;
        if gw == 0 {
            continue;
        }
        if cx + gw > right {
            break;
        }
        let st = if mark_set.contains(&(idx as u32)) {
            hl
        } else {
            base
        };
        buffer.set_string(cx, y, g, st);
        cx += gw;
    }
}

fn draw_tree_tab<S: Screens>(
    frame: &mut Frame,
    area: Rect,
    layout_name: &str,
    ctx: &NavDrawCtx<'_, S>,
    badges: &mut PaneBadges<'_>,
) {
    if area.is_empty() {
        return;
    }
    let cursor = ctx
        .tree_cursors
        .get(layout_name)
        .cloned()
        .unwrap_or_default();
    let cols = nav_tree::columns(ctx.state, layout_name, &cursor);
    let weights = ctx.decoration.tree_columns;
    let outermost_focused = cursor.depth() <= 1;

    // Assign column constraints using `tree-columns` weights (last weight is preview).
    let show_preview = !outermost_focused && area.width >= 36;
    let mut constraints: Vec<Constraint> = Vec::new();
    let n_cols = cols.len().max(1);
    for (i, col) in cols.iter().enumerate() {
        let w = if !col.focused && i == 0 && n_cols >= 3 {
            // Outer columns fold to the hovered item unless focused.
            weights[0].min(2)
        } else {
            weights[i.min(3)]
        };
        constraints.push(Constraint::Fill(w));
    }
    if show_preview {
        constraints.push(Constraint::Fill(weights[4]));
    }
    let chunks = Layout::horizontal(constraints).split(area);
    let theme = &ctx.decoration.theme;
    let selected_paths = nav_tree::selected_paths_in(ctx.shelf, layout_name);
    let home = nav_fs::home();

    for (ci, col) in cols.iter().enumerate() {
        let rect = chunks[ci];
        let block = Block::bordered()
            .title(format!(" {} ", col.title))
            .border_style(if col.focused {
                Style::new().fg(theme.accent).bold()
            } else {
                Style::new().fg(theme.muted)
            });
        let inner = block.inner(rect);
        frame.render_widget(block, rect);
        if inner.is_empty() {
            continue;
        }
        // Fold outer unfocused columns to just the hovered item when narrow.
        let folded = !col.focused && ci == 0 && cols.len() >= 3;
        let rows_per_item = if folded || inner.height < 4 { 1 } else { 2 };
        let visible = (usize::from(inner.height) / rows_per_item).max(1);
        let start = if folded {
            col.selected
        } else {
            col.selected.saturating_add(1).saturating_sub(visible)
        };
        let mut y = inner.y;
        for (idx, entry) in col.entries.iter().enumerate().skip(start) {
            if y >= inner.bottom() || (folded && idx != col.selected) {
                break;
            }
            let mut item_path = col.parent_path.clone();
            item_path.push(idx);
            let tp = TreePath(item_path);
            let is_sel = idx == col.selected;
            let on_shelf = selected_paths.contains(&tp);

            let (icon, label, sub, status_tag, is_merge) = match entry {
                TreeEntry::Group(g) => (
                    ctx.decoration.icons.folder(),
                    g.name.clone(),
                    g.role.clone().unwrap_or_default(),
                    String::new(),
                    false,
                ),
                TreeEntry::Ref(target) => {
                    let pid = ctx.state.resolve_pane(*target);
                    let pane = pid.and_then(|id| ctx.state.pane(id));
                    let mut tag = String::new();
                    if let RefTarget::Frame(fid) = target {
                        tag.push_str(&format!(" ╎{fid}"));
                    }
                    if let Some(p) = pane {
                        tag.push_str(&runtime_tags(ctx.runtime, p));
                    }
                    let cwd = pane
                        .and_then(|p| p.cwd.as_deref())
                        .map(|c| nav_fs::tilde(Path::new(c), home.as_deref()))
                        .unwrap_or_default();
                    let merge_mark = pid.is_some() && pid == ctx.merge_source;
                    (
                        ctx.decoration.icons.terminal(),
                        ctx.state.target_label(*target),
                        cwd,
                        tag,
                        merge_mark,
                    )
                }
            };

            let mut style = if on_shelf {
                let c = match ctx.shelf.mode {
                    Some(ShelfMode::Cut) => theme.error,
                    Some(ShelfMode::CopyRef | ShelfMode::ClonePane) => theme.active,
                    None => theme.accent,
                };
                Style::new().fg(c).bold()
            } else if is_merge {
                Style::new().fg(theme.notice).bold()
            } else {
                Style::new()
            };
            if is_sel {
                style = if col.focused {
                    style.fg(theme.accent).reversed().bold()
                } else {
                    style.add_modifier(Modifier::BOLD)
                };
            }
            let prefix = if is_merge { "M " } else { "" };
            let line = format!(" {prefix}{icon} {label}{status_tag}");
            frame
                .buffer_mut()
                .set_stringn(inner.x, y, line, usize::from(inner.width), style);
            y += 1;
            if rows_per_item == 2 && y < inner.bottom() {
                if !sub.is_empty() {
                    frame.buffer_mut().set_stringn(
                        inner.x,
                        y,
                        format!("   {sub}"),
                        usize::from(inner.width),
                        Style::new().fg(theme.muted).dim(),
                    );
                }
                y += 1;
            }
        }
    }

    if show_preview {
        let preview_rect = chunks[cols.len()];
        let target = nav_tree::hovered_target(ctx.state, layout_name, &cursor);
        let pid = target.and_then(|t| ctx.state.resolve_pane(t));
        draw_preview(frame, preview_rect, pid, ctx, badges);
    }
}

fn draw_fs_tab<S: Screens>(
    frame: &mut Frame,
    area: Rect,
    ctx: &NavDrawCtx<'_, S>,
    badges: &mut PaneBadges<'_>,
) {
    let Some(view) = FsView::build(ctx.state, ctx.fs_cursor) else {
        frame.buffer_mut().set_stringn(
            area.x,
            area.y,
            " No panes",
            usize::from(area.width),
            ctx.decoration.theme.muted,
        );
        return;
    };
    let [left, mid, right] = Layout::horizontal([
        Constraint::Percentage(22),
        Constraint::Percentage(34),
        Constraint::Percentage(44),
    ])
    .areas(area);
    let home = nav_fs::home();
    let theme = &ctx.decoration.theme;

    // Parent column
    let center = view.center();
    if let Some(parent) = view.tree.parent(center) {
        draw_fs_column(
            frame,
            left,
            &view.tree,
            parent,
            Some(center),
            false,
            home.as_deref(),
            ctx,
        );
    } else {
        let block = Block::bordered()
            .title(format!(" {} ", view.tree.title(0, home.as_deref())))
            .border_style(Style::new().fg(theme.muted));
        frame.render_widget(block, left);
    }

    // Current folder column
    draw_fs_column(
        frame,
        mid,
        &view.tree,
        center,
        Some(view.node()),
        true,
        home.as_deref(),
        ctx,
    );

    // Child column or live pane preview
    match view.tree.item(view.node()) {
        FsItem::Folder(_) => {
            draw_fs_column(
                frame,
                right,
                &view.tree,
                view.node(),
                view.next(),
                false,
                home.as_deref(),
                ctx,
            );
        }
        FsItem::Pane(pid) => {
            draw_preview(frame, right, Some(*pid), ctx, badges);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_fs_column<S: Screens>(
    frame: &mut Frame,
    area: Rect,
    tree: &nav_fs::FsTree,
    folder: usize,
    highlight: Option<usize>,
    focused: bool,
    home: Option<&Path>,
    ctx: &NavDrawCtx<'_, S>,
) {
    let theme = &ctx.decoration.theme;
    let block = Block::bordered()
        .title(format!(" {} ", tree.title(folder, home)))
        .border_style(if focused {
            Style::new().fg(theme.accent).bold()
        } else {
            Style::new().fg(theme.muted)
        });
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.is_empty() {
        return;
    }
    let kids = tree.children(folder);
    let sel = highlight
        .and_then(|h| kids.iter().position(|&c| c == h))
        .unwrap_or(0);
    let rows_per = if inner.height >= 6 { 2 } else { 1 };
    let visible = (usize::from(inner.height) / rows_per).max(1);
    let start = sel.saturating_add(1).saturating_sub(visible);
    let mut y = inner.y;
    for (idx, &child) in kids.iter().enumerate().skip(start) {
        if y >= inner.bottom() {
            break;
        }
        let is_sel = highlight == Some(child);
        let style = if is_sel && focused {
            Style::new().fg(theme.accent).reversed().bold()
        } else if is_sel {
            Style::new().bold()
        } else {
            Style::new()
        };
        let (line, sub) = match tree.item(child) {
            FsItem::Folder(_) => (
                format!(
                    " {} {}/",
                    ctx.decoration.icons.folder(),
                    tree.name(child, home)
                ),
                String::new(),
            ),
            FsItem::Pane(pid) => {
                let pane = ctx.state.pane(*pid);
                let label = pane
                    .map(Pane::label)
                    .unwrap_or_else(|| format!("pane-{pid}"));
                let tags = pane
                    .map(|p| runtime_tags(ctx.runtime, p))
                    .unwrap_or_default();
                let cwd = pane
                    .and_then(|p| p.cwd.as_deref())
                    .map(|c| nav_fs::tilde(Path::new(c), home))
                    .unwrap_or_default();
                (
                    format!(" {} {label}{tags}", ctx.decoration.icons.terminal()),
                    cwd,
                )
            }
        };
        let _ = idx;
        frame
            .buffer_mut()
            .set_stringn(inner.x, y, line, usize::from(inner.width), style);
        y += 1;
        if rows_per == 2 && y < inner.bottom() {
            if !sub.is_empty() {
                frame.buffer_mut().set_stringn(
                    inner.x,
                    y,
                    format!("   {sub}"),
                    usize::from(inner.width),
                    Style::new().fg(theme.muted).dim(),
                );
            }
            y += 1;
        }
    }
}

fn draw_list_tab<S: Screens>(
    frame: &mut Frame,
    area: Rect,
    cfg: &ListConfig,
    ctx: &NavDrawCtx<'_, S>,
    badges: &mut PaneBadges<'_>,
) {
    let table = nav_list::build(ctx.state, cfg, ctx.list_focus);
    let (list_area, preview_area) = if area.width >= 64 {
        let [l, r] = Layout::horizontal([Constraint::Percentage(58), Constraint::Percentage(42)])
            .areas(area);
        (l, Some(r))
    } else {
        (area, None)
    };
    let theme = &ctx.decoration.theme;
    let header = format!(
        " List · sort:{} ({}) · mode:{} · {} items ",
        cfg.sort.name(),
        cfg.direction.name(),
        cfg.mode.name(),
        table.rows.len()
    );
    let block = Block::bordered()
        .title(header)
        .border_style(Style::new().fg(theme.accent));
    let inner = block.inner(list_area);
    frame.render_widget(block, list_area);
    if !inner.is_empty() {
        let rows_per = if inner.height >= 6 { 2 } else { 1 };
        let visible = (usize::from(inner.height) / rows_per).max(1);
        let start = table.selected.saturating_add(1).saturating_sub(visible);
        let home = nav_fs::home();
        let mut y = inner.y;
        for (i, row) in table.rows.iter().enumerate().skip(start) {
            if y >= inner.bottom() {
                break;
            }
            let is_sel = i == table.selected;
            let style = if is_sel {
                Style::new().fg(theme.accent).reversed().bold()
            } else {
                Style::new()
            };
            let badge = row
                .group_badge
                .as_deref()
                .map(|b| format!(" {b}"))
                .unwrap_or_default();
            let tags = ctx
                .state
                .pane(row.pane_id)
                .map(|p| runtime_tags(ctx.runtime, p))
                .unwrap_or_default();
            let col = table.column_text(i);
            let line = format!(
                " {} {}{}{}   {}",
                ctx.decoration.icons.terminal(),
                row.label,
                badge,
                tags,
                col
            );
            frame
                .buffer_mut()
                .set_stringn(inner.x, y, line, usize::from(inner.width), style);
            y += 1;
            if rows_per == 2 && y < inner.bottom() {
                let cwd = ctx
                    .state
                    .pane(row.pane_id)
                    .and_then(|p| p.cwd.as_deref())
                    .map(|c| nav_fs::tilde(Path::new(c), home.as_deref()))
                    .unwrap_or_default();
                if !cwd.is_empty() {
                    frame.buffer_mut().set_stringn(
                        inner.x,
                        y,
                        format!("   {cwd}"),
                        usize::from(inner.width),
                        Style::new().fg(theme.muted).dim(),
                    );
                }
                y += 1;
            }
        }
    }
    if let Some(p_area) = preview_area {
        let pid = table.rows.get(table.selected).map(|r| r.pane_id);
        draw_preview(frame, p_area, pid, ctx, badges);
    }
}

fn draw_visits_tab<S: Screens>(
    frame: &mut Frame,
    area: Rect,
    cfg: &VisitsConfig,
    ctx: &NavDrawCtx<'_, S>,
    badges: &mut PaneBadges<'_>,
) {
    let rows = nav_visits::ranked(cfg, ctx.visit_clock, ctx.now);
    let sel = ctx.visits_selected.min(rows.len().saturating_sub(1));
    let (list_area, preview_area) = if area.width >= 64 {
        let [l, r] = Layout::horizontal([Constraint::Percentage(55), Constraint::Percentage(45)])
            .areas(area);
        (l, Some(r))
    } else {
        (area, None)
    };
    let theme = &ctx.decoration.theme;
    let full_views: String = VisitsView::ALL
        .iter()
        .map(|&v| {
            if v == cfg.view {
                format!("[{}]", v.label())
            } else {
                v.label().to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    let title = if full_views.len() + 12 <= usize::from(list_area.width) {
        format!(" Visits · {full_views} ")
    } else {
        format!(" Visits · [{}] ", cfg.view.label())
    };
    let block = Block::bordered()
        .title(title)
        .border_style(Style::new().fg(theme.accent));
    let inner = block.inner(list_area);
    frame.render_widget(block, list_area);
    if !inner.is_empty() {
        let home = nav_fs::home();
        let rows_per = if inner.height >= 6 { 2 } else { 1 };
        let visible = (usize::from(inner.height) / rows_per).max(1);
        let start = sel.saturating_add(1).saturating_sub(visible);
        let mut y = inner.y;
        if rows.is_empty() {
            frame.buffer_mut().set_stringn(
                inner.x,
                inner.y,
                " No visits yet",
                usize::from(inner.width),
                theme.muted,
            );
        }
        for (i, row) in rows.iter().enumerate().skip(start) {
            if y >= inner.bottom() {
                break;
            }
            let is_sel = i == sel;
            let style = if is_sel {
                Style::new().fg(theme.accent).reversed().bold()
            } else {
                Style::new()
            };
            let label = ctx.state.target_label(row.target);
            let meta = format!(
                "{}x · {}",
                row.count,
                nav_visits::format_duration(row.duration_ms)
            );
            let line = format!(" {} {label}   {meta}", ctx.decoration.icons.terminal());
            frame
                .buffer_mut()
                .set_stringn(inner.x, y, line, usize::from(inner.width), style);
            y += 1;
            if rows_per == 2 && y < inner.bottom() {
                let cwd = ctx
                    .state
                    .resolve_pane(row.target)
                    .and_then(|pid| ctx.state.pane(pid)?.cwd.as_deref())
                    .map(|c| nav_fs::tilde(Path::new(c), home.as_deref()))
                    .unwrap_or_default();
                if !cwd.is_empty() {
                    frame.buffer_mut().set_stringn(
                        inner.x,
                        y,
                        format!("   {cwd}"),
                        usize::from(inner.width),
                        Style::new().fg(theme.muted).dim(),
                    );
                }
                y += 1;
            }
        }
    }
    if let Some(p_area) = preview_area {
        let pid = rows.get(sel).and_then(|r| ctx.state.resolve_pane(r.target));
        draw_preview(frame, p_area, pid, ctx, badges);
    }
}

fn draw_notices_tab<S: Screens>(
    frame: &mut Frame,
    area: Rect,
    ctx: &NavDrawCtx<'_, S>,
    badges: &mut PaneBadges<'_>,
) {
    let (list_area, preview_area) = if area.width >= 64 {
        let [l, r] = Layout::horizontal([Constraint::Percentage(55), Constraint::Percentage(45)])
            .areas(area);
        (l, Some(r))
    } else {
        (area, None)
    };
    ctx.notices
        .draw(frame, list_area, ctx.decoration, ctx.active_input);
    if let Some(p_area) = preview_area {
        draw_preview(frame, p_area, ctx.notices.selected_pane(), ctx, badges);
    }
}

fn draw_plugin_tab<S: Screens>(
    frame: &mut Frame,
    area: Rect,
    provider: &str,
    ctx: &NavDrawCtx<'_, S>,
    badges: &mut PaneBadges<'_>,
) {
    let theme = &ctx.decoration.theme;
    let Some(cols) = ctx.plugin_cols.filter(|c| !c.is_empty()) else {
        frame.buffer_mut().set_stringn(
            area.x,
            area.y,
            format!(" Plugin layout `{provider}` has no items or plugin not loaded"),
            usize::from(area.width),
            theme.muted,
        );
        return;
    };
    let show_preview = area.width >= 60;
    let mut constraints: Vec<Constraint> = cols.iter().map(|_| Constraint::Fill(1)).collect();
    if show_preview {
        constraints.push(Constraint::Fill(2));
    }
    let chunks = Layout::horizontal(constraints).split(area);
    let col_sel = ctx.plugin_col_idx.min(cols.len() - 1);
    let mut preview_pane = None;
    for (ci, col) in cols.iter().enumerate() {
        let focused = ci == col_sel;
        let block = Block::bordered()
            .title(format!(" {} ", col.title))
            .border_style(if focused {
                Style::new().fg(theme.accent).bold()
            } else {
                Style::new().fg(theme.muted)
            });
        let inner = block.inner(chunks[ci]);
        frame.render_widget(block, chunks[ci]);
        if inner.is_empty() {
            continue;
        }
        let row_sel = if focused {
            ctx.plugin_row_idx.min(col.items.len().saturating_sub(1))
        } else {
            0
        };
        if focused && let Some(item) = col.items.get(row_sel) {
            preview_pane = ctx.state.resolve_pane(item.target);
        }
        let rows_per = if inner.height >= 6 { 2 } else { 1 };
        let visible = (usize::from(inner.height) / rows_per).max(1);
        let start = row_sel.saturating_add(1).saturating_sub(visible);
        let mut y = inner.y;
        for (ri, item) in col.items.iter().enumerate().skip(start) {
            if y >= inner.bottom() {
                break;
            }
            let st = if focused && ri == row_sel {
                Style::new().fg(theme.accent).reversed().bold()
            } else {
                Style::new()
            };
            frame.buffer_mut().set_stringn(
                inner.x,
                y,
                format!(" {} {}", ctx.decoration.icons.terminal(), item.label),
                usize::from(inner.width),
                st,
            );
            y += 1;
            if rows_per == 2 && y < inner.bottom() {
                if !item.sub.is_empty() {
                    frame.buffer_mut().set_stringn(
                        inner.x,
                        y,
                        format!("   {}", item.sub),
                        usize::from(inner.width),
                        Style::new().fg(theme.muted).dim(),
                    );
                }
                y += 1;
            }
        }
    }
    if show_preview {
        draw_preview(frame, chunks[cols.len()], preview_pane, ctx, badges);
    }
}

fn draw_preview<S: Screens>(
    frame: &mut Frame,
    area: Rect,
    pane_id: Option<u64>,
    ctx: &NavDrawCtx<'_, S>,
    badges: &mut PaneBadges<'_>,
) {
    if area.is_empty() {
        return;
    }
    let theme = &ctx.decoration.theme;
    let pane = pane_id.and_then(|id| ctx.state.pane(id));
    let title = match pane {
        Some(p) => {
            let (st_text, _) = pane_status(p, theme);
            format!(" {} · {st_text} ", p.label())
        }
        None => " Preview ".into(),
    };
    let block = Block::bordered()
        .title(title)
        .border_style(Style::new().fg(theme.muted));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if let Some(p) = pane {
        let title_bar = Rect::new(area.x + 1, area.y, area.width.saturating_sub(2), 1);
        badges.draw(frame.buffer_mut(), title_bar, Some(p), theme, &[]);
        if !inner.is_empty()
            && draw_pane_terminal(frame.buffer_mut(), ctx.runtime, p.id, inner, None, false)
                .is_none()
        {
            let (st, color) = pane_status(p, theme);
            frame.buffer_mut().set_stringn(
                inner.x,
                inner.y,
                format!(" {st}"),
                usize::from(inner.width),
                color,
            );
        }
    }
}

fn runtime_tags(runtime: &impl Screens, pane: &Pane) -> String {
    let mut out = String::new();
    match pane.status {
        Status::Stopped => out.push_str(" [stopped]"),
        Status::Exited => match pane.exit {
            Some(0) => out.push_str(" [exited]"),
            Some(code) => out.push_str(&format!(" [exit {code}]")),
            None => out.push_str(" [failed]"),
        },
        Status::Running => {}
    }
    if let Some(screen) = runtime.screen_of(pane.id) {
        let parser = lock(screen);
        let cb = parser.callbacks();
        if cb.bell {
            out.push_str(" bell");
        }
        if let Some((state, pct)) = cb.progress() {
            if state == 3 {
                out.push_str(" working");
            } else {
                out.push_str(&format!(" {pct}%"));
            }
        }
    }
    out
}

pub fn welcome(frame: &mut Frame, area: Rect, name: &str, event: &str, d: &Decoration) {
    if area.width < 5 || area.height < 4 {
        return;
    }
    let heading = Style::new().fg(d.theme.accent).bold();
    let muted = Style::new().fg(d.theme.muted);
    let glossary = [
        ("Pane", "atomic terminal process in state"),
        ("Frame", "saved split composition of pane refs"),
        (
            "Layout",
            "persisted map over panes (Search/Tree/Fs/List/Visits)",
        ),
        ("Visualization", "tabbed popup over all navigation layouts"),
        ("Container", "pure edge overlay placement"),
        (
            "Decoration",
            "layered KDL config (global -> profile -> state)",
        ),
    ];
    let width = area.width.saturating_sub(4);
    let two_cols = width >= 70;
    let key_width = if two_cols { width * 3 / 5 } else { width };
    let mut keys = vec![Line::styled("Keybindings", heading)];
    let open = &[
        ("navigation", "Navigation"),
        ("edit-config", "Settings"),
        ("help", "Help"),
        ("direct-tree", "Tree"),
        ("direct-fs", "Fs"),
        ("direct-list", "List"),
        ("direct-visits", "Visits"),
        ("panel", "Panel"),
    ];
    keys.extend(key_lines(d, open, key_width));
    for (section, group) in [
        (
            "Navigate",
            &[
                ("previous", "Up"),
                ("next", "Down"),
                ("left", "Left"),
                ("right", "Right"),
                ("previous-tab", "Prev tab"),
                ("next-tab", "Next tab"),
                ("enter", "Open"),
                ("back", "Back"),
            ][..],
        ),
        (
            "Panes & Splits",
            &[
                ("add", "Add"),
                ("rename", "Rename"),
                ("unlink", "Unlink"),
                ("remove", "Delete"),
                ("stop", "Stop"),
                ("split", "Split"),
                ("vimcp", "Vimcp"),
            ],
        ),
        ("Leave", &[("detach", "Detach"), ("quit", "Shut down")]),
    ] {
        let lines = key_lines(d, group, key_width);
        if !lines.is_empty() {
            keys.push(Line::styled(section, heading));
            keys.extend(lines);
        }
    }

    let height = (keys.len() as u16 + 2).min(area.height.saturating_sub(1));
    let rect = Rect::new(area.x, area.bottom() - height, area.width, height);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .title(Line::styled(" Welcome to nui-neon ", heading))
        .title_top(Line::styled(" press any key to dismiss ", muted).right_aligned())
        .title_bottom(Line::styled(format!(" Activity: {name} · {event} "), muted))
        .padding(ratatui::widgets::Padding::horizontal(1))
        .border_style(Style::new().fg(d.theme.accent));
    let inner = block.inner(rect);
    frame.render_widget(Clear, rect);
    frame.render_widget(block, rect);
    if two_cols {
        let [left, right] =
            Layout::horizontal([Constraint::Length(key_width), Constraint::Fill(1)])
                .spacing(2)
                .areas(inner);
        let mut defs = vec![Line::styled("Glossary", heading)];
        defs.extend(glossary.map(|(term, meaning)| {
            Line::from(vec![
                Span::raw(term).bold(),
                Span::styled(format!(" — {meaning}"), muted),
            ])
        }));
        frame.render_widget(Paragraph::new(keys), left);
        frame.render_widget(Paragraph::new(defs), right);
    } else {
        frame.render_widget(Paragraph::new(keys), inner);
    }
}

fn key_lines(d: &Decoration, actions: &[(&str, &str)], width: u16) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let mut spans = Vec::new();
    let mut used = 0;
    for (action, label) in actions {
        let key = d.hint(action);
        if key == "unbound" {
            continue;
        }
        let key = Span::raw(display_key(key)).fg(d.theme.active).bold();
        let label = Span::raw(format!(" {label}"));
        let size = key.width() + label.width();
        if used > 0 && used + 3 + size > usize::from(width) {
            lines.push(Line::from(std::mem::take(&mut spans)));
            used = 0;
        }
        if used > 0 {
            spans.push(Span::raw("   "));
            used += 3;
        }
        used += size;
        spans.extend([key, label]);
    }
    if !spans.is_empty() {
        lines.push(Line::from(spans));
    }
    lines
}

pub(crate) fn display_key(mut key: &str) -> String {
    let mut text = String::new();
    for (prefix, name) in [
        ("ctrl-", "Ctrl+"),
        ("alt-", "Alt+"),
        (
            "super-",
            if cfg!(target_os = "macos") {
                "Cmd+"
            } else {
                "Super+"
            },
        ),
        ("shift-", "Shift+"),
    ] {
        if let Some(rest) = key.strip_prefix(prefix) {
            text.push_str(name);
            key = rest;
        }
    }
    match key {
        "pageup" => text.push_str("Page Up"),
        "pagedown" => text.push_str("Page Down"),
        "space" => text.push_str("Space"),
        "esc" => text.push_str("Esc"),
        "enter" => text.push_str("Enter"),
        "backspace" => text.push_str("Backspace"),
        _ if !text.is_empty() => text.push_str(&key.to_ascii_uppercase()),
        _ => text.push_str(key),
    }
    text
}

pub struct PaneDraw {
    pub cursor: Option<Position>,
    pub top: Mark,
}

pub fn draw_pane_terminal(
    buffer: &mut Buffer,
    runtime: &impl Screens,
    pane_id: u64,
    area: Rect,
    scroll: Option<Mark>,
    dim: bool,
) -> Option<PaneDraw> {
    if area.is_empty() {
        return None;
    }
    let screen = runtime.screen_of(pane_id)?;
    let parser = lock(screen);
    let vt = parser.screen();
    let history = &parser.callbacks().history;
    let view = history.viewport(vt, area.height, scroll);
    let offset = view.history_offset();
    let older = offset.min(usize::from(area.height)) as u16;
    if older > 0 {
        draw_rows(
            buffer,
            Rect {
                height: older,
                ..area
            },
            history.rows_from(offset),
            dim,
        );
    }
    let cursor = if older < area.height {
        let live_area = Rect {
            y: area.y + older,
            height: area.height - older,
            ..area
        };
        let cursor = draw_screen_at(buffer, live_area, vt, dim, view.screen_top());
        (!vt.hide_cursor() && !view.pinned)
            .then_some(cursor)
            .flatten()
    } else {
        None
    };
    if view.pinned {
        scroll_mark(buffer, area, view);
    }
    Some(PaneDraw {
        cursor,
        top: history.mark(view.top()),
    })
}

pub(crate) fn draw_rows<'a>(
    buffer: &mut Buffer,
    area: Rect,
    rows: impl Iterator<Item = &'a str>,
    dim: bool,
) {
    if area.is_empty() {
        return;
    }
    let mut older = vt100::Parser::new(
        NonZeroU16::new(area.height).unwrap(),
        NonZeroU16::new(area.width).unwrap(),
        0,
    );
    for (index, row) in rows.take(usize::from(area.height)).enumerate() {
        if index != 0 {
            older.process(b"\x1b[m\r\n");
        }
        if let Some(row) = vt100::capture::basic_formatted_rows(row, area.width).next() {
            older.process(row.as_bytes());
        }
    }
    draw_screen_at(buffer, area, older.screen(), dim, 0);
}

fn scroll_mark(buffer: &mut Buffer, area: Rect, view: Viewport) {
    let (position, total) = view.position();
    let y = area.y + (position * u64::from(area.height.saturating_sub(1)) / total.max(1)) as u16;
    let mut x = area.right().saturating_sub(1);
    if x > area.x && buffer[(x - 1, y)].symbol().width() > 1 {
        x -= 1;
    }
    buffer[(x, y)].modifier.toggle(Modifier::REVERSED);
}

fn pane_status(pane: &Pane, theme: &Theme) -> (String, Color) {
    match (pane.status, pane.exit) {
        (Status::Running, _) => ("running".into(), theme.active),
        (Status::Stopped, _) => ("stopped".into(), theme.notice),
        (Status::Exited, Some(0)) => ("exited".into(), Color::Gray),
        (Status::Exited, Some(code)) => (format!("exited with {code}"), theme.error),
        (Status::Exited, None) => ("failed to start".into(), theme.error),
    }
}

pub(crate) fn draw_screen_at(
    buffer: &mut Buffer,
    area: Rect,
    screen: &vt100::Screen,
    dim: bool,
    top: u16,
) -> Option<Position> {
    let (rows, cols) = (screen.size().0.get(), screen.size().1.get());
    let (cursor_row, cursor_col) = screen.cursor_position();
    for y in 0..area.height.min(rows.saturating_sub(top)) {
        let mut x = 0;
        while x < area.width.min(cols) {
            let Some(cell) = screen.cell(top + y, x) else {
                break;
            };
            let position = (area.x + x, area.y + y);
            if cell.is_wide() && x + 1 >= area.width {
                buffer[position].reset();
                break;
            }
            let symbol = if cell.has_contents() {
                cell.contents()
            } else {
                " "
            };
            buffer[position]
                .set_symbol(symbol)
                .set_style(cell_style(cell, dim));
            if cell.is_wide() {
                buffer[(position.0 + 1, position.1)].reset();
                x += 2;
            } else {
                x += 1;
            }
        }
    }
    let inside = cursor_row >= top && cursor_row - top < area.height && cursor_col < area.width;
    inside.then(|| Position::new(area.x + cursor_col, area.y + cursor_row - top))
}

fn cell_style(cell: &vt100::Cell, dim: bool) -> Style {
    let mut modifier = Modifier::empty();
    for (on, flag) in [
        (cell.bold(), Modifier::BOLD),
        (cell.dim() || dim, Modifier::DIM),
        (cell.italic(), Modifier::ITALIC),
        (cell.underline(), Modifier::UNDERLINED),
        (cell.inverse(), Modifier::REVERSED),
    ] {
        if on {
            modifier |= flag;
        }
    }
    Style::new()
        .fg(color(cell.fgcolor()))
        .bg(color(cell.bgcolor()))
        .add_modifier(modifier)
}

fn color(color: vt100::Color) -> Color {
    match color {
        vt100::Color::Default => Color::Reset,
        vt100::Color::Idx(index) => Color::Indexed(index),
        vt100::Color::Rgb(r, g, b) => Color::Rgb(r, g, b),
    }
}

fn draw_custom(buffer: &mut Buffer, draws: &[Draw]) {
    for draw in draws {
        if buffer.area.contains(Position::new(draw.x, draw.y)) {
            buffer.set_stringn(draw.x, draw.y, &draw.text, draw.width as usize, draw.style);
        }
    }
}
