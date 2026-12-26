//! Navigation key gestures belong to a client, never to its shared PTY.
//! Double-press (default 300ms) or hold (default 600ms) of Ctrl+Alt+Backspace
//! opens or raises navigation without toggling it closed.

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};

use crate::keys;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Gestures {
    pub double_escape_ms: u64,
    pub hold_escape_ms: u64,
}

impl Default for Gestures {
    fn default() -> Self {
        Self {
            double_escape_ms: 300,
            hold_escape_ms: 600,
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum Action {
    Pass,
    Consume,
    Open,
}

const REPEAT_GAP: Duration = Duration::from_millis(150);

#[derive(Default)]
pub struct NavigationKey {
    /// True when the outer terminal reports repeats and releases (kitty flag 2).
    pub events: bool,
    last_press: Option<Instant>,
    down: Option<Down>,
    fired: bool,
}

struct Down {
    since: Instant,
    latest: Instant,
    repeats: usize,
}

impl NavigationKey {
    pub fn reset(&mut self) {
        *self = Self {
            events: self.events,
            ..Self::default()
        };
    }

    pub fn key(
        &mut self,
        key: &KeyEvent,
        allow_double: bool,
        allow_hold: bool,
        settings: Gestures,
        now: Instant,
    ) -> Action {
        if !keys::ctrl_alt(key, KeyCode::Backspace) {
            if key.kind != KeyEventKind::Release && !self.fired {
                self.reset();
            }
            return Action::Pass;
        }
        if key.kind == KeyEventKind::Release {
            let open = allow_hold && self.poll(settings, now);
            if self.fired {
                self.last_press = None;
            }
            self.down = None;
            self.fired = false;
            return if open { Action::Open } else { Action::Pass };
        }
        if self.fired {
            if self.events
                || self
                    .down
                    .as_ref()
                    .is_some_and(|down| now.saturating_duration_since(down.latest) <= REPEAT_GAP)
            {
                if let Some(down) = &mut self.down {
                    down.latest = now;
                }
                return Action::Consume;
            }
            self.reset();
        }
        let active = (allow_double && settings.double_escape_ms > 0)
            || (allow_hold && settings.hold_escape_ms > 0);
        if !active {
            self.reset();
            return Action::Pass;
        }
        let repeating = self.down.as_ref().is_some_and(|down| {
            self.events
                || (allow_hold
                    && settings.hold_escape_ms > 0
                    && down.repeats > 0
                    && now.saturating_duration_since(down.latest) <= REPEAT_GAP)
        });
        if !repeating
            && allow_double
            && settings.double_escape_ms > 0
            && self.last_press.is_some_and(|last| {
                now.saturating_duration_since(last)
                    <= Duration::from_millis(settings.double_escape_ms)
            })
        {
            self.fire(now);
            return Action::Open;
        }
        if allow_hold {
            if let Some(down) = &mut self.down
                && (repeating
                    || (!self.events
                        && settings.hold_escape_ms > 0
                        && down.repeats == 0
                        && now.saturating_duration_since(down.latest)
                            <= Duration::from_millis(settings.hold_escape_ms.max(1000))))
            {
                down.latest = now;
                down.repeats = down.repeats.saturating_add(1);
            } else {
                self.down = Some(Down {
                    since: now,
                    latest: now,
                    repeats: 0,
                });
            }
        } else {
            self.down = None;
        }
        self.last_press = Some(now);
        if allow_hold && self.poll(settings, now) {
            Action::Open
        } else {
            Action::Pass
        }
    }

    pub fn waiting(&self) -> bool {
        !self.fired
            && self
                .down
                .as_ref()
                .is_some_and(|down| self.events || down.repeats >= 2)
    }

    pub fn poll(&mut self, settings: Gestures, now: Instant) -> bool {
        if !self.events
            && !self.fired
            && self.down.as_ref().is_some_and(|down| {
                down.repeats >= 2 && now.saturating_duration_since(down.latest) > REPEAT_GAP
            })
        {
            self.down = None;
        }
        if settings.hold_escape_ms > 0
            && self.waiting()
            && self.down.as_ref().is_some_and(|down| {
                now.saturating_duration_since(down.since)
                    >= Duration::from_millis(settings.hold_escape_ms)
                    && (self.events || now.saturating_duration_since(down.latest) <= REPEAT_GAP)
            })
        {
            self.fire(now);
            true
        } else {
            false
        }
    }

    fn fire(&mut self, now: Instant) {
        self.fired = true;
        self.last_press = None;
        self.down.get_or_insert(Down {
            since: now,
            latest: now,
            repeats: 0,
        });
        if let Some(down) = &mut self.down {
            down.latest = now;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyModifiers;

    fn chord(kind: KeyEventKind) -> KeyEvent {
        KeyEvent::new_with_kind(
            KeyCode::Backspace,
            KeyModifiers::CONTROL | KeyModifiers::ALT,
            kind,
        )
    }

    #[test]
    fn double_press_and_hold_work_independently() {
        let now = Instant::now();
        let settings = Gestures::default();
        let mut keys = NavigationKey {
            events: true,
            ..Default::default()
        };
        assert_eq!(
            keys.key(&chord(KeyEventKind::Press), true, true, settings, now),
            Action::Pass
        );
        keys.key(
            &chord(KeyEventKind::Release),
            true,
            true,
            settings,
            now + Duration::from_millis(40),
        );
        assert_eq!(
            keys.key(
                &chord(KeyEventKind::Press),
                true,
                true,
                settings,
                now + Duration::from_millis(120)
            ),
            Action::Open
        );
        keys.reset();
        keys.key(
            &chord(KeyEventKind::Press),
            true,
            true,
            settings,
            now + Duration::from_secs(2),
        );
        assert!(!keys.poll(settings, now + Duration::from_millis(2599)));
        assert!(keys.poll(settings, now + Duration::from_millis(2600)));
    }
}
