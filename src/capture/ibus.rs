//! Text no key of the keyboard layout makes (Korean, accented letters, emoji), typed through IBus,
//! the input method GNOME always runs: what it gives goes wherever one types, a terminal too,
//! where a paste would need keys of its own.
//!
//! Only the engine in use may give text, so this is the one in use for some 10 ms: an engine is
//! registered, set, gives the text and goes, and the one before is set again. IBus forgets the
//! engine in use as a registered one goes, whichever that is, so the one before is set again over
//! a second connection, once the first is seen to have ended. And it crashes as one goes that it is
//! only just taking (1.5.26 to 1.5.34), so a process of its own does all this, to its end, whatever
//! becomes of the agent meanwhile.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, Write};
use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::{SocketAddr, UnixStream};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};

use zbus::address::transport::{Transport, UnixSocket};
use zbus::message::{Flags, Type};
use zbus::wire::serialized::{Context, Data};
use zbus::wire::{Endian, StructureBuilder};
use zbus::{Address, Message, ObjectPath, OwnedObjectPath, OwnedVariant, Variant};

const BUS: &str = "org.freedesktop.IBus";
const PATH: &str = "/org/freedesktop/IBus";
const ENGINE: &str = "org.freedesktop.IBus.Engine";
const ENGINE_PATH: &str = "/org/freedesktop/IBus/Engine/SshRemote";
const DBUS: &str = "org.freedesktop.DBus";
const DBUS_PATH: &str = "/org/freedesktop/DBus";
/// The context IBus makes for itself as it starts, before any program's: it has the focus while no
/// text field does, and what it is given goes nowhere.
const NOBODY: &str = "/org/freedesktop/IBus/InputContext_1";
/// What this program's engine is called: always the same, as IBus keeps a note for each name.
const NAME: &str = "sshremote";
/// How long IBus may take to answer. It gives up on an engine of its own accord after 5 s.
const WITHIN: Duration = Duration::from_secs(6);
/// How long another agent of this program's may take to be done with it.
const TURN: Duration = Duration::from_secs(1);

/// What the process is called by (`run`).
pub const FLAG: &str = "--type-through-ibus";

/// `text` typed into the text field that has the focus; false where none takes it so.
pub fn type_text(text: &str) -> bool {
    // An IBus that does not answer is not asked again.
    static STUCK: AtomicBool = AtomicBool::new(false);
    if STUCK.load(Relaxed) {
        return false;
    }
    let since = Instant::now();
    let done = apart(text).unwrap_or(false);
    STUCK.store(!done && since.elapsed() > TURN * 2, Relaxed);
    done
}

/// This program once more (also one replaced meanwhile by an update), given `text`.
fn apart(text: &str) -> Option<bool> {
    let mut p = Command::new("/proc/self/exe").arg(FLAG).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().ok()?;
    let given = p.stdin.take()?.write_all(text.as_bytes());
    Some(p.wait().ok()?.success() && given.is_ok())
}

/// The process that does it: whether the text it reads was typed.
pub fn run() -> Result<(), String> {
    // SAFETY: what ends the agent, or stops its service, lets this come to its end.
    unsafe {
        libc::setsid();
        for s in [libc::SIGTERM, libc::SIGHUP, libc::SIGINT] {
            libc::signal(s, libc::SIG_IGN);
        }
    }
    let mut text = String::new();
    std::io::stdin().read_to_string(&mut text).map_err(|e| e.to_string())?;
    if text.is_empty() {
        return Ok(());
    }
    let address = address().ok_or("no IBus here")?;
    // Two engines at once would each take the other's for the one to set again.
    let mut held = Held::take().ok_or("another is at it")?;
    match typed(&address, &text, &mut held) {
        Some(true) => Ok(()),
        Some(false) => Err("nothing here takes text so".into()),
        None => Err("IBus did not do it".into()),
    }
}

fn typed(address: &Address, text: &str, held: &mut Held) -> Option<bool> {
    let mut bus = Line::open(address)?;
    let field = bus.property("CurrentInputContext")?;
    if OwnedObjectPath::try_from(field).ok()?.as_str() == NOBODY {
        return Some(false);
    }
    // None in use: one killed in the middle of this left it so.
    let Some(mut before) = bus.engine().or_else(|| held.left()).filter(|e| starts_with_letters(e)) else { return Some(false) };
    held.leave(Some(&before));
    let mut ours = Line::open(address)?;
    let given = ours.give(text);
    // Answered once the text is through. The person there may have chosen another meanwhile.
    if let Some(now) = ours.engine().filter(|now| now != NAME) {
        before = now;
    }
    // Set before this engine goes, and that one seen to be done with ("Destroy", the last it is
    // sent): IBus may crash sending anything (a key, where the cursor is) over a connection that
    // ends.
    bus.set(&before);
    let until = Instant::now() + WITHIN;
    while ours.engine().is_some() && ours.made > ours.gone && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(1));
    }
    let name = std::mem::take(&mut ours.name);
    drop(ours);
    let until = Instant::now() + TURN;
    while bus.knows(&name) && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(1));
    }
    if bus.set(&before) {
        held.leave(None);
    }
    Some(given.is_some())
}

/// Whether engine `name` types the keys' own letters when it is set again, as it starts anew then: a
/// keyboard layout, and the Hangul one unless it was told otherwise. One that starts with its own
/// language (Pinyin, Anthy) would take the letters that follow for that.
fn starts_with_letters(name: &str) -> bool {
    let hangul_first = || {
        let out = Command::new("gsettings").args(["get", "org.freedesktop.ibus.engine.hangul", "initial-input-mode"]).output();
        out.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("hangul"))
    };
    name.starts_with("xkb:") || name == "hangul" && !hangul_first()
}

/// A connection to IBus's bus. (Not zbus's own: that says its whole greeting at once, and GLib's
/// server, which IBus is, loses what comes along with the first line of it.)
struct Line {
    stream: UnixStream,
    /// What the bus calls it.
    name: String,
    /// How many engines IBus had it make, and is done with.
    made: u32,
    gone: u32,
}

impl Line {
    fn open(address: &Address) -> Option<Line> {
        let Transport::Unix(unix) = address.transport() else { return None };
        let stream = match unix.path() {
            UnixSocket::File(path) => UnixStream::connect(path),
            UnixSocket::Abstract(name) => UnixStream::connect_addr(&SocketAddr::from_abstract_name(name.as_encoded_bytes()).ok()?),
            _ => return None,
        }
        .ok()?;
        stream.set_read_timeout(Some(WITHIN)).ok()?;
        stream.set_write_timeout(Some(WITHIN)).ok()?;
        let mut line = Line { stream, name: String::new(), made: 0, gone: 0 };
        let uid = unsafe { libc::getuid() }.to_string();
        line.stream.write_all(format!("\0AUTH EXTERNAL {}\r\n", crate::sys::hex(uid.as_bytes())).as_bytes()).ok()?;
        let mut answer = Vec::new();
        while !answer.ends_with(b"\r\n") && answer.len() < 256 {
            let mut b = [0];
            line.stream.read_exact(&mut b).ok()?;
            answer.push(b[0]);
        }
        if !answer.starts_with(b"OK") {
            return None;
        }
        line.stream.write_all(b"BEGIN\r\n").ok()?;
        line.name = line.call(DBUS, DBUS_PATH, DBUS, "Hello", &())?.body().deserialize().ok()?;
        Some(line)
    }

    /// Gives `text` as the engine in use.
    fn give(&mut self, text: &str) -> Option<()> {
        self.call(BUS, PATH, BUS, "RegisterComponent", &(component()?,))?;
        self.set(NAME).then_some(())?;
        let commit = Message::signal(ENGINE_PATH, ENGINE, "CommitText").build(&(ibus_text(text)?,)).ok()?;
        self.send(&commit)
    }

    /// Makes engine `name` the one in use.
    fn set(&mut self, name: &str) -> bool {
        self.call(BUS, PATH, BUS, "SetGlobalEngine", &(name,)).is_some()
    }

    /// The name of the engine in use.
    fn engine(&mut self) -> Option<String> {
        let desc = self.property("GlobalEngine")?;
        engine_name(&desc)
    }

    /// Whether the connection called `name` is still there.
    fn knows(&mut self, name: &str) -> bool {
        self.call(DBUS, DBUS_PATH, DBUS, "NameHasOwner", &(name,)).and_then(|m| m.body().deserialize().ok()).unwrap_or(false)
    }

    fn property(&mut self, name: &str) -> Option<OwnedVariant> {
        self.call(BUS, PATH, "org.freedesktop.DBus.Properties", "Get", &(BUS, name))?.body().deserialize().ok()
    }

    /// A method called, and its answer; what IBus asks of the engine meanwhile is answered.
    fn call<B>(&mut self, to: &str, path: &str, interface: &str, method: &str, body: &B) -> Option<Message>
    where
        B: zbus::export::serde::Serialize + zbus::DynamicType,
    {
        let m = Message::method_call(path, method).destination(to).interface(interface).build(body).ok()?;
        self.send(&m)?;
        let until = Instant::now() + WITHIN;
        while Instant::now() < until {
            let got = self.next()?;
            match got.message_type() {
                Type::MethodCall => self.answer(&got)?,
                t if got.header().reply_serial() == Some(m.primary_header().serial_num()) => return (t == Type::MethodReturn).then_some(got),
                _ => {}
            }
        }
        None
    }

    fn answer(&mut self, call: &Message) -> Option<()> {
        let header = call.header();
        match header.member().map(|m| m.as_str()) {
            Some("CreateEngine") => self.made += 1,
            Some("Destroy") => self.gone += 1,
            _ => {}
        }
        if header.primary().flags().contains(Flags::NO_REPLY_EXPECTED) {
            return Some(());
        }
        let m = Message::method_return(&header);
        let m = match header.member().map(|m| m.as_str()) {
            Some("CreateEngine") => m.build(&(ObjectPath::try_from(ENGINE_PATH).ok()?,)),
            // Keys go through as they come.
            Some("ProcessKeyEvent") => m.build(&(false,)),
            // Whether it wants to know more of the field (`FocusId`, `ActiveSurroundingText`).
            Some("Get") => m.build(&(Variant::from(false),)),
            Some("GetAll") => m.build(&(HashMap::<&str, Variant>::new(),)),
            _ => m.build(&()),
        };
        self.send(&m.ok()?)
    }

    fn send(&mut self, m: &Message) -> Option<()> {
        self.stream.write_all(m.data().bytes()).ok()
    }

    fn next(&mut self) -> Option<Message> {
        let mut bytes = vec![0; 16];
        self.stream.read_exact(&mut bytes).ok()?;
        let little = bytes[0] == b'l';
        let number = |at: usize| {
            let b = bytes[at..at + 4].try_into().expect("four bytes");
            (if little { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) }) as usize
        };
        let whole = (16 + number(12)).next_multiple_of(8).checked_add(number(4)).filter(|n| *n <= 1 << 20)?;
        bytes.resize(whole, 0);
        self.stream.read_exact(&mut bytes[16..]).ok()?;
        let data = Data::new(bytes, Context::new(if little { Endian::Little } else { Endian::Big }, 0));
        // SAFETY: IBus's own bytes, checked as they are read (the texts in them when deserialized).
        unsafe { Message::from_bytes(data) }.ok()
    }
}

/// An IBusEngineDesc's name: its third field, after what it is and what is attached to it.
fn engine_name(v: &Variant<'_>) -> Option<String> {
    match v {
        Variant::Variant(v) => engine_name(v),
        Variant::Structure(s) => match s.fields().get(2) {
            Some(Variant::Str(name)) if !name.is_empty() => Some(name.to_string()),
            _ => None,
        },
        _ => None,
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

/// A component of one engine, which leaves the keyboard layout as it is.
fn component() -> Option<Variant<'static>> {
    let s = |v: &str| Variant::from(v.to_string());
    // Name, long name, description, language, license, author, icon, layout, rank, hotkeys, symbol,
    // setup, layout variant, layout option, version, text domain, icon property.
    let mut desc: Vec<Variant<'static>> = [NAME, "SSH Remote", "", "", "", "", "", "default"].map(s).into();
    desc.push(0u32.into());
    desc.extend(["", "", "", "", "", "", "", ""].map(s));
    // Name, description, version, license, author, homepage, program, text domain, watched paths, engines.
    let mut c: Vec<Variant<'static>> = ["org.freedesktop.IBus.SshRemote", "SSH Remote", "", "", "", "", "", ""].map(s).into();
    c.push(Vec::<Variant<'static>>::new().into());
    c.push(vec![object("IBusEngineDesc", desc)?].into());
    object("IBusComponent", c)
}

/// Where this desktop session's IBus listens.
fn address() -> Option<Address> {
    if let Ok(a) = std::env::var("IBUS_ADDRESS") {
        return a.parse().ok();
    }
    let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    let machine = ["/etc/machine-id", "/var/lib/dbus/machine-id"].iter().find_map(|f| std::fs::read_to_string(f).ok())?;
    let display = std::env::var("WAYLAND_DISPLAY").unwrap_or_else(|_| "wayland-0".into());
    let file = config.join("ibus/bus").join(format!("{}-unix-{display}", machine.trim()));
    said_address(&std::fs::read_to_string(file).ok()?)
}

/// The address in the file IBus writes for its clients.
fn said_address(file: &str) -> Option<Address> {
    file.lines().find_map(|l| l.strip_prefix("IBUS_ADDRESS="))?.parse().ok()
}

/// This session's lock for being the engine in use. Its file holds the name of the engine to set
/// again, for as long as that is not done.
struct Held(File);

impl Held {
    fn take() -> Option<Held> {
        let path = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?).join("sshremote-ibus");
        let file = File::options().read(true).write(true).create(true).truncate(false).open(path).ok()?;
        let until = Instant::now() + TURN;
        while file.try_lock().is_err() {
            if Instant::now() >= until {
                return None;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        Some(Held(file))
    }

    fn left(&mut self) -> Option<String> {
        let mut name = String::new();
        self.0.rewind().ok()?;
        self.0.read_to_string(&mut name).ok()?;
        (!name.is_empty()).then_some(name)
    }

    fn leave(&mut self, name: Option<&str>) {
        let _ = self.0.set_len(0).and_then(|_| self.0.rewind()).and_then(|_| self.0.write_all(name.unwrap_or_default().as_bytes()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_ibus_is_told_has_the_shape_it_reads() {
        let shape = |v: &Variant<'_>| v.value_signature().to_string();
        assert_eq!(shape(&ibus_text("\u{d55c}\u{ae00}").unwrap()), "(sa{sv}sv)");
        let c = component().unwrap();
        assert_eq!(shape(&c), "(sa{sv}ssssssssavav)");
        let Variant::Structure(s) = &c else { panic!("a structure") };
        let Some(Variant::Array(engines)) = s.fields().last() else { panic!("its engines") };
        let Some(Variant::Variant(engine)) = engines.first() else { panic!("one engine") };
        assert_eq!(shape(engine), "(sa{sv}ssssssssussssssss)");
        assert_eq!(engine_name(engine).as_deref(), Some(NAME));
    }

    #[test]
    fn an_engine_that_starts_with_its_own_language_is_let_be() {
        for name in ["xkb:us::eng", "xkb:kr:kr104:kor", "xkb:de::ger"] {
            assert!(starts_with_letters(name), "{name}");
        }
        for name in ["libpinyin", "anthy", "table:cangjie5", "rime"] {
            assert!(!starts_with_letters(name), "{name}");
        }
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
