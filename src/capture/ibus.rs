//! Text no key of the keyboard layout makes (Korean, accented letters, emoji), typed through IBus,
//! the input method GNOME always runs: what it gives goes wherever one types, a terminal too,
//! where a paste would need keys of its own.
//!
//! It is given as IBus's emoji panel gives what is picked in it, under that panel's name, taken
//! over while text comes and then given back: the engine in use, and the language it is in, stay.
//! A process of its own holds the name, and gives it back whatever becomes of the agent.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use zbus::address::transport::{Transport, UnixSocket};
use zbus::export::serde::Serialize;
use zbus::message::{Flags, Type};
use zbus::wire::serialized::{Context, Data};
use zbus::wire::{DynamicDeserialize, DynamicType, Endian, StructureBuilder};
use zbus::{Address, Message, OwnedObjectPath, OwnedVariant, Variant};

const BUS: &str = "org.freedesktop.IBus";
const DBUS: &str = "org.freedesktop.DBus";
const EMOJI: &str = "org.freedesktop.IBus.Panel.Extension.Emoji";
/// The context IBus makes for itself as it starts, before any program's: it has the focus while no
/// text field does, and what it is given goes nowhere.
const NOBODY: &str = "/org/freedesktop/IBus/InputContext_1";
/// How long IBus may take to answer.
const WITHIN: Duration = Duration::from_secs(1);
/// The same for the first answers of one that did not answer last time.
const HURRY: Duration = Duration::from_millis(250);
/// How long IBus may say a text arrived after: all input waits for that, keeping its order.
const CONFIRM: Duration = Duration::from_secs(5);
/// How long the name is held after the last text: the panel, made anew each time it gets it back,
/// keeps some memory each time (about 5 KB), and each connection that ends is a moment IBus can
/// trip over (below).
const HOLD: Duration = Duration::from_secs(30);
/// Whether IBus let the time for an answer pass (the text in hand).
static SLOW: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether a read ended for want of time, not because the connection did.
fn timed_out(e: &std::io::Error) -> bool {
    matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut)
}

/// How long IBus says nothing more before a connection ends.
const QUIET: Duration = Duration::from_millis(100);

/// What the process is called by (`run`).
pub const FLAG: &str = "--type-through-ibus";

/// What became of text given to IBus.
#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Given {
    /// Typed into the text field that has the focus.
    Typed,
    /// IBus knows of no text field with the focus.
    NoField,
    /// The same, from an IBus that has not typed anything here yet: one started again (after it
    /// aborted) knows of the desktop's text field only once a key has gone through it.
    NotYet,
    /// Not taken so (no IBus here, or it does not answer).
    Not,
    /// IBus did not answer in time (only between this and the process that asks it).
    Stuck,
    /// Given to IBus, which was late to say it arrived (the same).
    Unsure,
}

/// `text` typed into the text field that has the focus. `key_can_follow`: whether the one asking
/// can give the key `NotYet` asks for now (said once, so not where it would go unanswered).
/// `key_held`: a key is down there (as `KEYS_DOWN` says too), whose going up should not wait long.
pub fn type_text(text: &str, key_can_follow: bool, key_held: bool) -> Given {
    // No IBus here (another input method, or none).
    let Some(at) = address().map(|a| a.to_string()) else {
        return Given::Not;
    };
    static HOLDER: Mutex<Holder> = Mutex::new(Holder { child: None, stuck: None, typed_at: None, slow: None });
    let mut h = HOLDER.lock().unwrap_or_else(|e| e.into_inner());
    // One that did not answer is left alone for a moment (a text in several parts would wait for
    // it at each), then asked with little patience, so it is used again as soon as it answers;
    // with all of it now and then, for one that is only slow.
    let stuck = h.stuck.as_ref().filter(|(stuck, ..)| *stuck == at).map(|(_, since, waited)| (since.elapsed(), *waited));
    if stuck.is_some_and(|(since, _)| since < WITHIN) {
        return Given::Not;
    }
    let hurried = stuck.is_some_and(|(_, waited)| waited.elapsed() < WITHIN * 10);
    // When it was last waited for in full, if this is not it.
    let waited = stuck.filter(|_| hurried).map_or_else(Instant::now, |(_, waited)| waited);
    // Once more if the one there just went, as it had been idle long enough.
    for _ in 0..2 {
        let since = Instant::now();
        let short = key_held || super::KEYS_DOWN.load(std::sync::atomic::Ordering::Relaxed) || h.slow.as_ref().is_some_and(|(slow, until)| *slow == at && Instant::now() < *until);
        let answer = h.ask(text, hurried as u8 | (short as u8) << 1);
        // The IBus that answered, if it is still the one: it may have started over meanwhile.
        let now = address().map(|a| a.to_string()).filter(|now| *now == at);
        match answer {
            // Said once for each IBus (a new one listens at another address).
            Some(Given::NoField) if key_can_follow && (now.is_none() || h.typed_at != now) => {
                h.stuck = None;
                h.typed_at = address().map(|a| a.to_string());
                return Given::NotYet;
            }
            Some(Given::Stuck) => {
                h.stuck = now.map(|at| (at, Instant::now(), waited));
                return Given::Not;
            }
            // Taken as typed: another way could type it twice, or ahead of it.
            // (Waited for in full once: for a while, the next ones wait less.)
            Some(Given::Unsure) => {
                if !short {
                    h.slow = now.clone().map(|at| (at, Instant::now() + WITHIN * 10));
                }
                h.typed_at = now;
                return Given::Typed;
            }
            Some(given) => {
                h.stuck = None;
                if given == Given::Typed {
                    h.slow = None;
                    h.typed_at = now;
                }
                return given;
            }
            // The same for the process that asks it.
            None if since.elapsed() > WITHIN => {
                h.stuck = now.map(|at| (at, Instant::now(), waited));
                return Given::Not;
            }
            None => {}
        }
    }
    Given::Not
}

/// The process holding the name, as the agent knows it.
struct Holder {
    child: Option<Child>,
    /// The IBus that did not answer, when, and when it was last waited for in full.
    stuck: Option<(String, Instant, Instant)>,
    /// The address of the IBus that typed here, or was given its chance to.
    typed_at: Option<String>,
    /// The IBus late to say a text arrived, and until when it is waited for no longer than `WITHIN`.
    slow: Option<(String, Instant)>,
}

impl Holder {
    /// What the process there did with `text`; None if it is gone or does not answer. `how`: 1, an
    /// IBus that is not answering is not waited for; 2, nor long for it to say the text arrived.
    fn ask(&mut self, text: &str, how: u8) -> Option<Given> {
        let answer = self.talk(text, how);
        if answer.is_none()
            && let Some(mut c) = self.child.take()
        {
            let _ = c.kill();
            let _ = c.wait();
        }
        answer
    }

    fn talk(&mut self, text: &str, how: u8) -> Option<Given> {
        // One that ended by itself (none came for a while) is let go of, and one started anew.
        match self.child.as_mut().map(Child::try_wait) {
            Some(Ok(Some(_))) => self.child = None,
            Some(Err(_)) => self.let_go(),
            _ => {}
        }
        if self.child.is_none() {
            // This program once more (also one replaced meanwhile by an update).
            self.child = Command::new("/proc/self/exe").arg(FLAG).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok();
        }
        let child = self.child.as_mut()?;
        let (stdin, stdout) = (child.stdin.as_mut()?, child.stdout.as_mut()?);
        // Given to IBus by then or not at all: the wait below ends soon after.
        let by = clock() + (WITHIN * 2).as_millis() as u64;
        stdin.write_all(&[&[how][..], &by.to_le_bytes(), &(text.len() as u32).to_le_bytes(), text.as_bytes()].concat()).ok()?;
        // Taking the name may wait for another agent's process to give it back.
        if !ready(stdout.as_raw_fd(), WITHIN * 3) {
            // Not killed mid-request (IBus may abort over that); past `by` it types nothing.
            self.let_go();
            return None;
        }
        let mut answer = [0];
        stdout.read_exact(&mut answer).ok()?;
        // The text is on its way to IBus from here: whatever becomes of the answer, no other way
        // may type it too.
        while answer[0] == GOING {
            if !ready(stdout.as_raw_fd(), if how & 2 == 0 { CONFIRM } else { WITHIN } + WITHIN * 2) || stdout.read_exact(&mut answer).is_err() {
                // Left to end by itself (an answer of its would be taken for the next text's).
                self.let_go();
                return Some(Given::Unsure);
            }
        }
        Some(match answer[0] {
            1 => Given::Typed,
            3 => Given::Unsure,
            2 => Given::NoField,
            4 => Given::Stuck,
            // (Too late for this text alone: 6.)
            _ => Given::Not,
        })
    }

    /// The process left to end by itself, as it does once nothing more comes.
    fn let_go(&mut self) {
        if let Some(mut c) = self.child.take() {
            drop((c.stdin.take(), c.stdout.take()));
            std::thread::spawn(move || c.wait());
        }
    }
}

/// The time in milliseconds, by a clock this and the process it starts share.
fn clock() -> u64 {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: one timespec, as said.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t) };
    t.tv_sec as u64 * 1000 + t.tv_nsec as u64 / 1_000_000
}

/// Whether something can be read from `fd` within `within`.
fn ready(fd: i32, within: Duration) -> bool {
    let mut p = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
    // SAFETY: one pollfd, as said.
    unsafe { libc::poll(&mut p, 1, within.as_millis() as i32) > 0 }
}

/// What the process says first as it gives a text to IBus (the agent's wait for the answer may end
/// before IBus has said it arrived).
const GOING: u8 = 5;

/// The process that does it: texts in (each a byte, 1 whether an IBus not there yet is asked in a
/// hurry and 2 whether it is waited for only shortly to say a text arrived, eight bytes, the time
/// by `clock` after which the text is no longer to be given, its length, four bytes, then the
/// text), an answer out for each (1 typed, 2 no text field has the focus, 3 given but IBus did not
/// say it arrived, 4 IBus did not answer, 6 IBus took too long before the text could be given, 0
/// not; `GOING` before it once the text is being given); it ends once none came for a while, or
/// the agent is gone.
pub fn run() -> Result<(), String> {
    // SAFETY: what ends the agent, or stops its service, lets this give the name back.
    unsafe {
        libc::setsid();
        for s in [libc::SIGTERM, libc::SIGHUP, libc::SIGINT, libc::SIGPIPE] {
            libc::signal(s, libc::SIG_IGN);
        }
    }
    let mut at: Option<Address> = None;
    let mut panel: Option<Line> = None;
    let (mut input, mut output) = (std::io::stdin().lock(), std::io::stdout().lock());
    while ready(0, HOLD) {
        let mut head = [0; 13];
        if input.read_exact(&mut head).is_err() {
            break;
        }
        let patience = if head[0] & 1 == 0 { WITHIN } else { HURRY };
        let confirm = if head[0] & 2 == 0 { CONFIRM } else { WITHIN };
        let by = u64::from_le_bytes(head[1..9].try_into().expect("eight bytes"));
        let mut text = vec![0; u32::from_le_bytes(head[9..].try_into().expect("four bytes")) as usize];
        input.read_exact(&mut text).map_err(|e| e.to_string())?;
        let text = String::from_utf8_lossy(&text);
        let mut done = None;
        let began = Instant::now();
        SLOW.store(false, std::sync::atomic::Ordering::Relaxed);
        let (mut sent, mut gone, mut said) = (Sent::No, None, false);
        for _ in 0..2 {
            if panel.is_none() {
                at = address();
                panel = at.as_ref().and_then(|at| Line::panel(at, patience));
            }
            // Said within the agent's wait, or the text is not given: the agent has it typed
            // another way once that wait is over.
            let mut going = || {
                said = clock() < by && output.write_all(&[GOING]).and_then(|_| output.flush()).is_ok();
                said
            };
            done = panel.as_mut().and_then(|p| p.give(&text, &mut sent, &mut going, confirm));
            // (Too late is not the panel's failing: it is kept for the next text.)
            if done.is_some() || sent == Sent::Late {
                break;
            }
            // One that failed is given up: it may no longer be the panel.
            gone = panel.take();
            // Once more only for another IBus, in the agent's wait, the one gone not given it.
            if said || sent != Sent::No || began.elapsed() > WITHIN || address().map(|a| a.to_string()) == at.as_ref().map(|a| a.to_string()) {
                break;
            }
            if let Some(p) = gone.take() {
                p.give_back();
            }
            // What the one gone was slow over says nothing of the other.
            SLOW.store(false, std::sync::atomic::Ordering::Relaxed);
        }
        let slow = SLOW.load(std::sync::atomic::Ordering::Relaxed);
        let answer = match done {
            Some(true) => 1,
            Some(false) => 2,
            // (A connection that ended instead says nothing arrived: typed another way.)
            None if sent == Sent::Unanswered && slow => 3,
            None if sent == Sent::Late => 6,
            None if sent == Sent::No && slow => 4,
            None => 0,
        };
        let told = output.write_all(&[answer]).and_then(|_| output.flush());
        // The name goes back after the answer: a slow IBus takes its time over it.
        if let Some(p) = gone {
            p.give_back();
        }
        if told.is_err() {
            break;
        }
    }
    if let Some(p) = panel {
        p.give_back();
    }
    Ok(())
}

/// Whether a text went to IBus, and whether IBus then said whose it took it for.
#[derive(PartialEq, Clone, Copy)]
enum Sent {
    No,
    /// Held back: IBus took so long before it that the one waiting may have stopped.
    Late,
    Unanswered,
    Answered,
}

/// A connection to IBus's bus. (Not zbus's own: that says its whole greeting at once, and GLib's
/// server, which IBus is, loses what comes along with the first line of it.)
struct Line(UnixStream, String, Duration);

/// A connection to IBus's socket at once or none: a hung IBus's full queue would block for good.
fn connect(path: &UnixSocket) -> Option<UnixStream> {
    use std::os::unix::ffi::OsStrExt;
    let at = match path {
        UnixSocket::File(path) => socket2::SockAddr::unix(path).ok()?,
        UnixSocket::Abstract(name) => socket2::SockAddr::unix(std::ffi::OsStr::from_bytes(&[&[0u8][..], name.as_encoded_bytes()].concat())).ok()?,
        _ => return None,
    };
    let s = socket2::Socket::new(socket2::Domain::UNIX, socket2::Type::STREAM, None).ok()?;
    s.set_nonblocking(true).ok()?;
    if let Err(e) = s.connect(&at) {
        SLOW.store(e.kind() == std::io::ErrorKind::WouldBlock, std::sync::atomic::Ordering::Relaxed);
        return None;
    }
    s.set_nonblocking(false).ok()?;
    Some(s.into())
}

impl Line {
    /// `patience`: how long it may take over each answer until it has given a text.
    fn open(address: &Address, patience: Duration) -> Option<Line> {
        let Transport::Unix(unix) = address.transport() else { return None };
        let mut stream = connect(unix.path())?;
        stream.set_read_timeout(Some(patience)).ok()?;
        stream.set_write_timeout(Some(WITHIN)).ok()?;
        let uid = unsafe { libc::getuid() }.to_string();
        stream.write_all(format!("\0AUTH EXTERNAL {}\r\n", crate::sys::hex(uid.as_bytes())).as_bytes()).ok()?;
        let mut answer = Vec::new();
        while !answer.ends_with(b"\r\n") && answer.len() < 256 {
            let mut b = [0];
            // (A daemon that hangs still lets a connection be made.)
            stream.read_exact(&mut b).inspect_err(|e| SLOW.store(timed_out(e), std::sync::atomic::Ordering::Relaxed)).ok()?;
            answer.push(b[0]);
        }
        if !answer.starts_with(b"OK") {
            return None;
        }
        stream.write_all(b"BEGIN\r\n").ok()?;
        let mut line = Line(stream, String::new(), patience);
        line.1 = line.name("Hello", &())?;
        Some(line)
    }

    /// A connection under the panel's name, taken from the panel that has it (there is one, to get
    /// it back: IBus would go on telling a panel of the focus as it ends, which can crash it).
    fn panel(address: &Address, patience: Duration) -> Option<Line> {
        let mut line = Line::open(address, patience)?;
        line.name::<String>("GetNameOwner", &(EMOJI,))?;
        let until = Instant::now() + patience;
        // In its place (2) or not at all (4); 1 says it was. Another agent's may hold it a moment.
        while line.name::<u32>("RequestName", &(EMOJI, 2u32 | 4))? != 1 {
            if Instant::now() > until {
                // Held by another agent's: left alone a moment, as an IBus that does not answer.
                SLOW.store(true, std::sync::atomic::Ordering::Relaxed);
                return None;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        // IBus says so before it listens to this as the panel; whatever is asked next is answered
        // after it does.
        line.name::<String>("GetNameOwner", &(EMOJI,))?;
        Some(line)
    }

    /// `text` given to the text field that has the focus: whether there is one; None if IBus did not
    /// pass it on as this one's.
    fn give(&mut self, text: &str, sent: &mut Sent, going: &mut dyn FnMut() -> bool, confirm: Duration) -> Option<bool> {
        let field: OwnedVariant = self.call(BUS, "/org/freedesktop/IBus", "org.freedesktop.DBus.Properties", "Get", &(BUS, "CurrentInputContext"))?;
        // It answers: from here it has the time any does.
        self.2 = WITHIN;
        if OwnedObjectPath::try_from(field).ok()?.as_str() == NOBODY {
            return Some(false);
        }
        let path = "/org/freedesktop/IBus/Panel/Extension/Emoji";
        let text = ibus_text(text)?;
        if !going() {
            *sent = Sent::Late;
            return None;
        }
        self.send(&Message::signal(path, "org.freedesktop.IBus.Panel", "CommitText").build(&(text,)).ok()?)?;
        *sent = Sent::Unanswered;
        // Answered after IBus has passed the text on, and still this one's.
        self.2 = confirm;
        let owner: Option<String> = self.name("GetNameOwner", &(EMOJI,));
        self.2 = WITHIN;
        let owner = owner?;
        *sent = Sent::Answered;
        (owner == self.1).then_some(true)
    }

    /// The panel's name given back; answered once IBus is done with this connection.
    fn give_back(mut self) {
        self.name::<u32>("ReleaseName", &(EMOJI,));
    }

    /// What IBus still says, heard out (method calls answered) until it has been quiet a moment.
    fn hear_out(&mut self) {
        if self.0.set_read_timeout(Some(QUIET)).is_err() {
            return;
        }
        let until = Instant::now() + WITHIN;
        while Instant::now() < until
            && let Ok(got) = self.next()
        {
            if got.message_type() == Type::MethodCall && !got.primary_header().flags().contains(Flags::NO_REPLY_EXPECTED) {
                let Ok(answer) = Message::method_return(&got.header()).build(&()) else { break };
                if self.send(&answer).is_none() {
                    break;
                }
            }
        }
    }

    /// What the bus itself is asked of names.
    fn name<R: for<'d> DynamicDeserialize<'d>>(&mut self, method: &str, body: &(impl Serialize + DynamicType)) -> Option<R> {
        self.call(DBUS, "/org/freedesktop/DBus", DBUS, method, body)
    }

    /// A method called, and its answer; what IBus asks of the panel meanwhile is answered.
    fn call<R: for<'d> DynamicDeserialize<'d>>(&mut self, to: &str, path: &str, interface: &str, method: &str, body: &(impl Serialize + DynamicType)) -> Option<R> {
        let m = Message::method_call(path, method).destination(to).interface(interface).build(body).ok()?;
        self.send(&m)?;
        let until = Instant::now() + self.2;
        loop {
            // Each wait within what is left: IBus may say other things meanwhile.
            let wait = until.saturating_duration_since(Instant::now());
            if wait.is_zero() || self.0.set_read_timeout(Some(wait)).is_err() {
                break;
            }
            let got = match self.next() {
                Ok(got) => got,
                // Nothing in time.
                Err(true) => break,
                Err(false) => return None,
            };
            match got.message_type() {
                Type::MethodCall if !got.primary_header().flags().contains(Flags::NO_REPLY_EXPECTED) => {
                    self.send(&Message::method_return(&got.header()).build(&()).ok()?)?;
                }
                t if got.header().reply_serial() == Some(m.primary_header().serial_num()) => {
                    return if t == Type::MethodReturn { got.body().deserialize().ok() } else { None };
                }
                _ => {}
            }
        }
        SLOW.store(true, std::sync::atomic::Ordering::Relaxed);
        None
    }

    fn send(&mut self, m: &Message) -> Option<()> {
        self.0.write_all(m.data().bytes()).ok()
    }

    /// What IBus says next; else whether that is for want of time (not a connection ended).
    fn next(&mut self) -> Result<Message, bool> {
        let mut bytes = vec![0; 16];
        self.0.read_exact(&mut bytes).map_err(|e| timed_out(&e))?;
        let little = bytes[0] == b'l';
        let number = |at: usize| {
            let b = bytes[at..at + 4].try_into().expect("four bytes");
            (if little { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) }) as usize
        };
        let whole = (16 + number(12)).next_multiple_of(8).checked_add(number(4)).filter(|n| *n <= 1 << 20).ok_or(false)?;
        bytes.resize(whole, 0);
        self.0.read_exact(&mut bytes[16..]).map_err(|e| timed_out(&e))?;
        let data = Data::new(bytes, Context::new(if little { Endian::Little } else { Endian::Big }, 0));
        // SAFETY: IBus's own bytes, checked as they are read (the texts in them when deserialized).
        unsafe { Message::from_bytes(data) }.map_err(|_| false)
    }
}

/// A connection ends only once IBus has nothing more on its way to or from it: ibus-daemon (1.5.29
/// to 1.5.32 at least) aborts when a connection's last messages are still being looked at as it
/// goes ("bus_dbus_impl_connection_filter_cb: assertion failed: (connection != NULL)").
impl Drop for Line {
    fn drop(&mut self) {
        self.hear_out();
    }
}

/// An IBus object as it goes over its bus: what it is, what is attached to it (nothing), its fields.
fn object(kind: &'static str, fields: Vec<Variant<'static>>) -> Option<Variant<'static>> {
    let nothing: HashMap<String, Variant<'static>> = HashMap::new();
    let start = StructureBuilder::new().append_field(kind.into()).append_field(nothing.into());
    fields.into_iter().fold(start, StructureBuilder::append_field).build().ok().map(Variant::from)
}

fn ibus_text(text: &str) -> Option<Variant<'static>> {
    let plain = object("IBusAttrList", vec![Vec::<Variant<'static>>::new().into()])?;
    object("IBusText", vec![text.to_string().into(), Variant::Variant(Box::new(plain))])
}

/// Where this desktop session's IBus listens.
fn address() -> Option<Address> {
    if let Ok(a) = std::env::var("IBUS_ADDRESS") {
        return a.parse().ok();
    }
    let files = match std::env::var_os("IBUS_ADDRESS_FILE") {
        Some(f) => vec![PathBuf::from(f)],
        None => {
            let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
            let machine = ["/var/lib/dbus/machine-id", "/etc/machine-id"].iter().find_map(|f| std::fs::read_to_string(f).ok())?;
            let at = |display: String| config.join("ibus/bus").join(format!("{}-{display}", machine.trim()));
            // A Wayland session's name may still be in a service's environment after an X11
            // session took its place (or the other way): the file whose IBus still runs.
            let mut files: Vec<PathBuf> = std::env::var("WAYLAND_DISPLAY").map(|w| at(format!("unix-{w}"))).into_iter().collect();
            files.push(at(x_display(&std::env::var("DISPLAY").unwrap_or_default())));
            files
        }
    };
    let file = files.iter().filter_map(|f| std::fs::read_to_string(f).ok()).find(|f| still_runs(f))?;
    said_address(&file)
}

/// Whether the IBus that wrote an address file still runs (as far as the file says which).
fn still_runs(file: &str) -> bool {
    file.lines()
        .find_map(|l| l.strip_prefix("IBUS_DAEMON_PID="))
        .and_then(|p| p.trim().parse::<u32>().ok())
        .is_none_or(|pid| {
            let said = |what: &str| std::fs::read(format!("/proc/{pid}/{what}")).map(|b| String::from_utf8_lossy(&b).into_owned());
            let program = std::fs::read_link(format!("/proc/{pid}/exe")).map(|p| p.to_string_lossy().into_owned());
            match (said("cmdline"), said("comm"), program) {
                // Nothing to tell it by: one that runs is taken.
                (Err(_), Err(_), Err(_)) => std::path::Path::new(&format!("/proc/{pid}")).exists(),
                // The program itself, or the one a loader or wrapper names among its arguments.
                (line, name, program) => {
                    let mut words = line.iter().flat_map(|l| l.split('\0'));
                    let own = words.next().into_iter().chain(name.iter().map(String::as_str)).chain(program.iter().map(String::as_str));
                    own.into_iter().any(|p| is_ibus(p, true)) || words.any(|p| is_ibus(p, false))
                }
            }
        })
}

/// Whether a program of this name or path is IBus: `own`, the process's own name, may go on
/// ("ibus-daemon.real"); among arguments only the name itself or a wrapper's (".ibus-daemon-wrapped").
fn is_ibus(program: &str, own: bool) -> bool {
    use std::os::unix::fs::PermissionsExt;
    // An argument that only begins so must be a program, not a file about IBus.
    let runs = || own || (program.starts_with('/') && std::fs::metadata(program).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0));
    program.trim().rsplit('/').next().is_some_and(|name| name == "ibus-daemon" || name.starts_with(".ibus-daemon") || (name.starts_with("ibus-daemon") && runs()))
}

/// An X display ("host:number.screen") as IBus names its address file after it: "host-number",
/// "unix" for no host.
fn x_display(display: &str) -> String {
    let (host, rest) = display.split_once(':').unwrap_or((display, "0"));
    let number = rest.split('.').next().unwrap_or_default();
    format!("{}-{number}", if host.is_empty() { "unix" } else { host })
}

/// The address in the file IBus writes for its clients.
fn said_address(file: &str) -> Option<Address> {
    file.lines().find_map(|l| l.strip_prefix("IBUS_ADDRESS="))?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_file_of_an_ibus_gone_is_passed_over() {
        let file = |pid: u32| format!("IBUS_ADDRESS=unix:path=/tmp/x\nIBUS_DAEMON_PID={pid}\n");
        assert!(!still_runs(&file(std::process::id())), "its number is another program's now");
        assert!(is_ibus("/usr/bin/ibus-daemon", false) && is_ibus("/nix/x/bin/.ibus-daemon-wrapped", false) && is_ibus(".ibus-daemon-wr\n", true) && is_ibus("ibus-daemon.rea\n", true));
        assert!(!is_ibus("/usr/libexec/ibus-x11", true) && !is_ibus("ibus-daemon.log", false) && !is_ibus("/home/x/ibus-daemon-fix/tail", true));
        assert!(!still_runs(&file(u32::MAX - 1)));
        assert!(still_runs("IBUS_ADDRESS=unix:path=/tmp/x\n"), "one that does not say is taken");
    }

    #[test]
    fn what_ibus_is_told_has_the_shape_it_reads() {
        assert_eq!(ibus_text("\u{d55c}\u{ae00}").unwrap().value_signature().to_string(), "(sa{sv}sv)");
    }

    #[test]
    fn the_file_is_named_after_the_x_display_as_ibus_names_it() {
        assert_eq!(x_display(":0"), "unix-0");
        assert_eq!(x_display(":1.0"), "unix-1");
        assert_eq!(x_display("box:2.1"), "box-2");
        assert_eq!(x_display(""), "unix-0");
    }

    #[test]
    fn the_address_is_read_from_the_file_ibus_writes() {
        let file = "# This file is created by ibus-daemon\nIBUS_ADDRESS=unix:abstract=/home/u/.cache/ibus/dbus-y7,guid=abbf2ef0ade383d40affc9596b0ec8f3\nIBUS_DAEMON_PID=1351\n";
        let Some(Transport::Unix(u)) = said_address(file).map(|a| a.transport().clone()) else { panic!("a socket") };
        assert!(matches!(u.path(), UnixSocket::Abstract(n) if n == "/home/u/.cache/ibus/dbus-y7"));
        assert!(said_address("IBUS_ADDRESS=\n").is_none());
        assert!(said_address("").is_none());
    }
}
