//! A connected host: its screen, the toolbar, input, files, terminal and chat.

use super::*;
use crate::capture::Share;

mod input;
mod panels;
mod print;
mod toolbar;
mod transfer;
pub(super) use input::pointer_grab;
pub(super) use transfer::Carry;

/// Windows or programs offered for sharing, or why there are none.
type WindowList = Result<Vec<crate::capture::WindowInfo>, String>;

pub(super) type Deferred = Box<dyn FnOnce(&mut Remote, &egui::Context) -> Result<(), String>>;

/// `p` moved to the nearest corner of a pixel of the screen: a picture drawn from there maps its
/// pixels onto the screen's, where half a pixel off would blur every one of them.
fn on_pixels(p: Pos2, ppp: f32) -> Pos2 {
    Pos2::new((p.x * ppp).round() / ppp, (p.y * ppp).round() / ppp)
}

/// The host's picture at a pane's size when that is smaller: each pixel the mean of the host's
/// pixels it covers (only rows that changed are made again), drawn pixel for pixel. The host sends
/// its own pixels, which its lossless coding and scrolls keep exact; made smaller there, every
/// scroll would be resent and text would cost far more.
struct Small {
    shrink: crate::capture::Shrink<3>,
    tex: Option<TextureHandle>,
    size: (usize, usize),
}

/// Tells the panes' pictures apart in egui's keyboard focus.
static NEXT_KEYS_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// A connection shown in a workspace pane: its screen, files or terminal. The workspace draws its
/// toolbar and owns full screen; the pane takes input only while it is the active one.
pub(super) struct Remote {
    pub(super) active: bool,
    /// A web app's page (`capture::browser`): a page's controls (back, forward, reload), not a
    /// computer's.
    pub(super) web: bool,
    /// The host has no screen to show (`capture::NoScreen`): the pane opens on its terminal.
    screenless: bool,
    screen_moved: bool,
    /// The pixels to a point a web page was last told (it lays itself out by them).
    density: Option<u16>,
    /// Ctrl+Alt+Enter was pressed in it: the workspace turns full screen on or off.
    pub(super) full_toggle: bool,
    /// The key of one of the user's shortcuts, taken as it went down: its going up is taken too.
    shortcut_held: Option<Key>,
    /// The pane is the whole full-screen window (zoomed, or the window's only pane in full
    /// screen): the picture fills it.
    pub(super) filling: bool,
    /// In a pane: it wants the system keys (pointer over its picture, "Send system keys" on);
    /// the app turns the grab on for whichever window and pane asks.
    pub(super) grab_wanted: bool,
    /// In a pane: its shell ended, and with it the pane.
    pub(super) pane_closed: bool,
    sess: Session,
    rx: crate::session::Events,
    ctl: Control,
    fb: Framebuffer,
    tex: Option<TextureHandle>,
    /// How `tex` is sampled: texel for texel where the picture is drawn at its own size (the same
    /// picture as smoothing, at a fraction of a software renderer's work), smoothed where larger.
    pub(in crate::gui) tex_filter: TextureOptions,
    /// The picture made smaller here for a pane smaller than the host's screen, and whether the
    /// host's picture changed since.
    small: Option<Small>,
    fb_dirty: bool,
    /// The host's pointer, drawn here (the pictures leave it out): its picture, size and the
    /// pixel that points, in the host's pixels, and where the host has it (None: hidden).
    pointer_tex: Option<(TextureHandle, Vec2, Vec2)>,
    host_pointer: Option<(i16, i16)>,
    label: String,
    agent_info: String,
    /// Who is at the screen, for the chat: "user (address)".
    peer: crate::chat::Peer,
    fit: Fit,
    /// In full screen, fit to the window fills it all, stretched a little where the shapes
    /// differ (a 16:9 host on a 16:10 screen), rather than leave bars.
    fill_full: bool,
    /// How far a fixed-size picture is scrolled, in points.
    pan: Vec2,
    /// A picture larger than the pane follows the pointer there when it moves by itself (the
    /// person there, or a program, moving it); `followed`: where it was when last looked at.
    follow: bool,
    followed: Option<(i16, i16)>,
    /// The picture goes to the monitor there the pointer goes to, when the person there or a
    /// program moves it; where on the host's desktop it was last (with the monitor shown then),
    /// and when the monitor last changed (the agent says a moment late where the pointer is).
    pub(in crate::gui) follow_screens: bool,
    pointer_desk: Option<((i32, i32), usize)>,
    /// The window in front there was heard of (the first time is where it is, not a change).
    focus_heard: bool,
    /// The computer's ID and the relay it is saved at, for one reached by it (what it says of
    /// its relays is kept for it).
    pub(in crate::gui) by_id: Option<(String, String)>,
    /// This viewer's pointer is shown to others watching the same computer; theirs, as told.
    pub(in crate::gui) share_pointer: bool,
    others: Vec<(u32, String, i32, i32)>,
    screen_changed: Option<std::time::Instant>,
    /// Remote access there runs without administrator rights (`ToClient::Unelevated`); and
    /// whether they were asked for already.
    unelevated: bool,
    elevation_asked: bool,
    clip: Clip,
    share_clipboard: bool,
    /// A picture from there being put on this clipboard.
    image_in: Option<std::sync::mpsc::Receiver<bool>>,
    /// The mark of the picture on this clipboard when that computer's clipboard last changed:
    /// it is older than what is there, and Ctrl+V does not paste it over it.
    pub(super) stale_picture: std::sync::Arc<std::sync::Mutex<Option<(usize, u64)>>>,
    /// That picture is being looked at.
    marking: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Watching only: no key, click or wheel reaches the SSH host.
    view_only: bool,
    /// This computer's own screen in its own window: what is typed or clicked here would come back
    /// to this window, so none of it is sent (its windows are used directly).
    mirror: bool,
    held: BTreeSet<u32>,
    /// Mouse buttons down at the host (bit n for button n), let go of with the keys.
    buttons: u16,
    mods: Modifiers,
    /// Ctrl and the command key (⌘ on a Mac, Win elsewhere) trade places on their way, between a
    /// Mac and another computer: each side's copy, paste and other shortcuts with the key its
    /// people press for them.
    swap_cmd: bool,
    /// Keys typed as this keyboard labels them (its layout and its input method make the
    /// characters, sent as text), not where they are on it.
    labelled: bool,
    pointer: (u16, u16),
    view: (u16, u16),
    view_changed: Option<Instant>,
    win_next: bool,
    /// Notifications at the bottom right.
    toasts: super::toast::Toasts,
    grab_keys: bool,
    /// Files and pictures on their way.
    pub(super) transfers: Transfers,
    sound: Option<crate::audio::Player>,
    /// The chat with the person at the screen.
    chat: ChatPanel,
    /// The terminal of this session.
    term: TermPanel,
    /// Why the picture is paused.
    pause: Pause,
    /// The host's monitors.
    pub(super) screens: Screens,
    /// The agent encodes films in H.265 on its video hardware (`CAN_H265`).
    can_h265: bool,
    /// What the person at a computer reached by its ID lets this viewer do (`grant`).
    pub(super) allowed: u8,
    /// What can be done to the computer itself and what is on (`hostctl` bits), once asked.
    pub(super) host: Option<(u8, u8)>,
    pub(super) host_asked: bool,
    /// Told to restart: the connection lost next is tried again for as long as a restart takes.
    pub(in crate::gui) restarting: bool,
    /// Left and right mouse buttons traded there, and the wheel turned the other way (kept).
    pub(in crate::gui) swap_buttons: bool,
    /// The sign-in password being typed in the keys menu, to type there (never shown).
    pub(in crate::gui) sign_in: String,
    pub(in crate::gui) keep_sign_in: bool,
    /// Whether one is kept in the password store for this computer (looked up once).
    pub(in crate::gui) sign_in_kept: Option<bool>,
    pub(in crate::gui) reverse_wheel: bool,
    /// This computer awake while it shows the other's screen (nobody types here meanwhile).
    _awake: crate::sys::KeepAwake,
    /// A paste the keys of this frame already made (text or files), so the key's release does not
    /// make another.
    pub(super) paste_seen: bool,
    /// Files copied here going over to be pasted there: the batch, its uploads, and their names.
    pub(super) pasting: Option<(String, Vec<u32>, Vec<String>)>,
    /// A voice call.
    pub(super) call: Call,
    /// The screen being recorded to a video file.
    pub(super) recording: Option<crate::record::Recording>,
    /// Wheel movement not yet a whole step at the host (trackpads send many small ones).
    wheel: Vec2,
    /// The file manager, while the pane shows the files.
    files: Option<crate::filewin::FileWindow>,
    /// The pane shows the file manager alone, with no screen.
    files_only: bool,
    ssh_cmd: Option<Vec<String>>,
    /// Choosing what to share.
    picking: Picking,
    /// Where the remote picture was drawn last, to tell when the pointer is over it.
    last_shown: Option<Rect>,
    /// Enough of the background showed around the picture last time for it to move there.
    backdrop_shows: bool,
    /// The picture's place in egui's keyboard focus, held while its keys go to the host.
    keys_id: egui::Id,
    /// The host's print jobs.
    prints: Prints,
    /// The computer's address, asked to trust this one (`ToAgent::TrustMe`).
    trust_for: Option<String>,
    /// The mouse for games.
    pub(super) games: GamesMouse,
}

/// Files and pictures on their way to the host and from it.
pub(super) struct Transfers {
    uploads: std::collections::VecDeque<Upload>,
    next_upload: u32,
    inbox: crate::files::Inbox,
    /// Downloads in progress: id, name and the request tag (0 for the Downloads folder).
    downloads: Vec<(u32, String, u32)>,
    /// Local folder each tagged download request writes into.
    fetch_dirs: std::collections::HashMap<u32, std::path::PathBuf>,
    /// What each fetch of files copied there may still bring, in bytes, as the host said.
    pub(super) clip_budget: std::collections::HashMap<u32, u64>,
    next_tag: u32,
    /// What this viewer asked the host for: the downloads' tags (with the path each asked for) and
    /// pictures of the screen not yet come. Files and pictures nobody here asked for are not kept.
    pub(super) asked: std::collections::HashMap<u32, String>,
    pub(super) snaps_asked: u32,
    /// Going on with the transfers a broken connection cut off.
    resume: transfer::Resume,
    /// Files dropped or pasted on a terminal of this session, going to the host's drop folder.
    pub(super) term_drops: Vec<transfer::TermDrop>,
    /// Files copied there coming over for the clipboard here: the folder, fetches left, and the
    /// paths to put on the clipboard.
    pub(super) clip_in: Option<(Vec<u32>, Vec<std::path::PathBuf>)>,
    /// Uploads and downloads finished since the last notice about them.
    sent: Settled,
    got: Settled,
}

/// The terminal of this session: its window while open, in place of the remote screen in this
/// pane, in a window of its own, or as a panel under the picture (its height, and whether it has
/// the keyboard).
struct TermPanel {
    window: Option<crate::termwin::TermWindow>,
    inline: bool,
    detached: bool,
    split: bool,
    height: f32,
    focus: bool,
}

/// The picture paused: at all, by the user (rather than the pane showing something else), and
/// because the pane is not drawn (another tab, behind a zoomed pane).
struct Pause {
    on: bool,
    by_user: bool,
    hidden: bool,
}

/// The host's monitors: their list and the one shown.
pub(super) struct Screens {
    list: Vec<crate::proto::MonitorInfo>,
    current: usize,
    /// The agent adds screens to the host for the session (`CAN_SCREENS`), or would once the
    /// helper is installed there (`CAN_SCREENS_WITH_HELPER`).
    adds: bool,
    need_helper: bool,
    /// The resolutions the shown screen can be set to, the one it has and its own (`Modes`).
    modes: crate::proto::ScreenModes,
    /// The host said them at all (one older than 0.21.0 never does).
    modes_heard: bool,
    /// The monitor the user picked, if any, to pick again after a reconnect.
    chosen: Option<u8>,
    /// Every monitor of the host was asked for, each in a window of its own (taken by the
    /// workspace, which opens them).
    pub(super) spread_asked: bool,
    /// Every monitor of the host was asked for side by side in this tab, as they lie.
    pub(super) beside_asked: bool,
    /// The host turned out to have several screens (its list came, or grew): a window already in
    /// full screen spreads them over this computer's monitors then.
    pub(super) heard: bool,
}

/// Choosing what to share: the chooser while open (the window list once it arrived, and the tab
/// shown), and what is shared now (kind as in `capture::Share`, and a description).
struct Picking {
    chooser: Option<(Option<WindowList>, u8)>,
    sharing: (u8, String),
    /// The next click on the picture chooses the window to share; that click has been pressed
    /// (the release of the click that opened the mode does not count).
    by_click: bool,
    pressed: bool,
    /// When to share the window that the choosing click brought to the front.
    at: Option<Instant>,
}

/// The chat with the person at the screen.
struct ChatPanel {
    /// The open panel: messages (from the remote side?, text) and the line being typed.
    open: Option<(Vec<crate::chat::Line>, String)>,
    /// Messages kept while the panel is closed, and how many are unread.
    lines: Vec<crate::chat::Line>,
    unread: usize,
    /// The second the host's last messages came in, and how many in it.
    flood: (std::time::Instant, u32),
    /// How many of the messages are from earlier sessions with this host.
    earlier: usize,
    /// The panel's width beside the picture.
    width: f32,
}

/// A voice call: its state (`chat::CALL_*`), and while talking the microphone here and a
/// player for theirs.
pub(super) struct Call {
    pub(super) state: u8,
    mic: Option<crate::audio::Capture>,
    player: Option<crate::audio::Player>,
}

/// The host's print jobs waiting to be asked about (id, size, name, its path there), those being
/// fetched (by tag), and what printing them here came to.
struct Prints {
    asks: Vec<(u32, u64, String, String)>,
    fetching: std::collections::HashMap<u32, print::Fetching>,
    done: (mpsc::Sender<String>, mpsc::Receiver<String>),
}

/// The mouse for games: on, holding the pointer now (until Ctrl+Alt), as the window was last told
/// (`grab_set`), and movement not yet a whole pixel; the button whose click took hold (its release
/// stays here too), and Ctrl+Alt held with no other key yet.
pub(super) struct GamesMouse {
    pub(super) on: bool,
    held: bool,
    grab_set: bool,
    moved_by: Vec2,
    hold_click: Option<egui::PointerButton>,
    let_go_armed: bool,
}

/// A file being sent to the remote host.
struct Upload {
    id: u32,
    name: String,
    /// The remote folder chosen in the file window; `None` for the Downloads folder.
    dir: Option<String>,
    cancelled: bool,
    /// Why the local file could not be read to the end.
    error: Option<String>,
    path: std::path::PathBuf,
    /// Open while it is the one being sent: they go one after another.
    file: Option<std::fs::File>,
    size: u64,
    sent: u64,
    acked: u64,
    ended: bool,
    /// The file's size and time of change when it was first opened, to tell it is still the
    /// file being sent when a broken connection's transfer goes on.
    stamp: Option<(u64, Option<std::time::SystemTime>)>,
    /// Goes on from this many bytes the host has, once it says so (`ToClient::FileFrom`).
    from: Option<u64>,
    /// Asked the host where to go on from, and waits for the answer.
    asking: bool,
}

/// Files that arrived whole, told as one notice once the transfers settle: a folder of a
/// thousand files is one line, not a thousand.
#[derive(Default)]
struct Settled {
    count: usize,
    /// The last file's name, and the folder they went into.
    name: String,
    folder: String,
    at: Option<Instant>,
}

impl Settled {
    fn add(&mut self, name: String, folder: String) {
        self.count += 1;
        (self.name, self.folder, self.at) = (name, folder, Some(Instant::now()));
    }

    /// Done and quiet for a moment.
    fn due(&self) -> bool {
        self.at.is_some_and(|t| t.elapsed() > Duration::from_millis(800))
    }

    /// How soon `due` turns true, for the window to be drawn then.
    fn due_in(&self) -> Option<Duration> {
        self.at.map(|t| Duration::from_millis(810).saturating_sub(t.elapsed()))
    }
}

/// Unacknowledged upload bytes; more would only queue in ssh and delay the screen.
const UPLOAD_WINDOW: u64 = 1 << 20;
const UPLOAD_CHUNK: usize = 64 << 10;

/// How long one frame may spend on network messages before the window is drawn.
const PUMP_BUDGET: Duration = Duration::from_millis(12);


/// What the user chose for a connection, carried over when it is made again after a drop: a
/// host set to view only stays view only.
pub(super) struct Prefs {
    view_only: bool,
    fit: Fit,
    fill_full: bool,
    share_clipboard: bool,
    grab_keys: bool,
    sound: bool,
    quality: Quality,
    chat: bool,
    chat_w: f32,
    term_h: f32,
    monitor: Option<u8>,
    paused: bool,
    games: bool,
}

/// The picture quality chosen: adapting to the link, a preset, or settings of the user's own.
#[derive(Clone, Copy)]
enum Quality {
    Auto,
    Preset(usize),
    Custom(Mode, u8, u8),
}

impl Remote {
    pub(super) fn new(
        sess: Session,
        rx: crate::session::Events,
        ctl: Control,
        label: String,
        ssh_cmd: Option<Vec<String>>,
    ) -> Self {
        // The conversation with this host so far, from earlier sessions.
        let chat_lines = crate::chat::load_history(label.split("  ").next().unwrap_or(&label));
        // The pointer is drawn here where this mouse is, never a round trip behind it.
        let mut ctl = ctl;
        ctl.s.formats |= crate::proto::FORMAT_POINTER;
        let swap_cmd = swap_by_default(&sess.backend);
        let mut r = Remote {
            web: sess.backend == "browser",
            screenless: sess.backend == "none",
            screen_moved: false,
            density: None,
            active: true,
            full_toggle: false,
            shortcut_held: None,
            filling: false,
            grab_wanted: false,
            pane_closed: false,
            term: TermPanel { window: None, inline: false, detached: false, split: false, height: 260.0, focus: false },
            files_only: false,
            picking: Picking { chooser: None, sharing: (0, String::new()), by_click: false, pressed: false, at: None },
            last_shown: None,
            backdrop_shows: true,
            keys_id: egui::Id::unique(("remote-keys", NEXT_KEYS_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed))),
            peer: crate::chat::Peer::new(label.split("  ").next().unwrap_or(&label)),
            label,
            agent_info: String::new(),
            sess,
            rx,
            ctl,
            fb: Framebuffer::default(),
            tex: None,
            tex_filter: TextureOptions::LINEAR,
            small: None,
            fb_dirty: false,
            pointer_tex: None,
            host_pointer: None,
            fit: Fit::Window,
            fill_full: true,
            pan: Vec2::ZERO,
            follow: crate::hosts::setting("follow_pointer").is_none_or(|v| v != "no"),
            follow_screens: crate::hosts::setting("follow_screens").is_some_and(|v| v == "yes"),
            pointer_desk: None,
            focus_heard: false,
            by_id: None,
            share_pointer: crate::hosts::setting("share_pointer").is_some_and(|v| v == "yes"),
            others: Vec::new(),
            screen_changed: None,
            followed: None,
            unelevated: false,
            elevation_asked: false,
            clip: Clip::new(),
            image_in: None,
            stale_picture: Default::default(),
            marking: Default::default(),
            share_clipboard: true,
            view_only: false,
            mirror: false,
            held: BTreeSet::new(),
            buttons: 0,
            mods: Modifiers::NONE,
            swap_cmd,
            labelled: crate::hosts::setting("type_labelled").is_some_and(|v| v == "yes"),
            pointer: (u16::MAX, u16::MAX),
            view: (0, 0),
            view_changed: None,
            win_next: false,
            toasts: Default::default(),
            grab_keys: true,
            transfers: Transfers {
                uploads: std::collections::VecDeque::new(),
                next_upload: 1,
                inbox: crate::files::Inbox::default(),
                downloads: Vec::new(),
                fetch_dirs: Default::default(),
                clip_budget: Default::default(),
                next_tag: 1,
                asked: Default::default(),
                snaps_asked: 0,
                resume: Default::default(),
                term_drops: Vec::new(),
                clip_in: None,
                sent: Settled::default(),
                got: Settled::default(),
            },
            sound: None,
            chat: ChatPanel {
                open: None,
                earlier: chat_lines.len(),
                lines: chat_lines,
                flood: (std::time::Instant::now(), 0),
                unread: 0,
                width: 340.0,
            },
            pause: Pause { on: false, by_user: false, hidden: false },
            screens: Screens {
                list: Vec::new(),
                current: 0,
                adds: false,
                need_helper: false,
                modes: (Vec::new(), (0, 0), (0, 0)),
                modes_heard: false,
                chosen: None,
                spread_asked: false,
                beside_asked: false,
                heard: false,
            },
            can_h265: false,
            allowed: crate::grant::ALL,
            host: None,
            host_asked: false,
            restarting: false,
            swap_buttons: crate::hosts::setting("swap_buttons").is_some_and(|v| v == "yes"),
            sign_in: String::new(),
            keep_sign_in: false,
            sign_in_kept: None,
            reverse_wheel: crate::hosts::setting("reverse_wheel").is_some_and(|v| v == "yes"),
            _awake: crate::sys::keep_awake(),
            paste_seen: false,
            pasting: None,
            call: Call { state: crate::chat::CALL_ENDED, mic: None, player: None },
            recording: None,
            wheel: Vec2::ZERO,
            files: None,
            prints: Prints { asks: Vec::new(), fetching: Default::default(), done: mpsc::channel() },
            trust_for: None,
            games: GamesMouse { on: false, held: false, grab_set: false, moved_by: Vec2::ZERO, hold_click: None, let_go_armed: false },
            ssh_cmd,
        };
        // Every screen opened is recorded, when set so (Settings, Connections).
        if !r.web && !r.screenless && crate::hosts::setting("record_outgoing").is_some_and(|v| v == "yes") {
            r.toggle_recording();
        }
        // A file whose name is taken, there and here: as set (Settings, Connections).
        let taken = crate::files::OnTaken::from_u8(crate::hosts::setting("on_taken").and_then(|v| v.parse().ok()).unwrap_or(0));
        r.transfers.inbox.on_taken = taken;
        if taken != crate::files::OnTaken::KeepBoth {
            let _ = r.send(ToAgent::OnTaken(taken.as_u8()));
        }
        if r.share_pointer {
            let _ = r.send(ToAgent::SharePointer(crate::here::who_here()));
        }
        r
    }

    /// The other viewers' pointers over the picture at `rect`, each in a colour of its own with
    /// its name: those on the monitor shown.
    fn draw_others(&self, painter: &egui::Painter, rect: Rect) {
        let at = self.screens.list.get(self.screens.current).and_then(|m| m.at).unwrap_or((0, 0));
        let k = rect.width() / self.sess.desk.0.max(1) as f32;
        for (id, name, x, y) in &self.others {
            let (lx, ly) = (x - at.0, y - at.1);
            if lx < 0 || ly < 0 || lx >= self.sess.desk.0 as i32 || ly >= self.sess.desk.1 as i32 {
                continue;
            }
            let p = rect.min + Vec2::new(lx as f32, ly as f32) * k;
            let colour: Color32 = egui::ecolor::Hsva::new((*id % 97) as f32 / 97.0, 0.75, 0.9, 1.0).into();
            let arrow = vec![p, p + Vec2::new(0.0, 17.0), p + Vec2::new(4.5, 13.0), p + Vec2::new(8.5, 20.0), p + Vec2::new(11.0, 19.0), p + Vec2::new(7.5, 12.0), p + Vec2::new(13.0, 12.0)];
            painter.add(egui::Shape::convex_polygon(arrow, colour, egui::Stroke::new(1.2, Color32::WHITE)));
            if !name.is_empty() {
                let font = egui::FontId::proportional(11.5);
                let galley = painter.layout_no_wrap(name.clone(), font, Color32::WHITE);
                let box_ = Rect::from_min_size(p + Vec2::new(12.0, 18.0), galley.size() + Vec2::new(8.0, 4.0));
                painter.rect_filled(box_, 4.0, colour);
                painter.galley(box_.min + Vec2::new(4.0, 2.0), galley, Color32::WHITE);
            }
        }
    }

    /// One frame of the pane, with the system keys taken from Windows for it; on an error the
    /// session is closed.
    pub(super) fn show(&mut self, ui: &mut egui::Ui, grabbed: Vec<(u32, bool)>) -> Result<(), String> {
        let ctx = ui.ctx().clone();
        // A host with no screen to show opens on its terminal (or its files, without a terminal).
        if self.screenless && self.mode() == super::workspace::PaneMode::Screen && !std::mem::replace(&mut self.screen_moved, true) {
            let to = if self.allowed & crate::grant::TERMINAL != 0 { super::workspace::PaneMode::Terminal } else { super::workspace::PaneMode::Files };
            self.set_mode(to)?;
        }
        {
            // System keys go to the remote host while its screen is the active pane of the window
            // in front, as with RustDesk's focused window; on Linux, as there, while the pointer is
            // over the picture too, so the desktop's own come back as it leaves. The options menu
            // turns this off.
            let shown = self.last_shown;
            let over = cfg!(windows) || shown.zip(ctx.pointer_hover_pos()).is_some_and(|(r, p)| r.contains(p));
            let want = self.grab_keys && !self.view_only && !self.mirror && ctx.input(|i| i.focused) && shown.is_some() && over;
            self.grab_wanted = want && self.active && self.mode() == super::workspace::PaneMode::Screen;
        }
        // Alt, Ctrl or Shift pressed alone make no key event: they reach the host as they change
        // (Alt+Tab is Alt from here, then Tab from the hook), and are let go there likewise.
        let mods = ctx.input(|i| i.modifiers);
        let here = !self.view_only
            && !self.mirror
            && self.active
            && self.mode() == super::workspace::PaneMode::Screen
            && ctx.input(|i| i.focused)
            && !self.keys_elsewhere(&ctx)
            && !ctx.any_popup_open();
        let changed = (mods.alt, mods.ctrl, mods.shift) != (self.mods.alt, self.mods.ctrl, self.mods.shift);
        let synced = if here && changed { self.sync_mods(mods) } else { Ok(()) };
        // Kept with the other keys held there, so they are let go however the pane loses them.
        let result = synced
            .and_then(|_| grabbed.into_iter().try_for_each(|(keysym, down)| self.key(keysym, down)))
            .and_then(|_| self.frame(ui));
        if result.is_err() {
            self.sess.close();
            self.grab_wanted = false;
        }
        result
    }

    /// One notice for the files that arrived whole, once their transfers have settled.
    fn tell_settled(&mut self) {
        if self.transfers.uploads.is_empty() && self.transfers.sent.due() {
            let s = std::mem::take(&mut self.transfers.sent);
            let text = if s.count == 1 {
                t!("{} saved on the SSH host in {}", s.name, s.folder)
            } else {
                t!("{} files saved on the SSH host in {}", s.count, s.folder)
            };
            self.notify(&text);
        }
        if self.transfers.downloads.is_empty() && self.transfers.got.due() {
            let s = std::mem::take(&mut self.transfers.got);
            let text = if s.count == 1 {
                t!("Downloaded {} to {}", s.name, s.folder)
            } else {
                t!("{} files downloaded to {}", s.count, s.folder)
            };
            self.notify(&text);
        }
    }

    /// The host's name, the first part of the label ("host  1920x1080  backend").
    fn host(&self) -> &str {
        self.label.split("  ").next().unwrap_or(&self.label)
    }

    pub(super) fn send(&mut self, m: ToAgent) -> Result<(), String> {
        match &m {
            ToAgent::Fetch { tag, path } | ToAgent::FetchFrom { tag, path, .. } => {
                self.transfers.asked.insert(*tag, path.clone());
            }
            ToAgent::Snapshot => self.transfers.snaps_asked += 1,
            ToAgent::Button { button, pressed } if *button < 16 => {
                let bit = 1 << button;
                self.buttons = if *pressed { self.buttons | bit } else { self.buttons & !bit };
            }
            _ => {}
        }
        self.sess.send(m).map_err(|e| t!("connection lost: {}", e))
    }

    /// The host's screen `i` here from now on (kept for the next connection too).
    pub(in crate::gui) fn show_monitor(&mut self, i: usize) -> Result<(), String> {
        self.screens.chosen = Some(i as u8);
        self.screen_changed = Some(std::time::Instant::now());
        self.send(ToAgent::SelectMonitor(i as u8))
    }

    /// The monitor there of the window that came in front at `at` (the host's desktop), when it
    /// is another than the one shown and the picture follows.
    fn focus_followed(&mut self, at: (i32, i32)) -> Option<usize> {
        let first = !std::mem::replace(&mut self.focus_heard, true);
        if first || !self.follow_screens || self.screens.spread_asked || self.screens.beside_asked || self.screen_changed.is_some_and(|t| t.elapsed().as_secs_f32() < 1.5) {
            return None;
        }
        let inside = |m: &crate::proto::MonitorInfo| m.at.is_some_and(|(mx, my)| at.0 >= mx && at.1 >= my && at.0 < mx + m.w as i32 && at.1 < my + m.h as i32);
        if self.screens.list.get(self.screens.current).is_some_and(inside) {
            return None;
        }
        self.screens.list.iter().position(|m| !m.camera() && inside(m))
    }

    /// The monitor there that the pointer moved onto, when it moved there by itself (the viewer
    /// moves it only on the one shown) onto another than the one shown.
    fn screen_followed(&mut self, at: Option<(i16, i16)>) -> Option<usize> {
        let (x, y) = at?;
        let here = self.screens.list.get(self.screens.current)?;
        let (ox, oy) = here.at?;
        let desk = (ox + x as i32, oy + y as i32);
        let was = self.pointer_desk.replace((desk, self.screens.current));
        let moved = was.is_some_and(|(p, m)| m == self.screens.current && p != desk);
        if !self.follow_screens || self.screens.spread_asked || self.screens.beside_asked || !moved || self.screen_changed.is_some_and(|t| t.elapsed().as_secs_f32() < 1.5) {
            return None;
        }
        let inside = |m: &crate::proto::MonitorInfo| m.at.is_some_and(|(mx, my)| desk.0 >= mx && desk.1 >= my && desk.0 < mx + m.w as i32 && desk.1 < my + m.h as i32);
        if inside(here) {
            return None;
        }
        self.screens.list.iter().position(|m| !m.camera() && inside(m))
    }

    pub(super) fn notify(&mut self, text: &str) {
        // A notice is a line or two: a host's longer words are cut, never laid out whole each frame.
        self.toasts.push(&crate::sys::cut(text, 600));
    }

    /// One UI pass: network, input, picture and toolbar. An error ends the session.
    pub(super) fn frame(&mut self, ui: &mut egui::Ui) -> Result<(), String> {
        let ctx = ui.ctx().clone();
        // Shown again: the picture comes back, whole.
        if std::mem::take(&mut self.pause.hidden) && !self.pause.on {
            self.send(ToAgent::Pause(false))?;
            self.send(ToAgent::Refresh)?;
        }
        self.pump(&ctx)?;
        // What is copied here goes to the host being worked in, as the pane becomes active if
        // it was copied meanwhile; the others do not get it.
        if self.share_clipboard
            && self.active
            && let Some(crate::clip::Copied::Text(text)) = self.clip.poll()
        {
            self.send(ToAgent::Clipboard(text))?;
        }
        // The picture as it is now goes into the recording, at most fifteen times a second; one
        // that changed just after a frame was kept goes in a moment later.
        if let Some(r) = self.recording.as_mut() {
            if r.due() {
                r.frame(&self.fb.rgb, self.fb.w, self.fb.h);
            } else if r.dirty {
                ctx.request_repaint_after(std::time::Duration::from_millis(70));
            }
            ctx.request_repaint_after(std::time::Duration::from_secs(1));
        }
        // This side's voice, as it comes.
        let voice: Vec<Vec<u8>> = self.call.mic.as_ref().map(|m| m.packets.try_iter().collect()).unwrap_or_default();
        for p in voice {
            self.send(ToAgent::Voice(p))?;
        }
        self.ctl.tick(&mut self.sess).map_err(|e| e.to_string())?;
        if self.files_only {
            self.feed_uploads()?;
            return self.files_view(ui);
        }
        self.feed_uploads()?;
        self.term_drop_progress();
        let screen = ui.available_rect_before_wrap();
        let area = screen;
        let ppp = ctx.pixels_per_point();
        // Around the picture (scaled down, or of another shape), the background layers show, as
        // behind the terminals; black when there are none. They move only where a tenth of the
        // pane or more shows them: hidden, moving layers had the window drawn up to 40 times a
        // second under a still screen (each of their frames made on the CPU). Under the picture
        // (where it was last frame) nothing is painted.
        super::look::backdrop_around(ui, area, self.last_shown, Color32::BLACK, self.backdrop_shows);
        let inline = self.term.inline && self.term.window.is_some();
        // Side panels, as in an editor: the chat on the right, the terminal along the bottom; the
        // picture takes what is left, so both can be used while watching.
        let (rest, chat_area) = self.chat_split(ui, area);
        let split = !inline && !self.term.detached && self.term.split && self.term.window.is_some();
        let (pic_area, term_area) = if split { self.term_split_at(ui, rest) } else { (rest, None) };
        // The keyboard goes to whichever of the picture and the terminal was clicked last.
        if let Some(p) = ctx.input(|i| i.pointer.any_pressed().then(|| i.pointer.interact_pos()).flatten()) {
            if term_area.is_some_and(|r| r.contains(p)) {
                self.term.focus = true;
            } else if split && pic_area.contains(p) {
                self.term.focus = false;
            }
        }
        let shown = if inline {
            // The terminal fills the area beside the chat; the remote screen waits behind it.
            self.inline_terminal(ui, rest)?;
            None
        } else {
            if self.web && self.density != Some((ppp * 100.0).round() as u16) {
                let d = (ppp * 100.0).round() as u16;
                self.density = Some(d);
                let _ = self.send(ToAgent::Density(d));
            }
            if self.screenless {
                // No picture will come: what there is instead, said where it would be.
                let text = t!("That computer's screen cannot be shown here.\nIts terminal and files work: pick them above.");
                ui.painter().text(pic_area.center(), egui::Align2::CENTER_CENTER, text, egui::FontId::proportional(15.0), ui.visuals().weak_text_color());
                None
            } else {
                self.resize(pic_area.size() * ppp)?;
                self.edge_pan(&ctx, pic_area);
                self.picture(ui, pic_area, ppp)
            }
        };
        if let Some(r) = term_area {
            self.terminal_panel(ui, r)?;
            // Where the keys go, outlined.
            let focused = if self.term.focus { r } else { pic_area };
            ui.painter().rect_stroke(focused.shrink(0.5), CornerRadius::ZERO, egui::Stroke::new(1.0, ACCENT), egui::StrokeKind::Inside);
        }
        // Files dropped on the picture are uploaded; those dropped on the terminal were its own.
        self.take_drops(&ctx)?;
        self.last_shown = shown;
        let covered = shown.filter(|r| r.intersects(pic_area)).map_or(0.0, |r| r.intersect(pic_area).area());
        let shows = pic_area.area() - covered >= pic_area.area() * 0.1;
        // Come into sight: moving from the next frame, not the next one a still screen has.
        if shows && !self.backdrop_shows {
            ctx.request_repaint();
        }
        self.backdrop_shows = shows;
        let chat_rect = match chat_area {
            Some(r) => self.chat_panel(ui, r)?,
            None => None,
        };
        let chat_rect = chat_rect.or(term_area);
        self.upload_overlay(&ctx, screen);
        self.tell_settled();
        self.print_results();
        self.toasts.draw(&ctx, screen, &[], None);
        self.term_window(&ctx)?;
        self.share_picker(&ctx)?;
        self.print_prompt(&ctx)?;
        if self.picking.at.is_some_and(|t| Instant::now() >= t) {
            self.picking.at = None;
            self.send(ToAgent::Share(Share::ActiveWindow))?;
        }
        if self.picking.by_click {
            // A hint over the picture while the next click chooses the window.
            let text = format!("{}  {}   ·   {}", ic::CURSOR_CLICK, t!("Click the window to share"), t!("Esc cancels"));
            let painter =
                ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("click-pick")));
            let galley = painter.layout_no_wrap(text, FontId::proportional(15.0), Color32::WHITE);
            let r = Rect::from_center_size(
                Pos2::new(screen.center().x, screen.top() + 80.0),
                galley.size() + Vec2::new(32.0, 18.0),
            );
            painter.rect_filled(r, CornerRadius::same(crate::gui::theme::R_MD), ACCENT);
            painter.galley(r.min + Vec2::new(16.0, 9.0), galley, Color32::WHITE);
            ctx.set_cursor_icon(egui::CursorIcon::Crosshair);
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        let ui_rects: Vec<Rect> = chat_rect.into_iter().collect();
        // The user's own keys for this screen's actions, before the host sees them (in view only
        // too: one of them turns it off).
        if self.active && !inline {
            for a in self.take_shortcuts(&ctx) {
                self.shortcut(a)?;
            }
        }
        let keys = !(self.view_only || self.mirror || inline || !self.active);
        let term_keys = split && self.term.focus;
        self.hold_keys(ui, pic_area, keys && !term_keys && shown.is_some());
        if !keys {
            self.release_all()?;
        } else {
            self.input(&ctx, shown, &ui_rects)?;
        }
        self.hold_pointer(&ctx, shown.filter(|_| keys && !term_keys))?;
        // Full screen on or off (F11 is the host's here).
        // Ctrl+Alt+Shift and a digit: the host's screen of that number (cameras left out).
        if self.active
            && let Some(n) = ctx.input(|i| {
                i.events.iter().find_map(|e| match e {
                    Event::Key { key, physical_key, pressed: true, modifiers, .. } => screen_key(physical_key.unwrap_or(*key), *modifiers),
                    _ => None,
                })
            })
            && let Some(i) = self.screens.list.iter().enumerate().filter(|(_, m)| !m.camera()).map(|(i, _)| i).nth(n)
            && i != self.screens.current
        {
            self.show_monitor(i)?;
        }
        if self.active && ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL | egui::Modifiers::ALT, Key::Enter)) {
            self.full_toggle = true;
        }
        // Network messages wake the window themselves; this keeps statistics and pings going, and
        // what waits for a moment (the notice of files that arrived, a new size for the capture).
        let soon = [self.transfers.sent.due_in(), self.transfers.got.due_in(), self.view_changed.map(|t| Duration::from_millis(260).saturating_sub(t.elapsed()))];
        ctx.request_repaint_after(soon.into_iter().flatten().fold(self.ctl.next_tick(), Duration::min));
        Ok(())
    }

    /// When the connection next has statistics to keep or a ping to send.
    pub(super) fn next_tick(&self) -> Duration {
        self.ctl.next_tick()
    }

    /// The connection kept going while its pane is not drawn: pictures, files and shells read,
    /// transfers fed, the link watched; keys held at the host let go.
    pub(super) fn background(&mut self, ctx: &egui::Context) -> Result<(), String> {
        // Nobody sees the picture: it stops, costing the link and the host nothing meanwhile.
        if !self.pause.on && !self.pause.hidden {
            self.pause.hidden = true;
            self.send(ToAgent::Pause(true))?;
        }
        self.pump(ctx)?;
        self.ctl.tick(&mut self.sess).map_err(|e| e.to_string())?;
        self.feed_uploads()?;
        if !self.held.is_empty() || self.mods != Modifiers::NONE || self.buttons != 0 {
            self.release_all()?;
        }
        Ok(())
    }

    /// That computer's clipboard changed: the picture on this one now is older than it.
    fn copied_there(&mut self) {
        // One look at a time, however many times the host says it copied.
        if self.marking.swap(true, std::sync::atomic::Ordering::AcqRel) {
            return;
        }
        let (stale, marking) = (self.stale_picture.clone(), self.marking.clone());
        std::thread::spawn(move || {
            let m = crate::clip::image_mark();
            *stale.lock().unwrap_or_else(|e| e.into_inner()) = m;
            marking.store(false, std::sync::atomic::Ordering::Release);
        });
    }

    pub(super) fn pump(&mut self, ctx: &egui::Context) -> Result<(), String> {
        let start = Instant::now();
        // A picture from there, on this clipboard now (or not).
        if let Some(rx) = &self.image_in {
            match rx.try_recv() {
                Ok(ok) => {
                    self.image_in = None;
                    self.copied_there();
                    self.notify(if ok { t!("A picture copied there is on this computer's clipboard") } else { t!("A picture copied there could not be put on this computer's clipboard") });
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.image_in = None,
                Err(std::sync::mpsc::TryRecvError::Empty) => ctx.request_repaint_after(std::time::Duration::from_millis(100)),
            }
        }
        loop {
            // A flood of messages waits for the next frame rather than keep this one from drawing.
            if start.elapsed() > PUMP_BUDGET {
                ctx.request_repaint();
                return Ok(());
            }
            let ev = self.rx.try_recv();
            // An agent that does not say first that it goes on with transfers cannot: those
            // carried from the connection before end here.
            if matches!(&ev, Ok(Ev::Net(m)) if !matches!(m, ToClient::Can(_))) {
                self.carried_end();
            }
            match ev {
                Ok(Ev::Net(ToClient::Can(bits))) => {
                    self.screens.adds = bits & crate::proto::CAN_SCREENS != 0;
                    self.can_h265 = bits & crate::proto::CAN_H265 != 0;
                    self.screens.need_helper = bits & crate::proto::CAN_SCREENS_WITH_HELPER != 0;
                    // What the host prints comes here (each job asked about first).
                    if bits & crate::proto::CAN_PRINT != 0 {
                        self.send(ToAgent::Prints(true))?;
                    }
                    self.can(bits)?
                }
                Ok(Ev::Net(ToClient::PrintJob { id, size, name, path })) => {
                    self.print_job(id, size, crate::sys::cut(&name, 200), path);
                    ctx.request_repaint();
                }
                Ok(Ev::Net(ToClient::Trusted(token))) => self.trusted(token),
                Ok(Ev::Net(ToClient::Unelevated)) => self.unelevated = true,
                Ok(Ev::Net(ToClient::FileFrom { id, from })) => self.file_from(id, from)?,
                Ok(Ev::Net(ToClient::FetchStart { id, tag, name, .. } | ToClient::FetchAt { id, tag, name, .. }))
                    if !self.transfers.asked.get(&tag).is_some_and(|path| crate::files::within_request(path, &name)) =>
                {
                    self.send(ToAgent::FetchCancel { id, tag })?
                }
                Ok(Ev::Net(ToClient::FetchAt { id, size, tag, from, name })) => self.fetch_at(id, size, tag, from, name)?,
                Ok(Ev::Net(ToClient::Frame(f))) => {
                    let resized = self.fb.apply(&f).map_err(|e| e.to_string())?;
                    if let Some(r) = self.recording.as_mut() {
                        r.dirty = true;
                    }
                    self.upload(ctx, resized, &f);
                    self.ctl.frame_done(f.covered() * 2 >= self.fb.w * self.fb.h);
                    self.send(ToAgent::Ack(f.id))?;
                    if std::mem::take(&mut self.fb.need_key) {
                        self.send(ToAgent::Refresh)?;
                    }
                }
                Ok(Ev::Net(ToClient::Pong(t))) => self.ctl.pong(t),
                // A pointer of no size or bigger than any is left out (the graphics refuse it).
                Ok(Ev::Net(ToClient::PointerShape { w, h, .. })) if !(1..=1024).contains(&w) || !(1..=1024).contains(&h) => {}
                Ok(Ev::Net(ToClient::PointerShape { w, h, hot_x, hot_y, rgba })) => {
                    let img = ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
                    let size = Vec2::new(w as f32, h as f32);
                    let hot = Vec2::new(hot_x as f32, hot_y as f32);
                    match self.pointer_tex.as_mut() {
                        Some((t, s, o)) => {
                            t.set(img, TextureOptions::LINEAR);
                            (*s, *o) = (size, hot);
                        }
                        None => self.pointer_tex = Some((ctx.load_texture("remote-pointer", img, TextureOptions::LINEAR), size, hot)),
                    }
                    ctx.request_repaint();
                }
                Ok(Ev::Net(ToClient::Pointers(mut list))) => {
                    // Names as the agent cuts them, from a host that may not.
                    list.truncate(64);
                    for p in &mut list {
                        p.1 = crate::sys::cut(&p.1, 40);
                    }
                    self.others = list;
                    ctx.request_repaint();
                }
                Ok(Ev::Net(ToClient::Relays(list))) => {
                    if let Some((id, relay)) = &self.by_id {
                        crate::computers::note_relays(id, relay, &list);
                    }
                }
                Ok(Ev::Net(ToClient::FocusAt { x, y })) => {
                    if let Some(i) = self.focus_followed((x, y)) {
                        self.show_monitor(i)?;
                    }
                }
                Ok(Ev::Net(ToClient::PointerAt(at))) => {
                    self.host_pointer = at;
                    if let Some(i) = self.screen_followed(at) {
                        self.show_monitor(i)?;
                    }
                    ctx.request_repaint();
                }
                Ok(Ev::Net(ToClient::Voice(p))) => {
                    if let Some(pl) = self.call.player.as_mut() {
                        pl.push(&p);
                    }
                }
                Ok(Ev::Net(ToClient::CallState(state))) => self.call_now(state),
                Ok(Ev::Net(ToClient::Audio(p))) => {
                    if let Some(pl) = self.sound.as_mut() {
                        pl.push(&p);
                    }
                }
                Ok(Ev::Net(ToClient::AgentInfo { build, elevated, service })) => {
                    let rights = if elevated { t!("elevated") } else { t!("standard") };
                    let status = match service.as_str() {
                        "running" => t!("running"),
                        "stopped" => t!("stopped"),
                        "missing" => t!("not installed"),
                        "pending" => t!("changing state"),
                        _ => t!("unknown"),
                    };
                    self.agent_info = format!("\n{}", t!("Input agent {} ({}) | Windows service at connection: {}", build, rights, status));
                    if !self.view_only() && (!elevated || matches!(service.as_str(), "missing" | "stopped")) {
                        self.notify(t!("Some Windows applications may ignore input. Check the host service and agent rights in connection details."));
                    }
                }
                Ok(Ev::Net(ToClient::Notice(t))) => self.notify(&crate::lang::tr_msg(&t)),
                Ok(Ev::Net(ToClient::Allowed(bits))) => self.allowed = bits,
                Ok(Ev::Net(ToClient::HostState { can, on })) => self.host = Some((can, on)),
                Ok(Ev::Net(ToClient::ClipFiles(list))) => {
                    self.copied_there();
                    if self.share_clipboard && self.active {
                        self.files_copied_there(list)?;
                    }
                }
                Ok(Ev::Net(ToClient::FetchDone { tag })) => {
                    // Over: what was kept for it goes (a host could send many).
                    self.transfers.asked.remove(&tag);
                    self.transfers.clip_budget.remove(&tag);
                    self.transfers.fetch_dirs.remove(&tag);
                    self.transfers.resume.done(tag);
                    if self.print_fetched(tag)? {
                        continue;
                    }
                    if let Some((left, paths)) = self.transfers.clip_in.as_mut() {
                        left.retain(|t| *t != tag);
                        if left.is_empty() {
                            let paths = std::mem::take(paths);
                            self.transfers.clip_in = None;
                            let n = paths.len();
                            match crate::clip::put_files_here(&paths) {
                                Ok(()) if n == 1 => self.notify(&t!("{} item copied there now on the clipboard here: paste them in a folder", n)),
                                Ok(()) => self.notify(&t!("{} items copied there now on the clipboard here: paste them in a folder", n)),
                                Err(e) => self.notify(&t!("The files copied there could not go on the clipboard here: {}", crate::lang::tr_msg(&e))),
                            }
                        }
                    }
                }
                Ok(Ev::Net(ToClient::Snapshot(png))) if self.transfers.snaps_asked > 0 => {
                    self.transfers.snaps_asked -= 1;
                    self.notify(&crate::lang::tr_msg(&crate::session::save_snapshot(&png)));
                }
                Ok(Ev::Net(ToClient::Snapshot(_))) => {}
                Ok(Ev::Net(ToClient::Chat(t))) => {
                    // A person types a few a second at most: past that (a host's flood) they are
                    // let go unshown and unkept.
                    if self.chat.flood.0.elapsed() >= std::time::Duration::from_secs(1) {
                        self.chat.flood = (std::time::Instant::now(), 0);
                    }
                    self.chat.flood.1 += 1;
                    if self.chat.flood.1 > 30 {
                        continue;
                    }
                    // A message is cut where a chat stops being one.
                    let t = crate::chat::trimmed(&t);
                    crate::chat::append_history(self.host(), true, &t);
                    let lines = match self.chat.open.as_mut() {
                        Some((lines, _)) => lines,
                        None => {
                            self.notify(&t!("Message: {}", t));
                            self.chat.unread += 1;
                            &mut self.chat.lines
                        }
                    };
                    lines.push((true, t, crate::chat::now()));
                    // As many as the history keeps, the earliest going first.
                    let over = lines.len().saturating_sub(crate::chat::HISTORY_KEEP);
                    lines.drain(..over);
                    self.chat.earlier = self.chat.earlier.saturating_sub(over);
                }
                Ok(Ev::Net(ToClient::Monitors { list, current })) => {
                    let screens = |l: &[crate::proto::MonitorInfo]| l.iter().filter(|m| !m.camera()).count();
                    self.screens.heard |= screens(&self.screens.list) < 2 && screens(&list) > 1;
                    (self.screens.list, self.screens.current) = (list, current as usize)
                }
                Ok(Ev::Net(ToClient::Modes { list, current, own })) => {
                    self.screens.modes = (list, current, own);
                    self.screens.modes_heard = true;
                }
                Ok(Ev::Net(ToClient::Hello { w, h, backend })) => {
                    if backend != self.sess.backend && swap_by_default(&backend) != self.swap_cmd {
                        self.release_all()?;
                        self.swap_cmd = !self.swap_cmd;
                    }
                    // Another monitor: new size, and the capture must be fitted again.
                    self.sess.hello(w, h, backend.clone());
                    let host = self.label.split("  ").next().unwrap_or("").to_string();
                    self.label = format!("{host}  {w}x{h}  {backend}");
                    self.view = (0, 0);
                }
                // Only the host being worked in writes the clipboard here: one in another pane or
                // tab cannot replace what was just copied.
                Ok(Ev::Net(ToClient::Clipboard(t))) => {
                    if self.share_clipboard && self.active {
                        self.clip.set_soon(t);
                    }
                    self.copied_there();
                }
                // A picture copied there (a screenshot): on this clipboard, to paste here; one too
                // large to come over comes empty.
                Ok(Ev::Net(ToClient::ClipImage(png))) => {
                    if png.is_empty() || !(self.share_clipboard && self.active) {
                        self.copied_there();
                    } else {
                        self.image_in = Some(self.clip.set_image_later(png));
                    }
                }
                Ok(Ev::Net(ToClient::FileProgress { id, received })) => {
                    if let Some(u) = self.transfers.uploads.iter_mut().find(|u| u.id == id) {
                        u.acked = received;
                    }
                }
                Ok(Ev::Net(ToClient::DirList { path, entries, error })) => {
                    if let Some(f) = self.files.as_mut() {
                        f.remote.set_list(path, entries, crate::sys::cut(&error, 600));
                    }
                }
                Ok(Ev::Net(ToClient::WindowList { list, error })) => {
                    if let Some(p) = self.picking.chooser.as_mut() {
                        p.0 = Some(if error.is_empty() { Ok(list) } else { Err(error) });
                    }
                }
                Ok(Ev::Net(ToClient::Launched { text, .. })) => self.notify(&crate::lang::tr_msg(&text)),
                // The chooser shows what happened; a helper in place may list the windows already.
                Ok(Ev::Net(ToClient::HelperInstalled { ok, text })) => {
                    if let Some(p) = self.picking.chooser.as_mut() {
                        p.0 = Some(Err(text.clone()));
                    }
                    self.notify(&crate::lang::tr_msg(&text));
                    if ok {
                        let _ = self.send(ToAgent::ListWindows);
                    }
                }
                Ok(Ev::Net(ToClient::Sharing { kind, text })) => {
                    if kind != self.picking.sharing.0 || text != self.picking.sharing.1 {
                        self.notify(&t!("Now sharing {}", crate::lang::tr_msg(&text)));
                    }
                    self.picking.sharing = (kind, text);
                }
                Ok(Ev::Net(ToClient::TermOutput { id, data })) => {
                    if let Some(t) = self.term.window.as_mut() {
                        t.output(id, &data);
                    }
                }
                Ok(Ev::Net(ToClient::TermExit { id, text })) => match self.term.window.as_mut() {
                    Some(t) => t.exited(id, text),
                    None => self.notify(&t!("Terminal: {}", crate::lang::tr_msg(&text))),
                },
                Ok(Ev::Net(ToClient::OpDone { ok, text })) => {
                    let text = crate::sys::cut(&text, 600);
                    match self.files.as_mut() {
                        Some(f) => {
                            let cmd = f.op_done(ok, &text);
                            self.file_cmd(cmd)?;
                        }
                        None => self.notify(&crate::lang::tr_msg(&text)),
                    }
                }
                Ok(Ev::Net(ToClient::FetchStart { id, size, tag, name })) => self.fetch_started(id, size, tag, name)?,
                Ok(Ev::Net(ToClient::FetchData { id, data })) => {
                    let note = self.sess.fetch_data(&mut self.transfers.inbox, id, &data).map_err(|e| t!("connection lost: {}", e))?;
                    if let Some(crate::files::Note::Done { text, .. }) = note {
                        let name = self.transfers.downloads.iter().find(|d| d.0 == id).map(|d| d.1.clone()).unwrap_or_default();
                        self.transfers.downloads.retain(|d| d.0 != id);
                        self.notify(&t!("{} failed: {}", name, crate::lang::tr_msg(&text)));
                    }
                }
                Ok(Ev::Net(ToClient::FetchEnd { id, ok, text })) => {
                    if id != 0 && !self.transfers.downloads.iter().any(|d| d.0 == id) {
                        // Already cancelled or failed here; one that could not even be opened
                        // there says why.
                        if !ok && text != "cancelled" {
                            self.notify(&t!("Download failed: {}", crate::lang::tr_msg(&text)));
                        }
                        continue;
                    }
                    let name = self.transfers.downloads.iter().find(|d| d.0 == id).map(|d| d.1.clone()).unwrap_or_default();
                    let tag = self.transfers.downloads.iter().find(|d| d.0 == id).map_or(0, |d| d.2);
                    self.transfers.downloads.retain(|d| d.0 != id);
                    self.transfers.resume.came_to(tag, &name, true);
                    // A file for the clipboard or a print job is not one to tell of as downloaded.
                    let for_clipboard = self.transfers.clip_in.as_ref().is_some_and(|(left, _)| left.contains(&tag)) || self.prints.fetching.contains_key(&tag);
                    match self.transfers.inbox.end(id, ok, &text) {
                        Some(crate::files::Note::Done { ok: true, .. }) if for_clipboard => {}
                        Some(crate::files::Note::Done { ok: true, .. }) => {
                            let folder = self.transfers.fetch_dirs.get(&tag).cloned().unwrap_or_else(crate::files::downloads);
                            self.transfers.got.add(name, folder.display().to_string());
                        }
                        Some(crate::files::Note::Done { text, .. }) => self.notify(&t!("{} failed: {}", name, crate::lang::tr_msg(&text))),
                        _ => self.notify(&t!("Download failed: {}", crate::lang::tr_msg(&text))),
                    }
                    // After the file is closed, so the listing shows its full size.
                    if tag != 0 && let Some(f) = self.files.as_mut() {
                        f.refresh_local();
                    }
                }
                Ok(Ev::Net(ToClient::FileDone { id, ok, text })) => {
                    // Part of a terminal's drop: once all of it is there, its paths are typed.
                    if self.term_drop_done(id, ok, &text) {
                        continue;
                    }
                    // Part of a paste: once all of it is there, it goes on the clipboard there and is pasted.
                    if let Some((batch, left, names)) = self.pasting.as_mut()
                        && left.contains(&id)
                    {
                        left.retain(|u| *u != id);
                        self.transfers.uploads.retain(|u| u.id != id);
                        if !ok {
                            self.pasting = None;
                            self.notify(&t!("The paste failed: {}", crate::lang::tr_msg(&text)));
                        } else if left.is_empty() {
                            let (batch, names) = (batch.clone(), std::mem::take(names));
                            self.pasting = None;
                            self.send(ToAgent::PasteFiles { batch, names })?;
                        }
                        continue;
                    }
                    let name = self.transfers.uploads.iter().find(|u| u.id == id).map(|u| u.name.clone()).unwrap_or_default();
                    let cancelled = self.transfers.uploads.iter().any(|u| u.id == id && u.cancelled);
                    let error = self.transfers.uploads.iter().find(|u| u.id == id).and_then(|u| u.error.clone());
                    let dir = self.transfers.uploads.iter().find(|u| u.id == id).and_then(|u| u.dir.clone());
                    self.transfers.uploads.retain(|u| u.id != id);
                    if dir.is_some() && let Some(f) = self.files.as_ref() {
                        let cmd = f.refresh_remote();
                        self.file_cmd(cmd)?;
                    }
                    match (error, cancelled, ok) {
                        (Some(e), ..) => self.notify(&t!("{} failed: {}", name, e)),
                        (None, true, _) => self.notify(&t!("{}: upload cancelled", name)),
                        (None, false, true) => {
                            // The host's own path for one in its Downloads folder.
                            let folder = dir.unwrap_or_else(|| text.rsplit_once(['/', '\\']).map_or(text.clone(), |(d, _)| d.to_string()));
                            self.transfers.sent.add(name, folder);
                        }
                        (None, false, false) if text == crate::files::SKIPPED => self.notify(&t!("{}: skipped, as one of that name is there", name)),
                        (None, false, false) => self.notify(&t!("{} failed: {}", name, crate::lang::tr_msg(&text))),
                    }
                }
                Ok(Ev::Net(ToClient::Error(e)) | Ev::Closed(e)) => {
                    let log = self.sess.log();
                    return Err(if log.is_empty() { e } else { format!("{e}\n{log}") });
                }
                Ok(_) => {}
                Err(mpsc::TryRecvError::Empty) => return Ok(()),
                Err(mpsc::TryRecvError::Disconnected) => return Err(t!("connection closed").into()),
            }
        }
    }

    /// Asks the agent for a capture that fits the window, once resizing has settled.
    pub(super) fn resize(&mut self, px: Vec2) -> Result<(), String> {
        let want = match self.fit {
            // The host's own pixels, made smaller here when the pane is (`Small`); only a page,
            // laid out at the size it is shown at, gets the pane's.
            _ if !self.web => self.sess.desk,
            Fit::Window | Fit::Stretch => (px.x.max(64.0) as u16, px.y.max(64.0) as u16),
            // Below 100% the agent sends fewer pixels; above, the full resolution is enlarged here.
            Fit::Fixed(p) => {
                let k = p.min(100) as f32 / 100.0;
                ((self.sess.desk.0 as f32 * k) as u16, (self.sess.desk.1 as f32 * k) as u16)
            }
        };
        if want != self.view {
            self.view = want;
            self.view_changed = Some(Instant::now());
        }
        if let Some(t) = self.view_changed
            && t.elapsed() > Duration::from_millis(250)
        {
            self.view_changed = None;
            (self.ctl.s.view_w, self.ctl.s.view_h) = self.view;
            let s = self.ctl.s;
            self.send(ToAgent::Settings(s))?;
        }
        Ok(())
    }

    /// The host's pointer over the picture at `rect`: where this mouse is while it moves the
    /// host's (this window's own arrow hidden there), else where the host has it.
    fn draw_pointer(&self, ui: &egui::Ui, painter: &egui::Painter, rect: Rect) {
        let Some((tex, size, hot)) = &self.pointer_tex else { return };
        let ctx = ui.ctx();
        let k = rect.width() / self.sess.desk.0.max(1) as f32;
        let here = ctx.pointer_hover_pos().filter(|&p| {
            rect.contains(p) && self.active && !self.view_only() && ctx.layer_id_at(p).is_none_or(|l| l.order == egui::Order::Background) && !ctx.any_popup_open()
        });
        let at = match (here, self.host_pointer) {
            (Some(p), _) => {
                ctx.set_cursor_icon(egui::CursorIcon::None);
                p
            }
            (None, Some((x, y))) => rect.min + Vec2::new(x as f32, y as f32) * k,
            (None, None) => return,
        };
        let r = Rect::from_min_size(at - *hot * k, *size * k);
        painter.image(tex.id(), r, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
    }

    /// The picture at `w` x `h`, made anew where the host's changed.
    fn small_texture(&mut self, ctx: &egui::Context, w: usize, h: usize) -> Option<egui::TextureId> {
        if self.fb.w == 0 || self.fb.rgb.len() < self.fb.w * self.fb.h * 3 {
            return None;
        }
        let fresh = self.small.as_ref().is_none_or(|s| s.size != (w, h));
        if fresh {
            self.small = Some(Small { shrink: Default::default(), tex: None, size: (w, h) });
        }
        let s = self.small.as_mut()?;
        if fresh || std::mem::take(&mut self.fb_dirty) {
            s.shrink.run(&self.fb.rgb, self.fb.w, self.fb.h, self.fb.w * 3, w, h);
            let out = s.shrink.result();
            match (&mut s.tex, s.shrink.drawn) {
                // Drawn pixel for pixel: taken texel for texel.
                (Some(t), Some((y0, y1))) if !fresh => {
                    t.set_partial([0, y0], ColorImage::from_rgb([w, y1 - y0], &out[y0 * w * 3..y1 * w * 3]), TextureOptions::NEAREST)
                }
                (Some(_), None) if !fresh => {}
                _ => s.tex = Some(ctx.load_texture("remote-small", ColorImage::from_rgb([w, h], out), TextureOptions::NEAREST)),
            }
        }
        s.tex.as_ref().map(|t| t.id())
    }

    /// Draws the remote screen; returns where it is, in points.
    pub(super) fn picture(&mut self, ui: &mut egui::Ui, area: Rect, ppp: f32) -> Option<Rect> {
        self.tex.as_ref()?;
        let size = Vec2::new(self.fb.w as f32, self.fb.h as f32) / ppp;
        let rect = match self.fit {
            Fit::Window if self.fill_full && self.filling => area,
            Fit::Window => {
                let mut k = (area.width() / size.x).min(area.height() / size.y);
                // The agent sends the pane's size: within a pixel of it, the picture is drawn at
                // its own size, pixel for pixel, never blurred by a resampling of a hair.
                if ((k - 1.0) * size.x.max(size.y) * ppp).abs() < 1.0 {
                    k = 1.0;
                }
                let s = size * k;
                Rect::from_min_size(on_pixels(area.center() - s / 2.0, ppp), s)
            }
            Fit::Stretch => area,
            Fit::Fixed(p) => {
                let full = Vec2::new(self.sess.desk.0 as f32, self.sess.desk.1 as f32) * (p as f32 / 100.0) / ppp;
                let over = (full - area.size()).max(Vec2::ZERO);
                // The pointer there, moved by someone or something there (not by this mouse, over
                // the picture), kept in sight.
                let ours = ui.ctx().pointer_hover_pos().is_some_and(|p| area.contains(p));
                if self.follow
                    && !ours
                    && self.host_pointer != self.followed
                    && let Some((x, y)) = self.host_pointer
                {
                    let at = Vec2::new(x as f32, y as f32) * (full.x / self.sess.desk.0.max(1) as f32);
                    const MARGIN: f32 = 48.0;
                    if at.x < self.pan.x + MARGIN || at.x > self.pan.x + area.width() - MARGIN {
                        self.pan.x = at.x - area.width() / 2.0;
                    }
                    if at.y < self.pan.y + MARGIN || at.y > self.pan.y + area.height() - MARGIN {
                        self.pan.y = at.y - area.height() / 2.0;
                    }
                }
                self.followed = self.host_pointer;
                self.pan = self.pan.clamp(Vec2::ZERO, over);
                // Centred along an axis where it fits, panned along one where it does not.
                let min = Pos2::new(
                    if over.x > 0.0 { area.min.x - self.pan.x } else { area.center().x - full.x / 2.0 },
                    if over.y > 0.0 { area.min.y - self.pan.y } else { area.center().y - full.y / 2.0 },
                );
                Rect::from_min_size(on_pixels(min, ppp), full)
            }
        };
        // Smaller than the host's pixels: made smaller here, drawn pixel for pixel.
        let px = (rect.size() * ppp).round();
        let (w, h) = (px.x as usize, px.y as usize);
        let (id, rect) = if w > 0 && h > 0 && w <= self.fb.w && h <= self.fb.h && (w, h) != (self.fb.w, self.fb.h) {
            let id = self.tex.as_ref()?.id();
            (self.small_texture(ui.ctx(), w, h).unwrap_or(id), Rect::from_min_size(on_pixels(rect.min, ppp), px / ppp))
        } else {
            let want = if (w, h) == (self.fb.w, self.fb.h) { TextureOptions::NEAREST } else { TextureOptions::LINEAR };
            if want != self.tex_filter && self.fb.rgb.len() >= self.fb.w * self.fb.h * 3 {
                self.tex_filter = want;
                if let Some(t) = self.tex.as_mut() {
                    t.set(ColorImage::from_rgb([self.fb.w, self.fb.h], &self.fb.rgb[..self.fb.w * self.fb.h * 3]), want);
                }
            }
            (self.tex.as_ref()?.id(), rect)
        };
        let painter = ui.painter().with_clip_rect(area);
        painter.image(id, rect, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
        self.draw_others(&painter, rect);
        self.draw_pointer(ui, &painter, rect);
        // Where the visible part lies, when the picture is larger than the window.
        let bar = Color32::from_white_alpha(70);
        if rect.width() > area.width() + 0.5 {
            let (a, w) = ((area.min.x - rect.min.x) / rect.width(), area.width() / rect.width());
            let x0 = area.min.x + a * area.width();
            painter.rect_filled(
                Rect::from_min_max(Pos2::new(x0, area.max.y - 5.0), Pos2::new(x0 + w * area.width(), area.max.y - 1.0)),
                CornerRadius::same(2),
                bar,
            );
        }
        if rect.height() > area.height() + 0.5 {
            let (a, h) = ((area.min.y - rect.min.y) / rect.height(), area.height() / rect.height());
            let y0 = area.min.y + a * area.height();
            painter.rect_filled(
                Rect::from_min_max(
                    Pos2::new(area.max.x - 5.0, y0),
                    Pos2::new(area.max.x - 1.0, y0 + h * area.height()),
                ),
                CornerRadius::same(2),
                bar,
            );
        }
        Some(rect)
    }

    /// The connection's state in a few lines, for a tooltip: quality, round trip, rate, frames,
    /// host and display settings.
    pub(super) fn details(&self) -> String {
        let state = match self.ctl.rtt {
            r if r < 80.0 => t!("Connection good"),
            r if r < 250.0 => t!("Connection slow"),
            _ => t!("Connection poor"),
        };
        let rate = t!("Round trip {} ms, {} KB/s, {} fps", format!("{:.0}", self.ctl.rtt), format!("{:.0}", self.ctl.kbps), format!("{:.0}", self.ctl.fps_now));
        // (That computer's version, under its name.)
        let there = self.sess.host_version();
        let there = if there.is_empty() { String::new() } else { format!("\n{}", t!("Version {}", there)) };
        format!("{state}\n{rate}\n{}{there}{}\n{}", self.label, self.agent_info, crate::lang::tr_msg(&self.ctl.describe()))
    }

    /// Watching only: keys, clicks and the wheel do not reach the host.
    pub(super) fn view_only(&self) -> bool {
        self.view_only || self.mirror
    }

    /// It shows this computer's own screen (`mirror`): its keys stay this window's.
    pub(super) fn set_mirror(&mut self) {
        self.mirror = true;
    }

    pub(super) fn mirror(&self) -> bool {
        self.mirror
    }

    /// Where the picture was drawn last frame.
    #[cfg(test)]
    pub(super) fn shown_rect(&self) -> Option<Rect> {
        self.last_shown
    }

    /// Pictures received so far.
    #[cfg(test)]
    pub(super) fn frames(&self) -> u32 {
        self.ctl.frames
    }

    #[cfg(test)]
    pub(super) fn set_view_only(&mut self, on: bool) {
        self.view_only = on;
    }

    #[cfg(test)]
    pub(in crate::gui) fn preset_name(&self) -> String {
        self.ctl.preset.clone()
    }

    #[cfg(test)]
    pub(super) fn toast_texts(&self) -> Vec<&str> {
        self.toasts.texts()
    }

    /// The round trip to the host in milliseconds.
    pub(super) fn rtt(&self) -> f32 {
        self.ctl.rtt as f32
    }

    /// Asks the computer at `address` to let this one in without the two-step code from now on.
    pub(super) fn ask_trust(&mut self, address: String) -> Result<(), String> {
        self.trust_for = Some(address);
        self.send(ToAgent::TrustMe { proves: true })
    }

    /// The computer trusts this one: its token is kept for the next connections.
    fn trusted(&mut self, token: String) {
        let Some(address) = self.trust_for.take() else { return };
        match crate::vault::set(&crate::vault::trust_name(&address), &token) {
            Ok(()) => self.notify(&t!("That computer will not ask for the code here for {} days", crate::access::TRUST_DAYS)),
            Err(e) => self.notify(&t!("This computer could not be trusted there: {}", crate::lang::tr_msg(&e))),
        }
    }

    /// Ends the connection.
    pub(super) fn close(&mut self) {
        // Closed with an upload under way: called off there, not kept to go on with.
        for id in self.transfers.uploads.iter().filter(|u| u.file.is_some() && !u.ended).map(|u| u.id).collect::<Vec<_>>() {
            let _ = self.sess.send(ToAgent::FileEnd { id });
        }
        self.sess.close();
    }

    /// Shells opened before the connection, or kept from a lost one, shown in its terminal.
    pub(super) fn adopt_terms(&mut self, mut t: crate::termwin::TermWindow) {
        t.bare = true;
        self.term.window = Some(t);
    }

    /// The shells, kept when the connection is lost.
    pub(super) fn take_terms(&mut self) -> Option<crate::termwin::TermWindow> {
        self.term.window.take()
    }

    /// Whether the screen's own controls (quality, keys, pause...) belong in the toolbar now.
    fn screen_controls(&self) -> bool {
        self.mode() == super::workspace::PaneMode::Screen
    }

    /// What a pane of this connection shows.
    /// Whether it shows a web app's page.
    pub(super) fn is_web(&self) -> bool {
        self.web
    }

    pub(super) fn mode(&self) -> super::workspace::PaneMode {
        use super::workspace::PaneMode;
        if self.files_only {
            PaneMode::Files
        } else if self.term.inline && self.term.window.is_some() {
            PaneMode::Terminal
        } else {
            PaneMode::Screen
        }
    }

    /// Shows the terminal, the screen or the files of this connection, the others put away: the
    /// picture stops (no traffic) unless it is shown, the file manager closes (transfers go on),
    /// the shells keep running.
    pub(super) fn set_mode(&mut self, mode: super::workspace::PaneMode) -> Result<(), String> {
        use super::workspace::PaneMode;
        if mode == self.mode() {
            return Ok(());
        }
        let was_screen = self.mode() == PaneMode::Screen;
        self.release_all()?;
        self.term.inline = false;
        self.files_only = false;
        self.files = None;
        match mode {
            PaneMode::Terminal => {
                let t = self.term.window.get_or_insert_with(|| crate::termwin::TermWindow::new(self.ssh_cmd.clone()));
                t.bare = true;
                self.term.inline = true;
            }
            PaneMode::Files => {
                self.files = Some(crate::filewin::FileWindow::new());
                self.files_only = true;
                self.send(ToAgent::ListDir { path: String::new() })?;
            }
            PaneMode::Screen => {}
        }
        // The picture stops while it is not shown, and stays stopped back on the screen if the
        // user paused it.
        let show = mode == PaneMode::Screen;
        let pause = !show || self.pause.by_user;
        if show != was_screen && pause != self.pause.on {
            self.pause.on = pause;
            self.send(ToAgent::Pause(pause))?;
            if !pause {
                self.send(ToAgent::Refresh)?;
            }
        }
        Ok(())
    }

    /// Presses keys in order and releases them in reverse.
    pub(super) fn combo(&mut self, keys: &[u32]) -> Result<(), String> {
        for &k in keys {
            self.send(ToAgent::KeyState { keysym: k, down: true })?;
        }
        for &k in keys.iter().rev() {
            self.send(ToAgent::KeyState { keysym: k, down: false })?;
        }
        Ok(())
    }

    pub(super) fn menu(&mut self, c: char) -> Result<(), String> {
        match self.ctl.menu(c) {
            Action::Refresh => {
                self.fb = Framebuffer::default();
                self.tex = None;
                self.send(ToAgent::Refresh)
            }
            Action::Settings => {
                let s = self.ctl.s;
                self.send(ToAgent::Settings(s))
            }
            _ => Ok(()),
        }
    }

    /// The shortcuts pressed since the last frame, taken out of the input with their keys' going
    /// up (and their repeats).
    fn take_shortcuts(&mut self, ctx: &egui::Context) -> Vec<crate::gui::shortcuts::Action> {
        let keys = crate::gui::shortcuts::current();
        if !keys.on && self.shortcut_held.is_none() {
            return Vec::new();
        }
        let held = &mut self.shortcut_held;
        let mut out = Vec::new();
        ctx.input_mut(|i| {
            i.events.retain(|e| {
                let Event::Key { key, physical_key, pressed, repeat, modifiers } = e else { return true };
                let k = physical_key.unwrap_or(*key);
                if *held == Some(k) {
                    if !*pressed {
                        *held = None;
                    }
                    return false;
                }
                match keys.find(*modifiers, k) {
                    Some(a) if *pressed => {
                        if !*repeat {
                            out.push(a);
                        }
                        *held = Some(k);
                        false
                    }
                    _ => true,
                }
            })
        });
        out
    }

    /// Does what a shortcut is for.
    pub(super) fn shortcut(&mut self, a: crate::gui::shortcuts::Action) -> Result<(), String> {
        use crate::gui::shortcuts::Action;
        let screens: Vec<usize> = self.screens.list.iter().enumerate().filter(|(_, m)| !m.camera()).map(|(i, _)| i).collect();
        let step = |on: bool| {
            let at = screens.iter().position(|&i| i == self.screens.current)?;
            let n = screens.len();
            screens.get(if on { (at + 1) % n } else { (at + n - 1) % n }).copied()
        };
        match a {
            Action::CtrlAltDel if self.view_only || self.mirror => self.notify(t!("View only: Ctrl+Alt+Del was not sent")),
            Action::CtrlAltDel if self.sess.backend == "mac" => self.notify(t!("A Mac has no Ctrl+Alt+Del (Option+Cmd+Esc force quits)")),
            Action::CtrlAltDel => return self.send(ToAgent::SecureAttention),
            Action::FullScreen => self.full_toggle = true,
            Action::NextScreen | Action::PrevScreen => match step(a == Action::NextScreen) {
                Some(i) if i != self.screens.current => return self.show_monitor(i),
                _ => self.notify(t!("That computer shows one screen")),
            },
            Action::Screenshot => return self.send(ToAgent::Snapshot),
            Action::Record => self.toggle_recording(),
            Action::Chat if crate::modules::on("chat") => self.toggle_chat(),
            Action::Call if crate::modules::on("sound") => return self.toggle_call(),
            Action::Sound if crate::modules::on("sound") => return self.set_sound(self.sound.is_none()),
            Action::Chat | Action::Call | Action::Sound => {}
            Action::ViewOnly if self.mirror => {}
            Action::ViewOnly => {
                self.view_only = !self.view_only;
                self.notify(if self.view_only { t!("View only: keys and clicks stay here") } else { t!("Keys and clicks reach that computer again") });
            }
            Action::Pause => return self.set_paused(!self.pause.on),
            Action::Repaint => return self.menu('r'),
            Action::GameMouse if self.mirror || self.web => {}
            Action::GameMouse => {
                self.games.on = !self.games.on;
                self.games.held = self.games.on;
                self.notify(if self.games.on { t!("The mouse is held for the game: Ctrl+Alt lets it go") } else { t!("The mouse is yours again") });
            }
            Action::Lock => return self.send(ToAgent::Host { act: crate::hostctl::LOCK, on: true }),
        }
        Ok(())
    }

    /// The chat with the person there shown, or put away (its lines kept).
    pub(super) fn toggle_chat(&mut self) {
        match self.chat.open.take() {
            Some((lines, _)) => self.chat.lines = lines,
            None => {
                self.chat.open = Some((std::mem::take(&mut self.chat.lines), String::new()));
                self.chat.unread = 0;
            }
        }
    }

    /// A call to the person there started, called off while it rings, or hung up.
    pub(super) fn toggle_call(&mut self) -> Result<(), String> {
        use crate::chat::{CALL_ENDED, CALL_RINGING, CALL_TALKING};
        if self.call.state == CALL_ENDED || self.call.state > CALL_TALKING {
            self.call.state = CALL_RINGING;
            self.send(ToAgent::Call(true))
        } else {
            self.call_now(CALL_ENDED);
            self.send(ToAgent::Call(false))
        }
    }

    /// That computer's sound played here, or not.
    pub(super) fn set_sound(&mut self, on: bool) -> Result<(), String> {
        if on {
            match crate::audio::Player::new() {
                Ok(p) => self.sound = Some(p),
                Err(e) => {
                    self.notify(&t!("Sound: {}", crate::lang::tr_msg(&e)));
                    return Ok(());
                }
            }
        } else {
            self.sound = None;
        }
        self.send(ToAgent::Audio(on))
    }

    /// The picture paused (to save traffic) or going again.
    pub(super) fn set_paused(&mut self, on: bool) -> Result<(), String> {
        (self.pause.on, self.pause.by_user) = (on, on);
        self.send(ToAgent::Pause(on))
    }

    /// Films in codec `c` (`proto::CODEC_*`) from now on, and in new connections.
    pub(super) fn set_codec(&mut self, c: u8) -> Result<(), String> {
        self.ctl.s.formats = crate::proto::with_codec(self.ctl.s.formats, c);
        crate::hosts::set_setting("codec", &c.to_string());
        let s = self.ctl.s;
        self.send(ToAgent::Settings(s))
    }

    pub(super) fn custom(&mut self, mode: Mode, scale: u8, fps: u8) -> Result<(), String> {
        (self.ctl.s.mode, self.ctl.s.scale, self.ctl.s.fps) = (mode, scale, fps);
        self.ctl.preset = "custom".into();
        self.ctl.auto = None;
        let s = self.ctl.s;
        self.send(ToAgent::Settings(s))
    }

    /// The host's monitors (its cameras apart), and the one shown here.
    pub(super) fn monitors(&self) -> (usize, usize) {
        (self.screens.list.iter().filter(|m| !m.camera()).count(), self.screens.current)
    }

    /// Where the host's screens (its cameras apart) lie beside each other, where it says.
    pub(super) fn screen_places(&self) -> Vec<Option<(i32, i32)>> {
        self.screens.list.iter().filter(|m| !m.camera()).map(|m| m.at).collect()
    }

    /// The host's screens' sizes (its cameras apart).
    pub(super) fn screen_sizes(&self) -> Vec<(u16, u16)> {
        self.screens.list.iter().filter(|m| !m.camera()).map(|m| (m.w, m.h)).collect()
    }

    /// What the user chose here, for another connection to the host that shows its monitor `m`.
    pub(super) fn prefs_on(&self, m: u8) -> Prefs {
        let mut p = self.prefs();
        p.monitor = Some(m);
        p
    }

    /// What the user chose here, to carry into the connection made after this one drops.
    pub(super) fn prefs(&self) -> Prefs {
        let quality = if self.ctl.auto.is_some() {
            Quality::Auto
        } else if let Some(i) = PRESETS.iter().position(|p| p.name == self.ctl.preset) {
            Quality::Preset(i)
        } else {
            Quality::Custom(self.ctl.s.mode, self.ctl.s.scale, self.ctl.s.fps)
        };
        Prefs {
            view_only: self.view_only,
            fit: self.fit,
            fill_full: self.fill_full,
            share_clipboard: self.share_clipboard,
            grab_keys: self.grab_keys,
            sound: self.sound.is_some(),
            quality,
            chat: self.chat.open.is_some(),
            chat_w: self.chat.width,
            term_h: self.term.height,
            monitor: self.screens.chosen,
            paused: self.pause.by_user,
            games: self.games.on,
        }
    }

    /// Takes on what the user chose in the connection before this one. The quality goes out
    /// with the first picture size, as on any start.
    pub(super) fn restore(&mut self, p: Prefs) -> Result<(), String> {
        (self.view_only, self.fit, self.fill_full) = (p.view_only, p.fit, p.fill_full);
        (self.share_clipboard, self.grab_keys) = (p.share_clipboard, p.grab_keys);
        (self.chat.width, self.term.height) = (p.chat_w, p.term_h);
        // On again, held at the next click on the picture.
        self.games.on = p.games;
        match p.quality {
            Quality::Auto => {
                if self.ctl.auto.is_none() {
                    let _ = self.ctl.menu('a');
                }
            }
            Quality::Preset(i) => {
                let _ = self.ctl.menu(char::from(b'0' + i as u8));
            }
            Quality::Custom(mode, scale, fps) => {
                (self.ctl.s.mode, self.ctl.s.scale, self.ctl.s.fps) = (mode, scale, fps);
                (self.ctl.preset, self.ctl.auto) = ("custom".into(), None);
            }
        }
        self.open_panels(false, p.chat);
        if let Some(m) = p.monitor {
            self.screens.chosen = Some(m);
            self.send(ToAgent::SelectMonitor(m))?;
        }
        if p.sound {
            match crate::audio::Player::new() {
                Ok(pl) => {
                    self.sound = Some(pl);
                    self.send(ToAgent::Audio(true))?;
                }
                Err(e) => self.notify(&t!("Sound: {}", crate::lang::tr_msg(&e))),
            }
        }
        self.pause.by_user = p.paused;
        if p.paused && self.mode() == super::workspace::PaneMode::Screen && !self.pause.on {
            self.pause.on = true;
            self.send(ToAgent::Pause(true))?;
        }
        Ok(())
    }

}

/// Every toolbar action of the remote screen, clicked as a user would, against the built-in test
/// desktop: cargo build --release, then
/// SSHREMOTE_EXE=target/release/sshremote.exe cargo test --release -- --ignored --test-threads=1 toolbar_actions
#[cfg(test)]
mod actions;

impl Remote {
    /// Where the call is now, as the computer says: answered (the microphone and speakers here
    /// join), declined or ended (they let go).
    pub(super) fn call_now(&mut self, state: u8) {
        use crate::chat::{CALL_DECLINED, CALL_ENDED, CALL_RINGING, CALL_TALKING};
        let was = self.call.state;
        // Only a call made from here is answered there: a host never opens the microphone here
        // by itself, nor twice.
        if state == CALL_TALKING && was != CALL_RINGING || ![CALL_ENDED, CALL_TALKING, CALL_DECLINED].contains(&state) {
            return;
        }
        self.call.state = state;
        if state == CALL_TALKING {
            match crate::audio::microphone() {
                Ok(m) => self.call.mic = Some(m),
                Err(e) => self.notify(&t!("The microphone here: {}; you can still hear them", crate::lang::tr_msg(&e))),
            }
            match crate::audio::Player::new() {
                Ok(p) => self.call.player = Some(p),
                Err(e) => self.notify(&t!("The speakers here: {}", crate::lang::tr_msg(&e))),
            }
            self.notify(t!("In a call with the person at that computer"));
        } else if state == CALL_DECLINED || state == CALL_ENDED {
            (self.call.mic, self.call.player) = (None, None);
            if state == CALL_DECLINED {
                self.notify(t!("They did not answer the call"));
            } else if was == CALL_TALKING {
                self.notify(t!("The call ended"));
            }
        }
    }
}

impl Remote {
    /// Starts recording the screen to a video file, or stops and says where it went.
    pub(super) fn toggle_recording(&mut self) {
        match self.recording.take() {
            None => {
                self.recording = Some(crate::record::Recording::start(self.host()));
                self.notify(t!("Recording the screen (at most 15 frames a second, only as it changes)"));
            }
            Some(r) => match r.stop() {
                Ok(files) => {
                    let list: Vec<String> = files.iter().map(|p| p.display().to_string()).collect();
                    self.notify(&t!("Recorded: {}", list.join(", ")));
                }
                Err(e) => self.notify(&t!("The recording failed: {}", crate::lang::tr_msg(&e))),
            },
        }
    }
}

/// Whether Ctrl and the command key trade places for a host captured by `backend`: when one side
/// is a Mac and the other is not.
fn swap_by_default(backend: &str) -> bool {
    cfg!(target_os = "macos") != (backend == "mac")
}

/// Which of the host's screens Ctrl+Alt+Shift with a digit asks for (from 0), with Shift as well
/// as Ctrl+Alt, as AltGr (Ctrl+Alt) with a digit types a character on many keyboards.
pub(super) fn screen_key(key: Key, m: Modifiers) -> Option<usize> {
    if !(m.ctrl && m.alt && m.shift) {
        return None;
    }
    [Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5, Key::Num6, Key::Num7, Key::Num8, Key::Num9].iter().position(|&k| k == key)
}
