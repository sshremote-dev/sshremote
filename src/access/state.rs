//! How remote access is doing, who is in now and who came in lately, and ending a viewer's
//! session from another process.

use super::*;

/// How remote access is doing, for the window.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum State {
    #[default]
    Off,
    Connecting,
    Online,
    /// A viewer is connected now (how many).
    InUse(u32),
    Failed(String),
}

pub(super) static STATE: Mutex<Option<State>> = Mutex::new(None);
pub(super) static VIEWERS: AtomicU32 = AtomicU32::new(0);

pub(super) fn set_state(s: State) {
    *STATE.lock().unwrap_or_else(|e| e.into_inner()) = Some(s);
}

/// This process's own remote access, when it runs one: in use for as long as a viewer is served,
/// whatever the line to the relay is doing.
pub fn state() -> State {
    let n = VIEWERS.load(Ordering::Relaxed);
    let s = STATE.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default();
    if n > 0 { State::InUse(n) } else { s }
}

/// The viewers being served: a number, what let them in, and their connection, so a change of
/// those settings (off, a new password, ID or relay, requests or that password kind off, their
/// address no longer listed) ends them too.
pub(super) static SESSIONS: Mutex<Vec<(u64, Welcome, crate::net::Ender)>> = Mutex::new(Vec::new());

/// When each viewer came in, by its number, in seconds since 1970.
pub(super) static SINCE: Mutex<Vec<(u64, u64)>> = Mutex::new(Vec::new());

/// What remote access shows to anyone at this computer, its secrets left out: for the icon in the
/// notification area, which runs without the rights to read the settings (`service`).
pub fn public_state() -> serde_json::Value {
    let c = load();
    let state = match state() {
        State::Off => "off".to_string(),
        State::Connecting => "connecting".to_string(),
        State::Online => "online".to_string(),
        State::InUse(n) => format!("in use by {n}"),
        State::Failed(why) => why,
    };
    serde_json::json!({
        "enabled": c.enabled, "id": c.id, "relay": c.relay, "ask": c.ask, "allow": c.allow, "punch": c.punch,
        "lan": c.lan, "direct": c.direct, "two_step": !c.totp.is_empty(), "passwords": c.passwords.word(), "requests": c.requests, "state": state, "viewers": viewers().iter().map(Viewer::json).collect::<Vec<_>>(),
        "team": crate::team::client::public(&c.team),
    })
}

/// Where remote access run by the service says how it stands (`public_state`), for the icon in
/// the notification area: under ProgramData on Windows (every user reads it, only the service
/// writes it), in the user's runtime folder elsewhere.
pub fn state_file() -> Option<PathBuf> {
    #[cfg(windows)]
    return Some(PathBuf::from(std::env::var_os("ProgramData")?).join("SSH Remote").join("state.json"));
    #[cfg(not(windows))]
    {
        let base = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).or_else(crate::hosts::config_dir)?;
        Some(base.join("sshremote-state.json"))
    }
}

/// Remote access as the service tells anyone at this computer (`public_state`): all a window
/// without the rights to read the settings, and the icon in the notification area, go by.
#[derive(Clone, Debug, PartialEq)]
pub struct Told {
    pub enabled: bool,
    pub id: String,
    pub relay: String,
    pub state: State,
    /// Asked first, straight through the routers, found on this network, straight in from it,
    /// asking without a password.
    pub settings: [bool; 5],
    pub viewers: Vec<Viewer>,
}

impl Told {
    pub(super) fn from_json(v: &serde_json::Value) -> Option<Told> {
        let on = |k: &str| v.get(k).and_then(|x| x.as_bool()).unwrap_or(false);
        let text = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
        let state = match text("state").as_str() {
            "off" | "" => State::Off,
            "connecting" => State::Connecting,
            "online" => State::Online,
            s => match s.strip_prefix("in use by ").and_then(|n| n.parse().ok()) {
                Some(n) => State::InUse(n),
                None => State::Failed(s.to_string()),
            },
        };
        let viewers = v.get("viewers").and_then(|x| x.as_array()).map(|a| a.iter().filter_map(Viewer::from_json).collect()).unwrap_or_default();
        let settings = [on("ask"), on("punch"), on("lan"), on("direct"), on("requests")];
        Some(Told { enabled: on("enabled"), id: text("id"), relay: text("relay"), state, settings, viewers }).filter(|t| valid_id(&t.id))
    }
}

/// What the service last told (`state_file`).
pub fn told() -> Option<Told> {
    let text = std::fs::read_to_string(state_file()?).ok()?;
    Told::from_json(&serde_json::from_str(&text).ok()?)
}

/// Writes `public_state` to `state_file` when it is not what `said` holds.
pub fn publish_state(said: &mut String) {
    let now = public_state().to_string();
    if now == *said {
        return;
    }
    let Some(f) = state_file() else { return };
    #[cfg(windows)]
    if !shared_folder_ready() {
        return;
    }
    #[cfg(not(windows))]
    let _ = f.parent().map(std::fs::create_dir_all);
    if crate::sys::write_whole(&f, now.as_bytes(), false, false).is_ok() {
        hand_back(&f);
        *said = now;
    }
}

/// How many viewers this program serves by ID now (remote access run inside the app).
pub fn viewers_here() -> usize {
    SESSIONS.lock().unwrap_or_else(|e| e.into_inner()).len()
}

/// A viewer connected by the ID, as anyone at this computer may see it: its number, when it came
/// in (seconds since 1970), and where it is when its session went straight past the relay.
#[derive(Clone, Debug, PartialEq)]
pub struct Viewer {
    pub n: u64,
    pub since: u64,
    pub straight: Option<String>,
}

impl Viewer {
    /// "connected 5 min ago, through the relay", or "..., straight from 203.0.113.7".
    pub fn describe(&self) -> String {
        let ago = crate::hosts::ago(self.since);
        match &self.straight {
            Some(a) => t!("connected {}, straight from {}", ago, a.rsplit_once(':').map_or(a.as_str(), |(h, _)| h).trim_matches(['[', ']'])),
            None => t!("connected {}, through the relay", ago),
        }
    }

    fn json(&self) -> serde_json::Value {
        serde_json::json!({ "n": self.n, "since": self.since, "straight": self.straight })
    }

    fn from_json(v: &serde_json::Value) -> Option<Viewer> {
        Some(Viewer { n: v.get("n")?.as_u64()?, since: v.get("since").and_then(|x| x.as_u64()).unwrap_or(0), straight: v.get("straight").and_then(|x| x.as_str()).map(str::to_string) })
    }
}

/// The viewers this program serves by ID now.
pub fn viewers() -> Vec<Viewer> {
    let since = SINCE.lock().unwrap_or_else(|e| e.into_inner()).clone();
    SESSIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .map(|(n, _, e)| Viewer { n: *n, since: since.iter().find(|s| s.0 == *n).map_or(0, |s| s.1), straight: e.straight().map(|a| a.to_string()) })
        .collect()
}

/// The viewers the service serves, as it last said (`state_file`).
pub fn service_viewers() -> Vec<Viewer> {
    told().map(|t| t.viewers).unwrap_or_default()
}

/// Who came in by the ID, from where, how and for how long, and who was turned away: one JSON
/// object a line. The service keeps its own beside its state, which every user reads and only it
/// writes; remote access run in the window keeps the user's.
fn visits_written() -> Option<PathBuf> {
    #[cfg(windows)]
    if crate::console_user::running_as_system() {
        return state_file().map(|f| f.with_file_name("visits.txt"));
    }
    crate::hosts::config_dir().map(|d| d.join("visits.txt"))
}

fn visit_files() -> Vec<PathBuf> {
    let mut out = Vec::new();
    #[cfg(windows)]
    out.extend(state_file().map(|f| f.with_file_name("visits.txt")));
    out.extend(crate::hosts::config_dir().map(|d| d.join("visits.txt")));
    // (Those at the login screen, which root keeps in its own folder for this person.)
    out.extend(crate::hosts::login_dir().map(|d| d.join("visits.txt")));
    out
}

/// Past this the older half of the record goes.
pub(super) const VISITS_MOST: u64 = 256 << 10;

/// The record's newer half: from the first line that starts past its middle (never inside a
/// character, which a name in another script would put there).
pub(super) fn newer_half(text: &str) -> &str {
    let half = text.len() / 2;
    text.as_bytes()[half..].iter().position(|b| *b == b'\n').map_or("", |i| &text[half + i + 1..])
}

/// The record's last stretch, however long it grew (root's at the login screen is the person's file).
pub(super) fn newest_part(t: &mut std::fs::File, len: u64) -> Option<String> {
    use std::io::Seek;
    let from = len.saturating_sub(VISITS_MOST * 4);
    t.seek(std::io::SeekFrom::Start(from)).ok()?;
    let mut bytes = Vec::new();
    t.take(VISITS_MOST * 4).read_to_end(&mut bytes).ok()?;
    // (From the first whole line: the cut may fall inside a character.)
    let whole = if from == 0 { 0 } else { bytes.iter().position(|b| *b == b'\n')? + 1 };
    Some(String::from_utf8_lossy(&bytes[whole..]).into_owned())
}

pub(super) fn note_visit(v: serde_json::Value) {
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(f) = visits_written() else { return };
    #[cfg(unix)]
    let shared = crate::hosts::serving_person();
    if let Some(d) = f.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    // Opened as itself only (see `sys::open_own`): the login screen's copy runs as root.
    if let Ok(mut t) = crate::sys::open_own(&f, false)
        && let Some(len) = t.metadata().ok().map(|m| m.len()).filter(|n| *n > VISITS_MOST)
        && let Some(text) = newest_part(&mut t, len)
    {
        let mut kept = newer_half(&text);
        while kept.len() as u64 > VISITS_MOST {
            kept = newer_half(kept);
        }
        let _ = crate::sys::write_whole(&f, kept.as_bytes(), true, false);
    }
    if let Ok(mut out) = crate::sys::open_own(&f, true) {
        let _ = writeln!(out, "{v}");
        // (Root's at the login screen, in its own folder: the person's to read, nobody else's.)
        #[cfg(unix)]
        if let Some(uid) = crate::hosts::person_uid().filter(|_| shared) {
            let _ = std::os::unix::fs::fchown(&out, Some(uid), None);
        }
        hand_back(&f);
    }
}

/// A viewer by the ID as the record has it: let in (and for how long, once gone), or turned away.
#[derive(Clone, Debug, PartialEq)]
pub struct Visit {
    pub at: u64,
    pub from: Option<String>,
    /// How it was let in, or why it was turned away.
    pub how: String,
    pub let_in: bool,
    /// Through the relay, straight from an address, or on this network; and for how long.
    pub path: String,
    pub secs: Option<u64>,
}

impl Visit {
    /// "12 min ago from 203.0.113.7: let in with the lasting password, straight, for 4 min".
    pub fn describe(&self) -> String {
        // The record keeps English words; the window shows them in the reader's language.
        let (ago, how, path) = (crate::hosts::ago(self.at), crate::lang::tr_msg(&self.how), crate::lang::tr_msg(&self.path));
        match (&self.from, self.let_in, self.secs) {
            (Some(f), false, _) => t!("{} from {}: turned away, {}", ago, f, how),
            (None, false, _) => t!("{}: turned away, {}", ago, how),
            (Some(f), true, Some(s)) if s < 60 => t!("{} from {}: let in {}, {}, for {} s", ago, f, how, path, s),
            (None, true, Some(s)) if s < 60 => t!("{}: let in {}, {}, for {} s", ago, how, path, s),
            (Some(f), true, Some(s)) if s < 3600 => t!("{} from {}: let in {}, {}, for {} min", ago, f, how, path, s / 60),
            (None, true, Some(s)) if s < 3600 => t!("{}: let in {}, {}, for {} min", ago, how, path, s / 60),
            (Some(f), true, Some(s)) => t!("{} from {}: let in {}, {}, for {} h {} min", ago, f, how, path, s / 3600, s % 3600 / 60),
            (None, true, Some(s)) => t!("{}: let in {}, {}, for {} h {} min", ago, how, path, s / 3600, s % 3600 / 60),
            (Some(f), true, None) => t!("{} from {}: let in {}, {}, still here or cut off", ago, f, how, path),
            (None, true, None) => t!("{}: let in {}, {}, still here or cut off", ago, how, path),
        }
    }
}

/// The latest `most` visits, newest first, from the service's record and the user's.
pub fn visits(most: usize) -> Vec<Visit> {
    let mut out: Vec<Visit> = Vec::new();
    for f in visit_files() {
        // (Its newest stretch only, however long it was made.)
        if let Ok(mut t) = std::fs::File::open(f)
            && let Some(text) = t.metadata().ok().and_then(|m| newest_part(&mut t, m.len()))
        {
            read_visits(&text, &mut out);
        }
    }
    out.sort_by_key(|v| std::cmp::Reverse(v.at));
    out.truncate(most);
    out
}

/// The visits in one record: a viewer let in is its "in" line with the "out" line of the same
/// session (number and start; numbers start again with the program), if it ended.
pub(super) fn read_visits(text: &str, out: &mut Vec<Visit>) {
    {
        let lines: Vec<serde_json::Value> = text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
        let s = |v: &serde_json::Value, k: &str| v.get(k).and_then(|x| x.as_str()).map(str::to_string);
        let u = |v: &serde_json::Value, k: &str| v.get(k).and_then(|x| x.as_u64());
        for v in &lines {
            let at = u(v, "at").unwrap_or(0);
            if let Some(why) = s(v, "refused") {
                out.push(Visit { at, from: s(v, "from"), how: why, let_in: false, path: String::new(), secs: None });
            } else if let Some(n) = u(v, "in") {
                let gone = lines.iter().find(|o| u(o, "out") == Some(n) && u(o, "at") == Some(at));
                let path = gone.and_then(|o| s(o, "path")).or_else(|| s(v, "path")).unwrap_or_default();
                out.push(Visit { at, from: s(v, "from"), how: s(v, "how").unwrap_or_default(), let_in: true, path, secs: gone.and_then(|o| u(o, "secs")) });
            }
        }
    }
}

/// Where the window and the icon ask the service to end a viewer's connection: one number a line.
fn end_file() -> Option<PathBuf> {
    state_file().map(|f| f.with_file_name(if cfg!(windows) { "end.txt" } else { "sshremote-end.txt" }))
}

/// Asks the service to end viewer `n`'s connection (within a second or two).
pub fn ask_to_end(n: u64) -> Result<(), String> {
    let f = end_file().ok_or(n!("no folder for the request"))?;
    let failed = |e: io::Error| format!("{}: {e}", f.display());
    // Windows: the service made the file, and lets anyone add to it and do nothing else; while
    // it takes what is there, the file is its alone for a moment.
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const APPEND_ONLY: u32 = 0x0010_0004;
        for _ in 0..40 {
            match std::fs::OpenOptions::new().access_mode(APPEND_ONLY).open(&f) {
                Ok(mut o) => return o.write_all(format!("{n}\n").as_bytes()).map_err(failed),
                Err(e) if e.raw_os_error() == Some(32) => thread::sleep(Duration::from_millis(50)),
                Err(e) => return Err(failed(e)),
            }
        }
        Err(crate::lang::fill(n!("{}: in use"), &[&f.display()]))
    }
    #[cfg(not(windows))]
    {
        let mut o = std::fs::OpenOptions::new().create(true).append(true).open(&f).map_err(failed)?;
        writeln!(o, "{n}").map_err(|e| e.to_string())
    }
}

/// Ends the connections the window or the icon asked to end since last time (the service). At
/// most a few kilobytes are read, whatever was written there.
pub fn take_end_requests() {
    let Some(f) = end_file() else { return };
    let mut got = Vec::new();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE};
        if !shared_folder_ready() {
            return;
        }
        // Others may hold it open to add to it; that must not keep requests from being read.
        let Ok(mut file) = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&f)
        else {
            return;
        };
        if !file.metadata().is_ok_and(|m| m.is_file()) {
            return;
        }
        let _ = (&mut file).take(4096).read_to_end(&mut got);
        if got.is_empty() {
            return;
        }
        let _ = file.set_len(0);
    }
    #[cfg(not(windows))]
    {
        let Ok(file) = std::fs::File::open(&f) else { return };
        let _ = file.take(4096).read_to_end(&mut got);
        let _ = std::fs::remove_file(&f);
    }
    for n in String::from_utf8_lossy(&got).lines().filter_map(|l| l.trim().parse::<u64>().ok()) {
        disconnect(n);
    }
}

/// The service's folder under ProgramData, made safe to share (Windows): made by the service
/// itself, owned by SYSTEM, written by it and administrators alone, read by everyone; and in it
/// `end.txt`, which anyone may add to and nothing more. Without this a user could own the folder,
/// or files or links in it, that SYSTEM then writes, empties and removes. What was there before
/// (made by whoever, or a link elsewhere) is removed first, and nothing goes on if it cannot be.
#[cfg(windows)]
pub fn secure_shared_folder() -> Result<(), String> {
    let f = state_file().ok_or("no ProgramData folder")?;
    let dir = f.parent().ok_or("no folder")?.to_path_buf();
    let gone = |e: io::Error| format!("{} could not be removed: {e}", dir.display());
    match std::fs::symlink_metadata(&dir) {
        Ok(m) if m.file_type().is_symlink() || !m.is_dir() => std::fs::remove_dir(&dir).or_else(|_| std::fs::remove_file(&dir)).map_err(gone)?,
        Ok(_) => std::fs::remove_dir_all(&dir).map_err(gone)?,
        Err(_) => {}
    }
    // Made with its owner and permissions at once: nobody else can take it in between.
    win_create(&dir, true, "O:SYG:SYD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1200a9;;;BU)")?;
    if !win_folder_is_safe(&dir) {
        return Err(format!("{} is not the folder just made", dir.display()));
    }
    make_end_file()
}

/// `end.txt` in the safe folder, made anew: anyone may add to it and do nothing else.
#[cfg(windows)]
fn make_end_file() -> Result<(), String> {
    let end = end_file().ok_or("no folder")?;
    win_create(&end, false, "O:SYG:SYD:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;0x100004;;;BU)")
}

/// Whether the shared folder is safe to use, made so when it is not (tried again on each call
/// until it is): the service touches nothing in it before.
#[cfg(windows)]
pub(super) fn shared_folder_ready() -> bool {
    use std::sync::atomic::{AtomicBool, Ordering};
    static READY: AtomicBool = AtomicBool::new(false);
    if READY.load(Ordering::Acquire) {
        return true;
    }
    let Some(dir) = state_file().and_then(|f| f.parent().map(|d| d.to_path_buf())) else { return false };
    let ok = if win_folder_is_safe(&dir) {
        end_file().is_some_and(|e| e.is_file()) || make_end_file().is_ok()
    } else {
        secure_shared_folder().is_ok()
    };
    READY.store(ok, Ordering::Release);
    ok
}

/// Makes a folder (or an empty file) with this security descriptor; fails if anything is there.
#[cfg(windows)]
pub(super) fn win_create(path: &std::path::Path, folder: bool, sddl: &str) -> Result<(), String> {
    use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_WRITE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{CREATE_NEW, CreateDirectoryW, CreateFileW, FILE_ATTRIBUTE_NORMAL};
    let p = crate::sys::wide(&path.to_string_lossy());
    let sd = crate::sys::Descriptor::new(sddl).map_err(|_| "the permissions could not be made")?;
    let sa = sd.attributes();
    let ok = unsafe {
        if folder {
            CreateDirectoryW(p.as_ptr(), &sa) != 0
        } else {
            let h = CreateFileW(p.as_ptr(), GENERIC_WRITE, 0, &sa, CREATE_NEW, FILE_ATTRIBUTE_NORMAL, std::ptr::null_mut());
            h != INVALID_HANDLE_VALUE && CloseHandle(h) != 0
        }
    };
    let err = io::Error::last_os_error();
    drop(sd);
    if ok { Ok(()) } else { Err(format!("{}: {err}", path.display())) }
}

/// Whether `dir` itself (not where a link would lead) is a folder owned by SYSTEM or the
/// administrators whose permissions are its own (protected, as this service makes them).
#[cfg(windows)]
pub(super) fn win_folder_is_safe(dir: &std::path::Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::{GetSecurityInfo, SE_FILE_OBJECT};
    use windows_sys::Win32::Security::{
        DACL_SECURITY_INFORMATION, GetSecurityDescriptorControl, IsWellKnownSid, OWNER_SECURITY_INFORMATION, SE_DACL_PROTECTED, WinBuiltinAdministratorsSid,
        WinLocalSystemSid,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        GetFileInformationByHandle,
    };
    const READ_CONTROL: u32 = 0x0002_0000;
    const FILE_READ_ATTRIBUTES: u32 = 0x80;
    let Ok(h) = std::fs::OpenOptions::new()
        .access_mode(READ_CONTROL | FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(dir)
    else {
        return false;
    };
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(h.as_raw_handle(), &mut info) } == 0
        || info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY == 0
        || info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
    {
        return false;
    }
    let (mut owner, mut dacl, mut sd) = (std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut());
    let r = unsafe {
        GetSecurityInfo(h.as_raw_handle(), SE_FILE_OBJECT, OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION, &mut owner, std::ptr::null_mut(), &mut dacl, std::ptr::null_mut(), &mut sd)
    };
    if r != 0 {
        return false;
    }
    let (mut control, mut rev) = (0u16, 0u32);
    let ok = unsafe {
        (IsWellKnownSid(owner, WinLocalSystemSid) != 0 || IsWellKnownSid(owner, WinBuiltinAdministratorsSid) != 0)
            && GetSecurityDescriptorControl(sd, &mut control, &mut rev) != 0
            && control & SE_DACL_PROTECTED != 0
    };
    unsafe { LocalFree(sd as _) };
    ok
}

/// Viewers the person at this screen chose to end, until their sessions have said so and gone.
pub(super) static ENDING: Mutex<Vec<u64>> = Mutex::new(Vec::new());

/// Ends one viewer's connection (the person at this screen chose to): it is told so, which a
/// tunnel takes as its end for good, and cut if it has not gone in a few seconds.
pub fn disconnect(viewer: u64) {
    {
        // (Only one that is here, and once.)
        let mut ending = ENDING.lock().unwrap_or_else(|e| e.into_inner());
        if ending.contains(&viewer) || !SESSIONS.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|(n, _, _)| *n == viewer) {
            return;
        }
        ending.push(viewer);
    }
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(3));
        ENDING.lock().unwrap_or_else(|e| e.into_inner()).retain(|n| *n != viewer);
        for (n, _, s) in SESSIONS.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            if *n == viewer {
                s.end();
            }
        }
    });
}
