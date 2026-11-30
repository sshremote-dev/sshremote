//! The computers the app knows, as one list: the window's home, the web gateway and the terminal
//! picker all read it. A computer is reached by SSH (an alias of ~/.ssh/config, or `user@host`) or
//! by its remote access ID (`sshremote://ID@RELAY`); its address is also the key of its password
//! in the system's password store. This computer itself is not in the list: it is always there.
//!
//! Kept in `computers.json` in the settings folder. The aliases of ~/.ssh/config are read live and
//! merged by address; the older `recent.txt`, `favorites.txt` and `seen.txt` are read into it once.

use std::sync::Mutex;

use serde_json::{Value, json};

use crate::tunnels::Tunnel;

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Computer {
    /// How it is reached: an alias, `user@host`, or `sshremote://ID@RELAY`.
    pub address: String,
    /// The SSH port, when another than 22 or the config's.
    pub port: Option<u16>,
    /// A name given to it; empty: its address is its name.
    pub name: String,
    pub favorite: bool,
    /// When it was last opened, in seconds since 1970; 0: never.
    pub last_used: u64,
    /// An alias of ~/.ssh/config, whose user, port and key are kept there.
    pub in_ssh_config: bool,
    pub tunnels: Vec<Tunnel>,
    /// Its network card's hardware address, to wake it (Wake-on-LAN); empty: not known.
    pub mac: String,
    /// Where it answered on this network last (`IP:PORT`, comma separated), to reach it by its ID
    /// straight rather than through the relay. Anyone on the network can answer for an ID, so
    /// these are believed only until one turns down a password the relay then takes.
    pub direct: String,
    /// Where its password got in straight (`IP:PORT`, comma separated, the latest first): tried
    /// first, and what they say about a password stands.
    pub proven: String,
    /// Where to reach it by its ID straight as the person said (`IP:PORT` or `IP`, comma
    /// separated): another network, a VPN. Tried first, as proven ones are.
    pub straight: String,
    /// The other relays it said it is reachable at (comma separated), gone through when its own
    /// relay does not see it.
    pub relays: String,
    /// An address found on this network turned down the password the relay took: only proven
    /// ones are tried from then on.
    pub found_refused: bool,
    /// Words it is grouped by in the list ("work", "servers"), as typed, in order.
    pub tags: Vec<String>,
}

impl Computer {
    /// Its ID, for a computer reached by its remote access ID.
    pub fn id(&self) -> Option<&str> {
        let rest = self.address.strip_prefix("sshremote://")?;
        Some(rest.split('@').next().unwrap_or(rest))
    }

    /// What it is called in lists.
    pub fn label(&self) -> String {
        if !self.name.is_empty() {
            return self.name.clone();
        }
        match self.id() {
            Some(id) => crate::lang::fill(n!("ID {}"), &[&spaced(id)]),
            None => self.address.clone(),
        }
    }

    fn to_json(&self) -> Value {
        json!({
            "address": self.address,
            "port": self.port,
            "name": self.name,
            "favorite": self.favorite,
            "last": self.last_used,
            "tunnels": self.tunnels.iter().map(Tunnel::to_json).collect::<Vec<_>>(),
            "mac": self.mac,
            "direct": self.direct,
            "proven": self.proven,
            "straight": self.straight,
            "relays": self.relays,
            "found_refused": self.found_refused,
            "tags": self.tags,
        })
    }

    fn from_json(v: &Value) -> Option<Computer> {
        let address = canonical(v.get("address")?.as_str()?.trim());
        (!address.is_empty()).then(|| Computer {
            address,
            port: v.get("port").and_then(Value::as_u64).and_then(|p| u16::try_from(p).ok()).filter(|&p| p > 0),
            name: v.get("name").and_then(Value::as_str).unwrap_or("").to_string(),
            favorite: v.get("favorite").and_then(Value::as_bool).unwrap_or(false),
            last_used: v.get("last").and_then(Value::as_u64).unwrap_or(0),
            in_ssh_config: false,
            tunnels: v.get("tunnels").and_then(Value::as_array).map(|a| a.iter().filter_map(Tunnel::from_json).collect()).unwrap_or_default(),
            mac: v.get("mac").and_then(Value::as_str).filter(|m| crate::lan::parse_mac(m).is_some()).unwrap_or("").to_string(),
            direct: v.get("direct").and_then(Value::as_str).unwrap_or("").to_string(),
            proven: v.get("proven").and_then(Value::as_str).unwrap_or("").to_string(),
            straight: v.get("straight").and_then(Value::as_str).unwrap_or("").to_string(),
            relays: v.get("relays").and_then(Value::as_str).unwrap_or("").to_string(),
            found_refused: v.get("found_refused").and_then(Value::as_bool).unwrap_or(false),
            tags: tags(&v.get("tags").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(",")).unwrap_or_default()),
        })
    }
}

/// Tags as typed ("work, servers"): trimmed, each once (whatever its case), at most 12 of 32
/// characters.
pub fn tags(typed: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for t in typed.split(',').map(|t| t.split_whitespace().collect::<Vec<_>>().join(" ")) {
        if !t.is_empty() && out.len() < 12 && !out.iter().any(|o| o.eq_ignore_ascii_case(&t)) {
            out.push(t.chars().take(32).collect());
        }
    }
    out
}

/// Every tag in the list, each once, in alphabetical order.
pub fn all_tags(list: &[Computer]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for t in list.iter().flat_map(|c| &c.tags) {
        if !out.iter().any(|o| o.eq_ignore_ascii_case(t)) {
            out.push(t.clone());
        }
    }
    out.sort_by_key(|t| t.to_lowercase());
    out
}

/// "123 456 789", to read out.
pub fn spaced(id: &str) -> String {
    id.as_bytes().chunks(3).map(|c| String::from_utf8_lossy(c).into_owned()).collect::<Vec<_>>().join(" ")
}

/// The relay this computer goes through for IDs.
pub fn relay() -> String {
    #[cfg(feature = "remote")]
    return crate::access::relay();
    #[cfg(not(feature = "remote"))]
    return RELAY.into();
}

/// sshremote.dev's relay, by its own name.
pub const RELAY: &str = "relay.sshremote.dev";
/// The name it went by before it had one of its own (the site's), still in settings and
/// addresses kept before 0.10: the same relay, on the same port.
pub const OLD_RELAY: &str = "sshremote.dev";

/// A relay as kept: sshremote.dev's by its own name, whichever name it was given.
pub fn relay_name(relay: &str) -> String {
    let r = relay.trim();
    if r.eq_ignore_ascii_case(OLD_RELAY) || r.eq_ignore_ascii_case("sshremote.dev:7071") { RELAY.into() } else { r.to_string() }
}

/// An address as kept: by ID through sshremote.dev's relay, by the relay's own name.
pub fn canonical(address: &str) -> String {
    if let Some(rest) = address.strip_prefix("sshremote://")
        && let Some((id, relay)) = rest.trim_end_matches('/').split_once('@')
    {
        let named = relay_name(relay);
        if named != relay {
            return format!("sshremote://{id}@{named}");
        }
    }
    address.to_string()
}

/// What an address by ID through sshremote.dev's relay was kept as before (where its saved
/// password may still be).
pub fn older_name(address: &str) -> Option<String> {
    let id = address.strip_prefix("sshremote://")?.strip_suffix(&format!("@{RELAY}"))?;
    Some(format!("sshremote://{id}@{OLD_RELAY}"))
}

/// The list as kept, with when its file last changed: read again when another program (the
/// command line, the gateway, another window) changed the file since.
static KEPT: Mutex<Option<(Vec<Computer>, Option<std::time::SystemTime>)>> = Mutex::new(None);

#[cfg(test)]
thread_local!(static TEST_FILE: std::cell::RefCell<Option<std::path::PathBuf>> = const { std::cell::RefCell::new(None) });

fn file() -> Option<std::path::PathBuf> {
    #[cfg(test)]
    if let Some(f) = TEST_FILE.with(|f| f.borrow().clone()) {
        return Some(f);
    }
    crate::hosts::config_dir().map(|d| d.join("computers.json"))
}

fn with<R>(f: impl FnOnce(&mut Vec<Computer>) -> R) -> R {
    // A test reads its own file each time and leaves the kept list alone.
    #[cfg(test)]
    if TEST_FILE.with(|f| f.borrow().is_some()) {
        return f(&mut read());
    }
    let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    let changed = || file().and_then(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok());
    let now = changed();
    if kept.as_ref().is_none_or(|(_, at)| *at != now) {
        let list = read();
        // Reading can write (what older files held, taken in): the time is the file's after it.
        *kept = Some((list, changed()));
    }
    let (list, at) = kept.as_mut().expect("read above");
    let before = list.clone();
    let out = f(list);
    if *list != before {
        *at = changed();
    }
    out
}

fn read() -> Vec<Computer> {
    let Some(path) = file() else { return Vec::new() };
    let mut list = match std::fs::read_to_string(&path) {
        Ok(text) => {
            let list = parse(&text);
            // A list that cannot be read is kept aside, never written over by an empty one.
            if list.is_empty() && serde_json::from_str::<Value>(&text).ok().is_none_or(|v| !v.is_array()) && !text.trim().is_empty() {
                let _ = std::fs::copy(&path, path.with_extension(format!("json.unreadable-{}", crate::sys::now_secs())));
            }
            list
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => from_older_files(path.parent()),
        // No text: kept aside, as one that does not parse.
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
            let _ = std::fs::copy(&path, path.with_extension(format!("json.unreadable-{}", crate::sys::now_secs())));
            Vec::new()
        }
        // There, but not to be read now (its rights, too many files open): nothing is written
        // over it while this lasts.
        Err(_) => {
            UNREADABLE.store(true, std::sync::atomic::Ordering::Relaxed);
            return Vec::new();
        }
    };
    UNREADABLE.store(false, std::sync::atomic::Ordering::Relaxed);
    if take_in_old_tunnels(path.parent(), &mut list) {
        write(&list);
    }
    list
}

/// The tunnels the SSH tunnels extension kept, each given to its computer, once: its file is
/// renamed after. They were written in the same words as a computer's tunnels, with the host.
fn take_in_old_tunnels(dir: Option<&std::path::Path>, list: &mut Vec<Computer>) -> bool {
    let Some(f) = dir.map(|d| d.join("extension-data").join("ssh-tunnels.json")) else { return false };
    let Ok(text) = std::fs::read_to_string(&f) else { return false };
    let saved: Vec<Value> = serde_json::from_str::<Value>(&text).ok().and_then(|v| v.as_array().cloned()).unwrap_or_default();
    for v in &saved {
        let (Some(host), Some(t)) = (v.get("host").and_then(Value::as_str).map(str::trim).filter(|h| !h.is_empty()), Tunnel::from_json(v)) else {
            continue;
        };
        let i = match list.iter().position(|c| c.address == host) {
            Some(i) => i,
            None => {
                list.push(Computer { address: host.into(), ..Default::default() });
                list.len() - 1
            }
        };
        if !list[i].tunnels.contains(&t) {
            list[i].tunnels.push(t);
        }
    }
    let _ = std::fs::rename(&f, f.with_extension("json.moved"));
    true
}

/// The list in `computers.json`'s words.
pub fn parse(text: &str) -> Vec<Computer> {
    let all: Vec<Computer> = serde_json::from_str::<Value>(text).ok().and_then(|v| v.as_array().map(|a| a.iter().filter_map(Computer::from_json).collect())).unwrap_or_default();
    // One computer kept under both names of a relay: one entry, with what both knew.
    let mut out: Vec<Computer> = Vec::with_capacity(all.len());
    for c in all {
        match out.iter_mut().find(|k| k.address == c.address) {
            Some(k) => {
                if k.name.is_empty() {
                    k.name = c.name;
                }
                k.favorite |= c.favorite;
                k.last_used = k.last_used.max(c.last_used);
                k.tags = tags(&k.tags.iter().chain(&c.tags).cloned().collect::<Vec<_>>().join(","));
                if k.tunnels.is_empty() {
                    k.tunnels = c.tunnels;
                }
                if k.mac.is_empty() {
                    k.mac = c.mac;
                }
            }
            None => out.push(c),
        }
    }
    out
}

/// Takes in `more` (a backup's): each replaces the one at its address and the others stay; or,
/// not `whole` (a backup older than this list, without names or tunnels), adds to it only.
pub fn merge(more: Vec<Computer>, whole: bool) {
    if more.is_empty() {
        return;
    }
    with(|l| {
        for c in more {
            match l.iter_mut().find(|k| k.address == c.address) {
                Some(k) if whole => *k = c,
                Some(k) => {
                    k.favorite |= c.favorite;
                    k.last_used = k.last_used.max(c.last_used);
                    k.port = k.port.or(c.port);
                    k.tags = tags(&k.tags.iter().chain(&c.tags).cloned().collect::<Vec<_>>().join(","));
                }
                None => l.push(c),
            }
        }
        write(l);
    });
}

/// The lists the app kept before this one: recent hosts with their ports, favorites, and when
/// each was last opened.
pub fn from_older_files(dir: Option<&std::path::Path>) -> Vec<Computer> {
    let Some(dir) = dir else { return Vec::new() };
    let lines = |name: &str| -> Vec<String> {
        std::fs::read_to_string(dir.join(name)).unwrap_or_default().lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect()
    };
    let seen: std::collections::HashMap<String, u64> =
        lines("seen.txt").iter().filter_map(|l| l.rsplit_once(' ').and_then(|(h, t)| Some((h.to_string(), t.parse().ok()?)))).collect();
    let mut out: Vec<Computer> = Vec::new();
    for l in lines("recent.txt") {
        let mut it = l.split_whitespace();
        let Some(address) = it.next() else { continue };
        if out.iter().all(|c| c.address != address) {
            let port = it.next().and_then(|p| p.parse().ok()).filter(|&p: &u16| p > 0 && p != 22);
            out.push(Computer { address: address.into(), port, last_used: seen.get(address).copied().unwrap_or(0), ..Default::default() });
        }
    }
    for address in lines("favorites.txt") {
        match out.iter_mut().find(|c| c.address == address) {
            Some(c) => c.favorite = true,
            None => out.push(Computer { last_used: seen.get(&address).copied().unwrap_or(0), address, favorite: true, ..Default::default() }),
        }
    }
    out
}

/// The list was there at the last look but could not be read.
static UNREADABLE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn write(list: &[Computer]) {
    let Some(path) = file() else { return };
    if UNREADABLE.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let text = serde_json::to_string_pretty(&Value::Array(list.iter().map(Computer::to_json).collect())).unwrap_or_default();
    // Written whole, then put in place: a crash never leaves half a list.
    // A name of this process's own: two writing at once never mix their words.
    let part = path.with_extension(format!("json.{}.part", std::process::id()));
    if std::fs::write(&part, text).is_ok() {
        let _ = std::fs::rename(&part, &path);
    }
}

/// Every computer: favorites first, then by when it was last opened, then the aliases of
/// ~/.ssh/config never opened, in the file's order.
pub fn all() -> Vec<Computer> {
    let mut list = with(|l| l.clone());
    for alias in crate::hosts::ssh_config_hosts() {
        match list.iter_mut().find(|c| c.address == alias) {
            Some(c) => c.in_ssh_config = true,
            None => list.push(Computer { address: alias, in_ssh_config: true, ..Default::default() }),
        }
    }
    // A stable sort keeps the config's order among the never opened.
    list.sort_by_key(|c| (!c.favorite, std::cmp::Reverse(c.last_used)));
    list
}

/// The computer at `address`, if the list has it.
pub fn get(address: &str) -> Option<Computer> {
    all().into_iter().find(|c| c.address == address)
}

/// Changes the computer at `address` (added first if new) and keeps the list.
pub fn update(address: &str, change: impl FnOnce(&mut Computer)) {
    let address = address.trim();
    if address.is_empty() {
        return;
    }
    with(|l| {
        let i = match l.iter().position(|c| c.address == address) {
            Some(i) => i,
            None => {
                l.push(Computer { address: address.into(), ..Default::default() });
                l.len() - 1
            }
        };
        change(&mut l[i]);
        write(l);
    });
}

/// Moves what is kept of the computer at `was` (its name, star, tunnels, when it was opened)
/// to `now`, its new address.
pub fn rename(was: &str, now: &str) {
    with(|l| {
        if l.iter().any(|c| c.address == now) {
            l.retain(|c| c.address != was);
        } else if let Some(c) = l.iter_mut().find(|c| c.address == was) {
            c.address = now.to_string();
        }
        write(l);
    });
}

/// Opened just now (with this port, when one was given).
/// `IP` or `IP:PORT` (`[IPv6]:PORT`), with the port remote access takes straight when none is
/// given.
#[cfg(feature = "remote")]
pub fn with_direct_port(a: &str) -> String {
    let a = a.trim();
    if a.parse::<std::net::SocketAddr>().is_ok() {
        return a.to_string();
    }
    match a.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V6(v6)) => format!("[{v6}]:{}", crate::net::DIRECT_PORT),
        Ok(ip) => format!("{ip}:{}", crate::net::DIRECT_PORT),
        // A host name: with its port, or remote access's.
        Err(_) if a.rsplit_once(':').is_some_and(|(_, p)| p.parse::<u16>().is_ok()) => a.to_string(),
        Err(_) => format!("{a}:{}", crate::net::DIRECT_PORT),
    }
}

/// What a computer by ID said of the relays it is reachable at, kept with the saved computer of
/// that ID at the relay the session came through (an ID is another computer at another relay),
/// that relay left out.
#[cfg(feature = "remote")]
pub fn note_relays(id: &str, through: &str, relays: &[String]) {
    let through = relay_name(through);
    for c in all().into_iter().filter(|c| c.id() == Some(id)) {
        let own = crate::net::Address::parse(&c.address).map(|a| relay_name(&a.relay)).unwrap_or_default();
        if own != through {
            continue;
        }
        let others = relays.iter().map(|r| relay_name(r)).filter(|r| *r != own).collect::<Vec<_>>().join(",");
        if others != c.relays {
            update(&c.address, |k| k.relays = others);
        }
    }
}

pub fn used(address: &str, port: Option<u16>) {
    update(address, |c| {
        c.last_used = crate::sys::now_secs();
        if port.is_some() {
            c.port = port.filter(|&p| p != 22);
        }
    });
}

/// The terminal's way to choose: a numbered list of the computers, or any address typed in.
pub fn pick() -> Option<String> {
    use std::io::{BufRead, Write};
    let list = all();
    let mut out = std::io::stderr();
    let _ = writeln!(out, "sshremote: choose a computer");
    for (i, c) in list.iter().enumerate() {
        let how = if c.favorite { "favorite" } else if c.in_ssh_config && c.last_used == 0 { "~/.ssh/config" } else { "recent" };
        let _ = writeln!(out, "  {:>2}  {:<32} {how}", i + 1, c.label());
    }
    let _ = write!(out, "number, or user@host / sshremote://ID: ");
    let _ = out.flush();
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line).ok()?;
    let line = line.trim();
    match line.parse::<usize>() {
        Ok(n) if (1..=list.len()).contains(&n) => Some(list[n - 1].address.clone()),
        _ if !line.is_empty() => Some(line.to_string()),
        _ => None,
    }
}

/// Takes a computer off the list (an alias of ~/.ssh/config stays there, and so in the list).
pub fn forget(address: &str) {
    with(|l| {
        l.retain(|c| c.address != address);
        write(l);
    });
}

#[cfg(test)]
mod tests {
    #[cfg(feature = "remote")]
    #[test]
    fn straight_addresses_take_remote_access_s_port_unless_given() {
        let p = crate::net::DIRECT_PORT;
        assert_eq!(with_direct_port("10.8.0.5"), format!("10.8.0.5:{p}"));
        assert_eq!(with_direct_port(" 10.8.0.5:9000 "), "10.8.0.5:9000");
        assert_eq!(with_direct_port("fd00::5"), format!("[fd00::5]:{p}"));
        assert_eq!(with_direct_port("[fd00::5]:9000"), "[fd00::5]:9000");
        assert_eq!(with_direct_port("office-pc.vpn"), format!("office-pc.vpn:{p}"));
        assert_eq!(with_direct_port("office-pc.vpn:9000"), "office-pc.vpn:9000");
    }

    use super::*;

    #[test]
    fn the_relays_old_name_is_read_as_its_own() {
        assert_eq!(relay_name("sshremote.dev"), RELAY);
        assert_eq!(relay_name(" SSHREMOTE.DEV:7071 "), RELAY);
        assert_eq!(relay_name("sshremote.dev:80"), "sshremote.dev:80", "another port is another way in");
        assert_eq!(relay_name("relay.example.com"), "relay.example.com");
        assert_eq!(canonical("sshremote://482913075@sshremote.dev"), "sshremote://482913075@relay.sshremote.dev");
        assert_eq!(canonical("sshremote://482913075@relay.example.com"), "sshremote://482913075@relay.example.com");
        assert_eq!(canonical("dev@build"), "dev@build");
        assert_eq!(older_name("sshremote://482913075@relay.sshremote.dev").as_deref(), Some("sshremote://482913075@sshremote.dev"));
        assert_eq!(older_name("sshremote://482913075@relay.example.com"), None);
        // Kept under both names: one computer, with what both knew.
        let list = parse(r#"[{"address":"sshremote://482913075@sshremote.dev","name":"Office PC","favorite":true,"last":5,"tags":["work"]},
                             {"address":"sshremote://482913075@relay.sshremote.dev","last":9,"tags":["servers"]}]"#);
        assert_eq!(list.len(), 1);
        let c = &list[0];
        assert_eq!((c.address.as_str(), c.name.as_str(), c.favorite, c.last_used), ("sshremote://482913075@relay.sshremote.dev", "Office PC", true, 9));
        assert_eq!(c.tags, ["work", "servers"]);
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("sshremote-computers-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        TEST_FILE.with(|f| *f.borrow_mut() = Some(dir.join("computers.json")));
        dir
    }

    /// The older lists become the one list once: recent hosts with their ports, favorites, and
    /// when each was opened.
    #[test]
    fn the_older_lists_are_read_in() {
        let dir = scratch("older");
        std::fs::write(dir.join("recent.txt"), "dev@build 2222\nweb1 \nsshremote://123456789@relay.example \n").unwrap();
        std::fs::write(dir.join("favorites.txt"), "web1\nnas\n").unwrap();
        std::fs::write(dir.join("seen.txt"), "web1 300\ndev@build 500\n").unwrap();
        let list = with(|l| l.clone());
        let by = |a: &str| list.iter().find(|c| c.address == a).cloned().unwrap();
        assert_eq!((by("dev@build").port, by("dev@build").last_used), (Some(2222), 500));
        assert!(by("web1").favorite && by("nas").favorite && !by("dev@build").favorite);
        assert_eq!(by("sshremote://123456789@relay.example").label(), "ID 123 456 789");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The SSH tunnels extension's tunnels go to their computers once.
    #[test]
    fn the_tunnels_extension_hands_its_tunnels_over() {
        let dir = scratch("tunnels");
        std::fs::create_dir_all(dir.join("extension-data")).unwrap();
        let old = r#"[{"host":"web1","kind":"local","port":5432,"dest":"localhost:5432","auto":true},
                      {"host":"web1","kind":"socks","port":1080,"dest":"","auto":false},
                      {"host":"-bad","kind":"local","port":0,"dest":"x"}]"#;
        std::fs::write(dir.join("extension-data").join("ssh-tunnels.json"), old).unwrap();
        std::fs::write(dir.join("computers.json"), r#"[{"address":"web1","name":"Web"}]"#).unwrap();
        let list = read();
        let web = list.iter().find(|c| c.address == "web1").unwrap();
        assert_eq!(web.name, "Web");
        assert_eq!(web.tunnels.iter().map(|t| t.args()).collect::<Vec<_>>(), [vec!["-L", "5432:localhost:5432"], vec!["-D", "1080"]]);
        assert!(web.tunnels[0].start_with_app);
        assert_eq!(list.len(), 1, "nothing made of what is not a tunnel");
        assert!(dir.join("extension-data").join("ssh-tunnels.json.moved").exists());
        assert_eq!(read(), list, "once");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Opening, starring, naming and forgetting are kept, and the order is favorites first,
    /// then the last opened.
    #[test]
    fn the_list_keeps_what_is_done_to_it() {
        let dir = scratch("kept");
        used("a@one", None);
        update("a@one", |c| c.last_used = 100);
        used("b@two", Some(2200));
        update("b@two", |c| c.last_used = 200);
        update("c@three", |c| {
            c.favorite = true;
            c.name = "Third".into();
        });
        let mut order: Vec<String> = with(|l| l.clone()).into_iter().map(|c| c.address).collect();
        order.sort();
        assert_eq!(order, ["a@one", "b@two", "c@three"]);
        let mut list = with(|l| l.clone());
        list.sort_by_key(|c| (!c.favorite, std::cmp::Reverse(c.last_used)));
        assert_eq!(list.iter().map(|c| c.label()).collect::<Vec<_>>(), ["Third", "b@two", "a@one"]);
        assert_eq!(list[1].port, Some(2200));
        forget("a@one");
        assert!(with(|l| l.iter().all(|c| c.address != "a@one")));
        let text = std::fs::read_to_string(dir.join("computers.json")).unwrap();
        assert!(text.contains("Third") && !text.contains("a@one"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A computer whose address changes keeps its name and star; a backup's computers replace
    /// those at the same address and leave the others.
    #[test]
    fn renaming_and_merging_keep_what_belongs_to_each_computer() {
        let dir = scratch("moved");
        update("old@host", |c| {
            c.name = "Box".into();
            c.favorite = true;
        });
        update("other@host", |c| c.name = "Other".into());
        rename("old@host", "new@host");
        let list = with(|l| l.clone());
        let by = |a: &str| list.iter().find(|c| c.address == a).cloned();
        assert!(by("old@host").is_none());
        assert_eq!(by("new@host").map(|c| (c.name, c.favorite)), Some(("Box".into(), true)));
        merge(parse(r#"[{"address":"other@host","name":"From the backup"},{"address":"nas","favorite":true}]"#), true);
        merge(vec![Computer { address: "new@host".into(), favorite: false, last_used: 9, ..Default::default() }], false);
        assert_eq!(with(|l| l.iter().find(|c| c.address == "new@host").map(|c| (c.name.clone(), c.favorite, c.last_used))), Some(("Box".into(), true, 9)));
        let list = with(|l| l.clone());
        let names: Vec<(String, String)> = list.iter().map(|c| (c.address.clone(), c.name.clone())).collect();
        assert!(names.contains(&("other@host".into(), "From the backup".into())));
        assert!(names.contains(&("new@host".into(), "Box".into())));
        assert!(list.iter().any(|c| c.address == "nas" && c.favorite));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
