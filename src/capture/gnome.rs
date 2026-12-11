//! GNOME Wayland capture and input through Mutter's RemoteDesktop/ScreenCast
//! D-Bus API, which works from an SSH login without a consent dialog.
//! Session flow follows sshdesk (MIT).

use std::collections::HashMap;

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_video as gst_video;
use futures_util::StreamExt;
use zbus::{Connection, OwnedObjectPath, OwnedVariant, Proxy, Variant};

use super::gstpipe::{Pipe, pipeline, to_image};
use super::pace::{Key, Pace};
use super::session_env::ensure_env;
use super::region::{self, R};
use super::{Capture, Image, Input, Monitor, NEEDS_HELPER, Pixels, Share, WindowInfo};

// Input goes to Mutter without waiting for its reply: a round trip per pointer move would hold up
// the next event and the next frame.
macro_rules! notify {
    ($s:expr, $method:literal, $body:expr) => {
        zbus::block_on($s.session.call_noreply($method, $body)).map_err(|e| format!("GNOME {}: {e}", $method))
    };
}

const RD: &str = "org.gnome.Mutter.RemoteDesktop";
const SHELL: &str = "org.gnome.Shell";
/// The sshremote helper extension, which lists windows (GNOME Shell keeps its own list to its portal).
const HELPER: &str = "io.github.thinkbigx.SshRemote.Windows";
const HELPER_PATH: &str = "/io/github/thinkbigx/SshRemote/Windows";
const HELPER_UUID: &str = "sshremote-helper@thinkbigx.github.io";

/// id, title, program, x, y, width, height (stage coordinates), hidden (minimized or on another
/// workspace; older helpers tell only minimized), shareable, focused, owner id.
type HelperWin = (u64, String, String, i32, i32, i32, i32, bool, bool, bool, u64);

/// What a stream records.
#[derive(Clone, Copy, PartialEq)]
enum Src {
    Monitor,
    /// The focused window (without the helper, which would tell where it is to cut it out).
    Focused,
    /// Whatever was chosen in GNOME's screen-sharing dialog on the remote screen.
    Portal,
}

/// Sharing one program: its windows' part of the monitor, the rest greyed out.
/// What is cut out of the monitor stream: a program's windows, or one window, each with the
/// pop-ups it opened (menus, dialogs, tooltips), which a window's own stream leaves out.
#[derive(Clone, PartialEq)]
enum Cut {
    App(String),
    Window(u64),
}

struct AppShare {
    of: Cut,
    area: R,
    shown: Vec<R>,
    focused: bool,
    inside: bool,
    checked: std::time::Instant,
}
const SC: &str = "org.gnome.Mutter.ScreenCast";

pub struct Gnome {
    monitors: Vec<(String, Monitor, (i32, i32, f64))>,
    current: usize,
    conn: Connection,
    session: Proxy<'static>,
    stream_path: String,
    node: u32,
    desk: (usize, usize),
    /// The recorded monitor's picture size, as its stream sends it (it follows rotation and
    /// resolution changes, which the mode list can lag behind).
    screen: (usize, usize),
    target: (usize, usize),
    /// The picture made smaller for the viewer, by area averaging.
    shrink: super::Shrink,
    pipe: Option<Pipe>,
    /// The stream read here, with the pointer beside its frames (`pipe` reads it otherwise).
    pw: Option<super::pw::Stream>,
    /// Its newest frame as it came, for pictures made again without a new one.
    clean: Option<super::pw::Frame>,
    /// A picture is due from `clean`: the viewer's size, or the pointer drawn in, changed.
    dirty: bool,
    /// The viewer draws the pointer; the number of its picture last sent.
    apart: bool,
    sent_shape: u64,
    /// Where the picture starts on the stream's frames.
    origin: (i32, i32),
    src: Src,
    app: Option<AppShare>,
    /// The stream chosen in GNOME's own sharing dialog, and its input session.
    portal: Option<super::portal::Portal>,
    /// The dialog is open on the remote screen; its answer arrives here.
    picking: Option<std::sync::mpsc::Receiver<Result<super::portal::Portal, String>>>,
    /// When the last frame came, and when the shared window was last checked for having closed.
    last_frame: std::time::Instant,
    checked_alive: std::time::Instant,
    /// The shared window or program closed and the whole screen came back; the viewer is told once.
    ended: bool,
    /// The helper's interface, made once without a property cache: it is asked several times a
    /// second while a program is shared.
    helper: std::sync::OnceLock<Proxy<'static>>,
    /// The helper did not answer when the window in front was asked: not asked again.
    no_helper: std::sync::atomic::AtomicBool,
    /// What was typed last, text (true) or keys, and when (`settle`).
    last_typed: Option<(bool, std::time::Instant)>,
    pace: Pace,
    /// What the stream read calls as something comes (`Capture::set_waker`).
    wake: super::Waker,
    /// The times Mutter said the clipboard changed hands, counted from the first paste on; within,
    /// None where it does not say.
    owners: Option<Option<std::sync::Arc<std::sync::atomic::AtomicU64>>>,
}

fn err(what: &str) -> impl Fn(zbus::Error) -> String + '_ {
    move |e| format!("GNOME {what} failed: {e}")
}

/// Counts Mutter's word that the clipboard changed hands, which it gives once the session takes part
/// in the clipboard; None where it does not.
fn count_owners(session: &Proxy<'static>) -> Option<std::sync::Arc<std::sync::atomic::AtomicU64>> {
    let mut said = zbus::block_on(async {
        let said = session.receive_all_signals().await.ok()?;
        session.call::<_, _, ()>("EnableClipboard", &(HashMap::<&str, Variant>::new(),)).await.ok()?;
        Some(said)
    })?;
    let count = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let counted = std::sync::Arc::downgrade(&count);
    std::thread::Builder::new()
        .name("clipboard owners".into())
        .spawn(move || {
            // Until the session ends (stopped as the capture goes) or nothing counts any more.
            zbus::block_on(async {
                while let Some(m) = said.next().await {
                    let Some(count) = counted.upgrade() else { break };
                    match m.header().member().map(|n| n.as_str()) {
                        Some("SelectionOwnerChanged") => {
                            count.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                        }
                        Some("Closed") => break,
                        _ => {}
                    }
                }
            })
        })
        .ok()?;
    // (Mutter tells of the owner there is as it starts to: that word is let come first, so it is
    // not taken for a paste's.)
    let until = std::time::Instant::now() + std::time::Duration::from_millis(500);
    while count.load(std::sync::atomic::Ordering::Acquire) == 0 && std::time::Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    std::thread::sleep(std::time::Duration::from_millis(50));
    Some(count)
}

/// A stream's first frame, from the reader that will read the rest.
enum First {
    Own(super::pw::Stream, super::pw::Frame),
    Gst(Pipe, Image),
}

/// A window stream without crop information (older PipeWire): the frame minus pure black rows and
/// columns at its right and bottom. Never for a monitor, whose dark edges are part of the picture.
fn content_box(img: &Pixels) -> (usize, usize, usize, usize) {
    let black_px = |x: usize, y: usize| img.data[y * img.stride + x * 4..y * img.stride + x * 4 + 3] == [0, 0, 0];
    let mut h = img.h;
    while h > 16 && (0..img.w).step_by(4).all(|x| black_px(x, h - 1)) {
        h -= 1;
    }
    let mut w = img.w;
    while w > 16 && (0..h).step_by(4).all(|y| black_px(w - 1, y)) {
        w -= 1;
    }
    (0, 0, w, h)
}

/// What a recording starts with on the bus: its session, the stream it records, the monitors, and
/// the signal that names the stream's PipeWire node.
struct Begun {
    conn: Connection,
    session: Proxy<'static>,
    stream_path: String,
    list: Vec<(String, Monitor, (i32, i32, f64))>,
    current: usize,
    added: zbus::proxy::SignalStream<'static>,
    pace: Pace,
}

/// Starts a Mutter session recording monitor `index` (or the primary one), or a window, with the
/// pointer beside the frames (`own`) or in them.
async fn begin(index: Option<usize>, src: Src, own: bool) -> Result<Begun, String> {
    let conn = Connection::session().await.map_err(err("session bus"))?;
    let rd = Proxy::new(&conn, RD, "/org/gnome/Mutter/RemoteDesktop", RD).await.map_err(err("RemoteDesktop"))?;
    let spath: OwnedObjectPath = rd.call("CreateSession", &()).await.map_err(|e| {
        // GNOME Shell holds remote desktop back while its screen is locked or at its login screen.
        if e.to_string().contains("inhibited") {
            "GNOME shares no screen while it is locked (unlock it at the computer, then connect again)".to_string()
        } else {
            err("CreateSession")(e)
        }
    })?;
    let session = Proxy::new(&conn, RD, spath, "org.gnome.Mutter.RemoteDesktop.Session").await.map_err(err("session"))?;
    let sid: String = session.get_property("SessionId").await.map_err(err("SessionId"))?;

    let sc = Proxy::new(&conn, SC, "/org/gnome/Mutter/ScreenCast", SC).await.map_err(err("ScreenCast"))?;
    let mut props: HashMap<&str, Variant> = HashMap::new();
    props.insert("remote-desktop-session-id", Variant::from(sid.as_str()));
    let cpath: OwnedObjectPath = sc.call("CreateSession", &(props,)).await.map_err(err("ScreenCast session"))?;
    let cast = Proxy::new(&conn, SC, cpath, "org.gnome.Mutter.ScreenCast.Session").await.map_err(err("cast"))?;
    let mut sprops: HashMap<&str, Variant> = HashMap::new();
    // The pointer as metadata beside the frames (2), for the viewer to draw or drawn in here;
    // in the frames (1) where GStreamer reads them.
    sprops.insert("cursor-mode", Variant::U32(if own { 2 } else { 1 }));
    let list = monitors(&conn).await;
    let current = index.unwrap_or(0).min(list.len().saturating_sub(1));
    let connector = list.get(current).map_or(String::new(), |m| m.0.clone());
    // Without a window id Mutter records the window that has the focus.
    let stream: OwnedObjectPath = match src {
        Src::Monitor => cast.call("RecordMonitor", &(connector.as_str(), sprops)).await.map_err(err("RecordMonitor"))?,
        Src::Focused => cast.call("RecordWindow", &(sprops,)).await.map_err(err("RecordWindow"))?,
        Src::Portal => unreachable!("portal streams come from pick"),
    };
    let stream_path = stream.as_str().to_owned();
    let sproxy = Proxy::new(&conn, SC, stream, "org.gnome.Mutter.ScreenCast.Stream").await.map_err(err("stream"))?;
    let added = sproxy.receive_signal("PipeWireStreamAdded").await.map_err(err("signal"))?;
    session.call::<_, _, ()>("Start", &()).await.map_err(err("Start"))?;
    // Mutter makes the session's keyboard and pointer at their first event, and drops what
    // comes while it does (a viewer's first keys): both are made now, by events that do
    // nothing (a key no key makes, a move by nothing).
    let _ = session.call_noreply("NotifyKeyboardKeysym", &(0u32, true)).await;
    let _ = session.call_noreply("NotifyPointerMotionRelative", &(0f64, 0f64)).await;
    let version = async { Proxy::new(&conn, SHELL, "/org/gnome/Shell", SHELL).await?.get_property::<String>("ShellVersion").await };
    let pace = Pace::new(&version.await.unwrap_or_default());
    Ok(Begun { conn, session, stream_path, list, current, added, pace })
}

/// A monitor GNOME adds while a stream of it is read (Mutter's RecordVirtual, as GNOME Remote
/// Desktop's extended screens are made): the session making it and the reader taking its pictures
/// and letting them go. The monitor goes when this does.
pub struct Virtual {
    session: Proxy<'static>,
    pipe: gst::Pipeline,
    _conn: Connection,
}

impl Drop for Virtual {
    fn drop(&mut self) {
        let _ = self.pipe.set_state(gst::State::Null);
        let _ = zbus::block_on(self.session.call::<_, _, ()>("Stop", &()));
    }
}

/// Adds a monitor of `w`x`h` (the size its stream is read at, which it takes) for as long as what
/// this returns is kept; its connector.
pub fn add_virtual(w: u16, h: u16) -> Result<(String, Virtual), String> {
    ensure_env();
    gst::init().map_err(|e| format!("GStreamer init: {e}"))?;
    zbus::block_on(async {
        let conn = Connection::session().await.map_err(err("session bus"))?;
        let before: Vec<String> = monitors(&conn).await.into_iter().map(|m| m.0).collect();
        let sc = Proxy::new(&conn, SC, "/org/gnome/Mutter/ScreenCast", SC).await.map_err(err("ScreenCast"))?;
        let none: HashMap<&str, Variant> = HashMap::new();
        let cpath: OwnedObjectPath = sc.call("CreateSession", &(none,)).await.map_err(err("ScreenCast session"))?;
        let session = Proxy::new(&conn, SC, cpath, "org.gnome.Mutter.ScreenCast.Session").await.map_err(err("cast"))?;
        let mut props: HashMap<&str, Variant> = HashMap::new();
        props.insert("cursor-mode", Variant::U32(1));
        // A monitor of the desktop's own, beside the others, not one only the stream sees.
        props.insert("is-platform", Variant::Bool(true));
        let stream: OwnedObjectPath = session.call("RecordVirtual", &(props,)).await.map_err(err("RecordVirtual"))?;
        let sproxy = Proxy::new(&conn, SC, stream, "org.gnome.Mutter.ScreenCast.Stream").await.map_err(err("stream"))?;
        let mut added = sproxy.receive_signal("PipeWireStreamAdded").await.map_err(err("signal"))?;
        session.call::<_, _, ()>("Start", &()).await.map_err(err("Start"))?;
        let made = async {
            let msg = match futures_util::future::select(added.next(), std::pin::pin!(super::portal::after(STREAM_WITHIN))).await {
                futures_util::future::Either::Left((m, _)) => m,
                futures_util::future::Either::Right(_) => None,
            }
            .ok_or("GNOME did not publish the new monitor's stream")?;
            let (node,): (u32,) = msg.body().deserialize().map_err(err("PipeWire node"))?;
            let desc = format!("pipewiresrc path={node} do-timestamp=true keepalive-time=1000 ! video/x-raw,width={w},height={h} ! fakesink sync=false");
            let pipe = gst::parse::launch(&desc)
                .map_err(|e| format!("the new monitor's stream: {e}"))?
                .downcast::<gst::Pipeline>()
                .map_err(|_| "the new monitor's stream is no pipeline".to_string())?;
            pipe.set_state(gst::State::Playing).map_err(|e| format!("the new monitor's stream did not start: {e}"))?;
            // Its connector, once the desktop lists it.
            for _ in 0..50 {
                if let Some(m) = monitors(&conn).await.into_iter().find(|m| !before.contains(&m.0)) {
                    return Ok((m.0, pipe));
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            let _ = pipe.set_state(gst::State::Null);
            Err("GNOME added no monitor".to_string())
        };
        match made.await {
            Ok((connector, pipe)) => Ok((connector, Virtual { session, pipe, _conn: conn })),
            Err(e) => {
                let _ = session.call::<_, _, ()>("Stop", &()).await;
                Err(e)
            }
        }
    })
}

/// How long GNOME may take to publish a stream it started (it never does when the screen locks
/// meanwhile).
const STREAM_WITHIN: std::time::Duration = std::time::Duration::from_secs(15);

/// Connectors and current modes of the monitors, primary first, from Mutter's DisplayConfig.
async fn monitors(conn: &Connection) -> Vec<(String, Monitor, (i32, i32, f64))> {
    let Ok(dc) = Proxy::new(
        conn,
        "org.gnome.Mutter.DisplayConfig",
        "/org/gnome/Mutter/DisplayConfig",
        "org.gnome.Mutter.DisplayConfig",
    )
    .await
    else {
        return Vec::new();
    };
    let state: Result<crate::display::MutterState, _> = dc.call("GetCurrentState", &()).await;
    let Ok((_, mons, logical, props)) = state else { return Vec::new() };
    let primary: Vec<String> = logical.iter().filter(|l| l.4).flat_map(|l| l.5.iter().map(|m| m.0.clone())).collect();
    // In the physical layout (2) places and windows are in the screens' own pixels already; in
    // the logical one (1), the default of GNOME on Wayland with fractional scaling, in points.
    let physical = props.get("layout-mode").and_then(|v| u32::try_from(v).ok()) == Some(2);
    let place = |connector: &str| {
        logical.iter().find(|l| l.5.iter().any(|m| m.0 == connector)).map_or((0, 0, 1.0), |l| (l.0, l.1, if physical { 1.0 } else { l.2 }))
    };
    // Turned a quarter (transforms 1, 3 and their flipped 5, 7): the picture is the mode on its side.
    let sideways = |connector: &str| logical.iter().any(|l| l.3 % 2 == 1 && l.5.iter().any(|m| m.0 == connector));
    let mut out: Vec<(String, Monitor, (i32, i32, f64))> = mons
        .into_iter()
        .filter_map(|((connector, vendor, product, _), modes, _)| {
            let current =
                modes.iter().find(|m| m.6.get("is-current").is_some_and(|v| bool::try_from(v).unwrap_or(false)))?;
            let name = format!("{connector} {vendor} {product}").trim().to_string();
            let primary = primary.contains(&connector);
            let at = place(&connector);
            let (w, h) = if sideways(&connector) { (current.2, current.1) } else { (current.1, current.2) };
            Some((connector, Monitor { name, w: w as usize, h: h as usize, primary, at: Some((at.0, at.1)) }, at))
        })
        .collect();
    out.sort_by_key(|m| !m.1.primary);
    out
}

impl Gnome {
    pub fn open() -> Result<Gnome, String> {
        Gnome::open_on(None, Src::Monitor)
    }

    /// Records the monitor at `index` in the monitor list (or the primary one), or a window:
    /// read here with the pointer beside the frames where PipeWire can be, by GStreamer otherwise.
    fn open_on(index: Option<usize>, src: Src) -> Result<Gnome, String> {
        let mut reader_failed = false;
        if super::pw::usable() {
            match Gnome::record(index, src, true, &mut reader_failed) {
                Err(_) if reader_failed => super::pw::give_up(),
                r => return r,
            }
        }
        Gnome::record(index, src, false, &mut reader_failed)
    }

    fn record(index: Option<usize>, src: Src, own: bool, reader_failed: &mut bool) -> Result<Gnome, String> {
        ensure_env();
        gst::init().map_err(|e| format!("GStreamer init: {e}"))?;
        let Begun { conn, session, stream_path, list, current, mut added, pace } = zbus::block_on(begin(index, src, own))?;
        const NO_FRAME: &str = "no frame from the GNOME stream within 5 s (is a desktop session logged in and unlocked?)";
        let started = (|| {
            let msg = zbus::block_on(async {
                match futures_util::future::select(added.next(), std::pin::pin!(super::portal::after(STREAM_WITHIN))).await {
                    futures_util::future::Either::Left((m, _)) => m,
                    futures_util::future::Either::Right(_) => None,
                }
            })
            .ok_or("GNOME did not publish a PipeWire stream")?;
            let (node,): (u32,) = msg.body().deserialize().map_err(err("PipeWire node"))?;
            if own {
                let s = super::pw::Stream::open(None, node, std::time::Duration::from_secs(5)).map_err(|(e, ours)| {
                    *reader_failed = ours;
                    if ours { e } else { NO_FRAME.to_string() }
                })?;
                let first = s.take().0.ok_or(NO_FRAME)?;
                return Ok::<_, String>((node, First::Own(s, first)));
            }
            let pipe = pipeline(&format!("path={node}"), None)?;
            let first = pipe.sink.try_pull_sample(gst::ClockTime::from_seconds(5)).ok_or(NO_FRAME)?;
            let img = to_image(&first)?;
            Ok((node, First::Gst(pipe, img)))
        })();
        // A session that started and failed is stopped, not left recording.
        let (node, first) = started.inspect_err(|_| {
            let _ = zbus::block_on(session.call_noreply("Stop", &()));
        })?;
        let (desk, pipe, pw, clean) = match first {
            First::Own(s, f) => ((f.w, f.h), None, Some(s), Some(f)),
            First::Gst(p, img) => ((img.w, img.h), Some(p), None, None),
        };
        let screen = match (src, list.get(current)) {
            (Src::Monitor, _) | (_, None) => desk,
            (_, Some(m)) => (m.1.w, m.1.h),
        };
        Ok(Gnome {
            monitors: list,
            current,
            conn,
            session,
            stream_path,
            node,
            desk,
            screen,
            target: desk,
            shrink: super::Shrink::default(),
            pipe,
            pw,
            clean,
            dirty: true,
            apart: false,
            sent_shape: 0,
            origin: (0, 0),
            src,
            app: None,
            portal: None,
            picking: None,
            last_frame: std::time::Instant::now(),
            checked_alive: std::time::Instant::now(),
            ended: false,
            helper: std::sync::OnceLock::new(),
            no_helper: std::sync::atomic::AtomicBool::new(false),
            last_typed: None,
            pace,
            wake: Default::default(),
            owners: None,
        })
    }

    /// Takes over from a new recording, keeping whether the viewer draws the pointer and who to
    /// wake (the agent gives that once).
    fn take_over(&mut self, next: Gnome) {
        let (apart, wake) = (self.apart, std::mem::take(&mut self.wake));
        *self = next;
        (self.apart, self.wake) = (apart && self.pw.is_some(), wake);
    }

    /// A new pipeline on the same stream, for when cutting or scaling changes; the old one is
    /// stopped first. A stream read here makes its next picture from its last frame.
    fn restart_pipe(&mut self) -> Result<(), String> {
        if self.pw.is_some() {
            (self.target, self.dirty) = (self.desk, true);
            return Ok(());
        }
        self.pipe = None;
        self.target = self.desk;
        self.set_target(self.desk.0, self.desk.1)
    }

    /// Frames at their own size, cut and scaled here: windows change size, programs are cut out.
    fn source(&self) -> String {
        match &self.portal {
            Some(p) => p.source(),
            None => format!("path={}", self.node),
        }
    }

    /// Starts reading the stream chosen in the portal dialog; its first frame gives the size. What
    /// was shown goes on until that works, and stays if it does not.
    fn use_portal(&mut self, portal: super::portal::Portal) -> Result<(), String> {
        if portal.apart {
            match super::pw::Stream::open(Some(portal.fd()), portal.node, std::time::Duration::from_secs(5)) {
                Ok(s) => {
                    let f = s.take().0.ok_or("no picture from the chosen window")?;
                    self.app = None;
                    (self.desk, self.target) = ((f.w, f.h), (f.w, f.h));
                    (self.pipe, self.pw, self.clean, self.dirty) = (None, Some(s), Some(f), true);
                    self.portal = Some(portal);
                    self.src = Src::Portal;
                    return Ok(());
                }
                Err((e, false)) => return Err(format!("no picture from the chosen window within 5 s ({e})")),
                // Read by GStreamer, which leaves the pointer out of this stream's frames.
                Err(_) => super::pw::give_up(),
            }
        }
        let pipe = pipeline(&portal.source(), None)?;
        let first = pipe
            .sink
            .try_pull_sample(gst::ClockTime::from_seconds(5))
            .ok_or("no picture from the chosen window within 5 s")?;
        let img = to_image(&first)?;
        self.app = None;
        (self.desk, self.target) = ((img.w, img.h), (img.w, img.h));
        (self.pipe, self.pw, self.clean, self.apart) = (Some(pipe), None, None, false);
        self.portal = Some(portal);
        self.src = Src::Portal;
        Ok(())
    }

    /// Input for a stream chosen in the portal dialog goes through the portal.
    fn portal_input(&self, ev: Input) -> Result<(), String> {
        let Some(p) = &self.portal else { return Ok(()) };
        // A window's picture is cut out of its stream's buffers: the stream's coordinates.
        let ev = match ev {
            Input::Move { x, y } => Input::Move { x: x + self.origin.0 as f64, y: y + self.origin.1 as f64 },
            ev => ev,
        };
        p.input(ev, (self.desk.0 + self.origin.0.max(0) as usize, self.desk.1 + self.origin.1.max(0) as usize))
    }

    /// A key down or up, at the pace this GNOME takes it.
    fn press(&mut self, key: Key, down: bool) -> Result<(), String> {
        self.pace.before(key);
        let (method, number) = match key {
            Key::Sym(k) => ("NotifyKeyboardKeysym", k),
            Key::Code(c) => ("NotifyKeyboardKeycode", c),
        };
        let r = match (&self.portal, key) {
            (Some(p), Key::Sym(k)) => p.keysym(k, down),
            (Some(p), Key::Code(c)) => p.keycode(c, down),
            (None, _) => zbus::block_on(async {
                if self.pace.answered() {
                    self.session.call::<_, _, ()>(method, &(number, down)).await
                } else {
                    self.session.call_noreply(method, &(number, down)).await
                }
            })
            .map_err(|e| format!("GNOME {method}: {e}")),
        };
        // One that failed to go down is not held.
        if r.is_ok() || !down {
            self.pace.given(key, down);
        }
        r
    }

    /// A key pressed and let go with what is held for it: evdev keycodes for the modifiers; the
    /// key itself goes by keysym.
    fn chord(&mut self, keysym: u32, mods: u8) -> Result<(), String> {
        let held = super::evdev_mods(mods);
        // What went down is let go whatever fails on the way.
        let mut r = held.iter().try_for_each(|&c| self.press(Key::Code(c), true));
        if r.is_ok() {
            r = self.press(Key::Sym(keysym), true).and_then(|_| self.press(Key::Sym(keysym), false));
        }
        for &c in held.iter().rev() {
            r = self.press(Key::Code(c), false).and(r);
        }
        r
    }

    fn native(&self) -> bool {
        self.src != Src::Monitor || self.app.is_some()
    }

    fn helper(&self) -> Result<&Proxy<'static>, String> {
        if let Some(p) = self.helper.get() {
            return Ok(p);
        }
        let p = zbus::block_on(
            zbus::proxy::Builder::new(&self.conn).destination(HELPER).path(HELPER_PATH).interface(HELPER).cache_properties(zbus::proxy::CacheProperties::No).build(),
        )
        .map_err(|e| e.to_string())?;
        Ok(self.helper.get_or_init(|| p))
    }

    fn helper_list(&self) -> Result<Vec<HelperWin>, String> {
        let p = self.helper()?;
        update_helper();
        zbus::block_on(p.call("List", &())).map_err(|e| {
            let e = e.to_string();
            if e.contains("ServiceUnknown") || e.contains("NameHasNoOwner") || e.contains("UnknownObject") {
                if helper_dir().join("extension.js").exists() {
                    format!(
                        "{NEEDS_HELPER} It is installed but not running yet: log out and back in on the SSH host once."
                    )
                } else {
                    format!(
                        "{NEEDS_HELPER} Install it from here if you like; GNOME loads it at the next login on the \
                         SSH host. Without it, share the active window."
                    )
                }
            } else {
                format!("GNOME helper: {e}")
            }
        })
    }

    /// `text` typed into the focused text field by the helper; false without it, or with no
    /// such field (an X11 program's, or one that asks IBus itself).
    fn helper_commit(&self, text: &str) -> bool {
        self.helper().ok().and_then(|p| zbus::block_on(p.call::<_, _, bool>("Commit", &(text,))).ok()).unwrap_or(false)
    }

    /// Waits until key events sent `GAP` ago or more and text typed as text are both through:
    /// Mutter passes keys on through its input thread and the input method, and text goes
    /// straight, so one sent right after the other could arrive first. Two texts at once, the
    /// program in front would be given only the second (Mutter hands on both before saying done).
    fn settle(&mut self, now_text: bool) {
        const GAP: std::time::Duration = std::time::Duration::from_millis(25);
        if let Some((text, at)) = self.last_typed
            && (text || now_text)
        {
            let left = GAP.saturating_sub(at.elapsed());
            if !left.is_zero() {
                std::thread::sleep(left);
            }
            // Text: GNOME Shell answers once it has taken in what came before (one thread reads its
            // connections in turn), keys still to pass through IBus or the last text, whose "done"
            // Mutter says a moment later. One slow to answer is busy, and is given twice as long
            // again (on a slow computer, more than GAP).
            if now_text {
                let took = self.shell_answer_time();
                if took > std::time::Duration::from_millis(5) {
                    std::thread::sleep((took * 2).clamp(GAP, std::time::Duration::from_millis(500)));
                }
            }
        }
        self.last_typed = Some((now_text, std::time::Instant::now()));
    }

    /// Before a click: text typed just before has arrived where it was meant to go.
    fn after_text(&mut self, ev: &Input) {
        if matches!(ev, Input::Button { pressed: true, .. }) && matches!(self.last_typed, Some((true, _))) {
            self.settle(false);
        }
    }

    /// How long GNOME Shell takes to answer a question.
    fn shell_answer_time(&self) -> std::time::Duration {
        let asked = std::time::Instant::now();
        let _ = zbus::block_on(self.conn.call_method(Some(SHELL), "/org/gnome/Shell", Some("org.freedesktop.DBus.Properties"), "Get", &(SHELL, "ShellVersion")));
        asked.elapsed()
    }

    fn helper_activate(&self, id: u64) {
        if let Ok(p) = self.helper() {
            let _ = zbus::block_on(p.call::<_, _, ()>("Activate", &(id,)));
        }
    }

    /// Whether the window stream (or the portal session) still exists; it goes away with its window.
    fn stream_alive(&self) -> bool {
        if let Some(p) = &self.portal {
            return p.alive();
        }
        zbus::block_on(async {
            let p = Proxy::new(&self.conn, SC, self.stream_path.as_str(), "org.gnome.Mutter.ScreenCast.Stream").await?;
            p.get_property::<HashMap<String, OwnedVariant>>("Parameters").await
        })
        .is_ok()
    }

    /// Back to the whole monitor after the shared window or program closed.
    fn back_to_screen(&mut self) -> Result<(), String> {
        self.reopen(Src::Monitor)?;
        self.ended = true;
        Ok(())
    }

    /// A new recording of the same monitor (or of `src` on it). The picture keeps the size the
    /// viewer asked for when its size has not changed: the agent asks again only when it has.
    fn reopen(&mut self, src: Src) -> Result<(), String> {
        let (desk, target) = (self.desk, self.target);
        self.take_over(Gnome::open_on(Some(self.current), src)?);
        if self.desk == desk && target != desk {
            self.set_target(target.0, target.1)?;
        }
        Ok(())
    }

    /// Mutter ends a monitor's stream, without a word, when the monitors change (turned, another
    /// resolution, one added or taken away): it is recorded again, a shared program cut out of it
    /// again.
    fn record_again(&mut self) -> Result<(), String> {
        let cut = self.app.as_ref().map(|a| a.of.clone());
        let (desk, target) = (self.desk, self.target);
        self.take_over(Gnome::open_on(Some(self.current), Src::Monitor)?);
        if let Some(cut) = cut {
            self.cut_out(cut)?;
        }
        if self.desk == desk && target != desk {
            self.set_target(target.0, target.1)?;
        }
        Ok(())
    }

    /// Shares the program `app` from the monitor stream: its windows' part, the rest greyed out.
    fn cut_out(&mut self, of: Cut) -> Result<(), String> {
        self.app = Some(AppShare {
            of,
            area: R { l: 0, t: 0, r: self.desk.0 as i32, b: self.desk.1 as i32 },
            shown: Vec::new(),
            focused: true,
            inside: true,
            checked: std::time::Instant::now(),
        });
        self.refresh_app(true);
        if let Some(a) = &self.app {
            self.desk = ((a.area.r - a.area.l) as usize, (a.area.b - a.area.t) as usize);
        }
        self.restart_pipe()
    }

    /// Where the shared program's windows are on the recorded monitor, at most every 150 ms.
    fn refresh_app(&mut self, force: bool) {
        let Some(a) = self.app.as_ref() else { return };
        if !force && a.checked.elapsed() < std::time::Duration::from_millis(150) {
            return;
        }
        let Ok(list) = self.helper_list() else { return };
        // A window is the cut's when it is (or its pop-up's root is) the shared window, or of the
        // shared program.
        let of = self.app.as_ref().map(|a| a.of.clone()).expect("checked above");
        let app_of = |id: u64| list.iter().find(|w| w.0 == id).map(|w| w.2.as_str());
        let mine = |w: &HelperWin| match &of {
            Cut::Window(id) => w.0 == *id || w.10 == *id,
            Cut::App(app) => w.2 == *app || app_of(w.10) == Some(app.as_str()),
        };
        let alive = match &of {
            Cut::Window(id) => list.iter().any(|w| w.0 == *id),
            Cut::App(app) => list.iter().any(|w| w.2 == *app),
        };
        if !alive {
            // The window closed, or the program its last window.
            self.app = None;
            self.desk = self.screen;
            let _ = self.restart_pipe();
            self.ended = true;
            return;
        }
        let (lx, ly, scale) = self.monitors.get(self.current).map_or((0, 0, 1.0), |m| m.2);
        let screen = R { l: 0, t: 0, r: self.screen.0 as i32, b: self.screen.1 as i32 };
        let px = |v: i32, o: i32| ((v - o) as f64 * scale).round() as i32;
        let a = self.app.as_mut().unwrap();
        let mut stack = Vec::new();
        let mut area: Option<R> = None;
        let mut focused = false;
        for win in &list {
            let (x, y, w, h, hidden, focus) = (win.3, win.4, win.5, win.6, win.7, win.9);
            // Not drawn: neither part of what is shared nor over it.
            if hidden {
                continue;
            }
            let r = R { l: px(x, lx), t: px(y, ly), r: px(x + w, lx), b: px(y + h, ly) };
            let mine = mine(win);
            // Its pop-ups too, so a menu reaching past its window is seen whole.
            if mine {
                area = Some(area.map_or(r, |u| u.union(&r)));
            }
            focused |= mine && focus;
            stack.push((r, mine));
        }
        a.checked = std::time::Instant::now();
        a.focused = focused;
        let Some(area) = area.map(|u| u.and(&screen)).filter(|u| !u.empty()) else {
            a.shown.clear();
            return;
        };
        a.area = area;
        a.shown = region::shown_parts(&stack, area)
            .into_iter()
            .map(|r| R { l: r.l - area.l, t: r.t - area.t, r: r.r - area.l, b: r.b - area.t })
            .collect();
    }

    /// A picture from the stream read here: its newest frame, or its last one again when the
    /// viewer's size or the pointer drawn in changed.
    fn grab_own(&mut self) -> Result<Option<Image>, String> {
        let window = !matches!(self.src, Src::Monitor);
        let Some(pw) = &self.pw else { return Ok(None) };
        // The shared window closed and took its stream with it, or Mutter ended the monitor's.
        let mut gone = pw.stopped().is_some();
        if !gone {
            let (frame, moved) = pw.take();
            if let Some(f) = frame {
                self.last_frame = std::time::Instant::now();
                if let Some(old) = self.clean.replace(f) {
                    pw.recycle(old.data);
                }
            } else if !(self.dirty || moved && !self.apart) {
                // Nothing comes while the screen is still, nor once the stream went without a
                // word: after a second, check it exists.
                let second = std::time::Duration::from_secs(1);
                if self.last_frame.elapsed() < second || self.checked_alive.elapsed() < second {
                    return Ok(None);
                }
                self.checked_alive = std::time::Instant::now();
                if self.stream_alive() {
                    return Ok(None);
                }
                gone = true;
            }
        }
        if gone {
            if window { self.back_to_screen()? } else { self.record_again()? }
            return Ok(None);
        }
        self.dirty = false;
        if let Some(f) = &self.clean
            && self.src == Src::Monitor
            && (f.w, f.h) != self.screen
        {
            // The host's resolution or rotation changed under the monitor stream.
            self.screen = (f.w, f.h);
            self.monitors = zbus::block_on(monitors(&self.conn));
            if self.app.is_none() {
                // The agent tells the viewer the new size and asks for a new target.
                (self.desk, self.target, self.dirty) = (self.screen, self.screen, true);
                return Ok(None);
            }
            self.refresh_app(true);
        }
        if self.app.is_some() {
            // Its last window closed: the whole monitor comes instead.
            self.refresh_app(false);
        }
        let Some(clean) = &self.clean else { return Ok(None) };
        let frame = clean.pixels();
        let (mut img, origin) = match &self.app {
            Some(a) => (region::crop_masked(&frame, a.area, &a.shown), (a.area.l, a.area.t)),
            None => {
                // A window stream's buffers can be larger than the window; the window is the crop
                // area. Mutter marks a monitor's frames with an empty crop.
                let monitor = self.src == Src::Monitor || self.portal.as_ref().is_some_and(|p| p.monitor);
                let (mut cx, mut cy, mut cw, mut ch) = match clean.crop {
                    Some(c) => c,
                    None if !monitor => content_box(&frame),
                    None => (0, 0, frame.w, frame.h),
                };
                if cx + cw > frame.w || cy + ch > frame.h {
                    (cx, cy, cw, ch) = (0, 0, frame.w, frame.h);
                }
                let mut data = Vec::with_capacity(cw * ch * 4);
                for y in cy..cy + ch {
                    data.extend_from_slice(&frame.data[y * frame.stride + cx * 4..][..cw * 4]);
                }
                (Image { w: cw, h: ch, stride: cw * 4, data }, (cx as i32, cy as i32))
            }
        };
        if (img.w, img.h) != self.desk {
            // A window was resized, or the shared program's windows moved: the agent sees the
            // new size and asks for a new target.
            self.desk = (img.w, img.h);
            self.target = self.desk;
        }
        self.origin = origin;
        if !self.apart
            && let Some(pw) = &self.pw
            && let p = pw.pointer()
            && let (Some((x, y)), Some(shape)) = (p.at, &p.shape)
        {
            super::pw::draw(&mut img.data, img.w, img.h, img.stride, shape, (x - origin.0, y - origin.1));
        }
        if self.target == self.desk {
            return Ok(Some(img));
        }
        Ok(Some(self.shrink.image(&img.data, img.w, img.h, img.stride, self.target.0, self.target.1)))
    }
}

/// A gsettings string list (as `gsettings get` prints it) with the helper added.
fn with_helper(list: &str) -> String {
    let mut names: Vec<String> = list
        .trim_start_matches("@as")
        .trim()
        .trim_matches(['[', ']'])
        .split(',')
        .map(|n| n.trim().trim_matches('\'').to_string())
        .filter(|n| !n.is_empty() && n != HELPER_UUID)
        .collect();
    names.push(HELPER_UUID.into());
    format!("[{}]", names.iter().map(|n| format!("'{n}'")).collect::<Vec<_>>().join(", "))
}

/// Whether this user's Xwayland runs.
fn xwayland_runs() -> bool {
    let me = unsafe { libc::getuid() };
    std::fs::read_dir("/proc").into_iter().flatten().flatten().any(|e| {
        use std::os::unix::fs::MetadataExt;
        e.metadata().is_ok_and(|m| m.uid() == me) && std::fs::read_to_string(e.path().join("comm")).is_ok_and(|c| c.trim_end() == "Xwayland")
    })
}

/// The helper extension's files for GNOME Shell `major`: as this program has them, or (before 45,
/// which loads extensions as modules) in the older form.
fn helper_files(major: u32) -> [(&'static str, String); 2] {
    let metadata = include_str!("../../assets/gnome-helper/metadata.json");
    let script = include_str!("../../assets/gnome-helper/extension.js");
    if major >= 45 {
        return [("metadata.json", metadata.into()), ("extension.js", script.into())];
    }
    let mut m: serde_json::Value = serde_json::from_str(metadata).unwrap_or_default();
    m["shell-version"] = serde_json::json!(["42", "43", "44"]);
    let mut lines = Vec::new();
    let mut imported = false;
    for line in script.lines() {
        if line.starts_with("import ") {
            if !std::mem::replace(&mut imported, true) {
                lines.push("const {GLib, Gio, Meta, Shell} = imports.gi;".to_string());
                lines.push("const Main = imports.ui.main;".to_string());
            }
            continue;
        }
        lines.push(line.replace("export default class DeskHelper extends Extension {", "class DeskHelper {"));
    }
    lines.push("\nfunction init() {\n    return new DeskHelper();\n}\n".to_string());
    [("metadata.json", format!("{m:#}\n")), ("extension.js", lines.join("\n"))]
}

/// GNOME Shell's major version, asked on `conn` (else the session's), or of its program.
fn shell_said_on(conn: Option<&Connection>) -> Option<u32> {
    let version = zbus::block_on(async {
        let own;
        let conn = match conn {
            Some(c) => c,
            None => {
                own = Connection::session().await.ok()?;
                &own
            }
        };
        let p = Proxy::new(conn, "org.gnome.Shell", "/org/gnome/Shell", "org.gnome.Shell").await.ok()?;
        p.get_property::<String>("ShellVersion").await.ok()
    });
    let major = |v: &str| v.split('.').next()?.parse::<u32>().ok();
    version.as_deref().and_then(major).or_else(|| {
        // "GNOME Shell 46.0", from a program that answers so.
        let said = |exe: &std::path::Path| {
            use std::io::Read;
            let mut child = std::process::Command::new(exe)
                .arg("--version")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .spawn()
                .ok()?;
            // Five seconds at most (a program that never answers is let go).
            let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
            let status = loop {
                match child.try_wait() {
                    Ok(Some(s)) => break s,
                    Ok(None) if std::time::Instant::now() < until => std::thread::sleep(std::time::Duration::from_millis(20)),
                    _ => {
                        let _ = child.kill();
                        let _ = child.wait();
                        return None;
                    }
                }
            };
            let mut text = String::new();
            child.stdout.take()?.read_to_string(&mut text).ok()?;
            if !status.success() {
                return None;
            }
            text.split_whitespace().last().and_then(major)
        };
        // The program on the PATH, else the one running here (wherever it lives).
        let running = || {
            use std::os::unix::fs::MetadataExt;
            let me = unsafe { libc::getuid() };
            std::fs::read_dir("/proc").into_iter().flatten().flatten().find_map(|e| {
                let mine = e.metadata().is_ok_and(|m| m.uid() == me);
                let shell = std::fs::read_to_string(e.path().join("comm")).is_ok_and(|c| c.trim_end() == "gnome-shell");
                if mine && shell { std::fs::read_link(e.path().join("exe")).ok() } else { None }
            })
        };
        said("gnome-shell".as_ref()).or_else(|| running().and_then(|exe| said(&exe))).or_else(|| said("/usr/bin/gnome-shell".as_ref()))
    })
}

fn shell_said() -> Option<u32> {
    shell_said_on(None)
}

/// A helper installed by an older sshremote, or for another GNOME, is brought up to date (by the agent
/// and the app, in the background); GNOME loads the new files at the next login.
pub(super) fn update_helper() {
    static DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if DONE.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    // Never in the wrong form for an older GNOME: tried again now and then till the shell says which.
    static TRIED: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
    {
        let mut tried = TRIED.lock().unwrap_or_else(|e| e.into_inner());
        if tried.is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(30)) {
            return;
        }
        *tried = Some(std::time::Instant::now());
    }
    // Off the caller's way, one at a time; given up after 120 tries without the shell or five failed writes.
    static BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    static UNSAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    static FAILED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    if BUSY.swap(true, std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let started = std::thread::Builder::new().spawn(|| {
        use std::sync::atomic::Ordering::Relaxed;
        let over = match shell_said() {
            None => UNSAID.fetch_add(1, Relaxed) >= 120,
            Some(major) => {
                let dir = helper_dir();
                !dir.join("extension.js").exists() || write_helper(&dir, major).is_ok() || FAILED.fetch_add(1, Relaxed) >= 4
            }
        };
        if over {
            DONE.store(true, Relaxed);
        }
        BUSY.store(false, Relaxed);
    });
    if started.is_err() {
        BUSY.store(false, std::sync::atomic::Ordering::Relaxed);
    }
}

/// The helper's files for GNOME Shell `major` put in `dir` (never over a newer sshremote's).
fn write_helper(dir: &std::path::Path, major: u32) -> Result<(), String> {
    let version = |m: &str| serde_json::from_str::<serde_json::Value>(m).ok().and_then(|v| v["version"].as_u64()).unwrap_or(0);
    let [meta, script] = helper_files(major);
    let mine = version(&meta.1);
    let newer = || std::fs::read_to_string(dir.join("metadata.json")).is_ok_and(|m| version(&m) > mine);
    if newer() {
        return Ok(());
    }
    // What a writer killed midway left (another may be writing now: only old ones).
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let old = e.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|a| a > std::time::Duration::from_secs(60)));
        if e.file_name().to_string_lossy().ends_with(".part") && old {
            let _ = std::fs::remove_file(e.path());
        }
    }
    // Script first, version (metadata) last, each looked at again; twice, as an older writer may cut in.
    for (name, body) in [script.clone(), meta.clone(), script, meta] {
        let path = dir.join(name);
        if newer() {
            return Ok(());
        }
        if std::fs::read_to_string(&path).ok().as_deref() != Some(body.as_str()) {
            if path.is_symlink() {
                std::fs::write(&path, body).map_err(|e| format!("{name}: {e}"))?;
                continue;
            }
            // Whole or not at all (the agent and the app may both write it).
            static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let part = dir.join(format!("{name}.{}-{}.part", std::process::id(), NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
            if let Err(e) = std::fs::write(&part, body).and_then(|()| std::fs::rename(&part, &path)) {
                let _ = std::fs::remove_file(&part);
                return Err(format!("{name}: {e}"));
            }
        }
    }
    Ok(())
}

/// Where the helper extension lives for this user.
fn helper_dir() -> std::path::PathBuf {
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".local/share")))
        .unwrap_or_else(|| "/tmp".into());
    data.join("gnome-shell/extensions").join(HELPER_UUID)
}

impl Capture for Gnome {
    /// Through the helper extension, where it runs (GNOME tells no other program).
    fn focused(&self) -> Option<(u64, (i32, i32))> {
        use std::sync::atomic::Ordering::Relaxed;
        if self.no_helper.load(Relaxed) {
            return None;
        }
        match self.helper_list() {
            Ok(list) => list.iter().find(|w| w.9).map(|w| (w.0, (w.3 + w.5 / 2, w.4 + w.6 / 2))),
            Err(_) => {
                self.no_helper.store(true, Relaxed);
                None
            }
        }
    }

    fn name(&self) -> &'static str {
        "gnome"
    }

    fn desktop_size(&self) -> (usize, usize) {
        self.desk
    }

    fn monitors(&self) -> Vec<Monitor> {
        self.monitors.iter().map(|m| m.1.clone()).collect()
    }

    fn pick(&mut self) -> Result<String, String> {
        // The whole screen first, so the dialog can be seen and clicked from the viewer.
        if self.src != Src::Monitor || self.app.is_some() {
            self.share(Share::Screen)?;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(super::portal::pick());
        });
        self.picking = Some(rx);
        Ok("A sharing dialog is open on the SSH host: switch on Allow Remote Interaction (needed to control it), \
            choose a window under Window, then click Share."
            .into())
    }

    fn poll_share(&mut self) -> Option<Result<(u8, String), String>> {
        if std::mem::take(&mut self.ended) {
            return Some(Ok((0, "the whole screen, as the shared window closed".into())));
        }
        let answer = self.picking.as_ref()?.try_recv();
        match answer {
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(_) => {
                self.picking = None;
                Some(Err("the sharing dialog went away".into()))
            }
            Ok(r) => {
                self.picking = None;
                Some(
                    r.and_then(|p| self.use_portal(p))
                        .map(|_| (1, "the window chosen on the SSH host's screen".into())),
                )
            }
        }
    }

    fn install_helper(&mut self) -> Result<String, String> {
        // The form depends on the shell (modules from 45 on): never guessed.
        let major = shell_said_on(Some(&self.conn)).ok_or("GNOME Shell does not say its version")?;
        let dir = helper_dir();
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        write_helper(&dir, major)?;
        // Enabled in the settings now; GNOME Shell on Wayland loads new extensions only at login.
        let get = |key: &str| {
            std::process::Command::new("gsettings")
                .args(["get", "org.gnome.shell", key])
                .output()
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .unwrap_or_default()
        };
        let enabled = get("enabled-extensions");
        if !enabled.contains(HELPER_UUID) {
            let list = with_helper(&enabled);
            let ok = std::process::Command::new("gsettings")
                .args(["set", "org.gnome.shell", "enabled-extensions", &list])
                .status()
                .is_ok_and(|s| s.success());
            if !ok {
                return Err("installed the helper, but could not enable it with gsettings".into());
            }
        }
        let mut text = "The sshremote helper is installed on the SSH host. GNOME loads it at the next login: log out \
                        and back in there once, then the window list appears here."
            .to_string();
        if get("disable-user-extensions") == "true" {
            text.push_str(" Extensions are switched off there; switch them on in the Extensions app.");
        }
        Ok(text)
    }

    fn current(&self) -> usize {
        self.current
    }

    fn screen_id(&self) -> Option<String> {
        self.monitors.get(self.current).map(|m| m.0.clone())
    }

    fn screen_ids(&self) -> Vec<String> {
        self.monitors.iter().map(|m| m.0.clone()).collect()
    }

    fn screens_changed(&mut self) {
        let shown = self.monitors.get(self.current).map(|m| m.0.clone());
        self.monitors = zbus::block_on(monitors(&self.conn));
        self.current = shown.and_then(|s| self.monitors.iter().position(|m| m.0 == s)).unwrap_or(0);
    }

    fn screen_changed(&mut self) {
        // The monitor recorded again at its new size (a window shared is recorded as it was);
        // one that kept its size keeps the picture's too.
        if self.src != Src::Monitor || self.reopen(Src::Monitor).is_err() {
            self.monitors = zbus::block_on(monitors(&self.conn));
        }
    }

    fn select(&mut self, index: usize) -> Result<(), String> {
        if index >= self.monitors.len() {
            return Err("no such monitor".into());
        }
        // A new remote-desktop session records the other monitor; dropping the old one stops it.
        self.take_over(Gnome::open_on(Some(index), Src::Monitor)?);
        Ok(())
    }

    fn bring_forward(&mut self, id: u64) -> Result<(), String> {
        // Through the helper: GNOME lets no other program raise a window.
        self.helper()?;
        self.helper_activate(id);
        Ok(())
    }

    fn window_pid(&self, id: u64) -> Option<u32> {
        // (A helper from before it said so answers nothing.)
        let pid: i32 = zbus::block_on(self.helper().ok()?.call("Pid", &(id,))).ok()?;
        u32::try_from(pid).ok().filter(|p| *p != 0)
    }

    fn windows(&self) -> Result<Vec<WindowInfo>, String> {
        let list = self.helper_list()?;
        Ok(list
            .into_iter()
            .filter(|w| w.8 && w.5 >= 80 && w.6 >= 40)
            .map(|(id, title, app, _, _, w, h, ..)| WindowInfo { id, title, app, w: w as u16, h: h as u16 })
            .collect())
    }

    fn share(&mut self, scope: Share) -> Result<String, String> {
        let monitor = |g: &mut Gnome| -> Result<(), String> {
            if g.src != Src::Monitor {
                g.take_over(Gnome::open_on(Some(g.current), Src::Monitor)?);
            }
            Ok(())
        };
        match scope {
            Share::Screen => {
                monitor(self)?;
                self.app = None;
                self.desk = self.screen;
                self.restart_pipe()?;
                Ok("the whole screen".into())
            }
            Share::ActiveWindow => {
                // Cut out of the monitor with its pop-ups when the helper tells where it is; its own
                // stream (without them) otherwise.
                if let Ok(list) = self.helper_list()
                    && let Some(id) = list.iter().find(|w| w.9).map(|w| w.10)
                {
                    monitor(self)?;
                    self.cut_out(Cut::Window(id))?;
                } else {
                    self.take_over(Gnome::open_on(Some(self.current), Src::Focused)?);
                }
                Ok("the active window".into())
            }
            Share::ActiveApp => {
                // Cutting a program out needs to know where its other windows are, which only the helper tells.
                let list = self.helper_list().map_err(|_| {
                    "On GNOME the active application needs the sshremote helper, which tells where the program's \
                     other windows are. The active window works without it."
                        .to_string()
                })?;
                let id = list.iter().find(|w| w.9).map(|w| w.10).ok_or("no window has the focus")?;
                self.share(Share::App(id))
            }
            Share::Window(id) => {
                let list = self.helper_list()?;
                let title = list.iter().find(|w| w.0 == id).map(|w| w.1.clone()).ok_or("that window is gone")?;
                self.helper_activate(id);
                // Cut out of the monitor, so its menus and dialogs show with it.
                monitor(self)?;
                self.cut_out(Cut::Window(id))?;
                Ok(format!("the window \"{title}\""))
            }
            Share::App(id) => {
                let list = self.helper_list()?;
                let app = list.iter().find(|w| w.0 == id).map(|w| w.2.clone()).ok_or("that window is gone")?;
                self.helper_activate(id);
                monitor(self)?;
                self.cut_out(Cut::App(app.clone()))?;
                Ok(format!("every window of {app}"))
            }
        }
    }

    fn set_target(&mut self, w: usize, h: usize) -> Result<(), String> {
        if self.pw.is_some() {
            // Frames come at their own size: made smaller here (a window's larger too).
            self.target = if self.native() { (w.max(1), h.max(1)) } else { (w.min(self.desk.0).max(1), h.min(self.desk.1).max(1)) };
            self.dirty = true;
            return Ok(());
        }
        if self.native() {
            // A window stream stays at its own size, which follows the window; it is scaled here,
            // up as well for a window smaller than the least the viewer asks for.
            if self.pipe.is_none() {
                self.pipe = Some(pipeline(&self.source(), None)?);
            }
            self.target = (w.max(1), h.max(1));
            return Ok(());
        }
        let t = (w.min(self.desk.0), h.min(self.desk.1));
        if t != self.target || self.pipe.is_none() {
            self.pipe = None;
            self.pipe = Some(pipeline(&self.source(), (t != self.desk).then_some(t))?);
            self.target = t;
        }
        Ok(())
    }

    fn pointer_apart(&mut self, on: bool) -> bool {
        if self.pw.is_none() {
            return false;
        }
        (self.apart, self.sent_shape, self.dirty) = (on, 0, true);
        true
    }

    fn pointer(&mut self) -> (Option<super::Pointer>, Option<(i32, i32)>) {
        let Some(pw) = &self.pw else { return (None, None) };
        let p = pw.pointer();
        let Some(shape) = p.shape.filter(|s| s.w > 0) else { return (None, None) };
        let new = (p.serial != self.sent_shape).then(|| shape.to_pointer());
        self.sent_shape = p.serial;
        (new, p.at.map(|(x, y)| (x - self.origin.0, y - self.origin.1)))
    }

    fn set_waker(&mut self, wake: Box<dyn Fn() + Send>) -> bool {
        *self.wake.lock().unwrap_or_else(|e| e.into_inner()) = Some(wake);
        true
    }

    fn wakes(&self) -> bool {
        self.pw.is_some() || self.pipe.is_some()
    }

    fn grab(&mut self) -> Result<Option<Image>, String> {
        // Whichever reads the stream now wakes the agent as it sends something.
        if let Some(pw) = &self.pw {
            pw.wake_with(&self.wake);
        }
        if let Some(pipe) = &self.pipe {
            pipe.wake_with(&self.wake);
        }
        if self.pw.is_some() {
            return self.grab_own();
        }
        let Some(pipe) = &self.pipe else {
            return Ok(None);
        };
        let window = !matches!(self.src, Src::Monitor);
        if let Some(bus) = pipe.p.bus()
            && let Some(m) = bus.pop_filtered(&[gst::MessageType::Error, gst::MessageType::Eos])
        {
            if window {
                // The shared window closed and took its stream with it.
                self.back_to_screen()?;
                return Ok(None);
            }
            return Err(format!("GNOME stream stopped: {:?}", m.view()));
        }
        let Some(s) = pipe.sink.try_pull_sample(gst::ClockTime::ZERO) else {
            // A window stream sends nothing while its window is still, and a monitor's (otherwise
            // repeated four times a second) nothing once Mutter ended it: after a second, check
            // it exists.
            let quiet = self.last_frame.elapsed() > std::time::Duration::from_secs(1);
            if quiet && self.checked_alive.elapsed() > std::time::Duration::from_secs(1) {
                self.checked_alive = std::time::Instant::now();
                if !self.stream_alive() {
                    if window {
                        self.back_to_screen()?;
                    } else {
                        self.record_again()?;
                    }
                }
            }
            return Ok(None);
        };
        self.last_frame = std::time::Instant::now();
        // The host's resolution or rotation changed under the monitor stream.
        let now = if self.src == Src::Monitor { pipe.source_size() } else { None };
        if let Some(now) = now.filter(|&n| n != self.screen) {
            self.screen = now;
            self.monitors = zbus::block_on(monitors(&self.conn));
            if self.app.is_none() {
                // The agent tells the viewer the new size and asks for a new target, which
                // remakes the pipeline; this frame was scaled for the old one.
                self.desk = now;
                return Ok(None);
            }
            self.refresh_app(true);
        }
        if !self.native() {
            return to_image(&s).map(Some);
        }
        // Cut and scaled straight from the stream's buffer: one copy of the part sent, not three
        // of the whole frame.
        let caps = s.caps().ok_or("frame without caps")?;
        let info = gst_video::VideoInfo::from_caps(caps).map_err(|e| e.to_string())?;
        let buf = s.buffer().ok_or("frame without buffer")?;
        let map = buf.map_readable().map_err(|e| e.to_string())?;
        let frame = Pixels { w: info.width() as usize, h: info.height() as usize, stride: info.stride()[0] as usize, data: map.as_slice() };
        if self.app.is_some() {
            self.refresh_app(false);
            // Its last window closed: the whole monitor comes next, the pipeline already restarted.
            let Some(a) = self.app.as_ref() else { return Ok(None) };
            let img = region::crop_masked(&frame, a.area, &a.shown);
            if (img.w, img.h) != self.desk {
                self.desk = (img.w, img.h);
                self.target = self.desk;
            }
            if self.target == self.desk {
                return Ok(Some(img));
            }
            return Ok(Some(self.shrink.image(&img.data, img.w, img.h, img.stride, self.target.0, self.target.1)));
        }
        // A window stream's buffers can be larger than the window; the window is the crop area.
        // Mutter marks a monitor's frames with an empty crop.
        let crop = buf.meta::<gst_video::VideoCropMeta>().map(|m| m.rect());
        let monitor = self.portal.as_ref().is_some_and(|p| p.monitor);
        let (mut cx, mut cy, mut cw, mut ch) = match crop {
            Some((x, y, w, h)) if w > 0 && h > 0 => (x as usize, y as usize, w as usize, h as usize),
            None if !monitor => content_box(&frame),
            _ => (0, 0, frame.w, frame.h),
        };
        if cx + cw > frame.w || cy + ch > frame.h {
            (cx, cy, cw, ch) = (0, 0, frame.w, frame.h);
        }
        if (cw, ch) != self.desk {
            // The window was resized: the agent sees the new size and asks for a new target.
            self.desk = (cw, ch);
            self.target = self.desk;
        }
        let from = &frame.data[cy * frame.stride + cx * 4..];
        if self.target != self.desk {
            return Ok(Some(self.shrink.image(from, cw, ch, frame.stride, self.target.0, self.target.1)));
        }
        let mut data = Vec::with_capacity(cw * ch * 4);
        for y in 0..ch {
            data.extend_from_slice(&from[y * frame.stride..y * frame.stride + cw * 4]);
        }
        Ok(Some(Image { w: cw, h: ch, stride: cw * 4, data }))
    }

    fn commit_text(&mut self, text: &str) -> bool {
        // Text goes where keys do, and only then (looked at again: it may have just been clicked).
        if self.app.as_ref().is_some_and(|a| !a.focused) {
            self.refresh_app(true);
        }
        if self.portal.as_ref().is_some_and(|p| !p.keyboard) || self.app.as_ref().is_some_and(|a| !a.focused) {
            return false;
        }
        self.settle(true);
        let mut given = super::ibus::type_text(text, !self.pace.holds(), self.pace.holds());
        // An IBus started again (it can abort, see ibus.rs) has no text field until a key goes
        // through it: Ctrl, which types nothing (with a modifier held it would mean something).
        if given == super::ibus::Given::NotYet && self.press(Key::Code(29), true).and_then(|_| self.press(Key::Code(29), false)).is_ok() {
            self.last_typed = Some((false, std::time::Instant::now()));
            for _ in 0..4 {
                self.settle(true);
                given = super::ibus::type_text(text, false, self.pace.holds());
                if given != super::ibus::Given::NoField {
                    break;
                }
            }
        }
        let done = given == super::ibus::Given::Typed || self.helper_commit(text);
        self.last_typed = Some((true, std::time::Instant::now()));
        done
    }

    fn clipboard_changes(&mut self) -> Option<u64> {
        let count = self.owners.get_or_insert_with(|| count_owners(&self.session)).as_ref()?;
        Some(count.load(std::sync::atomic::Ordering::Acquire))
    }

    fn pastes_with_shift(&self) -> bool {
        // Only an X window can be told (and Xwayland asked only while it runs: asking would start
        // it); those that take text from IBus never come to a paste.
        const TERMINALS: [&str; 5] = ["kitty", "alacritty", "org.wezfurlong.wezterm", "st", "st-256color"];
        let x = std::env::var("XDG_SESSION_TYPE").is_ok_and(|t| t == "x11") || xwayland_runs();
        x && super::x11::class_in_front().is_some_and(|c| TERMINALS.contains(&c.to_lowercase().as_str()))
    }

    fn input(&mut self, ev: Input) -> Result<(), String> {
        if self.portal.is_some() {
            return match ev {
                Input::KeyState { keysym, down } => self.press(Key::Sym(keysym), down),
                Input::Key { keysym, mods } => self.chord(keysym, mods),
                ev => {
                    if matches!(ev, Input::Button { .. } | Input::Scroll { .. } | Input::HScroll { .. }) {
                        self.after_text(&ev);
                        self.pace.pointer();
                    }
                    self.portal_input(ev)
                }
            };
        }
        // Sharing a program or a window: clicks only on it, keys only while it has the focus (looked
        // at again before a key is turned away: it may have just been clicked).
        if self.app.as_ref().is_some_and(|a| !a.focused) && matches!(ev, Input::Key { .. } | Input::KeyState { down: true, .. }) {
            self.refresh_app(true);
        }
        if let Some(a) = self.app.as_mut() {
            if let Input::Move { x, y } = &ev {
                a.inside = a.shown.iter().any(|r| r.contains(*x as i32, *y as i32));
            }
            let what = if matches!(a.of, Cut::Window(_)) { "window" } else { "program" };
            if !super::shared_gate(&ev, a.inside, || a.focused, what)? {
                return Ok(());
            }
        }
        match ev {
            Input::Move { x, y } => {
                let x = x.clamp(0.0, self.desk.0 as f64 - 1.0);
                let y = y.clamp(0.0, self.desk.1 as f64 - 1.0);
                // A program is cut out of the monitor stream, and a window out of its larger
                // buffers, whose coordinates the pointer uses.
                let (x, y) = match &self.app {
                    Some(a) => (x + a.area.l as f64, y + a.area.t as f64),
                    None => (x + self.origin.0 as f64, y + self.origin.1 as f64),
                };
                notify!(self, "NotifyPointerMotionAbsolute", &(self.stream_path.as_str(), x, y))
            }
            Input::Button { button, pressed } => {
                let Some(code) = super::evdev_button(button) else { return Ok(()) };
                self.after_text(&ev);
                self.pace.pointer();
                notify!(self, "NotifyPointerButton", &(i32::from(code), pressed))
            }
            Input::Scroll { steps } => {
                self.pace.pointer();
                notify!(self, "NotifyPointerAxisDiscrete", &(0u32, steps))
            }
            Input::HScroll { steps } => {
                self.pace.pointer();
                notify!(self, "NotifyPointerAxisDiscrete", &(1u32, steps))
            }
            Input::MoveBy { dx, dy } => notify!(self, "NotifyPointerMotionRelative", &(dx as f64, dy as f64)),
            Input::KeyState { keysym, down } => {
                self.settle(false);
                self.press(Key::Sym(keysym), down)
            }
            Input::SecureAttention => {
                // GNOME answers Ctrl+Alt+Del with its log-out dialog.
                for (c, down) in [(29u32, true), (56, true), (111, true), (111, false), (56, false), (29, false)] {
                    self.press(Key::Code(c), down)?;
                }
                Ok(())
            }
            Input::Key { keysym, mods } => {
                self.settle(false);
                self.chord(keysym, mods)
            }
        }
    }
}

impl Drop for Gnome {
    fn drop(&mut self) {
        self.pipe = None;
        self.pw = None;
        let _ = zbus::block_on(self.session.call_noreply("Stop", &()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gnome_before_45_gets_the_helper_in_its_own_form() {
        let [(_, meta), (_, js)] = helper_files(42);
        let m: serde_json::Value = serde_json::from_str(&meta).unwrap();
        assert_eq!(m["shell-version"], serde_json::json!(["42", "43", "44"]));
        assert_eq!(m["uuid"], HELPER_UUID);
        assert!(!js.lines().any(|l| l.starts_with("import ") || l.starts_with("export ")));
        assert_eq!(js.matches("imports.gi").count(), 1);
        assert!(js.contains("class DeskHelper {") && js.ends_with("function init() {\n    return new DeskHelper();\n}\n"));
        let [(_, meta), (_, js)] = helper_files(46);
        assert_eq!(meta, include_str!("../../assets/gnome-helper/metadata.json"));
        // A changed helper is a newer one: its version goes with its code.
        let version = serde_json::from_str::<serde_json::Value>(&meta).unwrap()["version"].as_u64();
        let hash = js.replace("\r\n", "\n").bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3));
        assert_eq!((version, hash), (Some(2), 0x21d658ea7fa6defa), "extension.js changed: raise \"version\" in metadata.json, then set both here");
        assert_eq!(js, include_str!("../../assets/gnome-helper/extension.js"));
    }

    #[test]
    fn the_helper_joins_the_enabled_extensions() {
        assert_eq!(with_helper("@as []"), format!("['{HELPER_UUID}']"));
        assert_eq!(
            with_helper("['ding@rastersoft.com', 'ubuntu-dock@ubuntu.com']"),
            format!("['ding@rastersoft.com', 'ubuntu-dock@ubuntu.com', '{HELPER_UUID}']")
        );
    }

    /// The agent is woken as pictures come, also after the monitor was recorded again (its
    /// resolution changed, or a window shared and let go): the stream that takes over wakes it.
    /// In a private session: SSHREMOTE_GNOME_TEST=1 scripts/gnome-session.sh run TESTS --ignored
    /// the_agent_is_woken
    #[test]
    #[ignore]
    fn the_agent_is_woken_after_the_monitor_is_recorded_again() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        if std::env::var_os("SSHREMOTE_GNOME_TEST").is_none() {
            return;
        }
        let woken = std::sync::Arc::new(AtomicUsize::new(0));
        let mut g = Gnome::open().expect("a GNOME session");
        let w = woken.clone();
        assert!(g.set_waker(Box::new(move || _ = w.fetch_add(1, Ordering::Relaxed))));
        // Pictures taken while the pointer moves (each move changes the screen), the wakes counted.
        let count = |g: &mut Gnome| {
            woken.store(0, Ordering::Relaxed);
            for i in 0..40 {
                g.input(Input::Move { x: 200.0 + (i % 20) as f64 * 10.0, y: 200.0 }).unwrap();
                let _ = g.grab();
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            woken.load(Ordering::Relaxed)
        };
        let before = count(&mut g);
        g.screen_changed();
        let after = count(&mut g);
        eprintln!("woken {before} times before, {after} after the monitor was recorded again");
        assert!(before > 5 && after > 5);
    }

    /// GNOME's pointer kept apart: it comes beside the frames, its picture once with where it
    /// is, pictures leave it out, and put back it is drawn in again. In a private session:
    /// SSHREMOTE_GNOME_TEST=1 scripts/gnome-session.sh run TESTS --ignored the_gnome_pointer_comes_apart
    #[test]
    #[ignore]
    fn the_gnome_pointer_comes_apart() {
        if std::env::var_os("SSHREMOTE_GNOME_TEST").is_none() {
            return;
        }
        let pause = || std::thread::sleep(std::time::Duration::from_millis(20));
        let next = |g: &mut Gnome| (0..150).find_map(|_| g.grab().unwrap().or_else(|| (pause(), None).1));
        // The pixels around a point, to tell whether the pointer is drawn there.
        let around = |img: &Image, (x, y): (usize, usize)| -> Vec<u8> {
            (y..y + 24).flat_map(|r| img.data[r * img.stride + x * 4..][..24 * 4].to_vec()).collect()
        };
        let mut g = Gnome::open().expect("a GNOME session");
        assert!(g.pw.is_some(), "the stream is read here");
        // A new session's first move can leave the pointer in its corner's column.
        g.input(Input::Move { x: 250.0, y: 150.0 }).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(200));
        g.input(Input::Move { x: 300.0, y: 200.0 }).unwrap();
        assert!(g.pointer_apart(true));
        let without = next(&mut g).expect("a picture");
        let (mut shape, mut at) = (None, None);
        for _ in 0..150 {
            let (s, a) = g.pointer();
            shape = shape.or(s);
            at = a;
            if shape.is_some() && at == Some((300, 200)) {
                break;
            }
            pause();
        }
        let shape = shape.expect("the pointer's picture");
        assert!(shape.w > 0 && shape.rgba.len() == shape.w * shape.h * 4, "{}x{}", shape.w, shape.h);
        assert_eq!(at, Some((300, 200)));
        assert!(g.pointer().0.is_none(), "the same picture is not sent again");
        g.input(Input::Move { x: 500.0, y: 400.0 }).unwrap();
        assert!((0..150).any(|_| g.pointer().1 == Some((500, 400)) || (pause(), false).1), "where it went");
        // Moved by so much (the mouse for games), and back.
        g.input(Input::MoveBy { dx: 40, dy: -30 }).unwrap();
        assert!((0..150).any(|_| g.pointer().1 == Some((540, 370)) || (pause(), false).1), "moved by 40, -30: {:?}", g.pointer().1);
        g.input(Input::MoveBy { dx: -40, dy: 30 }).unwrap();
        assert!((0..150).any(|_| g.pointer().1 == Some((500, 400)) || (pause(), false).1), "and back");
        let still = next(&mut g).unwrap_or(without);
        let bare = around(&still, (490, 390));
        // Put back into the pictures, it is drawn where it is.
        assert!(g.pointer_apart(false));
        let with = next(&mut g).expect("a picture with the pointer");
        assert_ne!(around(&with, (490, 390)), bare, "the pointer drawn in");
        assert_eq!(around(&with, (100, 600)), around(&still, (100, 600)), "and nothing else changed");
    }
}
