//! Search Navigation Layout (`search`): one query, three live columns
//! (Name, Location, Content) over all panes, frames, and layout groups.

use std::{cmp::Reverse, collections::HashMap};

use nucleo_matcher::{
    Config, Matcher, Utf32Str,
    pattern::{Atom, AtomKind, CaseMatching, Normalization, Pattern},
};
use unicode_segmentation::UnicodeSegmentation;

use crate::{
    runtime::{Screen, Screens, lock},
    state::{LayoutKind, RefTarget, State, TreeEntry, active_descendant},
};

pub const COLUMNS: [&str; 3] = ["Name", "Location", "Content"];

/// Unicode-aware fzf-style query: smart case, space-separated AND terms across fields,
/// `|` OR alternatives, `'text` exact substring, `^text` prefix, `text$` suffix, `!text` exclude.
pub struct Query(Vec<Vec<Atom>>);

impl Query {
    pub fn new(text: &str) -> Self {
        let mut groups: Vec<Vec<Atom>> = Vec::new();
        let mut alternative = false;
        for mut atom in Pattern::parse(text, CaseMatching::Smart, Normalization::Smart).atoms {
            let needle = atom.needle_text().to_string();
            if atom.kind == AtomKind::Fuzzy && !atom.negative && needle == "|" {
                alternative = true;
                continue;
            }
            if needle == "\\|" {
                let negative = atom.negative;
                atom = Atom::new(
                    "|",
                    CaseMatching::Smart,
                    Normalization::Smart,
                    AtomKind::Substring,
                    false,
                );
                atom.negative = negative;
            }
            if alternative && !groups.is_empty() {
                groups.last_mut().unwrap().push(atom);
            } else {
                groups.push(vec![atom]);
            }
            alternative = false;
        }
        Self(groups)
    }

    pub fn indexed(
        &self,
        field: &str,
        matcher: &mut Matcher,
        scratch: &mut Vec<char>,
    ) -> Option<(u32, Vec<u32>)> {
        let field = Utf32Str::new(field, scratch);
        let mut indices = Vec::new();
        let mut total = 0u32;
        for alternatives in &self.0 {
            let best = alternatives
                .iter()
                .filter_map(|atom| {
                    if atom.negative {
                        atom.score(field, matcher).map(|_| 0)
                    } else {
                        atom.indices(field, matcher, &mut indices)
                    }
                })
                .max()?;
            total = total.saturating_add(u32::from(best));
        }
        indices.sort_unstable();
        indices.dedup();
        Some((total, indices))
    }

    pub fn score_fields(
        &self,
        primary: &str,
        extras: &[String],
        matcher: &mut Matcher,
        scratch: &mut Vec<char>,
    ) -> Option<(u32, Vec<u32>)> {
        let mut total = 0u32;
        let mut marked = Vec::new();
        for alternatives in &self.0 {
            let best = alternatives
                .iter()
                .filter_map(|atom| {
                    if atom.negative {
                        let ok = std::iter::once(primary)
                            .chain(extras.iter().map(String::as_str))
                            .all(|field| {
                                atom.score(Utf32Str::new(field, scratch), matcher).is_some()
                            });
                        ok.then_some(0u32)
                    } else {
                        let p_score = atom
                            .indices(Utf32Str::new(primary, scratch), matcher, &mut marked)
                            .map(u32::from);
                        let e_score = extras
                            .iter()
                            .filter_map(|f| {
                                atom.score(Utf32Str::new(f, scratch), matcher)
                                    .map(u32::from)
                            })
                            .max();
                        p_score.into_iter().chain(e_score).max()
                    }
                })
                .max()?;
            total = total.saturating_add(best);
        }
        marked.sort_unstable();
        marked.dedup();
        Some((total, marked))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    pub target: RefTarget,
    pub kind_tag: &'static str,
    pub name: String,
    pub context: String,
    pub cwd: Option<String>,
    pub excerpt: Option<String>,
    /// Grapheme indices highlighted in name (col 0), cwd (col 1), or excerpt (col 2).
    pub marked: Vec<u32>,
}

pub type Results = [Vec<Hit>; 3];

#[derive(Clone, Debug, Default)]
pub struct SearchState {
    pub query: String,
    pub caret: Option<usize>,
    pub editing: bool,
    pub column: usize,
    pub selected: [usize; 3],
}

impl SearchState {
    pub fn open() -> Self {
        Self {
            editing: true,
            ..Self::default()
        }
    }

    pub fn reset_selection(&mut self, results: &Results) {
        self.selected = [0; 3];
        if results[self.column].is_empty()
            && let Some(col) = results.iter().position(|hits| !hits.is_empty())
        {
            self.column = col;
        }
    }

    pub fn step(&mut self, cols: isize, rows: isize, results: &Results) {
        self.column = self
            .column
            .saturating_add_signed(cols)
            .min(COLUMNS.len() - 1);
        let at = &mut self.selected[self.column];
        *at = at
            .saturating_add_signed(rows)
            .min(results[self.column].len().saturating_sub(1));
    }

    pub fn hit<'a>(&self, results: &'a Results) -> Option<&'a Hit> {
        let idx = self.selected[self.column].min(results[self.column].len().saturating_sub(1));
        results[self.column].get(idx)
    }
}

pub fn matches(state: &State, screens: &impl Screens, text: &str) -> Results {
    let query = Query::new(text);
    let needle_raw = text.trim();
    let exact_case = needle_raw.chars().any(char::is_uppercase);
    let needle = if exact_case {
        needle_raw.to_string()
    } else {
        needle_raw.to_lowercase()
    };
    let mut matcher = Matcher::new(Config::DEFAULT);
    let mut scratch = Vec::new();
    let mut ranked: [Vec<(u8, u32, Hit)>; 3] = Default::default();
    let tree_paths = state.tree_paths();
    let mut content_cache: HashMap<u64, Option<(String, Vec<u32>)>> = HashMap::new();

    // 1. Panes
    for pane in &state.panes {
        let label = pane.label();
        let target = state.canonical_target(pane.id);
        let path_ctx = tree_paths
            .get(&RefTarget::Pane(pane.id))
            .map(|p| p.join(" › "))
            .unwrap_or_default();
        let mut extras = Vec::new();
        if !path_ctx.is_empty() {
            extras.push(path_ctx.clone());
        }
        if let Some(p) = &pane.program {
            extras.push(p.clone());
        }
        if let Some(t) = &pane.title {
            extras.push(t.clone());
        }
        extras.push(pane.command.clone());
        extras.extend(pane.args.iter().cloned());
        if let Some(cwd) = &pane.cwd {
            extras.push(cwd.clone());
        }

        if let Some((score, marked)) =
            query.score_fields(&label, &extras, &mut matcher, &mut scratch)
        {
            ranked[0].push((
                0,
                score,
                Hit {
                    target: RefTarget::Pane(pane.id),
                    kind_tag: "pane",
                    name: label.clone(),
                    context: path_ctx.clone(),
                    cwd: pane.cwd.clone(),
                    excerpt: None,
                    marked,
                },
            ));
        }

        if let Some(cwd) = pane.cwd.as_deref()
            && let Some((score, marked)) = query.indexed(cwd, &mut matcher, &mut scratch)
        {
            ranked[1].push((
                0,
                score,
                Hit {
                    target: RefTarget::Pane(pane.id),
                    kind_tag: "pane",
                    name: label.clone(),
                    context: path_ctx.clone(),
                    cwd: Some(cwd.to_string()),
                    excerpt: None,
                    marked,
                },
            ));
        }

        if !needle.is_empty()
            && let Some((excerpt, marked)) = content_cache
                .entry(pane.id)
                .or_insert_with(|| {
                    let excerpt = text_match(screens.screen_of(pane.id)?, &needle, exact_case)?;
                    let marked = literal_indices(&excerpt, &needle, exact_case);
                    Some((excerpt, marked))
                })
                .clone()
        {
            ranked[2].push((
                0,
                0,
                Hit {
                    target,
                    kind_tag: "pane",
                    name: label,
                    context: path_ctx,
                    cwd: pane.cwd.clone(),
                    excerpt: Some(excerpt),
                    marked,
                },
            ));
        }
    }

    // 2. Frames
    for frame in &state.frames {
        let label = state.frame_label(frame.id);
        let path_ctx = tree_paths
            .get(&RefTarget::Frame(frame.id))
            .map(|p| p.join(" › "))
            .unwrap_or_default();
        let extras = if path_ctx.is_empty() {
            Vec::new()
        } else {
            vec![path_ctx.clone()]
        };
        if let Some((score, marked)) =
            query.score_fields(&label, &extras, &mut matcher, &mut scratch)
        {
            ranked[0].push((
                1,
                score,
                Hit {
                    target: RefTarget::Frame(frame.id),
                    kind_tag: "frame",
                    name: label,
                    context: path_ctx,
                    cwd: state.pane(frame.active_pane()).and_then(|p| p.cwd.clone()),
                    excerpt: None,
                    marked,
                },
            ));
        }
    }

    // 3. Layout groups (in `tree` layouts)
    let mut group_hits = Vec::new();
    for layout in &state.layouts.items {
        if let LayoutKind::Tree { items, .. } = &layout.kind {
            let mut prefix = vec![layout.name.clone()];
            collect_groups(items, &mut prefix, &mut group_hits);
        }
    }
    for (name, ctx, target) in group_hits {
        if let Some((score, marked)) = query.indexed(&name, &mut matcher, &mut scratch) {
            ranked[0].push((
                2,
                score,
                Hit {
                    target,
                    kind_tag: "group",
                    name,
                    context: ctx,
                    cwd: state
                        .resolve_pane(target)
                        .and_then(|pid| state.pane(pid)?.cwd.clone()),
                    excerpt: None,
                    marked,
                },
            ));
        }
    }

    let [mut names, mut locations, content] = ranked;
    names.sort_by_key(|(order, score, _)| (*order, Reverse(*score)));
    locations.sort_by_key(|(_, score, _)| Reverse(*score));
    [names, locations, content].map(|v| v.into_iter().map(|(_, _, h)| h).collect())
}

fn collect_groups(
    items: &[TreeEntry],
    prefix: &mut Vec<String>,
    out: &mut Vec<(String, String, RefTarget)>,
) {
    for entry in items {
        if let TreeEntry::Group(g) = entry {
            if let Some(target) = active_descendant(g) {
                out.push((g.name.clone(), prefix.join(" › "), target));
            }
            prefix.push(g.name.clone());
            collect_groups(&g.items, prefix, out);
            prefix.pop();
        }
    }
}

fn literal_indices(text: &str, needle: &str, exact_case: bool) -> Vec<u32> {
    let folded;
    let haystack = if exact_case {
        text
    } else {
        folded = text.to_lowercase();
        &folded
    };
    let mut ranges = haystack.match_indices(needle).peekable();
    let mut end = 0;
    text.graphemes(true)
        .enumerate()
        .filter_map(|(i, grapheme)| {
            let start = end;
            end += if exact_case || grapheme.is_ascii() {
                grapheme.len()
            } else {
                grapheme
                    .chars()
                    .flat_map(char::to_lowercase)
                    .map(char::len_utf8)
                    .sum()
            };
            while ranges
                .peek()
                .is_some_and(|(at, matched)| at + matched.len() <= start)
            {
                ranges.next();
            }
            ranges
                .peek()
                .is_some_and(|(at, _)| *at < end)
                .then_some(i as u32)
        })
        .collect()
}

fn text_match(screen: &Screen, needle: &str, exact_case: bool) -> Option<String> {
    let parser = lock(screen);
    let mut folded = String::new();
    let mut check = |line: &str| {
        if exact_case {
            return line.contains(needle);
        }
        if line.is_ascii() {
            folded.clear();
            folded.push_str(line);
            folded.make_ascii_lowercase();
            folded.contains(needle)
        } else {
            line.to_lowercase().contains(needle)
        }
    };
    if let Some(line) = parser
        .screen()
        .contents()
        .lines()
        .rev()
        .find(|line| check(line))
    {
        return Some(line.trim().into());
    }
    let mut plain = String::new();
    for line in parser.callbacks().history.recent_rows() {
        let line = if line.contains('\x1b') {
            plain.clear();
            plain.extend(vt100::capture::basic_formatted_to_plain(line));
            &plain
        } else {
            line
        };
        if check(line) {
            return Some(line.trim().into());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        num::NonZeroU16,
        sync::{Arc, Mutex},
    };

    struct TestScreens(HashMap<u64, Screen>);
    impl Screens for TestScreens {
        fn screen_of(&self, pane_id: u64) -> Option<&Screen> {
            self.0.get(&pane_id)
        }
    }

    #[test]
    fn searches_name_location_and_content_with_fzf_syntax() {
        let mut s = crate::state::tests::sample();
        s.pane_mut(1).unwrap().program = Some("nvim".into());
        let mut parser = vt100::Parser::new_with_callbacks(
            NonZeroU16::new(2).unwrap(),
            NonZeroU16::new(30).unwrap(),
            0,
            crate::runtime::Replies::default(),
        );
        parser.process(b"hel\x1b[31mlo\x1b[0m neon\r\nsecond\r\nthird");
        let screens = TestScreens(HashMap::from([(1, Arc::new(Mutex::new(parser)))]));

        // Multi-field AND + exclusion
        let [names, _, _] = matches(&s, &screens, "edt nvm !logs");
        assert!(names.iter().any(|h| h.target == RefTarget::Pane(1)));

        // Location fuzzy match
        let [_, locs, _] = matches(&s, &screens, "api$");
        assert_eq!(locs.len(), 1);
        assert_eq!(locs[0].target, RefTarget::Pane(2));

        // Content literal match across ANSI colors + smart case
        let [_, _, content] = matches(&s, &screens, "hello neon");
        assert_eq!(content.len(), 1);
        assert_eq!(content[0].excerpt.as_deref(), Some("hello neon"));
        assert!(matches(&s, &screens, "HELLO NEON")[2].is_empty());
    }
}
