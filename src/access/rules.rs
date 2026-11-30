//! Who may come in: address ranges, lists of IDs, and the keys of the devices behind them.

use super::*;

/// One address or range of `Config::from`: the address and how many of its first bits count.
fn range(word: &str) -> Option<(std::net::IpAddr, u32)> {
    let (a, bits) = match word.split_once('/') {
        Some((a, b)) => (a, Some(b.parse::<u32>().ok()?)),
        None => (word, None),
    };
    let a = a.parse::<std::net::IpAddr>().ok()?.to_canonical();
    let most = if a.is_ipv4() { 32 } else { 128 };
    let bits = bits.unwrap_or(most);
    (bits <= most).then_some((a, bits))
}

fn words(from: &str) -> impl Iterator<Item = &str> {
    from.split(|c: char| c == ',' || c == ';' || c.is_whitespace()).filter(|w| !w.is_empty())
}

/// The words of an address list that are not an address or a range.
pub fn bad_ranges(from: &str) -> Vec<String> {
    words(from).filter(|w| range(w).is_none()).map(str::to_string).collect()
}

/// An address list as kept: one space between its words.
pub fn tidy_ranges(from: &str) -> String {
    words(from).collect::<Vec<_>>().join(" ")
}

/// Whether a viewer at `ip` may come in, by the list (empty: anyone). Where it is not known (an
/// older relay does not say), nobody comes in past a list.
pub fn comes_from(from: &str, ip: Option<std::net::IpAddr>) -> bool {
    use std::net::IpAddr;
    let mut list = words(from).peekable();
    if list.peek().is_none() {
        return true;
    }
    let Some(ip) = ip.map(|i| i.to_canonical()) else { return false };
    list.filter_map(range).any(|(a, bits)| match (a, ip) {
        (IpAddr::V4(a), IpAddr::V4(b)) => {
            let m = u32::MAX.checked_shl(32 - bits).unwrap_or(0);
            u32::from(a) & m == u32::from(b) & m
        }
        (IpAddr::V6(a), IpAddr::V6(b)) => {
            let m = u128::MAX.checked_shl(128 - bits).unwrap_or(0);
            u128::from(a) & m == u128::from(b) & m
        }
        _ => false,
    })
}

/// The IDs of a list as typed: split at commas, semicolons and new lines, and at spaces too
/// where the part is no ID with its digits spaced ("123 456 789").
fn id_words(list: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in list.split([',', ';', '\n']).map(str::trim).filter(|p| !p.is_empty()) {
        let joined: String = part.chars().filter(|c| !c.is_whitespace()).collect();
        if (6..=12).contains(&joined.len()) || joined.contains('*') && !part.contains(char::is_whitespace) {
            out.push(joined);
        } else {
            out.extend(part.split_whitespace().map(str::to_string));
        }
    }
    out
}

/// An ID of a list: 6 to 12 digits, or some digits and stars standing for any.
fn id_pattern(w: &str) -> bool {
    w.bytes().all(|b| b.is_ascii_digit() || b == b'*') && w.bytes().any(|b| b.is_ascii_digit()) && (w.contains('*') || valid_id(w)) && w.len() <= 12
}

/// What in an ID list is none.
pub fn bad_ids(list: &str) -> Vec<String> {
    id_words(list).into_iter().filter(|w| !id_pattern(w)).collect()
}

/// An ID list as kept: its IDs, a comma between.
pub fn tidy_ids(list: &str) -> String {
    id_words(list).join(", ")
}

/// Whether `id` is on the list (a star standing for any digits).
pub fn id_listed(list: &str, id: &str) -> bool {
    fn fits(p: &[u8], s: &[u8]) -> bool {
        match p.split_first() {
            None => s.is_empty(),
            Some((b'*', rest)) => (0..=s.len()).any(|i| fits(rest, &s[i..])),
            Some((c, rest)) => s.first() == Some(c) && fits(rest, &s[1..]),
        }
    }
    id_words(list).iter().filter(|w| id_pattern(w)).any(|w| fits(w.as_bytes(), id.as_bytes()))
}

/// This computer's own ID, as a viewer shows it to a computer that lets in only some: its remote
/// access ID, whether remote access is on or not (as the service has it, on Windows).
pub fn own_id() -> Option<String> {
    stored()
        .ok()
        .flatten()
        .map(|c| c.id)
        .or_else(|| {
            // (Not in tests: that file is the running app's.)
            if cfg!(test) {
                return None;
            }
            let v: serde_json::Value = serde_json::from_slice(&std::fs::read(state_file()?).ok()?).ok()?;
            v.get("id")?.as_str().map(str::to_string)
        })
        .filter(|i| valid_id(i))
}

/// This device's key (its secret half), made the first time and kept in the user's settings
/// folder for the user alone.
pub fn device_key() -> [u8; 32] {
    static KEY: Mutex<Option<[u8; 32]>> = Mutex::new(None);
    let mut k = KEY.lock().unwrap_or_else(|e| e.into_inner());
    *k.get_or_insert_with(|| {
        let file = crate::hosts::config_dir().map(|d| d.join("device-key"));
        let key: [u8; 32] = random(32).try_into().expect("32 bytes");
        let Some(f) = &file else { return key };
        // This device's identity: made anew only when there is none (a read that fails for a
        // while, a file another program holds, is tried again, and never written over).
        for i in 0..5 {
            match std::fs::read(f) {
                Ok(b) => match <[u8; 32]>::try_from(b.as_slice()) {
                    Ok(kept) => return kept,
                    Err(_) => {
                        let _ = std::fs::rename(f, f.with_extension(format!("damaged-{}", crate::sys::now_secs())));
                        break;
                    }
                },
                Err(e) if e.kind() == io::ErrorKind::NotFound => break,
                Err(_) if i < 4 => thread::sleep(Duration::from_millis(200)),
                Err(_) => return key,
            }
        }
        let _ = f.parent().map(std::fs::create_dir_all);
        // Put in place only where none is yet: of two processes making one at once, both keep
        // the first.
        let new = f.with_extension(format!("new-{}", std::process::id()));
        if crate::sys::write_whole(&new, &key, true, true).is_ok() {
            // A folder that takes no links (a FAT drive) gets it by a rename.
            if std::fs::hard_link(&new, f).is_err() && !f.exists() {
                let _ = std::fs::rename(&new, f);
            }
            let _ = std::fs::remove_file(&new);
            if let Ok(Ok(kept)) = std::fs::read(f).map(|b| <[u8; 32]>::try_from(b.as_slice())) {
                return kept;
            }
        }
        key
    })
}

/// The device `id` came from first, as these settings know it.
pub(super) fn id_key(c: &Config, id: &str) -> Option<String> {
    c.id_keys.iter().find(|(i, _, _)| i == id).map(|(_, k, _)| k.clone())
}

/// Keeps `key` as the device `id` comes from (its first).
pub(super) fn pin_device(id: &str, key: &str) {
    edit(|c| {
        let new = id_key(c, id).is_none();
        if new {
            c.id_keys.push((id.to_string(), key.to_string(), crate::sys::now_secs()));
        }
        new
    });
}

/// The devices of IDs no longer on the list are forgotten with them.
pub fn keep_listed_devices(c: &mut Config) {
    let list = c.ids.clone();
    c.id_keys.retain(|(i, _, _)| id_listed(&list, i));
}
