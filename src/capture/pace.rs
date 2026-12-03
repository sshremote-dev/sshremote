//! The pace GNOME needs input at. A key reaches a program only once the input method (IBus) has
//! let it through, some milliseconds after it was given, and a click at once: one right after Ctrl
//! arrives without it. Before 45, GNOME also tells a program a change of Shift or Ctrl ahead of the
//! keys still held back, so "a" and Shift arrive as "A", and "%" as "5". What would overtake waits
//! until what came before is through.

use std::time::{Duration, Instant};

use crate::xk;

/// A key as it is given: by what it types, or by its place on the keyboard (an evdev code).
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Key {
    Sym(u32),
    Code(u32),
}

#[derive(Default)]
pub struct Pace {
    /// GNOME before 45: changes of Shift and Ctrl overtake keys.
    old: bool,
    /// When a key, and when a modifier, was last given.
    key: Option<Instant>,
    modifier: Option<Instant>,
    /// The modifiers down now (as keysyms), and since when.
    held: Vec<(u32, Instant)>,
}

impl Pace {
    /// IBus answers within 3 to 6 ms, also with every processor busy.
    const THROUGH: Duration = Duration::from_millis(20);
    const HELD: Duration = Duration::from_secs(30);

    /// For GNOME Shell `version` ("42.9").
    pub fn new(version: &str) -> Pace {
        let major = version.split('.').next().and_then(|v| v.parse::<u32>().ok());
        Pace { old: major.is_some_and(|v| v < 45), ..Pace::default() }
    }

    /// Whether keys are given waiting for GNOME's answer, so a stall of its does not use up the
    /// wait between them.
    pub fn answered(&self) -> bool {
        self.old
    }

    /// Before `key` goes down or up: waits where it may change what is held. (Mutter holds Shift or
    /// AltGr itself for what is typed with it.)
    pub fn before(&self, key: Key) {
        if self.old && (is_modifier(key) || may_need_shift(key)) {
            wait(self.key);
        }
    }

    /// `key` was given.
    pub fn given(&mut self, key: Key, down: bool) {
        if is_modifier(key) {
            self.modifier = Some(Instant::now());
            let sym = modifier_sym(key);
            self.held.retain(|(k, _)| *k != sym);
            if down {
                self.held.push((sym, Instant::now()));
            }
        } else if down {
            self.key = Some(Instant::now());
        }
    }

    /// Whether a modifier is held down.
    pub fn holds(&self) -> bool {
        // One whose letting go never came is not held for ever.
        self.held.iter().any(|(_, since)| since.elapsed() < Self::HELD)
    }

    /// Before a click or a scroll: what is held for it must have arrived.
    pub fn pointer(&self) {
        wait(self.modifier);
    }
}

fn wait(since: Option<Instant>) {
    if let Some(left) = since.and_then(|t| Pace::THROUGH.checked_sub(t.elapsed())) {
        std::thread::sleep(left);
    }
}

/// A modifier by its keysym, however it was given.
fn modifier_sym(key: Key) -> u32 {
    match key {
        Key::Sym(k) => k,
        Key::Code(c) => match c {
            29 => 0xffe3,
            97 => 0xffe4,
            42 => xk::SHIFT_L,
            54 => 0xffe2,
            56 => 0xffe9,
            100 => 0xffea,
            125 => 0xffeb,
            _ => 0xffec,
        },
    }
}

fn is_modifier(key: Key) -> bool {
    match key {
        // Shift to Hyper, AltGr (ISO_Level3_Shift), Mode_switch.
        Key::Sym(k) => (xk::SHIFT_L..=0xffee).contains(&k) || matches!(k, 0xfe03 | 0xff7e),
        // Ctrl, Shift, Alt and Super, left and right.
        Key::Code(c) => matches!(c, 29 | 97 | 42 | 54 | 56 | 100 | 125 | 126),
    }
}

/// Whether typing it may take Shift or AltGr: on some keyboard layout it does, for anything but
/// the small letters, the space, and the keys that type nothing.
fn may_need_shift(key: Key) -> bool {
    matches!(key, Key::Sym(k) if xk::to_char(k).is_some_and(|c| c != ' ' && !c.is_ascii_lowercase()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn took(f: impl FnOnce()) -> bool {
        let t = Instant::now();
        f();
        t.elapsed() >= Pace::THROUGH / 2
    }

    fn give(p: &mut Pace, key: Key, down: bool) {
        p.before(key);
        p.given(key, down);
    }

    #[test]
    fn a_change_of_shift_waits_for_the_key_before_it_where_gnome_needs_it() {
        let sym = |c: char| Key::Sym(xk::of_char(c));
        let mut p = Pace::new("42.9");
        assert!(!took(|| give(&mut p, Key::Sym(xk::SHIFT_L), true)), "nothing came before");
        assert!(!took(|| give(&mut p, sym('a'), true)), "a key after Shift needs no wait");
        assert!(took(|| give(&mut p, Key::Sym(xk::SHIFT_L), false)), "Shift let go right after a key");
        // Small letters, spaces and Enter follow each other without a wait.
        for k in [sym('b'), sym(' '), sym('c'), Key::Sym(xk::RETURN), sym('d')] {
            for down in [true, false] {
                assert!(!took(|| give(&mut p, k, down)), "{k:?}");
            }
        }
        // What may be typed with Shift: before it, and between its going down and up.
        assert!(took(|| give(&mut p, sym('%'), true)));
        assert!(took(|| give(&mut p, sym('%'), false)));
        assert!(!took(|| give(&mut p, sym('e'), true)));
        assert!(took(|| give(&mut p, Key::Code(29), true)), "Ctrl by its code");
        assert!(took(|| p.pointer()), "a click right after Ctrl");
        assert!(!took(|| p.pointer()), "and not later");
    }

    #[test]
    fn newer_gnome_is_given_keys_as_they_come() {
        for v in ["45.0", "46.0", "50.1", "", "dev"] {
            let mut p = Pace::new(v);
            assert!(!took(|| {
                for key in [Key::Sym(0x61), Key::Sym(xk::SHIFT_L), Key::Sym(0x25), Key::Code(29)] {
                    give(&mut p, key, true);
                    give(&mut p, key, false);
                }
            }));
            assert!(took(|| p.pointer()), "{v}: a click right after Ctrl");
            assert!(!took(|| p.pointer()), "{v}: and not later");
        }
        for v in ["42.9", "43.0", "44.10", "41.0", "3.38.4"] {
            assert!(Pace::new(v).answered(), "{v}");
        }
    }
}
