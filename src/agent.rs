//! Remote side: captures the desktop, reduces it to the requested colour mode,
//! sends only changed rectangles, and injects the viewer's input.

use std::io::{self, BufReader, BufWriter, Read, Write};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use crate::xk;
use crate::capture::{self, Image, Input};
use crate::color::Mode;
use crate::color::{Plane, Reducer, diff, pack};
use crate::proto::{Frame, Settings, Tile, ToAgent, ToClient, read_msg, write_msg};
use crate::{scroll, video};

/// Frames sent but not yet acknowledged; more would only queue stale screens in SSH. Small
/// frames (the pointer, a few characters) may run further ahead, so a long round trip does not
/// cap the frame rate of light updates.
const IN_FLIGHT: u32 = 2;
const IN_FLIGHT_SMALL: u32 = 6;
/// Bytes of frames in flight under which the small-frame allowance applies.
const SMALL_BYTES: usize = 256 << 10;

/// The stream to the viewer, zstd frames one after another: messages up to `BIG` bytes in long
/// frames at a strong level, where pictures of typing or scrolling compress against those before
/// them; a larger one (a whole new screen) in a frame of its own at a fast level, so it is not
/// held up compressing. Viewers read the frames as one stream.
struct Encoder {
    enc: Option<zstd::stream::write::Encoder<'static, BufWriter<Box<dyn Write>>>>,
    raw: Option<BufWriter<Box<dyn Write>>>,
}

impl Encoder {
    const BIG: usize = 1 << 20;

    fn new(output: Box<dyn Write>) -> Encoder {
        Encoder { enc: None, raw: Some(BufWriter::with_capacity(1 << 16, output)) }
    }

    fn message(&mut self, kind: u8, payload: &[u8]) -> io::Result<()> {
        if payload.len() + 5 > Self::BIG {
            let mut out = match (self.enc.take(), self.raw.take()) {
                (Some(enc), _) => enc.finish()?,
                (None, Some(raw)) => raw,
                (None, None) => return Err(io::Error::other("the stream to the viewer broke")),
            };
            let mut whole = Vec::with_capacity(payload.len() + 5);
            write_msg(&mut whole, kind, payload)?;
            out.write_all(&zstd::bulk::compress(&whole, 3)?)?;
            self.raw = Some(out);
            return Ok(());
        }
        if self.enc.is_none() {
            let raw = self.raw.take().ok_or_else(|| io::Error::other("the stream to the viewer broke"))?;
            let mut enc = zstd::stream::write::Encoder::new(raw, 7)?;
            // A long window lets earlier screens act as a dictionary for repeats.
            enc.window_log(24)?;
            enc.long_distance_matching(true)?;
            self.enc = Some(enc);
        }
        write_msg(self.enc.as_mut().expect("made above"), kind, payload)
    }

    fn flush(&mut self) -> io::Result<()> {
        match (&mut self.enc, &mut self.raw) {
            (Some(enc), _) => enc.flush(),
            (None, Some(raw)) => raw.flush(),
            (None, None) => Ok(()),
        }
    }
}

enum Output {
    Message(u8, Vec<u8>),
    Picture(Frame),
    Flush,
}

// Keep frame serialization, compression and blocking writes off the input loop.
struct Wire {
    tx: mpsc::SyncSender<Output>,
    worker: thread::JoinHandle<io::Result<()>>,
    dirty: bool,
}

impl Wire {
    fn new(output: Box<dyn Write + Send>) -> io::Result<Self> {
        let (tx, rx) = mpsc::sync_channel::<Output>(4);
        let worker = thread::Builder::new().name("screen-output".into()).spawn(move || {
            let mut stream = Encoder::new(output);
            for item in rx {
                match item {
                    Output::Message(kind, data) => stream.message(kind, &data)?,
                    Output::Picture(frame) => {
                        let (kind, data) = ToClient::Frame(frame).encode();
                        stream.message(kind, &data)?;
                    }
                    Output::Flush => stream.flush()?,
                }
            }
            stream.flush()
        })?;
        Ok(Self { tx, worker, dirty: false })
    }

    fn queue(&mut self, item: Output) -> io::Result<()> {
        self.tx.send(item).map_err(|_| io::ErrorKind::BrokenPipe)?;
        self.dirty = true;
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        if std::mem::take(&mut self.dirty) {
            self.tx.send(Output::Flush).map_err(|_| io::ErrorKind::BrokenPipe)?;
        } else if self.worker.is_finished() {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        Ok(())
    }

    fn finish(self) -> io::Result<()> {
        drop(self.tx);
        self.worker.join().map_err(|_| io::Error::other("output worker stopped"))?
    }
}

/// Queues a message; the loop flushes once per turn, before it waits, so several messages share
/// one compressed block.
fn send(w: &mut Wire, m: &ToClient) -> io::Result<()> {
    let (kind, data) = m.encode();
    w.queue(Output::Message(kind, data))
}

/// The picture's size for the viewer's area: the host's shape kept, never larger than the host,
/// then the preset's scale. The limiting side is exact and the other rounded, so a 1920x1080
/// desktop in a 1280x720 view is 1280x720, not a pixel short to be resampled.
fn target(desk: (usize, usize), s: &Settings, resizable: bool) -> (usize, usize) {
    let (dw, dh) = (desk.0.max(1) as f64, desk.1.max(1) as f64);
    let (vw, vh) = (s.view_w.max(16) as f64, s.view_h.max(16) as f64);
    let k = s.scale.clamp(1, 100) as f64 / 100.0;
    // A screen that takes any size (a web page) is laid out at the size it is shown at, within
    // what it takes (`Browser::set_target`), so its pictures come at the size asked for.
    if resizable {
        return (((vw * k).round() as usize).clamp(200, 3840), ((vh * k).round() as usize).clamp(150, 2160));
    }
    let (w, h) = if vw * dh <= vh * dw {
        let w = vw.min(dw);
        (w, (dh * w / dw).round())
    } else {
        let h = vh.min(dh);
        ((dw * h / dh).round(), h)
    };
    (((w * k).round() as usize).max(16), ((h * k).round() as usize).max(16))
}

/// The person signed in at the screen, acted as on this thread for a file operation when this
/// agent runs as SYSTEM; None when it runs as a person already; why not when nobody is signed in.
#[cfg(windows)]
fn files_as_user() -> Result<Option<crate::console_user::AsUser>, &'static str> {
    use crate::console_user::{Acting, NOBODY, acting};
    match acting() {
        Acting::Myself => Ok(None),
        Acting::Nobody => Err(NOBODY),
        Acting::User(u) => {
            crate::files::set_home(Some(u.profile.clone()));
            u.impersonate().map(Some).ok_or(n!("could not act as the person signed in at that computer"))
        }
    }
}

/// The files a session receives, let go of as the person signed in (an agent run as SYSTEM): what
/// is deleted of them is what they may delete, never what a link of theirs leads to.
#[derive(Default)]
struct Received(crate::files::Inbox);

impl std::ops::Deref for Received {
    type Target = crate::files::Inbox;
    fn deref(&self) -> &crate::files::Inbox {
        &self.0
    }
}

impl std::ops::DerefMut for Received {
    fn deref_mut(&mut self) -> &mut crate::files::Inbox {
        &mut self.0
    }
}

impl Received {
    /// Deletes what transfers that failed left, as the person whose files they are.
    fn tidy(&mut self) {
        #[cfg(windows)]
        let Ok(_as_user) = files_as_user() else { return };
        self.0.tidy();
    }
}

impl Drop for Received {
    fn drop(&mut self) {
        #[cfg(windows)]
        let _as_user = match files_as_user() {
            Ok(g) => g,
            // Nobody to act as: what arrived stays rather than be deleted as SYSTEM.
            Err(_) => {
                self.0.forget();
                return;
            }
        };
        drop(std::mem::take(&mut self.0));
    }
}

/// The folder an upload into `dir` goes to (empty: Downloads; a clipboard or drop batch) and its
/// name there.
fn upload_place(dir: &str, name: String) -> (std::path::PathBuf, String) {
    if dir.is_empty() {
        (crate::files::downloads(), name)
    } else if let Some(batch) = dir.strip_prefix(crate::files::CLIPBOARD) {
        (crate::files::clipboard_dir(batch), name)
    } else if let Some(batch) = dir.strip_prefix(crate::files::DROP) {
        // Named so that its path, typed at a prompt, is read as it is.
        let name: Vec<String> = name.split(['/', '\\']).map(crate::files::typable).collect();
        (crate::files::drop_dir(batch), name.join("/"))
    } else {
        (std::path::PathBuf::from(dir), name)
    }
}

/// A session's recording, written out whole however the session ends.
struct SessionRecording(Option<crate::record::Recording>);

impl Drop for SessionRecording {
    fn drop(&mut self) {
        if let Some(r) = self.0.take() {
            let _ = r.stop();
        }
    }
}

/// Which way the clipboard and files go for a viewer by ID, as the computer is set to (remote
/// access's settings): both ways, from this computer only, or to it only.
pub const WAY_BOTH: u8 = 0;
pub const WAY_OUT: u8 = 1;
pub const WAY_IN: u8 = 2;
static CLIP_WAY: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(WAY_BOTH);
static FILES_WAY: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(WAY_BOTH);

pub fn set_ways(clip: u8, files: u8) {
    CLIP_WAY.store(clip, std::sync::atomic::Ordering::Relaxed);
    FILES_WAY.store(files, std::sync::atomic::Ordering::Relaxed);
}

fn clip_way() -> u8 {
    CLIP_WAY.load(std::sync::atomic::Ordering::Relaxed)
}

fn files_way() -> u8 {
    FILES_WAY.load(std::sync::atomic::Ordering::Relaxed)
}

/// The desktop's picture is taken away during a session by ID, as the computer is set to (less
/// to send), and put back after.
static PLAIN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The relays this computer is reachable at now (`access::online_relays`), told to a viewer by ID.
static RELAYS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// A relay's name as passed on a command line: a host name or address and a port, nothing else.
fn relay_word(r: &str) -> bool {
    !r.is_empty() && r.len() <= 260 && r.chars().all(|c| c.is_ascii_alphanumeric() || ".-:[]_".contains(c))
}

pub fn set_relays(list: &str) {
    *RELAYS.lock().unwrap_or_else(|e| e.into_inner()) = list.split(',').filter(|r| relay_word(r)).take(16).map(String::from).collect();
}

pub fn set_plain(on: bool) {
    PLAIN.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// What a helper started by Windows' service is told besides (each word as `service` reads it):
/// ` way=CF`, ` who=HOW.FROM` in hex, ` plain`.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn helper_words() -> String {
    let mut s = format!(" way={}{}", clip_way(), files_way());
    if let Some((h, f)) = WHO.lock().unwrap_or_else(|e| e.into_inner()).clone() {
        s += &format!(" who={}.{}", crate::sys::hex(h.as_bytes()), crate::sys::hex(f.as_bytes()));
    }
    let relays = RELAYS.lock().unwrap_or_else(|e| e.into_inner()).join(",");
    if !relays.is_empty() {
        s += &format!(" relays={relays}");
    }
    if PLAIN.load(std::sync::atomic::Ordering::Relaxed) {
        s += " plain";
    }
    if ports_only() {
        s += " ports";
    }
    if most() != crate::grant::ALL {
        s += &format!(" cap={}", most());
    }
    s
}

/// The same as the helper's command line takes it.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn helper_args(words: &[&str]) -> Result<String, String> {
    let mut s = String::new();
    for w in words {
        match w.split_once('=') {
            Some(("way", cf)) if cf.len() == 2 && cf.bytes().all(|b| (b'0'..=b'2').contains(&b)) => {
                s += &format!(" --clip-way {} --files-way {}", &cf[..1], &cf[1..]);
            }
            Some(("who", hf)) if hf.len() <= 1024 && hf.split('.').count() == 2 && hf.split('.').all(|x| crate::sys::unhex(x).is_some()) => s += &format!(" --who-hex {hf}"),
            Some(("relays", list)) if list.split(',').all(relay_word) => s += &format!(" --relays {list}"),
            None if *w == "plain" => s += " --plain-wallpaper",
            None if *w == "ports" => s += " --ports-only",
            Some(("cap", n)) if n.len() <= 3 && n.parse::<u8>().is_ok() => s += &format!(" --cap {n}"),
            _ => return Err("bad request".into()),
        }
    }
    Ok(s)
}

/// `--who-hex HOW.FROM` back to the words.
pub fn set_who_hex(hf: &str) {
    let text = |x: &str| crate::sys::unhex(x).and_then(|b| String::from_utf8(b).ok());
    if let Some((h, f)) = hf.split_once('.')
        && let (Some(h), Some(f)) = (text(h), text(f))
    {
        set_who(&h, &f);
    }
}

/// Why `m` goes the way this computer does not let things go, if it does.
fn against_way(m: &ToAgent, clip: u8, files: u8) -> Option<&'static str> {
    match m {
        ToAgent::FileStart { .. } | ToAgent::FileResume { .. } | ToAgent::FileOp { .. } if files == WAY_OUT => Some(n!("That computer gives its files but takes none.")),
        ToAgent::Fetch { .. } | ToAgent::FetchFrom { .. } if files == WAY_IN => Some(n!("That computer takes files but gives none of its own.")),
        ToAgent::Clipboard(_) | ToAgent::ClipImage(_) | ToAgent::PasteFiles { .. } if clip == WAY_OUT => Some(n!("That computer gives what is copied on it but takes nothing onto its clipboard.")),
        _ => None,
    }
}

/// The token this agent may hand a viewer that asks to be trusted (`ToAgent::TrustToken`).
static TRUST: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// Where a forwarded port leads, as the person at the screen is shown it: nothing of the
/// viewer's in it that is not to be read.
fn shown_dest(host: &str, port: u16) -> String {
    format!("{}:{port}", host.chars().filter(|c| !c.is_control()).take(64).collect::<String>())
}

/// The forwards a viewer said (`TunnelMore`), each with how many (local ones past `SAID` together),
/// and whether it opened a place none of them leads to.
#[derive(Default)]
struct Declared(Vec<(u8, String, usize)>, bool);

/// Where the forwards past the first `SAID` places lead, together.
const PAST: &str = "\u{2026}";
/// How many places said are kept apart: more than any real use, few enough to keep.
const SAID: usize = 1024;

impl Declared {
    fn has(&self, kind: u8, shown: &str) -> bool {
        self.0.iter().any(|d| d.0 == kind && d.1 == shown)
    }

    fn add(&mut self, kind: u8, shown: String) {
        let past = kind == crate::proto::TUNNEL_LOCAL && self.0.len() >= SAID && !self.has(kind, &shown);
        let shown = if past { PAST.to_string() } else { shown };
        match self.0.iter_mut().find(|d| d.0 == kind && d.1 == shown) {
            Some(d) => d.2 += 1,
            None => self.0.push((kind, shown, 1)),
        }
    }

    fn remove(&mut self, kind: u8, shown: &str) {
        let at = self.0.iter().position(|d| d.0 == kind && d.1 == shown);
        let at = at.or_else(|| self.0.iter().position(|d| d.0 == kind && d.1 == PAST));
        if let Some(i) = at {
            self.0[i].2 -= 1;
            if self.0[i].2 == 0 {
                self.0.remove(i);
            }
        }
    }

    fn is_empty(&self) -> bool {
        self.0.is_empty() && !self.1
    }

    /// A connection opened to `dest`: where no forward said leads, it goes anywhere, as a proxy.
    fn opened(&mut self, dest: &str) {
        self.1 |= !self.0.iter().any(|d| d.0 == crate::proto::TUNNEL_SOCKS || d.0 == crate::proto::TUNNEL_LOCAL && d.1 == dest);
    }

    fn clear(&mut self) {
        self.0.clear();
        self.1 = false;
    }

    /// What they are, for the person at the screen: the network when one is a proxy, else
    /// where the first few lead.
    fn uses(&self) -> Option<String> {
        if self.1 || self.0.iter().any(|d| d.0 == crate::proto::TUNNEL_SOCKS) {
            return Some(crate::chat::NETWORK.into());
        }
        let mut dests: Vec<&str> = Vec::new();
        for (_, d, _) in &self.0 {
            if d != PAST && !dests.contains(&d.as_str()) {
                dests.push(d);
            }
        }
        let mut shown = dests[..dests.len().min(3)].join(", ");
        if dests.len() > 3 || self.has(crate::proto::TUNNEL_LOCAL, PAST) {
            shown += if shown.is_empty() { "\u{2026}" } else { ", \u{2026}" };
        }
        (!shown.is_empty()).then_some(shown)
    }
}

/// What a request refused for `why` is answered with.
fn refused(m: &ToAgent, why: &str) -> Vec<ToClient> {
    let why = why.to_string();
    match m {
        ToAgent::ListDir { path } => vec![ToClient::DirList { path: path.clone(), entries: Vec::new(), error: why }],
        ToAgent::Fetch { tag, .. } | ToAgent::FetchFrom { tag, .. } => {
            let mut out = vec![ToClient::FetchEnd { id: 0, ok: false, text: why }];
            if tag & crate::files::DONE_TAG != 0 {
                out.push(ToClient::FetchDone { tag: *tag });
            }
            out
        }
        ToAgent::FileStart { id, .. } | ToAgent::FileResume { id, .. } | ToAgent::FileEnd { id } => vec![ToClient::FileDone { id: *id, ok: false, text: why }],
        ToAgent::FileOp { .. } => vec![ToClient::OpDone { ok: false, text: why }],
        ToAgent::PortOpen { id, .. } => vec![ToClient::PortOpened { id: *id, ok: false, text: why }],
        ToAgent::Tunnel { .. } | ToAgent::TunnelMore { .. } => vec![ToClient::PortListening { ok: false, text: why }],
        _ => Vec::new(),
    }
}

/// A Mac's login window: the agent a viewer by ID gets there runs as root with nobody signed in,
/// so no shells, files or programs are handed out (they would be root's).
#[cfg(target_os = "macos")]
fn mac_signed_out() -> bool {
    // SAFETY: getuid cannot fail.
    by_id() && unsafe { libc::getuid() } == 0
}

#[cfg(target_os = "macos")]
const MAC_NOBODY: &str = n!("Nobody is signed in at that Mac: its terminals, files, programs and chat open once someone signs in.");
/// Root's agent with nobody signed in (a Mac's login window, a Linux login or lock screen): no
/// shells, files, programs or chat are handed out, as they would be root's.
#[cfg(target_os = "macos")]
const NOBODY: &str = MAC_NOBODY;
#[cfg(not(target_os = "macos"))]
const NOBODY: &str = n!("This is the computer's login or lock screen: the keyboard and mouse work here, and the rest once someone signs in.");

fn nobody_signed_in(cap: &dyn crate::capture::Capture) -> bool {
    #[cfg(target_os = "macos")]
    let _ = cap;
    #[cfg(target_os = "macos")]
    return mac_signed_out();
    // (Also where no screen was opened for a viewer that only forwards.)
    #[cfg(not(target_os = "macos"))]
    return cap.name() == "kms" || AT_LOGIN.load(std::sync::atomic::Ordering::Relaxed);
}

/// The agent was started for a login or lock screen (`serve`).
#[cfg(not(target_os = "macos"))]
static AT_LOGIN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The viewer came by this computer's remote access ID (rather than over ssh as its owner).
static BY_ID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// A viewer window onto `address` (`sshremote://ID@RELAY`) for the person at this screen, its
/// password given on its input (others here may read command lines): as the sides switch.
fn open_viewer_here(address: &str, password: &str) -> Result<(), String> {
    use std::io::Write;
    if crate::net::Address::parse(address).is_none() || address.contains(['"', '\n', '\r']) || password.contains(['\n', '\r']) {
        return Err(n!("that is not a computer's address").into());
    }
    let exe = crate::sys::exe().map_err(|e| e.to_string())?;
    // An agent run as SYSTEM opens it as the person signed in at the screen.
    #[cfg(windows)]
    match crate::console_user::acting() {
        crate::console_user::Acting::User(u) => {
            let line = format!("\"{}\" \"{address}\" --password-stdin", exe.display());
            let (_proc, mut stdin, _stdout) = crate::console_user::spawn_piped(&u, &line)?;
            return writeln!(stdin, "{password}").map_err(|e| e.to_string());
        }
        crate::console_user::Acting::Nobody => return Err(n!("nobody is signed in at that computer's screen").into()),
        crate::console_user::Acting::Myself => {}
    }
    let mut cmd = std::process::Command::new(exe);
    cmd.arg(address).arg("--password-stdin").stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    #[cfg(target_os = "linux")]
    {
        crate::capture::ensure_session_env();
        if std::env::var_os("WAYLAND_DISPLAY").is_none() && std::env::var_os("DISPLAY").is_none() {
            cmd.env("WAYLAND_DISPLAY", "wayland-0");
        }
        if std::env::var_os("DISPLAY").is_none() {
            cmd.env("DISPLAY", ":0");
        }
    }
    // A window of its own, there after this session ends.
    let mut child = crate::sys::quiet(&mut cmd).spawn().map_err(|e| e.to_string())?;
    let mut stdin = child.stdin.take().ok_or("no input")?;
    writeln!(stdin, "{password}").map_err(|e| e.to_string())
}

/// What such a viewer may do, and whether the person at the screen is asked first (`grant`).
static GRANT: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(crate::grant::ALL);
/// The most anyone may be given here, the person at the screen too: a team's policy.
static CAP: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(crate::grant::ALL);

pub fn set_cap(cap: u8) {
    CAP.store(cap & crate::grant::ALL, std::sync::atomic::Ordering::Relaxed);
}

fn most() -> u8 {
    CAP.load(std::sync::atomic::Ordering::Relaxed)
}

/// The viewer said as it came that it only forwards ports: no screen is opened, and nothing
/// but ports is done for it.
static PORTS_ONLY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn mark_ports_only() {
    PORTS_ONLY.store(true, std::sync::atomic::Ordering::Relaxed);
}

fn ports_only() -> bool {
    PORTS_ONLY.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn mark_by_id(grant: u8, cameras: bool) {
    BY_ID.store(true, std::sync::atomic::Ordering::Relaxed);
    GRANT.store(grant, std::sync::atomic::Ordering::Relaxed);
    CAMERAS.store(cameras, std::sync::atomic::Ordering::Relaxed);
}

/// Whether the viewer may look at this computer's cameras: one by ID where the settings let
/// viewers; one over SSH (the computer's own user) always.
static CAMERAS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn cameras_allowed() -> bool {
    !by_id() || CAMERAS.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn by_id() -> bool {
    BY_ID.load(std::sync::atomic::Ordering::Relaxed)
}

/// The rights and whether to ask, as given to this agent.
pub fn grant() -> u8 {
    GRANT.load(std::sync::atomic::Ordering::Relaxed)
}

/// The viewer asked without a password: the code it was shown, for the person at the screen to
/// compare (six digits).
static CODE: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

pub fn set_code(code: &str) {
    if code.len() == 6 && code.bytes().all(|b| b.is_ascii_digit()) {
        *CODE.lock().unwrap_or_else(|e| e.into_inner()) = Some(code.to_string());
    }
}

pub fn code() -> Option<String> {
    CODE.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The code as given on to the helper or the window: ` --code 482913`, or nothing.
pub fn code_arg() -> String {
    code().map(|c| format!(" --code {c}")).unwrap_or_default()
}

/// How the viewer came and from where, for a command line as Windows reads it (what could end
/// the quotes left out): ` --who-how "..." --who-from "..."`, or nothing.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn who_arg() -> String {
    let q = |s: &str| format!("\"{}\"", s.chars().filter(|c| !c.is_control() && *c != '"' && *c != '\\').take(160).collect::<String>());
    WHO.lock().unwrap_or_else(|e| e.into_inner()).clone().map(|(h, f)| format!(" --who-how {} --who-from {}", q(&h), q(&f))).unwrap_or_default()
}

/// The same as arguments of their own.
pub fn who_args() -> Vec<String> {
    WHO.lock().unwrap_or_else(|e| e.into_inner()).clone().map(|(h, f)| vec!["--who-how".into(), h, "--who-from".into(), f]).unwrap_or_default()
}

/// How the viewer by ID came and from where (remote access's words), for the person at the
/// screen.
static WHO: std::sync::Mutex<Option<(String, String)>> = std::sync::Mutex::new(None);

pub fn set_who(how: &str, from: &str) {
    *WHO.lock().unwrap_or_else(|e| e.into_inner()) = Some((how.to_string(), from.to_string()));
}

/// The viewer by ID may see the cameras, as given on to the helper: ` --cameras`, or nothing.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn cameras_arg() -> &'static str {
    if by_id() && CAMERAS.load(std::sync::atomic::Ordering::Relaxed) { " --cameras" } else { "" }
}

/// The most of the viewer's messages, in bytes, read ahead of the loop that sees to them.
const MOST_WAITING: usize = 64 << 20;

/// What the agent's loop hears: a message from the viewer (and its size), something to send,
/// the viewer gone.
enum Heard {
    Msg(ToAgent, usize),
    /// Something came to send: a picture, a shell's output, a connection's data, sound.
    Wake,
    Gone,
}

/// Serves on stdin/stdout, or on the named pipes a Windows relay created.
pub fn run(backend: &str, pipe: Option<&str>) -> Result<(), String> {
    let backend = starting(backend);
    #[cfg(windows)]
    if pipe.is_none()
        && matches!(backend, "auto" | "windows")
        // SSHREMOTE_RELAY forces the relay path so it can be tested from a console session.
        && (crate::capture::windows::needs_relay() || std::env::var_os("SSHREMOTE_RELAY").is_some())
    {
        return crate::relay::run(backend);
    }
    let (input, output): (Box<dyn Read + Send>, Box<dyn Write + Send>) = match pipe {
        #[cfg(windows)]
        Some(base) => {
            let (down, up) = crate::relay::pipe_names(base);
            let open = |p: &str, write: bool| {
                std::fs::OpenOptions::new().read(!write).write(write).open(p).map_err(|e| format!("{p}: {e}"))
            };
            (Box::new(open(&down, false)?), Box::new(open(&up, true)?))
        }
        #[cfg(not(windows))]
        Some(_) => return Err("--pipe is only used on Windows".into()),
        None => (Box::new(io::stdin()), Box::new(io::stdout())),
    };
    run_on(backend, Box::new(EndsWithViewer { inner: input, ended: false }), output)
}

/// How long an agent whose viewer has gone may take to let go of the screen before it ends anyway.
const LAST_WORDS: Duration = Duration::from_secs(5);

/// The viewer's stream for an agent process of its own: once it ends, the process ends within
/// `LAST_WORDS`, even if letting go of the screen hangs; else it would hold the screen cast (and
/// keep the next viewer from the screen) for as long as the machine runs.
struct EndsWithViewer {
    inner: Box<dyn Read + Send>,
    ended: bool,
}

impl Read for EndsWithViewer {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let got = self.inner.read(buf);
        let gone = match &got {
            Ok(n) => *n == 0,
            Err(e) => e.kind() != io::ErrorKind::Interrupted,
        };
        if !self.ended && gone && !buf.is_empty() {
            self.ended = true;
            thread::spawn(|| {
                thread::sleep(LAST_WORDS);
                std::process::exit(0);
            });
        }
        got
    }
}

/// Serves one viewer over any pair of streams (stdio, relay pipes, a sealed network link).
pub fn run_on(backend: &str, input: Box<dyn Read + Send>, output: Box<dyn Write + Send>) -> Result<(), String> {
    let backend = starting(backend);
    let mut enc = Wire::new(output).map_err(|e| e.to_string())?;
    let result = serve(&mut enc, input, backend);
    // The viewer reads why in its own words: queued messages go out only when flushed.
    if let Err(e) = &result {
        let _ = send(&mut enc, &ToClient::Error(e.clone())).and_then(|()| enc.flush());
    }
    let written = enc.finish().map_err(|e| e.to_string());
    result.and(written)
}

/// How long the person at the screen has to accept a viewer who came by this computer's ID.
const ASK_FOR: Duration = Duration::from_secs(60);

fn serve(enc: &mut Wire, input: Box<dyn Read + Send>, backend: &str) -> Result<(), String> {
    let mut chat = crate::chat::Window::default();
    let mut allowed = crate::grant::ALL;
    if by_id() {
        allowed = grant() & crate::grant::ALL;
        // A Mac's login window has nobody to ask or tell (and a window of this program would
        // show over it).
        #[cfg(target_os = "macos")]
        if mac_signed_out() && grant() & crate::grant::ASK != 0 {
            return Err(n!("Nobody is signed in at that Mac to let you in.").into());
        }
        #[cfg(target_os = "macos")]
        let tell = !mac_signed_out();
        // Root's at a Linux login screen has nobody signed in to tell.
        #[cfg(not(target_os = "macos"))]
        let tell = backend != "kms";
        if grant() & crate::grant::ASK != 0 {
            // Asked before the screen is opened: nothing of it is seen until then.
            send(enc, &ToClient::Notice(crate::chat::WAITING.into())).and_then(|()| enc.flush()).map_err(|e| e.to_string())?;
            allowed = match chat.ask(allowed, ASK_FOR) {
                Ok(Some(a)) => a & most(),
                Ok(None) => return Err(crate::chat::TURNED_AWAY.into()),
                Err(e) => return Err(crate::lang::fill(n!("Nobody could let you in at that computer: {}"), &[&e])),
            };
        } else {
            // Someone who came by this computer's ID is made known to the person at the screen,
            // who can end it (nobody signed in: nobody to tell).
            chat.to_tell = tell;
        }
    }
    // A screen that cannot be shared leaves the rest of the session: terminals, files, clipboard.
    #[cfg(not(target_os = "macos"))]
    AT_LOGIN.store(backend == "kms", std::sync::atomic::Ordering::Relaxed);
    let opened = if ports_only() { Ok(Box::new(capture::NoScreen(String::new())) as Box<dyn capture::Capture>) } else { capture::open(backend) };
    let mut cap = match opened {
        Ok(c) => c,
        // Locked, where root's remote access shows the lock screen (Linux): this connection
        // ends and the viewer, connecting again, comes to the lock screen there.
        #[cfg(target_os = "linux")]
        Err(_) if by_id() && crate::loginscreen::installed() && crate::console::now().is_some_and(|c| !matches!(c, crate::console::Console::Open(_))) => {
            return Err(n!("The screen is locked: on to the lock screen").into());
        }
        Err(e) => {
            eprintln!("sshremote: no screen to share: {e}");
            Box::new(capture::NoScreen(e))
        }
    };
    // The cameras after the monitors, where the viewer may look at them.
    let cams = if cameras_allowed() && !ports_only() { capture::camera::list() } else { Vec::new() };
    if !cams.is_empty() {
        cap = Box::new(capture::camera::WithCameras::new(cap, cams));
    }
    let mut held = Held::default();
    // The resolutions this session sets, set back as they were when it ends.
    let mut screens = crate::display::Session::new(cap.name());
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| serve_with(enc, input, &mut cap, &mut held, &mut screens, chat, allowed)));
    // What the viewer still held down at the host is let go, however the session ended (a panic
    // too: Windows keeps an injected key down after its program is gone).
    held.release(cap.as_mut());
    let result = result.unwrap_or_else(|p| std::panic::resume_unwind(p));
    // The picture stops before the screens are set back (a stream may not take the change).
    drop(cap);
    drop(screens);
    result
}

/// Keys and buttons the viewer holds down at the host. Windows keeps injected keys down after
/// the program that pressed them is gone, so a dropped link would leave Ctrl or a drag held.
#[derive(Default)]
struct Held {
    keys: std::collections::BTreeSet<u32>,
    buttons: std::collections::BTreeSet<u8>,
}

impl Held {
    fn key(&mut self, keysym: u32, down: bool) {
        if down {
            self.keys.insert(keysym);
        } else {
            self.keys.remove(&keysym);
        }
        capture::KEYS_DOWN.store(!self.keys.is_empty(), std::sync::atomic::Ordering::Relaxed);
    }

    fn button(&mut self, button: u8, pressed: bool) {
        if pressed {
            self.buttons.insert(button);
        } else {
            self.buttons.remove(&button);
        }
    }

    fn release(&mut self, cap: &mut dyn capture::Capture) {
        for keysym in std::mem::take(&mut self.keys) {
            let _ = cap.input(Input::KeyState { keysym, down: false });
        }
        capture::KEYS_DOWN.store(false, std::sync::atomic::Ordering::Relaxed);
        for button in std::mem::take(&mut self.buttons) {
            let _ = cap.input(Input::Button { button, pressed: false });
        }
    }
}

fn serve_with(
    enc: &mut Wire,
    input: Box<dyn Read + Send>,
    cap: &mut Box<dyn capture::Capture>,
    held: &mut Held,
    screens: &mut crate::display::Session,
    mut chat: crate::chat::Window,
    mut allowed: u8,
) -> Result<(), String> {
    let mut desk = cap.desktop_size();
    let io_err = |e: io::Error| e.to_string();
    send(enc, &ToClient::Hello { w: desk.0 as u16, h: desk.1 as u16, backend: cap.name().into() }).map_err(io_err)?;
    let printer = crate::print::installed();
    let can = crate::proto::CAN_RESUME
        | crate::proto::CAN_TEXT
        | crate::proto::CAN_TUNNELS
        | crate::proto::CAN_WINDOWS
        | crate::proto::CAN_SHARED
        | crate::proto::CAN_HELLO
        | if screens.adds() { crate::proto::CAN_SCREENS } else { 0 }
        | if screens.adds_with_helper() { crate::proto::CAN_SCREENS_WITH_HELPER } else { 0 }
        | if printer { crate::proto::CAN_PRINT } else { 0 }
        | if crate::hwenc::wanted() != crate::hwenc::Want::Never && crate::hwenc::has_h265() { crate::proto::CAN_H265 } else { 0 };
    send(enc, &ToClient::Can(can)).map_err(io_err)?;
    // Where else a viewer by ID finds this computer, for when its relay does not see it.
    let relays = RELAYS.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if by_id() && !relays.is_empty() {
        send(enc, &ToClient::Relays(relays)).map_err(io_err)?;
    }
    send(enc, &monitors(cap.as_ref(), screens)).map_err(io_err)?;
    send(enc, &modes(cap.as_ref(), screens)).map_err(io_err)?;
    // No desktop runs here: one of its own once the screen is asked for (a server's), else said.
    let mut headless = cap.name() == "none" && capture::headless_possible();
    if cap.name() == "none"
        && !headless
        && let Err(why) = cap.windows()
    {
        send(enc, &ToClient::Notice(crate::lang::fill(n!("That computer's screen cannot be shown: {}. Its terminal and files work."), &[&why]))).map_err(io_err)?;
    }
    // Awake, the screen on, for as long as someone looks at it.
    let _awake = crate::sys::keep_awake();
    let mut _plain = (by_id() && !ports_only() && PLAIN.load(std::sync::atomic::Ordering::Relaxed)).then(crate::sys::plain_desktop);
    // Remote access run in the app without administrator rights (Windows): the viewer may ask the
    // person here for them.
    #[cfg(windows)]
    if by_id() && !crate::admin::elevated() {
        send(enc, &ToClient::Unelevated).map_err(io_err)?;
    }
    // A session by ID recorded, as the computer is set to: its viewer is told.
    let mut rec = SessionRecording(None);
    if by_id() && crate::access::stored().ok().flatten().map(crate::access::with_policy).is_some_and(|c| c.record) {
        match crate::access::recordings_made().and_then(|d| crate::record::Recording::session(&d, cap.desktop_size())) {
            Ok(r) => {
                rec.0 = Some(r);
                send(enc, &ToClient::Notice(n!("That computer records this session.").into())).map_err(io_err)?;
            }
            Err(e) => eprintln!("sshremote agent: the session is not recorded: {e}"),
        }
    }
    if cap.name() == "portal-view" {
        send(enc, &ToClient::Notice(n!("This desktop lets its screen be seen, not controlled: it has no remote-desktop portal (as with Sway). Its terminal and files work.").into())).map_err(io_err)?;
    }

    let (tx, rx) = mpsc::channel::<Heard>();
    // The viewer's messages waiting to be seen to, in bytes: past `MOST_WAITING` its stream is
    // read no more until they are (one alone always goes).
    let waiting = std::sync::Arc::new((std::sync::Mutex::new(0usize), std::sync::Condvar::new()));
    // A capture that says when a picture comes lets the loop wait for it instead of looking; so
    // do shells, forwarded connections and sound, or they would wait for the loop's next look.
    let woken = {
        let tx = tx.clone();
        cap.set_waker(Box::new(move || {
            let _ = tx.send(Heard::Wake);
        }))
    };
    let poke: std::sync::Arc<dyn Fn() + Send + Sync> = {
        let tx = tx.clone();
        std::sync::Arc::new(move || {
            let _ = tx.send(Heard::Wake);
        })
    };
    // Why the viewer's stream ended, when it ended badly, for the viewer to see.
    let (why_tx, why) = mpsc::channel::<String>();
    // Kinds of message this agent could not read, each reported once.
    let (skip_tx, skipped) = mpsc::channel::<u8>();
    let room = waiting.clone();
    // Whether the reader has more of the viewer's stream in hand than it passed on: what came
    // together (a text typed) is not seen to in parts.
    let more = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let in_hand = more.clone();
    thread::spawn(move || {
        let mut input = BufReader::new(input);
        let mut told = std::collections::HashSet::new();
        let mut first = true;
        loop {
            match read_msg(&mut input) {
                Ok(Some((k, p))) => match ToAgent::decode(k, &p) {
                    // Only as the remote access service's first word, never the viewer's.
                    Ok(ToAgent::TrustToken(t)) => {
                        if std::mem::take(&mut first) && by_id() && !t.is_empty() {
                            *TRUST.lock().unwrap_or_else(|e| e.into_inner()) = Some(t);
                        }
                    }
                    Ok(m) => {
                        first = false;
                        let n = p.len();
                        {
                            let mut w = room.0.lock().unwrap_or_else(|e| e.into_inner());
                            while *w > 0 && *w + n > MOST_WAITING {
                                w = room.1.wait_timeout(w, Duration::from_secs(1)).unwrap_or_else(|e| e.into_inner()).0;
                                // The loop that sees to them is gone.
                                if std::sync::Arc::strong_count(&room) == 1 {
                                    return;
                                }
                            }
                            *w += n;
                        }
                        in_hand.store(!input.buffer().is_empty(), std::sync::atomic::Ordering::Relaxed);
                        if tx.send(Heard::Msg(m, n)).is_err() {
                            break;
                        }
                    }
                    // A newer viewer's request: messages carry their length, so the stream stays in
                    // step and the rest of the session goes on.
                    Err(e) if crate::proto::is_unknown(&e) => {
                        if told.insert(k) {
                            let _ = skip_tx.send(k);
                        }
                    }
                    Err(_) => {
                        let _ = why_tx.send(crate::lang::fill(n!("the agent could not read message {} (different versions?)"), &[&k]));
                        break;
                    }
                },
                Ok(None) => break,
                Err(e) => {
                    let _ = why_tx.send(crate::lang::fill(n!("the agent's input broke: {}"), &[&e]));
                    break;
                }
            }
        }
        // Said, as the capture's waker keeps the channel open.
        let _ = tx.send(Heard::Gone);
    });

    let mut settings: Option<Settings> = None;
    let mut screen = Screen::new();
    let mut pointer = PointerApart::default();
    // The picture's size changed: tell the viewer and start the stream over.
    // The viewers' pointers, for one another: where this monitor lies on the desktop.
    let mut shared = crate::pointers::Shared::default();
    let origin_of = |cap: &dyn capture::Capture| cap.monitors().get(cap.current()).and_then(|m| m.at).unwrap_or((0, 0));
    let mut origin = origin_of(cap.as_ref());
    macro_rules! resized {
        () => {
            desk = cap.desktop_size();
            origin = origin_of(cap.as_ref());
            announce(enc, cap.as_mut(), screens, desk, settings, &mut screen.size)?;
            (screen.prev, screen.last) = (None, None);
            screen.vid.reset();
        };
    }
    let mut clip = crate::clip::Clip::with_files();
    let mut inbox = Received::default();
    let mut terms = crate::pty::Terms::waking(poke.clone());
    let mut ui = crate::ui::Ui::new();
    // When the viewer was last told its click fell outside the shared window (not before boot:
    // an `Instant` a minute back does not exist on a Windows host up for less than that).
    let mut told_outside: Option<Instant> = None;
    // The window in front when last looked at (twice a second), for the viewer to follow.
    let mut focus: (Option<u64>, Instant) = (None, Instant::now());
    // Keys an accessibility action leaves to be typed, handled like the viewer's own.
    let mut queued: Vec<ToAgent> = Vec::new();
    let mut outbox = crate::files::Outbox::default();
    let mut sound: Option<crate::audio::Capture> = None;
    // A viewer kept from some things is told what it may do.
    if allowed != crate::grant::ALL {
        send(enc, &ToClient::Allowed(allowed)).map_err(io_err)?;
        let told = if nobody_signed_in(cap.as_ref()) {
            // Root's remote access on a Linux login or lock screen: nobody chose this.
            NOBODY.to_string()
        } else {
            crate::lang::fill(n!("The person at that computer lets you use: {}."), &[&crate::grant::words(allowed)])
        };
        send(enc, &ToClient::Notice(told)).map_err(io_err)?;
    }
    // Rights a request was turned away for since they last changed: said once each.
    let mut told_off = 0u8;
    // The computer itself: its own keyboard and mouse, its screen, locking as the viewer leaves.
    let mut host = crate::hostctl::HostCtl::default();
    // What is printed here, for a viewer that prints it (`ToAgent::Prints`), and when it was
    // last looked at.
    let mut spool: Option<(crate::print::Spool, Instant)> = None;
    // Connections for the viewer's forwarded ports.
    let mut ports = crate::porttunnel::Ports::waking(poke.clone());
    // What they are used for (where the last leads, or what the viewer said the connection is
    // for), whether the viewer asked for anything but ports and no pictures (once is for good),
    // and what the person at the screen was told of it (`chat::Window::uses`).
    let (mut port_use, mut more_than_ports, mut told_uses): (Option<String>, bool, Option<String>) = (None, false, None);
    // What the viewer said the connection is for (`ToAgent::Tunnel`).
    let mut tunnel: Option<u8> = None;
    if ports_only() {
        (tunnel, screen.paused) = (Some(crate::proto::TUNNEL_LOCAL), true);
    }
    let mut declared = Declared::default();
    let mut call: Option<Call> = None;
    let mut typed = Typed::default();
    // A program started for the viewer, until its window is found and shown alone: one this
    // pane was opened for first (`app:` capture).
    let mut launching: Option<Launching> = None;
    if let Some((kind, text)) = START.lock().unwrap_or_else(|e| e.into_inner()).take() {
        match Launching::start(cap.as_ref(), kind, &text) {
            Ok(l) => launching = Some(l),
            Err(e) => send(enc, &ToClient::Launched { ok: false, text: e }).map_err(io_err)?,
        }
    }
    let mut ending = false;
    // Someone who came by this computer's ID is made known to the person at the screen before
    // anything is done for them; their first word is waited for a moment, as a connection that
    // only forwards says so first and is made known as that.
    let mut interacted = None;
    let mut gone_early = false;
    if chat.to_tell {
        enc.flush().map_err(io_err)?;
        // (Every viewer says something as soon as it has the hello: the wait ends with that,
        // and is long only for a link that slow.)
        let until = Instant::now() + Duration::from_millis(if ports_only() { 5000 } else { 1500 });
        loop {
            match rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
                Ok(Heard::Msg(m, n)) => {
                    let mut w = waiting.0.lock().unwrap_or_else(|e| e.into_inner());
                    *w = w.saturating_sub(n);
                    waiting.1.notify_one();
                    queued.push(m);
                }
                Ok(Heard::Wake) if Instant::now() < until => continue,
                Ok(Heard::Gone) => gone_early = true,
                _ => {}
            }
            break;
        }
    }
    loop {
        // Everything queued in the last turn goes out before waiting.
        enc.flush().map_err(io_err)?;
        // A download in progress keeps the loop turning; otherwise wait for input or the next frame.
        let longest = if outbox.busy() || ports.busy() { 1 } else { 8 };
        // A capture that wakes the loop is not looked at every millisecond for a new picture.
        let shortest = if woken && cap.wakes() && screen.due <= Instant::now() { longest } else { 1 };
        let mut wait = screen.due
            .saturating_duration_since(Instant::now())
            .clamp(Duration::from_millis(shortest), Duration::from_millis(longest));
        // A pointer the viewer draws is looked at on time however the loop is woken.
        if let Some(at) = pointer.next_look() {
            wait = wait.min(at.saturating_duration_since(Instant::now()).max(Duration::from_millis(1)));
        }
        if let Some(at) = typed.due(false) {
            wait = wait.min(at.saturating_duration_since(Instant::now()).max(Duration::from_millis(1)));
        }
        let mut msgs = Vec::new();
        let mut gone = std::mem::take(&mut gone_early);
        let mut took = 0;
        match rx.recv_timeout(if queued.is_empty() { wait } else { Duration::ZERO }) {
            Ok(Heard::Msg(m, n)) => {
                msgs.push(m);
                took += n;
            }
            Ok(Heard::Wake) | Err(mpsc::RecvTimeoutError::Timeout) => {}
            Ok(Heard::Gone) | Err(_) => gone = true,
        }
        for h in rx.try_iter() {
            match h {
                Heard::Msg(m, n) => {
                    msgs.push(m);
                    took += n;
                }
                Heard::Wake => {}
                Heard::Gone => gone = true,
            }
        }
        if took > 0 {
            let mut w = waiting.0.lock().unwrap_or_else(|e| e.into_inner());
            *w = w.saturating_sub(took);
            waiting.1.notify_one();
        }
        // The viewer's last messages are seen to before the loop ends; what it held down is let
        // go at once (the process may be ended before the loop is).
        if gone && !ending {
            held.release(cap.as_mut());
        }
        ending |= gone;
        if ending && msgs.is_empty() && queued.is_empty() {
            // (One that came and went at once is made known all the same.)
            if let Ok(why) = why.try_recv() {
                let _ = send(enc, &ToClient::Error(why));
                let _ = enc.flush();
            }
            // What the viewer typed last, gathered still, goes in all the same.
            if allowed & crate::grant::CONTROL != 0 {
                paste(&mut typed, &mut clip, cap.as_mut());
            }
            if chat.to_tell {
                let _ = chat.notice(allowed);
                // (Long enough to be seen: it goes with this process.)
                thread::sleep(Duration::from_secs(4));
            }
            return Ok(());
        }
        msgs.splice(0..0, queued.drain(..));
        for k in skipped.try_iter() {
            let text = crate::lang::fill(n!("The SSH host's sshremote is older than this one and passed over a request it does not know (message {}); update it there."), &[&k]);
            send(enc, &ToClient::Notice(text)).map_err(io_err)?;
        }
        for m in msgs {
            // What was typed goes in before any later input, so the order is kept.
            let char_typed = typed_char(&m, cap.name() == "gnome");
            if char_typed.is_none() && matches!(m, ToAgent::Key { .. } | ToAgent::KeyState { .. } | ToAgent::Button { .. } | ToAgent::Text(_)) {
                paste(&mut typed, &mut clip, cap.as_mut());
            }
            if !gate(enc, &m, allowed, &mut told_off, cap.as_ref()).map_err(io_err)? {
                continue;
            }
            if matches!(m, ToAgent::Key { .. } | ToAgent::KeyState { .. } | ToAgent::Button { .. }
                | ToAgent::Text(_) | ToAgent::Scroll { .. } | ToAgent::HScroll { .. }) {
                interacted = Some(Instant::now());
            }
            if let Some((c, beyond)) = char_typed {
                // (Typing is more than using a port: never on a connection that only forwards.)
                more_than_ports = true;
                typed.push(c, beyond);
                continue;
            }
            // Files are the signed-in person's business: an agent run as SYSTEM acts as them, and
            // with nobody signed in there are none to hand out.
            #[cfg(windows)]
            let _as_user = match &m {
                ToAgent::ListDir { .. }
                | ToAgent::Fetch { .. }
                | ToAgent::FetchFrom { .. }
                | ToAgent::FileStart { .. }
                | ToAgent::FileResume { .. }
                | ToAgent::FileEnd { .. }
                | ToAgent::FileOp { .. }
                | ToAgent::PasteFiles { .. } => {
                    match files_as_user() {
                        Ok(g) => g,
                        Err(why) => {
                            for r in refused(&m, why) {
                                send(enc, &r).map_err(io_err)?;
                            }
                            continue;
                        }
                    }
                }
                _ => None,
            };
            if !matches!(m, ToAgent::PortOpen { .. } | ToAgent::PortData { .. } | ToAgent::PortClose { .. } | ToAgent::PortEof { .. } | ToAgent::PortWindow { .. } | ToAgent::Tunnel { .. } | ToAgent::TunnelMore { .. } | ToAgent::Ping(_) | ToAgent::Ack(_) | ToAgent::Pause(true) | ToAgent::Hello { .. }) {
                // A connection that said it only forwards gave the screen up: nothing else is
                // done for it (but ending it, which the computer's side asks).
                if tunnel.is_some() && !matches!(m, ToAgent::End(_)) {
                    continue;
                }
                more_than_ports = true;
            }
            if chat.to_tell && !matches!(m, ToAgent::Tunnel { .. } | ToAgent::TunnelMore { .. } | ToAgent::Hello { .. }) {
                let _ = chat.notice(allowed);
            }
            match m {
                // The computer's side ends the session (a session by ID left without input).
                ToAgent::End(why) => {
                    let _ = send(enc, &ToClient::Error(why));
                    let _ = enc.flush();
                    return Ok(());
                }
                ToAgent::Settings(s) => {
                    // The screen is asked for (only a pane that shows it says its size).
                    if headless && s.view_w > 0 {
                        headless = false;
                        match capture::headless() {
                            Ok(c) => {
                                *cap = c;
                                *screens = crate::display::Session::new(cap.name());
                                resized!();
                            }
                            Err(e) => send(enc, &ToClient::Notice(crate::lang::fill(n!("That computer's screen cannot be shown: {}. Its terminal and files work."), &[&e]))).map_err(io_err)?,
                        }
                    }
                    let t = target(desk, &s, cap.resizable());
                    if t != screen.size {
                        cap.set_target(t.0, t.1)?;
                        screen.size = t;
                        screen.prev = None;
                        screen.vid.reset();
                    }
                    if screen.reducer.as_ref().is_none_or(|r| r.mode() != s.mode) {
                        screen.reducer = Some(Reducer::new(s.mode));
                        screen.prev = None;
                        screen.vid.reset();
                    }
                    cap.set_fps(s.fps);
                    // Films in AV1 for a viewer that reads it, or in the codec it chose; one that
                    // switched gets a key frame.
                    screen.vid.choose(s.formats & crate::proto::FORMAT_AV1 != 0, crate::proto::codec_of(s.formats), s.formats & crate::proto::FORMAT_H265 != 0);
                    settings = Some(s);
                    // A page laid out at the new size: the viewer hears its new size.
                    if cap.resizable() && cap.desktop_size() != desk {
                        resized!();
                    }
                }
                ToAgent::Ack(_) => {
                    screen.in_flight = screen.in_flight.saturating_sub(1);
                    screen.flight_sizes.pop_front();
                }
                ToAgent::Call(true) => match chat.ring() {
                    Ok(()) => {
                        call = Some(Call::Ringing);
                        send(enc, &ToClient::CallState(crate::chat::CALL_RINGING)).map_err(io_err)?;
                    }
                    Err(e) => {
                        send(enc, &ToClient::Notice(crate::lang::fill(n!("Nobody can answer at that computer: {}"), &[&e]))).map_err(io_err)?;
                        send(enc, &ToClient::CallState(crate::chat::CALL_ENDED)).map_err(io_err)?;
                    }
                },
                ToAgent::Call(false) => {
                    if call.take().is_some() {
                        chat.hung_up();
                        send(enc, &ToClient::CallState(crate::chat::CALL_ENDED)).map_err(io_err)?;
                    }
                }
                ToAgent::Voice(p) => {
                    if let Some(Call::Talking { player: Some(player), .. }) = call.as_mut() {
                        player.push(&p);
                    }
                }
                ToAgent::PortOpen { id, host, port } => {
                    let dest = shown_dest(&host, port);
                    let refused = ports.open(id, host, port);
                    // (Through a proxy it is the network, wherever each connection goes.)
                    if refused.is_none() {
                        if !declared.is_empty() {
                            declared.opened(&dest);
                            port_use = declared.uses();
                        } else if tunnel != Some(crate::proto::TUNNEL_SOCKS) {
                            port_use = Some(dest);
                        }
                    }
                    if let Some(m) = refused {
                        send(enc, &m).map_err(io_err)?;
                    }
                }
                ToAgent::PortData { id, data } => {
                    if let Some(m) = ports.data(id, data) {
                        send(enc, &m).map_err(io_err)?;
                    }
                }
                ToAgent::PortClose { id } => ports.close(id),
                ToAgent::PortEof { id } => {
                    if let Some(m) = ports.eof(id) {
                        send(enc, &m).map_err(io_err)?;
                    }
                }
                ToAgent::PortWindow { id, add } => ports.window(id, add),
                ToAgent::TunnelMore { add, kind, host, port } => {
                    if kind & crate::proto::TUNNEL_COUNTS != 0 {
                        ports.counts();
                    }
                    let kind = kind & !crate::proto::TUNNEL_COUNTS;
                    let shown = match kind {
                        crate::proto::TUNNEL_LOCAL => shown_dest(&host, port),
                        crate::proto::TUNNEL_SOCKS => crate::chat::NETWORK.to_string(),
                        crate::proto::TUNNEL_REMOTE => shown_dest("localhost", port),
                        _ => continue,
                    };
                    // Only forwards on it from now on, as after `Tunnel`.
                    tunnel = Some(kind);
                    ports.halves();
                    ports.shares();
                    screen.paused = true;
                    _plain = None;
                    if cap.name() != "none" {
                        held.release(cap.as_mut());
                        *cap = Box::new(capture::NoScreen(String::new()));
                    }
                    if !add {
                        if kind == crate::proto::TUNNEL_REMOTE {
                            ports.unlisten(port);
                        }
                        declared.remove(kind, &shown);
                    } else if kind == crate::proto::TUNNEL_REMOTE && declared.has(kind, &shown) {
                        send(enc, &ToClient::PortListening2 { port, ok: false, text: format!("127.0.0.1:{port}: already opened through this connection") }).map_err(io_err)?;
                    } else {
                        // (Answered either way: the viewer pairs answers with what it asked.)
                        let opened = if kind == crate::proto::TUNNEL_REMOTE { ports.listen(port) } else { Ok(()) };
                        if kind == crate::proto::TUNNEL_REMOTE {
                            send(enc, &ToClient::PortListening2 { port, ok: opened.is_ok(), text: opened.clone().err().unwrap_or_default() }).map_err(io_err)?;
                        }
                        if opened.is_ok() {
                            declared.add(kind, shown);
                        }
                    }
                    port_use = declared.uses();
                }
                ToAgent::Tunnel { kind, host, port } => {
                    if kind & crate::proto::TUNNEL_COUNTS != 0 {
                        ports.counts();
                    }
                    let kind = kind & !crate::proto::TUNNEL_COUNTS;
                    match kind {
                        crate::proto::TUNNEL_LOCAL => port_use = Some(shown_dest(&host, port)),
                        crate::proto::TUNNEL_SOCKS => port_use = Some(crate::chat::NETWORK.into()),
                        crate::proto::TUNNEL_REMOTE => {
                            let opened = ports.listen(port);
                            if opened.is_ok() {
                                port_use = Some(shown_dest("localhost", port));
                            }
                            send(enc, &ToClient::PortListening { ok: opened.is_ok(), text: opened.err().unwrap_or_default() }).map_err(io_err)?;
                        }
                        _ => continue,
                    }
                    tunnel = Some(kind);
                    ports.halves();
                    // No pictures on it, as after `Pause`, and the screen is let go of: the
                    // desktop does not show it as shared (GNOME's mark in its top bar).
                    screen.paused = true;
                    // (Awake still, for the tunnel; the desktop's own background is back.)
                    _plain = None;
                    if cap.name() != "none" {
                        held.release(cap.as_mut());
                        *cap = Box::new(capture::NoScreen(String::new()));
                    }
                }
                // Files copied at the viewer and sent over: on the clipboard here, then pasted.
                ToAgent::PasteFiles { batch, names } => {
                    let dir = crate::files::clipboard_dir(&batch);
                    // Names in the batch's folder alone: no part that climbs out of it.
                    let inside = |n: &str| !n.is_empty() && std::path::Path::new(n).components().all(|c| matches!(c, std::path::Component::Normal(_)));
                    let paths: Vec<_> = names.iter().filter(|n| inside(n)).map(|n| dir.join(n)).filter(|p| p.starts_with(&dir) && p.exists()).collect();
                    if allowed & crate::grant::CLIPBOARD == 0 {
                        send(enc, &ToClient::Notice(n!("The person at that computer does not let you use the clipboard.").into())).map_err(io_err)?;
                    } else if paths.is_empty() || !clip.set_files(paths) {
                        send(enc, &ToClient::Notice(n!("The files could not be put on that computer's clipboard.").into())).map_err(io_err)?;
                    } else if allowed & crate::grant::CONTROL != 0 {
                        // Pasted where the person is, as one with the keyboard would; without it they
                        // wait on the clipboard.
                        shortcut(cap.as_mut(), 'v');
                    }
                }
                ToAgent::Host { act, on } => {
                    if act != crate::hostctl::QUERY {
                        let text = host.act(act, on).unwrap_or_else(|e| crate::lang::fill(n!("That computer: {}"), &[&e]));
                        send(enc, &ToClient::Notice(text)).map_err(io_err)?;
                    }
                    let can = if allowed & crate::grant::POWER != 0 { crate::hostctl::can() } else { 0 };
                    send(enc, &ToClient::HostState { can, on: host.on() }).map_err(io_err)?;
                }
                ToAgent::Refresh => {
                    screen.prev = None;
                    screen.one_shot = true;
                    screen.vid.restart();
                }
                ToAgent::Pause(on) => {
                    screen.paused = on;
                    if !on {
                        screen.prev = None;
                    }
                }
                ToAgent::Snapshot => {
                    // Some backends only deliver a picture when the screen changes; wait a little for one.
                    for _ in 0..40 {
                        if let Some(img) = cap.grab()? {
                            if let Some(r) = rec.0.as_mut() {
                                r.picture(&img);
                            }
                            screen.last = Some(img);
                            screen.fresh = true;
                        }
                        // The shared window closed or changed size: fit the capture first, then grab again.
                        if cap.desktop_size() != desk {
                            resized!();
                            continue;
                        }
                        // Before the first settings no size is known, so any picture will do.
                        if screen.last.as_ref().is_some_and(|i| settings.is_none() || (i.w, i.h) == screen.size) {
                            break;
                        }
                        thread::sleep(Duration::from_millis(50));
                    }
                    let m = match screen.last.as_ref().map(crate::shot::png_from_bgrx) {
                        Some(Ok(png)) => ToClient::Snapshot(png),
                        Some(Err(e)) => ToClient::Notice(crate::lang::fill(n!("Screenshot: {}"), &[&e])),
                        // No screen to share at all: why (what NoScreen holds).
                        None if cap.name() == "none" => ToClient::Notice(crate::lang::fill(n!("Screenshot: no screen to share: {}"), &[&cap.windows().err().unwrap_or_default()])),
                        None => ToClient::Notice(n!("Screenshot: no picture yet").into()),
                    };
                    send(enc, &m).map_err(io_err)?;
                }
                ToAgent::Ping(t) => send(enc, &ToClient::Pong(t)).map_err(io_err)?,
                ToAgent::Hello { can, .. } => {
                    send(enc, &ToClient::Version(env!("CARGO_PKG_VERSION").into())).map_err(io_err)?;
                    #[cfg(windows)]
                    if can & crate::proto::VIEWER_AGENT_INFO != 0 && cap.name() == "windows" {
                        send(enc, &ToClient::AgentInfo {
                            build: env!("SSHREMOTE_BUILD").into(),
                            elevated: crate::admin::elevated(),
                            service: crate::service::input_service_state().into(),
                        }).map_err(io_err)?;
                    }
                    #[cfg(not(windows))]
                    let _ = can;
                }
                ToAgent::Key { keysym, mods } => report(cap.input(Input::Key { keysym, mods })),
                ToAgent::Text(text) => put_text(&text, &mut typed, &mut clip, cap.as_mut()),
                ToAgent::Pointer { x, y } => {
                    let img = screen.last.as_ref().map_or(desk, |i| (i.w, i.h));
                    let sx = (x as f64 + 0.5) * desk.0 as f64 / img.0.max(1) as f64;
                    let sy = (y as f64 + 0.5) * desk.1 as f64 / img.1.max(1) as f64;
                    report(cap.input(Input::Move { x: sx, y: sy }));
                    pointer.moved((sx as i32, sy as i32), Instant::now());
                    shared.moved((origin.0 + sx as i32, origin.1 + sy as i32));
                }
                ToAgent::PointerBy { dx, dy } => {
                    if let Err(e) = cap.input(Input::MoveBy { dx: dx as i32, dy: dy as i32 }) {
                        if e == crate::capture::WHOLE_SCREEN_MOUSE && told_outside.is_none_or(|t| t.elapsed() > Duration::from_secs(4)) {
                            told_outside = Some(Instant::now());
                            send(enc, &ToClient::Notice(e)).map_err(io_err)?;
                        } else if e != crate::capture::WHOLE_SCREEN_MOUSE {
                            report(Err(e));
                        }
                    }
                }
                ToAgent::Button { button, pressed } => {
                    held.button(button, pressed);
                    // A click the shared window does not take: say once in a while how to get out.
                    if let Err(e) = cap.input(Input::Button { button, pressed }) {
                        if e == crate::capture::OUTSIDE && told_outside.is_none_or(|t| t.elapsed() > Duration::from_secs(4)) {
                            told_outside = Some(Instant::now());
                            send(enc, &ToClient::Notice(e)).map_err(io_err)?;
                        } else {
                            report(Err(e));
                        }
                    }
                }
                ToAgent::Scroll { steps } => report(cap.input(Input::Scroll { steps: steps as i32 })),
                ToAgent::HScroll { steps } => report(cap.input(Input::HScroll { steps: steps as i32 })),
                ToAgent::KeyState { keysym, down } => {
                    held.key(keysym, down);
                    report(cap.input(Input::KeyState { keysym, down }));
                }
                ToAgent::SecureAttention => report(cap.input(Input::SecureAttention)),
                ToAgent::Clipboard(text) => clip.set(text),
                // A picture for the paste the viewer sends next.
                ToAgent::Density(d) => cap.set_density(d as f64 / 100.0),
                ToAgent::ClipImage(png) if png.is_empty() => {}
                ToAgent::ClipImage(png) => {
                    if !clip.set_image(png) {
                        send(enc, &ToClient::Notice(n!("The picture could not be put on that computer's clipboard").into())).map_err(io_err)?;
                    }
                }
                ToAgent::FileStart { id, size, dir, name } => {
                    let (dir, name) = upload_place(&dir, name);
                    if let Some(m) = inbox.start_in(id, size, &dir, &name) {
                        send(enc, &m.into_client()).map_err(io_err)?;
                    }
                }
                ToAgent::Resumes => inbox.keep_broken = true,
                // Remote access asks the person here (`access::Frames`).
                ToAgent::AskElevation => {}
                ToAgent::SharePointer(name) => shared.set((!name.trim().is_empty()).then_some(name)),
                ToAgent::OnTaken(n) => inbox.on_taken = crate::files::OnTaken::from_u8(n),
                // The sides switch: the person here gets a window onto the viewer's computer.
                ToAgent::SwitchSides { address, password } => {
                    let text = if !by_id() || allowed & crate::grant::CONTROL == 0 {
                        n!("The sides switch only for a session by ID with the keyboard and mouse.").to_string()
                    } else {
                        match open_viewer_here(&address, &password) {
                            Ok(()) => n!("A window onto your computer opened there: the person there sees it and works on it now.").to_string(),
                            Err(e) => crate::lang::fill(n!("The sides did not switch: {}"), &[&e]),
                        }
                    };
                    send(enc, &ToClient::Notice(text)).map_err(io_err)?;
                }
                ToAgent::TrustMe { proves } => {
                    let mut kept = TRUST.lock().unwrap_or_else(|e| e.into_inner());
                    // A viewer that would give the token itself (to whoever plays this computer)
                    // gets none, and is told why (in English: only one before 0.33.38 asks so).
                    let m = if proves {
                        kept.take().map(ToClient::Trusted)
                    } else {
                        kept.as_ref().map(|_| ToClient::Notice("This device could not be trusted there: that computer trusts sshremote 0.33.38 or later only. Update it here.".into()))
                    };
                    drop(kept);
                    if let Some(m) = m {
                        send(enc, &m).map_err(io_err)?;
                    }
                }
                ToAgent::TrustToken(_) => {}
                ToAgent::FileResume { id, size, from, tail, dir, name } => {
                    let (dir, name) = upload_place(&dir, name);
                    let m = match inbox.resume_in(id, size, &dir, &name, from, tail) {
                        Ok(from) => ToClient::FileFrom { id, from },
                        Err(note) => note.into_client(),
                    };
                    send(enc, &m).map_err(io_err)?;
                }
                ToAgent::FetchFrom { tag, path, name, from, tail } => {
                    for m in outbox.fetch_from(&path, tag, &name, from, tail) {
                        send(enc, &m).map_err(io_err)?;
                    }
                }
                ToAgent::FileData { id, data } => {
                    if let Some(m) = inbox.data(id, &data) {
                        send(enc, &m.into_client()).map_err(io_err)?;
                    }
                    if inbox.left_broken() {
                        inbox.tidy();
                    }
                }
                ToAgent::FileEnd { id } => {
                    if let Some(m) = inbox.end(id, true, "") {
                        send(enc, &m.into_client()).map_err(io_err)?;
                    }
                }
                ToAgent::ListDir { path } => send(enc, &crate::files::list(&path)).map_err(io_err)?,
                ToAgent::Fetch { tag, path } => {
                    for m in outbox.fetch(&path, tag) {
                        send(enc, &m).map_err(io_err)?;
                    }
                }
                ToAgent::FetchAck { id, received } => outbox.ack(id, received),
                ToAgent::FileOp { op, path, arg } => send(enc, &crate::files::op(op, &path, &arg)).map_err(io_err)?,
                ToAgent::TermOpen { id, cols, rows } => {
                    if let Some(m) = terms.open(id, cols, rows) {
                        send(enc, &m).map_err(io_err)?;
                    }
                }
                ToAgent::TermInput { id, data } => terms.input(id, &data),
                ToAgent::TermResize { id, cols, rows } => terms.resize(id, cols, rows),
                ToAgent::TermClose { id } => terms.close(id),
                ToAgent::FetchCancel { id, tag } => {
                    for m in outbox.cancel(id, tag) {
                        send(enc, &m).map_err(io_err)?;
                    }
                }
                ToAgent::Chat(text) => {
                    if let Err(e) = chat.show(&crate::chat::trimmed(&text)) {
                        send(enc, &ToClient::Notice(crate::lang::fill(n!("Chat: {}"), &[&e]))).map_err(io_err)?;
                    }
                }
                ToAgent::Audio(on) => {
                    sound = None;
                    if on {
                        match crate::audio::capture() {
                            Ok(c) => sound = Some(c.waking(poke.clone())),
                            Err(e) => send(enc, &ToClient::Notice(crate::lang::fill(n!("Sound: {}"), &[&e]))).map_err(io_err)?,
                        }
                    }
                }
                ToAgent::SelectMonitor(i) => {
                    if let Err(e) = cap.select(i as usize) {
                        // The viewer hears why (a camera another program holds, one unplugged).
                        send(enc, &ToClient::Notice(e)).map_err(io_err)?;
                        continue;
                    }
                    // A camera looked at by someone who came by the ID is never a secret from
                    // the person in front of it.
                    if cap.name() == "camera"
                        && by_id()
                        && let Some(m) = cap.monitors().get(cap.current())
                    {
                        let _ = chat.show(&format!("(The viewer is looking at {}.)", m.name.replacen("Camera: ", "your camera ", 1)));
                    }
                    // A monitor shows all of it (not a window shared before); a camera is itself.
                    if cap.name() != "camera"
                        && let Ok(text) = cap.share(crate::capture::Share::Screen)
                    {
                        send(enc, &ToClient::Sharing { kind: 0, text }).map_err(io_err)?;
                        ui.pin(0, None, None);
                    }
                    send(enc, &modes(cap.as_ref(), screens)).map_err(io_err)?;
                    resized!();
                }
                ToAgent::SetMode { w, h } => {
                    let id = if cap.name() == "camera" { None } else { screens.screen(cap.screen_id()) };
                    // The picture stops only for a change that is going to be made.
                    let done = match id.map(|id| screens.plan(&id, w, h).map(|p| (id, p))) {
                        Some(Ok((id, Some((w, h))))) => {
                            cap.screen_changing();
                            let done = screens.set(&id, w, h);
                            // The capture finds the screen at its new size; the viewer then hears it.
                            cap.screen_changed();
                            done
                        }
                        Some(Ok((_, None))) => Ok(()),
                        Some(Err(e)) => Err(e),
                        None => Err(n!("The resolution of that screen cannot be set from here.").to_string()),
                    };
                    if let Err(e) = done {
                        send(enc, &ToClient::Notice(e)).map_err(io_err)?;
                    }
                    send(enc, &modes(cap.as_ref(), screens)).map_err(io_err)?;
                    // Said at once, also to a viewer whose pictures are paused (one taking screenshots).
                    if cap.desktop_size() != desk {
                        resized!();
                    }
                }
                ToAgent::Prints(on) => {
                    spool = (on && printer).then(crate::print::Spool::new).flatten().map(|s| (s, Instant::now() - Duration::from_secs(1)));
                }
                ToAgent::Printed(id) => {
                    if let Some((s, _)) = spool.as_mut() {
                        s.done(id);
                    }
                }
                ToAgent::AddScreen { w, h } => {
                    match screens.add(w, h) {
                        // The viewer hears of it once the capture lists it.
                        Ok(id) => hear_of(cap.as_mut(), &id, true),
                        Err(e) => send(enc, &ToClient::Notice(e)).map_err(io_err)?,
                    }
                    send(enc, &monitors(cap.as_ref(), screens)).map_err(io_err)?;
                }
                ToAgent::RemoveScreen(name) => {
                    // Named as the viewer has it in `Monitors`; the system's name for it is its id.
                    let id = cap.monitors().iter().position(|m| m.name == name).and_then(|i| cap.screen_ids().get(i).cloned()).unwrap_or(name);
                    // Shown here: the first screen of the computer's own shows in its place.
                    if screens.added(&id)
                        && cap.screen_id().as_deref() == Some(id.as_str())
                        && let Some(i) = cap.screen_ids().iter().position(|s| !screens.added(s))
                        && cap.select(i).is_ok()
                    {
                        send(enc, &modes(cap.as_ref(), screens)).map_err(io_err)?;
                        resized!();
                    }
                    match screens.remove(&id) {
                        Ok(()) => hear_of(cap.as_mut(), &id, false),
                        Err(e) => send(enc, &ToClient::Notice(e)).map_err(io_err)?,
                    }
                    send(enc, &monitors(cap.as_ref(), screens)).map_err(io_err)?;
                    if cap.desktop_size() != desk {
                        resized!();
                    }
                }
                ToAgent::ListWindows => {
                    let m = match cap.windows() {
                        Ok(list) => ToClient::WindowList { list, error: String::new() },
                        Err(error) => ToClient::WindowList { list: Vec::new(), error },
                    };
                    send(enc, &m).map_err(io_err)?;
                }
                ToAgent::UiState { text, max } => {
                    let scope = crate::ui::Scope { window: cap.shared_window(), app: cap.shared_app(), pid: cap.shared_pid(), scale: cap.pixels_per_point() };
                    #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
                    let mut tree = ui.state(cap.origin(), cap.desktop_size(), &scope, text, max.max(1) as usize);
                    // Accessibility lists panels, the desktop's background and a panel's own pop-ups
                    // as windows too: where the screen lists the windows it could bring forward, those
                    // are the ones offered (by their numbers as listed, which focusing goes by).
                    #[cfg(target_os = "linux")]
                    if let (ToClient::UiTree { windows, .. }, Ok(real)) = (&mut tree, cap.windows())
                        && !real.is_empty()
                    {
                        windows.retain(|(_, name)| real.iter().any(|w| w.title == *name));
                    }
                    send(enc, &tree).map_err(io_err)?;
                }
                ToAgent::UiAct { target, act, text } => {
                    let reply = match ui.act(target, act, &text) {
                        Ok(crate::ui::Outcome::Done(t)) => ToClient::UiDone { ok: true, text: t },
                        Ok(crate::ui::Outcome::ClickAt { x, y, button, double }) => {
                            report(cap.input(Input::Move { x, y }));
                            for _ in 0..if double { 2 } else { 1 } {
                                report(cap.input(Input::Button { button, pressed: true }));
                                report(cap.input(Input::Button { button, pressed: false }));
                            }
                            ToClient::UiDone { ok: true, text: "clicked".into() }
                        }
                        // Typing nothing clears nothing.
                        Ok(crate::ui::Outcome::Type { text, replace: true }) if pieces(&text).is_empty() => {
                            ToClient::UiDone { ok: false, text: "this control cannot be emptied directly; click it, select all and press delete".into() }
                        }
                        Ok(crate::ui::Outcome::Type { text, replace }) => {
                            // The program tells its input method of the control that took the focus.
                            #[cfg(target_os = "linux")]
                            std::thread::sleep(Duration::from_millis(60));
                            if replace {
                                let m = cap.shortcut_key();
                                for (k, down) in [(m, true), ('a' as u32, true), ('a' as u32, false), (m, false)] {
                                    queued.push(ToAgent::KeyState { keysym: k, down });
                                }
                            }
                            // As written, whatever input method is on there.
                            queued.push(ToAgent::Text(text));
                            ToClient::UiDone { ok: true, text: "typed".into() }
                        }
                        Ok(crate::ui::Outcome::Raise { title, focused }) => {
                            // The window manager brings it forward where the screen can ask it;
                            // the focus accessibility gave is all there is elsewhere.
                            let raised = cap.windows().ok().and_then(|list| list.into_iter().find(|w| w.title == title)).map(|w| cap.bring_forward(w.id));
                            // Under Wayland the compositor, where it can be asked.
                            #[cfg(target_os = "linux")]
                            let raised = raised.or_else(|| crate::ui::raise::by_title(&title));
                            match raised {
                                Some(Ok(())) => ToClient::UiDone { ok: true, text: format!("brought \"{title}\" to the front") },
                                _ if focused => ToClient::UiDone { ok: true, text: "asked the window to come forward".into() },
                                Some(Err(e)) => ToClient::UiDone { ok: false, text: e },
                                None => ToClient::UiDone { ok: false, text: "this desktop does not let programs bring windows to the front; click the window instead".into() },
                            }
                        }
                        Err(e) => ToClient::UiDone { ok: false, text: e },
                    };
                    send(enc, &reply).map_err(io_err)?;
                }
                ToAgent::PickOnRemote => match cap.pick() {
                    Ok(text) => {
                        send(enc, &ToClient::Sharing { kind: 0, text: n!("the whole screen").into() }).map_err(io_err)?;
                        resized!();
                        send(enc, &ToClient::Notice(text)).map_err(io_err)?;
                    }
                    Err(e) => send(enc, &ToClient::Notice(crate::lang::fill(n!("Sharing: {}"), &[&e]))).map_err(io_err)?,
                },
                ToAgent::InstallHelper => {
                    let reply = match cap.install_helper() {
                        Ok(text) => ToClient::HelperInstalled { ok: true, text },
                        Err(e) => ToClient::HelperInstalled { ok: false, text: crate::lang::fill(n!("Could not install the helper: {}"), &[&e]) },
                    };
                    send(enc, &reply).map_err(io_err)?;
                }
                ToAgent::Apps => {
                    let list = crate::apps::list();
                    let error = if list.is_empty() { n!("no programs were found on that computer").to_string() } else { String::new() };
                    let list = list.into_iter().map(|a| (a.id, a.name, a.detail)).collect();
                    send(enc, &ToClient::AppList { list, error }).map_err(io_err)?;
                }
                ToAgent::Launch { kind, text } => match Launching::start(cap.as_ref(), kind, &text) {
                    Ok(l) => launching = Some(l),
                    Err(e) => send(enc, &ToClient::Launched { ok: false, text: e }).map_err(io_err)?,
                },
                ToAgent::Share(scope) => {
                    let kind = scope.to_wire().0;
                    let (pid, title) = shared_window(cap.as_ref(), scope);
                    match cap.share(scope) {
                        Ok(text) => {
                            send(enc, &ToClient::Sharing { kind, text }).map_err(io_err)?;
                            ui.pin(kind, pid, title.as_deref());
                            resized!();
                        }
                        Err(e) => send(enc, &ToClient::Notice(crate::lang::fill(n!("Sharing: {}"), &[&e]))).map_err(io_err)?,
                    }
                }
            }
        }
        if ending || typed.due(more.load(std::sync::atomic::Ordering::Relaxed)).is_some_and(|at| at <= Instant::now()) {
            paste(&mut typed, &mut clip, cap.as_mut());
        }
        if let Some(l) = launching.as_mut()
            && l.looked.elapsed() >= Duration::from_millis(300)
        {
            l.looked = Instant::now();
            let found = if l.unlisted.is_none() { l.window(cap.as_ref(), chat.pid()) } else { None };
            let late = l.since.elapsed() > Duration::from_secs(20);
            // Where windows cannot be listed it is said once the program had a moment to show.
            if l.unlisted.is_some() && l.since.elapsed() >= Duration::from_secs(3) {
                let e = l.unlisted.take().expect("checked");
                // In front at least, where it cannot be shown alone.
                #[cfg(target_os = "macos")]
                crate::capture::raise_new(&l.on_screen);
                launching = None;
                send(enc, &ToClient::Launched { ok: true, text: crate::lang::fill(n!("{} opened; it cannot be shown alone here ({})"), &[&e.0, &e.1]) }).map_err(io_err)?;
            } else if l.unlisted.is_none() && (found.is_some() || late) {
                let l = launching.take().expect("checked");
                // Its windows; File Explorer's own window alone (its program is the shell, with the
                // person's other folders open).
                let share = found.map(|(w, app)| if app.eq_ignore_ascii_case("explorer") { crate::shared::Share::Window(w) } else { crate::shared::Share::App(w) });
                let (pid, title) = share.map_or((None, None), |s| shared_window(cap.as_ref(), s));
                let reply = match share.map(|s| cap.share(s).map(|t| (s, t))) {
                    Some(Ok((s, text))) => {
                        let kind = s.to_wire().0;
                        send(enc, &ToClient::Sharing { kind, text }).map_err(io_err)?;
                        ui.pin(kind, pid, title.as_deref());
                        resized!();
                        ToClient::Launched { ok: true, text: crate::lang::fill(n!("{} opened, shown alone"), &[&l.what]) }
                    }
                    Some(Err(e)) => ToClient::Launched { ok: true, text: crate::lang::fill(n!("{} opened; it cannot be shown alone here ({})"), &[&l.what, &e]) },
                    None => ToClient::Launched { ok: true, text: crate::lang::fill(n!("{} opened, with no window of its own to show alone"), &[&l.what]) },
                };
                send(enc, &reply).map_err(io_err)?;
            }
        }
        if let Some((s, looked)) = spool.as_mut().filter(|(_, t)| t.elapsed() >= Duration::from_secs(1)) {
            *looked = Instant::now();
            for (id, name, size, path) in s.poll() {
                send(enc, &ToClient::PrintJob { id, size, name, path: path.to_string_lossy().into_owned() }).map_err(io_err)?;
            }
        }
        if host.taken_back() {
            send(enc, &ToClient::Notice(n!("The person at that computer took its keyboard and mouse back (Ctrl+P).").into())).map_err(io_err)?;
            send(enc, &ToClient::HostState { can: crate::hostctl::can(), on: host.on() }).map_err(io_err)?;
        }
        if let Some(Call::Talking { mic: Some(mic), .. }) = call.as_ref() {
            for p in mic.packets.try_iter() {
                send(enc, &ToClient::Voice(p)).map_err(io_err)?;
            }
        }
        // The person at the screen is told when a viewer by ID only uses a port and is sent no
        // picture, and when that ends.
        let uses = port_use.clone().filter(|_| screen.paused && !more_than_ports);
        if uses != told_uses {
            chat.uses(uses.as_deref());
            told_uses = uses;
        }
        if chat.to_tell {
            let _ = chat.notice(allowed);
        }
        for text in chat.replies() {
            // The call answered here: the microphone and the speakers here join it.
            if text == crate::chat::ANSWER && call.is_some() {
                let mic = crate::audio::microphone().map(|m| m.waking(poke.clone())).map_err(|e| send(enc, &ToClient::Notice(crate::lang::fill(n!("The microphone there: {}"), &[&e])))).ok();
                let player = crate::audio::Player::new().map_err(|e| send(enc, &ToClient::Notice(crate::lang::fill(n!("The speakers there: {}"), &[&e])))).ok();
                call = Some(Call::Talking { mic, player });
                send(enc, &ToClient::CallState(crate::chat::CALL_TALKING)).map_err(io_err)?;
                continue;
            }
            if text == crate::chat::DECLINE || text == crate::chat::HANG_UP {
                let state = if text == crate::chat::DECLINE { crate::chat::CALL_DECLINED } else { crate::chat::CALL_ENDED };
                call = None;
                send(enc, &ToClient::CallState(state)).map_err(io_err)?;
                continue;
            }
            // The person at the screen ended it.
            if text == crate::chat::END || text == crate::chat::DENY {
                return Err(crate::chat::ENDED.into());
            }
            // The person at the screen changed what the viewer may do: what was taken away stops.
            if let Some(now) = text.strip_prefix(crate::chat::ALLOW).and_then(|b| b.parse::<u8>().ok()) {
                let now = now & crate::grant::ALL & most();
                let taken = allowed & !now;
                allowed = now;
                told_off = 0;
                if taken & crate::grant::CONTROL != 0 {
                    held.release(cap.as_mut());
                    typed = Typed::default();
                }
                if taken & crate::grant::SOUND != 0 {
                    sound = None;
                    if call.take().is_some() {
                        chat.hung_up();
                        send(enc, &ToClient::CallState(crate::chat::CALL_ENDED)).map_err(io_err)?;
                    }
                }
                if taken & crate::grant::TERMINAL != 0 {
                    terms = crate::pty::Terms::waking(poke.clone());
                }
                if taken & crate::grant::FILES != 0 {
                    // What was under way is called off, not kept to go on with.
                    let keep = std::mem::take(&mut inbox.keep_broken);
                    (inbox, outbox) = (Default::default(), Default::default());
                    inbox.keep_broken = keep;
                }
                if taken & crate::grant::POWER != 0 {
                    host = crate::hostctl::HostCtl::default();
                }
                if taken & crate::grant::FILES != 0 {
                    spool = None;
                }
                if taken & crate::grant::PORTS != 0 {
                    ports = crate::porttunnel::Ports::waking(poke.clone());
                    // A connection that only forwards is told that it no longer may: its
                    // viewer closes it for good (until it is started anew).
                    if tunnel.take().is_some() {
                        port_use = None;
                        declared.clear();
                        let why = crate::grant::refusal(crate::grant::PORTS);
                        send(enc, &ToClient::PortListening { ok: false, text: why }).map_err(io_err)?;
                    }
                }
                send(enc, &ToClient::Allowed(allowed)).map_err(io_err)?;
                send(enc, &ToClient::Notice(crate::lang::fill(n!("The person at that computer now lets you use: {}."), &[&crate::grant::words(allowed)]))).map_err(io_err)?;
                continue;
            }
            send(enc, &ToClient::Chat(text)).map_err(io_err)?;
        }
        if let Some(c) = &sound {
            for p in c.packets.try_iter() {
                send(enc, &ToClient::Audio(p)).map_err(io_err)?;
            }
        }
        if let Some(e) = sound.as_ref().and_then(|c| c.failed.try_recv().ok()) {
            sound = None;
            send(enc, &ToClient::Notice(crate::lang::fill(n!("Sound: {}"), &[&e]))).map_err(io_err)?;
        }
        for m in terms.poll() {
            send(enc, &m).map_err(io_err)?;
        }
        // Downloads share the stream with the screen, a slice per turn.
        // A file or folder is opened as the person signed in (an agent run as SYSTEM); one who
        // signed out ends what is left of the downloads.
        #[cfg(windows)]
        let opens = outbox.opens_next();
        #[cfg(not(windows))]
        let opens = true;
        #[cfg(windows)]
        let _as_user = if opens {
            match files_as_user() {
                Ok(g) => g,
                Err(why) => {
                    for m in outbox.cancel_all(why) {
                        send(enc, &m).map_err(io_err)?;
                    }
                    None
                }
            }
        } else {
            None
        };
        // Only a turn that acts as the person opens the next file or folder (never one that
        // began in the middle of a file).
        for m in outbox.pump(256 << 10, opens) {
            send(enc, &m).map_err(io_err)?;
        }
        for m in ports.pump(256 << 10) {
            send(enc, &m).map_err(io_err)?;
        }
        shared.tick();
        if let Some(list) = shared.others() {
            send(enc, &ToClient::Pointers(list)).map_err(io_err)?;
        }
        if focus.1.elapsed() > Duration::from_millis(500) {
            focus.1 = Instant::now();
            if let Some((id, (x, y))) = cap.focused()
                && focus.0 != Some(id)
            {
                focus.0 = Some(id);
                send(enc, &ToClient::FocusAt { x, y }).map_err(io_err)?;
            }
        }
        match clip.poll() {
            Some(crate::clip::Copied::Text(text)) if allowed & crate::grant::CLIPBOARD != 0 && clip_way() != WAY_IN => {
                send(enc, &ToClient::Clipboard(text)).map_err(io_err)?;
            }
            // A picture copied here (a screenshot): onto the viewer's clipboard.
            Some(crate::clip::Copied::Image(png)) if allowed & crate::grant::CLIPBOARD != 0 && clip_way() != WAY_IN => {
                send(enc, &ToClient::ClipImage(png)).map_err(io_err)?;
            }
            // Files copied here: the viewer may fetch them onto its own clipboard.
            Some(crate::clip::Copied::Files(paths))
                if allowed & (crate::grant::CLIPBOARD | crate::grant::FILES) == crate::grant::CLIPBOARD | crate::grant::FILES && clip_way() != WAY_IN && files_way() != WAY_IN =>
            {
                send(enc, &ToClient::ClipFiles(paths.iter().map(|p| crate::files::clip_file(p)).collect())).map_err(io_err)?;
            }
            _ => {}
        }
        if let Some(text) = cap.notice() {
            send(enc, &ToClient::Notice(text)).map_err(io_err)?;
        }
        // The choice made in the desktop's sharing dialog, even while the picture is paused.
        match cap.poll_share() {
            Some(Ok((kind, text))) => {
                send(enc, &ToClient::Sharing { kind, text }).map_err(io_err)?;
                ui.pin(kind, None, None);
            }
            Some(Err(e)) => send(enc, &ToClient::Notice(crate::lang::fill(n!("Sharing: {}"), &[&e]))).map_err(io_err)?,
            None => {}
        }
        let (Some(s), Some(_)) = (settings, screen.reducer.as_ref()) else {
            // Recorded all the same before the viewer asks for pictures (one that drives the
            // computer by its keys and accessibility tree alone).
            if let Some(r) = rec.0.as_mut().filter(|r| r.wants())
                && let Ok(Some(img)) = cap.grab()
            {
                r.picture(&img);
                cap.recycle(img);
            }
            continue;
        };
        let now = Instant::now();
        pointer.follow(enc, cap.as_mut(), s.formats & crate::proto::FORMAT_POINTER != 0, now).map_err(io_err)?;
        // Grab only when a frame may go out: some backends copy the whole screen per grab.
        let light = screen.in_flight < IN_FLIGHT_SMALL && screen.flight_sizes.iter().sum::<usize>() < SMALL_BYTES;
        if screen.paused && !screen.one_shot {
            // Recorded all the same: a viewer that paused the picture (a program driving the
            // computer by snapshots) still acts on it.
            if let Some(r) = rec.0.as_mut().filter(|r| r.wants())
                && let Some(img) = cap.grab()?
            {
                r.picture(&img);
                if let Some(old) = screen.last.replace(img) {
                    cap.recycle(old);
                }
                screen.fresh = true;
            }
            continue;
        }
        if (screen.in_flight >= IN_FLIGHT && !light) || now < screen.due {
            continue;
        }
        if let Some(img) = cap.grab()? {
            if let Some(r) = rec.0.as_mut() {
                r.picture(&img);
            }
            if let Some(old) = screen.last.replace(img) {
                cap.recycle(old);
            }
            screen.fresh = true;
        }
        // A shared window was resized or moved to where its size changed.
        if cap.desktop_size() != desk {
            resized!();
            continue;
        }
        let interactive = interacted.is_some_and(|t| now.saturating_duration_since(t) < Duration::from_millis(150));
        screen.frame(enc, s, now, interactive)?;
    }
}

/// A voice call with the person at the screen (one a session).
#[allow(clippy::large_enum_variant)]
enum Call {
    Ringing,
    /// Answered: the microphone here and a player for the viewer's voice, as far as they opened.
    Talking { mic: Option<crate::audio::Capture>, player: Option<crate::audio::Player> },
}

/// Whether a viewer's message is seen to: what the person at the screen does not allow, what
/// would go against the way this computer lets things go, and what needs someone signed in are
/// answered here instead (each said once, in `told_off`).
fn gate(enc: &mut Wire, m: &ToAgent, allowed: u8, told_off: &mut u8, cap: &dyn capture::Capture) -> io::Result<bool> {
    // What the person at the screen does not allow is turned away, and said once.
    if let Some(need) = crate::grant::needed(m)
        && allowed & need == 0
    {
        // (Ports at a login or lock screen: nobody chose that, and a tunnel tries again later.)
        let why = if need == crate::grant::PORTS && nobody_signed_in(cap) { NOBODY.to_string() } else { crate::grant::refusal(need) };
        // A file's end follows its refused start: one answer is enough.
        if !matches!(m, ToAgent::FileEnd { .. }) {
            for r in refused(m, &why) {
                send(enc, &r)?;
            }
        }
        if let ToAgent::TermOpen { id, .. } = *m {
            send(enc, &ToClient::TermExit { id, text: why.clone() })?;
        }
        if *told_off & need == 0 {
            *told_off |= need;
            send(enc, &ToClient::Notice(why))?;
        }
        return Ok(false);
    }
    // One way only, as this computer is set to: what would go the other way is refused,
    // and the viewer told once.
    if let Some(why) = against_way(m, clip_way(), files_way()) {
        for r in refused(m, why) {
            send(enc, &r)?;
        }
        if matches!(m, ToAgent::Clipboard(_) | ToAgent::ClipImage(_) | ToAgent::PasteFiles { .. }) && *told_off & crate::grant::CLIPBOARD == 0 {
            *told_off |= crate::grant::CLIPBOARD;
            send(enc, &ToClient::Notice(why.into()))?;
        }
        return Ok(false);
    }
    if nobody_signed_in(cap)
        && matches!(
            m,
            ToAgent::ListDir { .. }
                | ToAgent::Fetch { .. }
                | ToAgent::FetchFrom { .. }
                | ToAgent::FileStart { .. }
                | ToAgent::FileData { .. }
                | ToAgent::FileResume { .. }
                | ToAgent::FileEnd { .. }
                | ToAgent::FileOp { .. }
                | ToAgent::PasteFiles { .. }
                | ToAgent::TermOpen { .. }
                | ToAgent::Launch { .. }
                | ToAgent::Apps
                | ToAgent::SwitchSides { .. }
                | ToAgent::InstallHelper
                | ToAgent::Chat(_)
                | ToAgent::Call(_)
        )
    {
        for r in refused(m, NOBODY) {
            send(enc, &r)?;
        }
        match *m {
            ToAgent::TermOpen { id, .. } => send(enc, &ToClient::TermExit { id, text: NOBODY.into() })?,
            ToAgent::Launch { .. } | ToAgent::PasteFiles { .. } | ToAgent::Chat(_) | ToAgent::SwitchSides { .. } => send(enc, &ToClient::Notice(NOBODY.into()))?,
            ToAgent::Apps => send(enc, &ToClient::AppList { list: Vec::new(), error: NOBODY.into() })?,
            ToAgent::InstallHelper => send(enc, &ToClient::HelperInstalled { ok: false, text: NOBODY.into() })?,
            ToAgent::Call(_) => send(enc, &ToClient::CallState(crate::chat::CALL_ENDED))?,
            _ => {}
        }
        return Ok(false);
    }
    Ok(true)
}

/// The pictures as they go to the viewer: the last capture, what the viewer has of it, and when
/// the next frame may go.
struct Screen {
    /// The size pictures are made at (`target`).
    size: (usize, usize),
    reducer: Option<Reducer>,
    last: Option<Image>,
    /// `last` came after the last frame was made of it.
    fresh: bool,
    /// The last capture as it was, while few colours are sent (`video::changed_tiles`).
    prev_img: Option<Image>,
    /// What the viewer has.
    prev: Option<Plane>,
    /// The frame being made waited a moment for a second paint (see `frame`).
    waited: bool,
    /// Paused: no frames unless the viewer asks for one with Refresh.
    paused: bool,
    one_shot: bool,
    /// Planes done with, filled again for the next frames: a fresh full-screen buffer each frame
    /// cost Windows milliseconds of page faults.
    spares: Vec<Vec<u8>>,
    vid: video::Video,
    colours: crate::color::Palette,
    in_flight: u32,
    /// Sizes of the frames in flight, oldest first, matched to acknowledgements in order.
    flight_sizes: std::collections::VecDeque<usize>,
    next_id: u32,
    due: Instant,
}

impl Screen {
    fn new() -> Screen {
        Screen {
            size: (0, 0),
            reducer: None,
            last: None,
            fresh: false,
            prev_img: None,
            prev: None,
            waited: false,
            paused: false,
            one_shot: false,
            spares: Vec::new(),
            vid: video::Video::new(),
            colours: crate::color::Palette::default(),
            in_flight: 0,
            flight_sizes: std::collections::VecDeque::new(),
            next_id: 1,
            due: Instant::now(),
        }
    }

    /// The next frame of the last capture, sent when something changed; or a moment's wait for
    /// a second paint.
    fn frame(&mut self, enc: &mut Wire, s: Settings, now: Instant, interactive: bool) -> Result<(), String> {
        let io_err = |e: io::Error| e.to_string();
        let Some(red) = self.reducer.as_ref() else {
            return Ok(());
        };
        let Some(img) = self.last.as_ref().filter(|i| (i.w, i.h) == self.size) else {
            return Ok(());
        };
        // A film gone still is looked at once more, to send its pixels losslessly.
        if !self.fresh && self.prev.is_some() && !self.vid.quiet() {
            return Ok(());
        }
        self.fresh = false;
        let plane = red.reduce_into(img, self.spares.pop().unwrap_or_default());
        // A whole new picture: the viewer starts its palette over too.
        let whole = self.prev.is_none();
        let mut rects = diff(self.prev.as_ref(), &plane);
        let found = self.prev.as_ref().and_then(|p| scroll::find(p, &plane, &rects));
        // Most of the screen changing often comes as two paints a moment apart (a window, then
        // what is in it): one frame's wait sends them as one. Not a scroll, a film or a frame asked for.
        let most = rects.iter().map(|r| r.w * r.h).sum::<usize>() * 2 > plane.w * plane.h;
        if most && !interactive && !whole && !self.one_shot && !self.waited && found.is_none() && self.vid.region.is_none() {
            self.waited = true;
            self.fresh = true;
            self.due = now + Duration::from_millis(34);
            self.spares.push(plane.data);
            return Ok(());
        }
        self.waited = false;
        self.one_shot = false;
        let mut moves = Vec::new();
        let mut scrolled = false;
        if let Some(m) = found
            && let Some(mut moved) = self.prev.take()
        {
            // The previous screen is replaced below anyway, so it is moved in place, not copied.
            scroll::apply(&mut moved.data, moved.w, moved.mode.bpp(), &m);
            let after = diff(Some(&moved), &plane);
            // A move that leaves most of the change unexplained still saves what it explains, but
            // is a likeness rather than a scroll to the film finder: a film panning in few colours
            // matches itself shifted here and there.
            let area = |rs: &[crate::color::Rect]| rs.iter().map(|r| r.w * r.h).sum::<usize>();
            scrolled = area(&after) * 2 <= area(&rects);
            rects = after;
            moves.push(m);
            self.spares.push(moved.data);
        } else if s.formats & crate::proto::FORMAT_SIDEWAYS != 0
            && let Some(p) = self.prev.as_ref()
        {
            // Text moving along its line as a character is typed into it (not in a film).
            let text: Vec<_> = rects.iter().filter(|r| self.vid.region.is_none_or(|v| !video::overlaps(r, &v))).copied().collect();
            let found = scroll::sideways(p, &plane, &text);
            if !found.is_empty() {
                let mut data = self.spares.pop().unwrap_or_default();
                data.clear();
                data.extend_from_slice(&p.data);
                let mut moved = Plane { data, ..*p };
                for m in &found {
                    scroll::apply(&mut moved.data, moved.w, moved.mode.bpp(), m);
                }
                let after = diff(Some(&moved), &plane);
                let area = |rs: &[crate::color::Rect]| rs.iter().map(|r| r.w * r.h).sum::<usize>();
                if area(&after) * 4 <= area(&rects) * 3 {
                    rects = after;
                    moves = found;
                }
                self.spares.push(moved.data);
            }
        }
        let mut video_part = None;
        // A film goes as one at every number of colours: frame after frame of it as tiles would
        // cost a black and white picture more than a colour one. Fewer colours, a grey film.
        let grey = !matches!(plane.mode, Mode::Color256 | Mode::True);
        // In few colours most of a film's pixels keep their shade from one frame to the next, so
        // it is told by what the screen itself did.
        let watched = match (&self.prev_img, grey) {
            (Some(p), true) => video::changed_tiles(p, img),
            _ => rects.clone(),
        };
        // A whole new picture (a start, a refresh) is no change of the screen: it makes no film,
        // and shows a film playing as one.
        let watched = if whole { self.vid.region.map(|r| vec![r]).unwrap_or_default() } else { watched };
        self.prev_img = grey.then(|| Image { w: img.w, h: img.h, stride: img.stride, data: img.data.clone() });
        if let video::Event::Ended(r) = self.vid.observe(plane.w, plane.h, &watched, scrolled, &|r| crate::color::rich(img, r), &|r| crate::color::photo_cell(img, r)) {
            // Its pixels went as a film: they go again losslessly, tile by tile, but for the
            // tiles this frame sends whole anyway.
            let inside = |c: &crate::color::Rect, t: &crate::color::Rect| c.x <= t.x && c.y <= t.y && c.x + c.w >= t.x + t.w && c.y + c.h >= t.y + t.h;
            for ty in (r.y..r.y + r.h).step_by(32) {
                for tx in (r.x..r.x + r.w).step_by(32) {
                    let t = crate::color::Rect { x: tx, y: ty, w: 32.min(r.x + r.w - tx), h: 32.min(r.y + r.h - ty) };
                    if !rects.iter().any(|c| inside(c, &t)) {
                        rects.push(t);
                    }
                }
            }
        }
        if let Some(reg) = self.vid.region {
            if watched.iter().any(|r| video::overlaps(r, &reg)) {
                let rate =
                    (reg.w * reg.h) as f64 * s.fps as f64 * if plane.mode == Mode::True { 0.08 } else { 0.04 };
                let data = self.vid.encode(img, s.fps, rate.clamp(150e3, 6e6) as u32, grey)?;
                let (x, y, w, h) = (reg.x as u16, reg.y as u16, reg.w as u16, reg.h as u16);
                video_part = Some(Tile { x, y, w, h, data });
            }
            rects = rects.iter().flat_map(|r| video::subtract(r, &reg)).collect();
        }
        if let Some(old) = self.prev.replace(plane) {
            self.spares.push(old.data);
        }
        self.spares.truncate(2);
        if rects.is_empty() && moves.is_empty() && video_part.is_none() {
            self.due = now + Duration::from_millis(1000 / s.fps.max(1) as u64);
            return Ok(());
        }
        let plane = self.prev.as_ref().unwrap();
        let palette = plane.mode == Mode::True && s.formats & crate::proto::FORMAT_PALETTE != 0;
        let wide = s.formats & crate::proto::FORMAT_WIDE != 0;
        let rects = crate::color::join_rows(plane, &rects, palette, wide);
        let (palette, data) = if palette {
            let (fresh, changed, data) = self.colours.pack(plane, &rects, whole, wide);
            (Some((fresh, changed)), data)
        } else {
            (None, rects.iter().map(|r| pack(plane, r.x, r.y, r.w, r.h)).collect())
        };
        let tiles = rects
            .iter()
            .zip(data)
            .map(|(r, data)| Tile { x: r.x as u16, y: r.y as u16, w: r.w as u16, h: r.h as u16, data })
            .collect();
        let frame = Frame {
            id: self.next_id,
            w: plane.w as u16,
            h: plane.h as u16,
            mode: plane.mode,
            moves,
            palette,
            tiles,
            video: video_part,
        };
        self.next_id = self.next_id.wrapping_add(1);
        let bytes = frame.payload_size();
        enc.queue(Output::Picture(frame)).map_err(io_err)?;
        self.in_flight += 1;
        self.flight_sizes.push_back(bytes);
        self.due = now + Duration::from_millis(1000 / s.fps.max(1) as u64);
        Ok(())
    }
}

/// The pointer as a viewer that draws it itself sees it: apart from the pictures, its shape sent
/// as it changes and its place as the host moves it (not where the viewer just put it).
#[derive(Default)]
struct PointerApart {
    asked: bool,
    apart: bool,
    /// What the viewer was told last.
    at: Option<Option<(i16, i16)>>,
    /// Where the viewer moved it lately, in the host's pixels: a host tells where its pointer is
    /// a moment late, while the viewer has moved it on.
    moved_to: std::collections::VecDeque<((i32, i32), Instant)>,
    due: Option<Instant>,
}

impl PointerApart {
    fn follow(&mut self, enc: &mut Wire, cap: &mut dyn capture::Capture, asked: bool, now: Instant) -> io::Result<()> {
        if asked != self.asked {
            (self.asked, self.at) = (asked, None);
            self.apart = cap.pointer_apart(asked) && asked;
        }
        if !self.apart || self.due.is_some_and(|d| now < d) {
            return Ok(());
        }
        // As often as a screen refreshes.
        self.due = Some(now + Duration::from_millis(16));
        let (shape, at) = cap.pointer();
        if let Some(p) = shape {
            let (w, h, hot_x, hot_y) = (p.w as u16, p.h as u16, p.hot.0 as u16, p.hot.1 as u16);
            send(enc, &ToClient::PointerShape { w, h, hot_x, hot_y, rgba: p.rgba })?;
        }
        let at = at.map(|(x, y)| (x.clamp(-32768, 32767) as i16, y.clamp(-32768, 32767) as i16));
        if let Some(at) = self.news(at, now) {
            send(enc, &ToClient::PointerAt(at))?;
        }
        Ok(())
    }

    /// When the pointer is next looked at, while the viewer draws it.
    fn next_look(&self) -> Option<Instant> {
        self.apart.then(|| self.due.unwrap_or_else(Instant::now))
    }

    fn moved(&mut self, to: (i32, i32), now: Instant) {
        while self.moved_to.front().is_some_and(|m| now.duration_since(m.1) > Duration::from_millis(300)) || self.moved_to.len() >= 32 {
            self.moved_to.pop_front();
        }
        self.moved_to.push_back((to, now));
    }

    /// What the viewer is to hear of where the pointer is now, if anything: not where the viewer
    /// itself put it lately, unless it last heard the pointer was hidden.
    fn news(&mut self, at: Option<(i16, i16)>, now: Instant) -> Option<Option<(i16, i16)>> {
        let near = |to: (i32, i32)| at.is_some_and(|(x, y)| (x as i32 - to.0).abs() <= 1 && (y as i32 - to.1).abs() <= 1);
        // Correct the viewer's predicted position even when the host never moved.
        if let Some(&(to, sent)) = self.moved_to.back()
            && now.saturating_duration_since(sent) >= Duration::from_millis(300)
        {
            self.moved_to.clear();
            if at.is_some() && !near(to) {
                self.at = Some(at);
                return Some(at);
            }
        }
        if self.at == Some(at) {
            return None;
        }
        let told = self.at.replace(at);
        let echo = self.moved_to.iter().any(|&(to, _)| near(to)) && matches!(told, Some(Some(_)));
        if !echo {
            self.moved_to.clear();
        }
        (!echo).then_some(at)
    }
}

/// A program started for the viewer, whose window is looked for to show it alone.
struct Launching {
    /// The windows there before it started.
    before: std::collections::HashSet<u64>,
    /// The sshremote process that started this agent (the app, for a pane): its windows are never the program's.
    app: Option<u32>,
    /// Its program's name, to know it by when it opened no new window (one already running).
    name: String,
    /// What it is and why no window can be shown alone here, where windows cannot be listed.
    unlisted: Option<(String, String)>,
    /// The windows on a Mac's screen before it started (listed there however it draws).
    #[cfg(target_os = "macos")]
    on_screen: Vec<u32>,
    /// What the viewer is told it is.
    what: String,
    since: Instant,
    looked: Instant,
}

/// What a pane opened for a program asks to start (`app:KIND:TEXT` as its capture).
static START: std::sync::Mutex<Option<(u8, String)>> = std::sync::Mutex::new(None);

/// The capture to open, keeping aside a program to start (`app:KIND:TEXT`, on the desktop's own).
fn starting(backend: &str) -> &str {
    let crate::options::LocalKind::App(rest) = crate::options::LocalKind::of(backend) else { return backend };
    let (kind, text) = rest.split_once(':').unwrap_or(("1", rest));
    *START.lock().unwrap_or_else(|e| e.into_inner()) = Some((kind.parse().unwrap_or(crate::apps::COMMAND), text.to_string()));
    "auto"
}

/// This program's parent, where it is sshremote (the app, for a pane; the access host, by ID).
fn parent_app() -> Option<u32> {
    #[cfg(unix)]
    {
        // SAFETY: getppid cannot fail.
        let parent = unsafe { libc::getppid() } as u32;
        #[cfg(target_os = "linux")]
        let ours = std::fs::read_link(format!("/proc/{parent}/exe"))
            .ok()
            .is_some_and(|e| e.file_name().is_some_and(|f| f.to_string_lossy().starts_with("sshremote")) || crate::sys::exe().is_ok_and(|m| m == crate::sys::in_place_of(&e)));
        #[cfg(target_os = "macos")]
        let ours = {
            let mut path = [0u8; 4096];
            // SAFETY: the buffer is as long as said; the path is written into it, its length given.
            let n = unsafe { libc::proc_pidpath(parent as i32, path.as_mut_ptr().cast(), path.len() as u32) };
            let path = String::from_utf8_lossy(&path[..n.max(0) as usize]).to_string();
            path.rsplit('/').next().unwrap_or("").starts_with("sshremote") || crate::sys::exe().is_ok_and(|m| m.to_string_lossy() == path)
        };
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let ours = false;
        ours.then_some(parent)
    }
    #[cfg(not(unix))]
    None
}

impl Launching {
    /// Starts it, with the windows there before it so its own is the one that is new.
    fn start(cap: &dyn capture::Capture, kind: u8, text: &str) -> Result<Launching, String> {
        let listed = cap.windows();
        #[cfg(target_os = "macos")]
        let on_screen = crate::capture::screen_windows().into_iter().map(|w| w.0).collect();
        let before = listed.as_ref().map(|l| l.iter().map(|w| w.id).collect()).unwrap_or_default();
        let name = crate::apps::launch(kind, text)?;
        let what = if name.is_empty() { text.trim().to_string() } else { name.clone() };
        let unlisted = listed.err().map(|e| (what.clone(), e));
        Ok(Launching {
            before,
            app: parent_app(),
            name,
            what,
            unlisted,
            #[cfg(target_os = "macos")]
            on_screen,
            since: Instant::now(),
            looked: Instant::now(),
        })
    }

    /// Its window and program: the first window that is new, or (after a few seconds) the
    /// topmost of the program started (one already running brings its window forward instead).
    /// Not one of this program's own (`notice`: the window telling the person of this connection,
    /// which can open just as the program does).
    fn window(&self, cap: &dyn capture::Capture, notice: Option<u32>) -> Option<(u64, String)> {
        // (Asked of the windows that would be taken only: a desktop may ask its helper for each.)
        // (A notice another connection opens meanwhile too.)
        let mine = |id: u64| cap.window_pid(id).is_some_and(|p| p == std::process::id() || Some(p) == self.app || Some(p) == notice || crate::chat::is_notice(p));
        let list = cap.windows().ok()?;
        if let Some(w) = list.iter().find(|w| !self.before.contains(&w.id) && !mine(w.id)) {
            return Some((w.id, w.app.clone()));
        }
        let name = self.name.to_lowercase();
        if self.since.elapsed() < Duration::from_secs(3) || name.is_empty() {
            return None;
        }
        list.iter()
            .find(|w| {
                let app = w.app.to_lowercase();
                !app.is_empty() && (app.contains(&name) || name.contains(&app)) && !mine(w.id)
            })
            .map(|w| (w.id, w.app.clone()))
    }
}

/// A character a keyboard layout may lack: beyond ASCII (Latin-1's own keysyms, or Unicode's).
fn beyond_layout(keysym: u32) -> bool {
    xk::is_unicode(keysym) || (0xa0..=0xff).contains(&keysym)
}

/// Characters typed on GNOME (not keys pressed), gathered for a moment: GNOME types only what its
/// keyboard layout has, and other text (Korean, accented letters, emoji...) goes in as text, which
/// would overtake keys still on their way through the input method; so what has some goes in
/// whole as text.
#[derive(Default)]
struct Typed {
    text: String,
    /// Some of it given as a character the layout may lack.
    beyond: bool,
    at: Option<Instant>,
}

impl Typed {
    /// How long the characters wait for more typed with them (which may come in more than one
    /// turn), and at most while more of the stream is in hand.
    const HOLD: Duration = Duration::from_millis(10);
    const MOST: Duration = Duration::from_millis(200);

    fn push(&mut self, c: char, beyond: bool) {
        self.text.push(c);
        self.beyond |= beyond;
        self.at = Some(Instant::now());
    }

    /// When what is gathered goes in, if anything is (`more`: more of the stream is in hand).
    fn due(&self, more: bool) -> Option<Instant> {
        self.at.map(|at| at + if more { Self::MOST } else { Self::HOLD })
    }
}

/// A character typed, as GNOME is given it with the others around it (and whether it is given as
/// one its layout may lack): ASCII letters and signs, and what is beyond the layout.
fn typed_char(m: &ToAgent, gnome: bool) -> Option<(char, bool)> {
    match *m {
        ToAgent::Key { keysym, mods: 0 } if gnome && (beyond_layout(keysym) || (0x20..0x7f).contains(&keysym)) => {
            char::from_u32(keysym & 0x00ff_ffff).map(|c| (c, beyond_layout(keysym)))
        }
        _ => None,
    }
}

/// Puts in what was typed: letters alone as keys; with text the layout lacks, all of it as text
/// where it can be (through GNOME's input method: terminals too), else its letters as keys and the
/// rest through the clipboard and Ctrl+V (Ctrl+Shift+V in a terminal).
fn paste(typed: &mut Typed, clip: &mut crate::clip::Clip, cap: &mut dyn capture::Capture) {
    let Typed { text, beyond, .. } = std::mem::take(typed);
    if beyond && cap.commit_text(&text) {
        return;
    }
    let mut rest = String::new();
    for c in text.chars() {
        if !c.is_ascii() {
            rest.push(c);
            continue;
        }
        put_in(&mut rest, clip, cap);
        report(cap.input(Input::Key { keysym: c as u32, mods: 0 }));
    }
    put_in(&mut rest, clip, cap);
}

/// Text put in as it is written (`ToAgent::Text`), line breaks and tabs as their keys.
fn put_text(text: &str, typed: &mut Typed, clip: &mut crate::clip::Clip, cap: &mut dyn capture::Capture) {
    for piece in pieces(text) {
        match piece {
            Piece::Text(run) => put_run(&run, typed, clip, cap),
            Piece::Key(keysym) => report(cap.input(Input::Key { keysym, mods: 0 })),
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum Piece {
    Text(String),
    Key(u32),
}

/// Whether typed text's `c` reaches the computer: not a control character no key stands for.
pub fn typeable(c: char) -> bool {
    !c.is_control() || matches!(c, '\n' | '\r' | '\t' | '\u{1b}' | '\u{8}' | '\u{7f}')
}

/// Text in turns: lines (and what is between tabs) as text; line breaks, tabs and the other
/// characters that stand for keys (Escape, Backspace) as those keys; other control characters
/// are left out (`typeable` says which).
pub fn pieces(text: &str) -> Vec<Piece> {
    let mut out = Vec::new();
    let mut run = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let key = match c {
            '\r' if chars.peek() == Some(&'\n') => continue,
            '\n' | '\r' => xk::RETURN,
            '\t' => xk::TAB,
            '\u{1b}' => xk::ESCAPE,
            // Both are what terminals take for Backspace.
            '\u{8}' | '\u{7f}' => xk::BACKSPACE,
            // No key, and no text either (a form feed in a document is not Ctrl+L).
            c if !typeable(c) => continue,
            c => {
                run.push(c);
                continue;
            }
        };
        if !run.is_empty() {
            out.push(Piece::Text(std::mem::take(&mut run)));
        }
        out.push(Piece::Key(key));
    }
    if !run.is_empty() {
        out.push(Piece::Text(run));
    }
    out
}

/// Text without line breaks, as text where the desktop takes it so (past its input method), else
/// as typed.
fn put_run(run: &str, typed: &mut Typed, clip: &mut crate::clip::Clip, cap: &mut dyn capture::Capture) {
    if run.is_empty() || cap.commit_text(run) {
        return;
    }
    let gnome = cap.name() == "gnome";
    for c in run.chars() {
        let keysym = xk::of_char(c);
        match typed_char(&ToAgent::Key { keysym, mods: 0 }, gnome) {
            Some((c, beyond)) => typed.push(c, beyond),
            None => report(cap.input(Input::Key { keysym, mods: 0 })),
        }
    }
    paste(typed, clip, cap);
}

/// The process and title of the window a share names, as the capture knows them (for the
/// accessibility tree to keep to it on Linux).
fn shared_window(cap: &dyn capture::Capture, share: crate::shared::Share) -> (Option<u32>, Option<String>) {
    let (crate::shared::Share::Window(id) | crate::shared::Share::App(id)) = share else { return (None, None) };
    if !cfg!(target_os = "linux") {
        return (None, None);
    }
    let title = cap.windows().ok().and_then(|l| l.into_iter().find(|w| w.id == id)).map(|w| w.title);
    (cap.window_pid(id), title)
}

/// How long a staged paste waits for its keys where the desktop does not say it took it (without
/// it, half of mixed texts pasted the one before under load).
const PASTE_SETTLE: Duration = Duration::from_millis(120);
/// The longest a paste waits for the desktop to say so.
const PASTE_SAID: Duration = Duration::from_millis(600);
/// How long the desktop's word of a clipboard put back may still be on its way.
const PASTE_LATE: Duration = Duration::from_millis(300);

/// Pastes text no key there makes, through the clipboard.
fn put_in(pending: &mut String, clip: &mut crate::clip::Clip, cap: &mut dyn capture::Capture) {
    if pending.is_empty() {
        return;
    }
    // (A desktop that did not say so three times running is not waited for, for a minute: the
    // fixed wait meanwhile.)
    static UNSAID: std::sync::Mutex<(u32, Option<Instant>)> = std::sync::Mutex::new((0, None));
    let quiet = {
        let mut u = UNSAID.lock().unwrap_or_else(|e| e.into_inner());
        if u.1.is_some_and(|at| at.elapsed() > Duration::from_secs(60)) {
            *u = (0, None);
        }
        u.0 >= 3
    };
    let said = cap.clipboard_changes().is_some() && !quiet;
    // Any change of owner ends the wait: nothing is put back meanwhile, and the word of one put back
    // just now is let come first.
    if said && let Some(at) = clip.hold_restore() {
        thread::sleep(PASTE_LATE.saturating_sub(at.elapsed()));
    }
    let before = cap.clipboard_changes().filter(|_| said);
    if !clip.stage_paste(std::mem::take(pending)) {
        report(Err("text outside the keyboard layout needs the clipboard, which is unavailable".into()));
        return;
    }
    // GNOME takes the X clipboard into Wayland's a moment later: at once, Ctrl+V pastes the one before.
    match before {
        Some(n) => {
            let until = Instant::now() + PASTE_SAID;
            let mut late = false;
            while cap.clipboard_changes().is_some_and(|c| c <= n) {
                if Instant::now() >= until {
                    late = true;
                    break;
                }
                thread::sleep(Duration::from_millis(5));
            }
            let mut u = UNSAID.lock().unwrap_or_else(|e| e.into_inner());
            *u = if late { (u.0 + 1, Some(Instant::now())) } else { (0, None) };
        }
        None if cap.name() == "gnome" => thread::sleep(PASTE_SETTLE),
        None => {}
    }
    if cap.pastes_with_shift() {
        let (c, s, v) = (xk::CONTROL_L, xk::SHIFT_L, 'v' as u32);
        for (k, down) in [(c, true), (s, true), (v, true), (v, false), (s, false), (c, false)] {
            report(cap.input(Input::KeyState { keysym: k, down }));
        }
    } else {
        shortcut(cap, 'v');
    }
    // Applications fetch pasted text asynchronously; let it land before the next keys.
    thread::sleep(Duration::from_millis(150));
}

/// `key` with the key shortcuts take here (Ctrl, or the command key on a Mac), as pressed.
fn shortcut(cap: &mut dyn capture::Capture, key: char) {
    let m = cap.shortcut_key();
    for (k, down) in [(m, true), (key as u32, true), (key as u32, false), (m, false)] {
        report(cap.input(Input::KeyState { keysym: k, down }));
    }
}

/// The shown screen's resolutions, for the viewer to set it to one (none where it cannot).
fn modes(cap: &dyn capture::Capture, screens: &crate::display::Session) -> ToClient {
    let id = if cap.name() == "camera" { None } else { screens.screen(cap.screen_id()) };
    match id.and_then(|id| screens.modes(&id)) {
        // One resolution only (a virtual screen): nothing to choose.
        Some((m, own)) if m.list.len() > 1 => ToClient::Modes { list: m.list, current: m.current, own },
        _ => ToClient::Modes { list: Vec::new(), current: (0, 0), own: (0, 0) },
    }
}

fn monitors(cap: &dyn capture::Capture, screens: &crate::display::Session) -> ToClient {
    let ids = cap.screen_ids();
    let list = cap
        .monitors()
        .into_iter()
        .enumerate()
        .map(|(i, m)| crate::proto::MonitorInfo { name: m.name, w: m.w as u16, h: m.h as u16, primary: m.primary, at: m.at, added: ids.get(i).is_some_and(|id| screens.added(id)) })
        .collect();
    ToClient::Monitors { list, current: cap.current() as u8 }
}

/// Waits (up to three seconds) for the capture to list screen `id`, or (`there` false) no longer.
fn hear_of(cap: &mut dyn capture::Capture, id: &str, there: bool) {
    for i in 0..30 {
        if i > 0 {
            std::thread::sleep(Duration::from_millis(100));
        }
        cap.screens_changed();
        if cap.screen_ids().iter().any(|s| s == id) == there {
            return;
        }
    }
}

/// Tells the viewer the new picture size and fits the capture to it.
fn announce(
    enc: &mut Wire,
    cap: &mut dyn capture::Capture,
    screens: &crate::display::Session,
    desk: (usize, usize),
    settings: Option<Settings>,
    size: &mut (usize, usize),
) -> Result<(), String> {
    let io_err = |e: io::Error| e.to_string();
    let hello = ToClient::Hello { w: desk.0 as u16, h: desk.1 as u16, backend: cap.name().into() };
    send(enc, &hello).map_err(io_err)?;
    send(enc, &monitors(cap, screens)).map_err(io_err)?;
    if let Some(s) = settings {
        *size = target(desk, &s, cap.resizable());
        cap.set_target(size.0, size.1)?;
    }
    Ok(())
}

fn report(r: Result<(), String>) {
    if let Err(e) = r {
        eprintln!("sshremote agent: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(w: u16, h: u16, scale: u8) -> Settings {
        Settings { view_w: w, view_h: h, scale, mode: Mode::True, fps: 30, formats: 0 }
    }

    /// The forwards declared on one connection are kept within bounds however many there are,
    /// and each still counts: the person at the screen is shown what is open as it comes and
    /// goes, the network while any proxy is.
    #[test]
    fn declared_forwards_are_bounded_and_each_counts() {
        use crate::proto::{TUNNEL_LOCAL, TUNNEL_SOCKS};
        let network = || crate::chat::NETWORK.to_string();
        let mut d = Declared::default();
        let n = SAID + 1000;
        for i in 0..n {
            d.add(TUNNEL_LOCAL, format!("host:{i}"));
            d.add(TUNNEL_SOCKS, network());
        }
        assert!(d.0.len() <= SAID + 2, "{}", d.0.len());
        assert_eq!(d.uses(), Some(network()));
        for _ in 0..n - 1 {
            d.remove(TUNNEL_SOCKS, &network());
        }
        assert_eq!(d.uses(), Some(network()), "one proxy is still open");
        d.remove(TUNNEL_SOCKS, &network());
        assert_eq!(d.uses().as_deref(), Some("host:0, host:1, host:2, \u{2026}"));
        for i in 0..n {
            d.remove(TUNNEL_LOCAL, &format!("host:{i}"));
            assert_eq!(d.is_empty(), i == n - 1, "{i}");
        }
        // Two forwards to one place are two.
        d.add(TUNNEL_LOCAL, "a:1".into());
        d.add(TUNNEL_LOCAL, "a:1".into());
        d.remove(TUNNEL_LOCAL, "a:1");
        assert_eq!(d.uses().as_deref(), Some("a:1"));
        // A connection where no forward said leads goes anywhere, as a proxy's, from then on.
        d.opened("a:1");
        assert_eq!(d.uses().as_deref(), Some("a:1"));
        d.opened("10.0.0.5:445");
        assert_eq!(d.uses(), Some(network()));
        d.remove(TUNNEL_LOCAL, "a:1");
        assert!(!d.is_empty() && d.uses() == Some(network()), "said forwards gone");
        d.clear();
        assert!(d.is_empty());
        for i in 0..SAID + 10 {
            d.add(TUNNEL_LOCAL, format!("host:{i}"));
        }
        d.opened("host:1000");
        assert!(!d.1, "each of so many is known");
        d.opened("10.0.0.5:445");
        assert!(d.1, "past them, any place is the network");
    }

    /// The picture keeps the host's shape at the viewer's size exactly on the limiting side, is
    /// never larger than the host, and the scale rounds rather than drops a pixel.
    #[test]
    fn the_picture_size_is_exact_on_the_limiting_side() {
        assert_eq!(target((1920, 1080), &view(1280, 720, 100), false), (1280, 720));
        assert_eq!(target((1920, 1080), &view(1366, 768, 100), false), (1365, 768));
        assert_eq!(target((1920, 1080), &view(1920, 1200, 100), false), (1920, 1080));
        assert_eq!(target((1920, 1080), &view(4000, 3000, 100), false), (1920, 1080), "never enlarged");
        assert_eq!(target((1920, 1080), &view(1280, 720, 50), false), (640, 360));
        assert_eq!(target((1920, 1080), &view(1280, 720, 255), false), (1280, 720), "a scale above 100 is 100");
        // A web page takes the size it is shown at, whatever its shape was.
        assert_eq!(target((1280, 800), &view(1178, 696, 100), true), (1178, 696));
        assert_eq!(target((1280, 800), &view(1178, 696, 50), true), (589, 348));
    }

    #[test]
    fn text_goes_in_lines_with_their_breaks_as_keys() {
        let t = |s: &str| Piece::Text(s.into());
        assert_eq!(pieces("x \u{d55c}"), vec![t("x \u{d55c}")]);
        let k = Piece::Key;
        assert_eq!(pieces("a\r\nb\n\tc\r"), vec![t("a"), k(xk::RETURN), t("b"), k(xk::RETURN), k(xk::TAB), t("c"), k(xk::RETURN)]);
        assert_eq!(pieces("i\u{1b}:w\u{0}q\u{8}\u{7f}"), vec![t("i"), k(xk::ESCAPE), t(":wq"), k(xk::BACKSPACE), k(xk::BACKSPACE)]);
        assert_eq!(pieces("x\u{3}\u{c}y"), vec![t("xy")]);
        assert!(typeable('\n') && typeable('\u{7f}') && typeable('\u{d55c}') && !typeable('\u{3}') && !typeable('\u{85}'));
        assert_eq!(pieces(""), vec![]);
    }

    /// On GNOME a character typed (not a key pressed) is gathered with those typed with it, and
    /// marked when the layout may lack it (Korean, accented letters, a web page's characters);
    /// keys with modifiers, Enter and keys pressed are not, nor anything elsewhere.
    #[test]
    fn typed_characters_are_gathered_on_gnome() {
        let key = |keysym, mods| ToAgent::Key { keysym, mods };
        let han = '\u{d55c}';
        assert_eq!(typed_char(&key('a' as u32, 0), true), Some(('a', false)));
        assert_eq!(typed_char(&key(' ' as u32, 0), true), Some((' ', false)));
        assert_eq!(typed_char(&key(xk::unicode(han as u32), 0), true), Some((han, true)));
        assert_eq!(typed_char(&key(xk::unicode('a' as u32), 0), true), Some(('a', true)), "a web page's");
        assert_eq!(typed_char(&key(0xe9, 0), true), Some(('\u{e9}', true)));
        assert_eq!(typed_char(&key(xk::RETURN, 0), true), None);
        assert_eq!(typed_char(&key('a' as u32, crate::proto::MOD_CTRL), true), None);
        assert_eq!(typed_char(&ToAgent::KeyState { keysym: 'a' as u32, down: true }, true), None);
        assert_eq!(typed_char(&key(xk::unicode(han as u32), 0), false), None);
        let mut t = Typed::default();
        assert!(t.due(false).is_none());
        t.push('l', false);
        t.push('s', false);
        assert!(!t.beyond && t.due(false) < t.due(true));
        t.push(han, true);
        assert!(t.beyond && t.text == format!("ls{han}"));
    }

    /// What the Windows service is told for its helper comes back as the same arguments, and
    /// nothing else gets through.
    #[test]
    fn helper_words_come_back_as_arguments() {
        let hf = format!("{}.{}", crate::sys::hex("with a password".as_bytes()), crate::sys::hex(b"203.0.113.7"));
        assert_eq!(helper_args(&["way=12", &format!("who={hf}"), "plain", "ports"]).unwrap(), format!(" --clip-way 1 --files-way 2 --who-hex {hf} --plain-wallpaper --ports-only"));
        for bad in ["way=3", "way=1", "who=zz.00", "who=\"x\"", "plain=1", "--grant"] {
            assert!(helper_args(&[bad]).is_err(), "{bad}");
        }
    }

    /// One way only: what would go the other way is refused, the rest goes as before.
    #[test]
    fn one_way_settings_refuse_only_the_other_way() {
        let up = ToAgent::FileStart { id: 1, size: 1, dir: "/".into(), name: "a".into() };
        let down = ToAgent::Fetch { path: "a".into(), tag: 0 };
        let paste = ToAgent::Clipboard("x".into());
        for m in [&up, &down, &paste] {
            assert!(against_way(m, WAY_BOTH, WAY_BOTH).is_none());
        }
        assert!(against_way(&up, WAY_BOTH, WAY_OUT).is_some() && against_way(&down, WAY_BOTH, WAY_OUT).is_none());
        assert!(against_way(&down, WAY_BOTH, WAY_IN).is_some() && against_way(&up, WAY_BOTH, WAY_IN).is_none());
        assert!(against_way(&paste, WAY_OUT, WAY_BOTH).is_some() && against_way(&paste, WAY_IN, WAY_BOTH).is_none());
        assert!(against_way(&ToAgent::ListDir { path: "/".into() }, WAY_OUT, WAY_IN).is_none(), "folders are listed either way");
    }

    #[test]
    fn slow_output_leaves_room_for_the_next_input_response() {
        struct Slow(mpsc::Sender<()>, mpsc::Receiver<()>);
        impl Write for Slow {
            fn write(&mut self, data: &[u8]) -> io::Result<usize> {
                let _ = self.0.send(());
                let _ = self.1.recv_timeout(Duration::from_secs(5));
                Err(io::Error::other(format!("failed writing {} bytes", data.len())))
            }
            fn flush(&mut self) -> io::Result<()> { Ok(()) }
        }
        let (entered, waiting) = mpsc::channel();
        let (release, blocked) = mpsc::channel();
        let mut wire = Wire::new(Box::new(Slow(entered, blocked))).unwrap();
        send(&mut wire, &ToClient::Pong(1)).unwrap();
        wire.flush().unwrap();
        waiting.recv_timeout(Duration::from_secs(5)).unwrap();
        send(&mut wire, &ToClient::Pong(2)).unwrap();
        wire.flush().unwrap();
        release.send(()).unwrap();
        drop(release);
        assert!(wire.finish().is_err());
    }

    /// Small and large messages go in frames of their own levels, and a viewer reads them back
    /// in order as one stream.
    #[test]
    fn messages_read_back_across_the_streams_frames() {
        struct Shared(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
        impl Write for Shared {
            fn write(&mut self, b: &[u8]) -> io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(b);
                Ok(b.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let buf = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut w = Wire::new(Box::new(Shared(buf.clone()))).unwrap();
        let big: Vec<u8> = (0..Encoder::BIG + 10).map(|i| (i * 7 % 251) as u8).collect();
        let sent: Vec<(u8, Vec<u8>)> = vec![(1, b"one".to_vec()), (2, b"two".to_vec()), (3, big.clone()), (4, b"four".to_vec()), (5, big), (6, Vec::new())];
        for (i, (k, p)) in sent.iter().enumerate() {
            w.queue(Output::Message(*k, p.clone())).unwrap();
            if i % 2 == 1 {
                w.flush().unwrap();
            }
        }
        w.flush().unwrap();
        w.finish().unwrap();
        let bytes = buf.lock().unwrap().clone();
        assert!(bytes.len() < 2 * Encoder::BIG / 4, "compressed: {}", bytes.len());
        let mut dec = zstd::stream::read::Decoder::new(&bytes[..]).unwrap();
        // The last frame stays open, as the stream goes on.
        let got: Vec<(u8, Vec<u8>)> = sent.iter().map(|_| read_msg(&mut dec).unwrap().expect("a message")).collect();
        assert_eq!(got, sent);
    }

    #[test]
    fn correct_a_pointer_that_did_not_move() {
        let mut p = PointerApart::default();
        let t = Instant::now();
        let at = Some((50, 60));
        assert_eq!(p.news(at, t), Some(at));
        p.moved((300, 400), t);
        assert_eq!(p.news(at, t + Duration::from_millis(100)), None);
        assert_eq!(p.news(at, t + Duration::from_millis(300)), Some(at));
        assert_eq!(p.news(at, t + Duration::from_secs(1)), None);
        p.moved((500, 600), t + Duration::from_secs(2));
        assert_eq!(p.news(Some((501, 600)), t + Duration::from_secs(2)), None);
        assert_eq!(p.news(Some((501, 600)), t + Duration::from_secs(3)), None);
        assert_eq!(p.news(at, t + Duration::from_secs(4)), Some(at));
    }

    /// The viewer hears where the host's pointer is, but not of its own moves, unless it last
    /// heard the pointer was hidden.
    #[test]
    fn a_pointer_the_viewer_moved_is_told_only_after_it_was_hidden() {
        let mut p = PointerApart::default();
        let t = Instant::now();
        assert_eq!(p.news(None, t), Some(None));
        p.moved((10, 10), t);
        assert_eq!(p.news(Some((10, 10)), t), Some(Some((10, 10))), "shown again, where the viewer put it");
        p.moved((20, 20), t);
        p.moved((30, 30), t);
        assert_eq!(p.news(Some((20, 21)), t), None, "the viewer's own move, told late");
        assert_eq!(p.news(Some((30, 30)), t), None, "and its last");
        assert_eq!(p.news(Some((50, 60)), t), Some(Some((50, 60))), "moved there on the host");
        assert_eq!(p.news(Some((50, 60)), t), None, "told once");
        assert_eq!(p.news(None, t), Some(None), "hidden");
        // Moves forgotten after a moment: the host moving it back there later is told.
        p.moved((70, 70), t + Duration::from_secs(1));
        assert_eq!(p.news(Some((50, 60)), t), Some(Some((50, 60))));
        assert_eq!(p.news(Some((20, 20)), t), Some(Some((20, 20))));
    }
}
