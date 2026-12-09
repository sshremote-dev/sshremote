//! Remote access by ID: this computer keeps a line open to a relay under a lasting ID, and a
//! viewer anywhere reaches it with that ID and the password, as RustDesk does; for PCs on Wi-Fi
//! or behind NAT with no fixed address. SSH stays the way for one host reached directly.
//!
//! Relay lines:
//!   agent:  `listen ID TOKEN` → `ok` | `taken`; then the relay sends `call NONCE` for each viewer
//!           and the agent answers with a new connection `accept ID NONCE` → `ok`, or turns it
//!           away on its line with `no NONCE`.
//!   viewer: `viewer ID` → `ok` | `offline` | `busy`; `status ID` → `online` | `offline`.
//! The relay never learns the password: both ends run SPAKE2 through it and seal every byte.

use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use crate::relaylink::{dial, line, online};
use crate::sys::{hex, random};

mod commands;
mod guard;
mod install;
mod rules;
mod settings;
mod state;

pub use commands::*;
pub use guard::*;
pub use install::*;
pub use rules::*;
pub use settings::*;
pub use state::*;

/// What let a viewer in: the ID at that relay, the password it gave (or that it asked), and
/// where it came from.
struct Welcome {
    id: String,
    relay: String,
    came: Came,
    from: Option<std::net::IpAddr>,
    /// The trusted device it came in from, in place of the two-step code.
    token: Option<Device>,
    /// Its ID and its device's key, where only some IDs come in.
    who: Option<(String, String)>,
}

enum Came {
    Lasting(String),
    OneTime(String),
    Request,
    /// A person of the computer's team, by a ticket.
    Team,
}

impl Welcome {
    fn new(c: &Config, came: &crate::net::Came, from: Option<std::net::IpAddr>, token: Option<Device>, who: Option<(String, String)>) -> Welcome {
        let came = match came {
            crate::net::Came::Lasting => Came::Lasting(c.password.clone()),
            crate::net::Came::OneTime => Came::OneTime(c.one_time.clone()),
            crate::net::Came::Request(_) => Came::Request,
            crate::net::Came::Team(_) => Came::Team,
        };
        Welcome { id: c.id.clone(), relay: c.relay.clone(), came, from, token, who }
    }

    /// Whether the settings `c` would still let it in.
    fn still(&self, c: &Config) -> bool {
        c.enabled
            && c.id == self.id
            // Through the first relay or another the settings still name.
            && (c.relay == self.relay || c.relays.contains(&self.relay))
            && comes_from(&c.from, self.from)
            // One in by a trusted device's token goes when it is no longer trusted (two-step
            // sign-in off, nothing to be trusted for, it stays).
            && self.token.as_ref().is_none_or(|t| c.totp.is_empty() || c.still_trusts(t))
            // A list of IDs set or changed: one not on it goes, as one from another device than
            // the one its ID is kept with.
            // (A team ticket's person is proved by the ticket's device, never by an ID.)
            && (matches!(self.came, Came::Team) || c.ids.trim().is_empty() || self.who.as_ref().is_some_and(|(id, key)| id_listed(&c.ids, id) && id_key(c, id).is_none_or(|k| k == *key)))
            && match &self.came {
                // A team policy that lets in its people alone ends password sessions too.
                Came::Lasting(p) => c.passwords.lasting() && *p == c.password && crate::team::client::policy().is_none_or(|t| t.password),
                Came::OneTime(p) => c.passwords.one_time() && *p == c.one_time && crate::team::client::policy().is_none_or(|t| t.password),
                Came::Request => c.requests,
                // While the computer stays in its team.
                Came::Team => crate::team::client::state().joined.is_some(),
            }
    }
}

/// Ends every viewer the settings `now` would not let in; all of them when it is off.
fn end_sessions_but(now: Option<&Config>) {
    SESSIONS.lock().unwrap_or_else(|e| e.into_inner()).retain(|(_, w, s)| {
        let stays = now.is_some_and(|c| w.still(c));
        if !stays {
            s.end();
        }
        stays
    });
}

/// Linux, with remote access at the login screen set up: which of its two services this is.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Role {
    /// The only one.
    Plain,
    /// Root's, at the login screen and on a locked screen, around the desktop of `owner`.
    LoginScreen(u32),
    /// The person's own, while their desktop is open on the screen.
    Owner(u32),
}

#[cfg(target_os = "linux")]
static ROLE: std::sync::OnceLock<Role> = std::sync::OnceLock::new();

#[cfg(target_os = "linux")]
fn role() -> Role {
    match *ROLE.get().unwrap_or(&Role::Plain) {
        // The person's own service learns of root's as soon as it is set up (after it, often).
        Role::Owner(_) if !crate::loginscreen::installed() => Role::Plain,
        r => r,
    }
}

/// This process is root's remote access at the login screen.
fn at_login_screen() -> bool {
    #[cfg(target_os = "linux")]
    return matches!(role(), Role::LoginScreen(_));
    #[allow(unreachable_code)]
    false
}

/// Whether the other of the two services answers for this computer now (Linux, with remote
/// access at the login screen): root's while the person's desktop is not open on the screen,
/// theirs while it is. Root's also waits while the person wants to let each viewer in, as
/// nobody at a login screen can.
fn standby() -> bool {
    #[cfg(target_os = "linux")]
    {
        use crate::console::Console;
        static SEEN: Mutex<Option<(std::time::Instant, Option<Console>)>> = Mutex::new(None);
        let r = role();
        if r == Role::Plain {
            return false;
        }
        let console = {
            let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
            match *seen {
                Some((at, c)) if at.elapsed() < Duration::from_millis(900) => c,
                _ => {
                    let c = crate::console::now();
                    *seen = Some((std::time::Instant::now(), c));
                    c
                }
            }
        };
        return match r {
            // Any open desktop is its own person's: someone else's switched to never shows
            // through root's (nor does anyone's own service serve it).
            Role::LoginScreen(_) => console.is_none_or(|c| matches!(c, Console::Open(_))) || effective().is_some_and(|c| c.ask),
            Role::Owner(uid) => console.is_some_and(|c| !c.open_for(uid)),
            Role::Plain => false,
        };
    }
    #[allow(unreachable_code)]
    false
}

/// The settings with the team's policy over them, for a computer in a team (docs/team.md).
pub fn with_policy(mut c: Config) -> Config {
    if let Some(p) = crate::team::client::policy() {
        c.allow &= p.rights;
        if let Some(a) = p.ask {
            c.ask = a;
        }
        if let Some(r) = p.record {
            c.record = r;
        }
        if let Some(i) = p.idle {
            c.idle = i;
        }
        if let Some(d) = p.direct {
            c.punch = d;
        }
        if let Some(l) = p.lan {
            c.lan = l;
            c.direct &= l;
        }
        if !p.password {
            c.requests = false;
        }
    }
    c
}

/// Keeps this computer reachable by its ID until `keep` says to stop: a line to the relay, a new
/// connection for each viewer, and the agent run as a process of its own for each.
pub fn run(keep: impl Fn() -> Option<Config> + Send + Sync + Copy + 'static) {
    #[cfg(target_os = "linux")]
    crate::print::renew();
    // In a team, its policy over the settings; looked up each minute, with the record sent.
    let keep = move || keep().map(with_policy);
    // While this run lasts (the threads that follow the settings end with it).
    let watching = Arc::new(std::sync::atomic::AtomicBool::new(true));
    // One for the process, however often remote access is turned off and on.
    static TEAM_LOOKS: std::sync::Once = std::sync::Once::new();
    TEAM_LOOKS.call_once(|| {
        thread::spawn(|| {
            loop {
                if crate::team::client::state().joined.is_some() {
                    match crate::team::client::refresh() {
                        // The console ended this computer's sessions.
                        Ok(true) => end_sessions_but(None),
                        Ok(false) => {}
                        Err(e) => eprintln!("team: {e}"),
                    }
                }
                thread::sleep(Duration::from_secs(60));
            }
        });
    });
    // Computers on this network that ask are told this one's ID, while remote access is on and
    // that is allowed (one process answers: another that runs it too finds the port taken, and
    // tries again in a while); turned on again later, it answers again.
    {
        let watching = watching.clone();
        thread::spawn(move || {
            while watching.load(Ordering::Relaxed) {
                crate::lan::answer(|| effective().filter(|c| c.enabled && c.lan && watching.load(Ordering::Relaxed)).map(|c| (c.id, c.relay, c.direct)));
                thread::sleep(Duration::from_secs(2));
            }
        });
    }
    let guard = Arc::new(Guard::default());
    {
        let (guard, watching) = (guard.clone(), watching.clone());
        thread::spawn(move || listen_direct(guard, watching));
    }
    // The other relays it is reachable at, each a line of its own beside the first one's, for
    // as long as this run lasts (turned off and on again quickly, the next run has its own).
    let run = RUNS.fetch_add(1, Ordering::AcqRel) + 1;
    {
        let guard = guard.clone();
        let mine = move || if RUNS.load(Ordering::Acquire) == run { keep() } else { None };
        thread::spawn(move || also_at(mine, guard));
    }
    // Viewers the settings no longer let in go, whichever way they came and whatever the lines
    // to the relays are doing (the first one may be down while others serve).
    {
        let watching = watching.clone();
        thread::spawn(move || {
            // (When a note of the one-time password's use last failed to land: tried again later.)
            let mut tried: Option<std::time::Instant> = None;
            while watching.load(Ordering::Relaxed) {
                if let Some(k) = keep() {
                    end_sessions_but(Some(&k));
                    let retry = tried.is_none_or(|t| t.elapsed() >= Duration::from_secs(10));
                    // (Used by an older copy, which keeps no time: its minute from now, as kept, before any replacing.)
                    if k.one_time_spent && k.one_time_ended == 0 {
                        if retry {
                            tried = Some(std::time::Instant::now());
                            one_time_kept_in_use(&k.one_time);
                        }
                    } else if one_time_due(&k) {
                        one_time_over(&k.one_time);
                    }
                    // (Noted while in use, so a copy that ends without a word leaves its viewer the minute.)
                    let now = crate::sys::now_secs();
                    if one_time_in(&k.one_time) && (now < k.one_time_ended || now - k.one_time_ended >= 30) && retry {
                        tried = Some(std::time::Instant::now());
                        one_time_in_use(&k.one_time);
                    }
                }
                thread::sleep(Duration::from_secs(1));
            }
        });
    }
    serve_relay(keep, &guard, None);
    watching.store(false, Ordering::Relaxed);
    let _ = RUNS.compare_exchange(run, run + 1, Ordering::AcqRel, Ordering::Acquire);
    set_state(State::Off);
    // Off: nobody stays in.
    end_sessions_but(None);
}

/// Whether a new ID may be taken for one a relay says is taken: three an hour, noted as taken.
fn new_id_due() -> bool {
    static TAKEN: Mutex<Vec<std::time::Instant>> = Mutex::new(Vec::new());
    let mut t = TAKEN.lock().unwrap_or_else(|e| e.into_inner());
    t.retain(|at| at.elapsed() < Duration::from_secs(3600));
    let due = t.len() < 3;
    if due {
        t.push(std::time::Instant::now());
    }
    due
}

/// Each `run`'s number: the lines to the other relays a run started end with it.
static RUNS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How each of the other relays' lines is (`Config::relays`), by relay.
static ALSO: Mutex<std::collections::BTreeMap<String, State>> = Mutex::new(std::collections::BTreeMap::new());

/// The other relays and how their lines are, for the window and `remote-access status`.
pub fn also_states() -> Vec<(String, State)> {
    ALSO.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|(r, s)| (r.clone(), s.clone())).collect()
}

/// The relays a viewer reaches this computer through now, the first one's first.
pub fn online_relays() -> Vec<String> {
    let mut out = Vec::new();
    if matches!(*STATE.lock().unwrap_or_else(|e| e.into_inner()), Some(State::Online))
        && let Some(c) = recent()
    {
        out.push(crate::computers::relay_name(&c.relay));
    }
    out.extend(ALSO.lock().unwrap_or_else(|e| e.into_inner()).iter().filter(|(_, s)| matches!(s, State::Online)).map(|(r, _)| r.clone()));
    out
}

/// Starts a line for each other relay the settings name, each ending when it is taken out of them.
fn also_at(keep: impl Fn() -> Option<Config> + Send + Sync + Copy + 'static, guard: Arc<Guard>) {
    let running: Arc<Mutex<std::collections::HashSet<String>>> = Arc::default();
    while let Some(cfg) = keep() {
        let first = crate::computers::relay_name(&cfg.relay);
        for r in cfg.relays.iter().filter(|r| **r != first) {
            if running.lock().unwrap_or_else(|e| e.into_inner()).insert(r.clone()) {
                let (guard, running, r) = (guard.clone(), running.clone(), r.clone());
                thread::spawn(move || {
                    serve_relay(keep, &guard, Some(r.clone()));
                    ALSO.lock().unwrap_or_else(|e| e.into_inner()).remove(&r);
                    running.lock().unwrap_or_else(|e| e.into_inner()).remove(&r);
                });
            }
        }
        thread::sleep(Duration::from_secs(2));
    }
}

/// The line to one relay: the first one's (`also`: None), whose state the window shows and which
/// takes a new ID when another computer has this one there, or another the settings name too.
fn serve_relay(keep: impl Fn() -> Option<Config>, guard: &Arc<Guard>, also: Option<String>) {
    let say = |st: State| match &also {
        None => set_state(st),
        Some(r) => {
            ALSO.lock().unwrap_or_else(|e| e.into_inner()).insert(r.clone(), st);
        }
    };
    // This line's relay as the settings name it now; None once they no longer do.
    let relay_of = |k: &Config| match &also {
        None => Some(k.relay.clone()),
        Some(r) => (k.relays.contains(r) && crate::computers::relay_name(&k.relay) != *r).then(|| r.clone()),
    };
    let mut wait = 2;
    let mut password = None;
    while let Some(mut cfg) = keep() {
        let Some(relay) = relay_of(&cfg) else { break };
        // The other service answers meanwhile; for the person's own the computer is reachable.
        if standby() {
            say(if at_login_screen() { State::Connecting } else { State::Online });
            sleep_while(&keep, 1);
            continue;
        }
        if also.is_none() && password.as_ref().is_some_and(|p| *p != cfg.password) {
            guard.reset();
        }
        password = Some(cfg.password.clone());
        cfg.relay = relay.clone();
        if let Some(r) = &also {
            cfg.relay_key = pin_of(&cfg.relay_keys, r);
        }
        say(State::Connecting);
        let mut s = match sealed_line(&mut cfg, also.is_some()) {
            Ok(s) => s,
            Err(e) => {
                say(State::Failed(e));
                sleep_while(&keep, wait);
                wait = (wait * 2).min(60);
                continue;
            }
        };
        // Another relay holds the ID by a token of its own: what one relay is told never claims
        // the ID at another.
        let token = if also.is_some() { relay_token(&cfg.token, &relay) } else { cfg.token.clone() };
        let answer = writeln!(s, "listen {} {}", cfg.id, token).and_then(|_| line(&mut s));
        let refused = match answer.as_deref() {
            Ok("ok") => None,
            // At another relay the ID is someone else's: this one is not reached there.
            Ok("taken") if also.is_some() => Some(crate::lang::fill(n!("Another computer has this ID at {}."), &[&relay])),
            // Another computer holds the ID the person chose: said, until they choose another.
            Ok("taken") if cfg.own_id => Some(crate::lang::fill(n!("Another computer has the ID {}: choose another, or take a new one."), &[&crate::computers::spaced(&cfg.id)])),
            // Another computer holds that ID: a new one is taken, a few an hour at most (a relay
            // that says so of every ID is not followed for ever).
            Ok("taken") if !new_id_due() => Some(crate::lang::fill(n!("Another computer has the ID {}: choose another, or take a new one."), &[&crate::computers::spaced(&cfg.id)])),
            Ok("taken") => {
                // Another computer holds that ID: take a new one, if it can be kept.
                let id = new_id();
                let mut kept = Err(String::from("no settings"));
                edit(|c| {
                    c.id.clone_from(&id);
                    kept = Ok(());
                    true
                });
                match kept.and_then(|()| stored().ok().flatten().filter(|c| c.id == id).map(|_| ()).ok_or_else(|| String::from("not written"))) {
                    Ok(()) => {
                        sleep_while(&keep, 2);
                        continue;
                    }
                    Err(e) => Some(crate::lang::fill(n!("The ID is taken and a new one could not be kept: {}"), &[&e])),
                }
            }
            Ok(other) => Some(crate::lang::fill(n!("The relay refused: {}"), &[&other])),
            Err(e) => Some(crate::lang::fill(n!("The relay did not answer: {}"), &[&e])),
        };
        if let Some(why) = refused {
            say(State::Failed(why));
            sleep_while(&keep, wait);
            wait = (wait * 2).min(60);
            continue;
        }
        wait = 2;
        say(State::Online);
        // The relay pings every 30 s; nothing for 75 s means the line is gone. Short reads so a
        // change of the settings (off, a new password) takes effect within a second or two.
        let _ = s.set_read_timeout(Some(Duration::from_secs(1)));
        let mut heard = std::time::Instant::now();
        let mut pending = Vec::new();
        let mut seen = std::collections::HashMap::new();
        'line: loop {
            let now = keep();
            // Who is asked, what viewers may do and whether they may go straight apply to the next
            // call, with no new line.
            if let Some(k) = &now {
                // All but what the line itself stands on (a change of those ends it below).
                if k.id == cfg.id && k.password == cfg.password {
                    let (relay, relay_key) = (std::mem::take(&mut cfg.relay), std::mem::take(&mut cfg.relay_key));
                    cfg.clone_from(k);
                    (cfg.relay, cfg.relay_key) = (relay, relay_key);
                }
                // Those the new settings would not let in go now (said once, by the first line).
                if also.is_none() {
                    end_sessions_but(Some(k));
                }
            }
            // At the login screen nobody can let a viewer in on request.
            if at_login_screen() {
                cfg.requests = false;
            }
            if standby() {
                let _ = s.shutdown(std::net::Shutdown::Both);
                // The desktop opened: the login screen's viewers go on to the person's own service
                // (they connect again by themselves); the person's own keep theirs.
                if at_login_screen() && also.is_none() {
                    end_sessions_but(None);
                }
                break;
            }
            if now.as_ref().is_none_or(|k| k.id != cfg.id || k.password != cfg.password || relay_of(k).as_deref() != Some(relay.as_str())) {
                let _ = s.shutdown(std::net::Shutdown::Both);
                // Viewers let in by the settings that changed go too.
                if also.is_none() {
                    end_sessions_but(now.as_ref());
                }
                break;
            }
            let mut b = [0u8; 256];
            match s.read(&mut b) {
                Ok(0) => break,
                Ok(n) => {
                    heard = std::time::Instant::now();
                    pending.extend_from_slice(&b[..n]);
                    if pending.len() > 4096 {
                        break;
                    }
                }
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {
                    if heard.elapsed() > Duration::from_secs(75) {
                        break;
                    }
                    continue;
                }
                Err(_) => break,
            }
            while let Some(at) = pending.iter().position(|c| *c == 10) {
                let l: Vec<u8> = pending.drain(..=at).collect();
                let l = String::from_utf8_lossy(&l).trim().to_string();
                if l == "ping" {
                    if writeln!(s, "pong").is_err() {
                        break 'line;
                    }
                } else if let Some((nonce, ip)) = l.strip_prefix("from ").and_then(|r| r.split_once(' ')) {
                    // Where the relay sees the viewer of the next call from.
                    if seen.len() >= 64 {
                        seen.clear();
                    }
                    if let Ok(ip) = ip.parse::<std::net::IpAddr>() {
                        seen.insert(nonce.to_string(), ip);
                    }
                } else if let Some(nonce) = l.strip_prefix("call ") {
                    let from = seen.remove(nonce);
                    // A flood of calls is not answered past a handful at once, nor at all while
                    // no password is taken from there: turned away at once, so the relay frees
                    // the place it waits in (a relay from before passes the words by).
                    let Some(slot) = guard.take_call(&place(from)) else {
                        if writeln!(s, "no {nonce}").and_then(|_| s.flush()).is_err() {
                            break 'line;
                        }
                        continue;
                    };
                    let (cfg, nonce, guard) = (cfg.clone(), nonce.to_string(), guard.clone());
                    thread::spawn(move || {
                        let _slot = slot;
                        answer_call(&cfg, &nonce, &guard, from);
                    });
                }
            }
        }
        say(State::Connecting);
        sleep_while(&keep, 1);
    }
}

/// The token that holds the ID at another relay than the first: made from the ID's own token and
/// that relay's name, so no relay learns one another takes.
fn relay_token(token: &str, relay: &str) -> String {
    use hmac::Mac;
    let mut m = <hmac::Hmac<sha2::Sha256> as Mac>::new_from_slice(token.as_bytes()).expect("any key length");
    m.update(b"sshremote relay token ");
    m.update(crate::computers::relay_name(relay).as_bytes());
    crate::sys::hex(&m.finalize().into_bytes()[..20])
}

/// The key `keys` (`RELAY HEX`, comma separated) pins for `relay`, as `relay_key` holds one.
fn pin_of(keys: &str, relay: &str) -> String {
    keys.split(',').map(str::trim).find(|p| p.split_once(' ').is_some_and(|(r, _)| r == relay)).unwrap_or("").to_string()
}

/// `keys` with `relay`'s key set to `hex`.
fn with_pin(keys: &str, relay: &str, hex: &str) -> String {
    let mut out: Vec<String> = keys.split(',').map(str::trim).filter(|p| !p.is_empty() && p.split_once(' ').is_none_or(|(r, _)| r != relay)).map(String::from).collect();
    out.push(format!("{relay} {hex}"));
    out.join(",")
}

/// The relay's lasting key this computer knows it by: the public relay's, or one of its own's as
/// first seen.
fn known_key(cfg: &Config) -> Option<[u8; 32]> {
    let relay = crate::computers::relay_name(&cfg.relay);
    if relay.eq_ignore_ascii_case(crate::computers::RELAY) {
        return crate::relaylink::key_from_hex(crate::relaylink::PUBLIC_RELAY_KEY);
    }
    let (r, k) = cfg.relay_key.split_once(' ')?;
    (r == relay).then(|| crate::relaylink::key_from_hex(k)).flatten()
}

/// The line to the relay, sealed: with the key it is known by, or (a relay of one's own seen
/// for the first time) the key it shows, kept. A relay before 1.3 gets the plain line, unless
/// it was known sealed: then someone in between is refusing the seal, and nothing is said.
fn sealed_line(cfg: &mut Config, also: bool) -> Result<crate::relaylink::Link, String> {
    use crate::relaylink::{Link, Outcome};
    let reach = |relay: &str| -> Result<TcpStream, String> {
        let s = dial(relay).map_err(|e| crate::lang::fill(n!("Could not reach {}"), &[&e]))?;
        let _ = s.set_read_timeout(Some(Duration::from_secs(15)));
        Ok(s)
    };
    let known = known_key(cfg);
    match Link::seal(reach(&cfg.relay)?, known) {
        Ok(Outcome::Sealed(link, lasting)) => {
            if known.is_none() {
                let relay = crate::computers::relay_name(&cfg.relay);
                cfg.relay_key = format!("{relay} {}", hex(&lasting));
                // Into the settings as kept, that field alone: the lines of other relays pin
                // theirs at the same moment (this configuration names this line's relay first).
                edit(|c| {
                    if also {
                        c.relay_keys = with_pin(&c.relay_keys, &relay, &hex(&lasting));
                    } else if crate::computers::relay_name(&c.relay) == relay {
                        c.relay_key.clone_from(&cfg.relay_key);
                    }
                    true
                });
            }
            Ok(link)
        }
        Ok(Outcome::Older) if known.is_none() => Ok(Link::plain(reach(&cfg.relay)?)),
        Ok(Outcome::Older) => Err(n!("The relay did not seal the line as it always has: someone between may be in the way").into()),
        Err(e) => Err(crate::lang::fill(n!("The relay could not be trusted: {}"), &[&e])),
    }
}

fn sleep_while(keep: &impl Fn() -> Option<Config>, secs: u64) {
    for _ in 0..secs * 4 {
        if keep().is_none() {
            return;
        }
        thread::sleep(Duration::from_millis(250));
    }
}

/// Viewers on this network straight in, while remote access and that are on: the same password
/// check, turn and limits as through the relay.
fn listen_direct(guard: Arc<Guard>, running: Arc<std::sync::atomic::AtomicBool>) {
    // On while the settings say so and this process answers for the computer (the other of two
    // services may, see `standby`); the port given up meanwhile, so that one can take it.
    let on = || {
        effective().filter(|c| c.enabled && c.direct && !standby()).map(|mut c| {
            // At the login screen nobody can let a viewer in on request.
            if at_login_screen() {
                c.requests = false;
            }
            c
        })
    };
    while running.load(Ordering::Relaxed) {
        if on().is_none() {
            thread::sleep(Duration::from_secs(1));
            continue;
        }
        // Another process running remote access holds it now: tried again in a while.
        let Ok(l) = std::net::TcpListener::bind((std::net::Ipv4Addr::UNSPECIFIED, crate::net::DIRECT_PORT)) else {
            thread::sleep(Duration::from_secs(5));
            continue;
        };
        let _ = l.set_nonblocking(true);
        while running.load(Ordering::Relaxed)
            && let Some(cfg) = on()
        {
            accept_direct(&l, &cfg, &guard);
        }
    }
}

/// One viewer straight in, if one waits; a short sleep otherwise.
fn accept_direct(l: &std::net::TcpListener, cfg: &Config, guard: &Arc<Guard>) {
    let Ok((mut s, _)) = l.accept() else {
        thread::sleep(Duration::from_millis(200));
        return;
    };
    let _ = s.set_nonblocking(false);
    let Some(slot) = guard.take_call(&place(s.peer_addr().ok().map(|a| a.ip()))) else { return };
    let (guard, cfg) = (guard.clone(), cfg.clone());
    thread::spawn(move || {
        let _slot = slot;
        if crate::net::accept_direct(&mut s, &cfg.id) {
            let from = s.peer_addr().ok().map(|a| a.ip());
            serve_call(s, &cfg, &guard, false, from);
        }
    });
}

/// One viewer: a connection of its own through the relay at once (the relay waits only so
/// long), then the password checked in turn, then the agent.
fn answer_call(cfg: &Config, nonce: &str, guard: &Guard, from: Option<std::net::IpAddr>) {
    // The other service answers now (the screen just locked, or the desktop just opened): the
    // viewer tries again in a moment and reaches it.
    if standby() {
        return;
    }
    let Ok(mut s) = dial(&cfg.relay) else { return };
    let _ = s.set_read_timeout(Some(Duration::from_secs(15)));
    if writeln!(s, "accept {} {nonce}", cfg.id).is_err() || !line(&mut s).is_ok_and(|l| l == "ok") {
        return;
    }
    serve_call(s, cfg, guard, true, from);
}

/// A viewer's connection, by the relay or straight: the password checked in turn, then the agent.
/// Through the relay, it may move to a straight path through the routers. `from`: where the
/// viewer is, as far as is known.
fn serve_call(mut s: TcpStream, cfg: &Config, guard: &Guard, relayed: bool, from: Option<std::net::IpAddr>) {
    let from_text = from.map(|a| a.to_canonical().to_string());
    if !comes_from(&cfg.from, from) {
        note_visit(serde_json::json!({ "refused": n!("its address is not on the list"), "at": crate::sys::now_secs(), "from": from_text }));
        crate::net::turn_away_address(&mut s);
        return;
    }
    // The exchange runs at the viewer's pace with nobody waiting on it; only checking its proof
    // of the password takes the turn, after the delay wrong ones have earned.
    let _ = s.set_read_timeout(Some(Duration::from_secs(20)));
    // The first check is of the password, the next of the two-step code.
    let checks = std::cell::Cell::new(0);
    let at = place(from);
    let judge = |check: &mut dyn FnMut() -> bool| -> io::Result<bool> {
        let what = if checks.replace(checks.get() + 1) == 0 { n!("a wrong password") } else { n!("a wrong two-step code") };
        if guard.locked(&at) {
            return Err(io::Error::other("no passwords taken now"));
        }
        // A place let in lately waits only for its own wrong ones, never behind others' guesses.
        let _turn = if guard.known(&at) {
            None
        } else {
            if guard.waiting.fetch_add(1, Ordering::AcqRel) >= 2 {
                guard.waiting.fetch_sub(1, Ordering::AcqRel);
                return Err(io::Error::other("busy"));
            }
            let turn = guard.turn.lock().unwrap_or_else(|e| e.into_inner());
            guard.waiting.fetch_sub(1, Ordering::AcqRel);
            Some(turn)
        };
        thread::sleep(guard.delay(&at));
        let right = check();
        // Let in only once the whole sign-in is through (the code too, after the password), so
        // a right password never wipes out the count of wrong codes.
        if !right {
            guard.failed(&at);
            note_visit(serde_json::json!({ "refused": what, "at": crate::sys::now_secs(), "from": from_text }));
            crate::team::client::report(serde_json::json!({ "time": crate::sys::now_secs(), "kind": "refused", "words": what, "from": from.map(|a| a.to_string()) }));
        }
        Ok(right)
    };
    // The two-step code, or the token of a device trusted to come in without it.
    let by_device = std::cell::RefCell::new(None::<Device>);
    let two_step = |code: &str, binding: &[u8; 32]| match crate::net::trust_token(code) {
        Some(given) => {
            let d = cfg.device(given, binding);
            let ok = d.is_some();
            *by_device.borrow_mut() = d;
            ok
        }
        None => crate::totp::check(&cfg.totp, code),
    };
    let totp = (!cfg.totp.is_empty()).then_some(&two_step as crate::net::TwoStep);
    // Through a proxy everything goes its way: no straight path around it.
    let punch = (relayed && cfg.punch && crate::proxy::none()).then(|| crate::net::Punch { viewer: false, relay: cfg.relay.clone(), id: String::new(), udp: true });
    // A team's policy may let in its people alone (their tickets), no password at all.
    let policy = crate::team::client::policy();
    let passwords = policy.as_ref().is_none_or(|p| p.password);
    let lasting = cfg.passwords.lasting().then_some(cfg.password.as_str()).filter(|_| passwords);
    let one_time = cfg.passwords.one_time().then_some(cfg.one_time.as_str()).filter(|p| !p.is_empty() && passwords && one_time_open(cfg));
    // A request without a password: one at a time, and a breath after the last, so nobody can
    // fill the screen with them.
    let took = std::cell::Cell::new(None);
    let take_request = || {
        let quiet = REQUEST_ENDED.lock().unwrap_or_else(|e| e.into_inner()).is_none_or(|t| t.elapsed() > REQUEST_BREATH);
        let mut slot = REQUEST_IN.lock().unwrap_or_else(|e| e.into_inner());
        let ok = quiet && slot.is_none_or(|t| t.elapsed() > REQUEST_HOLD);
        if ok {
            let now = std::time::Instant::now();
            *slot = Some(now);
            took.set(Some(now));
        }
        ok
    };
    let requests: Option<&dyn Fn() -> bool> = (cfg.requests && passwords).then_some(&take_request as &dyn Fn() -> bool);
    let team_check = |ticket: &str| crate::team::client::check_ticket(ticket, &cfg.id);
    let team = policy.is_some().then_some(&team_check as crate::net::TeamCheck);
    // Only some IDs, each from the device it first came from.
    let who = std::cell::RefCell::new(None::<(String, String)>);
    let check_id = |id: &str, key: &[u8; 32]| {
        let key = crate::sys::hex(key);
        let known = stored().ok().flatten().and_then(|c| id_key(&c, id)).or_else(|| id_key(cfg, id));
        let verdict = if !id_listed(&cfg.ids, id) {
            Err(crate::net::IdRefused::NotListed)
        } else if known.as_ref().is_some_and(|k| *k != key) {
            Err(crate::net::IdRefused::OtherDevice)
        } else {
            // Kept as this ID's device once it proved the password; one that only asks (the
            // person at the screen has not let it in yet, and may not) is taken on its word.
            if known.is_none() && took.get().is_none() {
                pin_device(id, &key);
            }
            *who.borrow_mut() = Some((id.to_string(), key.clone()));
            Ok(())
        };
        if let Err(why) = verdict {
            let spaced = crate::computers::spaced(id);
            let what = crate::lang::fill(if why == crate::net::IdRefused::OtherDevice { n!("ID {} from another device than before") } else { n!("ID {}, not on the list") }, &[&spaced]);
            note_visit(serde_json::json!({ "refused": what, "at": crate::sys::now_secs(), "from": from_text }));
        }
        verdict
    };
    let ids = (!cfg.ids.trim().is_empty()).then_some(&check_id as crate::net::Ids);
    let Ok((r, mut w, came)) = crate::net::handshake_agent_passwords(s, lasting, one_time, requests, totp, &judge, punch, ids, team) else {
        // Taken, then lost before the end of the exchange (or stopped short of showing its
        // part): the next request may come, after the same breath.
        request_done(took.get());
        return;
    };
    if !matches!(came, crate::net::Came::Request(_)) {
        guard.passed(&at);
    }
    let once = came == crate::net::Came::OneTime;
    // (Counted out however the session ends, a panic too: else the password would stay open.)
    struct OneTime(Option<String>);
    impl Drop for OneTime {
        fn drop(&mut self) {
            if let Some(used) = self.0.take() {
                one_time_used(&used);
            }
        }
    }
    let _one_time = OneTime(once.then(|| {
        one_time_count(&cfg.one_time, 1);
        one_time_spent(&cfg.one_time);
        cfg.one_time.clone()
    }));
    // Someone who asked is always let in by a click, which the code backs.
    let code = if let crate::net::Came::Request(c) = &came { Some(c.replace(' ', "")) } else { None };
    struct Request(Option<std::time::Instant>);
    impl Drop for Request {
        fn drop(&mut self) {
            request_done(self.0);
        }
    }
    let _request = Request(took.get());
    let grant = match &came {
        // A team ticket says what this person may do here, within the team's policy.
        crate::net::Came::Team(t) => {
            let cap = policy.as_ref().map_or(crate::grant::ALL, |p| p.rights);
            (t.rights & cap & crate::grant::ALL) | if t.ask || cfg.ask { crate::grant::ASK } else { 0 }
        }
        _ if code.is_some() => cfg.grant() | crate::grant::ASK,
        _ => cfg.grant(),
    };
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let by_device = by_device.into_inner();
    // 0: no two-step code asked, 1: a trusted device instead of it, 2: with it. Only a password
    // is followed by the code (a request and a team ticket never are).
    let by_password = matches!(came, crate::net::Came::Lasting | crate::net::Came::OneTime);
    let step = match &by_device {
        _ if cfg.totp.is_empty() || !by_password => 0,
        Some(d) => {
            trusted_came(d);
            1
        }
        None => 2,
    };
    // One who gave the code may ask to be trusted for next time: the agent has a token to give,
    // bound (a device of this version only ever gives a proof of it for each exchange).
    let token = (!cfg.totp.is_empty() && by_device.is_none() && by_password).then(|| format!("{}{}", crate::net::BOUND_TOKEN, crate::sys::hex(&crate::sys::random(32))));
    let trust_offer = token.map(|t| (t, from_text.clone().unwrap_or_default()));
    let by_device = by_device.filter(|_| !cfg.totp.is_empty());
    let (at, ender) = (crate::sys::now_secs(), w.ender());
    let who = who.into_inner();
    let how = came_how(&came, step, who.as_ref().map(|(id, _)| crate::computers::spaced(id)));
    note_visit(serde_json::json!({ "in": n, "at": at, "from": from_text, "how": how, "path": if relayed { n!("through the relay") } else { n!("on this network") } }));
    let (team_how, team_user) = match &came {
        crate::net::Came::Team(t) => ("team", Some(t.user.clone())),
        crate::net::Came::OneTime => ("one-time", None),
        crate::net::Came::Request(_) => ("request", None),
        crate::net::Came::Lasting => ("password", None),
    };
    crate::team::client::report(serde_json::json!({ "time": at, "kind": "in", "session": n, "how": team_how, "user": team_user, "from": from.map(|a| a.to_string()), "rights": grant & crate::grant::ALL }));
    SESSIONS.lock().unwrap_or_else(|e| e.into_inner()).push((n, Welcome::new(cfg, &came, from, by_device, who), w.ender()));
    SINCE.lock().unwrap_or_else(|e| e.into_inner()).push((n, at));
    VIEWERS.fetch_add(1, Ordering::Relaxed);
    // Files moved or changed in the session go to the team's audit log too, as who did it.
    let team_base = serde_json::json!({ "kind": "file", "session": n, "how": team_how, "user": team_user, "from": from.map(|a| a.to_string()) });
    let asking = Asking { code: code.as_deref(), how: &how, from: from_text.as_deref().unwrap_or("") };
    if at_login_screen() && grant & crate::grant::ASK != 0 {
        // Nobody at a login screen can let a viewer in, so one who is to be let in waits for the
        // person's own desktop.
        let (k, p) = crate::proto::ToClient::Error(n!("Nobody is signed in there to let you in: try again once someone is.").into()).encode();
        let _ = crate::proto::write_msg(&mut w, k, &p).and_then(|()| w.flush());
    } else {
        let _ = serve_viewer(n, r, w, grant, asking, cfg, trust_offer, team_base);
    }
    VIEWERS.fetch_sub(1, Ordering::Relaxed);
    let path = match ender.straight() {
        Some(a) => crate::lang::fill(n!("straight from {}"), &[&a.ip()]),
        None if relayed => n!("through the relay").into(),
        None => n!("on this network").into(),
    };
    note_visit(serde_json::json!({ "out": n, "at": at, "secs": crate::sys::now_secs().saturating_sub(at), "path": path }));
    crate::team::client::report(serde_json::json!({ "time": crate::sys::now_secs(), "kind": "out", "session": n, "how": team_how, "user": team_user, "from": from.map(|a| a.to_string()), "secs": crate::sys::now_secs().saturating_sub(at) }));
    SESSIONS.lock().unwrap_or_else(|e| e.into_inner()).retain(|(k, _, _)| *k != n);
    SINCE.lock().unwrap_or_else(|e| e.into_inner()).retain(|(k, _)| *k != n);
}

/// How a viewer came in, for the record: whole phrases, so the window can show each in the
/// reader's language. `step` as in `serve_call`; `id` when only some IDs may come in.
fn came_how(came: &crate::net::Came, step: u8, id: Option<String>) -> String {
    use crate::net::Came;
    let phrase = match (came, step, id.is_some()) {
        (Came::Lasting, 0, false) => n!("with the lasting password"),
        (Came::Lasting, 0, true) => n!("with the lasting password, as ID {}"),
        (Came::Lasting, 1, false) => n!("with the lasting password, from a trusted device"),
        (Came::Lasting, 1, true) => n!("with the lasting password, from a trusted device, as ID {}"),
        (Came::Lasting, _, false) => n!("with the lasting password and the two-step code"),
        (Came::Lasting, _, true) => n!("with the lasting password and the two-step code, as ID {}"),
        (Came::OneTime, 0, false) => n!("with a one-time password"),
        (Came::OneTime, 0, true) => n!("with a one-time password, as ID {}"),
        (Came::OneTime, 1, false) => n!("with a one-time password, from a trusted device"),
        (Came::OneTime, 1, true) => n!("with a one-time password, from a trusted device, as ID {}"),
        (Came::OneTime, _, false) => n!("with a one-time password and the two-step code"),
        (Came::OneTime, _, true) => n!("with a one-time password and the two-step code, as ID {}"),
        (Came::Request(_), 0, false) => n!("by asking, at the screen"),
        (Came::Request(_), 0, true) => n!("by asking, at the screen, as ID {}"),
        (Came::Request(_), 1, false) => n!("by asking, at the screen, from a trusted device"),
        (Came::Request(_), 1, true) => n!("by asking, at the screen, from a trusted device, as ID {}"),
        (Came::Request(_), _, false) => n!("by asking, at the screen and the two-step code"),
        (Came::Request(_), _, true) => n!("by asking, at the screen and the two-step code, as ID {}"),
        (Came::Team(t), ..) => return crate::lang::fill(n!("with a team ticket, as {}"), &[&if t.display.is_empty() { t.user.clone() } else { format!("{} ({})", t.display, t.user) }]),
    };
    crate::lang::fill(phrase, &[&id.unwrap_or_default()])
}

/// When the request without a password being answered was taken (it holds the turn while the
/// person at the screen decides, at most `REQUEST_HOLD`); when the last one ended, and how long
/// after it the next is taken.
static REQUEST_IN: Mutex<Option<std::time::Instant>> = Mutex::new(None);
static REQUEST_ENDED: Mutex<Option<std::time::Instant>> = Mutex::new(None);
const REQUEST_BREATH: Duration = Duration::from_secs(5);
/// Longer than a request can take until it is answered: the exchange (10 s), the helper that asks
/// starting on Windows (20 s) and the question on the screen (60 s).
const REQUEST_HOLD: Duration = Duration::from_secs(100);

/// The request taken at `taken` is over: its turn is free (unless another has it by now).
fn request_done(taken: Option<std::time::Instant>) {
    let Some(taken) = taken else { return };
    let mut slot = REQUEST_IN.lock().unwrap_or_else(|e| e.into_inner());
    if slot.is_some_and(|t| t == taken) {
        *slot = None;
        *REQUEST_ENDED.lock().unwrap_or_else(|e| e.into_inner()) = Some(std::time::Instant::now());
    }
}

/// Sessions in now by one-time password, each password with how many.
static ONE_TIME_IN: Mutex<Vec<(String, usize)>> = Mutex::new(Vec::new());

/// One more session in (`by`), or one fewer, by the one-time password `p`.
fn one_time_count(p: &str, by: isize) {
    let mut v = ONE_TIME_IN.lock().unwrap_or_else(|e| e.into_inner());
    match v.iter_mut().find(|(q, _)| q == p) {
        Some((_, n)) => *n = n.saturating_add_signed(by),
        None if by > 0 => v.push((p.to_string(), by as usize)),
        None => {}
    }
    v.retain(|(_, n)| *n > 0);
    // (As older copies look for it: "one-time-in-PID" in the person's folder, by their own copy only.)
    if !crate::hosts::serving_person()
        && let Some(f) = crate::hosts::person_dir().map(|d| d.join(format!("one-time-in-{}", std::process::id())))
    {
        if v.is_empty() {
            let _ = std::fs::remove_file(&f);
        } else if !f.exists() {
            let _ = crate::sys::write_whole(&f, b"", false, false);
        }
    }
}

/// Whether a session is in here by the one-time password `p`.
fn one_time_in(p: &str) -> bool {
    ONE_TIME_IN.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|(q, _)| q == p)
}
/// How long a one-time password still works after the connection with it ended: a viewer whose
/// network dropped comes back in with it.
const ONE_TIME_GRACE: Duration = Duration::from_secs(60);

/// One-time passwords used here, and when last in: what is kept stays closed should the
/// settings not take it (root's notes not written).
static SPENT_HERE: Mutex<Vec<(String, u64)>> = Mutex::new(Vec::new());

fn spent_here(used: &str) {
    let now = crate::sys::now_secs();
    let mut s = SPENT_HERE.lock().unwrap_or_else(|e| e.into_inner());
    s.retain(|(p, _)| p != used);
    s.push((used.to_string(), now));
    let n = s.len();
    s.drain(..n.saturating_sub(16));
    // Root at the login screen also tells the person's copy, apart from its notes on their settings
    // (which a saving of theirs can outrun): the used password's checksum and when.
    #[cfg(all(unix, not(test)))]
    if crate::hosts::serving_person()
        && let Some(f) = crate::hosts::config_dir().map(|d| d.join(USED_FILE))
    {
        let _ = write_for_person(&f, format!("{} {now}\n", used_mark(used)).as_bytes());
    }
}

/// Where root says which one-time password was used at the login screen, and when.
const USED_FILE: &str = "one-time-used";

/// A checksum standing for one-time password `p`.
fn used_mark(p: &str) -> String {
    use sha2::Digest;
    crate::sys::hex(&sha2::Sha256::digest(format!("sshremote one-time {p}"))[..12])
}

/// When root last had a session in by the one-time password `p` at the login screen, if it did.
fn used_at_login_screen(p: &str) -> Option<u64> {
    let dir = if crate::hosts::serving_person() { crate::hosts::config_dir() } else { crate::hosts::login_dir() }?;
    use std::io::Read;
    let mut text = String::new();
    crate::sys::open_own(&dir.join(USED_FILE), false).ok()?.take(256).read_to_string(&mut text).ok()?;
    let (mark, at) = text.trim().split_once(' ')?;
    (mark == used_mark(p)).then(|| at.parse().ok()).flatten()
}

/// Whether the one-time password was used, and when its session was last in: as kept, or as known here.
fn one_time_state(c: &Config) -> (bool, u64) {
    let here = SPENT_HERE.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|(p, _)| *p == c.one_time).map(|(_, at)| *at);
    let here = match (here, used_at_login_screen(&c.one_time)) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    };
    match here {
        Some(at) => (true, if c.one_time_spent { c.one_time_ended.max(at) } else { at }),
        None => (c.one_time_spent, c.one_time_ended),
    }
}

/// Whether the one-time password still lets one in: unused, in use, or a minute after its session was last in at either copy.
fn one_time_open(c: &Config) -> bool {
    // (A clock set back a little: still in use; set back far: closed.)
    let ((spent, ended), now, grace) = (one_time_state(c), crate::sys::now_secs(), ONE_TIME_GRACE.as_secs());
    !spent || one_time_in(&c.one_time) || now.abs_diff(ended) < grace
}

/// A session with the one-time password `used` ended: noted, with when (`one_time_ended`).
fn one_time_used(used: &str) {
    one_time_count(used, -1);
    spent_here(used);
    edit(|c| {
        let new = c.one_time == used;
        if new {
            (c.one_time_spent, c.one_time_ended) = (true, crate::sys::now_secs());
        }
        new
    });
}

/// Notes in the settings that the one-time password `used` was used, and is in use now (also
/// when it was used before: a viewer back within its minute).
fn one_time_spent(used: &str) {
    spent_here(used);
    edit(|c| {
        let same = c.one_time == used;
        if same {
            (c.one_time_spent, c.one_time_ended) = (true, crate::sys::now_secs());
        }
        same
    });
}

/// Notes that the one-time password `used` is still in use here (`one_time_ended`).
fn one_time_in_use(used: &str) {
    spent_here(used);
    one_time_kept_in_use(used);
}

/// The same, in the settings only.
fn one_time_kept_in_use(used: &str) {
    edit(|c| {
        let same = c.one_time == used;
        if same {
            c.one_time_ended = crate::sys::now_secs();
        }
        same
    });
}

/// Whether a used one-time password is due to be replaced here (never by root: the person's copy makes it).
fn one_time_due(c: &Config) -> bool {
    let (spent, ended) = one_time_state(c);
    // (No time kept yet, by an older copy: given its minute first.)
    spent && ended != 0 && !one_time_open(c) && !crate::hosts::serving_person() && !older_copy_in()
}

/// Whether an older copy (which marks its one-time sessions "one-time-in-PID" in the person's
/// folder) has one in now.
fn older_copy_in() -> bool {
    let Some(dir) = crate::hosts::person_dir() else { return false };
    std::fs::read_dir(dir).into_iter().flatten().flatten().any(|e| {
        let pid = e.file_name().to_str().and_then(|n| n.strip_prefix("one-time-in-")).and_then(|p| p.parse::<u32>().ok());
        // (From before the computer started: left by one that ended without a word, its number another's since.)
        let fresh = e.metadata().ok().and_then(|m| m.modified().ok()).is_some_and(|t| crate::sys::booted().is_none_or(|b| t >= b));
        let alive = fresh && pid.is_some_and(|p| p != std::process::id() && crate::sys::alive(p));
        // (One whose process is gone is taken away, by the person's own copy only, never its own.)
        if pid.is_some_and(|p| p != std::process::id()) && !alive && !crate::hosts::serving_person() {
            let _ = std::fs::remove_file(e.path());
        }
        alive
    })
}


/// A new one-time password in place of `used`, if still due as kept now.
fn one_time_over(used: &str) {
    edit(|c| {
        let new = c.one_time == used && one_time_due(c);
        if new {
            (c.one_time, c.one_time_spent, c.one_time_ended) = (crate::net::new_one_time(), false, 0);
        }
        new
    });
}

/// The agent as a process of its own, its input and output the sealed stream.
/// `code`: someone who asked without a password, and the code to show the person at the screen.
/// Where the viewer's stream stands: within a message's head or its payload (messages are a kind,
/// a length and that many bytes), to tell the person's doing from the app's own messages and to
/// put a message of this side's in between two.
#[derive(Default)]
struct Frames {
    head: [u8; 5],
    have: usize,
    left: usize,
    /// The viewer asked to be trusted (`ToAgent::TrustMe`).
    trust_me: bool,
    /// The message being kept whole (`NOTED`), as far as it came.
    body: Option<Vec<u8>>,
    /// Uploads, downloads and changes to files the viewer asked for, for the record (None: one
    /// that did not read).
    files: Vec<Option<crate::proto::ToAgent>>,
}

/// A viewer asked for administrator rights for remote access run in the app (Windows): the
/// window asks its person (`take_elevation_ask`).
#[cfg(windows)]
static ELEVATION_ASKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether a viewer asked for administrator rights since the last look.
#[cfg(windows)]
pub fn take_elevation_ask() -> bool {
    ELEVATION_ASKED.swap(false, Ordering::AcqRel)
}

/// What of a viewer's messages goes to a team's audit log: uploads (13, 24, and 52 going on
/// with one), downloads (17, 26, and 53) and folders made, names changed and files deleted (25).
const NOTED: [u8; 7] = [13, 17, 24, 25, 26, 52, 53];
/// What of such a message is kept to read: names and paths come first, and are short.
const NOTED_MOST: usize = 64 * 1024;

/// A file event in English words, which the console and the app translate where they show it.
fn file_words(m: &Option<crate::proto::ToAgent>) -> Option<String> {
    use crate::proto::{FileOp, ToAgent};
    let fill = crate::lang::fill;
    let into = |dir: &str, name: &str| if dir.is_empty() { format!("Downloads/{name}") } else { format!("{}/{name}", dir.trim_end_matches(['/', '\\'])) };
    let Some(m) = m else { return Some(n!("Did something with files that the record could not read").into()) };
    Some(match m {
        ToAgent::FileStart { size, dir, name, .. } => fill(n!("Uploaded {} ({})"), &[&into(dir, name), &crate::sys::human(*size)]),
        // Going on after a broken connection: its own line too, whatever it says it has already.
        ToAgent::FileResume { size, dir, name, .. } => fill(n!("Uploaded {} ({})"), &[&into(dir, name), &crate::sys::human(*size)]),
        ToAgent::Fetch { path, .. } | ToAgent::FetchFrom { path, .. } => fill(n!("Downloaded {}"), &[path]),
        ToAgent::FileOp { op: FileOp::Mkdir, path, .. } => fill(n!("Made the folder {}"), &[path]),
        ToAgent::FileOp { op: FileOp::Rename, path, arg } => fill(n!("Renamed {} to {}"), &[path, arg]),
        ToAgent::FileOp { op: FileOp::Delete, path, .. } => fill(n!("Deleted {}"), &[path]),
        _ => return None,
    })
}

/// What a viewer sends by itself: settings, acknowledgements, pings, pausing, refreshing,
/// accessibility state, density, transfers it resumes after a broken connection, asking to be
/// trusted, and its version.
const AUTOMATIC: [u8; 13] = [1, 2, 7, 8, 18, 22, 36, 46, 51, 52, 53, 54, 70];

impl Frames {
    /// Follows `b`; true when a message it begins is the person's doing.
    fn feed(&mut self, mut b: &[u8]) -> bool {
        let mut person = false;
        while !b.is_empty() {
            if self.left > 0 {
                let n = self.left.min(b.len());
                if let Some(body) = self.body.as_mut() {
                    let room = NOTED_MOST.saturating_sub(body.len()).min(n);
                    body.extend_from_slice(&b[..room]);
                }
                (self.left, b) = (self.left - n, &b[n..]);
                if self.left == 0 {
                    self.noted();
                }
                continue;
            }
            let n = (5 - self.have).min(b.len());
            self.head[self.have..self.have + n].copy_from_slice(&b[..n]);
            (self.have, b) = (self.have + n, &b[n..]);
            if self.have == 5 {
                self.have = 0;
                self.left = u32::from_le_bytes([self.head[1], self.head[2], self.head[3], self.head[4]]) as usize;
                person |= !AUTOMATIC.contains(&self.head[0]);
                // (Only one that proves its token, as the agent hands it out to: `ToAgent::TrustMe`.)
                self.trust_me |= self.head[0] == crate::proto::KIND_TRUST_ME && self.left > 0;
                #[cfg(windows)]
                if self.head[0] == crate::proto::KIND_ASK_ELEVATION {
                    ELEVATION_ASKED.store(true, Ordering::Release);
                }
                self.body = NOTED.contains(&self.head[0]).then(Vec::new);
                if self.left == 0 {
                    self.noted();
                }
            }
        }
        person
    }

    fn noted(&mut self) {
        if let Some(body) = self.body.take() {
            self.files.push(crate::proto::ToAgent::decode(self.head[0], &body).ok());
        }
    }

    fn between(&self) -> bool {
        self.have == 0 && self.left == 0
    }
}

/// `trust`: a token for the agent to give the viewer if it asks to be trusted, and where it is;
/// `audit`: the team's record of this session, for its file events.
/// What the person at the screen is told of a viewer who asks to come in: the two-step code both
/// screens show (a request), how they came (a team's person by name, an ID proven), from where.
struct Asking<'a> {
    code: Option<&'a str>,
    how: &'a str,
    from: &'a str,
}

#[allow(clippy::too_many_arguments)]
fn serve_viewer(
    viewer: u64,
    mut r: crate::net::SealedReader,
    mut w: crate::net::SealedWriter,
    grant: u8,
    asking: Asking,
    cfg: &Config,
    mut trust: Option<(String, String)>,
    audit: serde_json::Value,
) -> Result<(), String> {
    let (cameras, idle) = (cfg.cameras, cfg.idle);
    // The session's own pings come every second; two minutes of nothing means it is gone.
    let ender = w.ender();
    ender.set_idle_limit(Duration::from_secs(120));
    let exe = crate::sys::exe().map_err(|e| e.to_string())?;
    let mut cmd = Command::new(exe);
    // Root's at the login screen: the screen as the display hardware shows it, and nothing but
    // keyboard and mouse (no terminal, files or clipboard as root).
    let (capture, grant) = if at_login_screen() { ("kms", grant & crate::grant::CONTROL) } else { ("auto", grant) };
    cmd.args(["--agent", "--capture", capture, "--by-id", "--grant", &grant.to_string()]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    if let Some(c) = asking.code {
        cmd.args(["--code", c]);
    }
    cmd.args(["--who-how", asking.how, "--who-from", asking.from]);
    cmd.args(["--clip-way", &cfg.clip_way.to_string(), "--files-way", &cfg.files_way.to_string()]);
    if cfg.plain_wallpaper {
        cmd.arg("--plain-wallpaper");
    }
    // A viewer that said at the door that it only forwards: no screen is opened for it.
    if w.ports_only() {
        cmd.arg("--ports-only");
    }
    // A team's policy caps what the person at the screen may give, too.
    if let Some(p) = crate::team::client::policy() {
        cmd.args(["--cap", &(p.rights & crate::grant::ALL).to_string()]);
    }
    // Told to a viewer only with more than one: it came through one of them.
    let relays = online_relays();
    if relays.len() > 1 {
        cmd.args(["--relays", &relays.join(",")]);
    }
    if cameras {
        cmd.arg("--cameras");
    }
    crate::sys::quiet(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    crate::sys::tie(&child);
    let mut stdin = child.stdin.take().ok_or("no stdin")?;
    let mut stdout = child.stdout.take().ok_or("no stdout")?;
    // Before anything of the viewer's, always (so the viewer's own can never be taken for it):
    // the token the agent may hand out, if any.
    let (k, p) = crate::proto::ToAgent::TrustToken(trust.as_ref().map(|t| t.0.clone()).unwrap_or_default()).encode();
    crate::proto::write_msg(&mut stdin, k, &p).map_err(|e| e.to_string())?;

    // The viewer's stream as it goes in, followed message by message; the last time the person
    // did something there.
    let input = Arc::new(Mutex::new((stdin, Frames::default(), std::time::Instant::now())));
    {
        // The session is ended with words for its viewer when it was left idle longer than the
        // computer is set to, or when the person here chose to end it.
        let input = Arc::downgrade(&input);
        let limit = Duration::from_secs(idle as u64 * 60);
        thread::spawn(move || {
            while let Some(input) = input.upgrade() {
                {
                    let mut i = input.lock().unwrap_or_else(|e| e.into_inner());
                    let ended = state::ENDING.lock().unwrap_or_else(|e| e.into_inner()).contains(&viewer);
                    // Said between two of the viewer's messages, never inside one.
                    if (ended || idle > 0 && i.2.elapsed() > limit) && i.1.between() {
                        let why = if ended { crate::chat::ENDED.to_string() } else { format!("{} {idle} minutes without input from you, as the computer is set to.", crate::chat::IDLE_ENDED) };
                        let (k, p) = crate::proto::ToAgent::End(why).encode();
                        let _ = crate::proto::write_msg(&mut i.0, k, &p).and_then(|_| i.0.flush());
                        return;
                    }
                }
                drop(input);
                thread::sleep(Duration::from_millis(250));
            }
        });
    }
    let up = thread::spawn(move || {
        let mut buf = vec![0u8; 1 << 16];
        loop {
            match stdout.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if w.write_all(&buf[..n]).and_then(|_| w.flush()).is_err() {
                        break;
                    }
                }
            }
        }
        // The agent is gone: so is the session, and the viewer's side ends with it, once its
        // last words (why) are through.
        ender.finish();
    });
    let mut buf = vec![0u8; 1 << 16];
    loop {
        match r.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let mut i = input.lock().unwrap_or_else(|e| e.into_inner());
                if i.1.feed(&buf[..n]) {
                    i.2 = std::time::Instant::now();
                }
                for m in std::mem::take(&mut i.1.files) {
                    if let Some(words) = file_words(&m) {
                        let mut e = audit.clone();
                        e["time"] = crate::sys::now_secs().into();
                        e["words"] = words.into();
                        crate::team::client::report(e);
                    }
                }
                // Trusted, pending until it comes back by the token the agent gives it.
                if std::mem::take(&mut i.1.trust_me)
                    && let Some((token, from)) = trust.take()
                {
                    trust_device(&token, &from, &cfg.totp);
                }
                if i.0.write_all(&buf[..n]).and_then(|_| i.0.flush()).is_err() {
                    break;
                }
            }
        }
    }
    drop(input);
    // The agent ends within a few seconds of its viewer; past that it is ended.
    for _ in 0..40 {
        if child.try_wait().ok().flatten().is_some() {
            break;
        }
        thread::sleep(Duration::from_millis(250));
    }
    let _ = child.kill();
    let _ = child.wait();
    let _ = up.join();
    Ok(())
}

#[cfg(test)]
mod tests;
