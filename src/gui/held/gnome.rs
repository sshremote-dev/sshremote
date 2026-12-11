//! On GNOME under Wayland, where no program may place another's window: the sshremote helper
//! extension, inside GNOME Shell, holds the program's own window over its pane. It catches the
//! window as it is made (unseen from its first frame), puts it over the pane of this window, moves
//! it with this window, minimizes it while the pane is not shown, and lets it go when the pane
//! closes or this program ends. This side tells it where the pane is, in this window's logical
//! pixels.

use std::time::{Duration, Instant};

use eframe::egui::{self, Align2, FontId, Rect};
use zbus::{Connection, Proxy};

const DEST: &str = "io.github.thinkbigx.SshRemote.Windows";
const PATH: &str = "/io/github/thinkbigx/SshRemote/Windows";

fn conn() -> Option<&'static Connection> {
    static CONN: std::sync::OnceLock<Option<Connection>> = std::sync::OnceLock::new();
    CONN.get_or_init(|| zbus::block_on(zbus::connection::Builder::session().method_timeout(Duration::from_millis(500)).build()).ok()).as_ref()
}

fn call<B, R>(method: &str, body: &B) -> Option<R>
where
    B: zbus::export::serde::Serialize + zbus::DynamicType,
    R: for<'d> zbus::wire::DynamicDeserialize<'d>,
{
    let conn = conn()?;
    zbus::block_on(async { Proxy::new(conn, DEST, PATH, DEST).await?.call(method, body).await }).ok()
}

/// A GNOME session on Wayland whose helper holds windows (one from before this version is brought
/// up to date, which GNOME loads at the next login).
pub(in crate::gui) fn here() -> bool {
    static HERE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *HERE.get_or_init(|| {
        // The helper answers only inside GNOME Shell.
        if std::env::var_os("WAYLAND_DISPLAY").is_none() {
            return false;
        }
        let Some(conn) = conn() else { return false };
        let xml = zbus::block_on(async {
            let i = zbus::fdo::IntrospectableProxy::builder(conn).destination(DEST).path(PATH).build().await.ok()?;
            i.introspect().await.ok()
        });
        let Some(xml) = xml else { return false };
        // Its files brought up to date where they differ (GNOME loads them at the next login).
        crate::capture::gnome_helper_update();
        PIDS.store(xml.contains("\"Pid\""), std::sync::atomic::Ordering::Relaxed);
        xml.contains("\"Catch\"")
    })
}

/// A window as the helper lists it: id, title, program, frame (x, y, width, height), hidden,
/// shareable, focused, and the window it belongs to (over which it opened).
type Row = (u64, String, String, i32, i32, i32, i32, bool, bool, bool, u64);

/// The windows open over window `id` (a question its program asks, say).
fn over(id: u64) -> Vec<u64> {
    let list: Vec<Row> = call("List", &()).unwrap_or_default();
    list.into_iter().filter(|w| w.10 == id && w.0 != id).map(|w| w.0).collect()
}

const LOOK: Duration = Duration::from_millis(150);
const POLL: Duration = Duration::from_millis(250);
const GIVE_UP: Duration = Duration::from_secs(20);

pub(in crate::gui) struct Held {
    /// The window looked out for (`Catch`), until one is held.
    token: Option<u32>,
    id: u64,
    /// Opened for the pane (closed with it), rather than one already open.
    new: bool,
    what: String,
    name: String,
    since: Instant,
    looked: Instant,
    said: Option<String>,
    ended: bool,
    /// What the helper was last told, and when it was last asked how the window is.
    told: Option<([i32; 6], bool)>,
    polled: Instant,
    /// Asked to close with its pane: the windows it had open over it then.
    asked: Option<Vec<u64>>,
}

/// It tells a window's process (since 0.33.49).
static PIDS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether window `id` is this program's own or its connection notice (no, where the helper can't say).
fn ours(id: u64, program: Option<&str>) -> bool {
    if !PIDS.load(std::sync::atomic::Ordering::Relaxed) {
        // A helper before 0.33.49 tells no process: the notice by its app id (GNOME's name for it).
        let named = |p: &str| {
            let p = p.to_lowercase();
            p.starts_with("sshremote") || p.contains("ssh remote")
        };
        return match program {
            Some(p) => named(p),
            None => call::<_, Vec<Row>>("List", &()).unwrap_or_default().iter().any(|w| w.0 == id && named(&w.2)),
        };
    }
    call::<_, i32>("Pid", &(id,)).and_then(|p| u32::try_from(p).ok()).is_some_and(|p| p == std::process::id() || crate::chat::is_notice(p))
}

impl Held {
    pub(in crate::gui) fn start(kind: u8, text: &str) -> Held {
        // (The helper's files are brought up to date again where that could not be done yet.)
        crate::capture::gnome_helper_update();
        let token: Option<u32> = call("Catch", &(std::process::id(),));
        let (name, mut said) = match crate::apps::launch(kind, text) {
            Ok(n) => (n, None),
            Err(e) => (String::new(), Some(t!("It could not be started: {}.", crate::lang::tr_msg(&e)))),
        };
        if token.is_none() && said.is_none() {
            said = Some(t!("GNOME's sshremote helper does not answer, so this program stays a window of its own.").into());
        }
        let what = if name.is_empty() { text.trim().trim_end_matches('/').rsplit('/').next().unwrap_or(text).to_string() } else { name.clone() };
        let now = Instant::now();
        let mut held = Held { token, id: 0, new: false, what, name, since: now, looked: now, said, ended: false, told: None, polled: now - POLL, asked: None };
        // Nothing was started: the next window another program opens is none of this pane's.
        if held.said.is_some() {
            held.forget();
        }
        held
    }

    /// The wait for its window is over: what the helper caught meanwhile is let be.
    fn forget(&mut self) {
        if let Some(t) = self.token.take() {
            let _: Option<()> = call("Forget", &(t,));
        }
    }

    pub(in crate::gui) fn ended(&self) -> bool {
        self.ended
    }

    /// Its window: the one the helper caught, or (after a few seconds) one of the program started,
    /// already open (a program that opens one window only and shows that again).
    fn find(&mut self) {
        if self.take_caught() {
            return;
        }
        let first = self.name.to_lowercase().split_whitespace().next().unwrap_or("").to_string();
        if self.since.elapsed() < Duration::from_secs(3) || first.is_empty() {
            return;
        }
        let list: Vec<Row> = call("List", &()).unwrap_or_default();
        // (Asked last of this program's own: a call each.)
        if let Some(w) = list.iter().find(|w| w.8 && w.2.to_lowercase().contains(&first) && !w.2.to_lowercase().contains("ssh remote") && !ours(w.0, Some(&w.2))) {
            self.id = w.0;
        }
    }

    /// Takes the window caught (an older helper's caught notice let go); whether one was caught.
    fn take_caught(&mut self) -> bool {
        let Some(t) = self.token else { return false };
        let id: u64 = call("Caught", &(t,)).unwrap_or(0);
        if id == 0 {
            return false;
        }
        if ours(id, None) {
            self.forget();
            self.token = call("Catch", &(std::process::id(),));
        } else {
            (self.id, self.new) = (id, true);
        }
        true
    }

    pub(in crate::gui) fn show(&mut self, ui: &mut egui::Ui, rect: Rect) {
        let ctx = ui.ctx().clone();
        if self.id == 0 && self.said.is_none() && self.looked.elapsed() >= LOOK {
            self.looked = Instant::now();
            self.find();
            if self.id == 0 && self.since.elapsed() > GIVE_UP {
                self.said = Some(t!("{} opened no window of its own to show here.", self.what));
                self.forget();
            }
        }
        let text = match (self.id, &self.said) {
            (0, Some(s)) => s.clone(),
            (0, None) => t!("Starting {}\u{2026}", self.what),
            _ => t!("{} is here", self.what),
        };
        ui.painter().text(rect.center(), Align2::CENTER_CENTER, text, FontId::proportional(14.0), ui.visuals().weak_text_color());
        if self.id == 0 {
            // Nothing more to look for once it has said why.
            if self.said.is_none() {
                ctx.request_repaint_after(POLL);
            }
            return;
        }
        ctx.request_repaint_after(POLL);
        let minimized = ctx.input(|i| i.viewport().minimized.unwrap_or(false));
        let shown = !minimized && !super::covered(&ctx, rect);
        self.tell(&ctx, rect, shown);
        // Held now: its wait is over.
        self.forget();
    }

    /// Where the pane is in this window, in logical pixels, and whether the window shows: told when
    /// it changes, and asked again every so often (whether the window is still there).
    fn tell(&mut self, ctx: &egui::Context, rect: Rect, shown: bool) {
        let z = ctx.zoom_factor();
        let px = |v: f32| (v * z).round() as i32;
        let whole = ctx.content_rect();
        let at = [px(whole.width()), px(whole.height()), px(rect.min.x - whole.min.x), px(rect.min.y - whole.min.y), px(rect.width()), px(rect.height())];
        if self.told == Some((at, shown)) && self.polled.elapsed() < POLL {
            return;
        }
        self.told = Some((at, shown));
        self.polled = Instant::now();
        let state: Option<String> = call("Hold", &(self.id, std::process::id(), at[0], at[1], at[2], at[3], at[4], at[5], shown));
        if state.as_deref() == Some("gone") {
            self.id = 0;
            self.ended = true;
        }
    }

    /// Not drawn this frame: out of sight, and asked every so often whether it is still there.
    pub(in crate::gui) fn hide(&mut self) {
        // Hidden too: what was caught taken (an older helper's notice let go); the wait ends in time.
        if self.id == 0 && self.token.is_some() && self.looked.elapsed() >= Duration::from_secs(1) {
            self.looked = Instant::now();
            self.take_caught();
            if self.id == 0 && self.since.elapsed() > GIVE_UP {
                self.forget();
            }
        }
        let Some((at, shown)) = self.told.filter(|_| self.id != 0) else { return };
        if !shown && self.polled.elapsed() < POLL {
            return;
        }
        self.told = Some((at, false));
        self.polled = Instant::now();
        let state: Option<String> = call("Hold", &(self.id, std::process::id(), at[0], at[1], at[2], at[3], at[4], at[5], false));
        if state.as_deref() == Some("gone") {
            self.id = 0;
            self.ended = true;
        }
    }

    /// The pane is to close: a window opened for it is asked to close and stays on the pane
    /// meanwhile, as its program may ask first (to save, to close its tabs), answered there;
    /// false while it is open. Else (or with a helper from before this) it goes now: true.
    pub(in crate::gui) fn ask_close(&mut self) -> bool {
        if self.id != 0 && self.new {
            let open = over(self.id);
            if call::<_, bool>("Close", &(self.id,)) == Some(true) {
                self.asked = Some(open);
                return false;
            }
        }
        self.close();
        true
    }

    /// Its program, asked to close, has opened a window over its window since: the question it
    /// asks first.
    pub(in crate::gui) fn asking(&self) -> bool {
        let Some(open) = self.asked.as_ref().filter(|_| self.id != 0) else { return false };
        over(self.id).iter().any(|o| !open.contains(o))
    }

    /// The pane closes: its program with it (it may ask to save first), or a window that was
    /// already open put back where it was.
    pub(in crate::gui) fn close(&mut self) {
        if let Some(t) = self.token.take() {
            let caught: u64 = call("Caught", &(t,)).unwrap_or(0);
            if caught != 0 && self.id == 0 && !ours(caught, None) {
                (self.id, self.new) = (caught, true);
            }
            let _: Option<()> = call("Forget", &(t,));
        }
        self.asked = None;
        if self.id != 0 {
            let _: Option<()> = call("Release", &(self.id, self.new));
            self.id = 0;
        }
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.close();
    }
}
