//! Single-line grapheme-aware inline prompt editor shared by rename, create, search, and help.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

fn edges(text: &str) -> impl DoubleEndedIterator<Item = usize> + '_ {
    text.grapheme_indices(true)
        .map(|(i, _)| i)
        .chain(std::iter::once(text.len()))
}

fn position(text: &str, caret: Option<usize>) -> usize {
    caret.map_or(text.len(), |at| {
        edges(text).rfind(|i| *i <= at).unwrap_or(0)
    })
}

fn move_to(text: &str, caret: &mut Option<usize>, at: usize) {
    *caret = (at < text.len()).then_some(at);
}

pub fn insert(text: &mut String, caret: &mut Option<usize>, input: &str) -> bool {
    let input: String = input.chars().filter(|c| !c.is_control()).collect();
    if input.is_empty() {
        return false;
    }
    let at = position(text, *caret);
    text.insert_str(at, &input);
    let next = edges(text).find(|i| *i >= at + input.len()).unwrap();
    move_to(text, caret, next);
    true
}

/// Returns whether the text changed (movement alone returns false).
pub fn key(text: &mut String, caret: &mut Option<usize>, key: &KeyEvent) -> bool {
    use KeyCode::*;
    let at = position(text, *caret);
    let modifiers = key.modifiers;
    let ctrl = modifiers == KeyModifiers::CONTROL;
    let ctrl_alt = modifiers == (KeyModifiers::CONTROL | KeyModifiers::ALT);
    let plain = (modifiers - KeyModifiers::SHIFT).is_empty();
    match key.code {
        Left if plain => move_to(text, caret, edges(text).rfind(|i| *i < at).unwrap_or(0)),
        Right if plain => move_to(
            text,
            caret,
            edges(text).find(|i| *i > at).unwrap_or(text.len()),
        ),
        Home if plain => move_to(text, caret, 0),
        End if plain => *caret = None,
        Left if ctrl_alt => move_to(text, caret, 0),
        Right if ctrl_alt => *caret = None,
        Char('a') if ctrl => move_to(text, caret, 0),
        Char('e') if ctrl => *caret = None,
        Char('u') if ctrl => {
            *caret = None;
            let changed = !text.is_empty();
            text.clear();
            return changed;
        }
        Backspace if plain => {
            let start = edges(text).rfind(|i| *i < at);
            if let Some(start) = start {
                text.drain(start..at);
                move_to(text, caret, start);
                return true;
            }
        }
        Delete if plain => {
            let end = edges(text).find(|i| *i > at);
            if let Some(end) = end {
                text.drain(at..end);
                move_to(text, caret, at);
                return true;
            }
        }
        Char(c) if plain => return insert(text, caret, c.encode_utf8(&mut [0; 4])),
        _ => {}
    }
    false
}

/// Visible text slice and caret cell offset within `width`.
pub fn view(text: &str, caret: Option<usize>, width: u16) -> (&str, u16) {
    let at = position(text, caret);
    let mut start = at;
    let mut cells = 0;
    for (i, glyph) in text[..at].grapheme_indices(true).rev() {
        let w = glyph.width();
        if cells + w >= usize::from(width) {
            break;
        }
        start = i;
        cells += w;
    }
    (&text[start..], cells as u16)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_whole_graphemes_mid_line() {
        let mut text = "a👩‍💻e\u{301}界".to_string();
        let mut caret = None;
        let k = |code| KeyEvent::new(code, KeyModifiers::NONE);
        assert!(!key(&mut text, &mut caret, &k(KeyCode::Left)));
        assert!(!key(&mut text, &mut caret, &k(KeyCode::Left)));
        assert_eq!(view(&text, caret, 3), ("👩‍💻e\u{301}界", 2));
        assert!(key(&mut text, &mut caret, &k(KeyCode::Delete)));
        assert!(insert(&mut text, &mut caret, "🚀\nx"));
        assert_eq!(text, "a👩‍💻🚀x界");
    }
}
