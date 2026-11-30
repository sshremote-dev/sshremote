//! Wrong passwords counted by where they come from, and the calls taken at once.

use super::*;

/// Wrong passwords in a row past which a place they come from (an address, or an IPv6 network's
/// /64) is not checked for a day, or until the password is changed: a guesser gets this many
/// tries there, not thousands. `LOCK_ALL_AFTER` in a row from places not let in lately (more
/// than one place makes alone) stop the checking of all such places the same way; those a right
/// password came from lately are still checked, so a guesser who knows the ID cannot lock its
/// owner out.
pub(super) const LOCK_AFTER: u32 = 20;
pub(super) const LOCK_ALL_AFTER: u32 = 100;
pub(super) const LOCK_FOR: Duration = Duration::from_secs(24 * 3600);
/// Calls answered at once; more (a flood from a relay or someone on the path) are dropped. Places
/// let in lately have a few more of their own, which a flood from elsewhere cannot take.
pub(super) const MOST_CALLS: usize = 8;
const KNOWN_CALLS: usize = 4;
/// Places let in lately that are remembered, and places with wrong passwords counted.
const KNOWN_MOST: usize = 32;
const COUNTED_MOST: usize = 4096;

/// Where guesses are counted from: an address, or the /64 an IPv6 one is in (one network's).
pub(super) fn place(from: Option<std::net::IpAddr>) -> String {
    match from.map(|a| a.to_canonical()) {
        Some(std::net::IpAddr::V4(a)) => a.to_string(),
        Some(std::net::IpAddr::V6(a)) => {
            let s = a.segments();
            format!("{:x}:{:x}:{:x}:{:x}::/64", s[0], s[1], s[2], s[3])
        }
        None => "?".into(),
    }
}

/// Wrong passwords seen lately, and one password check at a time: guesses wait their turn and
/// cost more time each, and the count fades after a quiet quarter of an hour, so wrong guesses
/// slow an attacker without locking the owner out. Many in a row stop the checking (see
/// `LOCK_AFTER`); places a right password came from lately keep a way of their own in.
#[derive(Default)]
pub(super) struct Guard {
    /// Wrong passwords from places not let in lately, for their delay, and those in a row.
    failures: Mutex<(u32, Option<std::time::Instant>)>,
    pub(super) strikes: Mutex<(u32, Option<std::time::Instant>)>,
    /// Each place's wrong passwords in a row, and when the last was.
    pub(super) places: Mutex<std::collections::HashMap<String, (u32, std::time::Instant)>>,
    /// Places a right password came from lately, the latest last.
    known: Mutex<std::collections::VecDeque<String>>,
    pub(super) turn: Mutex<()>,
    /// Calls waiting for the turn: past two, more are turned away at once, so a queue of guesses
    /// cannot keep the owner's own call waiting until it gives up.
    pub(super) waiting: std::sync::atomic::AtomicUsize,
    /// Calls being answered now.
    pub(super) calls: std::sync::atomic::AtomicUsize,
}

/// Wrong passwords in a row in this process's remote access from places not let in lately, for
/// the window.
static STRIKES: AtomicU32 = AtomicU32::new(0);

/// Whether this process's remote access stopped taking passwords from places not let in lately,
/// after too many wrong ones.
pub fn locked() -> bool {
    STRIKES.load(Ordering::Relaxed) >= LOCK_ALL_AFTER
}

impl Guard {
    /// A right password came from there lately.
    pub(super) fn known(&self, from: &str) -> bool {
        self.known.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|k| k == from)
    }

    /// No password is checked from there: too many wrong ones in a row, not long ago, from there
    /// (or, for a place not let in lately, from all such places).
    pub(super) fn locked(&self, from: &str) -> bool {
        let mut places = self.places.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((n, at)) = places.get(from).copied() {
            if at.elapsed() > LOCK_FOR {
                places.remove(from);
            } else if n >= LOCK_AFTER {
                return true;
            }
        }
        drop(places);
        if self.known(from) {
            return false;
        }
        let mut s = self.strikes.lock().unwrap_or_else(|e| e.into_inner());
        if s.1.is_some_and(|t| t.elapsed() > LOCK_FOR) {
            *s = (0, None);
            STRIKES.store(0, Ordering::Relaxed);
        }
        s.0 >= LOCK_ALL_AFTER
    }

    /// A new password: what was guessed against the old one no longer counts.
    pub(super) fn reset(&self) {
        *self.strikes.lock().unwrap_or_else(|e| e.into_inner()) = (0, None);
        *self.failures.lock().unwrap_or_else(|e| e.into_inner()) = (0, None);
        self.places.lock().unwrap_or_else(|e| e.into_inner()).clear();
        STRIKES.store(0, Ordering::Relaxed);
    }

    /// How long a check from there waits first: more for each wrong one lately, from there or,
    /// for a place not let in lately, from all such places.
    pub(super) fn delay(&self, from: &str) -> Duration {
        let wait = |n: u32| if n == 0 { Duration::ZERO } else { Duration::from_secs((1u64 << n.min(5)).min(30)) };
        let quiet = Duration::from_secs(15 * 60);
        let own = self.places.lock().unwrap_or_else(|e| e.into_inner()).get(from).filter(|(_, at)| at.elapsed() < quiet).map_or(0, |p| p.0);
        if self.known(from) {
            return wait(own);
        }
        let mut f = self.failures.lock().unwrap_or_else(|e| e.into_inner());
        if f.1.is_some_and(|t| t.elapsed() > quiet) {
            *f = (0, None);
        }
        wait(own.max(f.0))
    }

    pub(super) fn failed(&self, from: &str) {
        let now = std::time::Instant::now();
        let mut places = self.places.lock().unwrap_or_else(|e| e.into_inner());
        if places.len() >= COUNTED_MOST {
            // Addresses made up by the thousand: only those locked out are kept.
            places.retain(|_, (n, at)| *n >= LOCK_AFTER && at.elapsed() < LOCK_FOR);
        }
        let p = places.entry(from.to_string()).or_insert((0, now));
        *p = (p.0 + 1, now);
        drop(places);
        if self.known(from) {
            return;
        }
        let mut f = self.failures.lock().unwrap_or_else(|e| e.into_inner());
        *f = (f.0 + 1, Some(now));
        let mut s = self.strikes.lock().unwrap_or_else(|e| e.into_inner());
        *s = (s.0 + 1, Some(now));
        STRIKES.store(s.0, Ordering::Relaxed);
    }

    pub(super) fn passed(&self, from: &str) {
        self.places.lock().unwrap_or_else(|e| e.into_inner()).remove(from);
        let mut known = self.known.lock().unwrap_or_else(|e| e.into_inner());
        known.retain(|k| k != from);
        if known.len() >= KNOWN_MOST {
            known.pop_front();
        }
        known.push_back(from.to_string());
        drop(known);
        *self.failures.lock().unwrap_or_else(|e| e.into_inner()) = (0, None);
        *self.strikes.lock().unwrap_or_else(|e| e.into_inner()) = (0, None);
        STRIKES.store(0, Ordering::Relaxed);
    }

    /// Takes one of the calls answered at once, if there is one for a call from there.
    /// A place for one call more from `from`, if it may have one: given back as the slot goes,
    /// also when its call ends in a panic.
    pub(super) fn take_call(self: &Arc<Self>, from: &str) -> Option<CallSlot> {
        if self.locked(from) {
            return None;
        }
        let most = if self.known(from) { MOST_CALLS + KNOWN_CALLS } else { MOST_CALLS };
        if self.calls.fetch_add(1, Ordering::AcqRel) >= most {
            self.calls.fetch_sub(1, Ordering::AcqRel);
            return None;
        }
        Some(CallSlot(self.clone()))
    }
}

/// One of the calls taken at once (`Guard::take_call`).
pub(super) struct CallSlot(Arc<Guard>);

impl Drop for CallSlot {
    fn drop(&mut self) {
        self.0.calls.fetch_sub(1, Ordering::AcqRel);
    }
}
