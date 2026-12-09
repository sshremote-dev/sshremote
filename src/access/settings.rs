//! The settings of remote access: the ID, its password and who may come in, kept in a file of
//! their own; and the relay used when none is set.

use super::*;

/// The relay used when none is set.
pub const DEFAULT_RELAY: &str = crate::computers::RELAY;

/// What remote access by ID keeps: its ID, the secret that holds the ID at the relay, the
/// password viewers give, the relay, and whether it is on.
#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub id: String,
    pub token: String,
    pub password: String,
    pub relay: String,
    /// Other relays this computer is reachable at too, each with a line of its own under the
    /// same ID (where another computer has the ID, that relay says so and is left out).
    pub relays: Vec<String>,
    /// Their lasting keys as first seen (`RELAY HEX`, comma separated), as `relay_key` is the
    /// first relay's.
    pub relay_keys: String,
    pub enabled: bool,
    /// Whether the person at the screen is asked before a viewer comes in.
    pub ask: bool,
    /// What a viewer may do (`grant`), until the person at the screen changes it.
    pub allow: u8,
    /// Whether computers on this network may find this one by asking (`lan`).
    pub lan: bool,
    /// Whether viewers on this network may come straight in (`net::DIRECT_PORT`), not through the relay.
    pub direct: bool,
    /// Whether a viewer that came through the relay may move to a straight path through the
    /// routers, once in (`udp`): the two then learn each other's addresses.
    pub punch: bool,
    /// Two-step sign-in: the authenticator app's secret (base32); empty: the password is enough.
    pub totp: String,
    /// Which passwords viewers may give: the lasting one, a one-time one, or either (`Passwords`).
    pub passwords: Passwords,
    /// The one-time password now: shown here, and new a minute after each connection with it ends.
    pub one_time: String,
    /// Whether the one-time password was used (a restart replaces it a minute after, too).
    pub one_time_spent: bool,
    /// When a session with it was last in (seconds since 1970): its viewer may come back for a minute.
    pub one_time_ended: u64,
    /// One more each time they are saved (root's notes are taken against one saving: `login_changes`).
    pub saved: u64,
    /// Whether someone without a password may ask to come in: the person at the screen then
    /// decides, comparing the code both screens show.
    pub requests: bool,
    /// Where viewers may come from: addresses and ranges ("203.0.113.7 192.168.1.0/24");
    /// empty: anywhere. Through the relay, it says where it sees each viewer from.
    pub from: String,
    /// A relay of one's own and its lasting key ("RELAY HEX"), as first seen: the line to it is
    /// sealed with that key from then on (`relaylink`; the public relay's is known).
    pub relay_key: String,
    /// Whether viewers may look at this computer's cameras (listed after its monitors); off
    /// unless chosen, and the person at the screen is told each time.
    pub cameras: bool,
    /// Minutes without input from a viewer after which its session ends; 0: never.
    pub idle: u32,
    /// Devices let in without the two-step code (each for `TRUST_DAYS` from when it was trusted).
    pub trusted: Vec<Trusted>,
    /// The proxy the relay is reached through (`proxy::Proxy`'s URL); empty: straight. Kept
    /// here for a service that runs without the person's own settings.
    pub proxy: String,
    /// Whether sessions by ID are recorded here, as their viewers see the screen
    /// (`recordings_dir`); off unless chosen, and each viewer is told.
    pub record: bool,
    /// Which viewers' IDs come in ("123456789, 98765*"; `tidy_ids`); empty: any. Each shows its
    /// ID with its device's key, and the first device an ID came from is the only one it may
    /// come from after (`id_keys`).
    pub ids: String,
    /// The device each listed ID first came from: the ID, its key (hex), and when.
    pub id_keys: Vec<(String, String, u64)>,
    /// Remote access run as a service puts newer releases in place by itself, between sessions
    /// (`update::unattended`): nobody sits at such a computer to click "Update".
    pub auto_update: bool,
    /// Which way the clipboard and files go for viewers by ID (`agent::WAY_*`): both ways, from
    /// this computer only, or to it only.
    pub clip_way: u8,
    pub files_way: u8,
    /// The desktop's picture taken away during sessions by ID (less to send).
    pub plain_wallpaper: bool,
    /// A Linux computer with no desktop running starts one of its own for a viewer who asks for
    /// the screen (`capture::headless`).
    pub headless: bool,
    /// The ID was chosen by the person (`remote-access id NUMBER`): one the relay says is
    /// another computer's is kept, and said, rather than swapped for a new one.
    pub own_id: bool,
    /// The team this computer is in (`team::client::Joined` as JSON), or null: kept with the rest,
    /// so that only who may change remote access can join a team, and the service reads it.
    pub team: serde_json::Value,
}

/// Where sessions by ID are recorded: on Windows where the service runs them (as SYSTEM), a
/// folder of its own that only administrators open; else "SSH Remote sessions" in Videos (or
/// Downloads).
pub fn recordings_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    if crate::console_user::running_as_system() || service_installed() {
        return state_file().and_then(|f| f.parent().map(|d| d.join("Session recordings")));
    }
    // (Root's, at the login screen: in its own folder, as Windows' service keeps them.)
    if crate::hosts::serving_person() {
        return crate::hosts::config_dir().map(|d| d.join("Session recordings"));
    }
    let downloads = crate::files::downloads();
    let base = downloads.parent().map(|h| h.join("Videos")).filter(|p| p.is_dir()).unwrap_or(downloads);
    Some(base.join("SSH Remote sessions"))
}

/// Where root keeps the sessions it recorded at the login screen for this person, if any.
pub fn login_recordings_dir() -> Option<PathBuf> {
    crate::hosts::login_dir().map(|d| d.join("Session recordings")).filter(|d| d.is_dir())
}

/// The same, made if need be, for none but its owner (Windows' service: SYSTEM and the
/// administrators) to open; one that others could open is not recorded in.
pub fn recordings_made() -> Result<PathBuf, String> {
    let dir = recordings_dir().ok_or("no folder for recordings")?;
    #[cfg(windows)]
    if crate::console_user::running_as_system() {
        if !shared_folder_ready() {
            return Err("the service's folder is not safe to use".into());
        }
        if !dir.exists() {
            win_create(&dir, true, "O:SYG:SYD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)")?;
        }
        if !win_folder_is_safe(&dir) {
            return Err(format!("{} is not the service's own folder", dir.display()));
        }
        return Ok(dir);
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).map_err(|e| format!("{}: {e}", dir.display()))?;
        // (Root's at the login screen: the person's to open; each recording is made anew in it.)
        if let Some(uid) = crate::hosts::person_uid().filter(|_| crate::hosts::serving_person()) {
            std::os::unix::fs::chown(&dir, Some(uid), None).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
    }
    Ok(dir)
}

/// A device a viewer came in from with the two-step code and asked to be trusted on.
#[derive(Clone, Debug, PartialEq)]
pub struct Trusted {
    /// The checksum of the token it was given (the token itself stays with the device).
    pub hash: String,
    /// When it was trusted, and when it last came in by its token (0: not yet, so it may never
    /// have got it).
    pub at: u64,
    pub used: u64,
    /// Where it came from then.
    pub from: String,
    /// The key of a bound token, masked with the two-step secret (none for a token of before).
    pub key: String,
}

/// How a trusted device showed itself: its token, or the key of a bound one it proved.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Device {
    Token(String),
    Key([u8; 32]),
}

/// How long a trusted device comes in without the two-step code.
pub const TRUST_DAYS: u64 = 90;
/// Devices trusted at most; for a new one, the oldest that never came back goes, else the oldest.
pub(super) const TRUST_MOST: usize = 32;
/// How long a device trusted waits to come back by its token before it is taken for one that
/// never got it.
pub(super) const TRUST_PENDING: u64 = 86_400;

impl Trusted {
    fn json(&self) -> serde_json::Value {
        serde_json::json!({ "hash": self.hash, "at": self.at, "used": self.used, "from": self.from, "key": self.key })
    }

    fn from_json(v: &serde_json::Value) -> Option<Trusted> {
        let n = |k: &str| v.get(k).and_then(|x| x.as_u64()).unwrap_or(0);
        let s = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
        Some(Trusted { hash: v.get("hash")?.as_str()?.to_string(), at: n("at"), used: n("used"), from: s("from"), key: s("key") })
    }

    /// Still trusted: not past `TRUST_DAYS`, nor a day past being trusted without coming back.
    pub fn current(&self) -> bool {
        let age = crate::sys::now_secs().saturating_sub(self.at);
        age < TRUST_DAYS * 86_400 && (self.used != 0 || age < TRUST_PENDING)
    }
}

/// A token's checksum with the two-step secret: a new secret trusts no device of the old one.
fn token_hash(secret: &str, token: &str) -> String {
    use sha2::Digest;
    crate::sys::hex(&sha2::Sha256::digest(format!("{secret}\n{}", token.trim()).as_bytes()))
}

impl Config {
    /// The devices still trusted.
    pub fn trusted_now(&self) -> impl Iterator<Item = &Trusted> {
        self.trusted.iter().filter(|t| t.current())
    }

    /// Whether `token` is a trusted device's.
    pub(super) fn trusts(&self, token: &str) -> bool {
        let h = token_hash(&self.totp, token);
        !self.totp.is_empty() && !token.trim().is_empty() && self.trusted_now().any(|t| t.hash == h)
    }

    /// Whether the device is still trusted.
    pub(super) fn still_trusts(&self, d: &Device) -> bool {
        match d {
            Device::Token(t) => self.trusts(t),
            Device::Key(k) => self.trusted_now().any(|t| unmask(&self.totp, &t.key) == Some(*k)),
        }
    }

    /// The trusted device that gave `given` after `TRUST_MARK`: its token, or the proof of a
    /// bound one for the exchange `binding` stands for.
    pub(super) fn device(&self, given: &str, binding: &[u8; 32]) -> Option<Device> {
        let given = given.trim();
        if given.starts_with(crate::net::TOKEN_PROOF) {
            let proves = |k: &[u8; 32]| crate::team::same(crate::net::token_proof(k, binding).as_bytes(), given.as_bytes());
            return self.trusted_now().filter_map(|t| unmask(&self.totp, &t.key)).find(proves).map(Device::Key);
        }
        // (A bound token is never given itself: whoever shows it took it on the way.)
        (!given.starts_with(crate::net::BOUND_TOKEN) && self.trusts(given)).then(|| Device::Token(given.to_string()))
    }
}

/// What a bound token's key is masked with: a new secret trusts no device of the old one.
fn key_mask(secret: &str) -> [u8; 32] {
    use sha2::Digest;
    sha2::Sha256::digest(format!("sshremote trust mask\n{secret}").as_bytes()).into()
}

fn mask(secret: &str, key: &[u8; 32]) -> String {
    let m = key_mask(secret);
    crate::sys::hex(&std::array::from_fn::<u8, 32, _>(|i| key[i] ^ m[i]))
}

fn unmask(secret: &str, kept: &str) -> Option<[u8; 32]> {
    let k: [u8; 32] = crate::sys::unhex(kept)?.try_into().ok()?;
    let m = key_mask(secret);
    (!secret.is_empty()).then(|| std::array::from_fn(|i| k[i] ^ m[i]))
}

/// Changes the settings as kept now, keeping them when `change` says so.
pub(super) fn edit(change: impl FnOnce(&mut Config) -> bool) {
    let _one = writing();
    // Settings that cannot be read now are never written over with new ones.
    let Ok(Some(mut c)) = stored() else { return };
    if change(&mut c) {
        let _ = keep(&c);
    }
}

/// Held while this process reads the settings to change them and writes them back.
static WRITING: Mutex<()> = Mutex::new(());

#[cfg(unix)]
pub(super) const LOCK: &str = ".remote-access.lock";

/// The settings held for one change, from this process's threads and other processes (two seconds at most).
pub(super) struct Writing {
    // (Let go of in this order: the other processes' lock before this process's.)
    #[cfg(unix)]
    _folder: Option<std::fs::File>,
    #[cfg(unix)]
    _person: Option<std::fs::File>,
    #[cfg(windows)]
    _machine: machine_lock::Held,
    _one: std::sync::MutexGuard<'static, ()>,
}

/// The lock beside the settings in `d`, held: made there if `mine` (this process's own folder),
/// else only someone else's plain file of their own, opened to read and waited for half a second.
#[cfg(unix)]
fn held_lock(d: &std::path::Path, mine: bool) -> Option<std::fs::File> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
    use std::os::unix::io::AsRawFd;
    // SAFETY: geteuid cannot fail.
    let root = unsafe { libc::geteuid() } == 0;
    // (Made first, so two first settings are not made at once; never by root, in a person's home.)
    if mine && !root {
        let _ = d.parent().map(std::fs::create_dir_all);
        let _ = std::fs::DirBuilder::new().mode(0o700).create(d);
    }
    // (The folder itself, not a link put in its place; root makes nothing in a folder not its own.)
    let owner = std::fs::symlink_metadata(d).ok()?.uid();
    let mine = mine && (!root || owner == 0);
    let f = std::fs::OpenOptions::new().read(true).write(mine).create(mine).mode(0o600).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC).open(d.join(LOCK)).ok()?;
    let m = f.metadata().ok()?;
    if !m.is_file() || (!mine && (m.uid() != owner || m.nlink() != 1)) {
        return None;
    }
    for _ in 0..if mine { 200 } else { 50 } {
        // SAFETY: a descriptor this owns.
        if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Some(f);
        }
        // (Held by another: waited for. A folder that cannot be locked (some network ones): not.)
        if !matches!(std::io::Error::last_os_error().raw_os_error(), Some(libc::EWOULDBLOCK | libc::EINTR)) {
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    None
}

pub(super) fn writing() -> Writing {
    let one = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    // (Where this process writes them: root running on a person's, its own folder.)
    #[cfg(unix)]
    let folder = if crate::hosts::serving_person() { crate::hosts::config_dir() } else { file().and_then(|f| f.parent().map(PathBuf::from)) }.and_then(|d| held_lock(&d, true));
    // Root on a person's settings holds their lock too, so no saving of theirs lands between its read and its notes.
    #[cfg(all(unix, not(test)))]
    let person = crate::hosts::serving_person().then(|| crate::hosts::person_dir().and_then(|d| held_lock(&d, false))).flatten();
    #[cfg(all(unix, test))]
    let person = None;
    #[cfg(not(test))]
    if crate::hosts::serving_person() {
        HELD_PERSON.with(|h| *h.borrow_mut() = Some(stored_here_as_written()));
    }
    Writing {
        _one: one,
        #[cfg(unix)]
        _folder: folder,
        #[cfg(unix)]
        _person: person,
        #[cfg(windows)]
        _machine: machine_lock::take(),
    }
}

impl Drop for Writing {
    fn drop(&mut self) {
        HELD_PERSON.with(|h| *h.borrow_mut() = None);
    }
}

// The person's settings as read when this thread, root on them, took `writing`.
thread_local!(static HELD_PERSON: std::cell::RefCell<Option<Result<Option<(Config, String)>, String>>> = const { std::cell::RefCell::new(None) });

/// The person's settings: as read when this change began, while one is under way here.
fn person_settings() -> Result<Option<(Config, String)>, String> {
    HELD_PERSON.with(|h| h.borrow().clone()).unwrap_or_else(stored_here_as_written)
}

/// Windows: the machine-wide mutex every process that changes the settings holds meanwhile.
#[cfg(windows)]
mod machine_lock {
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, LocalFree, WAIT_ABANDONED, WAIT_OBJECT_0};
    use windows_sys::Win32::Security::Authorization::{GetSecurityInfo, SE_KERNEL_OBJECT};
    use windows_sys::Win32::Security::{IsWellKnownSid, OWNER_SECURITY_INFORMATION, PSID, WinBuiltinAdministratorsSid, WinLocalSystemSid};
    use windows_sys::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};

    /// Whether the mutex's owner is SYSTEM or the administrators.
    fn made_by_admins(h: HANDLE) -> bool {
        let mut owner: PSID = std::ptr::null_mut();
        let mut sd = std::ptr::null_mut();
        // SAFETY: a handle this owns; the descriptor is freed below.
        let r = unsafe { GetSecurityInfo(h, SE_KERNEL_OBJECT, OWNER_SECURITY_INFORMATION, &mut owner, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), &mut sd) };
        if r != 0 {
            return false;
        }
        // SAFETY: `owner` points into `sd`, alive until freed.
        let ok = unsafe { IsWellKnownSid(owner, WinLocalSystemSid) != 0 || IsWellKnownSid(owner, WinBuiltinAdministratorsSid) != 0 };
        unsafe { LocalFree(sd as _) };
        ok
    }

    /// The mutexes held, let go of last first.
    pub struct Held(Vec<HANDLE>);

    impl Drop for Held {
        fn drop(&mut self) {
            for h in self.0.drain(..).rev() {
                // SAFETY: a mutex this thread holds, and its handle.
                unsafe {
                    ReleaseMutex(h);
                    CloseHandle(h);
                }
            }
        }
    }

    /// Held by the plain name (unless a squatter made it) and by one from a secret only administrators read.
    pub fn take() -> Held {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let mut held = Vec::new();
        held.extend(one(r"Global\SSHRemote-settings", until));
        let secret = super::stored().ok().flatten().map(|c| {
            use sha2::Digest;
            crate::sys::hex(&sha2::Sha256::digest(format!("sshremote settings lock {}", c.token))[..8])
        });
        if let Some(s) = secret {
            held.extend(one(&format!(r"Global\SSHRemote-settings-{s}"), until));
        }
        Held(held)
    }

    fn one(name: &str, until: std::time::Instant) -> Option<HANDLE> {
        // Only those who may change the settings may hold it.
        let sd = crate::sys::Descriptor::new("D:P(A;;GA;;;SY)(A;;GA;;;BA)").ok()?;
        let sa = sd.attributes();
        let name = crate::sys::wide(name);
        // SAFETY: valid attributes and name; the handle is closed by `Held` or here.
        let h = unsafe { CreateMutexW(&sa, 0, name.as_ptr()) };
        let there = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        drop(sd);
        if h.is_null() {
            return None;
        }
        // (One someone else made first, to hold for ever, is not waited for.)
        if there && !made_by_admins(h) {
            unsafe { CloseHandle(h) };
            return None;
        }
        let wait = until.saturating_duration_since(std::time::Instant::now()).as_millis() as u32;
        match unsafe { WaitForSingleObject(h, wait) } {
            WAIT_OBJECT_0 | WAIT_ABANDONED => Some(h),
            _ => {
                unsafe { CloseHandle(h) };
                None
            }
        }
    }
}

/// A field and those that come with it when it is changed (a new two-step secret: devices trusted under the old one go).
const WITH: &[(&str, &[&str])] = &[("one_time", &["one_time_spent", "one_time_ended"]), ("id", &["own_id"]), ("totp", &["trusted"])];

/// Keeps only what a copy changed from `was` to `now`, on the settings as kept now (whole without `was`).
pub fn save_changes(was: Option<&Config>, now: &Config) -> Result<(), String> {
    let _one = writing();
    let whole = || {
        let mut c = now.clone();
        tidy(&mut c);
        keep(&c)
    };
    let Some(was) = was else { return whole() };
    let Some(kept) = stored()? else { return whole() };
    let (was, now) = (was.to_json(), now.to_json());
    let changed = |k: &str| was.get(k) != now.get(k);
    let kept_json = kept.to_json();
    let mut out = kept_json.clone();
    if let (Some(out), Some(fields)) = (out.as_object_mut(), now.as_object()) {
        for (k, v) in fields {
            let led = WITH.iter().any(|(lead, with)| with.contains(&k.as_str()) && changed(lead));
            if led {
                out.insert(k.clone(), v.clone());
            } else if changed(k) {
                // (A list of devices: what this one took off or added, not its whole old list.)
                let merged = LISTS.iter().find(|(f, ..)| f == k).and_then(|(_, by, all)| merged_list(&was[k.as_str()], v, &kept_json[k.as_str()], by, *all));
                out.insert(k.clone(), merged.unwrap_or_else(|| v.clone()));
            }
        }
    }
    let mut c = Config::from_json(&out).ok_or(n!("the remote access settings are damaged"))?;
    tidy(&mut c);
    keep(&c)
}

/// No devices of IDs not on the list, and the main relay not also one of the others.
fn tidy(c: &mut Config) {
    keep_listed_devices(c);
    let relay = crate::computers::relay_name(&c.relay);
    c.relays.retain(|r| crate::computers::relay_name(r) != relay);
}

/// Lists of devices: each entry known by these fields, and whether emptied means all forgotten.
const LISTS: &[(&str, &[&str], bool)] = &[("trusted", &["hash"], true), ("id_keys", &["id", "key"], false)];

/// `kept`, less what `was` had and `now` has not, plus what `now` has and `was` had not (each known by `by`).
fn merged_list(was: &serde_json::Value, now: &serde_json::Value, kept: &serde_json::Value, by: &[&str], all: bool) -> Option<serde_json::Value> {
    let key = |e: &serde_json::Value| by.iter().map(|f| e.get(f).cloned()).collect::<Vec<_>>();
    let (was, now, kept) = (was.as_array()?, now.as_array()?, kept.as_array()?);
    // ("Forget them": all of them, those trusted meanwhile too.)
    if all && now.is_empty() && !was.is_empty() {
        return Some(serde_json::Value::Array(Vec::new()));
    }
    let has = |l: &[serde_json::Value], e: &serde_json::Value| l.iter().any(|x| key(x) == key(e));
    let mut out: Vec<serde_json::Value> = kept.iter().filter(|e| !has(was, e) || has(now, e)).cloned().collect();
    let added: Vec<serde_json::Value> = now.iter().filter(|e| !has(was, e) && !has(&out, e)).cloned().collect();
    out.extend(added);
    Some(serde_json::Value::Array(out))
}

/// Changes the kept settings by `change`, on what is kept now.
pub fn update(change: impl FnOnce(&mut Config)) -> Result<(), String> {
    let _one = writing();
    let mut c = stored()?.ok_or(n!("remote access is not set up"))?;
    change(&mut c);
    tidy(&mut c);
    keep(&c)
}

/// Keeps `c` as the settings when there are none yet; the settings kept, either way.
pub fn create(c: &Config) -> Result<Config, String> {
    let _one = writing();
    if let Some(kept) = stored()? {
        return Ok(kept);
    }
    keep(c)?;
    Ok(c.clone())
}

/// Whether `t` is the device.
fn is_device(t: &Trusted, d: &Device, secret: &str) -> bool {
    match d {
        Device::Token(token) => t.hash == token_hash(secret, token),
        Device::Key(k) => unmask(secret, &t.key) == Some(*k),
    }
}

/// Trusts the device given `token` from now on (it gave a code of `secret`, if still the one).
pub(super) fn trust_device(token: &str, from: &str, secret: &str) {
    edit(|c| {
        if c.totp.is_empty() || c.totp != secret {
            return false;
        }
        c.trusted.retain(Trusted::current);
        while c.trusted.len() >= TRUST_MOST {
            let i = c.trusted.iter().position(|t| t.used == 0).unwrap_or(0);
            c.trusted.remove(i);
        }
        let key = mask(&c.totp, &crate::net::trust_key(token));
        c.trusted.push(Trusted { hash: token_hash(&c.totp, token), at: crate::sys::now_secs(), used: 0, from: from.to_string(), key });
        true
    });
}

/// Notes that the device came in now.
pub(super) fn trusted_came(d: &Device) {
    edit(|c| {
        let secret = c.totp.clone();
        c.trusted.iter_mut().find(|t| is_device(t, d, &secret)).map(|t| t.used = crate::sys::now_secs()).is_some()
    });
}

/// Which passwords remote access takes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Passwords {
    /// Only the lasting password (the one before one-time passwords, and still the default for it).
    Lasting,
    /// Only the one-time password: nobody comes back later with what they were told once.
    OneTime,
    /// Either.
    Both,
}

impl Passwords {
    pub const ALL: [Passwords; 3] = [Passwords::Lasting, Passwords::OneTime, Passwords::Both];

    pub fn word(self) -> &'static str {
        match self {
            Passwords::Lasting => "lasting",
            Passwords::OneTime => "one-time",
            Passwords::Both => "both",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Passwords::Lasting => n!("Lasting"),
            Passwords::OneTime => n!("One-time"),
            Passwords::Both => n!("Both"),
        }
    }

    pub(super) fn from_word(w: &str) -> Option<Passwords> {
        Passwords::ALL.into_iter().find(|p| p.word() == w)
    }

    pub fn lasting(self) -> bool {
        self != Passwords::OneTime
    }

    pub fn one_time(self) -> bool {
        self != Passwords::Lasting
    }
}

impl Config {
    pub(super) fn to_json(&self) -> serde_json::Value {
        serde_json::json!({ "id": self.id, "token": self.token, "password": self.password, "relay": self.relay, "enabled": self.enabled, "ask": self.ask, "allow": self.allow, "lan": self.lan, "direct": self.direct, "punch": self.punch, "totp": self.totp, "passwords": self.passwords.word(), "one_time": self.one_time, "one_time_spent": self.one_time_spent, "one_time_ended": self.one_time_ended, "saved": self.saved, "requests": self.requests, "from": self.from, "relay_key": self.relay_key, "relays": self.relays, "relay_keys": self.relay_keys, "cameras": self.cameras, "idle": self.idle, "trusted": self.trusted.iter().map(Trusted::json).collect::<Vec<_>>(), "proxy": self.proxy, "record": self.record, "ids": self.ids, "id_keys": self.id_keys.iter().map(|(i, k, at)| serde_json::json!({ "id": i, "key": k, "at": at })).collect::<Vec<_>>(), "auto_update": self.auto_update, "clip_way": self.clip_way, "files_way": self.files_way, "plain_wallpaper": self.plain_wallpaper, "headless": self.headless, "own_id": self.own_id, "team": self.team })
    }

    /// The rights and whether to ask, as the agent takes them (`--grant`).
    pub fn grant(&self) -> u8 {
        (self.allow & crate::grant::ALL) | if self.ask { crate::grant::ASK } else { 0 }
    }

    pub(super) fn from_json(v: &serde_json::Value) -> Option<Config> {
        let s = |k: &str| v.get(k).and_then(|x| x.as_str()).map(str::to_string);
        let one_time = s("one_time").filter(|p| crate::net::looks_one_time(p));
        Some(Config {
            id: s("id")?,
            token: s("token")?,
            password: s("password")?,
            relay: s("relay").filter(|r| !r.trim().is_empty()).map(|r| crate::computers::relay_name(&r)).unwrap_or_else(default_relay),
            enabled: v.get("enabled").and_then(|x| x.as_bool()).unwrap_or(false),
            ask: v.get("ask").and_then(|x| x.as_bool()).unwrap_or(false),
            allow: v.get("allow").and_then(|x| x.as_u64()).map_or(crate::grant::ALL, |a| a as u8 & crate::grant::ALL),
            lan: v.get("lan").and_then(|x| x.as_bool()).unwrap_or(true),
            // Off unless chosen, as a port open to the network is.
            direct: v.get("direct").and_then(|x| x.as_bool()).unwrap_or(false),
            // On, as with other remote desktops: it moves only sealed traffic, after the password.
            punch: v.get("punch").and_then(|x| x.as_bool()).unwrap_or(true),
            totp: s("totp").unwrap_or_default(),
            // Settings from before one-time passwords keep taking the lasting one alone.
            passwords: s("passwords").and_then(|w| Passwords::from_word(&w)).unwrap_or(Passwords::Lasting),
            // (One made anew here was used by nobody.)
            one_time_spent: one_time.is_some() && v.get("one_time_spent").and_then(|x| x.as_bool()).unwrap_or(false),
            one_time_ended: if one_time.is_some() { v.get("one_time_ended").and_then(|x| x.as_u64()).unwrap_or(0) } else { 0 },
            saved: v.get("saved").and_then(|x| x.as_u64()).unwrap_or(0),
            one_time: one_time.unwrap_or_else(crate::net::new_one_time),
            // Off unless chosen: anyone with the ID could ask.
            requests: v.get("requests").and_then(|x| x.as_bool()).unwrap_or(false),
            from: s("from").unwrap_or_default(),
            relay_key: s("relay_key").unwrap_or_default(),
            relays: v.get("relays").and_then(|x| x.as_array()).map(|a| a.iter().filter_map(|r| r.as_str()).map(crate::computers::relay_name).filter(|r| !r.is_empty()).take(8).collect()).unwrap_or_default(),
            relay_keys: s("relay_keys").unwrap_or_default(),
            cameras: v.get("cameras").and_then(|x| x.as_bool()).unwrap_or(false),
            idle: v.get("idle").and_then(|x| x.as_u64()).unwrap_or(0) as u32,
            trusted: v.get("trusted").and_then(|x| x.as_array()).map(|a| a.iter().filter_map(Trusted::from_json).collect()).unwrap_or_default(),
            proxy: s("proxy").unwrap_or_default(),
            // Off unless chosen.
            record: v.get("record").and_then(|x| x.as_bool()).unwrap_or(false),
            ids: s("ids").unwrap_or_default(),
            id_keys: v
                .get("id_keys")
                .and_then(|x| x.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|k| Some((k.get("id")?.as_str()?.to_string(), k.get("key")?.as_str()?.to_string(), k.get("at").and_then(|x| x.as_u64()).unwrap_or(0))))
                        .collect()
                })
                .unwrap_or_default(),
            team: v.get("team").filter(|t| t.is_object()).cloned().unwrap_or_default(),
            // On unless turned off: a computer nobody sits at would stay on an old release.
            auto_update: v.get("auto_update").and_then(|x| x.as_bool()).unwrap_or(true),
            clip_way: v.get("clip_way").and_then(|x| x.as_u64()).filter(|w| *w <= 2).unwrap_or(0) as u8,
            files_way: v.get("files_way").and_then(|x| x.as_u64()).filter(|w| *w <= 2).unwrap_or(0) as u8,
            plain_wallpaper: v.get("plain_wallpaper").and_then(|x| x.as_bool()).unwrap_or(false),
            headless: v.get("headless").and_then(|x| x.as_bool()).unwrap_or(true),
            own_id: v.get("own_id").and_then(|x| x.as_bool()).unwrap_or(false),
        })
    }
}

pub(super) fn default_relay() -> String {
    DEFAULT_RELAY.into()
}

pub fn new_id() -> String {
    // Nine digits, not starting with 0, to read out and type.
    let b = random(9);
    let mut s: String = b.iter().map(|x| char::from(b'0' + x % 10)).collect();
    if s.starts_with('0') {
        s.replace_range(0..1, "1");
    }
    s
}

/// Eight letters and digits without the ones that are read wrong (0 O 1 l I).
pub fn new_password() -> String {
    const SET: &[u8] = b"abcdefghijkmnpqrstuvwxyz23456789";
    random(8).iter().map(|x| SET[*x as usize % SET.len()] as char).collect()
}

/// Where the settings are on Unix: the user's settings folder, readable by the user only.
#[cfg(any(not(windows), test))]
pub fn file() -> Option<PathBuf> {
    #[cfg(test)]
    if let Some(d) = TEST_DIR.with(|d| d.borrow().clone()) {
        return Some(d.join("remote-access.json"));
    }
    // (The person's, also for root running on them, which only reads it: `login_changes`.)
    crate::hosts::person_dir().map(|d| d.join("remote-access.json"))
}

#[cfg(test)]
thread_local!(pub static TEST_DIR: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) });

/// On Windows the settings are a value under HKLM\SOFTWARE\sshremote: only administrators can
/// write there, so a standard user cannot plant settings the service (SYSTEM) would trust.
#[cfg(all(windows, not(test)))]
mod machine {
    use crate::sys::wide;
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, REG_SZ, RRF_RT_REG_SZ, RegGetValueW};

    const KEY: &str = r"SOFTWARE\sshremote";
    const VALUE: &str = "RemoteAccess";

    /// The stored text; `Ok(None)` when there is none yet.
    pub fn read() -> Result<Option<String>, String> {
        let (key, value) = (wide(KEY), wide(VALUE));
        let mut len: u32 = 0;
        let r = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, key.as_ptr(), value.as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), std::ptr::null_mut(), &mut len) };
        if r == 2 {
            return Ok(None);
        }
        if r == 5 {
            return Err(n!("only administrators can see them (they hold the password)").into());
        }
        if r != 0 {
            return Err(crate::lang::fill(n!("the remote access settings could not be read (error {})"), &[&r]));
        }
        let mut buf = vec![0u16; len as usize / 2 + 1];
        let r = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, key.as_ptr(), value.as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), buf.as_mut_ptr() as _, &mut len) };
        if r != 0 {
            return Err(crate::lang::fill(n!("the remote access settings could not be read (error {})"), &[&r]));
        }
        let n = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
        Ok(Some(String::from_utf16_lossy(&buf[..n])))
    }

    /// Writes the settings under a key only Administrators and SYSTEM may open: it holds the
    /// password, which no standard user should read.
    pub fn write(text: &str) -> Result<(), String> {
        use windows_sys::Win32::Security::{DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION};
        use windows_sys::Win32::System::Registry::{HKEY, KEY_ALL_ACCESS, REG_OPTION_NON_VOLATILE, RegCloseKey, RegCreateKeyExW, RegSetKeySecurity, RegSetValueExW};
        let (key, value, data) = (wide(KEY), wide(VALUE), wide(text));
        let sd = crate::sys::Descriptor::new("D:P(A;OICI;KA;;;BA)(A;OICI;KA;;;SY)").map_err(|_| n!("the settings' permissions could not be made"))?;
        let mut h: HKEY = std::ptr::null_mut();
        let r = unsafe {
            RegCreateKeyExW(HKEY_LOCAL_MACHINE, key.as_ptr(), 0, std::ptr::null(), REG_OPTION_NON_VOLATILE, KEY_ALL_ACCESS, std::ptr::null(), &mut h, std::ptr::null_mut())
        };
        let result = if r != 0 {
            Err(r)
        } else {
            // Also for a key an earlier version made with the permissions HKLM\SOFTWARE hands down.
            let r = unsafe { RegSetKeySecurity(h, DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION, sd.raw()) };
            let r = if r == 0 { unsafe { RegSetValueExW(h, value.as_ptr(), 0, REG_SZ, data.as_ptr() as _, (data.len() * 2) as u32) } } else { r };
            unsafe { RegCloseKey(h) };
            if r == 0 { Ok(()) } else { Err(r) }
        };
        drop(sd);
        result.map_err(|e| match e {
            5 => n!("Changing remote access needs administrator rights").to_string(),
            e => crate::lang::fill(n!("the remote access settings could not be saved (error {})"), &[&e]),
        })
    }
}

/// The stored settings, with what root changed in them at the login screen: `Ok(None)` when there
/// are none yet, `Err` when they cannot be read.
pub fn stored() -> Result<Option<Config>, String> {
    #[cfg_attr(test, allow(unused_mut))]
    #[cfg_attr(test, allow(unused_variables))]
    let Some((mut c, written)) = person_settings()? else { return Ok(None) };
    #[cfg(not(test))]
    if let Some(changes) = read_notes() {
        let with = with_login_changes(&c, &written, &changes);
        // (Taken only as settings: an ID root noted that is none is not.)
        if valid_id(&with.id) {
            c = with;
        }
    }
    Ok(Some(c))
}

/// What root may change in a person's settings it runs on (the login screen's copy), each with
/// the fields whose value it was changed from, and those it changes: noted in its own folder.
const LOGIN_FIELDS: &[(&[&str], &[&str])] = &[
    // (A one-time password used: noted, never a new one, which only the person's copy makes.)
    (&["one_time", "one_time_spent", "one_time_ended"], &["one_time_spent", "one_time_ended"]),
    (&["trusted"], &["trusted"]),
    (&["id_keys"], &["id_keys"]),
    // (The team's move to another relay too.)
    // (A new ID for one another computer has, as the relay says.)
    (&["id", "own_id"], &["id", "own_id"]),
    (&["relay"], &["relay"]),
    (&["relays"], &["relays"]),
    (&["relay_key"], &["relay_key"]),
    (&["relay_keys"], &["relay_keys"]),
    (&["team"], &["team"]),
];

/// Root's notes as they are now.
#[cfg(not(test))]
fn read_notes() -> Option<serde_json::Value> {
    use std::io::Read;
    let mut text = String::new();
    crate::sys::open_own(&login_changes_file()?, false).ok()?.take(1 << 20).read_to_string(&mut text).ok()?;
    serde_json::from_str(&text).ok()
}

/// `theirs` with root's own changes (from `p` to `n`) put on it: a list entry by entry, and the
/// one-time notes only for the password they were about.
#[cfg_attr(not(unix), allow(dead_code))]
pub(super) fn rebased(theirs: &Config, p: &serde_json::Value, n: &serde_json::Value) -> Option<Config> {
    let mut redone = theirs.to_json();
    for (base, fields) in LOGIN_FIELDS {
        if base[0] == "one_time" && redone["one_time"] != p["one_time"] {
            continue;
        }
        for f in *fields {
            if p[*f] == n[*f] {
                continue;
            }
            // (A list: what root added or took away; a value they changed since: theirs stays.)
            match LISTS.iter().find(|(l, ..)| l == f) {
                Some((_, by, all)) => redone[*f] = merged_list(&p[*f], &n[*f], &redone[*f], by, *all).unwrap_or_else(|| redone[*f].clone()),
                None if redone[*f] == p[*f] => redone[*f] = n[*f].clone(),
                None => {}
            }
        }
    }
    Config::from_json(&redone)
}

/// Where root notes what it changed: in its own folder for the person (`hosts::login_dir`).
#[cfg(not(test))]
fn login_changes_file() -> Option<PathBuf> {
    let dir = if crate::hosts::serving_person() { crate::hosts::config_dir() } else { crate::hosts::login_dir() };
    dir.map(|d| d.join("login-changes.json"))
}

/// A checksum of the values of `fields` in `v`.
fn base_of(v: &serde_json::Value, fields: &[&str]) -> String {
    use sha2::Digest;
    let values: Vec<&serde_json::Value> = fields.iter().map(|f| &v[*f]).collect();
    crate::sys::hex(&sha2::Sha256::digest(serde_json::to_vec(&values).unwrap_or_default())[..12])
}

/// What `now` changed from the person's own settings `person`, in the fields root may change
/// (the team without its key, which root has no need to note).
#[cfg_attr(not(unix), allow(dead_code))]
pub(super) fn login_changes(person: &Config, written: &str, now: &Config) -> serde_json::Value {
    let mut out = login_changes_of(person, now);
    // (Against their settings as written: once they save, root's notes (kept in that) stand no more.)
    if let Some(o) = out.as_object_mut() {
        o.insert("of".into(), serde_json::json!(written));
    }
    out
}

#[cfg_attr(not(unix), allow(dead_code))]
fn login_changes_of(person: &Config, now: &Config) -> serde_json::Value {
    // (A new one-time password is the person's copy's to make: this one is noted as used.)
    let mut now = now.clone();
    if now.one_time != person.one_time {
        (now.one_time, now.one_time_spent, now.one_time_ended) = (person.one_time.clone(), true, crate::sys::now_secs());
    }
    let (p, n) = (person.to_json(), now.to_json());
    let mut out = serde_json::Map::new();
    for (base, changed) in LOGIN_FIELDS {
        if changed.iter().all(|f| p[*f] == n[*f]) {
            continue;
        }
        let mut value: serde_json::Map<String, serde_json::Value> = changed.iter().map(|f| (f.to_string(), n[*f].clone())).collect();
        if let Some(team) = value.get_mut("team").and_then(|t| t.as_object_mut()) {
            team.remove("key");
        }
        out.insert(base[0].to_string(), serde_json::json!({ "base": base_of(&p, base), "value": value }));
    }
    serde_json::Value::Object(out)
}

/// `person`'s settings with what root changed in them, where theirs is still what root changed.
pub(super) fn with_login_changes(person: &Config, written: &str, changes: &serde_json::Value) -> Config {
    let p = person.to_json();
    if changes["of"].as_str() != Some(written) {
        return person.clone();
    }
    let mut out = p.clone();
    for (base, fields) in LOGIN_FIELDS {
        let Some(change) = changes.get(base[0]).filter(|c| c["base"].as_str() == Some(base_of(&p, base).as_str())) else { continue };
        for f in *fields {
            if let Some(v) = change["value"].get(*f) {
                out[*f] = v.clone();
            }
        }
        // (The team's key stays the person's.)
        if base[0] == "team" && out["team"].is_object() {
            out["team"]["key"] = p["team"]["key"].clone();
        }
    }
    Config::from_json(&out).unwrap_or_else(|| person.clone())
}

/// Root running on a person's settings: what it changed, noted in its own folder, theirs untouched.
#[cfg(all(unix, not(test)))]
fn note_login_changes(now: &Config) -> Result<(), String> {
    // (Against theirs as root read it: a change of theirs since is not undone.)
    let (person, written) = person_settings()?.ok_or(n!("remote access is not set up"))?;
    // What root may not change on them is said, never left out unsaid.
    let (p, n) = (person.to_json(), now.to_json());
    let noted: Vec<&str> = LOGIN_FIELDS.iter().flat_map(|(_, f)| f.iter().copied()).chain(["one_time"]).collect();
    let other: Vec<&String> = n.as_object().into_iter().flat_map(|o| o.keys()).filter(|k| !noted.contains(&k.as_str()) && p.get(k.as_str()) != n.get(k.as_str())).collect();
    if !other.is_empty() {
        return Err(format!("as root on another person's settings, these stay theirs to change: {}", other.iter().map(|k| k.as_str()).collect::<Vec<_>>().join(", ")));
    }
    // A saving of theirs that came meanwhile (their lock was not to be had): root's own changes
    // are noted again on what they saved, a few times at most.
    let mut against = written;
    let mut notes = login_changes(&person, &against, now);
    for round in 0..4 {
        write_notes(&notes)?;
        if round == 3 {
            break;
        }
        let Some((theirs, now_written)) = stored_here_as_written()? else { break };
        if now_written == against {
            break;
        }
        let Some(redone) = rebased(&theirs, &p, &n) else { break };
        notes = login_changes(&theirs, &now_written, &redone);
        against = now_written;
    }
    Ok(())
}

/// Root's notes put in place whole: the person's to read and nobody else's, already so before.
#[cfg(all(unix, not(test)))]
fn write_notes(notes: &serde_json::Value) -> Result<(), String> {
    write_for_person(&login_changes_file().ok_or(n!("no settings folder"))?, notes.to_string().as_bytes())
}

/// A file of root's own folder put in place whole, the person's to read and nobody else's.
#[cfg(all(unix, not(test)))]
pub(super) fn write_for_person(f: &std::path::Path, data: &[u8]) -> Result<(), String> {
    let tmp = f.with_extension(format!("{}.new", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let written = (|| {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut h = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).custom_flags(libc::O_NOFOLLOW).open(&tmp)?;
        h.write_all(data)?;
        if let Some(uid) = crate::hosts::person_uid() {
            std::os::unix::fs::fchown(&h, Some(uid), None)?;
        }
        h.sync_all()?;
        std::fs::rename(&tmp, f)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written.map_err(|e| format!("{}: {e}", f.display()))
}

/// The settings as kept in the person's own folder (or the machine's, on Windows).
fn stored_here() -> Result<Option<Config>, String> {
    Ok(stored_here_as_written()?.map(|(c, _)| c))
}

/// `stored_here`, with a checksum of the text as written (what root's notes are taken against:
/// a parse makes some values anew, such as a one-time password older settings lack).
fn stored_here_as_written() -> Result<Option<(Config, String)>, String> {
    #[cfg(all(windows, not(test)))]
    let text = machine::read()?;
    #[cfg(any(not(windows), test))]
    let text = match file() {
        // (Root reads the person's as itself only, no link or pipe they put there; they read theirs as they keep it.)
        Some(f) if f.exists() => Some(if crate::hosts::serving_person() { read_own(&f) } else { std::fs::read_to_string(&f) }.map_err(|e| format!("{}: {e}", f.display()))?),
        _ => None,
    };
    let Some(text) = text else { return Ok(None) };
    let v: serde_json::Value = serde_json::from_str(&text).map_err(|e| crate::lang::fill(n!("the remote access settings are damaged: {}"), &[&e]))?;
    let c = Config::from_json(&v).filter(|c| valid_id(&c.id)).ok_or_else(|| String::from(n!("the remote access settings are damaged")))?;
    Ok(Some((c, written_as(&text))))
}

/// The settings file as itself (no link, no pipe), and no more of it than settings take.
#[cfg(any(not(windows), test))]
fn read_own(f: &std::path::Path) -> std::io::Result<String> {
    use std::io::Read;
    let mut text = String::new();
    crate::sys::open_own(f, false)?.take(1 << 20).read_to_string(&mut text)?;
    Ok(text)
}

/// A checksum of settings as written.
fn written_as(text: &str) -> String {
    use sha2::Digest;
    crate::sys::hex(&sha2::Sha256::digest(text.as_bytes())[..12])
}

/// When [`recent`] last read the settings, from where, and what it found.
static RECENT: Mutex<Option<(std::time::Instant, Option<PathBuf>, Option<Config>)>> = Mutex::new(None);

/// [`recent`] with the team's policy over it: what remote access acts on (the window shows and
/// keeps the computer's own settings).
pub fn effective() -> Option<Config> {
    recent().map(with_policy)
}

/// [`stored`] for the loops that wait on it: read again at most once a second, however often
/// they ask (a burst of calls or of network questions included).
pub fn recent() -> Option<Config> {
    // Windows keeps them in one place for the whole machine.
    #[cfg(all(windows, not(test)))]
    let path: Option<PathBuf> = None;
    #[cfg(any(not(windows), test))]
    let path = file();
    let mut last = RECENT.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, from, c)) = &*last
        && at.elapsed() < Duration::from_secs(1)
        && *from == path
    {
        return c.clone();
    }
    let c = stored().ok().flatten();
    *last = Some((std::time::Instant::now(), path, c.clone()));
    c
}

/// New settings, not yet kept.
pub fn fresh() -> Config {
    Config {
        id: new_id(),
        token: hex(&random(16)),
        password: new_password(),
        relay: default_relay(),
        enabled: false,
        ask: false,
        allow: crate::grant::ALL,
        lan: true,
        direct: false,
        punch: true,
        totp: String::new(),
        // As other remote desktops start: a one-time password beside the lasting one.
        passwords: Passwords::Both,
        one_time: crate::net::new_one_time(),
        one_time_spent: false,
        one_time_ended: 0,
        saved: 0,
        requests: false,
        from: String::new(),
        relay_key: String::new(),
        relays: Vec::new(),
        relay_keys: String::new(),
        cameras: false,
        idle: 0,
        trusted: Vec::new(),
        proxy: String::new(),
        record: false,
        ids: String::new(),
        id_keys: Vec::new(),
        auto_update: true,
        clip_way: 0,
        files_way: 0,
        plain_wallpaper: false,
        headless: true,
        own_id: false,
        team: serde_json::Value::Null,
    }
}

/// The stored settings, or new ones (off) when there are none or they cannot be read.
pub fn load() -> Config {
    stored().ok().flatten().unwrap_or_else(fresh)
}

/// The relay this computer uses, to reach others by ID through it too.
pub fn relay() -> String {
    stored().ok().flatten().map_or_else(default_relay, |c| c.relay)
}

/// macOS: what the login window's copy of remote access (run as root there, with the settings of
/// the person who set it up) writes is handed to that person, who could not read or change it
/// otherwise.
pub(crate) fn hand_back(p: &std::path::Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid cannot fail.
        if unsafe { libc::geteuid() } != 0 {
            return;
        }
        // The file itself, opened as itself: a link put in its place is not followed.
        if let Some(owner) = crate::hosts::config_dir().and_then(|d| std::fs::metadata(d).ok())
            && owner.uid() != 0
            && let Ok(f) = crate::sys::open_own(p, false)
        {
            let _ = std::os::unix::fs::fchown(&f, Some(owner.uid()), Some(owner.gid()));
        }
    }
    let _ = p;
}

/// Keeps `c` as the settings, whole (tests).
#[cfg(test)]
pub fn save(c: &Config) -> Result<(), String> {
    let _one = writing();
    keep(c)
}

fn keep(c: &Config) -> Result<(), String> {
    // The team is changed by `set_team` alone: a window's older copy of the settings keeps it.
    let mut c = c.clone();
    if let Ok(Some(now)) = stored() {
        c.team = now.team;
    }
    write_config(&c)
}

/// Joins this computer's settings to a team (`team::client`), or out of one with null.
pub fn set_team(team: serde_json::Value) -> Result<(), String> {
    let _one = writing();
    let mut c = stored()?.unwrap_or_else(fresh);
    c.team = team;
    write_config(&c)
}

fn write_config(c: &Config) -> Result<(), String> {
    if c.password.trim().chars().count() < 8 {
        return Err(n!("The password needs at least 8 characters").into());
    }
    #[cfg(all(unix, not(test)))]
    if crate::hosts::serving_person() {
        let done = note_login_changes(c);
        *RECENT.lock().unwrap_or_else(|e| e.into_inner()) = None;
        return done;
    }
    let mut c = c.clone();
    c.saved = stored_here().ok().flatten().map_or(0, |k| k.saved).max(c.saved) + 1;
    let text = serde_json::to_string_pretty(&c.to_json()).map_err(|e| e.to_string())?;
    let done = write_settings(&text);
    // The loops that wait on the settings see these at once.
    *RECENT.lock().unwrap_or_else(|e| e.into_inner()) = None;
    done
}

fn write_settings(text: &str) -> Result<(), String> {
    #[cfg(all(windows, not(test)))]
    return machine::write(text);
    #[cfg(any(not(windows), test))]
    {
        let f = file().ok_or(n!("no settings folder"))?;
        if let Some(d) = f.parent() {
            std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
        }
        // Readable by its user only: it holds the password.
        crate::sys::write_whole(&f, text.as_bytes(), true, true).map_err(|e| format!("{}: {e}", f.display()))?;
        hand_back(&f);
        Ok(())
    }
}

/// An ID a person chose: as `valid_id`, and not starting with 0 (as the relay keeps it). The relay
/// says whether another computer has it already.
pub fn own_id_ok(id: &str) -> bool {
    valid_id(id) && !id.starts_with('0')
}

pub fn valid_id(id: &str) -> bool {
    (6..=12).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit())
}

/// A viewer's address for an ID: `sshremote://ID@relay`.
pub fn address(id: &str, relay: &str) -> String {
    format!("sshremote://{}@{}", id.trim().replace(' ', ""), crate::computers::relay_name(relay))
}
