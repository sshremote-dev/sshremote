//! Connections without ssh, through a relay by remote access ID. Both ends prove they know
//! the same password with SPAKE2 (an eavesdropper or the relay learns nothing it could guess
//! offline), then every byte is sealed with ChaCha20-Poly1305 under keys derived from that
//! exchange. The relay's lines are described in `access`.

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, mpsc};
use std::time::Duration;

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use spake2::{Ed25519Group, Identity, Password, Spake2};

pub const RELAY_PORT: u16 = 7071;
const MAX_FRAME: usize = 1 << 20;
/// What one write puts in a sealed frame at most; a larger write goes out in several.
const WRITE_FRAME: usize = 64 << 10;
/// The whole handshake, from the first byte to the password proven, takes at most this long:
/// a caller that trickles bytes cannot hold the agent's one password check.
const HANDSHAKE_LIMIT: Duration = Duration::from_secs(10);

/// Where a viewer finds an agent: `sshremote://ID@relay[:port]`, or `sshremote://ID` at the default relay.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Address {
    pub id: String,
    /// As remote access keeps it: `host` or `host:port`, dialled by [`crate::relaylink::dial`].
    pub relay: String,
    /// Whom it is reached for, when not this program's own person (a web gateway's visitor).
    pub for_whom: Option<std::net::IpAddr>,
}

impl Address {
    pub fn parse(s: &str) -> Option<Address> {
        let rest = s.strip_prefix("sshremote://")?.trim_end_matches('/');
        let (id, relay) = rest.split_once('@').unwrap_or((rest, crate::access::DEFAULT_RELAY));
        let (host, _) = crate::relaylink::relay_addr(relay);
        (crate::access::valid_id(id) && !host.is_empty()).then(|| Address { id: id.into(), relay: crate::computers::relay_name(relay), for_whom: None })
    }
}

/// A frame whose length has this bit is the two sides' own (finding a straight path, moving to
/// it), not the stream's: sent only to a side that said it knows them (an empty frame, which
/// older versions pass over).
const CONTROL: u32 = 1 << 31;
const MOST_CONTROL: usize = 4096;
/// How long a viewer waits to hear that the agent seals its frames' lengths too, before its
/// first offer of a straight path (an older agent never says so).
const HEADERS_WAIT: Duration = Duration::from_secs(3);
/// How long a reader told the other side moved waits for this side's end of the path.
const MOVE_WAIT: Duration = Duration::from_secs(15);

/// One direction of the sealed stream: frames of `len u32 | ciphertext`, counter nonces.
struct Sealer {
    cipher: ChaCha20Poly1305,
    counter: u64,
}

impl Sealer {
    fn new(key: &[u8]) -> Sealer {
        Sealer { cipher: ChaCha20Poly1305::new(Key::from_slice(key)), counter: 0 }
    }

    fn nonce(&mut self) -> Nonce {
        let mut n = [0u8; 12];
        n[4..].copy_from_slice(&self.counter.to_le_bytes());
        self.counter += 1;
        *Nonce::from_slice(&n)
    }
}

/// What sealed frames travel on: the connection they started on (the relay's, or one straight
/// on this network), and from a "move" on, a straight path found through the routers.
enum Wire {
    Tcp(TcpStream),
    Udp(crate::udp::Stream),
}

impl Read for Wire {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        match self {
            Wire::Tcp(s) => s.read(b),
            Wire::Udp(s) => s.read(b),
        }
    }
}

impl Write for Wire {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        match self {
            Wire::Tcp(s) => s.write(b),
            Wire::Udp(s) => s.write(b),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// This side looks for a straight path: as the viewer or the agent, asking `relay` (`host` or
/// `host:port`, UDP on the relay's port) where its router shows it.
#[derive(Clone, Debug)]
pub struct Punch {
    pub viewer: bool,
    pub relay: String,
    /// The viewer's: the ID it called, remembered if its straight path is lost.
    pub id: String,
    /// Whether the UDP path is tried beside the TCP one (always but in a test of TCP alone).
    pub udp: bool,
}

/// IDs whose straight path was lost, and when: the relay only for a while (a network that cuts
/// UDP after a time would otherwise end every session that moved).
static LOST: Mutex<Vec<(String, std::time::Instant)>> = Mutex::new(Vec::new());
const LOST_FOR: Duration = Duration::from_secs(600);

fn lost_lately(id: &str) -> bool {
    let mut l = guard(&LOST);
    l.retain(|(_, t)| t.elapsed() < LOST_FOR);
    l.iter().any(|(i, _)| i == id)
}

struct Out {
    seal: Sealer,
    wire: Wire,
    /// Each frame's length (and its mark as a control frame) is sealed with it: the other side
    /// opens such frames. Older versions seal only what follows the length.
    headers: bool,
}

impl Out {
    fn frame(&mut self, plain: &[u8], control: bool) -> io::Result<()> {
        let nonce = self.seal.nonce();
        let head = ((plain.len() + 16) as u32 | if control { CONTROL } else { 0 }).to_le_bytes();
        let ct = if self.headers {
            self.seal.cipher.encrypt(&nonce, Payload { msg: plain, aad: &head })
        } else {
            self.seal.cipher.encrypt(&nonce, plain)
        }
        .map_err(|_| io::Error::other("seal"))?;
        let mut f = Vec::with_capacity(4 + ct.len());
        f.extend_from_slice(&head);
        f.extend_from_slice(&ct);
        self.wire.write_all(&f)
    }
}

const MOVED_OUT: u8 = 1;
const MOVED_IN: u8 = 2;

/// What the two halves of a sealed stream share: the sending side (control frames go out
/// between the stream's), the first connection, and the straight path once there is one.
struct Line {
    out: Mutex<Out>,
    viewer: bool,
    ports_only: bool,
    tcp: TcpStream,
    udp: Mutex<Option<crate::udp::Stream>>,
    /// A straight TCP path through the routers (`tcppunch`), once one came up.
    tcp_path: Mutex<Option<TcpStream>>,
    /// Woken as either straight path comes up.
    udp_ready: Condvar,
    /// This side's writing went onto a straight path (the first that came up, UDP or TCP).
    taken: AtomicBool,
    straight: Mutex<Option<SocketAddr>>,
    moved: AtomicU8,
    /// Cut off here (`end`): what still comes is taken no more.
    cut: AtomicBool,
    punch: Option<Punch>,
    /// The viewer's wait for the agent's addresses: UDP, whether its packets are checked, TCP.
    answer: Mutex<Option<mpsc::Sender<(Vec<SocketAddr>, bool, Vec<SocketAddr>)>>>,
    /// Attempts at a straight path so far.
    tried: AtomicU8,
    ended: AtomicBool,
    /// Asked without a password: the code this side shows.
    code: Option<String>,
    /// The agent's side of a request: no straight path (and none of this computer's addresses
    /// told) until the person at the screen let them in, which the first pictures of the screen
    /// show; before that the agent sends a few words at most. Counts what has been sent.
    held: AtomicBool,
    sent: AtomicU64,
    /// How long the stream may be silent before a read fails, on whichever path it runs.
    idle: Mutex<Option<Duration>>,
}

fn guard<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// How a side starts probing, given which the offer named first.
fn start(first: &str, viewer: bool) -> crate::udp::Start {
    use crate::udp::Start;
    match first {
        "both" => Start::Low,
        f if (f == "viewer") == viewer => Start::Now,
        _ => Start::Second,
    }
}

fn addresses(list: &[SocketAddr]) -> String {
    list.iter().map(|a| a.to_string()).collect::<Vec<_>>().join(" ")
}

impl Line {
    fn frame(&self, plain: &[u8], control: bool) -> io::Result<()> {
        guard(&self.out).frame(plain, control)
    }

    /// The agent heard that the viewer opens frames with their lengths sealed: from here on
    /// this side's are sealed so, the first a word that says it.
    fn seal_headers(&self) -> io::Result<()> {
        let mut out = guard(&self.out);
        if out.headers {
            return Ok(());
        }
        out.headers = true;
        if self.viewer { Ok(()) } else { out.frame(b"sealed", true) }
    }

    fn headers_sealed(&self) -> bool {
        guard(&self.out).headers
    }

    fn moved(&self, bit: u8) {
        // Both ways on the straight path: the relay's connection is no longer needed.
        if self.moved.fetch_or(bit, Ordering::AcqRel) | bit == MOVED_OUT | MOVED_IN {
            let _ = self.tcp.shutdown(std::net::Shutdown::Both);
        }
    }

    /// Sends from here on over `path`: a "move" on the old wire marks where. It is kept for the
    /// other side's frames either way (it may move onto it while this side took a TCP path).
    fn go_straight(&self, path: crate::udp::Stream, to: SocketAddr) {
        if self.ended.load(Ordering::Acquire) {
            path.end();
            return;
        }
        if let Some(d) = *guard(&self.idle) {
            path.set_idle(d);
        }
        *guard(&self.udp) = Some(path.clone());
        self.udp_ready.notify_all();
        if self.taken.swap(true, Ordering::AcqRel) {
            return;
        }
        *guard(&self.straight) = Some(to);
        {
            let mut out = guard(&self.out);
            if out.frame(b"move", true).is_err() {
                return;
            }
            out.wire = Wire::Udp(path);
        }
        self.moved(MOVED_OUT);
    }

    /// As `go_straight`, on a straight TCP connection: "move tcp" marks where.
    fn go_straight_tcp(&self, s: TcpStream) {
        if self.ended.load(Ordering::Acquire) {
            let _ = s.shutdown(std::net::Shutdown::Both);
            return;
        }
        let _ = s.set_read_timeout(*guard(&self.idle));
        let Ok(reader) = s.try_clone() else { return };
        *guard(&self.tcp_path) = Some(reader);
        self.udp_ready.notify_all();
        if self.taken.swap(true, Ordering::AcqRel) {
            return;
        }
        *guard(&self.straight) = s.peer_addr().ok();
        {
            let mut out = guard(&self.out);
            if out.frame(b"move tcp", true).is_err() {
                return;
            }
            out.wire = Wire::Tcp(s);
        }
        self.moved(MOVED_OUT);
    }

    fn wait_tcp(&self) -> Option<TcpStream> {
        let deadline = std::time::Instant::now() + MOVE_WAIT;
        loop {
            if let Some(s) = guard(&self.tcp_path).as_ref().and_then(|s| s.try_clone().ok()) {
                return Some(s);
            }
            let left = deadline.checked_duration_since(std::time::Instant::now())?;
            // Woken with the UDP path's signal (paired with that path's lock), looked at again.
            let wait = guard(&self.udp);
            let _ = self.udp_ready.wait_timeout(wait, left.min(Duration::from_millis(100)));
        }
    }

    fn wait_udp(&self) -> Option<crate::udp::Stream> {
        let deadline = std::time::Instant::now() + MOVE_WAIT;
        let mut u = guard(&self.udp);
        loop {
            if let Some(s) = u.as_ref() {
                return Some(s.clone());
            }
            let left = deadline.checked_duration_since(std::time::Instant::now())?;
            u = self.udp_ready.wait_timeout(u, left).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    /// The agent said it can look for a straight path: the viewer starts, if it looks for one.
    /// Three times at most, each on new ports (a router that turned the first probes away may
    /// keep that way shut): the viewer probes first, then the agent, then both, each first
    /// opening only its own router.
    fn agent_can(self: &Arc<Self>) {
        let Some(p) = self.punch.clone().filter(|p| p.viewer) else { return };
        // Counted without wrapping round: the 256th word never starts the rounds again (the
        // stream's reader alone counts).
        let n = self.tried.load(Ordering::Acquire);
        self.tried.store(n.saturating_add(1), Ordering::Release);
        if n > 0 {
            return;
        }
        let line = self.clone();
        std::thread::spawn(move || {
            // The offer is a control frame: sealed whole once the agent said it opens such
            // frames, which a newer one does as soon as it heard this side does.
            let asked = std::time::Instant::now();
            while !line.headers_sealed() && asked.elapsed() < HEADERS_WAIT && !line.ended.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(20));
            }
            for first in ["viewer", "agent", "both"] {
                if line.ended.load(Ordering::Acquire) {
                    return;
                }
                let (tx, rx) = mpsc::channel();
                *guard(&line.answer) = Some(tx);
                let Ok(mut path) = crate::udp::Path::bind(true) else { return };
                let mine = path.candidates(&p.relay);
                // A TCP path is tried with the first round, beside the UDP one.
                let tcp = if first == "viewer" { crate::tcppunch::Punch::open(&p.relay) } else { None };
                let tcp_words: String = tcp.iter().flat_map(|t| t.mine.iter()).map(|a| format!(" tcp={a}")).collect();
                let tag: [u8; 8] = crate::sys::random(8).try_into().unwrap_or([0; 8]);
                // The key the path's packets are checked with, if the agent knows how (an older
                // one passes the word by, as it is no address, and answers without "mac").
                let key: [u8; 32] = crate::sys::random(32).try_into().unwrap_or([0; 32]);
                if line.frame(format!("offer {} {first} mac={} {}{tcp_words}", crate::sys::hex(&tag), crate::sys::hex(&key), addresses(&mine)).as_bytes(), true).is_err() {
                    return;
                }
                let Ok((peers, checked, tcp_peers)) = rx.recv_timeout(MOVE_WAIT) else { return };
                if let Some(t) = tcp.filter(|_| checked && !tcp_peers.is_empty()) {
                    let line = line.clone();
                    std::thread::spawn(move || {
                        if let Some(s) = t.race(&tcp_peers, std::time::Instant::now() + crate::tcppunch::LIMIT, crate::tcppunch::viewer_check(tag, key)) {
                            line.go_straight_tcp(s);
                        }
                    });
                }
                if p.udp {
                    path.punch(tag, checked.then_some(key), &peers, start(first, true));
                }
                if let Some(to) = path.wait(crate::udp::PUNCH_LIMIT + crate::udp::NOMINATE_GRACE + Duration::from_secs(1)) {
                    line.go_straight(path.stream(), to);
                    return;
                }
                // The TCP path came up meanwhile: no more rounds.
                if line.taken.load(Ordering::Acquire) {
                    return;
                }
            }
        });
    }

    /// The viewer offered its addresses: the agent answers with its own and tries them, its
    /// packets checked with the viewer's key when it gave one.
    fn offered(self: &Arc<Self>, tag: [u8; 8], key: Option<[u8; 32]>, first: &str, peers: Vec<SocketAddr>, tcp_peers: Vec<SocketAddr>) {
        let Some(p) = self.punch.clone().filter(|p| !p.viewer) else { return };
        if self.held.load(Ordering::Acquire) {
            return;
        }
        let n = self.tried.load(Ordering::Acquire);
        self.tried.store(n.saturating_add(1), Ordering::Release);
        if n >= 3 || self.moved.load(Ordering::Acquire) != 0 {
            return;
        }
        let line = self.clone();
        let start = start(first, false);
        std::thread::spawn(move || {
            let Ok(mut path) = crate::udp::Path::bind(false) else { return };
            let mine = path.candidates(&p.relay);
            let checked = if key.is_some() { "mac " } else { "" };
            // The TCP path, when the viewer offered one and the key to check it with.
            let tcp = key.filter(|_| !tcp_peers.is_empty()).and_then(|k| crate::tcppunch::Punch::open(&p.relay).map(|t| (t, k)));
            let tcp_words: String = tcp.iter().flat_map(|(t, _)| t.mine.iter()).map(|a| format!(" tcp={a}")).collect();
            if line.frame(format!("answer {checked}{}{tcp_words}", addresses(&mine)).as_bytes(), true).is_err() {
                return;
            }
            if let Some((t, k)) = tcp {
                let line = line.clone();
                std::thread::spawn(move || {
                    if let Some(s) = t.race(&tcp_peers, std::time::Instant::now() + crate::tcppunch::LIMIT, crate::tcppunch::agent_check(tag, k)) {
                        line.go_straight_tcp(s);
                    }
                });
            }
            if p.udp {
                path.punch(tag, key, &peers, start);
            }
            if let Some(to) = path.wait(crate::udp::PUNCH_LIMIT + crate::udp::NOMINATE_GRACE + Duration::from_secs(1)) {
                line.go_straight(path.stream(), to);
            }
        });
    }
}

/// Ends a sealed stream from anywhere (the reader and writer being busy elsewhere), whichever
/// way it runs; and says which way that is.
#[derive(Clone)]
pub struct Ender(Arc<Line>);

impl Ender {
    pub fn end(&self) {
        self.0.cut.store(true, Ordering::Release);
        self.0.ended.store(true, Ordering::Release);
        let _ = self.0.tcp.shutdown(std::net::Shutdown::Both);
        if let Some(t) = guard(&self.0.tcp_path).as_ref() {
            let _ = t.shutdown(std::net::Shutdown::Both);
        }
        if let Some(u) = guard(&self.0.udp).as_ref() {
            u.end();
        }
    }

    /// Ends it once what was written has gone out: the last words (why it ended) arrive.
    pub fn finish(&self) {
        self.0.ended.store(true, Ordering::Release);
        if let Some(u) = guard(&self.0.udp).as_ref() {
            u.finish();
        }
        let _ = self.0.tcp.shutdown(std::net::Shutdown::Both);
        // What was written goes out before the end (the system sends it first).
        if let Some(t) = guard(&self.0.tcp_path).as_ref() {
            let _ = t.shutdown(std::net::Shutdown::Write);
        }
    }

    /// How long the stream may be silent before a read on it fails, on the first connection
    /// and on a straight path it moves to.
    pub fn set_idle_limit(&self, d: Duration) {
        *guard(&self.0.idle) = Some(d);
        let _ = self.0.tcp.set_read_timeout(Some(d));
        if let Some(u) = guard(&self.0.udp).as_ref() {
            u.set_idle(d);
        }
        if let Some(t) = guard(&self.0.tcp_path).as_ref() {
            let _ = t.set_read_timeout(Some(d));
        }
    }

    /// Where the straight path goes, once the stream runs on one.
    pub fn straight(&self) -> Option<SocketAddr> {
        *guard(&self.0.straight)
    }

    /// Asked to be let in without a password: the code to compare with the person at the screen.
    pub fn code(&self) -> Option<String> {
        self.0.code.clone()
    }
}

pub struct SealedWriter {
    line: Arc<Line>,
    buf: Vec<u8>,
}

impl SealedWriter {
    fn emit(&mut self) -> io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let r = self.line.frame(&self.buf, false);
        if r.is_ok() && self.line.held.load(Ordering::Acquire) && self.line.sent.fetch_add(self.buf.len() as u64, Ordering::AcqRel) + self.buf.len() as u64 >= LET_IN_SHOWN {
            self.line.held.store(false, Ordering::Release);
            // Let in: now this side can look for a straight path (an empty frame says so).
            if self.line.punch.is_some() {
                let _ = self.line.frame(&[], false);
            }
        }
        self.buf.clear();
        r
    }

    /// The viewer said as it came that it only forwards ports.
    pub fn ports_only(&self) -> bool {
        self.line.ports_only
    }

    /// Ends the stream from elsewhere, and tells which way it runs.
    pub fn ender(&self) -> Ender {
        Ender(self.line.clone())
    }
}

impl Write for SealedWriter {
    /// Takes as much of `data` as fits in the frame being filled, so no frame is larger than the
    /// other side accepts (`write_all` loops for the rest).
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let take = data.len().min(WRITE_FRAME - self.buf.len());
        self.buf.extend_from_slice(&data[..take]);
        if self.buf.len() >= WRITE_FRAME {
            self.emit()?;
        }
        Ok(take)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.emit()
    }
}

pub struct SealedReader {
    line: Arc<Line>,
    wire: Wire,
    seal: Sealer,
    plain: Vec<u8>,
    at: usize,
    /// The largest frame taken: the confirmation's size until the password is proven.
    limit: usize,
    /// The other side seals its frames' lengths: one that does not is tampered with.
    headers: bool,
}

impl SealedReader {
    /// The next frame as it came, still sealed, and its length as written (the mark of a
    /// control frame in its top bit); None at the end of the stream.
    fn sealed_frame(&mut self) -> io::Result<Option<(u32, Vec<u8>)>> {
        let mut len = [0u8; 4];
        match self.wire.read_exact(&mut len) {
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
            r => r?,
        }
        let raw = u32::from_le_bytes(len);
        let control = raw & CONTROL != 0;
        let len = (raw & !CONTROL) as usize;
        if len > self.limit + 16 || (control && len > MOST_CONTROL + 16) {
            return Err(io::Error::other("oversized frame"));
        }
        let mut ct = vec![0u8; len];
        self.wire.read_exact(&mut ct)?;
        Ok(Some((raw, ct)))
    }

    /// The next frame of the stream itself, still sealed (the password check reads it so).
    fn stream_frame(&mut self) -> io::Result<Vec<u8>> {
        match self.sealed_frame()? {
            Some((head, ct)) if head & CONTROL == 0 => Ok(ct),
            Some(_) => Err(io::Error::other("bad key exchange")),
            None => Err(io::ErrorKind::UnexpectedEof.into()),
        }
    }

    /// Opens a frame `sealed_frame` read, the next in order.
    fn open(&mut self, ct: &[u8]) -> io::Result<Vec<u8>> {
        let nonce = self.seal.nonce();
        self.seal.cipher.decrypt(&nonce, ct).map_err(|_| io::Error::new(io::ErrorKind::PermissionDenied, "wrong password or tampered stream"))
    }

    /// Opens a frame of the stream, its length sealed with it or (until the other side's first
    /// so sealed) not; from that first one on, this side's lengths are sealed too.
    fn open_framed(&mut self, head: u32, ct: &[u8]) -> io::Result<Vec<u8>> {
        let nonce = self.seal.nonce();
        if !self.headers
            && let Ok(plain) = self.seal.cipher.decrypt(&nonce, ct)
        {
            return Ok(plain);
        }
        let plain = self
            .seal
            .cipher
            .decrypt(&nonce, Payload { msg: ct, aad: &head.to_le_bytes() })
            .map_err(|_| io::Error::new(io::ErrorKind::PermissionDenied, "wrong password or tampered stream"))?;
        if !self.headers {
            self.headers = true;
            self.line.seal_headers()?;
        }
        Ok(plain)
    }

    /// The other side's word about the straight path.
    fn control(&mut self, msg: &[u8]) -> io::Result<()> {
        // A frame's mark as one of these is not sealed (the top bit of its length): someone on
        // the way could mark one of the stream's frames so, to have it dropped unseen. Only the
        // two sides' own words are taken (plain text, one of these first); anything else ends
        // the stream as tampered with. None comes before the exchange is over, either.
        let tampered = || io::Error::new(io::ErrorKind::PermissionDenied, "wrong password or tampered stream");
        if self.limit < MAX_FRAME || !msg.iter().all(|b| (0x20..0x7f).contains(b)) {
            return Err(tampered());
        }
        let text = String::from_utf8_lossy(msg);
        if !matches!(text.split_whitespace().next(), Some("move" | "offer" | "answer" | "sealed")) {
            return Err(tampered());
        }
        let mut words = text.split_whitespace();
        match words.next() {
            // From here on its frames come on the straight path.
            Some("move") if text.split_whitespace().nth(1) == Some("tcp") => {
                let path = self.line.wait_tcp().ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "the straight path to the other computer did not come up"))?;
                self.wire = Wire::Tcp(path);
                self.line.moved(MOVED_IN);
            }
            Some("move") => {
                let path = self.line.wait_udp().ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "the straight path to the other computer did not come up"))?;
                self.wire = Wire::Udp(path);
                self.line.moved(MOVED_IN);
            }
            // offer TAG FIRST [mac=KEY] ADDRESS...: FIRST names the side that probes first, KEY
            // checks every packet of the path.
            Some("offer") => {
                let tag = words.next().filter(|t| t.len() == 16).and_then(crate::sys::unhex);
                let first = words.next().unwrap_or("viewer").to_string();
                let rest: Vec<&str> = words.collect();
                let key = rest.iter().find_map(|w| w.strip_prefix("mac=")).filter(|k| k.len() == 64).and_then(crate::sys::unhex).and_then(|k| <[u8; 32]>::try_from(k).ok());
                let tcp: Vec<SocketAddr> = rest.iter().filter_map(|w| w.strip_prefix("tcp=")?.parse().ok()).take(8).collect();
                if let Some(tag) = tag.and_then(|t| <[u8; 8]>::try_from(t).ok()) {
                    self.line.offered(tag, key, &first, rest.iter().filter_map(|a| a.parse::<SocketAddr>().ok()).take(20).collect(), tcp);
                }
            }
            // answer [mac] ADDRESS...: "mac" when it checks the packets with the key offered.
            Some("answer") => {
                if let Some(tx) = guard(&self.line.answer).take() {
                    let rest: Vec<&str> = words.collect();
                    let checked = rest.first() == Some(&"mac");
                    let tcp = rest.iter().filter_map(|w| w.strip_prefix("tcp=")?.parse().ok()).take(8).collect();
                    let _ = tx.send((rest.iter().filter_map(|a| a.parse::<SocketAddr>().ok()).take(20).collect(), checked, tcp));
                }
            }
            _ => {}
        }
        Ok(())
    }
}

impl Read for SealedReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        while self.at == self.plain.len() {
            // Cut off here (the person at the screen, a policy): nothing more is taken, whatever
            // still comes (on Windows a read under way is not woken by the connection's shutdown,
            // and goes on taking what the other side sends).
            if self.line.cut.load(Ordering::Acquire) {
                return Ok(0);
            }
            let frame = match self.sealed_frame() {
                // A straight path that went quiet (UDP, or a TCP one a router dropped): the relay
                // alone for this computer a while, as `LOST` says.
                Err(e) if (matches!(self.wire, Wire::Udp(_)) && e.kind() == io::ErrorKind::TimedOut)
                    || (self.line.moved.load(Ordering::Acquire) & MOVED_IN != 0
                        && matches!(e.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock | io::ErrorKind::ConnectionReset)) =>
                {
                    if let Some(p) = self.line.punch.as_ref().filter(|p| p.viewer) {
                        guard(&LOST).push((p.id.clone(), std::time::Instant::now()));
                    }
                    return Err(e);
                }
                r => r?,
            };
            let Some((head, ct)) = frame else { return Ok(0) };
            let plain = self.open_framed(head, &ct)?;
            if head & CONTROL != 0 {
                self.control(&plain)?;
                continue;
            }
            // Empty: the agent can look for a straight path (an older viewer passes over it); the
            // viewer opens frames with their lengths sealed (an older agent passes over that).
            if plain.is_empty() {
                if self.line.viewer {
                    self.line.agent_can();
                } else {
                    self.line.seal_headers()?;
                }
                continue;
            }
            self.plain = plain;
            self.at = 0;
        }
        let n = out.len().min(self.plain.len() - self.at);
        out[..n].copy_from_slice(&self.plain[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

const CONFIRM: &[u8] = b"sshremote/1 ready";
/// Said instead of CONFIRM by a computer that also wants the code of an authenticator app.
const CODE_PLEASE: &[u8] = b"sshremote/1 code?";
/// Said to a device whose trust token the computer no longer takes (CONFIRM's length).
const UNTRUSTED: &[u8] = b"sshremote/1 trust";
/// What a viewer is told when the computer no longer trusts this device: the code is wanted.
pub const NOT_TRUSTED: &str = "that computer no longer trusts this device: give the code of its authenticator app with the password";
/// `NOT_TRUSTED` as `connect_via` gives it when only an address found on this network said so,
/// which may be another computer's: the device keeps its token.
pub const NOT_TRUSTED_FOUND: &str = "an address found on this network does not trust this device";
/// Joins the two-step code to the password a viewer is given: "password", SEP, "123456".
pub const CODE_SEP: char = '\u{1f}';
/// Begins what a trusted device gives in place of the two-step code: its token follows.
pub const TRUST_MARK: char = '\u{1e}';
/// Begins a token that is never given itself, only as a proof for one exchange (`token_proof`).
pub const BOUND_TOKEN: char = 'k';
/// Begins such a proof, given after `TRUST_MARK` in the token's place.
pub const TOKEN_PROOF: char = 'p';

/// The key a bound token stands for: the device's, and the computer's (kept masked).
pub fn trust_key(token: &str) -> [u8; 32] {
    use sha2::Digest;
    sha2::Sha256::digest(format!("sshremote trusted device\n{}", token.trim()).as_bytes()).into()
}

/// What a device with `key` gives in the exchange `binding` comes from, of no use in any other:
/// someone between who knows the password has an exchange of their own with each side.
pub fn token_proof(key: &[u8; 32], binding: &[u8; 32]) -> String {
    let mut out = [0u8; 32];
    let _ = hkdf::Hkdf::<sha2::Sha256>::new(Some(binding), key).expand(b"sshremote trust proof", &mut out);
    format!("{TOKEN_PROOF}{}", crate::sys::hex(&out))
}

/// What a viewer gives a computer reached by its ID, kept as one string as a password is (in
/// settings, arguments and the window's fields): the password, then after `CODE_SEP` the
/// two-step code, or `TRUST_MARK` and the token of a device the computer trusts.
pub struct Given<'a> {
    pub password: &'a str,
    /// What follows the password, trimmed.
    pub second: Option<&'a str>,
}

impl<'a> Given<'a> {
    pub fn of(joined: &'a str) -> Given<'a> {
        match joined.split_once(CODE_SEP) {
            Some((password, second)) => Given { password, second: Some(second.trim()) },
            None => Given { password: joined, second: None },
        }
    }

    /// The password with a two-step code, or with `TRUST_MARK` and a token.
    pub fn join(password: &str, second: &str) -> String {
        format!("{password}{CODE_SEP}{second}")
    }

    pub fn trusted(password: &str, token: &str) -> String {
        format!("{password}{CODE_SEP}{TRUST_MARK}{token}")
    }
}

/// A trusted device's token, where the two-step code is given.
pub fn trust_token(second: &str) -> Option<&str> {
    second.strip_prefix(TRUST_MARK)
}
/// The most a viewer's answer to the two-step question may hold.
const TRUST_MOST_LEN: usize = 256;
/// What a viewer is told when the computer wants a code it was not given.
pub const CODE_WANTED: &str = "the computer asks for the code of its authenticator app, with the password";
/// Said in place of CONFIRM by a computer that lets in only some IDs: the viewer shows its own
/// ID and that it holds its device's key (`who_is_it`); CONFIRM's length, as the answers after.
const WHO: &[u8] = b"sshremote/1 whoid";
/// Said then to a viewer whose ID is not on the list (or that showed none, or no key).
const NOT_LISTED: &[u8] = b"sshremote/1 notid";
/// Said to one whose ID came from another device before.
const OTHER_DEVICE: &[u8] = b"sshremote/1 newid";
/// What a viewer is told then.
pub const NOT_LISTED_WORDS: &str = "that computer lets in only some IDs, and not this computer's";
pub const NO_ID_WORDS: &str = "that computer lets in only some IDs, and this computer has none yet: turn on remote access here to have one";
pub const OTHER_DEVICE_WORDS: &str = "that computer knows this ID from another device: the person there can forget that device (Remote access, Who comes in)";
/// The most a viewer's answer to WHO holds: its ID's length, the ID, its key and its proof.
const WHO_MOST: usize = 1 + 12 + 32 + 32;

/// Why a computer that lets in only some IDs turns a viewer away (`Ids`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum IdRefused {
    NotListed,
    OtherDevice,
}

/// Whether a viewer's ID, shown with its device's key (the key proven held), comes in.
pub type Ids<'a> = &'a dyn Fn(&str, &[u8; 32]) -> Result<(), IdRefused>;

/// What proves a device holds its key, in one exchange: made from what its key and the
/// computer's key for this exchange share, bound to this exchange's keys, its ID and its key.
fn who_proof(hk: &hkdf::Hkdf<sha2::Sha256>, shared: &[u8; 32], id: &str, key: &[u8; 32]) -> [u8; 32] {
    let mut bind = [0u8; 32];
    let _ = hk.expand(b"sshremote who", &mut bind);
    let mut out = [0u8; 32];
    let _ = hkdf::Hkdf::<sha2::Sha256>::new(Some(&bind), shared).expand(&[b"sshremote who proof ".as_slice(), id.as_bytes(), b" ", key].concat(), &mut out);
    out
}

/// The computer's side: a key for this exchange sent with WHO, the viewer's ID, key and proof
/// read and checked, and `ids` asked whether it comes in; one that does not is told why.
fn who_is_it(r: &mut SealedReader, w: &mut SealedWriter, hk: &hkdf::Hkdf<sha2::Sha256>, ids: Ids, any_id: bool) -> io::Result<()> {
    let secret: [u8; 32] = crate::sys::random(32).try_into().map_err(|_| io::Error::other("random"))?;
    let (secret, public) = crate::relaylink::keypair(secret);
    w.write_all(WHO)?;
    w.flush()?;
    w.write_all(&public)?;
    w.flush()?;
    r.limit = WHO_MOST;
    let mut n = [0u8; 1];
    r.read_exact(&mut n)?;
    if n[0] as usize > 12 {
        return Err(io::Error::other("bad answer to who"));
    }
    let mut id = vec![0u8; n[0] as usize];
    r.read_exact(&mut id)?;
    let (mut key, mut proof) = ([0u8; 32], [0u8; 32]);
    r.read_exact(&mut key)?;
    r.read_exact(&mut proof)?;
    r.limit = CONFIRM.len();
    // A team's person may come from a device with no ID of its own: its key is what counts.
    let id = String::from_utf8(id).ok().filter(|i| (any_id || !i.is_empty()) && i.bytes().all(|b| b.is_ascii_digit()));
    let proven = |id: &str| crate::relaylink::dh(&secret, &key).is_some_and(|s| who_proof(hk, &s, id, &key).iter().zip(&proof).fold(0u8, |d, (a, b)| d | (a ^ b)) == 0);
    let verdict = match &id {
        Some(id) if proven(id) => ids(id, &key),
        _ => Err(IdRefused::NotListed),
    };
    match verdict {
        Ok(()) => Ok(()),
        Err(why) => {
            let _ = w.write_all(if why == IdRefused::OtherDevice { OTHER_DEVICE } else { NOT_LISTED }).and_then(|_| w.flush());
            Err(io::Error::new(io::ErrorKind::PermissionDenied, if why == IdRefused::OtherDevice { "its ID came from another device before" } else { "its ID is not on the list" }))
        }
    }
}

/// The viewer's side: this computer's ID and its device's key shown, with the proof it holds
/// the key; the computer's answer after.
fn show_who(r: &mut SealedReader, w: &mut SealedWriter, hk: &hkdf::Hkdf<sha2::Sha256>, own: bool) -> io::Result<[u8; CONFIRM.len()]> {
    r.limit = 32;
    let mut theirs = [0u8; 32];
    r.read_exact(&mut theirs)?;
    r.limit = CONFIRM.len();
    // Someone else's connection (a web gateway's visitor) never goes as this computer's ID.
    let id = if own { crate::access::own_id().unwrap_or_default() } else { String::new() };
    let (secret, key) = crate::relaylink::keypair(crate::access::device_key());
    let proof = if own { crate::relaylink::dh(&secret, &theirs).map_or([0u8; 32], |s| who_proof(hk, &s, &id, &key)) } else { [0u8; 32] };
    let key = if own { key } else { [0u8; 32] };
    w.write_all(&[&[id.len() as u8], id.as_bytes(), &key, &proof].concat())?;
    w.flush()?;
    let mut got = [0u8; CONFIRM.len()];
    r.read_exact(&mut got).map_err(|e| if e.kind() == io::ErrorKind::UnexpectedEof { io::Error::new(io::ErrorKind::PermissionDenied, NOT_LISTED_WORDS) } else { e })?;
    if got == NOT_LISTED {
        let words = if id.is_empty() { NO_ID_WORDS.to_string() } else { format!("{NOT_LISTED_WORDS} ({})", crate::computers::spaced(&id)) };
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, words));
    }
    if got == OTHER_DEVICE {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, OTHER_DEVICE_WORDS));
    }
    Ok(got)
}

/// Decides whether the viewer's proof of the password is checked now: given the check, it runs it
/// in its own time (its turn, a delay) and says whether the password was right; an error turns
/// the call away unchecked.
pub type Judge<'a> = &'a dyn Fn(&mut dyn FnMut() -> bool) -> io::Result<bool>;

/// How long a viewer waits for the computer's verdict on its password: the computer may make a
/// guess wait its turn and a delay first.
const VERDICT_LIMIT: Duration = Duration::from_secs(75);

/// SPAKE2 on `stream`, then a sealed confirmation each way, so a wrong password fails here. On
/// a failure the connection is shut at once, so the other side hears it without waiting.
#[cfg(test)]
fn handshake(stream: TcpStream, password: &str, viewer: bool, judge: Judge) -> io::Result<(SealedReader, SealedWriter)> {
    handshake_2fa(stream, password, viewer, judge, None, None)
}

/// `punch`: this side looks for a straight path once in (the agent says so to the viewer).
#[cfg(test)]
fn handshake_2fa(stream: TcpStream, password: &str, viewer: bool, judge: Judge, totp: Option<&str>, punch: Option<Punch>) -> io::Result<(SealedReader, SealedWriter)> {
    let side = if viewer { Side::Viewer { password, own: true } } else { Side::Agent { permanent: Some(password), one_time: None, requests: None, ids: None, team: None } };
    let check = |code: &str, _: &[u8; 32]| totp.is_some_and(|secret| crate::totp::check(secret, code));
    handshake_side(stream, side, judge, totp.map(|_| &check as TwoStep), punch).map(|(r, w, _)| (r, w))
}

/// The viewer's side, for this computer's own connection or for someone else's (`Side::Viewer`).
fn view(stream: TcpStream, password: &str, own: bool, punch: Option<Punch>) -> io::Result<(SealedReader, SealedWriter)> {
    handshake_side(stream, Side::Viewer { password, own }, &now, None, punch).map(|(r, w, _)| (r, w))
}

/// Checks what a viewer gives for two-step sign-in: the authenticator app's code, or a trusted
/// device's token (or its proof for this exchange, whose binding follows) after `TRUST_MARK`.
pub type TwoStep<'a> = &'a dyn Fn(&str, &[u8; 32]) -> bool;

/// Which side of the exchange, with what it knows: the viewer the password it was given (none:
/// it asks to be let in), the agent the passwords it takes and whether it takes such requests
/// now (`requests` says yes or no to each, once the exchange is made).
enum Side<'a> {
    /// `own`: this computer's own connection, which shows its ID when asked; not one made for
    /// someone else (a web gateway's visitor).
    Viewer { password: &'a str, own: bool },
    /// `ids`: only some IDs come in (each shown with its device's key), as it says. `team`: a
    /// computer in a team takes tickets from its team server (`crate::team`).
    Agent { permanent: Option<&'a str>, one_time: Option<&'a str>, requests: Option<&'a dyn Fn() -> bool>, ids: Option<Ids<'a>>, team: Option<TeamCheck<'a>> },
}

/// A team ticket as a computer in a team checks it: the tag it must be given as the password,
/// and what the ticket lets in; None when it is no ticket for this computer.
pub type TeamCheck<'a> = &'a dyn Fn(&str) -> Option<(String, crate::team::Ticket)>;

/// What a viewer gives in place of a password to come in with a team ticket: this mark, the
/// ticket, the mark again and its tag.
pub const TEAM_MARK: &str = "\u{1}sshremote-team\u{1}";

/// How a viewer came in, as the agent saw it.
#[derive(Clone, Debug, PartialEq)]
pub enum Came {
    Lasting,
    OneTime,
    /// Without a password, asking: the person at the screen decides, comparing the code both
    /// sides were shown.
    Request(String),
    /// With a ticket from the computer's team server.
    Team(crate::team::Ticket),
}

fn handshake_side(stream: TcpStream, side: Side, judge: Judge, totp: Option<TwoStep>, punch: Option<Punch>) -> io::Result<(SealedReader, SealedWriter, Came)> {
    let closer = stream.try_clone()?;
    let result = handshake_on(stream, side, judge, totp, punch);
    if result.is_err() {
        let _ = closer.shutdown(std::net::Shutdown::Both);
    }
    result
}

/// The bit of the key exchange's length that says the viewer gives a one-time password.
const ONE_TIME: u16 = 0x8000;
/// The bit that says it gives none and asks to be let in: the exchange is then made with words
/// everyone knows, and the code both sides show (`code`) is what tells a stranger in the middle.
const REQUEST: u16 = 0x4000;
/// The bit that says a team ticket comes first (its length in the bits below), and the password
/// exchange is made with its tag.
const TEAM: u16 = 0x2000;
/// The bit that says the viewer only forwards ports: the computer opens no screen for it. Only
/// to a computer known to take it (`CAN_SHARED`): an older one reads it as part of the length.
const PORTS: u16 = 0x1000;
/// Before a password, for a connection that only forwards (`PORTS`).
pub const PORTS_MARK: char = '\u{2}';
/// Why such a connection did not get in: the computer hung up at its first word (an older one
/// reads the bit as part of the length and turns the exchange away).
pub const PORTS_REFUSED: &str = "the computer hung up at a connection that only forwards";
/// The longest ticket.
const TICKET_MOST: usize = 0x0fff;
const REQUEST_WORDS: &str = "sshremote request";
/// What the agent answers a request it does not take, or not now (the size of `CONFIRM`).
const NEEDS_PASSWORD: &[u8] = b"sshremote/1 needs";
const BUSY: &[u8] = b"sshremote/1 busy!";
/// What a viewer is told then.
pub const NO_REQUESTS: &str = "that computer lets nobody in without its password: ask for it";
pub const REQUEST_BUSY: &str = "the person at that computer is answering someone else now; try again in a moment";
/// What the agent sends in place of its part of the exchange to a viewer at an address it does
/// not take (`access::Config::from`); older viewers read it as a bad exchange.
const NOT_FROM_HERE: u16 = 0xfffe;
pub const NOT_FROM_HERE_WORDS: &str = "that computer takes viewers only from some addresses, and not from where you are";
/// What the agent sends in place of its part to a password or a request where its team's policy
/// lets in the team's people alone (docs/team.md); older viewers read it as a bad exchange.
const TEAM_ONLY: u16 = 0xfffd;

fn team_only() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, n!("that computer lets in only the people of its team, with no password: sign in to the team (Settings, Team) and open it from the team's computers"))
}

/// Turns a viewer away for where it is, once its part of the exchange is read (so the connection
/// ends cleanly, and it hears why).
pub fn turn_away_address(s: &mut TcpStream) {
    let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
    let mut len = [0u8; 2];
    if s.read_exact(&mut len).is_ok() {
        let len = u16::from_le_bytes(len);
        let n = (len & !(ONE_TIME | REQUEST | PORTS | TEAM)) as usize;
        // (All of what it sent is read: closed with some unread, the answer could be lost.)
        let mut theirs = vec![0u8; n.min(if len & TEAM != 0 { TICKET_MOST } else { 256 })];
        let _ = s.read_exact(&mut theirs);
        // A team ticket comes with the key exchange after it.
        let mut more = [0u8; 2];
        if len & TEAM != 0 && s.read_exact(&mut more).is_ok() {
            let _ = s.read_exact(&mut vec![0u8; (u16::from_le_bytes(more) as usize).min(256)]);
        }
        let _ = s.write_all(&NOT_FROM_HERE.to_le_bytes());
        let _ = s.flush();
    }
    let _ = s.shutdown(std::net::Shutdown::Write);
    let _ = s.read(&mut [0u8; 64]);
}

/// What an agent sends past a request's answer once the person let them in (the screen's first
/// pictures); never before.
const LET_IN_SHOWN: u64 = 32 * 1024;
/// A request commits to its part of the exchange first (its hash), and shows it only once it has
/// the agent's: nobody between can then pick a part of their own that makes the codes match.
const COMMIT: usize = 32;

fn commitment(msg: &[u8]) -> [u8; COMMIT] {
    use sha2::Digest;
    let mut h = sha2::Sha256::new();
    h.update(b"sshremote request commit");
    h.update(msg);
    h.finalize().into()
}

/// What a viewer that asked is told when the computer closes before the exchange.
const NO_REQUESTS_OR_OLD: &str = "that computer lets nobody in without its password (or runs an older SSH Remote): ask for it";

/// Why a computer reached by its ID, or its relay, turned a viewer away. A failed connection
/// crosses processes and the web gateway as its words, so they are read back here, in one place.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Refusal {
    /// No password given, and the computer takes no requests (`NO_REQUESTS`).
    NoRequests,
    /// Not from where the viewer is (`NOT_FROM_HERE_WORDS`).
    NotFromHere,
    /// The person there is answering another request (`REQUEST_BUSY`).
    RequestBusy,
    /// The password was right; the authenticator app's code is wanted too (`CODE_WANTED`,
    /// `NOT_TRUSTED`).
    CodeWanted,
    WrongCode,
    WrongPassword,
    /// The relay has no computer by that ID now.
    Offline,
    /// The relay found the computer, which did not answer.
    NoAnswer,
    /// The relay holds this address off for a minute.
    TooMany,
}

impl Refusal {
    pub fn of(e: &str) -> Option<Refusal> {
        let l = e.to_lowercase();
        let has = |w: &str| l.contains(w);
        Some(if has("without its password") {
            Refusal::NoRequests
        } else if has("only from some addresses") {
            Refusal::NotFromHere
        } else if has("answering someone else") {
            Refusal::RequestBusy
        } else if has("authenticator") {
            Refusal::CodeWanted
        } else if has("wrong code") {
            Refusal::WrongCode
        } else if has("wrong password") {
            Refusal::WrongPassword
        } else if has("relay: offline") || has("no agent with that id") {
            Refusal::Offline
        } else if has("relay: the computer did not answer") {
            Refusal::NoAnswer
        } else if has("too many attempts") {
            Refusal::TooMany
        } else {
            return None;
        })
    }

    /// The password was taken, and the code was what is missing or wrong.
    pub fn wants_code(self) -> bool {
        matches!(self, Refusal::CodeWanted | Refusal::WrongCode)
    }
}

/// What one-time passwords are made of: no letters or digits that read alike.
const ONE_TIME_SET: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";

/// A one-time password, as remote access makes them: two groups of four ("k7qp-2mz9"), in any case.
pub fn looks_one_time(p: &str) -> bool {
    crate::vault::one_time_shape(p)
}

/// A new one-time password.
pub fn new_one_time() -> String {
    let r = crate::sys::random(8);
    let c: String = r.iter().map(|x| ONE_TIME_SET[*x as usize % ONE_TIME_SET.len()] as char).collect();
    format!("{}-{}", &c[..4], &c[4..])
}

fn handshake_on(stream: TcpStream, side: Side, judge: Judge, totp: Option<TwoStep>, punch: Option<Punch>) -> io::Result<(SealedReader, SealedWriter, Came)> {
    let viewer = matches!(side, Side::Viewer { .. });
    let own = matches!(side, Side::Viewer { own: true, .. });
    let ids = match side {
        Side::Agent { ids, .. } => ids,
        Side::Viewer { .. } => None,
    };
    // A viewer may be given the two-step code with the password.
    let (password, code, ports_asked) = match side {
        Side::Viewer { password: p, .. } => {
            let given = Given::of(p);
            (given.password.trim_start_matches(PORTS_MARK), given.second, given.password.starts_with(PORTS_MARK))
        }
        Side::Agent { .. } => ("", None, false),
    };
    // Whether the viewer said that it only forwards (the agent's side).
    let mut ports_only = false;
    let (a, b) = (Identity::new(b"sshremote viewer"), Identity::new(b"sshremote agent"));
    let mut s = stream;
    s.set_nodelay(true)?;
    // Past the deadline the connection is shut, which ends any read still waiting on it. The
    // network's part has the deadline; the wait for a verdict is not the peer's to drag out.
    let started = std::time::Instant::now();
    let deadline = Arc::new(AtomicU64::new(HANDSHAKE_LIMIT.as_millis() as u64));
    let done = Arc::new(AtomicBool::new(false));
    if let Ok(watch) = s.try_clone() {
        let (done, deadline) = (done.clone(), deadline.clone());
        std::thread::spawn(move || {
            while !done.load(Ordering::Acquire) {
                if started.elapsed().as_millis() as u64 > deadline.load(Ordering::Acquire) {
                    let _ = watch.shutdown(std::net::Shutdown::Both);
                    return;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        });
    }
    let extend = |d: Duration| deadline.store(started.elapsed().as_millis() as u64 + d.as_millis() as u64, Ordering::Release);
    let late = || started.elapsed().as_millis() as u64 >= deadline.load(Ordering::Acquire);
    struct Done(Arc<AtomicBool>);
    impl Drop for Done {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }
    let _done = Done(done);
    // The viewer speaks first, saying whether it gives a one-time password; the agent answers
    // with the password that says (older agents speak at once: the viewer's turn comes first
    // either way).
    // The agent's answer to a request, decided when it is committed.
    let mut answer: Option<&[u8]> = None;
    let (state, msg, theirs, mut came) = match side {
        Side::Viewer { .. } if password.starts_with(TEAM_MARK) => {
            let (ticket, tag) = password[TEAM_MARK.len()..].split_once(TEAM_MARK).ok_or_else(|| io::Error::other("bad team ticket"))?;
            if ticket.len() > TICKET_MOST {
                return Err(io::Error::other("the team ticket is too long"));
            }
            let (state, msg) = Spake2::<Ed25519Group>::start_a(&Password::new(tag.as_bytes()), &a, &b);
            s.write_all(&(ticket.len() as u16 | TEAM).to_le_bytes())?;
            s.write_all(ticket.as_bytes())?;
            s.write_all(&(msg.len() as u16).to_le_bytes())?;
            s.write_all(&msg)?;
            let mut len = [0u8; 2];
            s.read_exact(&mut len).map_err(|e| {
                if e.kind() == io::ErrorKind::UnexpectedEof {
                    io::Error::new(io::ErrorKind::ConnectionRefused, n!("the computer turned the team ticket away: it may be in no team, or older than 0.27"))
                } else {
                    e
                }
            })?;
            if u16::from_le_bytes(len) == NOT_FROM_HERE {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, NOT_FROM_HERE_WORDS));
            }
            if u16::from_le_bytes(len) as usize != msg.len() {
                return Err(io::Error::other("bad key exchange"));
            }
            let mut theirs = vec![0u8; msg.len()];
            s.read_exact(&mut theirs)?;
            let t = crate::team::Ticket::decode(ticket).ok_or_else(|| io::Error::other("bad team ticket"))?;
            (state, msg, theirs, Came::Team(t))
        }
        Side::Viewer { .. } => {
            let once = looks_one_time(password);
            let request = password.trim().is_empty();
            let given = if once {
                password.trim().to_ascii_lowercase()
            } else if request {
                REQUEST_WORDS.to_string()
            } else {
                password.trim().to_string()
            };
            let (state, msg) = Spake2::<Ed25519Group>::start_a(&Password::new(given.as_bytes()), &a, &b);
            let flag = if once { ONE_TIME } else if request { REQUEST } else { 0 };
            if request {
                s.write_all(&(COMMIT as u16 | flag).to_le_bytes())?;
                s.write_all(&commitment(&msg))?;
            } else {
                s.write_all(&(msg.len() as u16 | flag | if ports_asked { PORTS } else { 0 }).to_le_bytes())?;
                s.write_all(&msg)?;
            }
            let mut len = [0u8; 2];
            if let Err(e) = s.read_exact(&mut len) {
                // A computer that will not check a password now hangs up before the exchange.
                return Err(if late() {
                    io::Error::new(io::ErrorKind::TimedOut, "the computer did not answer the password in time")
                } else if e.kind() == io::ErrorKind::UnexpectedEof && request {
                    io::Error::new(io::ErrorKind::PermissionDenied, NO_REQUESTS_OR_OLD)
                } else if ports_asked && matches!(e.kind(), io::ErrorKind::UnexpectedEof | io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted) {
                    io::Error::new(io::ErrorKind::ConnectionRefused, PORTS_REFUSED)
                } else if e.kind() == io::ErrorKind::UnexpectedEof {
                    io::Error::new(io::ErrorKind::ConnectionRefused, "the computer turned the call away: it is busy, or it stopped taking passwords after too many wrong ones")
                } else {
                    e
                });
            }
            if u16::from_le_bytes(len) == NOT_FROM_HERE {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, NOT_FROM_HERE_WORDS));
            }
            if u16::from_le_bytes(len) == TEAM_ONLY {
                return Err(team_only());
            }
            // Both sides' messages are the same size: anything else is not this program.
            if u16::from_le_bytes(len) as usize != msg.len() {
                return Err(io::Error::other("bad key exchange"));
            }
            let mut theirs = vec![0u8; msg.len()];
            s.read_exact(&mut theirs)?;
            // The agent's part is in: now this side's, which the hash sent first binds.
            if request {
                s.write_all(&(msg.len() as u16).to_le_bytes())?;
                s.write_all(&msg)?;
            }
            let came = if once {
                Came::OneTime
            } else if request {
                Came::Request(String::new())
            } else {
                Came::Lasting
            };
            (state, msg, theirs, came)
        }
        Side::Agent { team, .. } if {
            let mut peek = [0u8; 2];
            s.peek(&mut peek).is_ok_and(|n| n == 2) && u16::from_le_bytes(peek) & (TEAM | ONE_TIME | REQUEST) == TEAM
        } => {
            let mut len = [0u8; 2];
            s.read_exact(&mut len)?;
            let n = (u16::from_le_bytes(len) & !TEAM) as usize;
            if n > TICKET_MOST {
                return Err(io::Error::other("the team ticket is too long"));
            }
            let mut ticket = vec![0u8; n];
            s.read_exact(&mut ticket)?;
            // A ticket that is not for this computer, too old, or any at all where none is
            // taken: the exchange goes on with what nobody knows, and fails as a wrong password.
            let checked = team.and_then(|check| check(&String::from_utf8_lossy(&ticket)));
            let unknown = crate::sys::hex(&crate::sys::random(24));
            let pw = checked.as_ref().map_or(unknown.as_str(), |c| c.0.as_str());
            let (state, msg) = Spake2::<Ed25519Group>::start_b(&Password::new(pw.as_bytes()), &a, &b);
            s.read_exact(&mut len)?;
            if u16::from_le_bytes(len) as usize != msg.len() {
                return Err(io::Error::other("bad key exchange"));
            }
            let mut theirs = vec![0u8; msg.len()];
            s.read_exact(&mut theirs)?;
            s.write_all(&(msg.len() as u16).to_le_bytes())?;
            s.write_all(&msg)?;
            let came = match checked {
                Some((_, t)) => Came::Team(t),
                None => Came::Lasting,
            };
            (state, msg, theirs, came)
        }
        Side::Agent { permanent, one_time, requests, team, .. } => {
            let mut len = [0u8; 2];
            s.read_exact(&mut len)?;
            let len = u16::from_le_bytes(len);
            ports_only = len & PORTS != 0;
            let len = len & !PORTS;
            let (once, request) = (len & ONE_TIME != 0, len & REQUEST != 0 && len & ONE_TIME == 0);
            // Its team's people alone come in: the viewer hears so, and how to.
            if permanent.is_none() && one_time.is_none() && requests.is_none() && team.is_some() {
                let mut theirs = vec![0u8; ((len & !(ONE_TIME | REQUEST)) as usize).min(256)];
                s.read_exact(&mut theirs)?;
                s.write_all(&TEAM_ONLY.to_le_bytes())?;
                s.flush()?;
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "a password or a request where only the team's people come in"));
            }
            // One that looks one-time where none are taken is checked as the lasting one (set
            // before one-time passwords, it may look like one); a lasting one where only one-time
            // ones are taken is one nobody knows. Either way a wrong guess counts as any other.
            let unknown = crate::sys::hex(&crate::sys::random(24));
            let pw = if request {
                REQUEST_WORDS
            } else if once {
                one_time.or(permanent).unwrap_or(&unknown)
            } else {
                permanent.unwrap_or(&unknown)
            };
            let (state, msg) = Spake2::<Ed25519Group>::start_b(&Password::new(pw.trim().as_bytes()), &a, &b);
            let theirs = if request {
                // Only its hash first (an older viewer sends its part at once: turned away).
                if (len & !(ONE_TIME | REQUEST)) as usize != COMMIT {
                    return Err(io::Error::other("bad key exchange: a request from an older viewer"));
                }
                let mut commit = [0u8; COMMIT];
                s.read_exact(&mut commit)?;
                // Taken or not now, before this side's part is seen: whoever stops short of
                // showing theirs has had their try, and waits like everyone else.
                answer = Some(match requests {
                    None => NEEDS_PASSWORD,
                    Some(take) if !take() => BUSY,
                    Some(_) => CONFIRM,
                });
                s.write_all(&(msg.len() as u16).to_le_bytes())?;
                s.write_all(&msg)?;
                let mut len = [0u8; 2];
                s.read_exact(&mut len)?;
                if u16::from_le_bytes(len) as usize != msg.len() {
                    return Err(io::Error::other("bad key exchange"));
                }
                let mut theirs = vec![0u8; msg.len()];
                s.read_exact(&mut theirs)?;
                if commitment(&theirs) != commit {
                    return Err(io::Error::other("bad key exchange: not what the request committed to"));
                }
                theirs
            } else {
                if (len & !(ONE_TIME | REQUEST)) as usize != msg.len() {
                    return Err(io::Error::other("bad key exchange"));
                }
                let mut theirs = vec![0u8; msg.len()];
                s.read_exact(&mut theirs)?;
                s.write_all(&(msg.len() as u16).to_le_bytes())?;
                s.write_all(&msg)?;
                theirs
            };
            let came = if request {
                Came::Request(String::new())
            } else if once && one_time.is_some() {
                Came::OneTime
            } else {
                Came::Lasting
            };
            (state, msg, theirs, came)
        }
    };
    let _ = &msg;
    let shared = state.finish(&theirs).map_err(|_| io::Error::other("bad key exchange"))?;
    let hk = hkdf::Hkdf::<sha2::Sha256>::new(None, &shared);
    let (mut v2a, mut a2v) = ([0u8; 32], [0u8; 32]);
    hk.expand(b"viewer to agent", &mut v2a).map_err(|_| io::Error::other("hkdf"))?;
    hk.expand(b"agent to viewer", &mut a2v).map_err(|_| io::Error::other("hkdf"))?;
    let mut binding = [0u8; 32];
    hk.expand(b"sshremote trust", &mut binding).map_err(|_| io::Error::other("hkdf"))?;
    let (send, recv) = if viewer { (v2a, a2v) } else { (a2v, v2a) };
    // Without a password, the code both sides show: the same only when nobody stands between.
    if let Came::Request(code) = &mut came {
        let mut c = [0u8; 4];
        hk.expand(b"sshremote code", &mut c).map_err(|_| io::Error::other("hkdf"))?;
        let n = u32::from_be_bytes(c) % 1_000_000;
        *code = format!("{:03} {:03}", n / 1000, n % 1000);
    }
    let line = Arc::new(Line {
        out: Mutex::new(Out { seal: Sealer::new(&send), wire: Wire::Tcp(s.try_clone()?), headers: false }),
        viewer,
        tcp: s.try_clone()?,
        udp: Mutex::new(None),
        tcp_path: Mutex::new(None),
        udp_ready: Condvar::new(),
        taken: AtomicBool::new(false),
        straight: Mutex::new(None),
        moved: AtomicU8::new(0),
        cut: AtomicBool::new(false),
        ports_only,
        punch,
        answer: Mutex::new(None),
        tried: AtomicU8::new(0),
        ended: AtomicBool::new(false),
        code: if let Came::Request(c) = &came { Some(c.clone()) } else { None },
        held: AtomicBool::new(!viewer && matches!(came, Came::Request(_))),
        sent: AtomicU64::new(0),
        idle: Mutex::new(None),
    });
    let mut w = SealedWriter { line: line.clone(), buf: Vec::new() };
    let mut r = SealedReader { line, wire: Wire::Tcp(s), seal: Sealer::new(&recv), plain: Vec::new(), at: 0, limit: CONFIRM.len(), headers: false };
    // The viewer proves the password first: the agent answers only a right one, so a guess
    // cannot be checked against the agent's answer and dropped before it counts as wrong.
    let mut got = [0u8; CONFIRM.len()];
    if viewer {
        w.write_all(CONFIRM)?;
        w.flush()?;
        extend(VERDICT_LIMIT);
        // A computer that did not take the password closes the connection without a word.
        let refused = |e: io::Error, what: &str| match e.kind() {
            _ if late() => io::Error::new(io::ErrorKind::TimedOut, "the computer did not answer the password in time"),
            io::ErrorKind::UnexpectedEof | io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted => io::Error::new(io::ErrorKind::PermissionDenied, what.to_string()),
            _ => e,
        };
        // A computer that does not know requests takes one for a wrong password.
        r.read_exact(&mut got).map_err(|e| refused(e, if matches!(came, Came::Request(_)) { NO_REQUESTS_OR_OLD } else { "wrong password" }))?;
        // A request the computer does not take, or not now.
        if got == NEEDS_PASSWORD {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, NO_REQUESTS));
        }
        if got == BUSY {
            return Err(io::Error::other(REQUEST_BUSY));
        }
        // The password was right; the computer wants the code too. Never for a request, which
        // gave no password: only someone playing the computer asks then (for a device's token).
        if got == CODE_PLEASE {
            if matches!(came, Came::Request(_)) {
                return Err(io::Error::other("bad key exchange"));
            }
            let Some(code) = code.filter(|c| !c.is_empty()) else {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, CODE_WANTED));
            };
            // A bound token goes as a proof for this exchange alone, never itself.
            let code = match trust_token(code) {
                Some(t) if t.starts_with(BOUND_TOKEN) => format!("{TRUST_MARK}{}", token_proof(&trust_key(t), &binding)),
                _ => code.to_string(),
            };
            w.write_all(code.as_bytes())?;
            w.flush()?;
            extend(VERDICT_LIMIT);
            r.read_exact(&mut got).map_err(|e| refused(e, "wrong code (the password was right)"))?;
            if got == UNTRUSTED {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, NOT_TRUSTED));
            }
        }
        // A computer that lets in only some IDs: this one's shown.
        if got == WHO {
            // A team ticket is made for this device, which shows itself for it.
            got = show_who(&mut r, &mut w, &hk, matches!(came, Came::Team(_)) || own)?;
        }
    } else if let Came::Request(_) = &came {
        // No password to check (and no guess to count): the request is taken or not, and the
        // person at the screen decides after.
        let ct = r.stream_frame()?;
        if !r.open(&ct).is_ok_and(|p| p == CONFIRM) {
            return Err(io::Error::other("bad key exchange"));
        }
        let answer = answer.unwrap_or(NEEDS_PASSWORD);
        if answer == CONFIRM
            && let Some(ids) = ids
        {
            who_is_it(&mut r, &mut w, &hk, ids, false)?;
        }
        w.write_all(answer)?;
        w.flush()?;
        if answer != CONFIRM {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "a request without the password, not taken"));
        }
        got.copy_from_slice(CONFIRM);
        // The empty frame that offers a straight path waits until they are let in (`held`).
    } else {
        // The proof is read as it comes; checking it waits on the judge, with no deadline
        // meanwhile (the network's part is over).
        let ct = r.stream_frame()?;
        deadline.store(u64::MAX, Ordering::Release);
        let right = judge(&mut || r.open(&ct).is_ok_and(|p| p == CONFIRM))?;
        extend(HANDSHAKE_LIMIT);
        if !right {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "wrong password"));
        }
        // Two-step: the code is checked in turn too, and a wrong one counts as a wrong password.
        // A team ticket stands for a person signed in to the team, two-step there.
        if let Some(check) = totp.filter(|_| !matches!(came, Came::Team(_))) {
            w.write_all(CODE_PLEASE)?;
            w.flush()?;
            // Room for a trusted device's token, longer than a code.
            r.limit = TRUST_MOST_LEN;
            let ct = r.stream_frame()?;
            deadline.store(u64::MAX, Ordering::Release);
            let token = std::cell::Cell::new(false);
            let right = judge(&mut || {
                r.open(&ct).is_ok_and(|c| {
                    let c = String::from_utf8_lossy(&c);
                    token.set(trust_token(&c).is_some());
                    check(&c, &binding)
                })
            })?;
            extend(HANDSHAKE_LIMIT);
            // A token checked and not taken is said so: the device forgets it (a busy computer
            // or a broken line says nothing, and it keeps it).
            if !right && token.get() {
                let _ = w.write_all(UNTRUSTED).and_then(|_| w.flush());
            }
            if !right {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "wrong code"));
            }
        }
        if let Came::Team(t) = &came {
            // The ticket was made for one device: the viewer proves it is that one.
            let key = t.key;
            let only = move |_id: &str, k: &[u8; 32]| if crate::team::same(k, &key) { Ok(()) } else { Err(IdRefused::OtherDevice) };
            who_is_it(&mut r, &mut w, &hk, &only, true)?;
        } else if let Some(ids) = ids {
            who_is_it(&mut r, &mut w, &hk, ids, false)?;
        }
        got.copy_from_slice(CONFIRM);
        w.write_all(CONFIRM)?;
        w.flush()?;
        // An empty frame: this side can look for a straight path, if the viewer can.
        if w.line.punch.is_some() {
            w.line.frame(&[], false)?;
        }
    }
    if got != CONFIRM {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "wrong password"));
    }
    // An empty frame: this viewer opens frames whose lengths are sealed too. A newer agent
    // answers with its own so sealed from then on, and then this side's are sealed so as well.
    if viewer {
        w.line.frame(&[], false)?;
    }
    r.limit = MAX_FRAME;
    Ok((r, w, came))
}

/// The agent's side of the handshake, for remote access by ID; `judge` checks the viewer's proof
/// of the password when it allows.
#[cfg(test)]
pub fn handshake_agent(stream: TcpStream, password: &str, judge: Judge) -> io::Result<(SealedReader, SealedWriter)> {
    handshake(stream, password, false, judge)
}

/// `handshake_agent` that also wants the code of the authenticator app set up with `totp`.
/// `punch`: it also looks for a straight path with a viewer that does.
#[cfg(test)]
pub fn handshake_agent_2fa(stream: TcpStream, password: &str, totp: Option<&str>, judge: Judge, punch: Option<Punch>) -> io::Result<(SealedReader, SealedWriter)> {
    handshake_2fa(stream, password, false, judge, totp, punch)
}

/// The agent's side with the passwords it takes: the lasting one, a one-time one, or both (None:
/// that kind is not taken). Also says whether the viewer came in with the one-time password.
/// `requests`: a viewer without a password may ask, and is taken when it says yes (one at a time).
/// `ids`: only some viewers' IDs come in, as it says.
#[allow(clippy::too_many_arguments)]
pub fn handshake_agent_passwords(
    stream: TcpStream,
    permanent: Option<&str>,
    one_time: Option<&str>,
    requests: Option<&dyn Fn() -> bool>,
    two_step: Option<TwoStep>,
    judge: Judge,
    punch: Option<Punch>,
    ids: Option<Ids>,
    team: Option<TeamCheck>,
) -> io::Result<(SealedReader, SealedWriter, Came)> {
    handshake_side(stream, Side::Agent { permanent, one_time, requests, ids, team }, judge, two_step, punch)
}

/// A judge that checks at once.
fn now(check: &mut dyn FnMut() -> bool) -> io::Result<bool> {
    Ok(check())
}

/// The port a computer with remote access answers on directly, on its own network.
pub const DIRECT_PORT: u16 = 7073;

/// What trying a computer straight on this network came to.
enum Straight {
    /// In, at this address.
    In((SealedReader, SealedWriter), String),
    /// The password was turned down at this address, and why.
    Refused(String, String),
    /// Nobody there answered for the ID.
    Missed,
    /// None got in, and one hung up at the word that a connection only forwards.
    Door(String),
}

/// Viewer side: straight to the computer at one of `direct`, until one gets in or refuses.
fn connect_direct(addr: &Address, password: &str, direct: &[String]) -> Straight {
    use std::net::ToSocketAddrs;
    let mut door = None;
    for d in direct {
        let Some(to) = d.to_socket_addrs().ok().and_then(|mut a| a.next()) else { continue };
        let Ok(mut s) = TcpStream::connect_timeout(&to, Duration::from_millis(700)) else { continue };
        let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
        if writeln!(s, "direct {}", addr.id).is_err() || !crate::relaylink::line(&mut s).is_ok_and(|l| l == "ok") {
            continue;
        }
        let _ = s.set_read_timeout(Some(VERDICT_LIMIT + Duration::from_secs(15)));
        let peer = s.peer_addr().ok();
        let pair = match view(s, password, !crate::transport::for_others(), None) {
            Ok(p) => p,
            // (Not tried at the next address: each would count one more wrong password there.)
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => return Straight::Refused(d.clone(), e.to_string()),
            // (The next address may take it; said only if none does.)
            Err(e) if e.to_string().contains(PORTS_REFUSED) => {
                door = Some(e.to_string());
                continue;
            }
            Err(_) => continue,
        };
        // Past the relay from the start, as the window and the probe say.
        *guard(&pair.1.line.straight) = peer;
        pair.1.ender().set_idle_limit(Duration::from_secs(120));
        return Straight::In(pair, d.clone());
    }
    door.map_or(Straight::Missed, Straight::Door)
}

/// How a viewer got in by its ID: `straight` at that address (else through the relay);
/// `refused`, an address found on this network that turned down the password the relay took.
#[derive(Debug, Default, PartialEq)]
pub struct Way {
    pub straight: Option<String>,
    pub refused: Option<String>,
}

/// The computer's side of a direct connection: the viewer names the ID it wants; anything else
/// is turned away before a password is looked at.
pub fn accept_direct(s: &mut TcpStream, id: &str) -> bool {
    let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
    let asked = crate::relaylink::line(s).ok();
    let ok = asked.as_deref().and_then(|l| l.strip_prefix("direct ")) == Some(id);
    ok && writeln!(s, "ok").is_ok()
}

/// Viewer side: reaches the ID straight on this network when it can, else through its relay,
/// and runs the handshake. `proven`: addresses where its password got in before, whose answer
/// stands (a wrong password is not tried again through the relay). `found`: where it answered on
/// this network but has not been proven, which anyone there could have answered for it: a
/// refusal there is put to the relay, which reaches the computer itself.
pub fn connect_via(addr: &Address, password: &str, proven: &[String], found: &[String], relays: &[String]) -> Result<((SealedReader, SealedWriter), Way), String> {
    let fresh = with_ticket(addr, password)?;
    let password = fresh.as_ref();
    // A hang-up at the door here: the error should the relay not reach the computer either.
    let mut door = None;
    match connect_direct(addr, password, proven) {
        Straight::In(pair, at) => return Ok((pair, Way { straight: Some(at), refused: None })),
        Straight::Refused(_, why) => return Err(why),
        Straight::Door(why) => door = Some(why),
        Straight::Missed => {}
    }
    match connect_direct(addr, password, found) {
        Straight::In(pair, at) => return Ok((pair, Way { straight: Some(at), refused: None })),
        // What the computer itself answered through the relay; else what that address said, or
        // a known address's hang-up at the door.
        Straight::Refused(at, why) => {
            let why = if why == NOT_TRUSTED { NOT_TRUSTED_FOUND.to_string() } else { why };
            return connect(&seen_at(addr, relays), password).map(|pair| (pair, Way { straight: None, refused: Some(at) })).map_err(|(answered, e)| if answered { e } else { door.unwrap_or(why) });
        }
        Straight::Door(why) => door = door.or(Some(why)),
        Straight::Missed => {}
    }
    let through = seen_at(addr, relays);
    // (What the computer itself answered through the relay is its answer, never hidden.)
    Ok((connect(&through, password).map_err(|(answered, e)| door.filter(|_| !answered).unwrap_or(e))?, Way::default()))
}

/// The relay to call the computer through: its own, unless that one does not see it and one of
/// `others` (where it said it is reachable too) does. The others are asked only then, all at
/// once and briefly (one that does not answer holds up none of the rest): a computer cannot make
/// its viewers call on relays of its choosing every time.
fn seen_at(addr: &Address, others: &[String]) -> Address {
    if others.is_empty() || addr.for_whom.is_some() || crate::relaylink::online(&addr.id, &addr.relay).unwrap_or(false) {
        return addr.clone();
    }
    let all: Vec<String> = others.iter().filter(|r| **r != addr.relay).take(7).cloned().collect();
    let (tx, rx) = mpsc::channel();
    for (i, r) in all.iter().enumerate() {
        let (tx, id, r) = (tx.clone(), addr.id.clone(), r.clone());
        std::thread::spawn(move || {
            let _ = tx.send((i, crate::relaylink::online(&id, &r).unwrap_or(false)));
        });
    }
    drop(tx);
    let deadline = std::time::Instant::now() + Duration::from_secs(6);
    let mut heard = vec![None; all.len()];
    while let Some(left) = deadline.checked_duration_since(std::time::Instant::now()) {
        let Ok((i, on)) = rx.recv_timeout(left) else { break };
        heard[i] = Some(on);
        // The first of them that sees it, once every one before it has said no.
        if let Some(i) = heard.iter().position(|h| *h != Some(false)).filter(|i| heard[*i] == Some(true)) {
            return Address { relay: all[i].clone(), ..addr.clone() };
        }
        if heard.iter().all(Option::is_some) {
            break;
        }
    }
    // None said yes in time: the one that did first, else its own (which says why not).
    heard.iter().position(|h| *h == Some(true)).map_or_else(|| addr.clone(), |i| Address { relay: all[i].clone(), ..addr.clone() })
}

/// Viewer side: reaches the ID through its relay and runs the handshake.
/// A computer of the person's team (the password is `TEAM_MARK`, maybe with a code or token
/// joined, which a ticket does not need): a fresh ticket from the team server, at each connection.
fn with_ticket<'a>(addr: &Address, password: &'a str) -> Result<std::borrow::Cow<'a, str>, String> {
    if Given::of(password).password == TEAM_MARK {
        // The person's own team sign-in is theirs alone, never a web gateway's visitors'.
        if crate::transport::for_others() {
            return Err("wrong password".into());
        }
        crate::team::client::ticket_password(&addr.id).map(std::borrow::Cow::Owned)
    } else {
        Ok(std::borrow::Cow::Borrowed(password))
    }
}

/// The computer called through its relay; an error says too whether it is the computer's own
/// answer (not a relay or a path that failed).
fn connect(addr: &Address, password: &str) -> Result<(SealedReader, SealedWriter), (bool, String)> {
    let before = |e: String| (false, e);
    let fresh = with_ticket(addr, password).map_err(before)?;
    let password = fresh.as_ref();
    // Dialled as remote access does: port 80 when the relay's own port is shut. For someone
    // else, a relay on this computer is told whom, so their calls are counted as theirs.
    let mut s = match addr.for_whom {
        Some(whom) => crate::relaylink::dial_for(&addr.relay, whom),
        None => crate::relaylink::dial(&addr.relay),
    }
    .map_err(|e| before(e.to_string()))?;
    // A relay that never answers does not hold the viewer.
    let _ = s.set_read_timeout(Some(Duration::from_secs(30)));
    writeln!(s, "viewer {}", addr.id).map_err(|e| before(e.to_string()))?;
    match crate::relaylink::line(&mut s).map_err(|e| before(e.to_string()))?.as_str() {
        "ok" => {}
        other => return Err(before(format!("relay: {other}"))),
    }
    // The agent may make a wrong guess wait its turn and a delay, but not forever.
    let _ = s.set_read_timeout(Some(VERDICT_LIMIT + Duration::from_secs(15)));
    // Once in, a straight path is looked for, unless the person chose the relay always, or the
    // relay is on this computer (the web page's gateway beside it gains nothing from one).
    let local = s.peer_addr().is_ok_and(|a| a.ip().is_loopback());
    // Nor through a proxy: everything goes its way then.
    let punch = (straight_paths() && !local && !lost_lately(&addr.id) && crate::proxy::none()).then(|| Punch { viewer: true, relay: addr.relay.clone(), id: addr.id.clone(), udp: true });
    let answered = |e: &io::Error| e.kind() == io::ErrorKind::PermissionDenied || [PORTS_REFUSED, REQUEST_BUSY].contains(&e.to_string().as_str());
    let pair = view(s, password, !crate::transport::for_others(), punch).map_err(|e| (answered(&e), e.to_string()))?;
    // The agent answers a ping every second: two minutes of nothing is a dead path (a network
    // change, a NAT mapping dropped), and the viewer reconnects instead of freezing.
    pair.1.ender().set_idle_limit(Duration::from_secs(120));
    Ok(pair)
}

/// Whether this viewer looks for straight paths through the routers (on unless turned off).
pub fn straight_paths() -> bool {
    crate::hosts::setting("straight_paths").is_none_or(|v| v != "no")
}

/// Tests: a viewer's and an agent's sealed stream over one connection on this computer; with
/// `punch`, both look for a straight path, asking a relay here where they are seen from.
#[cfg(test)]
pub fn sealed_pair(punch: bool) -> ((SealedReader, SealedWriter), (SealedReader, SealedWriter)) {
    sealed_pair_with(punch, true)
}

/// As `sealed_pair`, the relay here answering `seen` on TCP too; with `udp` false only the
/// straight TCP path is tried.
#[cfg(test)]
pub fn sealed_pair_with(punch: bool, udp: bool) -> ((SealedReader, SealedWriter), (SealedReader, SealedWriter)) {
    let relay = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let at = relay.local_addr().unwrap().to_string();
    // The relay's TCP side on the same port: on this computer it cannot say a router's place.
    if let Ok(seen) = std::net::TcpListener::bind(&at) {
        std::thread::spawn(move || {
            for mut s in seen.incoming().flatten() {
                std::thread::spawn(move || {
                    if crate::relaylink::line(&mut s).is_ok_and(|l| l == "seen") {
                        let _ = writeln!(s, "unknown");
                        let mut b = [0u8; 16];
                        while matches!(s.read(&mut b), Ok(1..)) {}
                    }
                });
            }
        });
    }
    std::thread::spawn(move || {
        let mut b = [0u8; 256];
        while let Ok((n, from)) = relay.recv_from(&mut b) {
            if let Some(a) = crate::udp::reflect_answer(&b[..n], from) {
                let _ = relay.send_to(&a, from);
            }
        }
    });
    let p = |viewer| punch.then(|| Punch { viewer, relay: at.clone(), id: String::new(), udp });
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let agent_punch = p(false);
    let agent = std::thread::spawn(move || {
        let (s, _) = l.accept().unwrap();
        handshake_agent_2fa(s, "pair password", None, &now, agent_punch).unwrap()
    });
    let s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    let viewer = handshake_2fa(s, "pair password", true, &now, None, p(true)).unwrap();
    (viewer, agent.join().unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::thread;

    /// Writes a numbered pattern, a piece at a time, until told to stop; then says how much.
    fn writer(mut w: SealedWriter, stop: Arc<AtomicBool>, salt: u8) -> thread::JoinHandle<usize> {
        thread::spawn(move || {
            let mut sent = 0usize;
            while !stop.load(Ordering::Acquire) {
                let piece: Vec<u8> = (sent..sent + 3001).map(|i| (i % 253) as u8 ^ salt).collect();
                if w.write_all(&piece).and_then(|_| w.flush()).is_err() {
                    break;
                }
                sent += piece.len();
                thread::sleep(Duration::from_millis(2));
            }
            sent
        })
    }

    /// Reads until the end, checking the pattern; says how much came.
    fn reader(mut r: SealedReader, salt: u8) -> thread::JoinHandle<io::Result<usize>> {
        thread::spawn(move || {
            let mut got = 0usize;
            let mut buf = vec![0u8; 1 << 16];
            loop {
                let n = r.read(&mut buf)?;
                if n == 0 {
                    return Ok(got);
                }
                for (i, b) in buf[..n].iter().enumerate() {
                    assert_eq!(*b, ((got + i) % 253) as u8 ^ salt, "byte {} out of order", got + i);
                }
                got += n;
            }
        })
    }

    /// Every way a viewer is turned away is read back from its words, and nothing else is.
    #[test]
    fn refusals_are_read_back_from_their_words() {
        use Refusal::*;
        let team = team_only().to_string();
        for (words, r) in [
            (NO_REQUESTS, Some(NoRequests)),
            (NO_REQUESTS_OR_OLD, Some(NoRequests)),
            (NOT_FROM_HERE_WORDS, Some(NotFromHere)),
            (REQUEST_BUSY, Some(RequestBusy)),
            (CODE_WANTED, Some(CodeWanted)),
            (NOT_TRUSTED, Some(CodeWanted)),
            ("wrong code (the password was right)", Some(WrongCode)),
            ("wrong code", Some(WrongCode)),
            ("wrong password", Some(WrongPassword)),
            ("wrong password or tampered stream", Some(WrongPassword)),
            ("relay: offline", Some(Offline)),
            ("relay: no agent with that id", Some(Offline)),
            ("relay: the computer did not answer", Some(NoAnswer)),
            ("relay: too many attempts; wait a minute", Some(TooMany)),
            ("the computer did not answer the password in time", None),
            (team.as_str(), None),
            ("Connection refused (os error 111)", None),
        ] {
            assert_eq!(Refusal::of(words), r, "{words}");
        }
        assert!(CodeWanted.wants_code() && WrongCode.wants_code() && !WrongPassword.wants_code());
    }

    /// Two sides that both look for a straight path move to it while the stream runs both
    /// ways: nothing lost or out of order across the move, the first connection let go, and
    /// the end still heard.
    #[test]
    fn a_relayed_stream_moves_to_a_straight_path() {
        let ((vr, vw), (ar, aw)) = sealed_pair(true);
        let (ve, ae) = (vw.ender(), aw.ender());
        let tcp = vw.line.tcp.try_clone().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let (w1, w2) = (writer(vw, stop.clone(), 1), writer(aw, stop.clone(), 2));
        let (r1, r2) = (reader(ar, 1), reader(vr, 2));
        let started = std::time::Instant::now();
        while (ve.straight().is_none() || ae.straight().is_none()) && started.elapsed() < Duration::from_secs(10) {
            thread::sleep(Duration::from_millis(50));
        }
        assert!(ve.straight().is_some() && ae.straight().is_some(), "both on the straight path");
        thread::sleep(Duration::from_millis(500));
        // The first connection is shut once both moved.
        let mut b = [0u8; 1];
        let _ = tcp.set_read_timeout(Some(Duration::from_secs(2)));
        assert!(matches!((&tcp).read(&mut b), Ok(0) | Err(_)), "the first connection let go");
        stop.store(true, Ordering::Release);
        let (sent1, sent2) = (w1.join().unwrap(), w2.join().unwrap());
        thread::sleep(Duration::from_millis(300));
        // The viewer ends: the agent hears it; then the agent ends, and the viewer hears that
        // (a read under way on Windows is woken by the other side's end, not by its own).
        ve.end();
        assert_eq!(r1.join().unwrap().unwrap(), sent1);
        ae.end();
        assert_eq!(r2.join().unwrap().unwrap(), sent2);
    }

    /// The same with the straight TCP path alone (UDP left out): both move onto one connection
    /// both took, and the stream runs on whole.
    #[test]
    fn a_relayed_stream_moves_to_a_straight_tcp_path() {
        let ((vr, vw), (ar, aw)) = sealed_pair_with(true, false);
        let (ve, ae) = (vw.ender(), aw.ender());
        let stop = Arc::new(AtomicBool::new(false));
        let (w1, w2) = (writer(vw, stop.clone(), 1), writer(aw, stop.clone(), 2));
        let (r1, r2) = (reader(ar, 1), reader(vr, 2));
        let started = std::time::Instant::now();
        while (ve.straight().is_none() || ae.straight().is_none()) && started.elapsed() < Duration::from_secs(12) {
            thread::sleep(Duration::from_millis(50));
        }
        assert!(ve.straight().is_some() && ae.straight().is_some(), "both on the straight TCP path");
        assert!(guard(&ve.0.udp).is_none() && guard(&ve.0.tcp_path).is_some(), "by TCP");
        thread::sleep(Duration::from_millis(500));
        stop.store(true, Ordering::Release);
        let (sent1, sent2) = (w1.join().unwrap(), w2.join().unwrap());
        thread::sleep(Duration::from_millis(300));
        ve.finish();
        ae.finish();
        assert_eq!(r1.join().unwrap().unwrap(), sent1);
        assert_eq!(r2.join().unwrap().unwrap(), sent2);
    }

    /// Someone who asked without a password learns nothing of the computer's addresses, and
    /// goes no straight path, until let in (the screen's first pictures come).
    #[test]
    fn a_request_goes_straight_only_once_let_in() {
        let relay = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let at = relay.local_addr().unwrap().to_string();
        thread::spawn(move || {
            let mut b = [0u8; 256];
            while let Ok((n, from)) = relay.recv_from(&mut b) {
                if let Some(a) = crate::udp::reflect_answer(&b[..n], from) {
                    let _ = relay.send_to(&a, from);
                }
            }
        });
        let p = |viewer| Some(Punch { viewer, relay: at.clone(), id: String::new(), udp: true });
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let agent_punch = p(false);
        let agent = thread::spawn(move || {
            let (s, _) = l.accept().unwrap();
            let take = || true;
            handshake_agent_passwords(s, Some("lasting"), None, Some(&take), None, &now, agent_punch, None, None).unwrap()
        });
        let (vr, vw) = handshake_2fa(TcpStream::connect(("127.0.0.1", port)).unwrap(), "", true, &now, None, p(true)).unwrap();
        let (ar, aw, came) = agent.join().unwrap();
        assert!(matches!(came, Came::Request(_)));
        let (ve, ae) = (vw.ender(), aw.ender());
        let (r1, r2) = (reader(ar, 7), reader(vr, 8));
        thread::sleep(Duration::from_secs(2));
        assert!(ve.straight().is_none() && ae.straight().is_none(), "nothing straight while asking");
        let stop = Arc::new(AtomicBool::new(false));
        let w2 = writer(aw, stop.clone(), 8);
        let started = std::time::Instant::now();
        while (ve.straight().is_none() || ae.straight().is_none()) && started.elapsed() < Duration::from_secs(10) {
            thread::sleep(Duration::from_millis(50));
        }
        assert!(ve.straight().is_some() && ae.straight().is_some(), "straight once the screen flows");
        stop.store(true, Ordering::Release);
        let sent2 = w2.join().unwrap();
        thread::sleep(Duration::from_millis(300));
        drop(vw);
        ve.end();
        assert_eq!(r2.join().unwrap().unwrap(), sent2);
        let _ = r1.join();
    }

    /// A side that does not look for one (an older version, or turned off) keeps the stream
    /// where it is, and nothing extra reaches it.
    #[test]
    fn without_both_sides_looking_the_stream_stays() {
        let ((vr, vw), (ar, aw)) = sealed_pair(false);
        let (ve, ae) = (vw.ender(), aw.ender());
        let stop = Arc::new(AtomicBool::new(false));
        let (w1, w2) = (writer(vw, stop.clone(), 3), writer(aw, stop.clone(), 4));
        let (r1, r2) = (reader(ar, 3), reader(vr, 4));
        thread::sleep(Duration::from_secs(2));
        assert!(ve.straight().is_none() && ae.straight().is_none());
        stop.store(true, Ordering::Release);
        let (sent1, sent2) = (w1.join().unwrap(), w2.join().unwrap());
        thread::sleep(Duration::from_millis(200));
        // Each side's end reaches the other (on Windows a socket shut here does not wake a read
        // waiting on it here).
        ae.end();
        assert_eq!(r2.join().unwrap().unwrap(), sent2);
        ve.end();
        assert_eq!(r1.join().unwrap().unwrap(), sent1);
    }

    /// Reads until `want` bytes came, or the stream failed.
    fn read_some(r: &mut SealedReader, want: usize) -> io::Result<Vec<u8>> {
        let mut got = vec![0u8; want];
        r.read_exact(&mut got).map(|()| got)
    }

    /// Writes one frame as someone on the way would leave it: sealed as `sealed_as` says (a
    /// control frame or not), its length marked as `marked`.
    fn forged(w: &SealedWriter, plain: &[u8], sealed_as: bool, marked: bool) {
        let mut out = guard(&w.line.out);
        let nonce = out.seal.nonce();
        let head = |c: bool| ((plain.len() + 16) as u32 | if c { CONTROL } else { 0 }).to_le_bytes();
        let ct = out.seal.cipher.encrypt(&nonce, Payload { msg: plain, aad: &head(sealed_as) }).unwrap();
        out.wire.write_all(&head(marked)).unwrap();
        out.wire.write_all(&ct).unwrap();
    }

    /// Two newer sides seal each frame's length with it once each heard the other can open such
    /// frames: a frame whose mark as a control frame was changed on the way is refused, either way.
    #[test]
    fn newer_sides_seal_their_frames_lengths() {
        for (sealed_as, marked, plain) in [(false, true, &b"move"[..]), (true, false, &b"answer mac"[..])] {
            let ((mut vr, mut vw), (mut ar, mut aw)) = sealed_pair(false);
            // The agent's answer to the viewer's word is its first frame sealed whole.
            aw.write_all(b"first").unwrap();
            aw.flush().unwrap();
            assert_eq!(read_some(&mut vr, 5).unwrap(), b"first");
            vw.write_all(b"hello").unwrap();
            vw.flush().unwrap();
            assert_eq!(read_some(&mut ar, 5).unwrap(), b"hello");
            aw.write_all(b"again").unwrap();
            aw.flush().unwrap();
            assert_eq!(read_some(&mut vr, 5).unwrap(), b"again");
            vw.write_all(b"after").unwrap();
            vw.flush().unwrap();
            assert_eq!(read_some(&mut ar, 5).unwrap(), b"after");
            assert!(vw.line.headers_sealed() && aw.line.headers_sealed() && vr.headers && ar.headers, "both seal lengths");
            forged(&aw, plain, sealed_as, marked);
            let e = read_some(&mut vr, 1).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::PermissionDenied, "{e}");
        }
    }

    /// A newer viewer's frames open as an older agent opens them (lengths not sealed) for as long
    /// as the agent does not say it can open more: one that never says so reads all of them.
    #[test]
    fn an_older_agent_reads_a_newer_viewer() {
        let ((_vr, mut vw), (mut ar, _aw)) = sealed_pair(false);
        vw.write_all(b"hello").unwrap();
        vw.flush().unwrap();
        // As an older agent reads: lengths outside the seal, an empty frame passed over.
        let mut frames = Vec::new();
        while frames.len() < 2 {
            let (head, ct) = ar.sealed_frame().unwrap().unwrap();
            frames.push((head, ar.open(&ct).unwrap()));
        }
        assert_eq!(frames, vec![(16, Vec::new()), (21, b"hello".to_vec())]);
        assert!(!vw.line.headers_sealed());
    }

    /// A write larger than a frame goes out in several, and arrives whole.
    #[test]
    fn a_large_write_arrives_whole() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let agent = thread::spawn(move || {
            let (s, _) = l.accept().unwrap();
            let (mut r, _w) = handshake_agent(s, "secret password", &now).unwrap();
            let mut got = vec![0u8; 3 << 19];
            r.read_exact(&mut got).map(|()| got)
        });
        let s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let (_r, mut w) = handshake(s, "secret password", true, &now).unwrap();
        let sent: Vec<u8> = (0..3usize << 19).map(|i| (i % 251) as u8).collect();
        w.write_all(&sent).unwrap();
        w.flush().unwrap();
        assert_eq!(agent.join().unwrap().unwrap(), sent);
    }

    /// Before the password is proven only exact sizes are taken: a peer declaring a longer key
    /// exchange is refused at once instead of being waited for.
    #[test]
    fn a_wrong_size_key_exchange_is_refused() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let agent = thread::spawn(move || {
            let (s, _) = l.accept().unwrap();
            handshake_agent(s, "secret password", &now).map(|_| ())
        });
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.write_all(&256u16.to_le_bytes()).unwrap();
        s.write_all(&[0u8; 8]).unwrap();
        let started = std::time::Instant::now();
        assert!(agent.join().unwrap().is_err());
        assert!(started.elapsed() < Duration::from_secs(2), "refused, not waited for");
    }

    #[test]
    fn addresses() {
        assert_eq!(
            Address::parse("sshremote://123456789"),
            Some(Address { id: "123456789".into(), relay: crate::access::DEFAULT_RELAY.into(), for_whom: None })
        );
        assert_eq!(
            Address::parse("sshremote://123456789@relay.example:9000"),
            Some(Address { id: "123456789".into(), relay: "relay.example:9000".into(), for_whom: None })
        );
        assert_eq!(Address::parse("sshremote://10.0.0.5"), None);
        assert_eq!(Address::parse("user@host"), None);
    }

    fn pair(pw_agent: &'static str, pw_viewer: &'static str) -> (io::Result<String>, io::Result<()>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let agent = thread::spawn(move || -> io::Result<()> {
            let (s, _) = l.accept()?;
            let (_r, mut w) = handshake(s, pw_agent, false, &now)?;
            w.write_all(b"hello over the sealed stream")?;
            w.flush()
        });
        let viewer = (|| {
            let s = TcpStream::connect(("127.0.0.1", port))?;
            let (mut r, _w) = handshake(s, pw_viewer, true, &now)?;
            let mut buf = [0u8; 28];
            r.read_exact(&mut buf)?;
            Ok(String::from_utf8_lossy(&buf).into_owned())
        })();
        (viewer, agent.join().unwrap())
    }

    /// A viewer that stops halfway through the exchange holds nothing: only checking a proof
    /// takes the agent's turn, so the next viewer gets in at once.
    #[test]
    fn a_stalled_viewer_does_not_hold_the_turn() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let turn = Arc::new(std::sync::Mutex::new(()));
        let agent = {
            let turn = turn.clone();
            thread::spawn(move || {
                let mut done = Vec::new();
                for _ in 0..2 {
                    let (s, _) = l.accept().unwrap();
                    let turn = turn.clone();
                    done.push(thread::spawn(move || {
                        let judge = |check: &mut dyn FnMut() -> bool| -> io::Result<bool> {
                            let _t = turn.lock().unwrap();
                            Ok(check())
                        };
                        handshake_agent(s, "123456789", &judge).map(|_| ())
                    }));
                }
                done
            })
        };
        // The first sends a key exchange message's length and nothing more.
        let mut stall = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stall.write_all(&[32, 0]).unwrap();
        let started = std::time::Instant::now();
        let s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        assert!(handshake(s, "123456789", true, &now).is_ok());
        assert!(started.elapsed() < Duration::from_secs(3), "in at once: {:?}", started.elapsed());
        drop(stall);
        for h in agent.join().unwrap() {
            let _ = h.join();
        }
    }

    /// An older computer reached at a straight address that hangs up at the word at the door
    /// is told as that, not passed over for the relay (which could not stand in for it).
    #[test]
    fn a_hang_up_at_the_door_on_a_straight_address_is_kept() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = l.local_addr().unwrap().to_string();
        thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut line = String::new();
            std::io::BufRead::read_line(&mut std::io::BufReader::new(s.try_clone().unwrap()), &mut line).unwrap();
            s.write_all(b"ok\n").unwrap();
            let mut len = [0u8; 2];
            let _ = s.read_exact(&mut len);
        });
        let addr = Address { id: "123456789".into(), relay: "127.0.0.1:1".into(), ..Address::default() };
        match connect_direct(&addr, &format!("{PORTS_MARK}door password 1"), &[at]) {
            Straight::Door(why) => assert!(why.contains(PORTS_REFUSED), "{why}"),
            Straight::Refused(..) => panic!("taken for a wrong password"),
            Straight::In(..) => panic!("in"),
            Straight::Missed => panic!("passed over"),
        }
    }

    /// One address that hangs up at the word at the door does not keep the next from taking the
    /// connection (a passing drop there marks nothing).
    #[test]
    fn a_hang_up_at_one_address_leaves_the_next_to_take_it() {
        let hangs = TcpListener::bind("127.0.0.1:0").unwrap();
        let takes = TcpListener::bind("127.0.0.1:0").unwrap();
        let (a, b) = (hangs.local_addr().unwrap().to_string(), takes.local_addr().unwrap().to_string());
        thread::spawn(move || {
            let (mut s, _) = hangs.accept().unwrap();
            let mut line = String::new();
            std::io::BufRead::read_line(&mut std::io::BufReader::new(s.try_clone().unwrap()), &mut line).unwrap();
            s.write_all(b"ok\n").unwrap();
            let _ = s.read_exact(&mut [0u8; 2]);
        });
        let agent = thread::spawn(move || {
            let (mut s, _) = takes.accept().unwrap();
            let mut line = [0u8; 1];
            while s.read_exact(&mut line).is_ok() && line[0] != b'\n' {}
            s.write_all(b"ok\n").unwrap();
            handshake(s, "door password 1", false, &now).map(|(_r, w)| w.ports_only())
        });
        let addr = Address { id: "123456789".into(), relay: "127.0.0.1:1".into(), ..Address::default() };
        match connect_direct(&addr, &format!("{PORTS_MARK}door password 1"), &[a, b.clone()]) {
            Straight::In(_, at) => assert_eq!(at, b),
            Straight::Door(why) | Straight::Refused(_, why) => panic!("{why}"),
            Straight::Missed => panic!("passed over"),
        }
        assert!(agent.join().unwrap().unwrap(), "the word reached the one that took it");
    }

    /// A computer older than the word at the door hangs up at it (it reads the bit as part of
    /// the length): the viewer says so in words it can tell apart, to come again without it.
    #[test]
    fn a_hang_up_at_the_door_is_told_apart() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = l.local_addr().unwrap();
        let old = thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut len = [0u8; 2];
            s.read_exact(&mut len).unwrap();
            u16::from_le_bytes(len) & PORTS != 0
        });
        let e = handshake(TcpStream::connect(at).unwrap(), &format!("{PORTS_MARK}door password 1"), true, &now).err().unwrap();
        assert!(old.join().unwrap(), "the bit was sent");
        assert!(e.to_string().contains(PORTS_REFUSED), "{e}");
    }

    /// A viewer that only forwards says so with its first word, and the agent's side knows it
    /// once they are through; one that does not say so is not taken for one.
    #[test]
    fn a_viewer_says_at_the_door_that_it_only_forwards() {
        for (given, ports) in [(format!("{PORTS_MARK}door password 1"), true), ("door password 1".to_string(), false)] {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let at = l.local_addr().unwrap();
            let agent = thread::spawn(move || {
                let (s, _) = l.accept().unwrap();
                handshake(s, "door password 1", false, &now).map(|(_r, w)| w.ports_only())
            });
            let viewer = handshake(TcpStream::connect(at).unwrap(), &given, true, &now);
            assert!(viewer.is_ok(), "{:?}", viewer.err());
            assert_eq!(agent.join().unwrap().unwrap(), ports);
        }
    }

    #[test]
    fn matching_passwords_open_a_sealed_stream() {
        let (v, a) = pair("123456789", "123456789");
        assert_eq!(v.unwrap(), "hello over the sealed stream");
        assert!(a.is_ok());
    }

    /// Straight to a computer on this network: in with its ID and password; a wrong password
    /// is an answer (no second try through the relay); another ID is no answer at all.
    #[test]
    fn a_computer_on_this_network_is_reached_straight() {
        let serve = |pw: &'static str| {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let at = l.local_addr().unwrap().to_string();
            thread::spawn(move || {
                let (mut s, _) = l.accept().unwrap();
                if accept_direct(&mut s, "482913075") {
                    let _ = handshake_agent(s, pw, &now);
                }
            });
            at
        };
        let addr = Address { id: "482913075".into(), relay: "relay.example".into(), for_whom: None };
        let at = serve("right one");
        assert!(matches!(connect_direct(&addr, "right one", std::slice::from_ref(&at)), Straight::In(_, a) if a == at));
        let at = serve("right one");
        assert!(matches!(connect_direct(&addr, "wrong one", std::slice::from_ref(&at)), Straight::Refused(a, _) if a == at));
        let other = Address { id: "111222333".into(), relay: "relay.example".into(), for_whom: None };
        let at = serve("right one");
        assert!(matches!(connect_direct(&other, "right one", &[at]), Straight::Missed));
        // Nobody there: no answer, quickly.
        assert!(matches!(connect_direct(&addr, "right one", &["127.0.0.1:1".into()]), Straight::Missed));
    }

    /// Anyone on this network can answer for an ID. A refusal at an address found there is put
    /// to the relay, which reaches the computer itself: an impostor is found out and the viewer
    /// gets in; a wrong password is still wrong. At a proven address a refusal stands, and the
    /// relay is not asked.
    #[test]
    fn an_impostor_on_this_network_is_put_to_the_relay() {
        let straight = |pw: &'static str| {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let at = l.local_addr().unwrap().to_string();
            thread::spawn(move || {
                let (mut s, _) = l.accept().unwrap();
                if accept_direct(&mut s, "482913075") {
                    let _ = handshake_agent(s, pw, &now);
                }
            });
            at
        };
        // A relay that hands the viewer to the computer, and counts the viewers it took.
        let relay = |pw: &'static str| {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let at = l.local_addr().unwrap().to_string();
            let asked = Arc::new(AtomicU64::new(0));
            let count = asked.clone();
            thread::spawn(move || {
                while let Ok((mut s, _)) = l.accept() {
                    count.fetch_add(1, Ordering::SeqCst);
                    if crate::relaylink::line(&mut s).is_ok_and(|l| l == "viewer 482913075") && writeln!(s, "ok").is_ok() {
                        thread::spawn(move || handshake_agent(s, pw, &now));
                    }
                }
            });
            (Address { id: "482913075".into(), relay: at, for_whom: None }, asked)
        };
        let (addr, asked) = relay("right one");
        let fake = straight("an impostor's guess");
        let (_, way) = connect_via(&addr, "right one", &[], std::slice::from_ref(&fake), &[]).unwrap();
        assert_eq!(way, Way { straight: None, refused: Some(fake) }, "in through the relay, the impostor named");
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        let real = straight("right one");
        assert!(connect_via(&addr, "wrong one", &[], &[real], &[]).is_err_and(|e| e.contains("wrong password")), "wrong is wrong both ways");
        let real = straight("right one");
        let ((_, w), way) = connect_via(&addr, "right one", &[], std::slice::from_ref(&real), &[]).unwrap();
        assert_eq!(way, Way { straight: Some(real.clone()), refused: None });
        assert_eq!(w.ender().straight().map(|a| a.to_string()), Some(real), "shown as past the relay");
        let (addr, asked) = relay("right one");
        let proven = straight("someone else's");
        assert!(connect_via(&addr, "right one", &[proven], &[], &[]).is_err_and(|e| e.contains("wrong password")));
        assert_eq!(asked.load(Ordering::SeqCst), 0, "a proven address's word stands");
    }

    /// A hang-up at the door on this network is the answer when the relay does not reach the
    /// computer (nobody by its ID, or too many tries), also over an unproven address's refusal;
    /// whatever the computer itself answers through the relay is never hidden.
    #[test]
    fn a_hang_up_at_the_door_is_said_unless_the_computer_answers() {
        let id = "482913075";
        // An older computer: it hangs up after the first word, here or behind a relay.
        let hang_up = |mut s: TcpStream| {
            let _ = s.read_exact(&mut [0u8; 2]);
        };
        let door = || {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let at = l.local_addr().unwrap().to_string();
            thread::spawn(move || {
                let (mut s, _) = l.accept().unwrap();
                if accept_direct(&mut s, id) {
                    hang_up(s);
                }
            });
            at
        };
        let refuses = || {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let at = l.local_addr().unwrap().to_string();
            thread::spawn(move || {
                let (mut s, _) = l.accept().unwrap();
                if accept_direct(&mut s, id) {
                    let _ = handshake_agent(s, "someone else's", &now);
                }
            });
            at
        };
        // A relay that says `says`, or hands the viewer to an older computer, one that takes
        // "right one", or one whose team's people alone come in.
        let relay = |says: &'static str| {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let at = l.local_addr().unwrap().to_string();
            thread::spawn(move || {
                while let Ok((mut s, _)) = l.accept() {
                    if crate::relaylink::line(&mut s).is_ok_and(|l| l == format!("viewer {id}")) && writeln!(s, "{}", if says.contains(' ') { says } else { "ok" }).is_ok() {
                        thread::spawn(move || match says {
                            "old" => hang_up(s),
                            "team" => drop(handshake_agent_passwords(s, None, None, None, None, &now, None, None, Some(&|_| None))),
                            "code" => drop(handshake_agent_2fa(s, "right one", Some(&crate::totp::new_secret()), &now, None)),
                            // (Not this program: what it says is no answer.)
                            "junk" => {
                                let _ = s.write_all(&[1, 0]);
                            }
                            _ => drop(handshake_agent(s, "right one", &now)),
                        });
                    }
                }
            });
            Address { id: id.into(), relay: at, for_whom: None }
        };
        let given = format!("{PORTS_MARK}wrong one");
        let gone = Address { id: id.into(), relay: "127.0.0.1:1".into(), for_whom: None };
        let e = connect_via(&gone, &given, &[door()], &[], &[]).err().unwrap();
        assert!(e.contains(PORTS_REFUSED), "the relay did not reach it: {e}");
        for says in ["offline now", "too many attempts; wait a minute"] {
            let e = connect_via(&relay(says), &given, &[door()], &[refuses()], &[]).err().unwrap();
            assert!(e.contains(PORTS_REFUSED), "{says}: {e}");
        }
        let e = connect_via(&relay("junk"), &given, &[door()], &[refuses()], &[]).err().unwrap();
        assert!(e.contains(PORTS_REFUSED), "a path that failed: {e}");
        let e = connect_via(&relay("junk"), &given, &[], &[refuses()], &[]).err().unwrap();
        assert!(e.contains("wrong password"), "a path that failed: {e}");
        // A known address's refusal stands, whatever hung up before it.
        let e = connect_via(&relay("right"), &given, &[door(), refuses()], &[], &[]).err().unwrap();
        assert!(e.contains("wrong password"), "a known refusal: {e}");
        let e = connect_via(&relay("right"), &given, &[door()], &[], &[]).err().unwrap();
        assert!(e.contains("wrong password"), "the computer's own answer: {e}");
        let e = connect_via(&relay("team"), &given, &[door()], &[], &[]).err().unwrap();
        assert!(!e.contains(PORTS_REFUSED), "the computer's own answer: {e}");
        let e = connect_via(&relay("old"), &given, &[], &[refuses()], &[]).err().unwrap();
        assert!(e.contains(PORTS_REFUSED), "older, not a wrong password: {e}");
        // Nor is it hidden by what an unproven address here said.
        let e = connect_via(&relay("code"), &format!("{PORTS_MARK}right one"), &[], &[refuses()], &[]).err().unwrap();
        assert_eq!(e, CODE_WANTED, "the computer's own answer");
    }

    /// A computer that wants a code: refused without it, or with a wrong one, though the
    /// password is right; in with both.
    #[test]
    fn two_step_wants_the_code_too() {
        let secret = crate::totp::new_secret();
        let serve = |secret: String| {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let at = l.local_addr().unwrap();
            thread::spawn(move || {
                let (s, _) = l.accept().unwrap();
                let _ = handshake_agent_2fa(s, "pw for both", Some(&secret), &now, None);
            });
            at
        };
        let viewer = |pw: String, at| handshake(TcpStream::connect(at).unwrap(), &pw, true, &now).map(|_| ()).map_err(|e| e.to_string());
        assert_eq!(viewer("pw for both".into(), serve(secret.clone())), Err(CODE_WANTED.to_string()));
        assert!(viewer(format!("pw for both{CODE_SEP}000000"), serve(secret.clone())).is_err_and(|e| e.contains("wrong code")) || crate::totp::check(&secret, "000000"));
        let code = crate::totp::now(&secret);
        assert!(viewer(format!("pw for both{CODE_SEP}{code}"), serve(secret.clone())).is_ok());
        assert!(viewer(format!("wrong pw{CODE_SEP}{code}"), serve(secret)).is_err_and(|e| e.contains("wrong password")));
    }

    /// A trusted device's token stands in for the code; any other, or none, does not.
    #[test]
    fn a_trusted_device_gives_its_token_for_the_code() {
        let secret = crate::totp::new_secret();
        let serve = |secret: String| {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let at = l.local_addr().unwrap();
            thread::spawn(move || {
                let (s, _) = l.accept().unwrap();
                let check = |c: &str, _: &[u8; 32]| c.strip_prefix(TRUST_MARK).map_or_else(|| crate::totp::check(&secret, c), |t| t == "7e".repeat(32));
                let _ = handshake_agent_passwords(s, Some("pw for both"), None, None, Some(&check), &now, None, None, None);
            });
            at
        };
        let viewer = |pw: String, at| handshake(TcpStream::connect(at).unwrap(), &pw, true, &now).map(|_| ()).map_err(|e| e.to_string());
        let token = "7e".repeat(32);
        assert!(viewer(format!("pw for both{CODE_SEP}{TRUST_MARK}{token}"), serve(secret.clone())).is_ok(), "a token as long as those given");
        assert_eq!(viewer(format!("pw for both{CODE_SEP}{TRUST_MARK}other"), serve(secret.clone())), Err(NOT_TRUSTED.to_string()), "told so, to forget it");
        assert!(viewer(format!("pw for both{CODE_SEP}000000"), serve(secret.clone())).is_err_and(|e| e.contains("wrong code")) || crate::totp::check(&secret, "000000"));
        assert!(viewer(format!("wrong pw{CODE_SEP}{TRUST_MARK}{token}"), serve(secret.clone())).is_err_and(|e| e.contains("wrong password")));
        let code = crate::totp::now(&secret);
        assert!(viewer(format!("pw for both{CODE_SEP}{code}"), serve(secret)).is_ok(), "the code still does");
    }

    /// A token turned down by an address found on this network, which may be another computer's,
    /// is said apart from the computer's own word, which alone makes the device forget it.
    #[test]
    fn only_the_computer_itself_says_a_device_is_trusted_no_longer() {
        let id = "482913075";
        let distrusts = || {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let at = l.local_addr().unwrap().to_string();
            thread::spawn(move || {
                let (mut s, _) = l.accept().unwrap();
                if accept_direct(&mut s, id) {
                    let _ = handshake_agent_2fa(s, "right one", Some(&crate::totp::new_secret()), &now, None);
                }
            });
            at
        };
        let gone = Address { id: id.into(), relay: "127.0.0.1:1".into(), for_whom: None };
        let given = Given::trusted("right one", &format!("{BOUND_TOKEN}{}", "7e".repeat(32)));
        assert_eq!(connect_via(&gone, &given, &[], &[distrusts()], &[]).err().as_deref(), Some(NOT_TRUSTED_FOUND), "found here");
        assert_eq!(connect_via(&gone, &given, &[distrusts()], &[], &[]).err().as_deref(), Some(NOT_TRUSTED), "where it got in before");
    }

    /// A bound token is never given itself: its proof for one exchange is of no use in another.
    #[test]
    fn a_bound_token_goes_only_as_a_proof_for_its_exchange() {
        let token = format!("{BOUND_TOKEN}{}", "5a".repeat(32));
        let key = trust_key(&token);
        // What each exchange's agent was given, and that exchange's binding.
        let seen = Arc::new(Mutex::new(Vec::<(String, [u8; 32])>::new()));
        let serve = |seen: Arc<Mutex<Vec<(String, [u8; 32])>>>| {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let at = l.local_addr().unwrap();
            thread::spawn(move || {
                let (s, _) = l.accept().unwrap();
                let check = |c: &str, b: &[u8; 32]| {
                    seen.lock().unwrap().push((c.to_string(), *b));
                    c.strip_prefix(TRUST_MARK) == Some(token_proof(&key, b).as_str())
                };
                let _ = handshake_agent_passwords(s, Some("pw"), None, None, Some(&check), &now, None, None, None);
            });
            at
        };
        let given = format!("pw{CODE_SEP}{TRUST_MARK}{token}");
        let viewer = |at| handshake(TcpStream::connect(at).unwrap(), &given, true, &now).map(|_| ()).map_err(|e| e.to_string());
        assert_eq!(viewer(serve(seen.clone())), Ok(()));
        assert_eq!(viewer(serve(seen.clone())), Ok(()));
        let seen = seen.lock().unwrap().clone();
        let [(a, ba), (b, bb)] = &seen[..] else { panic!("{seen:?}") };
        assert!(!a.contains(&token[1..]) && !b.contains(&token[1..]), "never the token itself");
        assert_ne!(ba, bb, "each exchange its own");
        assert_ne!(*a, format!("{TRUST_MARK}{}", token_proof(&key, bb)), "of no use in another");
    }

    /// The agent takes the lasting password, the one-time one, or both, and says which came in;
    /// the viewer tells a one-time password by its form, in any case.
    #[test]
    fn one_time_passwords_get_in_only_where_taken() {
        let try_with = |lasting: Option<&'static str>, once: Option<&'static str>, given: &'static str| -> Result<bool, String> {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = l.local_addr().unwrap().port();
            let agent = thread::spawn(move || {
                let (s, _) = l.accept().unwrap();
                handshake_agent_passwords(s, lasting, once, None, None, &now, None, None, None).map(|(_, _, came)| came == Came::OneTime)
            });
            let viewer = handshake(TcpStream::connect(("127.0.0.1", port)).unwrap(), given, true, &now).map(|_| ());
            let used = agent.join().unwrap();
            viewer.map_err(|e| e.to_string())?;
            used.map_err(|e| e.to_string())
        };
        let (lasting, once) = (Some("a lasting one"), Some("k7qp-2mz9"));
        assert_eq!(try_with(lasting, once, "a lasting one"), Ok(false));
        assert_eq!(try_with(lasting, once, "k7qp-2mz9"), Ok(true));
        assert_eq!(try_with(lasting, once, " K7QP-2MZ9 "), Ok(true), "any case, spaces around");
        assert!(try_with(lasting, None, "k7qp-2mz9").is_err(), "one-time passwords off");
        assert!(try_with(None, once, "a lasting one").is_err(), "one-time passwords alone");
        assert!(try_with(lasting, once, "k7qp-2mz8").is_err(), "a wrong one-time password");
        assert!(looks_one_time(&new_one_time()) && !looks_one_time("abcdefgh") && !looks_one_time("k7qp-2mz0"));
    }

    /// Without a password a viewer asks: taken where requests are, refused (with why) where they
    /// are not or one is being answered; both sides show the same code.
    #[test]
    fn a_request_without_a_password_is_taken_only_where_asked_for() {
        let ask = |take: Option<bool>| -> (Result<Option<String>, String>, Result<Came, String>) {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = l.local_addr().unwrap().port();
            let agent = thread::spawn(move || {
                let (s, _) = l.accept().unwrap();
                let gate = move || take == Some(true);
                let requests: Option<&dyn Fn() -> bool> = take.map(|_| &gate as &dyn Fn() -> bool);
                handshake_agent_passwords(s, Some("lasting"), None, requests, None, &now, None, None, None).map(|(_, _, c)| c).map_err(|e| e.to_string())
            });
            let viewer = handshake(TcpStream::connect(("127.0.0.1", port)).unwrap(), "", true, &now).map(|(_, w)| w.ender().code()).map_err(|e| e.to_string());
            (viewer, agent.join().unwrap())
        };
        let (v, a) = ask(Some(true));
        let code = v.unwrap().expect("a code");
        assert_eq!(a.unwrap(), Came::Request(code.clone()), "the same code on both sides");
        assert!(code.len() == 7 && code.as_bytes()[3] == b' ');
        assert_eq!(ask(Some(false)).0.unwrap_err(), REQUEST_BUSY);
        assert_eq!(ask(None).0.unwrap_err(), NO_REQUESTS);
        assert_eq!((CONFIRM.len(), NEEDS_PASSWORD.len(), BUSY.len()), (17, 17, 17));
    }

    /// A computer that lets in only some IDs: the viewer shows its own ID and its device's key,
    /// proven held; a listed one comes in (by password or by asking), one not listed or from
    /// another device than before is turned away and hears why, and one with no ID is told.
    #[test]
    fn a_team_ticket_lets_in_its_person_from_their_own_device() {
        let dir = std::env::temp_dir().join(format!("sshremote-team-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        crate::access::TEST_DIR.with(|d| *d.borrow_mut() = Some(dir.clone()));
        let my_key = crate::relaylink::keypair(crate::access::device_key()).1;
        let team_key = [9u8; 32];
        let ticket = |device: &str, key: [u8; 32], expires: u64| crate::team::Ticket {
            device: device.into(),
            user: "ana".into(),
            display: "Ana".into(),
            rights: 5,
            ask: false,
            key,
            viewer: String::new(),
            expires,
            nonce: "01".into(),
        };
        // The viewer gives `t` with the tag made with `signer`; the computer is 482913075.
        let try_in = |t: crate::team::Ticket, signer: [u8; 32], team_taken: bool| -> (Result<(), String>, Result<Came, String>) {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = l.local_addr().unwrap().port();
            let agent = thread::spawn(move || {
                let (s, _) = l.accept().unwrap();
                let check = |given: &str| {
                    let t = crate::team::check_ticket(given, "482913075").ok()?;
                    Some((crate::team::ticket_tag(&team_key, given), t))
                };
                let team: Option<TeamCheck> = team_taken.then_some(&check);
                handshake_agent_passwords(s, Some("lasting"), None, None, None, &now, None, None, team).map(|(_, _, c)| c).map_err(|e| e.to_string())
            });
            let encoded = t.encode();
            let given = format!("{TEAM_MARK}{encoded}{TEAM_MARK}{}", crate::team::ticket_tag(&signer, &encoded));
            let viewer = handshake(TcpStream::connect(("127.0.0.1", port)).unwrap(), &given, true, &now).map(|_| ()).map_err(|e| e.to_string());
            (viewer, agent.join().unwrap())
        };
        let soon = crate::team::now() + 60;
        let good = ticket("482913075", my_key, soon);
        let (v, a) = try_in(good.clone(), team_key, true);
        assert_eq!(v, Ok(()));
        assert_eq!(a, Ok(Came::Team(good.clone())), "in as the ticket's person");
        assert!(try_in(good.clone(), [1; 32], true).0.unwrap_err().contains("wrong password"), "a tag made without the computer's team key");
        assert!(try_in(ticket("111111111", my_key, soon), team_key, true).1.is_err(), "a ticket for another computer");
        assert!(try_in(ticket("482913075", my_key, soon - 120), team_key, true).1.is_err(), "an old ticket");
        assert_eq!(try_in(ticket("482913075", [3; 32], soon), team_key, true).0.unwrap_err(), OTHER_DEVICE_WORDS, "made for another device");
        assert!(try_in(good, team_key, false).1.is_err(), "a computer in no team takes none");
        // A password still goes as before where tickets are taken.
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let agent = thread::spawn(move || {
            let (s, _) = l.accept().unwrap();
            let check = |_: &str| None;
            handshake_agent_passwords(s, Some("lasting"), None, None, None, &now, None, None, Some(&check)).map(|(_, _, c)| c).map_err(|e| e.to_string())
        });
        assert!(handshake(TcpStream::connect(("127.0.0.1", port)).unwrap(), "lasting", true, &now).is_ok());
        assert_eq!(agent.join().unwrap(), Ok(Came::Lasting));
        // Where the team's people alone come in, a password or a request hears so.
        for given in ["lasting", ""] {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = l.local_addr().unwrap().port();
            let agent = thread::spawn(move || {
                let (s, _) = l.accept().unwrap();
                let check = |_: &str| None;
                handshake_agent_passwords(s, None, None, None, None, &now, None, None, Some(&check)).map(|_| ()).map_err(|e| e.kind())
            });
            let e = handshake(TcpStream::connect(("127.0.0.1", port)).unwrap(), given, true, &now).map(|_| ()).unwrap_err();
            assert_eq!((e.kind(), e.to_string()), (io::ErrorKind::PermissionDenied, team_only().to_string()), "{given:?}");
            assert_eq!(agent.join().unwrap(), Err(io::ErrorKind::PermissionDenied));
        }
        crate::access::TEST_DIR.with(|d| *d.borrow_mut() = None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_some_ids_come_in_each_from_its_own_device() {
        let dir = std::env::temp_dir().join(format!("sshremote-who-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        crate::access::TEST_DIR.with(|d| *d.borrow_mut() = Some(dir.clone()));
        let mut c = crate::access::fresh();
        c.id = "482913075".into();
        crate::access::save(&c).unwrap();
        let my_key = crate::relaylink::keypair(crate::access::device_key()).1;
        let try_in = |given: &'static str, verdict: Result<(), IdRefused>| -> (Result<(), String>, Result<(String, [u8; 32]), String>) {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = l.local_addr().unwrap().port();
            let agent = thread::spawn(move || {
                let (s, _) = l.accept().unwrap();
                let seen = std::sync::Mutex::new(None);
                let ids = |id: &str, key: &[u8; 32]| {
                    *seen.lock().unwrap() = Some((id.to_string(), *key));
                    verdict
                };
                let gate = || true;
                let requests: Option<&dyn Fn() -> bool> = Some(&gate);
                handshake_agent_passwords(s, Some("lasting"), None, requests, None, &now, None, Some(&ids), None).map_err(|e| e.to_string())?;
                seen.into_inner().unwrap().ok_or_else(|| "not asked".to_string())
            });
            let viewer = handshake(TcpStream::connect(("127.0.0.1", port)).unwrap(), given, true, &now).map(|_| ()).map_err(|e| e.to_string());
            (viewer, agent.join().unwrap())
        };
        let (v, a) = try_in("lasting", Ok(()));
        assert_eq!(v, Ok(()));
        assert_eq!(a, Ok(("482913075".to_string(), my_key)), "its ID and its device's key, proven");
        let (v, a) = try_in("", Ok(()));
        assert!(v.is_ok() && a.is_ok(), "asking, too: {v:?} {a:?}");
        let (v, a) = try_in("lasting", Err(IdRefused::NotListed));
        assert_eq!(v.unwrap_err(), format!("{NOT_LISTED_WORDS} (482 913 075)"));
        assert!(a.is_err());
        assert_eq!(try_in("lasting", Err(IdRefused::OtherDevice)).0.unwrap_err(), OTHER_DEVICE_WORDS);
        assert!(try_in("wrong", Ok(())).0.unwrap_err().contains("wrong password"), "the password first, as ever");
        // No ID here yet.
        std::fs::remove_file(dir.join("remote-access.json")).unwrap();
        let (v, a) = try_in("lasting", Ok(()));
        assert_eq!(v.unwrap_err(), NO_ID_WORDS);
        assert!(a.is_err(), "nobody to let in");
        assert_eq!((WHO.len(), NOT_LISTED.len(), OTHER_DEVICE.len()), (CONFIRM.len(), CONFIRM.len(), CONFIRM.len()));
        crate::access::TEST_DIR.with(|d| *d.borrow_mut() = None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_viewer_from_an_address_not_taken_hears_why() {
        // (A tunnel's and a team ticket's too, at once.)
        for password in ["lasting".to_string(), format!("{PORTS_MARK}lasting"), format!("{TEAM_MARK}{}{TEAM_MARK}tag", "t".repeat(400))] {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = l.local_addr().unwrap().port();
            let agent = thread::spawn(move || turn_away_address(&mut l.accept().unwrap().0));
            let started = std::time::Instant::now();
            let e = handshake(TcpStream::connect(("127.0.0.1", port)).unwrap(), &password, true, &now).map(|_| ()).unwrap_err();
            assert_eq!((e.kind(), e.to_string().as_str()), (io::ErrorKind::PermissionDenied, NOT_FROM_HERE_WORDS));
            assert!(started.elapsed() < Duration::from_secs(2), "{password:?} heard it late: {:?}", started.elapsed());
            agent.join().unwrap();
        }
    }

    #[test]
    fn a_wrong_password_is_refused() {
        let (v, a) = pair("123456789", "987654321");
        // The viewer hears only that the connection closed: it says why in words that lead to
        // asking the password again.
        let v = v.unwrap_err();
        assert_eq!((v.kind(), v.to_string().as_str()), (io::ErrorKind::PermissionDenied, "wrong password"));
        // The agent sees the wrong proof itself, so the guess counts against the next one.
        assert_eq!(a.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    }
}
