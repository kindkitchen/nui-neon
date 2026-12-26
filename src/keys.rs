//! Keys: their notation in decoration and plugins, and their byte encodings for terminals.

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

pub const INSERT_KEY: &str = "ctrl-alt-i";
pub const NORMAL_KEY: &str = "ctrl-alt-backspace";
pub const PASSTHROUGH_KEY: &str = "ctrl-alt-space";

pub fn ctrl_alt(key: &KeyEvent, code: KeyCode) -> bool {
    key.code == code && key.modifiers == (KeyModifiers::CONTROL | KeyModifiers::ALT)
}

const NAMED: [(&str, KeyCode); 18] = [
    ("space", KeyCode::Char(' ')),
    ("enter", KeyCode::Enter),
    ("esc", KeyCode::Esc),
    ("tab", KeyCode::Tab),
    ("backtab", KeyCode::BackTab),
    ("backspace", KeyCode::Backspace),
    ("delete", KeyCode::Delete),
    ("insert", KeyCode::Insert),
    ("home", KeyCode::Home),
    ("end", KeyCode::End),
    ("startline", KeyCode::Home),
    ("endline", KeyCode::End),
    ("pageup", KeyCode::PageUp),
    ("pagedown", KeyCode::PageDown),
    ("up", KeyCode::Up),
    ("down", KeyCode::Down),
    ("left", KeyCode::Left),
    ("right", KeyCode::Right),
];

/// The kitty keyboard disambiguate flag: the flag emulated for inner programs.
pub const DISAMBIGUATE: u8 = 1;

/// Canonical notation of a key event: `n`, `N`, `ctrl-g`, `alt-enter`, `shift-up`, `super-k`, `f5`.
pub fn notation(key: &KeyEvent) -> Option<String> {
    format(key.code, key.modifiers)
}

/// Canonicalize a notation string (`Ctrl-G` -> `ctrl-g`, `StartLine` -> `home`, `cmd-k` -> `super-k`).
pub fn canonical(notation: &str) -> Option<String> {
    let (code, modifiers) = parse(notation)?;
    format(code, modifiers)
}

fn parse(notation: &str) -> Option<(KeyCode, KeyModifiers)> {
    let mut modifiers = KeyModifiers::NONE;
    let mut rest = notation;
    loop {
        let lower = rest.to_ascii_lowercase();
        let Some((prefix, modifier)) = [
            ("ctrl-", KeyModifiers::CONTROL),
            ("alt-", KeyModifiers::ALT),
            ("super-", KeyModifiers::SUPER),
            ("cmd-", KeyModifiers::SUPER),
            ("shift-", KeyModifiers::SHIFT),
        ]
        .into_iter()
        .find(|(prefix, _)| lower.starts_with(prefix) && rest.len() > prefix.len()) else {
            break;
        };
        modifiers |= modifier;
        rest = &rest[prefix.len()..];
    }
    let mut chars = rest.chars();
    let code = match (chars.next(), chars.next()) {
        (Some(c), None) => KeyCode::Char(c),
        _ => {
            let name = rest.to_ascii_lowercase();
            match name.strip_prefix('f').and_then(|n| n.parse().ok()) {
                Some(n @ 1..=12) => KeyCode::F(n),
                _ => NAMED.iter().find(|(known, _)| *known == name)?.1,
            }
        }
    };
    Some((code, modifiers))
}

fn format(code: KeyCode, modifiers: KeyModifiers) -> Option<String> {
    let code = if code == KeyCode::Tab && modifiers.contains(KeyModifiers::SHIFT) {
        KeyCode::BackTab
    } else {
        code
    };
    if modifiers.intersects(KeyModifiers::HYPER | KeyModifiers::META) {
        return None;
    }
    let ctrl = modifiers.contains(KeyModifiers::CONTROL);
    let mut prefix = String::new();
    if ctrl {
        prefix += "ctrl-";
    }
    if modifiers.contains(KeyModifiers::ALT) {
        prefix += "alt-";
    }
    if modifiers.contains(KeyModifiers::SUPER) {
        prefix += "super-";
    }
    let name = match code {
        KeyCode::Char(' ') => "space".to_string(),
        KeyCode::Char(c) if ctrl => c.to_ascii_lowercase().to_string(),
        KeyCode::Char(c) if modifiers.contains(KeyModifiers::SHIFT) => {
            c.to_ascii_uppercase().to_string()
        }
        KeyCode::Char(c) => c.to_string(),
        KeyCode::F(n) => format!("f{n}"),
        other => NAMED
            .iter()
            .find(|(_, known)| *known == other)?
            .0
            .to_string(),
    };
    if modifiers.contains(KeyModifiers::SHIFT)
        && (!matches!(code, KeyCode::Char(_) | KeyCode::BackTab)
            || (ctrl && modifiers.contains(KeyModifiers::ALT)))
    {
        prefix += "shift-";
    }
    Some(prefix + &name)
}

/// How an inner program wants its keys encoded.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Mode {
    pub application_cursor: bool,
    pub kitty: u8,
    pub modify_other_keys: u8,
}

#[derive(Clone, Copy)]
struct Held {
    shift: bool,
    alt: bool,
    ctrl: bool,
    sup: bool,
}

impl Held {
    fn of(key: &KeyEvent) -> Held {
        let modifiers = key.modifiers;
        Held {
            shift: modifiers.contains(KeyModifiers::SHIFT)
                || key.code == KeyCode::BackTab
                || matches!(key.code, KeyCode::Char(c) if c.is_uppercase()),
            alt: modifiers.contains(KeyModifiers::ALT),
            ctrl: modifiers.contains(KeyModifiers::CONTROL),
            sup: modifiers.contains(KeyModifiers::SUPER),
        }
    }

    fn parameter(self) -> u8 {
        1 + self.shift as u8 + 2 * self.alt as u8 + 4 * self.ctrl as u8 + 8 * self.sup as u8
    }

    fn only_alt(self) -> bool {
        self.alt && !self.shift && !self.ctrl && !self.sup
    }
}

/// Encode a key event for an inner PTY process according to its negotiated mode.
pub fn encode(key: &KeyEvent, mode: Mode) -> Vec<u8> {
    let held = Held::of(key);
    let modifier = held.parameter();
    let text = match key.code {
        KeyCode::Up
        | KeyCode::Down
        | KeyCode::Right
        | KeyCode::Left
        | KeyCode::Home
        | KeyCode::End => {
            let letter = match key.code {
                KeyCode::Up => 'A',
                KeyCode::Down => 'B',
                KeyCode::Right => 'C',
                KeyCode::Left => 'D',
                KeyCode::Home => 'H',
                _ => 'F',
            };
            match (modifier, mode.application_cursor) {
                (1, true) => format!("\x1bO{letter}"),
                (1, false) => format!("\x1b[{letter}"),
                _ => format!("\x1b[1;{modifier}{letter}"),
            }
        }
        KeyCode::Insert | KeyCode::Delete | KeyCode::PageUp | KeyCode::PageDown => {
            let number = match key.code {
                KeyCode::Insert => 2,
                KeyCode::Delete => 3,
                KeyCode::PageUp => 5,
                _ => 6,
            };
            tilde(number, modifier)
        }
        KeyCode::F(3) if modifier > 1 => tilde(13, modifier),
        KeyCode::F(n @ 1..=4) => {
            let letter = ['P', 'Q', 'R', 'S'][n as usize - 1];
            if modifier == 1 {
                format!("\x1bO{letter}")
            } else {
                format!("\x1b[1;{modifier}{letter}")
            }
        }
        KeyCode::F(n @ 5..=12) => tilde([15, 17, 18, 19, 20, 21, 23, 24][n as usize - 5], modifier),
        KeyCode::F(n @ 13..=35) if mode.kitty & DISAMBIGUATE != 0 => {
            csi_u(57363 + n as u32, modifier)
        }
        _ if mode.kitty & DISAMBIGUATE != 0 => kitty(key.code, held),
        _ => match modify_other_keys(key.code, held, mode.modify_other_keys) {
            Some(text) => text,
            None => legacy(key.code, held),
        },
    };
    text.into_bytes()
}

fn kitty(code: KeyCode, held: Held) -> String {
    let modifier = held.parameter();
    let (code, plain) = match code {
        KeyCode::Char(c) if !held.alt && !held.ctrl && !held.sup => return c.to_string(),
        KeyCode::Char(c) => (unshifted(c) as u32, ""),
        KeyCode::Enter => (13, "\r"),
        KeyCode::Tab | KeyCode::BackTab => (9, "\t"),
        KeyCode::Backspace => (127, "\x7f"),
        KeyCode::Esc => (27, ""),
        _ => return String::new(),
    };
    if modifier == 1 && !plain.is_empty() {
        return plain.into();
    }
    csi_u(code, modifier)
}

fn modify_other_keys(code: KeyCode, held: Held, level: u8) -> Option<String> {
    let modifier = held.parameter();
    if level == 0 || modifier == 1 {
        return None;
    }
    let all = level >= 2;
    let code = match code {
        KeyCode::Enter if all || !held.only_alt() => 13,
        KeyCode::Esc if all || !held.only_alt() => 27,
        KeyCode::Tab | KeyCode::BackTab
            if all || !(held.only_alt() || (held.shift && modifier == 2)) =>
        {
            9
        }
        KeyCode::Backspace if all && !(held.ctrl && modifier == 5) => 127,
        KeyCode::Char(' ') if held.shift && modifier == 2 && all => 32,
        KeyCode::Char(c) if held.alt || held.ctrl || held.sup => {
            let distinct = (held.ctrl && modifier == 5 && control(c).is_some()) || held.only_alt();
            if !all && distinct {
                return None;
            }
            c as u32
        }
        _ => return None,
    };
    Some(format!("\x1b[27;{modifier};{code}~"))
}

fn legacy(code: KeyCode, held: Held) -> String {
    let escape = if held.alt { "\x1b" } else { "" };
    match code {
        KeyCode::Char(c) => match held.ctrl.then(|| control(c)).flatten() {
            Some(byte) => format!("{escape}{}", byte as char),
            None => format!("{escape}{c}"),
        },
        KeyCode::Enter => format!("{escape}\r"),
        KeyCode::Tab if held.shift => "\x1b[Z".into(),
        KeyCode::BackTab => "\x1b[Z".into(),
        KeyCode::Tab => format!("{escape}\t"),
        KeyCode::Backspace => format!("{escape}{}", if held.ctrl { '\x08' } else { '\x7f' }),
        KeyCode::Esc => format!("{escape}\x1b"),
        _ => String::new(),
    }
}

fn tilde(number: u8, modifier: u8) -> String {
    if modifier == 1 {
        format!("\x1b[{number}~")
    } else {
        format!("\x1b[{number};{modifier}~")
    }
}

fn csi_u(code: u32, modifier: u8) -> String {
    if modifier == 1 {
        format!("\x1b[{code}u")
    } else {
        format!("\x1b[{code};{modifier}u")
    }
}

fn unshifted(c: char) -> char {
    let mut lower = c.to_lowercase();
    match (lower.next(), lower.next()) {
        (Some(lower), None) => lower,
        _ => c,
    }
}

fn control(c: char) -> Option<u8> {
    match c {
        'a'..='z' => Some(c as u8 - b'a' + 1),
        'A'..='Z' => Some(c as u8 - b'A' + 1),
        '@' | ' ' | '2' => Some(0),
        '[' | '3' => Some(0x1b),
        '\\' | '4' => Some(0x1c),
        ']' | '5' => Some(0x1d),
        '^' | '6' => Some(0x1e),
        '_' | '/' | '7' => Some(0x1f),
        '?' | '8' => Some(0x7f),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    fn bytes(code: KeyCode, modifiers: KeyModifiers, mode: Mode) -> String {
        String::from_utf8(encode(&key(code, modifiers), mode)).unwrap()
    }

    const LEGACY: Mode = Mode {
        application_cursor: false,
        kitty: 0,
        modify_other_keys: 0,
    };
    const KITTY: Mode = Mode {
        kitty: DISAMBIGUATE,
        ..LEGACY
    };

    #[test]
    fn notation_round_trips_and_aliases() {
        for text in [
            "n",
            "N",
            "ctrl-g",
            "alt-enter",
            "shift-up",
            "super-k",
            "f5",
            "space",
            "-",
            "ctrl--",
            "right",
            "backtab",
        ] {
            assert_eq!(canonical(text).as_deref(), Some(text), "{text}");
        }
        assert_eq!(canonical("Ctrl-G").as_deref(), Some("ctrl-g"));
        assert_eq!(canonical("cmd-k").as_deref(), Some("super-k"));
        assert_eq!(canonical("StartLine"), canonical("home"));
        assert_eq!(canonical("EndLine"), canonical("end"));
        assert_eq!(canonical("shift-v"), canonical("V"));
        assert_eq!(canonical("ctrl-nope"), None);
    }

    #[test]
    fn encodes_legacy_kitty_and_modify_other_keys() {
        assert_eq!(
            bytes(KeyCode::Enter, KeyModifiers::SHIFT, KITTY),
            "\x1b[13;2u"
        );
        assert_eq!(bytes(KeyCode::Enter, KeyModifiers::SHIFT, LEGACY), "\r");
        let mok2 = Mode {
            modify_other_keys: 2,
            ..LEGACY
        };
        assert_eq!(
            bytes(KeyCode::Enter, KeyModifiers::SHIFT, mok2),
            "\x1b[27;2;13~"
        );
        assert_eq!(
            bytes(KeyCode::Char('c'), KeyModifiers::CONTROL, LEGACY),
            "\x03"
        );
        assert_eq!(
            bytes(KeyCode::Char('c'), KeyModifiers::CONTROL, KITTY),
            "\x1b[99;5u"
        );
    }
}
