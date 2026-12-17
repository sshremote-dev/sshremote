//! Wire messages. Client to agent is plain framing; agent to client is the same
//! framing inside one long-lived zstd stream that is flushed after each message.
//!
//! How the two sides keep reading each other's versions:
//! - a message's kind and bytes never change once released (`the_wire_stays_as_released`);
//! - something new is a new kind, or bytes added at the end that an older reader leaves unread
//!   (a sample of its own beside the released one);
//! - a reader passes over a kind it does not know, and says so once (the other side is newer);
//! - so nothing an older side would not know is sent before it says it knows it: the agent's
//!   `ToClient::Can` bits, and the viewer's `ToAgent::Hello` (sent once the agent has `CAN_HELLO`).

use std::io::{self, Read, Write};

use crate::color::Mode;
use crate::scroll::Move;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    pub view_w: u16,
    pub view_h: u16,
    pub scale: u8,
    pub mode: Mode,
    pub fps: u8,
    /// Picture forms the viewer reads beyond the first ones (`FORMAT_*`); an older viewer sends
    /// none, so its agent keeps to those.
    pub formats: u8,
}

/// What `Modes` tells: the resolutions the shown screen can be set to, the one it has, its own.
pub type ScreenModes = (Vec<(u16, u16)>, (u16, u16), (u16, u16));

/// True colour frames whose text and drawings index a palette kept for the session (`color::Palette`).
pub const FORMAT_PALETTE: u8 = 1;
/// The viewer draws the pointer itself, from its shape and place (`ToClient::PointerShape`,
/// `ToClient::PointerAt`), right where its own mouse is: the pictures leave it out, so moving
/// it costs no pictures and shows no delay. Not in `FORMATS`: a terminal cannot draw it apart.
pub const FORMAT_POINTER: u8 = 2;
/// Moves that shift sideways too (`scroll::Move::dx`): text moving along its line as a
/// character is typed into it.
pub const FORMAT_SIDEWAYS: u8 = 4;
/// A palette of more than 256 colours (`color::WIDE`), for text smoothed in many shades.
pub const FORMAT_WIDE: u8 = 8;
/// Video regions in AV1 (`av1`), told from H.264 by their first byte.
pub const FORMAT_AV1: u8 = 16;
/// The codec the viewer would have films in, in two bits of `formats` (`codec_of`): older agents
/// pass them over and choose for themselves, as `CODEC_AUTO` does.
pub const CODEC_SHIFT: u8 = 5;
pub const CODEC_AUTO: u8 = 0;
pub const CODEC_AV1: u8 = 1;
pub const CODEC_H264: u8 = 2;
pub const CODEC_H265: u8 = 3;
/// Video regions in H.265 too, decoded by the viewer's system (`hwdec`), told from the others by
/// their first byte (`hwdec::H265`).
pub const FORMAT_H265: u8 = 128;
/// Every form this program reads in every case.
pub const FORMATS: u8 = FORMAT_PALETTE | FORMAT_SIDEWAYS | FORMAT_WIDE | FORMAT_AV1;

/// The codec chosen in `formats`.
pub fn codec_of(formats: u8) -> u8 {
    (formats >> CODEC_SHIFT) & 3
}

/// `formats` with `codec` chosen.
pub fn with_codec(formats: u8, codec: u8) -> u8 {
    formats & !(3 << CODEC_SHIFT) | (codec & 3) << CODEC_SHIFT
}

/// `ToAgent::TrustMe`'s kind, which remote access looks for in the viewer's stream.
pub const KIND_TRUST_ME: u8 = 54;
/// `ToAgent::AskElevation`'s kind, which remote access looks for in the viewer's stream.
pub const KIND_ASK_ELEVATION: u8 = 61;

/// The agent goes on with a transfer the connection broke off (`ToAgent::FileResume`,
/// `ToAgent::FetchFrom`), told in `ToClient::Can`.
pub const CAN_RESUME: u32 = 1;
/// The agent adds screens to the host for the session and takes them away (`ToAgent::AddScreen`).
pub const CAN_SCREENS: u32 = 2;
/// It would, once its computer has the helper (on Windows the virtual display driver comes with
/// the service): the viewer says so in place of the choice.
pub const CAN_SCREENS_WITH_HELPER: u32 = 4;
/// Its computer has SSH Remote's printer: what is printed to it goes to a viewer that prints
/// (`ToAgent::Prints`), as `ToClient::PrintJob`.
pub const CAN_PRINT: u32 = 8;
/// It encodes films in H.265 on its video hardware, for a viewer that chooses it.
pub const CAN_H265: u32 = 16;
/// It takes `ToAgent::Text`: text put in as written, whatever input method is on there.
pub const CAN_TEXT: u32 = 32;
/// It takes `ToAgent::Tunnel`: a connection that says it only forwards, and ports opened on its
/// computer that lead to the viewer's.
pub const CAN_TUNNELS: u32 = 64;
/// It counts what is written on a forwarded connection (`PortWindow`), so that a side slow to
/// take what comes makes the other wait, not lose the connection.
pub const CAN_WINDOWS: u32 = 128;
/// It carries several forwards on one connection (`ToAgent::TunnelMore`), and takes a viewer
/// that says at the door that it only forwards (no screen is opened for it).
pub const CAN_SHARED: u32 = 256;
/// It takes `ToAgent::Hello` and answers with its version (`ToClient::Version`).
pub const CAN_HELLO: u32 = 512;
/// Viewer capability in Hello, independent of the agent's CAN flags.
pub const VIEWER_AGENT_INFO: u32 = 1;

/// `ToAgent::Tunnel`'s kinds: a port at the viewer that leads to `host`:`port` there, a port
/// `port` there that leads to the viewer's, and a SOCKS proxy at the viewer that goes out there.
pub const TUNNEL_LOCAL: u8 = 0;
pub const TUNNEL_REMOTE: u8 = 1;
pub const TUNNEL_SOCKS: u8 = 2;
/// Added to the kind by a viewer that counts what is written (to an agent with `CAN_WINDOWS`).
pub const TUNNEL_COUNTS: u8 = 0x80;

pub struct Preset {
    pub name: &'static str,
    pub scale: u8,
    pub mode: Mode,
    pub fps: u8,
}

/// Fewer colours cost fewer bytes, never fewer frames or pixels: a black and white picture is the
/// quickest to follow, and a smaller one only blurs.
pub const PRESETS: [Preset; 5] = [
    Preset { name: "glance", scale: 100, mode: Mode::Mono, fps: 30 },
    Preset { name: "lean", scale: 100, mode: Mode::Gray16, fps: 30 },
    Preset { name: "balanced", scale: 100, mode: Mode::Color256, fps: 30 },
    Preset { name: "crisp", scale: 100, mode: Mode::True, fps: 30 },
    Preset { name: "exact", scale: 100, mode: Mode::True, fps: 60 },
];

pub const MOD_SHIFT: u8 = 1;
pub const MOD_CTRL: u8 = 2;
pub const MOD_ALT: u8 = 4;
pub const MOD_SUPER: u8 = 8;
/// X11 keysym of the left Win (Super) key.
pub use crate::xk::SUPER_L;

#[derive(Debug, PartialEq)]
pub enum ToAgent {
    /// The computer ends the session, saying why to the viewer (from the computer's own side of
    /// a session by ID, never sent by a viewer).
    End(String),
    Settings(Settings),
    Ack(u32),
    Key {
        keysym: u32,
        mods: u8,
    },
    Pointer {
        x: u16,
        y: u16,
    },
    /// The pointer moved by this much, as the mouse moved here (games that turn with the mouse
    /// read the movement, not where the pointer is).
    PointerBy {
        dx: i16,
        dy: i16,
    },
    Button {
        button: u8,
        pressed: bool,
    },
    Scroll {
        steps: i8,
    },
    Refresh,
    /// Echoed back as `Pong` behind any queued frames, so its round trip shows queueing delay.
    Ping(u32),
    /// One key going down or up, for viewers that see both (held modifiers, games).
    KeyState {
        keysym: u32,
        down: bool,
    },
    /// Horizontal wheel steps, positive to the right.
    HScroll {
        steps: i8,
    },
    /// Text now on the viewer's clipboard.
    Clipboard(String),
    /// A picture on the viewer's clipboard (a screenshot), as PNG, put on the host's for the
    /// paste that follows.
    ClipImage(Vec<u8>),
    /// The viewer's pixels to a point, in hundredths (200 on a HiDPI screen), for a screen that
    /// lays itself out by it (a web page).
    Density(u16),
    /// Ctrl+Alt+Del, which no viewer can capture locally.
    SecureAttention,
    /// A file upload begins, into `dir` (empty: the remote user's Downloads folder); `name` may
    /// be relative ("folder/file.txt").
    FileStart {
        id: u32,
        size: u64,
        dir: String,
        name: String,
    },
    FileData {
        id: u32,
        data: Vec<u8>,
    },
    FileEnd {
        id: u32,
    },
    /// Lists a remote folder; an empty path is the remote user's home.
    ListDir {
        path: String,
    },
    /// Sends a remote file, or every file under a remote folder, to the viewer; each file is
    /// announced with `FetchStart` carrying `tag`.
    Fetch {
        tag: u32,
        path: String,
    },
    /// Bytes of a download the viewer has written, so the agent can send more.
    FetchAck {
        id: u32,
        received: u64,
    },
    /// Shows another of the remote host's monitors (an index into `Monitors`).
    SelectMonitor(u8),
    /// Starts or stops sending the host's sound.
    Audio(bool),
    /// A chat message for the person at the remote screen.
    Chat(String),
    /// Stops or resumes the picture; while paused, `Refresh` sends exactly one frame.
    Pause(bool),
    /// Asks for the current screen as a full-colour PNG.
    Snapshot,
    /// Changes the remote file system, answered with `OpDone`.
    FileOp {
        op: FileOp,
        path: String,
        arg: String,
    },
    /// Stops a download; the rest of its folder too, if `tag` is not 0.
    FetchCancel {
        id: u32,
        tag: u32,
    },
    /// This viewer goes on with transfers a broken connection cut off: what arrived of an upload
    /// is kept for it, not deleted.
    Resumes,
    /// An upload that a broken connection cut off, to go on with from `from` bytes, if the part
    /// kept there ends with the bytes whose checksum is `tail` (`files::tail_sum`); answered with
    /// `ToClient::FileFrom`, and only then is data sent.
    FileResume {
        id: u32,
        size: u64,
        from: u64,
        tail: [u8; 32],
        dir: String,
        name: String,
    },
    /// This viewer would be let in without the two-step code from now on: the agent answers
    /// with `ToClient::Trusted` when it was given a token to hand out for that, to a viewer that
    /// `proves` it for each exchange and never gives it itself (one before 0.33.38 asks without).
    TrustMe { proves: bool },
    /// The viewer asks the person there for administrator rights for remote access (Windows, run
    /// in the app without them): remote access sees it in the stream and asks; the agent does
    /// nothing with it.
    AskElevation,
    /// The sides switched: the person at the host opens the viewer's computer, at `address`
    /// (`sshremote://ID@RELAY`) with its one-time `password`, in a window of their own.
    SwitchSides {
        address: String,
        password: String,
    },
    /// What a file sent there does when one of its name is there (`files::OnTaken`: 0 kept
    /// beside it, 1 in its place, 2 not sent).
    OnTaken(u8),
    /// The viewer shows its pointer to others watching this computer under this name (empty:
    /// no longer).
    SharePointer(String),
    /// What an agent for a session by ID hands out for `TrustMe`, given by the remote access
    /// service as the first message, before the viewer's (later ones are passed over).
    TrustToken(String),
    /// A download that a broken connection cut off, fetched again: of `path`'s files those before
    /// `name` (in the order they are sent) are left out, and `name` itself, here up to `from`
    /// bytes ending with `tail`, goes on from there (`ToClient::FetchAt`); `from` is `u64::MAX`
    /// when `name` arrived whole. Answered as `Fetch`.
    FetchFrom {
        tag: u32,
        path: String,
        name: String,
        from: u64,
        tail: [u8; 32],
    },
    /// Starts a shell on the remote host in a terminal of this size.
    TermOpen {
        id: u32,
        cols: u16,
        rows: u16,
    },
    /// Keystrokes and pasted text for a shell.
    TermInput {
        id: u32,
        data: Vec<u8>,
    },
    TermResize {
        id: u32,
        cols: u16,
        rows: u16,
    },
    /// Ends a shell.
    TermClose {
        id: u32,
    },
    /// Asks for the windows that can be shared on their own.
    ListWindows,
    /// Shares the screen, a window or a program.
    Share(crate::shared::Share),
    /// Installs what the window list needs on the host (the GNOME Shell helper).
    InstallHelper,
    /// Opens the desktop's own sharing dialog on the remote screen to choose there.
    PickOnRemote,
    /// Asks for the interactive elements of the window in front (accessibility), for AI agents.
    UiState {
        /// Also list plain text (labels, headings), not only what can be operated.
        text: bool,
        max: u16,
    },
    /// Operates an element from the last `UiState`, or brings a window (`target` = window id) forward.
    /// Files uploaded into the clipboard folder of `batch` (`files::CLIPBOARD`), to put on the
    /// clipboard by their names there and paste (Ctrl+V).
    PasteFiles {
        batch: String,
        names: Vec<String>,
    },
    /// A voice call started (true) or hung up; the person at the screen answers it.
    Call(bool),
    /// A piece of the viewer's voice: 20 ms of Opus.
    Voice(Vec<u8>),
    /// A connection to `host`:`port` as the computer sees it, for the viewer's forwarded port.
    PortOpen {
        id: u32,
        host: String,
        port: u16,
    },
    PortData {
        id: u32,
        data: Vec<u8>,
    },
    PortClose {
        id: u32,
    },
    /// The viewer's side of a forwarded connection sends no more; what the other side still
    /// sends is taken until `PortClose` (only to an agent that says `CAN_TUNNELS`).
    PortEof {
        id: u32,
    },
    /// So much more of what the computer sent on a forwarded connection was written out at the
    /// viewer (one that said it counts, `TUNNEL_COUNTS`).
    PortWindow {
        id: u32,
        add: u32,
    },
    /// One more forward on this connection, or one fewer (`add` false): as `Tunnel`, for an
    /// agent with `CAN_SHARED`. A port opened there is answered with `PortListening2`, and its
    /// connections come as `PortAccepted2`.
    TunnelMore {
        add: bool,
        kind: u8,
        host: String,
        port: u16,
    },
    /// The viewer's version and what it can do that older ones cannot, for `CAN_HELLO`.
    Hello {
        can: u32,
        version: String,
    },
    /// This connection only forwards (`TUNNEL_*`): no screen is sent on it, and the person at
    /// the computer is told what it does. `TUNNEL_REMOTE` also opens `port` on the computer
    /// (answered with `ToClient::PortListening`), whose connections come as `PortAccepted`.
    Tunnel {
        kind: u8,
        host: String,
        port: u16,
    },
    /// Something done to the computer itself (`hostctl`): restart, lock, keep its own keyboard
    /// and mouse out, hide its screen, lock it on leaving; `QUERY` asks what can be done.
    Host {
        act: u8,
        on: bool,
    },
    UiAct {
        target: u64,
        act: UiAction,
        text: String,
    },
    /// Asks for the programs installed on the host, answered with `AppList`.
    Apps,
    /// Starts a program on the host and shows it alone: `kind` says how `text` names it
    /// (`apps::APP` an id from `AppList`, `apps::COMMAND` a command line, `apps::OPEN` a file or
    /// an address opened with its program). Answered with `Launched`.
    Launch {
        kind: u8,
        text: String,
    },
    /// Sets the shown screen's resolution to one of `Modes`, or (0x0) back to its own.
    SetMode {
        w: u16,
        h: u16,
    },
    /// Adds a screen of that size to the host (a virtual one, as a dummy plug gives), which goes
    /// when the session ends; the new list follows in `Monitors`.
    AddScreen {
        w: u16,
        h: u16,
    },
    /// Takes away a screen `AddScreen` added, by its name in `Monitors`.
    RemoveScreen(String),
    /// This viewer prints what is printed to the host's SSH Remote printer (or stops).
    Prints(bool),
    /// The viewer has the print job `PrintJob` told of (printed it, saved it or let it go):
    /// the host lets its file go.
    Printed(u32),
    /// Text to put in as it is written (an AI's typing), not as keys an input method there would
    /// make other text of (Korean of Latin letters); a line break presses Enter, a tab Tab.
    Text(String),
}

#[derive(Debug, PartialEq, Clone, Copy)]
pub enum UiAction {
    Click = 1,
    DoubleClick = 2,
    RightClick = 3,
    /// Puts `text` in (after focusing it), replacing what is there.
    SetText = 4,
    /// Types `text` at the element's caret, keeping what is there.
    Type = 5,
    Focus = 6,
    /// Brings the window `target` to the front.
    FocusWindow = 7,
}

/// One element of a window's accessibility tree.
#[derive(Debug, PartialEq, Clone, Default)]
pub struct UiElem {
    pub id: u32,
    pub role: String,
    pub name: String,
    pub value: String,
    /// Centre in captured pixels, or -1 when the desktop does not tell (GNOME on Wayland).
    pub x: i32,
    pub y: i32,
    /// UI_FOCUSED, UI_DISABLED, UI_CHECKED, UI_SELECTED, UI_EXPANDED, UI_EDITABLE.
    pub flags: u8,
}

pub const UI_FOCUSED: u8 = 1;
pub const UI_DISABLED: u8 = 2;
pub const UI_CHECKED: u8 = 4;
pub const UI_SELECTED: u8 = 8;
pub const UI_EXPANDED: u8 = 16;
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub const UI_EDITABLE: u8 = 32;

#[derive(Debug, PartialEq, Clone, Copy)]
pub enum FileOp {
    /// Creates the folder `path`.
    Mkdir = 1,
    /// Renames `path` to `arg`, a new name in the same folder.
    Rename = 2,
    /// Deletes `path`, with everything in it if it is a folder.
    Delete = 3,
}

#[derive(Debug, PartialEq, Clone)]
pub struct MonitorInfo {
    pub name: String,
    pub w: u16,
    pub h: u16,
    pub primary: bool,
    /// Its top left on the host's desktop (None from an agent older than 0.25.38, or a camera).
    pub at: Option<(i32, i32)>,
    /// Added for this session (`ToAgent::AddScreen`), to be taken away again.
    pub added: bool,
}

impl MonitorInfo {
    /// A camera listed after the monitors (`capture::camera`): to look at, not a screen.
    pub fn camera(&self) -> bool {
        self.name.starts_with("Camera: ")
    }
}

#[derive(Debug, PartialEq, Clone)]
pub struct DirEntry {
    pub name: String,
    pub dir: bool,
    pub size: u64,
    /// Last modification, seconds since 1970; 0 when unknown.
    pub mtime: u64,
}

#[derive(Debug, PartialEq)]
pub struct Tile {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
    pub data: Vec<u8>,
}

#[derive(Debug, PartialEq)]
pub struct Frame {
    pub id: u32,
    pub w: u16,
    pub h: u16,
    pub mode: Mode,
    /// Applied before the tiles: areas the client already has, shifted vertically.
    pub moves: Vec<Move>,
    /// With a palette (whether the viewer forgets its own first, and the slots that changed),
    /// every tile's data starts with its form (`color::Palette`).
    pub palette: Option<(bool, crate::color::Slots)>,
    pub tiles: Vec<Tile>,
    /// One access unit for the video region, which no tile covers: H.264, or AV1 for a viewer
    /// that reads it (`FORMAT_AV1`).
    pub video: Option<Tile>,
}

impl Frame {
    /// Uncompressed size for flow control before the output worker serializes the frame.
    pub fn payload_size(&self) -> usize {
        let moves = self.moves.len() * if self.moves.iter().any(|m| m.dx != 0) { 12 } else { 10 };
        let palette = self.palette.as_ref().map_or(0, |(_, entries)| {
            2 + entries.len() * if entries.iter().any(|(n, _)| *n > 255) { 5 } else { 4 }
        });
        15 + moves + palette + self.tiles.iter().chain(&self.video).map(|t| 12 + t.data.len()).sum::<usize>()
    }

    /// Pixels carried by the frame's tiles.
    pub fn covered(&self) -> usize {
        self.tiles.iter().map(|t| t.w as usize * t.h as usize).sum()
    }

    /// Every rectangle whose pixels this frame changes, as (x, y, w, h).
    pub fn damage(&self) -> impl Iterator<Item = (usize, usize, usize, usize)> + '_ {
        let moved = self.moves.iter().map(|m| (m.x, m.y, m.w, m.h));
        let rect = |t: &Tile| (t.x as usize, t.y as usize, t.w as usize, t.h as usize);
        moved.chain(self.tiles.iter().map(rect)).chain(self.video.iter().map(rect))
    }
}

#[derive(Debug, PartialEq)]
pub enum ToClient {
    Hello {
        w: u16,
        h: u16,
        backend: String,
    },
    Frame(Frame),
    Error(String),
    Pong(u32),
    /// The pointer's picture (RGBA, not premultiplied) and the pixel of it that points, in the
    /// host's pixels; sent as it changes, to a viewer that draws the pointer itself.
    PointerShape {
        w: u16,
        h: u16,
        hot_x: u16,
        hot_y: u16,
        rgba: Vec<u8>,
    },
    /// Where the pointer is on the shared area, in the host's pixels; None while it is hidden.
    PointerAt(Option<(i16, i16)>),
    /// Text now on the remote clipboard.
    Clipboard(String),
    /// A picture copied on the remote computer (a screenshot), as PNG.
    ClipImage(Vec<u8>),
    /// Bytes of an upload written so far.
    FileProgress {
        id: u32,
        received: u64,
    },
    /// An upload finished: where it was saved, or why it failed.
    FileDone {
        id: u32,
        ok: bool,
        text: String,
    },
    /// A remote folder: its full path and entries, or why it could not be read.
    DirList {
        path: String,
        entries: Vec<DirEntry>,
        error: String,
    },
    /// A download of the `Fetch` with `tag` begins; `name` is relative ("folder/sub/file.txt" for
    /// a folder).
    FetchStart {
        id: u32,
        size: u64,
        tag: u32,
        name: String,
    },
    FetchData {
        id: u32,
        data: Vec<u8>,
    },
    /// A download finished, or failed with `text`.
    FetchEnd {
        id: u32,
        ok: bool,
        text: String,
    },
    /// Every file of the `Fetch` with `tag` has been sent (or failed). Sent only for tags with
    /// [`crate::files::DONE_TAG`] set, so viewers that do not ask never see it.
    FetchDone {
        tag: u32,
    },
    /// The token by which the computer lets this device in without the two-step code (for
    /// `access::TRUST_DAYS`), answering `ToAgent::TrustMe`.
    Trusted(String),
    /// Remote access there runs without administrator rights (Windows, in the app): windows run
    /// as administrator and Windows' security prompts are out of reach until its person allows
    /// them (`ToAgent::AskElevation`).
    Unelevated,
    /// Another window came in front there, its middle at this place on the host's desktop (the
    /// monitors' coordinates): a viewer that follows it goes to its monitor.
    FocusAt { x: i32, y: i32 },
    /// The relays a computer by ID is reachable at now, the one the viewer came through among
    /// them: a viewer keeps the others to go through when that one does not see it.
    Relays(Vec<String>),
    /// The other viewers' pointers that are shown (`ToAgent::SharePointer`): an id for each, its
    /// name, and where it is on the host's desktop.
    Pointers(Vec<(u32, String, i32, i32)>),
    /// What this agent can do that older ones cannot (`CAN_*` bits), sent right after `Hello`.
    Can(u32),
    /// Something printed on the host to SSH Remote's printer, a PDF of `size` bytes at `path`
    /// there (fetched as any file), named `name`; answered with `ToAgent::Printed`.
    PrintJob {
        id: u32,
        size: u64,
        name: String,
        path: String,
    },
    /// Where a `FileResume` goes on from: what is kept there, or 0 when nothing is (data from the
    /// start, into a new part).
    FileFrom {
        id: u32,
        from: u64,
    },
    /// In place of `FetchStart` for the file a `FetchFrom` named: data follows from `from` (0: the
    /// file is not the one begun, and comes whole).
    FetchAt {
        id: u32,
        size: u64,
        tag: u32,
        from: u64,
        name: String,
    },
    /// The remote host's monitors and which one is shown.
    Monitors {
        list: Vec<MonitorInfo>,
        current: u8,
    },
    /// One 20 ms Opus packet of the host's sound.
    Audio(Vec<u8>),
    /// Something the viewer should show without ending the session.
    Notice(String),
    /// A chat message typed at the remote screen.
    Chat(String),
    /// The screen at the current capture size as a PNG.
    Snapshot(Vec<u8>),
    /// The result of a `FileOp`.
    OpDone {
        ok: bool,
        text: String,
    },
    /// What a shell wrote to its terminal.
    TermOutput {
        id: u32,
        data: Vec<u8>,
    },
    /// A shell ended, or could not start: why.
    TermExit {
        id: u32,
        text: String,
    },
    /// The shareable windows, or why there is no list.
    WindowList {
        list: Vec<crate::shared::WindowInfo>,
        error: String,
    },
    /// What InstallHelper did: whether the helper is in place, and what to tell the user.
    HelperInstalled {
        ok: bool,
        text: String,
    },
    /// What is shared now; `kind` is `Share`'s number on the wire (0: the whole screen).
    Sharing {
        kind: u8,
        text: String,
    },
    /// The programs installed on the host (`Apps`): id, name, a line about it; or why none.
    AppList {
        list: Vec<(String, String, String)>,
        error: String,
    },
    /// What `Launch` did: started (and shown alone once its window came), or why not.
    Launched {
        ok: bool,
        text: String,
    },
    /// The resolutions the shown screen can be set to (largest first), the one it has, and its
    /// own (as it was before a viewer set another); no list where it cannot be set from here.
    Modes {
        list: Vec<(u16, u16)>,
        current: (u16, u16),
        own: (u16, u16),
    },
    /// The window in front: its title, the other windows (id, title), its elements, how many more
    /// there were, and any problem.
    UiTree {
        title: String,
        windows: Vec<(u64, String)>,
        elems: Vec<UiElem>,
        more: u32,
        note: String,
    },
    /// The outcome of a `UiAct`.
    UiDone {
        ok: bool,
        text: String,
    },
    /// What the person at the screen lets this viewer, who came by the computer's ID, do (`grant`).
    Allowed(u8),
    /// What can be done to the computer itself and what is on (`hostctl` bits).
    HostState {
        can: u8,
        on: u8,
    },
    /// Files copied at the host, for the viewer to fetch onto its own clipboard.
    ClipFiles(Vec<ClipFile>),
    /// A piece of the voice at the computer, 20 ms of Opus.
    Voice(Vec<u8>),
    /// Where the call is (`chat::CALL_*`).
    CallState(u8),
    /// Whether the connection for a forwarded port was made, and why not.
    PortOpened {
        id: u32,
        ok: bool,
        text: String,
    },
    PortData {
        id: u32,
        data: Vec<u8>,
    },
    PortClosed {
        id: u32,
    },
    /// The computer's side of a forwarded connection sends no more; what the viewer still sends
    /// is taken until it closes the connection (only to a viewer that sent `ToAgent::Tunnel`).
    PortEof {
        id: u32,
    },
    /// So much more of what the viewer sent on a forwarded connection was written out at the
    /// computer (to a viewer that said it counts).
    PortWindow {
        id: u32,
        add: u32,
    },
    /// Whether `port`, asked for with `ToAgent::TunnelMore`, was opened on the computer.
    PortListening2 {
        port: u16,
        ok: bool,
        text: String,
    },
    /// Someone connected to `port`, opened with `ToAgent::TunnelMore`: as `PortAccepted`.
    PortAccepted2 {
        id: u32,
        port: u16,
    },
    /// The agent's version, answering `ToAgent::Hello`.
    Version(String),
    /// The Windows input process at connection time, when requested in Hello.
    AgentInfo { build: String, elevated: bool, service: String },
    /// Whether the port asked for with `ToAgent::Tunnel` was opened on the computer, and why not.
    PortListening {
        ok: bool,
        text: String,
    },
    /// Someone connected to that port: what they send comes as `PortData` with this `id`, and
    /// what the viewer sends back goes the same way, until either closes it.
    PortAccepted {
        id: u32,
    },
}

/// A file or folder copied at the host: its path there, and its size (a folder's, all of it).
#[derive(Debug, PartialEq, Clone)]
pub struct ClipFile {
    pub path: String,
    pub size: u64,
    pub dir: bool,
}

/// The largest picture a viewer takes: 16384 a side (four 4K screens in a row) and 64 megapixels.
pub const MAX_SIDE: usize = 16384;
pub const MAX_PIXELS: usize = 64 << 20;

fn bad() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "malformed message")
}

/// A message, or a kind of something in one, from a newer version: the reader may pass it over.
fn unknown() -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, "unknown message")
}

/// Whether a decoding error is only a newer version's message, which can be passed over.
pub fn is_unknown(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::Unsupported
}

struct Cur<'a> {
    d: &'a [u8],
    p: usize,
}

impl<'a> Cur<'a> {
    fn take(&mut self, n: usize) -> io::Result<&'a [u8]> {
        let s = self.d.get(self.p..self.p + n).ok_or_else(bad)?;
        self.p += n;
        Ok(s)
    }
    fn u8(&mut self) -> io::Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> io::Result<u16> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> io::Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    /// A string prefixed by its u32 length.
    fn str(&mut self) -> io::Result<String> {
        let n = self.u32()? as usize;
        Ok(String::from_utf8_lossy(self.take(n)?).into_owned())
    }
    fn mode(&mut self) -> io::Result<Mode> {
        Mode::from_u8(self.u8()?).ok_or_else(bad)
    }
    fn rest(&mut self) -> &'a [u8] {
        let s = &self.d[self.p..];
        self.p = self.d.len();
        s
    }
}

fn put_str(b: &mut Vec<u8>, s: &str) {
    b.extend_from_slice(&(s.len() as u32).to_le_bytes());
    b.extend_from_slice(s.as_bytes());
}

pub fn write_msg(w: &mut impl Write, kind: u8, payload: &[u8]) -> io::Result<()> {
    let mut head = [kind, 0, 0, 0, 0];
    head[1..].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    w.write_all(&head)?;
    w.write_all(payload)
}

/// Returns `None` on a clean end of stream; a cut inside a header is an error.
pub fn read_msg(r: &mut impl Read) -> io::Result<Option<(u8, Vec<u8>)>> {
    let mut head = [0u8; 5];
    let mut got = 0;
    while got < head.len() {
        match r.read(&mut head[got..]) {
            Ok(0) if got == 0 => return Ok(None),
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    let len = u32::from_le_bytes(head[1..].try_into().unwrap()) as usize;
    // Frames, snapshots and file chunks stay far below this; anything bigger is a broken peer.
    if len > 64 << 20 {
        return Err(bad());
    }
    let mut payload = vec![0u8; len];
    r.read_exact(&mut payload)?;
    Ok(Some((head[0], payload)))
}

impl ToAgent {
    pub fn encode(&self) -> (u8, Vec<u8>) {
        let mut b = Vec::new();
        let kind = match self {
            ToAgent::Settings(s) => {
                b.extend_from_slice(&s.view_w.to_le_bytes());
                b.extend_from_slice(&s.view_h.to_le_bytes());
                b.extend_from_slice(&[s.scale, s.mode.to_u8(), s.fps, s.formats]);
                1
            }
            ToAgent::Ack(id) => {
                b.extend_from_slice(&id.to_le_bytes());
                2
            }
            ToAgent::Key { keysym, mods } => {
                b.extend_from_slice(&keysym.to_le_bytes());
                b.push(*mods);
                3
            }
            ToAgent::PointerBy { dx, dy } => {
                b.extend_from_slice(&dx.to_le_bytes());
                b.extend_from_slice(&dy.to_le_bytes());
                56
            }
            ToAgent::Pointer { x, y } => {
                b.extend_from_slice(&x.to_le_bytes());
                b.extend_from_slice(&y.to_le_bytes());
                4
            }
            ToAgent::Button { button, pressed } => {
                b.extend_from_slice(&[*button, *pressed as u8]);
                5
            }
            ToAgent::Scroll { steps } => {
                b.push(*steps as u8);
                6
            }
            ToAgent::Refresh => 7,
            ToAgent::Ping(t) => {
                b.extend_from_slice(&t.to_le_bytes());
                8
            }
            ToAgent::KeyState { keysym, down } => {
                b.extend_from_slice(&keysym.to_le_bytes());
                b.push(*down as u8);
                9
            }
            ToAgent::HScroll { steps } => {
                b.push(*steps as u8);
                10
            }
            ToAgent::Clipboard(t) => {
                b.extend_from_slice(t.as_bytes());
                11
            }
            ToAgent::ClipImage(png) => {
                b.extend_from_slice(png);
                45
            }
            ToAgent::Density(d) => {
                b.extend_from_slice(&d.to_le_bytes());
                46
            }
            ToAgent::SecureAttention => 12,
            // The short forms (Downloads, tag 0) keep their first codes, which every agent knows.
            ToAgent::FileStart { id, size, dir, name } if dir.is_empty() => {
                b.extend_from_slice(&id.to_le_bytes());
                b.extend_from_slice(&size.to_le_bytes());
                b.extend_from_slice(name.as_bytes());
                13
            }
            ToAgent::FileStart { id, size, dir, name } => {
                b.extend_from_slice(&id.to_le_bytes());
                b.extend_from_slice(&size.to_le_bytes());
                put_str(&mut b, dir);
                put_str(&mut b, name);
                24
            }
            ToAgent::FileData { id, data } => {
                b.extend_from_slice(&id.to_le_bytes());
                b.extend_from_slice(data);
                14
            }
            ToAgent::FileEnd { id } => {
                b.extend_from_slice(&id.to_le_bytes());
                15
            }
            ToAgent::ListDir { path } => {
                b.extend_from_slice(path.as_bytes());
                16
            }
            ToAgent::Fetch { tag: 0, path } => {
                b.extend_from_slice(path.as_bytes());
                17
            }
            ToAgent::Fetch { tag, path } => {
                b.extend_from_slice(&tag.to_le_bytes());
                b.extend_from_slice(path.as_bytes());
                26
            }
            ToAgent::FetchAck { id, received } => {
                b.extend_from_slice(&id.to_le_bytes());
                b.extend_from_slice(&received.to_le_bytes());
                18
            }
            ToAgent::SelectMonitor(i) => {
                b.push(*i);
                19
            }
            ToAgent::Audio(on) => {
                b.push(*on as u8);
                20
            }
            ToAgent::Chat(t) => {
                b.extend_from_slice(t.as_bytes());
                21
            }
            ToAgent::End(t) => {
                b.extend_from_slice(t.as_bytes());
                50
            }
            ToAgent::Resumes => 51,
            ToAgent::TrustMe { proves } => {
                if *proves {
                    b.push(1);
                }
                KIND_TRUST_ME
            }
            ToAgent::AskElevation => KIND_ASK_ELEVATION,
            ToAgent::SwitchSides { address, password } => {
                put_str(&mut b, address);
                put_str(&mut b, password);
                62
            }
            ToAgent::OnTaken(n) => {
                b.push(*n);
                63
            }
            ToAgent::SharePointer(name) => {
                b.extend_from_slice(name.as_bytes());
                64
            }
            ToAgent::TrustToken(t) => {
                b.extend_from_slice(t.as_bytes());
                55
            }
            ToAgent::FileResume { id, size, from, tail, dir, name } => {
                b.extend_from_slice(&id.to_le_bytes());
                b.extend_from_slice(&size.to_le_bytes());
                b.extend_from_slice(&from.to_le_bytes());
                b.extend_from_slice(tail);
                put_str(&mut b, dir);
                put_str(&mut b, name);
                52
            }
            ToAgent::FetchFrom { tag, path, name, from, tail } => {
                b.extend_from_slice(&tag.to_le_bytes());
                b.extend_from_slice(&from.to_le_bytes());
                b.extend_from_slice(tail);
                put_str(&mut b, name);
                put_str(&mut b, path);
                53
            }
            ToAgent::Pause(on) => {
                b.push(*on as u8);
                22
            }
            ToAgent::Snapshot => 23,
            ToAgent::FileOp { op, path, arg } => {
                b.push(*op as u8);
                put_str(&mut b, path);
                put_str(&mut b, arg);
                25
            }
            ToAgent::FetchCancel { id, tag } => {
                b.extend_from_slice(&id.to_le_bytes());
                b.extend_from_slice(&tag.to_le_bytes());
                27
            }
            ToAgent::TermOpen { id, cols, rows } => {
                b.extend_from_slice(&id.to_le_bytes());
                b.extend_from_slice(&cols.to_le_bytes());
                b.extend_from_slice(&rows.to_le_bytes());
                28
            }
            ToAgent::TermInput { id, data } => {
                b.extend_from_slice(&id.to_le_bytes());
                b.extend_from_slice(data);
                29
            }
            ToAgent::TermResize { id, cols, rows } => {
                b.extend_from_slice(&id.to_le_bytes());
                b.extend_from_slice(&cols.to_le_bytes());
                b.extend_from_slice(&rows.to_le_bytes());
                30
            }
            ToAgent::TermClose { id } => {
                b.extend_from_slice(&id.to_le_bytes());
                31
            }
            ToAgent::ListWindows => 32,
            ToAgent::InstallHelper => 34,
            ToAgent::PickOnRemote => 35,
            ToAgent::UiState { text, max } => {
                b.push(*text as u8);
                b.extend_from_slice(&max.to_le_bytes());
                36
            }
            ToAgent::UiAct { target, act, text } => {
                b.extend_from_slice(&target.to_le_bytes());
                b.push(*act as u8);
                b.extend_from_slice(text.as_bytes());
                37
            }
            ToAgent::Apps => 47,
            ToAgent::Launch { kind, text } => {
                b.push(*kind);
                b.extend_from_slice(text.as_bytes());
                48
            }
            ToAgent::SetMode { w, h } => {
                b.extend_from_slice(&w.to_le_bytes());
                b.extend_from_slice(&h.to_le_bytes());
                49
            }
            ToAgent::AddScreen { w, h } => {
                b.extend_from_slice(&w.to_le_bytes());
                b.extend_from_slice(&h.to_le_bytes());
                57
            }
            ToAgent::RemoveScreen(name) => {
                b.extend_from_slice(name.as_bytes());
                58
            }
            ToAgent::Prints(on) => {
                b.push(*on as u8);
                59
            }
            ToAgent::Printed(id) => {
                b.extend_from_slice(&id.to_le_bytes());
                60
            }
            ToAgent::Text(t) => {
                b.extend_from_slice(t.as_bytes());
                65
            }
            ToAgent::Hello { can, version } => {
                b.extend_from_slice(&can.to_le_bytes());
                put_str(&mut b, version);
                70
            }
            ToAgent::Host { act, on } => {
                b.extend_from_slice(&[*act, *on as u8]);
                38
            }
            ToAgent::Call(on) => {
                b.push(*on as u8);
                43
            }
            ToAgent::Voice(p) => {
                b.extend_from_slice(p);
                44
            }
            ToAgent::PortOpen { id, host, port } => {
                b.extend_from_slice(&id.to_le_bytes());
                b.extend_from_slice(&port.to_le_bytes());
                b.extend_from_slice(host.as_bytes());
                40
            }
            ToAgent::PortData { id, data } => {
                b.extend_from_slice(&id.to_le_bytes());
                b.extend_from_slice(data);
                41
            }
            ToAgent::PortClose { id } => {
                b.extend_from_slice(&id.to_le_bytes());
                42
            }
            ToAgent::PortEof { id } => {
                b.extend_from_slice(&id.to_le_bytes());
                67
            }
            ToAgent::PortWindow { id, add } => {
                b.extend_from_slice(&id.to_le_bytes());
                b.extend_from_slice(&add.to_le_bytes());
                68
            }
            ToAgent::TunnelMore { add, kind, host, port } => {
                b.push(*add as u8);
                b.push(*kind);
                b.extend_from_slice(&port.to_le_bytes());
                b.extend_from_slice(host.as_bytes());
                69
            }
            ToAgent::Tunnel { kind, host, port } => {
                b.push(*kind);
                b.extend_from_slice(&port.to_le_bytes());
                b.extend_from_slice(host.as_bytes());
                66
            }
            ToAgent::PasteFiles { batch, names } => {
                put_str(&mut b, batch);
                b.extend_from_slice(&(names.len() as u16).to_le_bytes());
                for n in names {
                    put_str(&mut b, n);
                }
                39
            }
            ToAgent::Share(share) => {
                let (kind, id) = share.to_wire();
                b.push(kind);
                b.extend_from_slice(&id.to_le_bytes());
                33
            }
        };
        (kind, b)
    }

    pub fn decode(kind: u8, d: &[u8]) -> io::Result<ToAgent> {
        let mut c = Cur { d, p: 0 };
        Ok(match kind {
            1 => ToAgent::Settings(Settings {
                view_w: c.u16()?,
                view_h: c.u16()?,
                scale: c.u8()?,
                mode: c.mode()?,
                fps: c.u8()?,
                formats: c.u8().unwrap_or(0),
            }),
            2 => ToAgent::Ack(c.u32()?),
            3 => ToAgent::Key { keysym: c.u32()?, mods: c.u8()? },
            4 => ToAgent::Pointer { x: c.u16()?, y: c.u16()? },
            56 => ToAgent::PointerBy { dx: c.u16()? as i16, dy: c.u16()? as i16 },
            5 => ToAgent::Button { button: c.u8()?, pressed: c.u8()? != 0 },
            6 => ToAgent::Scroll { steps: c.u8()? as i8 },
            7 => ToAgent::Refresh,
            8 => ToAgent::Ping(c.u32()?),
            9 => ToAgent::KeyState { keysym: c.u32()?, down: c.u8()? != 0 },
            10 => ToAgent::HScroll { steps: c.u8()? as i8 },
            11 => ToAgent::Clipboard(String::from_utf8_lossy(c.rest()).into_owned()),
            47 => ToAgent::Apps,
            48 => ToAgent::Launch { kind: c.u8()?, text: String::from_utf8_lossy(c.rest()).into_owned() },
            49 => ToAgent::SetMode { w: c.u16()?, h: c.u16()? },
            57 => ToAgent::AddScreen { w: c.u16()?, h: c.u16()? },
            58 => ToAgent::RemoveScreen(String::from_utf8_lossy(c.rest()).into_owned()),
            59 => ToAgent::Prints(c.u8()? != 0),
            60 => ToAgent::Printed(c.u32()?),
            45 => ToAgent::ClipImage(c.rest().to_vec()),
            46 => ToAgent::Density(c.u16()?),
            12 => ToAgent::SecureAttention,
            13 => ToAgent::FileStart {
                id: c.u32()?,
                size: c.u64()?,
                dir: String::new(),
                name: String::from_utf8_lossy(c.rest()).into_owned(),
            },
            14 => ToAgent::FileData { id: c.u32()?, data: c.rest().to_vec() },
            15 => ToAgent::FileEnd { id: c.u32()? },
            16 => ToAgent::ListDir { path: String::from_utf8_lossy(c.rest()).into_owned() },
            17 => ToAgent::Fetch { tag: 0, path: String::from_utf8_lossy(c.rest()).into_owned() },
            18 => ToAgent::FetchAck { id: c.u32()?, received: c.u64()? },
            19 => ToAgent::SelectMonitor(c.u8()?),
            20 => ToAgent::Audio(c.u8()? != 0),
            21 => ToAgent::Chat(String::from_utf8_lossy(c.rest()).into_owned()),
            50 => ToAgent::End(String::from_utf8_lossy(c.rest()).into_owned()),
            51 => ToAgent::Resumes,
            KIND_TRUST_ME => ToAgent::TrustMe { proves: !c.rest().is_empty() },
            KIND_ASK_ELEVATION => ToAgent::AskElevation,
            62 => ToAgent::SwitchSides { address: c.str()?, password: c.str()? },
            63 => ToAgent::OnTaken(c.u8()?),
            64 => ToAgent::SharePointer(String::from_utf8_lossy(c.rest()).chars().take(64).collect()),
            65 => ToAgent::Text(String::from_utf8_lossy(c.rest()).into_owned()),
            55 => ToAgent::TrustToken(String::from_utf8_lossy(c.rest()).into_owned()),
            52 => ToAgent::FileResume {
                id: c.u32()?,
                size: c.u64()?,
                from: c.u64()?,
                tail: c.take(32)?.try_into().unwrap(),
                dir: c.str()?,
                name: c.str()?,
            },
            53 => {
                let (tag, from, tail) = (c.u32()?, c.u64()?, c.take(32)?.try_into().unwrap());
                let (name, path) = (c.str()?, c.str()?);
                ToAgent::FetchFrom { tag, path, name, from, tail }
            }
            22 => ToAgent::Pause(c.u8()? != 0),
            23 => ToAgent::Snapshot,
            24 => ToAgent::FileStart { id: c.u32()?, size: c.u64()?, dir: c.str()?, name: c.str()? },
            25 => ToAgent::FileOp {
                op: match c.u8()? {
                    1 => FileOp::Mkdir,
                    2 => FileOp::Rename,
                    3 => FileOp::Delete,
                    _ => return Err(bad()),
                },
                path: c.str()?,
                arg: c.str()?,
            },
            26 => ToAgent::Fetch { tag: c.u32()?, path: String::from_utf8_lossy(c.rest()).into_owned() },
            27 => ToAgent::FetchCancel { id: c.u32()?, tag: c.u32()? },
            28 => ToAgent::TermOpen { id: c.u32()?, cols: c.u16()?, rows: c.u16()? },
            29 => ToAgent::TermInput { id: c.u32()?, data: c.rest().to_vec() },
            30 => ToAgent::TermResize { id: c.u32()?, cols: c.u16()?, rows: c.u16()? },
            31 => ToAgent::TermClose { id: c.u32()? },
            32 => ToAgent::ListWindows,
            34 => ToAgent::InstallHelper,
            35 => ToAgent::PickOnRemote,
            36 => ToAgent::UiState { text: c.u8()? != 0, max: c.u16()? },
            38 => ToAgent::Host { act: c.u8()?, on: c.u8()? != 0 },
            43 => ToAgent::Call(c.u8()? != 0),
            44 => ToAgent::Voice(c.rest().to_vec()),
            40 => ToAgent::PortOpen { id: c.u32()?, port: c.u16()?, host: String::from_utf8_lossy(c.rest()).into_owned() },
            41 => ToAgent::PortData { id: c.u32()?, data: c.rest().to_vec() },
            42 => ToAgent::PortClose { id: c.u32()? },
            67 => ToAgent::PortEof { id: c.u32()? },
            68 => ToAgent::PortWindow { id: c.u32()?, add: c.u32()? },
            // (Its length first: more may follow it from a newer viewer.)
            70 => ToAgent::Hello { can: c.u32()?, version: c.str()? },
            69 => ToAgent::TunnelMore { add: c.u8()? != 0, kind: c.u8()?, port: c.u16()?, host: String::from_utf8_lossy(c.rest()).into_owned() },
            66 => ToAgent::Tunnel { kind: c.u8()?, port: c.u16()?, host: String::from_utf8_lossy(c.rest()).into_owned() },
            39 => {
                let batch = c.str()?;
                let n = c.u16()? as usize;
                let mut names = Vec::with_capacity(n.min(1024));
                for _ in 0..n {
                    names.push(c.str()?);
                }
                ToAgent::PasteFiles { batch, names }
            }
            37 => ToAgent::UiAct {
                target: c.u64()?,
                act: match c.u8()? {
                    1 => UiAction::Click,
                    2 => UiAction::DoubleClick,
                    3 => UiAction::RightClick,
                    4 => UiAction::SetText,
                    5 => UiAction::Type,
                    6 => UiAction::Focus,
                    7 => UiAction::FocusWindow,
                    _ => return Err(bad()),
                },
                text: String::from_utf8_lossy(c.rest()).into_owned(),
            },
            33 => ToAgent::Share(crate::shared::Share::from_wire(c.u8()?, c.u64()?).ok_or_else(unknown)?),
            _ => return Err(unknown()),
        })
    }
}

impl ToClient {
    pub fn encode(&self) -> (u8, Vec<u8>) {
        let mut b = Vec::new();
        let kind = match self {
            ToClient::Hello { w, h, backend } => {
                b.extend_from_slice(&w.to_le_bytes());
                b.extend_from_slice(&h.to_le_bytes());
                b.extend_from_slice(backend.as_bytes());
                101
            }
            ToClient::Frame(f) => {
                b.extend_from_slice(&f.id.to_le_bytes());
                b.extend_from_slice(&f.w.to_le_bytes());
                b.extend_from_slice(&f.h.to_le_bytes());
                // Moves carry their sideways shift only when one has any (FORMAT_SIDEWAYS).
                let sideways = f.moves.iter().any(|m| m.dx != 0);
                // Slots past 255 go in two bytes (FORMAT_WIDE).
                let wide = f.palette.as_ref().is_some_and(|(_, c)| c.iter().any(|(n, _)| *n > 255));
                b.push(f.mode.to_u8() | if f.palette.is_some() { 0x80 } else { 0 } | if sideways { 0x40 } else { 0 } | if wide { 0x20 } else { 0 });
                b.extend_from_slice(&(f.moves.len() as u16).to_le_bytes());
                for m in &f.moves {
                    for v in [m.x as u16, m.y as u16, m.w as u16, m.h as u16, m.dy as i16 as u16] {
                        b.extend_from_slice(&v.to_le_bytes());
                    }
                    if sideways {
                        b.extend_from_slice(&(m.dx as i16).to_le_bytes());
                    }
                }
                if let Some((fresh, changed)) = &f.palette {
                    b.extend_from_slice(&(changed.len() as u16 | if *fresh { 0x8000 } else { 0 }).to_le_bytes());
                    for (n, c) in changed {
                        if wide {
                            b.extend_from_slice(&n.to_le_bytes());
                        } else {
                            b.push(*n as u8);
                        }
                        b.extend_from_slice(c);
                    }
                }
                b.extend_from_slice(&(f.tiles.len() as u32).to_le_bytes());
                for t in &f.tiles {
                    for v in [t.x, t.y, t.w, t.h] {
                        b.extend_from_slice(&v.to_le_bytes());
                    }
                    b.extend_from_slice(&(t.data.len() as u32).to_le_bytes());
                    b.extend_from_slice(&t.data);
                }
                if let Some(t) = &f.video {
                    for v in [t.x, t.y, t.w, t.h] {
                        b.extend_from_slice(&v.to_le_bytes());
                    }
                    b.extend_from_slice(&(t.data.len() as u32).to_le_bytes());
                    b.extend_from_slice(&t.data);
                }
                102
            }
            ToClient::Error(e) => {
                b.extend_from_slice(e.as_bytes());
                103
            }
            ToClient::Pong(t) => {
                b.extend_from_slice(&t.to_le_bytes());
                104
            }
            ToClient::PointerShape { w, h, hot_x, hot_y, rgba } => {
                for v in [w, h, hot_x, hot_y] {
                    b.extend_from_slice(&v.to_le_bytes());
                }
                b.extend_from_slice(rgba);
                139
            }
            ToClient::PointerAt(at) => {
                if let Some((x, y)) = at {
                    b.extend_from_slice(&x.to_le_bytes());
                    b.extend_from_slice(&y.to_le_bytes());
                }
                140
            }
            ToClient::Clipboard(t) => {
                b.extend_from_slice(t.as_bytes());
                105
            }
            ToClient::ClipImage(png) => {
                b.extend_from_slice(png);
                135
            }
            ToClient::FileProgress { id, received } => {
                b.extend_from_slice(&id.to_le_bytes());
                b.extend_from_slice(&received.to_le_bytes());
                106
            }
            ToClient::DirList { path, entries, error } => {
                put_str(&mut b, path);
                put_str(&mut b, error);
                b.extend_from_slice(&(entries.len() as u32).to_le_bytes());
                for e in entries {
                    put_str(&mut b, &e.name);
                    b.push(e.dir as u8);
                    b.extend_from_slice(&e.size.to_le_bytes());
                }
                // Appended after the entries, so older viewers still read the list.
                for e in entries {
                    b.extend_from_slice(&e.mtime.to_le_bytes());
                }
                108
            }
            ToClient::FetchStart { id, size, tag: 0, name } => {
                b.extend_from_slice(&id.to_le_bytes());
                b.extend_from_slice(&size.to_le_bytes());
                b.extend_from_slice(name.as_bytes());
                109
            }
            ToClient::FetchStart { id, size, tag, name } => {
                b.extend_from_slice(&id.to_le_bytes());
                b.extend_from_slice(&size.to_le_bytes());
                b.extend_from_slice(&tag.to_le_bytes());
                b.extend_from_slice(name.as_bytes());
                118
            }
            ToClient::FetchData { id, data } => {
                b.extend_from_slice(&id.to_le_bytes());
                b.extend_from_slice(data);
                110
            }
            ToClient::FetchEnd { id, ok, text } => {
                b.extend_from_slice(&id.to_le_bytes());
                b.push(*ok as u8);
                b.extend_from_slice(text.as_bytes());
                111
            }
            ToClient::FetchDone { tag } => {
                b.extend_from_slice(&tag.to_le_bytes());
                126
            }
            ToClient::Can(bits) => {
                b.extend_from_slice(&bits.to_le_bytes());
                141
            }
            ToClient::Trusted(t) => {
                b.extend_from_slice(t.as_bytes());
                144
            }
            ToClient::Unelevated => 146,
            ToClient::FocusAt { x, y } => {
                b.extend_from_slice(&x.to_le_bytes());
                b.extend_from_slice(&y.to_le_bytes());
                147
            }
            ToClient::Relays(list) => {
                b.extend_from_slice(list.join("\n").as_bytes());
                148
            }
            ToClient::Pointers(list) => {
                for (id, name, x, y) in list.iter().take(16) {
                    b.extend_from_slice(&id.to_le_bytes());
                    b.extend_from_slice(&x.to_le_bytes());
                    b.extend_from_slice(&y.to_le_bytes());
                    put_str(&mut b, name);
                }
                149
            }
            ToClient::PrintJob { id, size, name, path } => {
                b.extend_from_slice(&id.to_le_bytes());
                b.extend_from_slice(&size.to_le_bytes());
                put_str(&mut b, name);
                b.extend_from_slice(path.as_bytes());
                145
            }
            ToClient::FileFrom { id, from } => {
                b.extend_from_slice(&id.to_le_bytes());
                b.extend_from_slice(&from.to_le_bytes());
                142
            }
            ToClient::FetchAt { id, size, tag, from, name } => {
                b.extend_from_slice(&id.to_le_bytes());
                b.extend_from_slice(&size.to_le_bytes());
                b.extend_from_slice(&tag.to_le_bytes());
                b.extend_from_slice(&from.to_le_bytes());
                b.extend_from_slice(name.as_bytes());
                143
            }
            ToClient::Audio(p) => {
                b.extend_from_slice(p);
                113
            }
            ToClient::Notice(t) => {
                b.extend_from_slice(t.as_bytes());
                114
            }
            ToClient::Chat(t) => {
                b.extend_from_slice(t.as_bytes());
                115
            }
            ToClient::Snapshot(p) => {
                b.extend_from_slice(p);
                116
            }
            ToClient::OpDone { ok, text } => {
                b.push(*ok as u8);
                b.extend_from_slice(text.as_bytes());
                117
            }
            ToClient::HelperInstalled { ok, text } => {
                b.push(*ok as u8);
                b.extend_from_slice(text.as_bytes());
                125
            }
            ToClient::TermOutput { id, data } => {
                b.extend_from_slice(&id.to_le_bytes());
                b.extend_from_slice(data);
                119
            }
            ToClient::TermExit { id, text } => {
                b.extend_from_slice(&id.to_le_bytes());
                b.extend_from_slice(text.as_bytes());
                120
            }
            ToClient::WindowList { list, error } => {
                put_str(&mut b, error);
                b.extend_from_slice(&(list.len() as u32).to_le_bytes());
                for w in list {
                    b.extend_from_slice(&w.id.to_le_bytes());
                    put_str(&mut b, &w.title);
                    put_str(&mut b, &w.app);
                    b.extend_from_slice(&w.w.to_le_bytes());
                    b.extend_from_slice(&w.h.to_le_bytes());
                }
                121
            }
            ToClient::Sharing { kind, text } => {
                b.push(*kind);
                b.extend_from_slice(text.as_bytes());
                122
            }
            ToClient::AppList { list, error } => {
                put_str(&mut b, error);
                b.extend_from_slice(&(list.len() as u32).to_le_bytes());
                for (id, name, detail) in list {
                    put_str(&mut b, id);
                    put_str(&mut b, name);
                    put_str(&mut b, detail);
                }
                136
            }
            ToClient::Launched { ok, text } => {
                b.push(*ok as u8);
                b.extend_from_slice(text.as_bytes());
                137
            }
            ToClient::Modes { list, current, own } => {
                for (w, h) in [current, own].into_iter().chain(list) {
                    b.extend_from_slice(&w.to_le_bytes());
                    b.extend_from_slice(&h.to_le_bytes());
                }
                138
            }
            ToClient::UiTree { title, windows, elems, more, note } => {
                put_str(&mut b, title);
                put_str(&mut b, note);
                b.extend_from_slice(&more.to_le_bytes());
                b.extend_from_slice(&(windows.len() as u32).to_le_bytes());
                for (id, t) in windows {
                    b.extend_from_slice(&id.to_le_bytes());
                    put_str(&mut b, t);
                }
                b.extend_from_slice(&(elems.len() as u32).to_le_bytes());
                for e in elems {
                    b.extend_from_slice(&e.id.to_le_bytes());
                    put_str(&mut b, &e.role);
                    put_str(&mut b, &e.name);
                    put_str(&mut b, &e.value);
                    b.extend_from_slice(&e.x.to_le_bytes());
                    b.extend_from_slice(&e.y.to_le_bytes());
                    b.push(e.flags);
                }
                123
            }
            ToClient::UiDone { ok, text } => {
                b.push(*ok as u8);
                b.extend_from_slice(text.as_bytes());
                124
            }
            ToClient::Allowed(bits) => {
                b.push(*bits);
                127
            }
            ToClient::HostState { can, on } => {
                b.extend_from_slice(&[*can, *on]);
                128
            }
            ToClient::Voice(p) => {
                b.extend_from_slice(p);
                133
            }
            ToClient::CallState(c) => {
                b.push(*c);
                134
            }
            ToClient::PortOpened { id, ok, text } => {
                b.extend_from_slice(&id.to_le_bytes());
                b.push(*ok as u8);
                b.extend_from_slice(text.as_bytes());
                130
            }
            ToClient::PortData { id, data } => {
                b.extend_from_slice(&id.to_le_bytes());
                b.extend_from_slice(data);
                131
            }
            ToClient::PortClosed { id } => {
                b.extend_from_slice(&id.to_le_bytes());
                132
            }
            ToClient::PortEof { id } => {
                b.extend_from_slice(&id.to_le_bytes());
                152
            }
            ToClient::PortWindow { id, add } => {
                b.extend_from_slice(&id.to_le_bytes());
                b.extend_from_slice(&add.to_le_bytes());
                153
            }
            ToClient::PortListening2 { port, ok, text } => {
                b.extend_from_slice(&port.to_le_bytes());
                b.push(*ok as u8);
                b.extend_from_slice(text.as_bytes());
                154
            }
            ToClient::PortAccepted2 { id, port } => {
                b.extend_from_slice(&id.to_le_bytes());
                b.extend_from_slice(&port.to_le_bytes());
                155
            }
            ToClient::AgentInfo { build, elevated, service } => {
                put_str(&mut b, build);
                b.push(*elevated as u8);
                put_str(&mut b, service);
                157
            }
            ToClient::Version(v) => {
                put_str(&mut b, v);
                156
            }
            ToClient::PortListening { ok, text } => {
                b.push(*ok as u8);
                b.extend_from_slice(text.as_bytes());
                151
            }
            ToClient::PortAccepted { id } => {
                b.extend_from_slice(&id.to_le_bytes());
                150
            }
            ToClient::ClipFiles(list) => {
                b.extend_from_slice(&(list.len() as u16).to_le_bytes());
                for f in list {
                    put_str(&mut b, &f.path);
                    b.extend_from_slice(&f.size.to_le_bytes());
                    b.push(f.dir as u8);
                }
                129
            }
            ToClient::Monitors { list, current } => {
                b.push(*current);
                b.extend_from_slice(&(list.len() as u32).to_le_bytes());
                for m in list {
                    put_str(&mut b, &m.name);
                    b.extend_from_slice(&m.w.to_le_bytes());
                    b.extend_from_slice(&m.h.to_le_bytes());
                    b.push(m.primary as u8);
                }
                // Appended after the list, so older viewers still read it.
                for m in list {
                    let (x, y) = m.at.unwrap_or_default();
                    b.push(m.at.is_some() as u8);
                    b.extend_from_slice(&x.to_le_bytes());
                    b.extend_from_slice(&y.to_le_bytes());
                }
                // And after the places (0.25.45): which were added for the session.
                for m in list {
                    b.push(m.added as u8);
                }
                112
            }
            ToClient::FileDone { id, ok, text } => {
                b.extend_from_slice(&id.to_le_bytes());
                b.push(*ok as u8);
                b.extend_from_slice(text.as_bytes());
                107
            }
        };
        (kind, b)
    }

    pub fn decode(kind: u8, d: &[u8]) -> io::Result<ToClient> {
        let mut c = Cur { d, p: 0 };
        Ok(match kind {
            101 => {
                ToClient::Hello { w: c.u16()?, h: c.u16()?, backend: String::from_utf8_lossy(c.rest()).into_owned() }
            }
            102 => {
                let (id, w, h, form) = (c.u32()?, c.u16()?, c.u16()?, c.u8()?);
                let mode = Mode::from_u8(form & 0x1f).ok_or_else(bad)?;
                // The viewer keeps a picture this big: one no screen sends is refused, not allocated.
                if w as usize > MAX_SIDE || h as usize > MAX_SIDE || w as usize * h as usize > MAX_PIXELS {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, format!("a {w}x{h} picture is too big")));
                }
                let mut moves = Vec::new();
                for _ in 0..c.u16()? {
                    let (x, y, mw, mh) = (c.u16()? as usize, c.u16()? as usize, c.u16()? as usize, c.u16()? as usize);
                    let dy = c.u16()? as i16 as isize;
                    let dx = if form & 0x40 != 0 { c.u16()? as i16 as isize } else { 0 };
                    let (src, from) = (y as isize - dy, x as isize - dx);
                    if x + mw > w as usize || y + mh > h as usize || src < 0 || src as usize + mh > h as usize {
                        return Err(bad());
                    }
                    if from < 0 || from as usize + mw > w as usize {
                        return Err(bad());
                    }
                    moves.push(Move { x, y, w: mw, h: mh, dy, dx });
                }
                let palette = if form & 0x80 != 0 {
                    let n = c.u16()?;
                    let (fresh, n) = (n & 0x8000 != 0, (n & 0x7fff) as usize);
                    if n > crate::color::WIDE {
                        return Err(bad());
                    }
                    let changed = if form & 0x20 != 0 {
                        c.take(n * 5)?.as_chunks::<5>().0.iter().map(|p| (u16::from_le_bytes([p[0], p[1]]), [p[2], p[3], p[4]])).collect()
                    } else {
                        c.take(n * 4)?.as_chunks::<4>().0.iter().map(|p| (p[0] as u16, [p[1], p[2], p[3]])).collect()
                    };
                    Some((fresh, changed))
                } else {
                    None
                };
                let n = c.u32()? as usize;
                let mut tiles = Vec::with_capacity(n.min(1 << 16));
                for _ in 0..n {
                    let (x, y, tw, th) = (c.u16()?, c.u16()?, c.u16()?, c.u16()?);
                    let len = c.u32()? as usize;
                    let data = c.take(len)?.to_vec();
                    if x as usize + tw as usize > w as usize || y as usize + th as usize > h as usize {
                        return Err(bad());
                    }
                    tiles.push(Tile { x, y, w: tw, h: th, data });
                }
                let mut video = None;
                if c.p < c.d.len() {
                    let (x, y, tw, th) = (c.u16()?, c.u16()?, c.u16()?, c.u16()?);
                    let len = c.u32()? as usize;
                    let data = c.take(len)?.to_vec();
                    if x as usize + tw as usize > w as usize || y as usize + th as usize > h as usize {
                        return Err(bad());
                    }
                    video = Some(Tile { x, y, w: tw, h: th, data });
                }
                ToClient::Frame(Frame { id, w, h, mode, moves, palette, tiles, video })
            }
            103 => ToClient::Error(String::from_utf8_lossy(c.rest()).into_owned()),
            104 => ToClient::Pong(c.u32()?),
            139 => {
                let (w, h, hot_x, hot_y) = (c.u16()?, c.u16()?, c.u16()?, c.u16()?);
                let rgba = c.take(w as usize * h as usize * 4)?.to_vec();
                ToClient::PointerShape { w, h, hot_x, hot_y, rgba }
            }
            140 => ToClient::PointerAt(if c.p < c.d.len() { Some((c.u16()? as i16, c.u16()? as i16)) } else { None }),
            105 => ToClient::Clipboard(String::from_utf8_lossy(c.rest()).into_owned()),
            135 => ToClient::ClipImage(c.rest().to_vec()),
            106 => {
                ToClient::FileProgress { id: c.u32()?, received: u64::from_le_bytes(c.take(8)?.try_into().unwrap()) }
            }
            108 => {
                let (path, error) = (c.str()?, c.str()?);
                let n = c.u32()? as usize;
                let mut entries = Vec::with_capacity(n.min(1 << 16));
                for _ in 0..n {
                    entries.push(DirEntry { name: c.str()?, dir: c.u8()? != 0, size: c.u64()?, mtime: 0 });
                }
                if c.d.len() - c.p >= entries.len() * 8 {
                    for e in entries.iter_mut() {
                        e.mtime = c.u64()?;
                    }
                }
                ToClient::DirList { path, entries, error }
            }
            109 => ToClient::FetchStart {
                id: c.u32()?,
                size: c.u64()?,
                tag: 0,
                name: String::from_utf8_lossy(c.rest()).into_owned(),
            },
            110 => ToClient::FetchData { id: c.u32()?, data: c.rest().to_vec() },
            111 => ToClient::FetchEnd {
                id: c.u32()?,
                ok: c.u8()? != 0,
                text: String::from_utf8_lossy(c.rest()).into_owned(),
            },
            113 => ToClient::Audio(c.rest().to_vec()),
            114 => ToClient::Notice(String::from_utf8_lossy(c.rest()).into_owned()),
            115 => ToClient::Chat(String::from_utf8_lossy(c.rest()).into_owned()),
            116 => ToClient::Snapshot(c.rest().to_vec()),
            117 => ToClient::OpDone { ok: c.u8()? != 0, text: String::from_utf8_lossy(c.rest()).into_owned() },
            126 => ToClient::FetchDone { tag: c.u32()? },
            141 => ToClient::Can(c.u32()?),
            144 => ToClient::Trusted(String::from_utf8_lossy(c.rest()).into_owned()),
            146 => ToClient::Unelevated,
            147 => ToClient::FocusAt { x: c.u32()? as i32, y: c.u32()? as i32 },
            149 => {
                let mut list = Vec::new();
                while c.p < c.d.len() && list.len() < 16 {
                    list.push((c.u32()?, c.u32()? as i32, c.u32()? as i32, c.str()?));
                }
                ToClient::Pointers(list.into_iter().map(|(id, x, y, n)| (id, n, x, y)).collect())
            }
            148 => ToClient::Relays(String::from_utf8_lossy(c.rest()).split('\n').filter(|r| !r.is_empty()).take(16).map(String::from).collect()),
            145 => ToClient::PrintJob { id: c.u32()?, size: c.u64()?, name: c.str()?, path: String::from_utf8_lossy(c.rest()).into_owned() },
            142 => ToClient::FileFrom { id: c.u32()?, from: c.u64()? },
            143 => ToClient::FetchAt {
                id: c.u32()?,
                size: c.u64()?,
                tag: c.u32()?,
                from: c.u64()?,
                name: String::from_utf8_lossy(c.rest()).into_owned(),
            },
            125 => ToClient::HelperInstalled { ok: c.u8()? != 0, text: String::from_utf8_lossy(c.rest()).into_owned() },
            119 => ToClient::TermOutput { id: c.u32()?, data: c.rest().to_vec() },
            121 => {
                let error = c.str()?;
                let n = c.u32()? as usize;
                let mut list = Vec::with_capacity(n.min(1024));
                for _ in 0..n {
                    list.push(crate::shared::WindowInfo {
                        id: c.u64()?,
                        title: c.str()?,
                        app: c.str()?,
                        w: c.u16()?,
                        h: c.u16()?,
                    });
                }
                ToClient::WindowList { list, error }
            }
            122 => ToClient::Sharing { kind: c.u8()?, text: String::from_utf8_lossy(c.rest()).into_owned() },
            136 => {
                let error = c.str()?;
                let n = c.u32()? as usize;
                let mut list = Vec::with_capacity(n.min(4096));
                for _ in 0..n {
                    list.push((c.str()?, c.str()?, c.str()?));
                }
                ToClient::AppList { list, error }
            }
            137 => ToClient::Launched { ok: c.u8()? != 0, text: String::from_utf8_lossy(c.rest()).into_owned() },
            138 => {
                let current = (c.u16()?, c.u16()?);
                let own = (c.u16()?, c.u16()?);
                let mut list = Vec::new();
                while c.p < c.d.len() {
                    list.push((c.u16()?, c.u16()?));
                }
                ToClient::Modes { list, current, own }
            }
            123 => {
                let (title, note, more) = (c.str()?, c.str()?, c.u32()?);
                let n = c.u32()? as usize;
                let mut windows = Vec::with_capacity(n.min(256));
                for _ in 0..n {
                    windows.push((c.u64()?, c.str()?));
                }
                let n = c.u32()? as usize;
                let mut elems = Vec::with_capacity(n.min(4096));
                for _ in 0..n {
                    elems.push(UiElem {
                        id: c.u32()?,
                        role: c.str()?,
                        name: c.str()?,
                        value: c.str()?,
                        x: c.u32()? as i32,
                        y: c.u32()? as i32,
                        flags: c.u8()?,
                    });
                }
                ToClient::UiTree { title, windows, elems, more, note }
            }
            124 => ToClient::UiDone { ok: c.u8()? != 0, text: String::from_utf8_lossy(c.rest()).into_owned() },
            127 => ToClient::Allowed(c.u8()?),
            128 => ToClient::HostState { can: c.u8()?, on: c.u8()? },
            133 => ToClient::Voice(c.rest().to_vec()),
            134 => ToClient::CallState(c.u8()?),
            130 => ToClient::PortOpened { id: c.u32()?, ok: c.u8()? != 0, text: String::from_utf8_lossy(c.rest()).into_owned() },
            131 => ToClient::PortData { id: c.u32()?, data: c.rest().to_vec() },
            132 => ToClient::PortClosed { id: c.u32()? },
            152 => ToClient::PortEof { id: c.u32()? },
            153 => ToClient::PortWindow { id: c.u32()?, add: c.u32()? },
            154 => ToClient::PortListening2 { port: c.u16()?, ok: c.u8()? != 0, text: String::from_utf8_lossy(c.rest()).into_owned() },
            156 => ToClient::Version(c.str()?),
            157 => {
                let build = c.str()?;
                let elevated = c.u8()? != 0;
                let service = c.str()?;
                if build.len() > 32 || !build.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                    || !matches!(service.as_str(), "running" | "stopped" | "missing" | "pending" | "unknown") {
                    return Err(bad());
                }
                ToClient::AgentInfo { build, elevated, service }
            }
            155 => ToClient::PortAccepted2 { id: c.u32()?, port: c.u16()? },
            151 => ToClient::PortListening { ok: c.u8()? != 0, text: String::from_utf8_lossy(c.rest()).into_owned() },
            150 => ToClient::PortAccepted { id: c.u32()? },
            129 => {
                let n = c.u16()? as usize;
                let mut list = Vec::with_capacity(n.min(1024));
                for _ in 0..n {
                    list.push(ClipFile { path: c.str()?, size: c.u64()?, dir: c.u8()? != 0 });
                }
                ToClient::ClipFiles(list)
            }
            120 => ToClient::TermExit { id: c.u32()?, text: String::from_utf8_lossy(c.rest()).into_owned() },
            118 => ToClient::FetchStart {
                id: c.u32()?,
                size: c.u64()?,
                tag: c.u32()?,
                name: String::from_utf8_lossy(c.rest()).into_owned(),
            },
            112 => {
                let current = c.u8()?;
                let n = c.u32()? as usize;
                let mut list = Vec::with_capacity(n.min(64));
                for _ in 0..n {
                    list.push(MonitorInfo { name: c.str()?, w: c.u16()?, h: c.u16()?, primary: c.u8()? != 0, at: None, added: false });
                }
                if c.d.len() - c.p >= list.len() * 9 {
                    for m in list.iter_mut() {
                        let (known, x, y) = (c.u8()? != 0, c.u32()? as i32, c.u32()? as i32);
                        m.at = known.then_some((x, y));
                    }
                }
                if c.d.len() - c.p >= list.len() {
                    for m in list.iter_mut() {
                        m.added = c.u8()? != 0;
                    }
                }
                ToClient::Monitors { list, current }
            }
            107 => ToClient::FileDone {
                id: c.u32()?,
                ok: c.u8()? != 0,
                text: String::from_utf8_lossy(c.rest()).into_owned(),
            },
            _ => return Err(unknown()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_codec_choice_sits_beside_the_forms() {
        for c in [CODEC_AUTO, CODEC_AV1, CODEC_H264, CODEC_H265] {
            let f = with_codec(FORMATS | FORMAT_H265, c);
            assert_eq!((codec_of(f), f & !(3 << CODEC_SHIFT)), (c, FORMATS | FORMAT_H265));
        }
        assert_eq!(codec_of(FORMATS), CODEC_AUTO);
    }
    use crate::xk;

    /// A newer version's message can be passed over; a damaged one cannot.
    #[test]
    fn unknown_messages_differ_from_damaged_ones() {
        assert!(is_unknown(&ToAgent::decode(250, &[]).unwrap_err()));
        assert!(is_unknown(&ToClient::decode(250, &[]).unwrap_err()));
        let mut share = vec![9u8];
        share.extend_from_slice(&0u64.to_le_bytes());
        assert!(is_unknown(&ToAgent::decode(33, &share).unwrap_err()));
        let (k, p) = ToAgent::FileStart { id: 1, size: 3, dir: "/d".into(), name: "a".into() }.encode();
        assert!(!is_unknown(&ToAgent::decode(k, &p[..p.len() - 3]).unwrap_err()));
    }

    fn agent_samples() -> Vec<ToAgent> {
        vec![
            ToAgent::Settings(Settings { view_w: 1900, view_h: 1000, scale: 75, mode: Mode::Gray16, fps: 10, formats: FORMATS }),
            ToAgent::Ack(7),
            ToAgent::Key { keysym: xk::RETURN, mods: MOD_CTRL },
            ToAgent::Pointer { x: 3, y: 4 },
            ToAgent::Button { button: 1, pressed: true },
            ToAgent::Scroll { steps: -2 },
            ToAgent::Refresh,
            ToAgent::Ping(5),
            ToAgent::KeyState { keysym: xk::SHIFT_L, down: true },
            ToAgent::HScroll { steps: -3 },
            ToAgent::Clipboard("hello".into()),
            ToAgent::Density(200),
            ToAgent::SecureAttention,
            ToAgent::FileStart { id: 1, size: 3, dir: String::new(), name: "a.txt".into() },
            ToAgent::FileData { id: 1, data: vec![1, 2, 3] },
            ToAgent::FileEnd { id: 1 },
            ToAgent::ListDir { path: "/home".into() },
            ToAgent::Fetch { tag: 0, path: "C:/x".into() },
            ToAgent::FetchAck { id: 3, received: 1 << 40 },
            ToAgent::FileStart { id: 4, size: 10, dir: "/tmp".into(), name: "a/b.txt".into() },
            ToAgent::FileOp { op: FileOp::Rename, path: "/tmp/a".into(), arg: "b".into() },
            ToAgent::Fetch { tag: 5, path: "/x".into() },
            ToAgent::FetchCancel { id: 6, tag: 5 },
            ToAgent::Resumes,
            ToAgent::PointerBy { dx: -7, dy: 300 },
            ToAgent::TrustMe { proves: true },
            ToAgent::TrustMe { proves: false },
            ToAgent::TrustToken("ab12".into()),
            ToAgent::FileResume { id: 7, size: 1 << 33, from: 1 << 20, tail: [9; 32], dir: "/d".into(), name: "a/b.iso".into() },
            ToAgent::FetchFrom { tag: 0x8000_0007, path: "/x".into(), name: "x/y.bin".into(), from: u64::MAX, tail: [0; 32] },
            ToAgent::TermOpen { id: 1, cols: 80, rows: 24 },
            ToAgent::TermInput { id: 1, data: b"ls\r".to_vec() },
            ToAgent::TermResize { id: 1, cols: 120, rows: 40 },
            ToAgent::TermClose { id: 1 },
            ToAgent::ListWindows,
            ToAgent::Share(crate::shared::Share::App(0x1234)),
            ToAgent::InstallHelper,
            ToAgent::PickOnRemote,
            ToAgent::UiState { text: true, max: 150 },
            ToAgent::UiAct { target: 3, act: UiAction::SetText, text: "hello".into() },
            ToAgent::Apps,
            ToAgent::Launch { kind: 1, text: "gnome-calculator".into() },
            ToAgent::SetMode { w: 1280, h: 720 },
            ToAgent::AddScreen { w: 1920, h: 1080 },
            ToAgent::RemoveScreen("HEADLESS-2".into()),
            ToAgent::Prints(true),
            ToAgent::Printed(4),
            ToAgent::Text("x\u{d55c}\n".into()),
            ToAgent::Host { act: 4, on: true },
            ToAgent::Call(true),
            ToAgent::Voice(vec![7, 8]),
            ToAgent::PortOpen { id: 2, host: "localhost".into(), port: 3389 },
            ToAgent::PortData { id: 2, data: vec![1, 2, 3] },
            ToAgent::PortClose { id: 2 },
            ToAgent::Tunnel { kind: TUNNEL_REMOTE, host: "localhost".into(), port: 8080 },
            ToAgent::PortEof { id: 2 },
            ToAgent::PortWindow { id: 2, add: 4096 },
            ToAgent::TunnelMore { add: true, kind: TUNNEL_REMOTE | TUNNEL_COUNTS, host: String::new(), port: 8081 },
            ToAgent::Hello { can: 0, version: "0.33.45".into() },
            ToAgent::SelectMonitor(1),
            ToAgent::Audio(true),
            ToAgent::Chat("hi".into()),
            ToAgent::Pause(true),
            ToAgent::Snapshot,
            ToAgent::ClipImage(vec![1, 2, 3]),
            ToAgent::End("bye".into()),
            ToAgent::AskElevation,
            ToAgent::SwitchSides { address: "sshremote://123456789@relay".into(), password: "pw".into() },
            ToAgent::OnTaken(1),
            ToAgent::SharePointer("Ann".into()),
            ToAgent::PasteFiles { batch: "3".into(), names: vec!["a.txt".into(), "photos".into()] },
        ]
    }

    fn client_samples() -> Vec<ToClient> {
        vec![
            ToClient::DirList {
                path: "/h".into(),
                entries: vec![DirEntry { name: "a".into(), dir: true, size: 0, mtime: 1_700_000_000 }],
                error: String::new(),
            },
            ToClient::FetchStart { id: 2, size: 9, tag: 0, name: "d/x.txt".into() },
            ToClient::FetchData { id: 2, data: vec![1] },
            ToClient::FetchEnd { id: 2, ok: true, text: String::new() },
            ToClient::OpDone { ok: false, text: "denied".into() },
            ToClient::HelperInstalled { ok: true, text: "installed; sign out and in".into() },
            ToClient::FetchStart { id: 3, size: 4, tag: 5, name: "d/y".into() },
            ToClient::FetchDone { tag: 0x8000_0005 },
            ToClient::Can(crate::proto::CAN_RESUME),
            ToClient::Trusted("cd34".into()),
            ToClient::PrintJob { id: 3, size: 52_000, name: "Report.pdf".into(), path: "/var/spool/sshremote-print/1000/3-Report.pdf".into() },
            ToClient::FileFrom { id: 7, from: 1 << 20 },
            ToClient::FetchAt { id: 8, size: 1 << 34, tag: 0x8000_0007, from: 65536, name: "x/y.bin".into() },
            ToClient::TermOutput { id: 1, data: b"\x1b[31mhi".to_vec() },
            ToClient::TermExit { id: 1, text: "exit 0".into() },
            ToClient::WindowList {
                list: vec![crate::shared::WindowInfo {
                    id: 9,
                    title: "Inbox".into(),
                    app: "chrome".into(),
                    w: 800,
                    h: 600,
                }],
                error: String::new(),
            },
            ToClient::Sharing { kind: 1, text: "Inbox".into() },
            ToClient::PointerShape { w: 2, h: 1, hot_x: 1, hot_y: 0, rgba: vec![1, 2, 3, 4, 5, 6, 7, 8] },
            ToClient::PointerAt(Some((-3, 700))),
            ToClient::PointerAt(None),
            ToClient::FocusAt { x: -1920, y: 540 },
            ToClient::Relays(vec!["relay.sshremote.dev".into(), "relay.example.com:7071".into()]),
            ToClient::Pointers(vec![(4, "ana@desk".into(), -1900, 40), (9, String::new(), 10, 20)]),
            ToClient::Pointers(Vec::new()),
            ToClient::AppList { list: vec![("calc.desktop".into(), "계산기".into(), "Sums".into())], error: String::new() },
            ToClient::Launched { ok: true, text: "Calculator".into() },
            ToClient::UiTree {
                title: "Notepad".into(),
                windows: vec![(42, "Chrome".into())],
                elems: vec![UiElem {
                    id: 1,
                    role: "button".into(),
                    name: "Save".into(),
                    x: -1,
                    y: 20,
                    flags: UI_FOCUSED,
                    ..Default::default()
                }],
                more: 3,
                note: String::new(),
            },
            ToClient::UiDone { ok: true, text: "clicked".into() },
            ToClient::Allowed(5),
            ToClient::HostState { can: 0b111110, on: 0b1000 },
            ToClient::Voice(vec![1, 2, 3]),
            ToClient::CallState(2),
            ToClient::PortOpened { id: 2, ok: false, text: "refused".into() },
            ToClient::PortData { id: 2, data: vec![9; 5] },
            ToClient::PortClosed { id: 2 },
            ToClient::PortListening { ok: false, text: "taken".into() },
            ToClient::PortAccepted { id: 0x8000_0001 },
            ToClient::PortEof { id: 2 },
            ToClient::PortWindow { id: 2, add: 4096 },
            ToClient::PortListening2 { port: 8081, ok: false, text: "taken".into() },
            ToClient::PortAccepted2 { id: 0x8000_0002, port: 8081 },
            ToClient::ClipFiles(vec![ClipFile { path: "C:/a.txt".into(), size: 5, dir: false }, ClipFile { path: "/home/x/photos".into(), size: 1 << 33, dir: true }]),
            ToClient::Monitors {
                list: vec![
                    MonitorInfo { name: "DP-1".into(), w: 2560, h: 1440, primary: true, at: Some((-1920, 0)), added: false },
                    MonitorInfo { name: "Camera: front".into(), w: 0, h: 0, primary: false, at: None, added: false },
                    MonitorInfo { name: "HEADLESS-1".into(), w: 1920, h: 1080, primary: false, at: Some((2560, 0)), added: true },
                ],
                current: 0,
            },
            ToClient::Modes { list: vec![(2560, 1440), (1920, 1080)], current: (1920, 1080), own: (2560, 1440) },
            ToClient::Modes { list: vec![], current: (800, 600), own: (800, 600) },
            ToClient::Version("0.33.45".into()),
            ToClient::AgentInfo { build: "abcdef123456".into(), elevated: true, service: "running".into() },
            ToClient::Hello { w: 1920, h: 1080, backend: "x11".into() },
            ToClient::Frame(Frame {
                id: 9,
                w: 64,
                h: 32,
                mode: Mode::Mono,
                moves: vec![Move { x: 0, y: 10, w: 64, h: 15, dy: -3, dx: 0 }],
                palette: None,
                tiles: vec![Tile { x: 1, y: 2, w: 3, h: 4, data: vec![1, 2] }],
                video: Some(Tile { x: 0, y: 0, w: 16, h: 16, data: vec![0, 0, 1] }),
            }),
            ToClient::Error("no".into()),
            ToClient::Pong(3),
            ToClient::Clipboard("text".into()),
            ToClient::FileProgress { id: 1, received: 4096 },
            ToClient::FileDone { id: 1, ok: true, text: "saved".into() },
            ToClient::Audio(vec![1, 2]),
            ToClient::Notice("note".into()),
            ToClient::Chat("hi".into()),
            ToClient::Snapshot(vec![137, 80]),
            ToClient::ClipImage(vec![1, 2, 3]),
            ToClient::Unelevated,
        ]
    }

    /// Each sample's kind and a checksum of its bytes.
    fn wire_of(k: u8, p: &[u8]) -> String {
        use sha2::Digest;
        format!("{k}:{}", crate::sys::hex(&sha2::Sha256::digest(p)[..6]))
    }

    /// Prints the samples' wire, for the lists below when a message is released.
    #[test]
    #[ignore]
    fn print_wire() {
        let a: Vec<String> = agent_samples().iter().map(|m| { let (k, p) = m.encode(); wire_of(k, &p) }).collect();
        let c: Vec<String> = client_samples().iter().map(|m| { let (k, p) = m.encode(); wire_of(k, &p) }).collect();
        println!("AGENT {}", a.join(" "));
        println!("CLIENT {}", c.join(" "));
    }

    /// The samples' wire as released (`wire_of`): what an older or newer side still reads.
    const RELEASED_AGENT: &[&str] = &[
    "1:10f00455d0ab", "2:e8613f5a5bc9", "3:0516a70eaa6d", "4:1b9fd5354aba", "5:9dcf97a184f3", "6:aa687b58b0e7", "7:e3b0c44298fc",
    "8:2594b6a92ebf", "9:373c3c33921b", "10:3e151409ace9", "11:2cf24dba5fb0", "46:f04ba8caf5a3", "12:e3b0c44298fc", "13:309a493d3425",
    "14:7123811a98fa", "15:67abdd721024", "16:2cc974af6afc", "17:35a70e2c9b7d", "18:26369dcab99f", "24:2a33f819e1df", "25:463cb0043d5e",
    "26:97998bf7e6be", "27:de378e8cd722", "51:e3b0c44298fc", "56:fd52cb3f301e", "54:4bf5122f3445", "54:e3b0c44298fc", "55:59d937723564",
    "52:8c2f5fbc4ef7", "53:95ccb7f04bf0", "28:ac402f4adda0", "29:ddceea9b627c", "30:693cef0b351c", "31:67abdd721024", "32:e3b0c44298fc",
    "33:755772a2bf2d", "34:e3b0c44298fc", "35:e3b0c44298fc", "36:283a21696ec8", "37:993936b21c38", "47:e3b0c44298fc", "48:1b1472d372bf",
    "49:027971a60ca9", "57:61360f9330b3", "58:eddad2cf94d2", "59:4bf5122f3445", "60:fb5e512425fc", "65:cc03a66c46f7", "38:38b8bc5c86db",
    "43:4bf5122f3445", "44:bd7c250566c6", "40:975f3731cb3f", "41:c96b49b14e32", "42:26b25d457597", "66:dc763b773110", "67:26b25d457597",
    "68:4e125379b1f4", "69:b2bfe6c846b7", "70:888b0b228442", "19:4bf5122f3445", "20:4bf5122f3445", "21:8f434346648f", "22:4bf5122f3445",
    "23:e3b0c44298fc", "45:039058c6f2c0", "50:b49f425a7e1f", "61:e3b0c44298fc", "62:1bcea16d8ea7", "63:4bf5122f3445", "64:17239b6e2501",
    "39:5457a12d7ebb",
    ];
    const RELEASED_CLIENT: &[&str] = &[
    "108:844f4f9a8759", "109:072ffb2d2e5e", "110:67c60c661292", "111:67c60c661292", "117:1b66c7375155", "125:12c66a4e900a",
    "118:bc812f98f122", "126:98b2b3669b29", "141:67abdd721024", "144:a8029a93550a", "145:ba95e444e33e", "142:aa6e3eaf80f0",
    "143:819865318720", "119:89dcfaf5231d", "120:9c2cfc26b795", "121:0597771d9100", "122:c990f9d764ed", "139:76f21c84a2ae",
    "140:b361aa7a1188", "140:e3b0c44298fc", "147:2bad1f906234", "148:7d13d18d51d1", "149:bd64a0e64b2b", "149:e3b0c44298fc",
    "136:57d658c22627", "137:608caf006820", "123:790e758453c9", "124:d2bfcea93923", "127:e77b9a9ae9e3", "128:f1ffbc981e61",
    "133:039058c6f2c0", "134:dbc1b4c900ff", "130:125e1113806d", "131:506395557e7d", "132:26b25d457597", "151:52e5175140fd",
    "150:1f38e773e3b2", "152:26b25d457597", "153:4e125379b1f4", "154:d2d41ab30819", "155:231caec7a02d", "129:6be51876faca",
    "112:e386b877e9c7", "138:2d2a04137b8c", "138:4f7758cc308d", "156:0088b4f37d81", "101:bc8696198e87", "102:5f22f0d6cd9d",
    "103:9390298f3fb0", "104:9d9f290527a6", "105:982d9e3eb996", "106:10ecd8791b4f", "107:85db35d485d7", "113:a12871fee210",
    "114:edb465624291", "115:8f434346648f", "116:ceb31d4697a6", "135:039058c6f2c0", "146:e3b0c44298fc",
    ];

    /// A released message is sent as it was, and every kind either side knows has a sample here.
    #[test]
    fn the_wire_stays_as_released() {
        let wire = |l: Vec<(u8, Vec<u8>)>| l.iter().map(|(k, p)| wire_of(*k, p)).collect::<Vec<_>>();
        let agent: Vec<(u8, Vec<u8>)> = agent_samples().iter().map(ToAgent::encode).collect();
        let client: Vec<(u8, Vec<u8>)> = client_samples().iter().map(ToClient::encode).collect();
        let (now_a, now_c) = (wire(agent.clone()), wire(client.clone()));
        let changed: Vec<&&str> = RELEASED_AGENT.iter().filter(|r| !now_a.iter().any(|n| n == **r)).chain(RELEASED_CLIENT.iter().filter(|r| !now_c.iter().any(|n| n == **r))).collect();
        assert!(changed.is_empty(), "released messages sent otherwise now: {changed:?}");
        let known = |ok: &dyn Fn(u8) -> bool| (0..=255u8).filter(|k| ok(*k)).collect::<Vec<_>>();
        let a_known = known(&|k| ToAgent::decode(k, &[]).map_or_else(|e| !is_unknown(&e), |_| true));
        let c_known = known(&|k| ToClient::decode(k, &[]).map_or_else(|e| !is_unknown(&e), |_| true));
        let a_missing: Vec<u8> = a_known.into_iter().filter(|k| !agent.iter().any(|(s, _)| s == k)).collect();
        let c_missing: Vec<u8> = c_known.into_iter().filter(|k| !client.iter().any(|(s, _)| s == k)).collect();
        assert!(a_missing.is_empty() && c_missing.is_empty(), "kinds with no sample: to the agent {a_missing:?}, to the viewer {c_missing:?}");
    }

    #[test]
    fn roundtrip() {
        for m in client_samples() {
            let (k, p) = m.encode();
            if let ToClient::Frame(f) = &m {
                assert_eq!(f.payload_size(), p.len());
            }
            assert_eq!(ToClient::decode(k, &p).unwrap(), m);
        }
        for m in agent_samples() {
            let (k, p) = m.encode();
            assert_eq!(ToAgent::decode(k, &p).unwrap(), m);
        }
        // An older agent's list of screens, without their places or what it added, still reads;
        // its places are unknown and it added none.
        let list = vec![MonitorInfo { name: "DP-1".into(), w: 2560, h: 1440, primary: true, at: Some((0, 0)), added: true }];
        let (k, p) = ToClient::Monitors { list, current: 0 }.encode();
        match ToClient::decode(k, &p[..p.len() - 1]).unwrap() {
            ToClient::Monitors { list, .. } => assert_eq!((list[0].at, list[0].added), (Some((0, 0)), false)),
            m => panic!("{m:?}"),
        }
        match ToClient::decode(k, &p[..p.len() - 10]).unwrap() {
            ToClient::Monitors { list, .. } => assert_eq!((list.len(), list[0].w, list[0].at), (1, 2560, None)),
            m => panic!("{m:?}"),
        }
        // A picture no screen sends is refused before anything is allocated for it.
        let huge =ToClient::Frame(Frame { id: 1, w: 65535, h: 65535, mode: Mode::Mono, moves: vec![], palette: None, tiles: vec![], video: None });
        let (k, p) = huge.encode();
        assert!(ToClient::decode(k, &p).is_err());
        let wide = ToClient::Frame(Frame { id: 1, w: 15360, h: 2160, mode: Mode::Mono, moves: vec![], palette: None, tiles: vec![], video: None });
        let (k, p) = wide.encode();
        assert!(ToClient::decode(k, &p).is_ok(), "four 4K screens side by side");
        let f = ToClient::Frame(Frame {
            id: 9,
            w: 64,
            h: 32,
            mode: Mode::Mono,
            moves: vec![Move { x: 0, y: 10, w: 64, h: 15, dy: -3, dx: 0 }],
            palette: None,
            tiles: vec![Tile { x: 1, y: 2, w: 3, h: 4, data: vec![1, 2] }],
            video: Some(Tile { x: 0, y: 0, w: 16, h: 16, data: vec![0, 0, 1] }),
        });
        let mut wire = Vec::new();
        let (k, p) = f.encode();
        write_msg(&mut wire, k, &p).unwrap();
        let (k, p) = read_msg(&mut wire.as_slice()).unwrap().unwrap();
        assert_eq!(ToClient::decode(k, &p).unwrap(), f);
        // Text moved along its line, beside a scroll; a source off the picture is refused.
        let sideways = |dx| {
            ToClient::Frame(Frame {
                id: 11,
                w: 64,
                h: 32,
                mode: Mode::Color256,
                moves: vec![Move { x: 0, y: 10, w: 64, h: 15, dy: -3, dx: 0 }, Move { x: 9, y: 2, w: 40, h: 6, dy: 0, dx }],
                palette: None,
                tiles: vec![],
                video: None,
            })
        };
        for dx in [9, -15] {
            let (k, p) = sideways(dx).encode();
            assert_eq!(ToClient::decode(k, &p).unwrap(), sideways(dx));
        }
        for dx in [10, -16] {
            let (k, p) = sideways(dx).encode();
            assert!(ToClient::decode(k, &p).is_err(), "{dx}");
        }
        let f = ToClient::Frame(Frame {
            id: 10,
            w: 64,
            h: 32,
            mode: Mode::True,
            moves: vec![],
            palette: Some((true, vec![(0, [255, 255, 255]), (7, [0, 0, 0])])),
            tiles: vec![Tile { x: 0, y: 0, w: 2, h: 1, data: vec![1, 0, 1] }],
            video: None,
        });
        let (k, p) = f.encode();
        assert_eq!(ToClient::decode(k, &p).unwrap(), f);
        // Slots past 255 in two bytes.
        let wide = ToClient::Frame(Frame { id: 12, w: 8, h: 8, mode: Mode::True, moves: vec![], palette: Some((false, vec![(3, [1, 2, 3]), (4000, [9, 8, 7])])), tiles: vec![], video: None });
        let (k, p) = wide.encode();
        assert_eq!(ToClient::decode(k, &p).unwrap(), wide);
        // An older viewer's settings, without the forms it reads.
        let (k, mut p) = ToAgent::Settings(Settings { view_w: 9, view_h: 9, scale: 100, mode: Mode::True, fps: 5, formats: 0 }).encode();
        p.pop();
        assert!(matches!(ToAgent::decode(k, &p).unwrap(), ToAgent::Settings(Settings { formats: 0, .. })));
    }

    #[test]
    fn damaged_messages_are_refused_without_a_panic() {
        // The same damage on every run.
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as usize
        };
        let frame = ToClient::Frame(Frame {
            id: 9,
            w: 64,
            h: 32,
            mode: Mode::True,
            moves: vec![Move { x: 0, y: 10, w: 64, h: 15, dy: -3, dx: 0 }, Move { x: 9, y: 2, w: 40, h: 6, dy: 0, dx: 4 }],
            palette: Some((true, vec![(0, [255, 255, 255]), (4000, [9, 8, 7])])),
            tiles: vec![Tile { x: 1, y: 2, w: 3, h: 4, data: vec![1, 2] }],
            video: Some(Tile { x: 0, y: 0, w: 16, h: 16, data: vec![0, 0, 1] }),
        });
        let mut wires: Vec<(bool, u8, Vec<u8>)> = agent_samples().iter().map(|m| (true, m.encode())).map(|(a, (k, p))| (a, k, p)).collect();
        wires.extend(client_samples().into_iter().chain([frame]).map(|m| (false, m.encode())).map(|(a, (k, p))| (a, k, p)));
        let rounds = std::env::var("SSHREMOTE_DAMAGE_ROUNDS").ok().and_then(|n| n.parse().ok()).unwrap_or(300);
        for (agent, k, p) in &wires {
            for _ in 0..rounds {
                let mut d = p.clone();
                for _ in 0..1 + next() % 3 {
                    let at = next() % (d.len() + 1);
                    match next() % 4 {
                        0 => d.truncate(at),
                        1 if at < d.len() => d[at] = next() as u8,
                        2 => d.insert(at, next() as u8),
                        _ if at + 4 <= d.len() => d[at..at + 4].copy_from_slice(&((next() as u32) >> (next() % 32)).to_le_bytes()),
                        _ => {}
                    }
                }
                let _ = if *agent { ToAgent::decode(*k, &d).map(drop) } else { ToClient::decode(*k, &d).map(drop) };
            }
        }
        for k in 0..=255u8 {
            for n in 0..48 {
                let d: Vec<u8> = (0..n).map(|_| next() as u8).collect();
                let _ = ToAgent::decode(k, &d);
                let _ = ToClient::decode(k, &d);
            }
        }
    }

    #[test]
    fn cut_header_is_an_error() {
        assert!(read_msg(&mut [].as_slice()).unwrap().is_none());
        let e = read_msg(&mut [7u8, 1].as_slice()).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::UnexpectedEof);
    }
}
