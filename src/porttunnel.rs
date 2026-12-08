//! Ports forwarded through a computer reached by its ID, each through one session with the
//! computer's agent: a port here that leads to HOST:PORT as the computer sees it (the agent
//! connects there), a SOCKS proxy here that goes out from the computer, and a port on the
//! computer that leads to HOST:PORT as this one sees it (the agent listens there).

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::proto::{TUNNEL_LOCAL, TUNNEL_REMOTE, TUNNEL_SOCKS, ToAgent, ToClient};
use crate::session::{Ev, Session};

/// What a forward does.
#[derive(Clone, Debug, PartialEq)]
pub enum Way {
    /// A port here leads to HOST:PORT as the computer sees it.
    Local(String, u16),
    /// The port on the computer leads to HOST:PORT as this one sees it.
    Remote(String, u16),
    /// The port here is a SOCKS proxy that goes out from the computer.
    Socks,
}

/// Where a forward is.
#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    /// Reaching the computer (whose person may be asked to let it in).
    Starting,
    On,
    Failed(String),
}

/// A forward open now; it closes when dropped.
pub struct Forward {
    part: Arc<Part>,
}

/// One forward, as the connection that carries it holds it.
struct Part {
    /// Its own number, never another's (`PARTS`).
    id: usize,
    way: Way,
    /// Its port: here, or for `Way::Remote` on the computer.
    port: u16,
    status: Mutex<Status>,
    stop: AtomicBool,
    over: AtomicBool,
    /// The port it listens on here, if it does.
    here: Option<u16>,
    /// The connection that carries it now, and where its thread sends who connected.
    link: Mutex<std::sync::Weak<Link>>,
    tx: Mutex<Option<Sender<Event>>>,
}

/// The connection to one computer, which its forwards share where the computer carries
/// several on one (`CAN_SHARED`): they come and go while it is up, and it ends with the last.
struct Link {
    target: crate::transport::Target,
    key: String,
    tx: Sender<Event>,
    state: Mutex<Parts>,
}

#[derive(Default)]
struct Parts {
    parts: Vec<Arc<Part>>,
    /// Its thread has ended: a forward opened now starts another.
    closed: bool,
    /// The computer carries one forward a connection: nothing joins this one.
    solo: bool,
}

/// Sessions opened so far, for a test to count.
#[cfg(test)]
static OPENED: AtomicUsize = AtomicUsize::new(0);

/// Whether each computer takes a viewer that says at the door that it only forwards
/// (`CAN_SHARED`), by address, as it last said and when: kept in the settings folder.
static DOORS: Mutex<Option<HashMap<String, (bool, u64)>>> = Mutex::new(None);

/// How long a computer that did not take it is not asked again: it may be updated meanwhile
/// (asking an older one costs a moment, it hangs up at once).
const NOT_AGAIN_FOR: u64 = 24 * 3600;

fn doors(known: &mut Option<HashMap<String, (bool, u64)>>) -> &mut HashMap<String, (bool, u64)> {
    known.get_or_insert_with(|| {
        let text = crate::hosts::config_dir().and_then(|d| std::fs::read_to_string(d.join("ports-only.json")).ok()).unwrap_or_default();
        // (0.33.30-0.33.32 kept only those that take it, as a list.)
        serde_json::from_str(&text).ok().or_else(|| serde_json::from_str::<Vec<String>>(&text).ok().map(|l| l.into_iter().map(|a| (a, (true, 0))).collect())).unwrap_or_default()
    })
}

/// Whether the computer at `address` takes it, as it last said; None if it has not said yet,
/// or said no a while ago.
fn takes_door(address: &str) -> Option<bool> {
    let said = doors(&mut DOORS.lock().unwrap_or_else(|e| e.into_inner())).get(address).copied();
    door_verdict(said, crate::sys::now_secs())
}

fn door_verdict(said: Option<(bool, u64)>, now: u64) -> Option<bool> {
    let (takes, at) = said?;
    (takes || now.saturating_sub(at) < NOT_AGAIN_FOR).then_some(takes)
}

/// Keeps whether the computer at `address` takes it, as it just said (or did not take it).
pub fn learn_door(address: &str, takes: bool) {
    // (Not for a gateway's visitors: their computers are not this one's.)
    if crate::transport::FOR_OTHERS.load(Ordering::Relaxed) {
        return;
    }
    let mut known = DOORS.lock().unwrap_or_else(|e| e.into_inner());
    let list = doors(&mut known);
    // (A yes is kept as it is; a no again starts its time anew.)
    if list.get(address).is_some_and(|k| k.0 && takes) {
        return;
    }
    list.insert(address.into(), (takes, crate::sys::now_secs()));
    if let (Some(dir), Ok(text)) = (crate::hosts::config_dir(), serde_json::to_string(list)) {
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(dir.join("ports-only.json"), text);
    }
}

/// Forwards made so far: each one's number comes from it.
static PARTS: AtomicUsize = AtomicUsize::new(1);

/// The connections up now, for a forward to the same computer to join.
static LINKS: Mutex<Vec<std::sync::Weak<Link>>> = Mutex::new(Vec::new());

impl Forward {
    pub fn status(&self) -> Status {
        self.part.status.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The person at the computer ended it: it is not tried again (its status says why).
    pub fn over(&self) -> bool {
        self.part.over.load(Ordering::Relaxed)
    }
}

impl Part {
    fn set(&self, s: Status) {
        *self.status.lock().unwrap_or_else(|e| e.into_inner()) = s;
    }

    /// Its thread that waits for connections here ends, and the port is given back.
    fn close(&self) {
        // (One closed already gave its port back.)
        if !self.stop.swap(true, Ordering::Relaxed)
            && let Some(port) = self.here
        {
            wake(port);
            *CLOSED.lock().unwrap_or_else(|e| e.into_inner()) = Some((port, Instant::now()));
        }
    }

    /// Ended for good, for why.
    fn end(&self, why: &str) {
        self.set(Status::Failed(why.into()));
        self.over.store(true, Ordering::Relaxed);
        self.close();
    }

    fn send(&self, e: Event) -> bool {
        self.tx.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|tx| tx.send(e).is_ok())
    }
}

impl Link {
    /// Its forwards now (one closed while it was being moved here is dropped).
    fn parts(&self) -> Vec<Arc<Part>> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.parts.retain(|p| !p.stop.load(Ordering::Relaxed));
        st.parts.clone()
    }

    /// A connection of its own for `parts`, with the thread that keeps it.
    fn start(target: crate::transport::Target, key: String, parts: Vec<Arc<Part>>, solo: bool) -> Arc<Link> {
        let (tx, rx) = mpsc::channel();
        for p in &parts {
            *p.tx.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx.clone());
        }
        let link = Arc::new(Link { target, key, tx, state: Mutex::new(Parts { parts, closed: false, solo }) });
        for p in link.parts() {
            *p.link.lock().unwrap_or_else(|e| e.into_inner()) = Arc::downgrade(&link);
        }
        let own = link.clone();
        std::thread::spawn(move || run(&own, rx));
        link
    }
}

/// Ends the thread that waits for connections to `port` here, once its `stop` is set.
fn wake(port: u16) {
    let _ = TcpStream::connect_timeout(&std::net::SocketAddr::from(([127, 0, 0, 1], port)), Duration::from_millis(300));
}

impl Drop for Forward {
    fn drop(&mut self) {
        self.part.close();
        let link = self.part.link.lock().unwrap_or_else(|e| e.into_inner()).upgrade();
        if let Some(link) = link {
            link.state.lock().unwrap_or_else(|e| e.into_inner()).parts.retain(|p| !Arc::ptr_eq(p, &self.part));
            let _ = link.tx.send(Event::Changed);
        }
    }
}

/// The port a forward here closed last, and when: it is given back a moment later, which one
/// opened on it at once waits for.
static CLOSED: Mutex<Option<(u16, Instant)>> = Mutex::new(None);

/// What a connection's own thread hears: from the computer, or from the connections here.
enum Event {
    /// (Of the session with this number: one before it may still have something to say.)
    Net(u32, Ev),
    /// A forward joined or left.
    Changed,
    Accepted(Arc<Part>, TcpStream),
    /// A connection to the proxy here asked for HOST:PORT (`socks::Asked` says how).
    Asked(Arc<Part>, TcpStream, socks::Asked, String, u16),
    /// What a connection here sent, with the session it was carried in (as the two below).
    Data(u32, u32, Vec<u8>),
    /// A connection here sends no more, but may still be sent to.
    Eof(u32, u32),
    /// So much of what came for a connection here was written to it.
    Wrote(u32, u32, usize),
    Closed(u32, u32),
}

/// Bytes read from a connection at a time.
const CHUNK: usize = 32 << 10;
/// Connections open at once through one session, and the viewer's pieces that wait to be
/// written on one (a few MB).
const MOST_OPEN: usize = 512;
const WAITING: usize = 128;
/// The largest piece the other side sends (it sends `CHUNK`s), and all of a session's waiting
/// to be written at the agent.
const MOST_PIECE: usize = 1 << 20;
const MOST_WRITING: usize = 64 << 20;

/// What one side may have on its way on one connection that the other has not written out
/// yet (`PortWindow`), where both sides count; a piece counts for at least `LEAST`, so those
/// waiting are never more than `WINDOW / LEAST`.
// (Both sides hold these as they are since 0.33.26: neither can change alone.)
const WINDOW: usize = 4 << 20;
const LEAST: usize = 4 << 10;

/// What a connection's reader may still pass on: it waits here when the other side, slow to
/// write, has not said that it took more (the one who sends to it waits in turn, and so on to
/// the program that sends); the flag: let go of.
struct Credit(Mutex<usize>, std::sync::Condvar, AtomicBool);

impl Credit {
    /// `counted`: both sides count; else the reader never waits.
    fn new(counted: bool) -> Arc<Credit> {
        Arc::new(Credit(Mutex::new(if counted { WINDOW } else { usize::MAX }), std::sync::Condvar::new(), AtomicBool::new(false)))
    }

    /// Waits until some may be passed on: how much, at most `most`; 0 once it was let go of.
    fn wait(&self, most: usize) -> usize {
        let mut left = self.0.lock().unwrap_or_else(|e| e.into_inner());
        while *left < LEAST && !self.gone() {
            left = self.1.wait(left).unwrap_or_else(|e| e.into_inner());
        }
        if self.gone() { 0 } else { most.min(*left) }
    }

    fn gone(&self) -> bool {
        self.2.load(Ordering::Acquire)
    }

    fn took(&self, n: usize) {
        let mut left = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if *left != usize::MAX {
            *left = left.saturating_sub(n.max(LEAST));
        }
    }

    fn add(&self, n: usize) {
        let mut left = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if *left != usize::MAX {
            *left = left.saturating_add(n).min(WINDOW);
        }
        self.1.notify_all();
    }

    /// The connection is over: its reader stops. Whether it had to wait for room.
    fn free(&self) -> bool {
        let left = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let held = *left < LEAST;
        self.2.store(true, Ordering::Release);
        self.1.notify_all();
        held
    }
}

/// How a connection's ways ended, for its writer to close it as it should (`write_out`).
#[derive(Default)]
struct Ends {
    /// The other side said that it sends no more.
    there: AtomicBool,
    /// The connection here sent no more: its reader read its end.
    here: AtomicBool,
    /// It was let go of with its reader waiting for room: it was held from sending more.
    held: AtomicBool,
}

impl Ends {
    /// Broken off there before it ended, or let go of while held from sending (it would wait on).
    fn broken(&self) -> bool {
        let at = |b: &AtomicBool| b.load(Ordering::Relaxed);
        !at(&self.there) || !at(&self.here) && at(&self.held)
    }
}

/// One connection as the loop that carries it holds it: where what comes for it goes to be
/// written, and what its reader may still pass on.
struct Conn<T> {
    w: mpsc::SyncSender<T>,
    credit: Arc<Credit>,
    ends: Arc<Ends>,
    /// Bytes handed to its writer and not yet written (kept at the agent, which holds a
    /// viewer to its window by it).
    waiting: Arc<AtomicUsize>,
}

impl<T> Conn<T> {
    /// With what its writer takes from; `counted`: both sides count (`Credit`).
    fn new(counted: bool) -> (Conn<T>, Receiver<T>) {
        // What waits to be written is bounded: a connection that takes nothing is closed,
        // where the other side does not wait for it.
        let (w, rx) = mpsc::sync_channel(if counted { WINDOW / LEAST + 8 } else { WAITING });
        (Conn { w, credit: Credit::new(counted), ends: Arc::default(), waiting: Arc::default() }, rx)
    }

    fn try_send(&self, piece: T) -> Result<(), mpsc::TrySendError<T>> {
        self.w.try_send(piece)
    }

    /// The other side sends no more: the writer is told with `piece`, an empty one, or finds
    /// it so once what waits is written; false if it takes no more.
    fn end(&self, piece: T) -> bool {
        self.ends.there.store(true, Ordering::Release);
        !matches!(self.w.try_send(piece), Err(mpsc::TrySendError::Disconnected(_)))
    }
}

impl<T> Drop for Conn<T> {
    fn drop(&mut self) {
        let held = self.credit.free();
        self.ends.held.store(held, Ordering::Relaxed);
    }
}

/// A piece waiting to be written on a connection at the agent, counted among all of its
/// session's while it waits (written or dropped).
struct Piece(Vec<u8>, Arc<AtomicUsize>);

impl AsRef<[u8]> for Piece {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl Drop for Piece {
    fn drop(&mut self) {
        self.1.fetch_sub(self.0.len(), Ordering::Relaxed);
    }
}
/// How long a port the computer would not open is left before it is asked for again, each time
/// longer (someone there is told of every connection).
const AGAIN: Duration = Duration::from_secs(60);
const MOST_AGAIN: Duration = Duration::from_secs(30 * 60);
/// The agent ends a session it heard nothing from in two minutes.
const PING: Duration = Duration::from_secs(30);

/// Where a forward leads, from its HOST:PORT.
pub fn dest(text: &str) -> Result<(String, u16), String> {
    text.rsplit_once(':').and_then(|(h, p)| Some((h.to_string(), p.parse::<u16>().ok()?))).ok_or_else(|| "Where it leads is HOST:PORT".to_string())
}

/// Opens a forward of `port` through the computer at `address` (`sshremote://ID@RELAY`), with
/// its `password`: the port is on this computer, or for `Way::Remote` on that one.
pub fn open(address: &str, password: String, port: u16, way: Way) -> Result<Forward, String> {
    let addr = crate::net::Address::parse(address).ok_or("not an address by ID")?;
    open_to(crate::transport::Target::Direct { addr, password }, port, way)
}

/// `open` through any way of reaching an agent.
fn open_to(target: crate::transport::Target, port: u16, way: Way) -> Result<Forward, String> {
    let here = (!matches!(way, Way::Remote(..))).then_some(port);
    let proxy = way == Way::Socks;
    let part = Arc::new(Part { id: PARTS.fetch_add(1, Ordering::Relaxed), way, port, status: Mutex::new(Status::Starting), stop: AtomicBool::new(false), over: AtomicBool::new(false), here, link: Mutex::new(std::sync::Weak::new()), tx: Mutex::new(None) });
    if here.is_some() {
        let just_closed = CLOSED.lock().unwrap_or_else(|e| e.into_inner()).is_some_and(|(p, at)| p == port && at.elapsed() < Duration::from_secs(1));
        let since = Instant::now();
        let listener = loop {
            match TcpListener::bind(("127.0.0.1", port)) {
                Ok(l) => break l,
                Err(_) if just_closed && since.elapsed() < Duration::from_millis(400) => std::thread::sleep(Duration::from_millis(50)),
                Err(_) => return Err("that port is already taken; pick another".to_string()),
            }
        };
        let part = part.clone();
        std::thread::spawn(move || {
            for s in listener.incoming() {
                // (Woken by a connection of the forward's own as it closes.)
                if part.stop.load(Ordering::Relaxed) {
                    return;
                }
                let Ok(s) = s else {
                    std::thread::sleep(Duration::from_millis(100));
                    continue;
                };
                // Passed on as it comes: a small write is not held for the last one's
                // acknowledgement (an interactive program through the port waited).
                let _ = s.set_nodelay(true);
                if proxy {
                    // Where it wants to go is heard out on a thread of its own.
                    let part = part.clone();
                    std::thread::spawn(move || {
                        let mut s = s;
                        if let Some((asked, host, port)) = socks::ask(&mut s) {
                            part.send(Event::Asked(part.clone(), s, asked, host, port));
                        }
                    });
                } else {
                    // (Turned away while no connection carries the forward.)
                    part.send(Event::Accepted(part.clone(), s));
                }
            }
        });
    }
    // On the connection to that computer that is up, or one of its own.
    let key = format!("{target:?}");
    let mut links = LINKS.lock().unwrap_or_else(|e| e.into_inner());
    links.retain(|l| l.strong_count() > 0);
    // A port there is one forward's: a second on it would be refused there anyway.
    if matches!(part.way, Way::Remote(..)) {
        let taken = links.iter().filter_map(std::sync::Weak::upgrade).filter(|l| l.key == key).any(|l| {
            l.state.lock().unwrap_or_else(|e| e.into_inner()).parts.iter().any(|o| matches!(o.way, Way::Remote(..)) && o.port == port && !o.stop.load(Ordering::Relaxed))
        });
        if taken {
            return Err(format!("port {port} there is already forwarded by another tunnel"));
        }
    }
    for link in links.iter().filter_map(std::sync::Weak::upgrade).filter(|l| l.key == key) {
        let mut st = link.state.lock().unwrap_or_else(|e| e.into_inner());
        if !st.closed && !st.solo {
            *part.tx.lock().unwrap_or_else(|e| e.into_inner()) = Some(link.tx.clone());
            *part.link.lock().unwrap_or_else(|e| e.into_inner()) = Arc::downgrade(&link);
            st.parts.push(part.clone());
            drop(st);
            let _ = link.tx.send(Event::Changed);
            return Ok(Forward { part });
        }
    }
    links.push(Arc::downgrade(&Link::start(target, key, vec![part.clone()], false)));
    Ok(Forward { part })
}

/// The session with one computer, kept up while it has forwards: connections here wait for it
/// and go through it. Ends when the last forward closed, or when the person at the computer
/// ended it (its forwards are over then).
fn run(link: &Arc<Link>, rx: Receiver<Event>) {
    let mut wait = Duration::from_secs(2);
    let mut again = AGAIN;
    // Tries soon after a session that held was lost: the agent of that session may still hold
    // the port there, until the computer finds it gone (two minutes at most).
    let mut soon = 0u8;
    // Connections are numbered on through every session: what is still heard of one of an
    // earlier session is not taken for a new one's.
    let (mut session, mut next) = (0u32, 1u32);
    // The next try is made without the word at the door.
    let mut plain = false;
    let all = |s: Status| link.parts().iter().for_each(|p| p.set(s.clone()));
    let lost = loop {
        {
            // The last forward closed: so does this, and one opened later starts anew.
            let mut st = link.state.lock().unwrap_or_else(|e| e.into_inner());
            st.parts.retain(|p| !p.stop.load(Ordering::Relaxed));
            if st.parts.is_empty() {
                st.closed = true;
                return;
            }
        }
        all(Status::Starting);
        // Said at the door to a computer that takes it, or has not said yet whether it does:
        // it opens no screen at all. An older one hangs up at once (no wrong password to it).
        let door = match &link.target {
            // (With a password of its own: a team ticket and a request are made otherwise.)
            crate::transport::Target::Direct { addr, password } if !plain && !password.trim().is_empty() && !password.starts_with(crate::net::TEAM_MARK) => {
                Some((crate::access::address(&addr.id, &addr.relay), addr, password)).filter(|(a, ..)| takes_door(a) != Some(false))
            }
            _ => None,
        };
        plain = false;
        let opened = match &door {
            Some((_, addr, password)) => Session::open(&crate::transport::Target::Direct { addr: (*addr).clone(), password: format!("{}{password}", crate::net::PORTS_MARK) }, true),
            None => Session::open(&link.target, true),
        };
        let (mut sess, net) = match opened {
            // Not taken (an older version there): at once as before, and what the computer then
            // says it can do is kept.
            Err(e) if door.is_some() && e.contains(crate::net::PORTS_REFUSED) => {
                plain = true;
                continue;
            }
            Ok((s, _, net)) => {
                #[cfg(test)]
                OPENED.fetch_add(1, Ordering::Relaxed);
                (s, net)
            }
            // Trying again would not help, and each try is one more wrong password or one
            // more question to the person there.
            Err(e) if for_good(&e) => break e,
            Err(e) => {
                all(Status::Failed(e));
                if pause(wait, link, &rx) {
                    wait = (wait * 2).min(Duration::from_secs(60));
                }
                continue;
            }
        };
        // Only ports are used: the agent is told what for, so it sends no screen here and the
        // person there is told as much (an older agent is only told to send no screen).
        let until = Instant::now() + Duration::from_secs(3);
        let said = loop {
            match net.recv_timeout(until.saturating_duration_since(Instant::now())) {
                Ok(Ev::Net(ToClient::Can(bits))) => break Ok(bits),
                Ok(Ev::Net(ToClient::Error(why)) | Ev::Closed(why)) => break Err(why),
                Ok(_) => {}
                Err(mpsc::RecvTimeoutError::Timeout) => break Ok(0),
                Err(_) => break Err("the connection was lost".into()),
            }
        };
        let began = Instant::now();
        let lost = match said {
            Err(why) if for_good(&why) => Some(Lost::Ended(why)),
            Err(why) => Some(Lost::Gone(why)),
            Ok(can) => {
                let has = |bit: u32| can & bit != 0;
                let (said, counted, shared) = (has(crate::proto::CAN_TUNNELS), has(crate::proto::CAN_TUNNELS) && has(crate::proto::CAN_WINDOWS), has(crate::proto::CAN_SHARED));
                if !shared {
                    // One forward a connection there: the others get connections of their own.
                    let mut st = link.state.lock().unwrap_or_else(|e| e.into_inner());
                    st.solo = true;
                    let rest: Vec<Arc<Part>> = if st.parts.len() > 1 { st.parts.drain(1..).collect() } else { Vec::new() };
                    drop(st);
                    let mut links = LINKS.lock().unwrap_or_else(|e| e.into_inner());
                    for p in rest {
                        links.push(Arc::downgrade(&Link::start(link.target.clone(), link.key.clone(), vec![p], true)));
                    }
                }
                session += 1;
                let alive = Arc::new(AtomicBool::new(true));
                {
                    let (tx, alive) = (link.tx.clone(), alive.clone());
                    std::thread::spawn(move || {
                        while alive.load(Ordering::Relaxed) {
                            match net.recv_timeout(Duration::from_millis(500)) {
                                Ok(e) => {
                                    let end = matches!(e, Ev::Closed(_));
                                    if tx.send(Event::Net(session, e)).is_err() || end {
                                        return;
                                    }
                                }
                                Err(mpsc::RecvTimeoutError::Timeout) => {}
                                Err(_) => return,
                            }
                        }
                    });
                }
                let lost = serve(&mut sess, link, Caps { session, said, counted, shared }, &mut next, &rx);
                alive.store(false, Ordering::Relaxed);
                lost
            }
        };
        // (Not held while waiting to try again: someone there is shown each one that is.)
        drop(sess);
        match lost {
            Some(Lost::Ended(why)) => break why,
            Some(Lost::Refused(why)) => {
                all(Status::Failed(why));
                // (One that held before it was refused starts from the short wait again.)
                if began.elapsed() > Duration::from_secs(10) {
                    again = AGAIN;
                }
                if soon > 0 {
                    let _ = pause(Duration::from_secs(if soon == 2 { 10 } else { 125 }), link, &rx);
                    soon -= 1;
                } else {
                    if pause(again, link, &rx) {
                        again = (again * 2).min(MOST_AGAIN);
                    }
                }
            }
            // Opened again at once after one that held; after one that did not, later each time.
            Some(Lost::Gone(why)) => {
                all(Status::Failed(why));
                again = AGAIN;
                if began.elapsed() < Duration::from_secs(10) {
                    if pause(wait, link, &rx) {
                        wait = (wait * 2).min(Duration::from_secs(60));
                    }
                } else {
                    wait = Duration::from_secs(2);
                    soon = 2;
                }
            }
            None => {}
        }
    };
    // Ended for good: said so by each forward, whose port here is given back.
    let mut st = link.state.lock().unwrap_or_else(|e| e.into_inner());
    st.closed = true;
    st.parts.iter().for_each(|p| p.end(&lost));
}

/// Whether what the computer said ends the forward for good: its person ended the connection,
/// did not let it in or does not allow ports, it was left idle longer than the computer is set
/// to allow, or the password (or what goes with it) is not what the computer takes.
fn for_good(why: &str) -> bool {
    use crate::net::Refusal;
    why == crate::chat::ENDED
        || why == crate::chat::TURNED_AWAY
        || why.starts_with(crate::chat::IDLE_ENDED)
        || why == crate::grant::refusal(crate::grant::PORTS)
        || matches!(Refusal::of(why), Some(Refusal::WrongPassword | Refusal::WrongCode | Refusal::CodeWanted | Refusal::NoRequests | Refusal::NotFromHere))
}

/// Waits before the computer is tried again, or until no forward is left; connections made
/// meanwhile are turned away.
/// Whether it waited its whole time (cut short, the wait is not made longer for the next).
fn pause(wait: Duration, link: &Link, rx: &Receiver<Event>) -> bool {
    let until = Instant::now() + wait;
    let were = link.parts();
    // (A forward that joins is not kept waiting for the others' turn.)
    let joined = |now: &[Arc<Part>]| now.iter().any(|p| !were.iter().any(|w| Arc::ptr_eq(w, p)));
    loop {
        let now = link.parts();
        if Instant::now() >= until {
            return true;
        }
        if now.is_empty() || joined(&now) {
            return false;
        }
        while rx.try_recv().is_ok() {}
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// How a forward's session ended: the connection went, the computer would not open the port,
/// or the person at its screen ended the connection.
enum Lost {
    Gone(String),
    Refused(String),
    Ended(String),
}

/// What the agent of a session takes, and the session's number.
#[derive(Clone, Copy)]
struct Caps {
    session: u32,
    /// It is told what a connection is for (`Tunnel`), and ends one way of one alone (`PortEof`).
    said: bool,
    /// Both sides count what is written (`Credit`).
    counted: bool,
    /// It carries several forwards (`TunnelMore`).
    shared: bool,
}

/// Carries the link's forwards through one session until none is left (None) or the session
/// is lost.
fn serve(sess: &mut Session, link: &Link, caps: Caps, next: &mut u32, rx: &Receiver<Event>) -> Option<Lost> {
    let Caps { session, said: half, counted, shared } = caps;
    let tx = &link.tx;
    let mut writers: HashMap<u32, Conn<Vec<u8>>> = HashMap::new();
    // Whose each connection is, for a forward that leaves to take its own along.
    let mut owner: HashMap<u32, usize> = HashMap::new();
    let who = |p: &Arc<Part>| p.id;
    // Connections to the proxy here, until the computer reached where they asked.
    let mut asking: HashMap<u32, (TcpStream, socks::Asked)> = HashMap::new();
    // Connections that send no more from here, and those that are sent no more from there:
    // one is closed when both are so.
    let (mut ended_here, mut ended_there) = (std::collections::HashSet::new(), std::collections::HashSet::new());
    let mut pinged = Instant::now();
    // The forwards the agent was told of, and when a port there that it would not open is
    // asked for again.
    let mut known: Vec<Arc<Part>> = Vec::new();
    let mut retry: HashMap<usize, Instant> = HashMap::new();
    // Those the agent was asked for and has not refused (taken back when they leave), and
    // those it said it took.
    let mut asked: std::collections::HashSet<usize> = std::collections::HashSet::new();
    // Who asked for each port there, in order: the agent answers in that order (also for one
    // that has left since, whose answer is then passed over).
    let mut pending: HashMap<u16, std::collections::VecDeque<usize>> = HashMap::new();
    let mut up: std::collections::HashSet<usize> = std::collections::HashSet::new();
    let counts = if counted { crate::proto::TUNNEL_COUNTS } else { 0 };
    let told = |p: &Part| match &p.way {
        Way::Local(host, port) => (TUNNEL_LOCAL | counts, host.clone(), *port),
        Way::Remote(..) => (TUNNEL_REMOTE | counts, String::new(), p.port),
        Way::Socks => (TUNNEL_SOCKS | counts, String::new(), 0),
    };
    // What is written to a connection here is told to the agent, which counts it; one that
    // takes no more is closed.
    let wrote = |id: u32| {
        let (tx, mut sum) = (tx.clone(), 0);
        move |n: Option<usize>| match n {
            Some(n) => {
                sum += n.max(LEAST);
                if counted && sum >= WINDOW / 4 {
                    let _ = tx.send(Event::Wrote(session, id, std::mem::take(&mut sum)));
                }
            }
            None => {
                let _ = tx.send(Event::Closed(session, id));
            }
        }
    };
    // A connection here, read and written by threads of its own from now on.
    let carry = |id: u32, s: TcpStream, writers: &mut HashMap<u32, Conn<Vec<u8>>>| {
        let Ok(reading) = s.try_clone() else { return false };
        let (conn, wrx) = Conn::new(counted);
        let (credit, ends, tx, wrote) = (conn.credit.clone(), conn.ends.clone(), tx.clone(), wrote(id));
        let reads = ends.clone();
        writers.insert(id, conn);
        std::thread::spawn(move || write_out(s, wrx, (ends, half), wrote));
        std::thread::spawn(move || read_in((session, id), reading, (&credit, &reads), tx));
        true
    };
    // An agent that carries one forward is told of it as older viewers told it.
    if !shared {
        let p = link.parts().into_iter().next()?;
        if half {
            let (kind, host, port) = told(&p);
            let _ = sess.send(ToAgent::Tunnel { kind, host, port });
        } else if matches!(p.way, Way::Remote(..)) {
            return Some(Lost::Refused(n!("the SSH Remote on that computer is older and opens no port there; update it").into()));
        }
        // A port there is open once the agent says so.
        if !matches!(p.way, Way::Remote(..)) {
            p.set(Status::On);
        }
        known.push(p);
    }
    let (mut synced, mut paused) = (false, false);
    loop {
        // The forwards as they are now: those new are said to the agent, those gone taken back
        // with their connections.
        if !std::mem::replace(&mut synced, true) {
            let now = link.parts();
            if now.is_empty() {
                return None;
            }
            let mut ok = true;
            // Those gone first: one that takes a gone one's port there finds it free.
            for p in known.iter().filter(|k| !now.iter().any(|p| Arc::ptr_eq(k, p))) {
                let me = who(p);
                up.remove(&me);
                retry.remove(&me);
                // (Its answers still to come are passed over: they are no other's.)
                pending.values_mut().for_each(|q| q.iter_mut().filter(|w| **w == me).for_each(|w| *w = 0));
                if shared && asked.remove(&me) {
                    let (kind, host, port) = told(p);
                    ok &= sess.send(ToAgent::TunnelMore { add: false, kind, host, port }).is_ok();
                }
                for id in owner.iter().filter(|(_, o)| **o == me).map(|(id, _)| *id).collect::<Vec<_>>() {
                    owner.remove(&id);
                    ended_here.remove(&id);
                    ended_there.remove(&id);
                    // (Also one the computer is still reaching for.)
                    if writers.remove(&id).is_some() | asking.remove(&id).is_some() {
                        ok &= sess.send(ToAgent::PortClose { id }).is_ok();
                    }
                }
            }
            if shared {
                for p in now.iter().filter(|p| !known.iter().any(|k| Arc::ptr_eq(k, p))) {
                    let (kind, host, port) = told(p);
                    ok &= sess.send(ToAgent::TunnelMore { add: true, kind, host, port }).is_ok();
                    asked.insert(who(p));
                    if matches!(p.way, Way::Remote(..)) {
                        pending.entry(p.port).or_default().push_back(who(p));
                    }
                    if !matches!(p.way, Way::Remote(..)) {
                        p.set(Status::On);
                        up.insert(who(p));
                    }
                }
            }
            // (No screen here: said after what the connection is for, the agent's first word.)
            if !std::mem::replace(&mut paused, true) {
                ok &= sess.send(ToAgent::Pause(true)).is_ok();
            }
            if shared {
                known = now;
            }
            if !ok {
                return Some(last_words(rx, session));
            }
        }
        if pinged.elapsed() > PING {
            pinged = Instant::now();
            if sess.send(ToAgent::Ping(0)).is_err() {
                return Some(last_words(rx, session));
            }
        }
        // A port there that was not opened is asked for again.
        for p in &known {
            if retry.get(&who(p)).is_some_and(|at| Instant::now() >= *at) {
                retry.remove(&who(p));
                asked.insert(who(p));
                pending.entry(p.port).or_default().push_back(who(p));
                let (kind, host, port) = told(p);
                if sess.send(ToAgent::TunnelMore { add: true, kind, host, port }).is_err() {
                    return Some(last_words(rx, session));
                }
            }
        }
        let e = match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(e) => e,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                // (Looked at now and then also without word of a change.)
                synced = false;
                continue;
            }
            Err(_) => return None,
        };
        let sent = match e {
            Event::Changed => {
                synced = false;
                Ok(())
            }
            Event::Accepted(p, s) => {
                let Way::Local(host, port) = &p.way else { continue };
                if !known.iter().any(|k| Arc::ptr_eq(k, &p)) {
                    continue;
                }
                let id = *next;
                *next = next.wrapping_add(1) & !ACCEPTED;
                if !carry(id, s, &mut writers) {
                    continue;
                }
                owner.insert(id, who(&p));
                sess.send(ToAgent::PortOpen { id, host: host.clone(), port: *port })
            }
            Event::Asked(p, mut s, asked, host, port) => {
                if writers.len() + asking.len() >= MOST_OPEN || !known.iter().any(|k| Arc::ptr_eq(k, &p)) {
                    socks::answer(&mut s, asked, false);
                    continue;
                }
                let id = *next;
                *next = next.wrapping_add(1) & !ACCEPTED;
                asking.insert(id, (s, asked));
                owner.insert(id, who(&p));
                sess.send(ToAgent::PortOpen { id, host, port })
            }
            // (Of a connection an earlier session carried, whose number may be used again.)
            Event::Data(of, ..) | Event::Eof(of, _) | Event::Closed(of, _) | Event::Wrote(of, ..) | Event::Net(of, _) if of != session => Ok(()),
            Event::Data(_, id, data) => sess.send(ToAgent::PortData { id, data }),
            Event::Wrote(_, id, add) => sess.send(ToAgent::PortWindow { id, add: add as u32 }),
            Event::Net(_, Ev::Net(ToClient::PortWindow { id, add })) => {
                if let Some(c) = writers.get(&id) {
                    c.credit.add(add as usize);
                }
                Ok(())
            }
            // It sends no more: said alone while the other way may still have something, and
            // closed once that has ended too.
            Event::Eof(_, id) if half && writers.contains_key(&id) && !ended_there.remove(&id) => {
                ended_here.insert(id);
                sess.send(ToAgent::PortEof { id })
            }
            Event::Eof(_, id) if half && writers.contains_key(&id) => {
                // (The other way had ended: all of it is over, said in that order.)
                writers.remove(&id);
                owner.remove(&id);
                ended_here.remove(&id);
                sess.send(ToAgent::PortEof { id }).and_then(|()| sess.send(ToAgent::PortClose { id }))
            }
            Event::Eof(_, id) | Event::Closed(_, id) => {
                writers.remove(&id);
                owner.remove(&id);
                ended_here.remove(&id);
                ended_there.remove(&id);
                sess.send(ToAgent::PortClose { id })
            }
            Event::Net(_, Ev::Net(ToClient::PortEof { id })) => {
                // (An empty piece ends the writing to the connection here.)
                let said = writers.get(&id).is_some_and(|w| w.end(Vec::new()));
                if said && !ended_here.remove(&id) {
                    ended_there.insert(id);
                    Ok(())
                } else if writers.remove(&id).is_some() {
                    owner.remove(&id);
                    sess.send(ToAgent::PortClose { id })
                } else {
                    Ok(())
                }
            }
            Event::Net(_, Ev::Net(ToClient::PortData { id, data })) => match writers.get(&id) {
                Some(w) if data.len() <= MOST_PIECE && w.try_send(data).is_ok() => Ok(()),
                Some(_) => {
                    writers.remove(&id);
                    owner.remove(&id);
                    ended_here.remove(&id);
                    ended_there.remove(&id);
                    sess.send(ToAgent::PortClose { id })
                }
                None => Ok(()),
            },
            // The computer reached where a connection to the proxy asked: it is told, and carried.
            Event::Net(_, Ev::Net(ToClient::PortOpened { id, ok: true, .. })) => match asking.remove(&id) {
                Some((mut s, asked)) => {
                    if socks::answer(&mut s, asked, true) && carry(id, s, &mut writers) {
                        Ok(())
                    } else {
                        owner.remove(&id);
                        sess.send(ToAgent::PortClose { id })
                    }
                }
                // (Of a forward that left meanwhile: let go of there too.)
                None if !writers.contains_key(&id) => sess.send(ToAgent::PortClose { id }),
                None => Ok(()),
            },
            Event::Net(_, Ev::Net(ToClient::PortClosed { id } | ToClient::PortOpened { id, ok: false, .. })) => {
                writers.remove(&id);
                owner.remove(&id);
                ended_here.remove(&id);
                ended_there.remove(&id);
                if let Some((mut s, asked)) = asking.remove(&id) {
                    socks::answer(&mut s, asked, false);
                }
                Ok(())
            }
            // (Said for the one forward of an agent that carries one; refused for all else.)
            Event::Net(_, Ev::Net(ToClient::PortListening { ok: true, .. })) => {
                known.iter().for_each(|p| p.set(Status::On));
                Ok(())
            }
            Event::Net(_, Ev::Net(ToClient::PortListening { ok: false, text })) => return Some(if for_good(&text) { Lost::Ended(text) } else { Lost::Refused(text) }),
            Event::Net(_, Ev::Net(ToClient::PortListening2 { port, ok, text })) => {
                // (For the one that asked first and has not been answered.)
                let first = pending.get_mut(&port).and_then(std::collections::VecDeque::pop_front);
                if let Some(p) = first.and_then(|f| known.iter().find(|p| who(p) == f && asked.contains(&f))) {
                    if ok {
                        p.set(Status::On);
                        up.insert(who(p));
                    } else {
                        // Asked for again in a while: what holds it there may let it go.
                        p.set(Status::Failed(text));
                        asked.remove(&who(p));
                        retry.insert(who(p), Instant::now() + AGAIN / 2);
                    }
                }
                Ok(())
            }
            Event::Net(_, Ev::Net(ToClient::Error(why))) if for_good(&why) => return Some(Lost::Ended(why)),
            // Someone connected to a port there: a connection from here to where it leads.
            Event::Net(_, Ev::Net(ToClient::PortAccepted2 { id, .. } | ToClient::PortAccepted { id })) if writers.len() >= MOST_OPEN => sess.send(ToAgent::PortClose { id }),
            Event::Net(_, Ev::Net(m @ (ToClient::PortAccepted2 { .. } | ToClient::PortAccepted { .. }))) => {
                let (id, of) = match m {
                    ToClient::PortAccepted2 { id, port } => (id, known.iter().find(|p| matches!(p.way, Way::Remote(..)) && p.port == port && up.contains(&who(p)))),
                    ToClient::PortAccepted { id } => (id, known.iter().find(|p| matches!(p.way, Way::Remote(..)))),
                    _ => continue,
                };
                let Some((p, Way::Remote(host, port))) = of.map(|p| (p, &p.way)) else {
                    if sess.send(ToAgent::PortClose { id }).is_err() {
                        return Some(last_words(rx, session));
                    }
                    continue;
                };
                let (conn, wrx) = Conn::new(counted);
                let (credit, ends, wrote) = (conn.credit.clone(), conn.ends.clone(), wrote(id));
                let reads = ends.clone();
                writers.insert(id, conn);
                owner.insert(id, who(p));
                let (host, port, tx) = (host.clone(), *port, tx.clone());
                // What comes for it meanwhile waits for the connection to be made.
                std::thread::spawn(move || match reach(&host, port).ok().and_then(|s| Some((s.try_clone().ok()?, s))) {
                    Some((reading, s)) => {
                        std::thread::spawn(move || read_in((session, id), reading, (&credit, &reads), tx));
                        write_out(s, wrx, (ends, half), wrote);
                    }
                    None => {
                        let _ = tx.send(Event::Closed(session, id));
                    }
                });
                Ok(())
            }
            Event::Net(_, Ev::Net(_)) => Ok(()),
            Event::Net(_, Ev::Closed(why)) => return Some(Lost::Gone(why)),
            Event::Net(_, Ev::Term(_)) => Ok(()),
        };
        if sent.is_err() {
            return Some(last_words(rx, session));
        }
    }
}

/// Why a session that takes no more ended: what the computer said last may still wait among
/// what came in (its person ended the connection while much was being sent).
fn last_words(rx: &Receiver<Event>, session: u32) -> Lost {
    let until = Instant::now() + Duration::from_secs(1);
    while let Ok(e) = rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
        match e {
            Event::Net(of, Ev::Net(ToClient::Error(why))) if of == session && for_good(&why) => return Lost::Ended(why),
            Event::Net(of, Ev::Closed(_)) if of == session => break,
            _ => {}
        }
    }
    Lost::Gone("the connection was lost".into())
}

/// A connection to `host`:`port`, given ten seconds to be made.
fn reach(host: &str, port: u16) -> Result<TcpStream, String> {
    use std::net::ToSocketAddrs;
    // An IPv6 address as ssh takes it too, in brackets.
    let host = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')).unwrap_or(host);
    // Each address of the name in turn (`localhost` may be ::1 first, with nothing there).
    let until = Instant::now() + Duration::from_secs(10);
    let mut why = "the name is not known".to_string();
    for a in (host, port).to_socket_addrs().map_err(|e| e.to_string())? {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        match TcpStream::connect_timeout(&a, left) {
            Ok(s) => {
                let _ = s.set_nodelay(true);
                return Ok(s);
            }
            Err(e) => why = e.to_string(),
        }
    }
    Err(why)
}

/// The SOCKS a proxy here speaks with what connects to it (versions 4, 4a and 5, to connect
/// only, without a password: the port is this computer's own).
mod socks {
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::time::Duration;

    /// The version a connection asked in, which it is answered in.
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub enum Asked {
        V4,
        V5,
    }

    /// Where a new connection wants to go; None (and it is told, where the version has the
    /// words) when it asks for anything else or says nothing in ten seconds.
    pub fn ask(s: &mut TcpStream) -> Option<(Asked, String, u16)> {
        let _ = s.set_read_timeout(Some(Duration::from_secs(10)));
        let asked = heard(s);
        let _ = s.set_read_timeout(None);
        asked
    }

    fn heard(s: &mut TcpStream) -> Option<(Asked, String, u16)> {
        let mut b = [0u8; 2];
        s.read_exact(&mut b).ok()?;
        match b[0] {
            5 => {
                let mut ways = vec![0u8; b[1] as usize];
                s.read_exact(&mut ways).ok()?;
                if !ways.contains(&0) {
                    let _ = s.write_all(&[5, 0xff]);
                    return None;
                }
                s.write_all(&[5, 0]).ok()?;
                let mut h = [0u8; 4];
                s.read_exact(&mut h).ok()?;
                if h[0] != 5 || h[1] != 1 {
                    // (Command not supported.)
                    let _ = s.write_all(&[5, 7, 0, 1, 0, 0, 0, 0, 0, 0]);
                    return None;
                }
                let host = match h[3] {
                    1 => {
                        let mut a = [0u8; 4];
                        s.read_exact(&mut a).ok()?;
                        std::net::Ipv4Addr::from(a).to_string()
                    }
                    3 => {
                        let mut n = [0u8; 1];
                        s.read_exact(&mut n).ok()?;
                        let mut name = vec![0u8; n[0] as usize];
                        s.read_exact(&mut name).ok()?;
                        String::from_utf8(name).ok()?
                    }
                    4 => {
                        let mut a = [0u8; 16];
                        s.read_exact(&mut a).ok()?;
                        std::net::Ipv6Addr::from(a).to_string()
                    }
                    _ => {
                        // (Address type not supported.)
                        let _ = s.write_all(&[5, 8, 0, 1, 0, 0, 0, 0, 0, 0]);
                        return None;
                    }
                };
                let mut p = [0u8; 2];
                s.read_exact(&mut p).ok()?;
                Some((Asked::V5, host, u16::from_be_bytes(p))).filter(|(_, h, p)| !h.is_empty() && *p != 0)
            }
            4 if b[1] == 1 => {
                let mut h = [0u8; 6];
                s.read_exact(&mut h).ok()?;
                // The user's name, which nothing here asks for, and after an address 0.0.0.x
                // the computer's name (4a).
                let word = |s: &mut TcpStream| -> Option<Vec<u8>> {
                    let mut w = Vec::new();
                    let mut c = [0u8; 1];
                    loop {
                        s.read_exact(&mut c).ok()?;
                        if c[0] == 0 {
                            return Some(w);
                        }
                        if w.len() == 255 {
                            return None;
                        }
                        w.push(c[0]);
                    }
                };
                word(s)?;
                let host = if h[2..5] == [0, 0, 0] && h[5] != 0 { String::from_utf8(word(s)?).ok()? } else { std::net::Ipv4Addr::new(h[2], h[3], h[4], h[5]).to_string() };
                Some((Asked::V4, host, u16::from_be_bytes([h[0], h[1]]))).filter(|(_, h, p)| !h.is_empty() && *p != 0)
            }
            4 => {
                let _ = s.write_all(&[0, 91, 0, 0, 0, 0, 0, 0]);
                None
            }
            _ => None,
        }
    }

    /// Tells the connection whether the computer reached where it asked; false if it is gone.
    pub fn answer(s: &mut TcpStream, asked: Asked, ok: bool) -> bool {
        let said = match asked {
            // (Succeeded, or the host could not be reached.)
            Asked::V5 => s.write_all(&[5, if ok { 0 } else { 4 }, 0, 1, 0, 0, 0, 0, 0, 0]),
            Asked::V4 => s.write_all(&[0, if ok { 90 } else { 91 }, 0, 0, 0, 0, 0, 0]),
        };
        said.is_ok()
    }
}

/// What one connection here sends, read until it sends no more or is closed.
fn read_in((session, id): (u32, u32), mut s: TcpStream, (credit, ends): (&Credit, &Ends), tx: Sender<Event>) {
    let mut buf = vec![0u8; CHUNK];
    let end = loop {
        let most = credit.wait(CHUNK);
        // Let go of: what is still sent here would go nowhere, as fast as it came.
        if most == 0 {
            break Event::Closed(session, id);
        }
        let read = s.read(&mut buf[..most]);
        if credit.gone() {
            break Event::Closed(session, id);
        }
        match read {
            Ok(0) => {
                ends.here.store(true, Ordering::Relaxed);
                break Event::Eof(session, id);
            }
            Err(_) => break Event::Closed(session, id),
            Ok(n) => {
                credit.took(n);
                if tx.send(Event::Data(session, id, buf[..n].to_vec())).is_err() {
                    return;
                }
            }
        }
    };
    let _ = tx.send(end);
}

/// What comes back for one connection, written to it: `wrote` hears how much, or None when it
/// takes no more; `resets`: both sides say when a way of it ends (`Ends`). The other side's
/// end (an empty piece) shuts its writing, and all of it is shut once the pieces end.
fn write_out<T: AsRef<[u8]>>(mut s: TcpStream, rx: Receiver<T>, (ends, resets): (Arc<Ends>, bool), mut wrote: impl FnMut(Option<usize>)) {
    loop {
        // (Looked at first: all that came before the end is queued by then.)
        let ended = ends.there.load(Ordering::Acquire);
        let data = match rx.try_recv() {
            Ok(data) => data,
            Err(mpsc::TryRecvError::Empty) => {
                if ended {
                    let _ = s.shutdown(std::net::Shutdown::Write);
                }
                match rx.recv() {
                    Ok(data) => data,
                    Err(_) => break,
                }
            }
            Err(mpsc::TryRecvError::Disconnected) => break,
        };
        if data.as_ref().is_empty() {
            let _ = s.shutdown(std::net::Shutdown::Write);
        } else if s.write_all(data.as_ref()).is_err() {
            // (Said: the other side may be waiting to hear that more was written.)
            wrote(None);
            break;
        } else {
            wrote(Some(data.as_ref().len()));
        }
    }
    if resets && ends.broken() {
        let _ = socket2::SockRef::from(&s).set_linger(Some(Duration::ZERO));
        // A reset alone, no end first; on Windows shutting a way wakes no reader, so an end is said.
        #[cfg(not(windows))]
        {
            let _ = s.shutdown(std::net::Shutdown::Read);
            return;
        }
    }
    let _ = s.shutdown(std::net::Shutdown::Both);
}

/// The agent's end: connections it made for the viewer, each with a thread reading it and one
/// writing it, and what they read waiting to go out.
#[derive(Default)]
pub struct Ports {
    open: HashMap<u32, Conn<Piece>>,
    /// Bytes of the viewer's waiting to be written, on all connections together.
    writing: Arc<AtomicUsize>,
    /// Connections' threads still running (one closed may still be connecting, for a while).
    threads: Arc<AtomicUsize>,
    /// Bounded: a connection that reads faster than the viewer takes waits, and so does its sender.
    events: Option<(mpsc::SyncSender<ToClient>, Receiver<ToClient>)>,
    /// Called as a connection has something, for a loop that waits rather than looks.
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
    /// The last pump left some of what was read for the next turn.
    more: bool,
    /// Ports opened here for the viewer (closed with this), and who connected to them since
    /// the last pump.
    listening: Vec<Listening>,
    accepted: Option<(mpsc::SyncSender<(u16, TcpStream)>, Receiver<(u16, TcpStream)>)>,
    /// The viewer carries several forwards here: who connected is told with the port (`PortAccepted2`).
    shared: bool,
    /// How many connected to them so far: each one's number comes from it.
    came: u32,
    /// The viewer takes the end of one way of a connection alone (`ToClient::PortEof`).
    half: Arc<AtomicBool>,
    /// The viewer counts what is written, as this side does (`PortWindow`).
    counted: bool,
    /// The ports opened here that were let go of a moment ago, and when (`unlisten`).
    let_go: HashMap<u16, Instant>,
}

/// A port open here; its thread ends once this is dropped.
struct Listening(Arc<AtomicBool>, u16);

impl Drop for Listening {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
        wake(self.1);
    }
}

/// Ports one session may open on the agent's computer.
const MOST_LISTENING: usize = 32;
/// The numbers of connections made to them: apart from those the viewer numbers.
const ACCEPTED: u32 = 1 << 31;

/// A connection's thread, counted while it runs.
struct Running(Arc<AtomicUsize>);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// What a connection at the agent reads, passed to the viewer as `id`'s until it closes, while
/// a thread writes it what the viewer sends. One that only sends no more is said so alone to a
/// viewer that takes it (`half`): what the viewer still sends goes on being written.
fn carry(id: u32, s: TcpStream, wrx: Receiver<Piece>, (half, credit, (ends, resets)): (&AtomicBool, &Credit, (Arc<Ends>, bool)), wrote: impl FnMut(Option<usize>) + Send + 'static, tx: impl Fn(ToClient) -> bool) {
    let _ = s.set_nodelay(true);
    if let Ok(mut reading) = s.try_clone() {
        let reads = ends.clone();
        std::thread::spawn(move || write_out(s, wrx, (ends, resets), wrote));
        let mut buf = vec![0u8; CHUNK];
        loop {
            let most = credit.wait(CHUNK);
            // Let go of: nothing more is passed on, nor taken for its end.
            if most == 0 {
                break;
            }
            let read = reading.read(&mut buf[..most]);
            if credit.gone() {
                break;
            }
            if matches!(read, Ok(0)) {
                reads.here.store(true, Ordering::Relaxed);
            }
            match read {
                Ok(0) if half.load(Ordering::Relaxed) => {
                    let _ = tx(ToClient::PortEof { id });
                    return;
                }
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    credit.took(n);
                    if !tx(ToClient::PortData { id, data: buf[..n].to_vec() }) {
                        return;
                    }
                }
            }
        }
    }
    let _ = tx(ToClient::PortClosed { id });
}

impl Ports {
    /// Connections whose news calls `wake` as it comes.
    pub fn waking(wake: Arc<dyn Fn() + Send + Sync>) -> Ports {
        Ports { wake: Some(wake), ..Ports::default() }
    }

    /// What was read waits for the next turn, which should come at once.
    pub fn busy(&self) -> bool {
        self.more
    }

    fn events(&mut self) -> &mpsc::SyncSender<ToClient> {
        &self.events.get_or_insert_with(|| mpsc::sync_channel(64)).0
    }

    /// How a connection's thread passes on what it has: false once the agent has ended.
    fn teller(&mut self) -> impl Fn(ToClient) -> bool + Send + 'static + use<> {
        let events = self.events().clone();
        let wake = self.wake.clone();
        move |m: ToClient| {
            let sent = events.send(m).is_ok();
            wake.iter().for_each(|w| w());
            sent
        }
    }

    /// What is written to connection `id` here, told to a viewer that counts it.
    fn wrote(&mut self, id: u32, waiting: Arc<AtomicUsize>) -> impl FnMut(Option<usize>) + Send + 'static + use<> {
        let counted = self.counted;
        let (tx, mut sum) = (self.teller(), 0);
        move |n: Option<usize>| match n {
            Some(n) => {
                waiting.fetch_sub(n.min(waiting.load(Ordering::Relaxed)), Ordering::Relaxed);
                sum += n.max(LEAST);
                if counted && sum >= WINDOW / 4 {
                    let _ = tx(ToClient::PortWindow { id, add: std::mem::take(&mut sum) as u32 });
                }
            }
            // One that takes no more is closed, and the viewer told.
            None => {
                let _ = tx(ToClient::PortClosed { id });
            }
        }
    }

    fn full(&self) -> bool {
        self.open.len() >= MOST_OPEN || self.threads.load(Ordering::Relaxed) >= MOST_OPEN
    }

    /// Connects to `host`:`port` for the viewer's connection `id`, in the background; what the
    /// viewer sends meanwhile waits for it.
    pub fn open(&mut self, id: u32, host: String, port: u16) -> Option<ToClient> {
        if self.full() && !self.open.contains_key(&id) {
            return Some(ToClient::PortOpened { id, ok: false, text: n!("too many connections at once").into() });
        }
        let (conn, wrx) = Conn::new(self.counted);
        let (credit, wrote) = (conn.credit.clone(), self.wrote(id, conn.waiting.clone()));
        // (A viewer that counts says when a way ends before it closes: one that does not may
        // close what ended well without a word.)
        let resets = (conn.ends.clone(), self.counted);
        self.open.insert(id, conn);
        self.threads.fetch_add(1, Ordering::Relaxed);
        let running = Running(self.threads.clone());
        let (tx, half) = (self.teller(), self.half.clone());
        let spawned = std::thread::Builder::new().spawn(move || {
            let _running = running;
            match reach(&host, port) {
                Ok(s) => {
                    let _ = tx(ToClient::PortOpened { id, ok: true, text: String::new() });
                    carry(id, s, wrx, (&half, &credit, resets), wrote, tx);
                }
                Err(e) => {
                    let _ = tx(ToClient::PortOpened { id, ok: false, text: format!("{host}:{port}: {e}") });
                }
            }
        });
        if spawned.is_err() {
            self.open.remove(&id);
            return Some(ToClient::PortOpened { id, ok: false, text: n!("too many connections at once").into() });
        }
        None
    }

    /// Opens `port` on this computer (to itself only) for the viewer: who connects to it is
    /// told of by the next pump, as `ToClient::PortAccepted`.
    pub fn listen(&mut self, port: u16) -> Result<(), String> {
        if self.listening.len() >= MOST_LISTENING {
            return Err(n!("too many connections at once").into());
        }
        // (An agent that runs as the system could open the ports kept for its services.)
        if port < 1024 {
            return Err(format!("127.0.0.1:{port}: ports below 1024 are not opened"));
        }
        // (One let go of a moment ago is closed by its own thread: given that moment.)
        self.let_go.retain(|_, at| at.elapsed() < Duration::from_secs(1));
        let just = self.let_go.contains_key(&port);
        let since = Instant::now();
        let listener = loop {
            match TcpListener::bind(("127.0.0.1", port)) {
                Ok(l) => break l,
                Err(_) if just && since.elapsed() < Duration::from_millis(400) => std::thread::sleep(Duration::from_millis(20)),
                Err(e) => return Err(format!("127.0.0.1:{port}: {e}")),
            }
        };
        let stop = Arc::new(AtomicBool::new(false));
        let tx = self.accepted.get_or_insert_with(|| mpsc::sync_channel(16)).0.clone();
        let wake = self.wake.clone();
        let stopped = stop.clone();
        std::thread::Builder::new()
            .spawn(move || {
                for s in listener.incoming() {
                    // (Woken by a connection of its own as the port is closed.)
                    if stopped.load(Ordering::Relaxed) {
                        return;
                    }
                    let Ok(s) = s else {
                        std::thread::sleep(Duration::from_millis(100));
                        continue;
                    };
                    // (More than wait to be seen to are turned away.)
                    match tx.try_send((port, s)) {
                        Err(mpsc::TrySendError::Disconnected(_)) => return,
                        _ => wake.iter().for_each(|w| w()),
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        self.listening.push(Listening(stop, port));
        Ok(())
    }

    /// Someone connected to a port opened here: carried as a connection of its own number.
    fn accept(&mut self, port: u16, s: TcpStream) -> Option<ToClient> {
        if self.full() {
            return None;
        }
        self.came = self.came.wrapping_add(1);
        let id = ACCEPTED | self.came;
        let (conn, wrx) = Conn::new(self.counted);
        let (credit, wrote) = (conn.credit.clone(), self.wrote(id, conn.waiting.clone()));
        let resets = (conn.ends.clone(), self.counted);
        self.threads.fetch_add(1, Ordering::Relaxed);
        let running = Running(self.threads.clone());
        let (tx, half) = (self.teller(), self.half.clone());
        std::thread::Builder::new()
            .spawn(move || {
                let _running = running;
                carry(id, s, wrx, (&half, &credit, resets), wrote, tx);
            })
            .ok()?;
        self.open.insert(id, conn);
        Some(if self.shared { ToClient::PortAccepted2 { id, port } } else { ToClient::PortAccepted { id } })
    }

    /// What the viewer sent on `id`, for its connection here; the connection's end, to tell the
    /// viewer, when it takes no more.
    pub fn data(&mut self, id: u32, data: Vec<u8>) -> Option<ToClient> {
        let w = self.open.get(&id)?;
        // A piece larger than the viewer sends, or more than the session may have waiting.
        // Where both sides count, a connection is held to its window (and a piece more: one
        // may be on its way as the window fills), and many may each fill theirs.
        // (Below what a 32-bit program may hold.)
        let all = if cfg!(target_pointer_width = "32") { 512 << 20 } else { MOST_OPEN * (WINDOW + MOST_PIECE) };
        let most = if self.counted { all } else { MOST_WRITING };
        let over = self.counted && w.waiting.load(Ordering::Relaxed) + data.len() > WINDOW + MOST_PIECE;
        if over || data.len() > MOST_PIECE || self.writing.load(Ordering::Relaxed) + data.len() > most {
            self.open.remove(&id);
            return Some(ToClient::PortClosed { id });
        }
        self.writing.fetch_add(data.len(), Ordering::Relaxed);
        w.waiting.fetch_add(data.len(), Ordering::Relaxed);
        // One that takes nothing, or whose writing ended (it closed after it sent no more).
        match w.try_send(Piece(data, self.writing.clone())) {
            Err(_) => {
                self.open.remove(&id);
                Some(ToClient::PortClosed { id })
            }
            Ok(()) => None,
        }
    }

    pub fn close(&mut self, id: u32) {
        self.open.remove(&id);
    }

    /// The viewer's connection `id` sends no more: the one here is told so (an empty piece),
    /// and goes on being read.
    pub fn eof(&mut self, id: u32) -> Option<ToClient> {
        if self.open.get(&id)?.end(Piece(Vec::new(), self.writing.clone())) {
            return None;
        }
        self.open.remove(&id);
        Some(ToClient::PortClosed { id })
    }

    /// The viewer wrote `add` more of what connection `id` here sent it.
    pub fn window(&mut self, id: u32, add: u32) {
        if let Some(c) = self.open.get(&id) {
            c.credit.add(add as usize);
        }
    }

    /// Closes `port`, opened here for the viewer (who connected to it stays connected).
    pub fn unlisten(&mut self, port: u16) {
        self.listening.retain(|l| l.1 != port);
        self.let_go.insert(port, Instant::now());
    }

    /// The viewer carries several forwards on this connection, from now on.
    pub fn shares(&mut self) {
        self.shared = true;
    }

    /// The viewer counts what is written, as this side does, on connections made from now on.
    pub fn counts(&mut self) {
        self.counted = true;
    }

    /// The viewer takes the end of one way of a connection alone, from now on.
    pub fn halves(&mut self) {
        self.half.store(true, Ordering::Relaxed);
    }

    /// What the connections read, up to about `most` bytes this turn, so the screen keeps its share.
    pub fn pump(&mut self, most: usize) -> Vec<ToClient> {
        self.more = false;
        let came: Vec<(u16, TcpStream)> = self.accepted.as_ref().map(|(_, rx)| rx.try_iter().collect()).unwrap_or_default();
        // Told of before anything it sent.
        let mut out: Vec<ToClient> = came.into_iter().filter_map(|(port, s)| self.accept(port, s)).collect();
        let Some((_, rx)) = self.events.as_ref() else { return out };
        let mut size = 0;
        while size < most {
            let Ok(m) = rx.try_recv() else { break };
            if let ToClient::PortData { data, .. } = &m {
                size += data.len();
            }
            if let ToClient::PortClosed { id } | ToClient::PortOpened { id, ok: false, .. } = &m {
                self.open.remove(id);
            }
            out.push(m);
        }
        self.more = size >= most;
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A port here, a port there and a SOCKS proxy here each reach an echo server through a
    /// local agent and back. Needs SSHREMOTE_EXE (a built sshremote) for the agent.
    #[test]
    #[ignore]
    fn forwarded_ports_carry_connections_each_way() {
        if std::env::var_os("SSHREMOTE_EXE").is_none() {
            return;
        }
        let echo = TcpListener::bind("127.0.0.1:0").unwrap();
        let there = echo.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for s in echo.incoming().flatten() {
                std::thread::spawn(move || {
                    let mut r = s.try_clone().unwrap();
                    let mut w = s;
                    let _ = std::io::copy(&mut r, &mut w);
                });
            }
        });
        let free = crate::sys::test_port;
        let target = || crate::transport::Target::Local { capture: "synthetic".into() };
        let on = |fwd: &Forward| {
            for _ in 0..100 {
                if fwd.status() == Status::On {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            assert_eq!(fwd.status(), Status::On);
        };
        let big: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        let echoes = |mut c: TcpStream| {
            c.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            let mut w = c.try_clone().unwrap();
            let sent = big.clone();
            // All of it comes back after this side has said that it sends no more.
            std::thread::spawn(move || {
                w.write_all(&sent).unwrap();
                w.shutdown(std::net::Shutdown::Write).unwrap();
            });
            let mut got = Vec::new();
            c.read_to_end(&mut got).unwrap();
            assert!(got == big, "the echo came back changed: {} of {} bytes", got.len(), big.len());
        };
        // A port here that leads there.
        let here = free();
        let fwd = open_to(target(), here, Way::Local("127.0.0.1".into(), there)).unwrap();
        on(&fwd);
        echoes(TcpStream::connect(("127.0.0.1", here)).unwrap());
        drop(fwd);
        // A port there that leads here.
        let far = free();
        let fwd = open_to(target(), far, Way::Remote("127.0.0.1".into(), there)).unwrap();
        on(&fwd);
        echoes(TcpStream::connect(("127.0.0.1", far)).unwrap());
        // One that leads nowhere closes; the port is given back with the forward.
        let dead = free();
        let none = open_to(target(), dead, Way::Remote("127.0.0.1".into(), 1)).unwrap();
        on(&none);
        let mut c = TcpStream::connect(("127.0.0.1", dead)).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
        assert_eq!(c.read(&mut [0u8; 8]).unwrap_or(0), 0);
        // A port there that another program holds is refused, and said.
        let held = TcpListener::bind("127.0.0.1:0").unwrap();
        let busy = held.local_addr().unwrap().port();
        let taken = open_to(target(), busy, Way::Remote("127.0.0.1".into(), there)).unwrap();
        let since = Instant::now();
        while !matches!(taken.status(), Status::Failed(_)) && since.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(matches!(taken.status(), Status::Failed(ref why) if why.contains(&busy.to_string())), "{:?}", taken.status());
        drop((fwd, none, taken, held));
        let since = Instant::now();
        while TcpStream::connect(("127.0.0.1", far)).is_ok() {
            assert!(since.elapsed() < Duration::from_secs(10), "the port there stayed open");
            std::thread::sleep(Duration::from_millis(200));
        }
        // Forwards to one computer share one session: they come and go on it, and the last
        // one's end is its end.
        std::thread::sleep(Duration::from_millis(600));
        let before = OPENED.load(Ordering::Relaxed);
        // (An agent older than the sharing takes a session for each: SSHR_OLD_AGENT says so.)
        let shares = std::env::var_os("SSHR_OLD_AGENT").is_none();
        let (a, b, far2) = (free(), free(), free());
        let one = open_to(target(), a, Way::Local("127.0.0.1".into(), there)).unwrap();
        on(&one);
        let two = open_to(target(), b, Way::Socks).unwrap();
        let three = open_to(target(), far2, Way::Remote("127.0.0.1".into(), there)).unwrap();
        on(&two);
        on(&three);
        assert!(!shares || OPENED.load(Ordering::Relaxed) - before == 1, "one session for the three");
        echoes(TcpStream::connect(("127.0.0.1", a)).unwrap());
        echoes(TcpStream::connect(("127.0.0.1", far2)).unwrap());
        // A port there is one forward's; one that takes it over at once from a closed one gets it.
        if shares {
            assert!(open_to(target(), far2, Way::Remote("127.0.0.1".into(), there)).is_err(), "a second forward of one port there");
            drop(three);
            let three = open_to(target(), far2, Way::Remote("127.0.0.1".into(), there)).unwrap();
            on(&three);
            echoes(TcpStream::connect(("127.0.0.1", far2)).unwrap());
            drop(three);
        } else {
            drop(three);
        }
        // One that leaves takes its port there along; the others go on.
        let since = Instant::now();
        while TcpStream::connect(("127.0.0.1", far2)).is_ok() {
            assert!(since.elapsed() < Duration::from_secs(10), "the port there stayed open");
            std::thread::sleep(Duration::from_millis(100));
        }
        drop(one);
        std::thread::sleep(Duration::from_millis(500));
        assert!(TcpStream::connect(("127.0.0.1", a)).is_err(), "the port here stayed open");
        let mut c = TcpStream::connect(("127.0.0.1", b)).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        c.write_all(&[5, 1, 0, 5, 1, 0, 1, 127, 0, 0, 1]).unwrap();
        c.write_all(&there.to_be_bytes()).unwrap();
        let mut said = [0u8; 12];
        c.read_exact(&mut said).unwrap();
        assert_eq!((said[1], said[3]), (0, 0), "the proxy went on");
        echoes(c);
        assert!(!shares || OPENED.load(Ordering::Relaxed) - before == 1, "still the one session");
        drop(two);
        std::thread::sleep(Duration::from_millis(900));
        let again = open_to(target(), free(), Way::Socks).unwrap();
        on(&again);
        assert!(!shares || OPENED.load(Ordering::Relaxed) - before == 2, "a new session after the last one left");
        drop(again);
        // A side slow to take what comes makes the other wait: nothing is lost, either way.
        let slow = TcpListener::bind("127.0.0.1:0").unwrap();
        let slow_port = slow.local_addr().unwrap().port();
        const MUCH: usize = 24 << 20;
        let (sent_tx, sent) = mpsc::channel();
        std::thread::spawn(move || {
            for mut s in slow.incoming().flatten() {
                let sent_tx = sent_tx.clone();
                std::thread::spawn(move || {
                    let mut which = [0u8; 1];
                    s.read_exact(&mut which).unwrap();
                    if which[0] == b'D' {
                        // Much, as fast as it goes.
                        let _ = sent_tx.send(s.write_all(&vec![7u8; MUCH]).is_ok());
                    } else {
                        // Nothing taken for a while, then all of it, and how much it was.
                        std::thread::sleep(Duration::from_secs(2));
                        let mut all = Vec::new();
                        s.read_to_end(&mut all).unwrap();
                        let _ = s.write_all(&(all.len() as u64).to_le_bytes());
                    }
                });
            }
        });
        let here = free();
        let fwd = open_to(target(), here, Way::Local("127.0.0.1".into(), slow_port)).unwrap();
        on(&fwd);
        let mut c = TcpStream::connect(("127.0.0.1", here)).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
        c.write_all(b"D").unwrap();
        std::thread::sleep(Duration::from_secs(2));
        let mut got = Vec::new();
        c.read_to_end(&mut got).unwrap();
        assert_eq!(got.len(), MUCH, "what a slow reader was sent");
        assert_eq!(sent.recv_timeout(Duration::from_secs(10)), Ok(true));
        // One that takes nothing and then goes away: the far end is let go of, not left waiting.
        let mut c = TcpStream::connect(("127.0.0.1", here)).unwrap();
        c.write_all(b"D").unwrap();
        std::thread::sleep(Duration::from_secs(1));
        drop(c);
        assert_eq!(sent.recv_timeout(Duration::from_secs(10)), Ok(false), "the far end of a connection that went away");
        // So too after it said that it sends no more: the far end still sends, and is broken off.
        let mut c = TcpStream::connect(("127.0.0.1", here)).unwrap();
        c.write_all(b"D").unwrap();
        c.shutdown(std::net::Shutdown::Write).unwrap();
        std::thread::sleep(Duration::from_secs(1));
        drop(c);
        assert_eq!(sent.recv_timeout(Duration::from_secs(10)), Ok(false), "the far end of one that ended its way and went away");
        let mut c = TcpStream::connect(("127.0.0.1", here)).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
        c.write_all(b"U").unwrap();
        c.write_all(&vec![9u8; MUCH]).unwrap();
        c.shutdown(std::net::Shutdown::Write).unwrap();
        let mut count = [0u8; 8];
        c.read_exact(&mut count).unwrap();
        assert_eq!(u64::from_le_bytes(count) as usize, MUCH, "what a slow far end was sent");
        drop(fwd);
        // A SOCKS proxy here, asked in each version, by address and by name.
        let proxy = free();
        let fwd = open_to(target(), proxy, Way::Socks).unwrap();
        on(&fwd);
        let p = there.to_be_bytes();
        let mut c = TcpStream::connect(("127.0.0.1", proxy)).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        c.write_all(&[5, 1, 0]).unwrap();
        let mut two = [0u8; 2];
        c.read_exact(&mut two).unwrap();
        assert_eq!(two, [5, 0]);
        let mut ask = vec![5, 1, 0, 3, 9];
        ask.extend_from_slice(b"localhost");
        ask.extend_from_slice(&p);
        c.write_all(&ask).unwrap();
        let mut ten = [0u8; 10];
        c.read_exact(&mut ten).unwrap();
        assert_eq!(ten[..2], [5, 0]);
        echoes(c);
        let mut c = TcpStream::connect(("127.0.0.1", proxy)).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        c.write_all(&[4, 1, p[0], p[1], 127, 0, 0, 1, b'u', 0]).unwrap();
        let mut eight = [0u8; 8];
        c.read_exact(&mut eight).unwrap();
        assert_eq!(eight[..2], [0, 90]);
        echoes(c);
        let mut c = TcpStream::connect(("127.0.0.1", proxy)).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut ask = vec![4, 1, p[0], p[1], 0, 0, 0, 1, 0];
        ask.extend_from_slice(b"localhost\0");
        c.write_all(&ask).unwrap();
        c.read_exact(&mut eight).unwrap();
        assert_eq!(eight[..2], [0, 90]);
        echoes(c);
        // Somewhere nothing listens is said to have failed.
        let mut c = TcpStream::connect(("127.0.0.1", proxy)).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
        c.write_all(&[5, 1, 0]).unwrap();
        c.read_exact(&mut two).unwrap();
        c.write_all(&[5, 1, 0, 1, 127, 0, 0, 1, 0, 1]).unwrap();
        c.read_exact(&mut ten).unwrap();
        assert_eq!(ten[..2], [5, 4]);
        drop(fwd);
    }

    /// What a connection to the proxy asks is read in each version, and anything else is not.
    #[test]
    fn the_proxy_hears_where_a_connection_wants_to_go() {
        let asks = |sent: &[u8]| {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let mut c = TcpStream::connect(l.local_addr().unwrap()).unwrap();
            c.write_all(sent).unwrap();
            let _ = c.shutdown(std::net::Shutdown::Write);
            let (mut s, _) = l.accept().unwrap();
            socks::ask(&mut s)
        };
        let mut five = vec![5, 1, 0, 5, 1, 0, 3, 11];
        five.extend_from_slice(b"example.com");
        five.extend_from_slice(&443u16.to_be_bytes());
        assert_eq!(asks(&five), Some((socks::Asked::V5, "example.com".into(), 443)));
        assert_eq!(asks(&[5, 1, 0, 5, 1, 0, 1, 10, 0, 0, 7, 0, 22]), Some((socks::Asked::V5, "10.0.0.7".into(), 22)));
        let mut six = vec![5, 1, 0, 5, 1, 0, 4];
        six.extend_from_slice(&std::net::Ipv6Addr::LOCALHOST.octets());
        six.extend_from_slice(&[0, 80]);
        assert_eq!(asks(&six), Some((socks::Asked::V5, "::1".into(), 80)));
        assert_eq!(asks(&[4, 1, 0, 80, 10, 0, 0, 7, b'u', 0]), Some((socks::Asked::V4, "10.0.0.7".into(), 80)));
        assert_eq!(asks(b"\x04\x01\x00\x50\x00\x00\x00\x01\x00example.com\x00"), Some((socks::Asked::V4, "example.com".into(), 80)));
        // Only a password, a port to be opened there (BIND), a port 0, another protocol, half a request.
        assert_eq!(asks(&[5, 1, 2]), None);
        assert_eq!(asks(&[5, 1, 0, 5, 2, 0, 1, 10, 0, 0, 7, 0, 22]), None);
        assert_eq!(asks(&[5, 1, 0, 5, 1, 0, 1, 10, 0, 0, 7, 0, 0]), None);
        assert_eq!(asks(b"GET / HTTP/1.1\r\n\r\n"), None);
        assert_eq!(asks(&[5, 1, 0, 5, 1, 0, 3, 11, b'e']), None);
    }

    /// Ports let go of together can each be opened again at once.
    #[test]
    fn ports_let_go_of_together_open_again() {
        let mut tried = 0;
        for _ in 0..20 {
            let mut ports = Ports::default();
            let (a, b) = (crate::sys::test_port(), crate::sys::test_port());
            // (One taken meanwhile by another program: two others are picked.)
            if ports.listen(a).is_err() || ports.listen(b).is_err() {
                continue;
            }
            ports.unlisten(a);
            ports.unlisten(b);
            ports.listen(a).unwrap();
            ports.listen(b).unwrap();
            tried += 1;
        }
        assert!(tried > 10, "{tried}");
    }

    /// A port opened at the agent tells of who connects before what they send, carries both
    /// ways, and is closed with the session's ports.
    #[test]
    fn a_port_opened_at_the_agent_carries_who_connects() {
        let mut ports = Ports::default();
        assert!(ports.listen(80).is_err());
        let port = crate::sys::test_port();
        ports.listen(port).unwrap();
        assert!(ports.listen(port).is_err(), "taken");
        let mut c = TcpStream::connect(("127.0.0.1", port)).unwrap();
        c.write_all(b"hello").unwrap();
        let mut got = Vec::new();
        let since = Instant::now();
        while got.len() < 2 && since.elapsed() < Duration::from_secs(10) {
            got.extend(ports.pump(1 << 20));
            std::thread::sleep(Duration::from_millis(20));
        }
        let [ToClient::PortAccepted { id }, ToClient::PortData { id: of, data }] = &got[..] else { panic!("{got:?}") };
        assert!(id == of && *id & ACCEPTED != 0 && data == b"hello");
        assert!(ports.data(*id, b"back".to_vec()).is_none());
        c.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut back = [0u8; 4];
        c.read_exact(&mut back).unwrap();
        assert_eq!(&back, b"back");
        drop(ports);
        assert_eq!(c.read(&mut back).unwrap_or(0), 0, "closed with the ports");
        let since = Instant::now();
        while TcpStream::connect(("127.0.0.1", port)).is_ok() {
            assert!(since.elapsed() < Duration::from_secs(5), "the port stayed open");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    #[test]
    fn a_forward_is_not_tried_again_after_what_trying_cannot_change() {
        for why in [crate::chat::ENDED, crate::chat::TURNED_AWAY, "wrong password", "wrong code (the password was right)"] {
            assert!(for_good(why), "{why}");
        }
        for why in ["relay: offline", "relay: too many attempts; wait a minute", "the connection was lost", "Connection refused (os error 111)"] {
            assert!(!for_good(why), "{why}");
        }
    }

    /// A reader waits once a window's worth is on its way, and goes on as the other side says
    /// that it wrote some, or as the connection ends.
    #[test]
    fn a_reader_waits_for_the_other_side_to_take_what_it_sent() {
        let c = Credit::new(true);
        let mut sent = 0;
        while *c.0.lock().unwrap() >= LEAST {
            let n = c.wait(CHUNK);
            c.took(n);
            sent += n;
        }
        assert!(sent <= WINDOW && sent > WINDOW - CHUNK, "{sent}");
        let (tx, rx) = mpsc::channel();
        let waiting = c.clone();
        std::thread::spawn(move || tx.send(waiting.wait(CHUNK)));
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err(), "it went on with nothing taken");
        c.add(WINDOW / 4);
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)), Ok(CHUNK));
        // Small pieces count for more than they are: never more of them than the queue holds.
        let c = Credit::new(true);
        let mut pieces = 0;
        while *c.0.lock().unwrap() >= LEAST {
            c.took(1);
            pieces += 1;
        }
        assert_eq!(pieces, WINDOW / LEAST);
        let (conn, _rx) = Conn::<Vec<u8>>::new(true);
        let waiting = conn.credit.clone();
        while *waiting.0.lock().unwrap() >= LEAST {
            waiting.took(CHUNK);
        }
        drop(conn);
        assert_eq!(waiting.wait(CHUNK), 0, "freed with its connection: it waits no more, and passes nothing on");
        // One whose other side does not count never waits.
        let c = Credit::new(false);
        (0..100_000).for_each(|_| c.took(CHUNK));
        assert_eq!(c.wait(CHUNK), CHUNK);
    }

    /// The other side's end reaches the connection after all that waited for it, also where it
    /// came with no room left, while the connection is still held.
    #[test]
    fn the_end_waits_its_turn_behind_a_full_queue() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut far = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (here, _) = l.accept().unwrap();
        let (conn, rx) = Conn::<Vec<u8>>::new(false);
        let mut queued = 0;
        while conn.try_send(vec![1]).is_ok() {
            queued += 1;
        }
        assert!(conn.end(Vec::new()), "the end was taken");
        let writer = std::thread::spawn({
            let ends = conn.ends.clone();
            move || write_out(here, rx, (ends, true), |_| {})
        });
        far.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut got = Vec::new();
        far.read_to_end(&mut got).unwrap();
        assert_eq!(got.len(), queued, "all that waited, then the end");
        drop(conn);
        writer.join().unwrap();
        let (conn, rx) = Conn::<Vec<u8>>::new(false);
        drop(rx);
        assert!(!conn.end(Vec::new()), "a writer that is gone takes no more");
    }

    /// A connection let go of after the other side ended is closed well, all it was sent
    /// delivered; one held from sending more, or broken off there before it ended, is not.
    #[test]
    fn one_let_go_of_is_broken_off_only_where_it_was_held() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut far = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (here, _) = l.accept().unwrap();
        let (conn, rx) = Conn::<Vec<u8>>::new(true);
        conn.try_send(vec![7; 1000]).unwrap();
        assert!(conn.end(Vec::new()));
        let ends = conn.ends.clone();
        drop(conn);
        assert!(!ends.broken(), "not held");
        write_out(here, rx, (ends, true), |_| {});
        far.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut got = Vec::new();
        assert_eq!(far.read_to_end(&mut got).map_err(|e| e.kind()), Ok(1000));
        let (conn, _rx) = Conn::<Vec<u8>>::new(true);
        conn.end(Vec::new());
        while *conn.credit.0.lock().unwrap() >= LEAST {
            conn.credit.took(CHUNK);
        }
        let ends = conn.ends.clone();
        drop(conn);
        assert!(ends.broken(), "held");
        ends.here.store(true, Ordering::Relaxed);
        assert!(!ends.broken(), "both ways had ended");
        let (conn, _rx) = Conn::<Vec<u8>>::new(true);
        let ends = conn.ends.clone();
        drop(conn);
        assert!(ends.broken(), "the other side had not ended");
        // Broken off, it is reset there with no end first (where shutting a way wakes its reader).
        #[cfg(not(windows))]
        {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let mut far = TcpStream::connect(l.local_addr().unwrap()).unwrap();
            let (here, _) = l.accept().unwrap();
            let (conn, rx) = Conn::<Vec<u8>>::new(true);
            conn.try_send(vec![7; 1000]).unwrap();
            let ends = conn.ends.clone();
            drop(conn);
            let reading = here.try_clone().unwrap();
            let reader = std::thread::spawn(move || {
                let mut b = [0u8; 16];
                (&reading).read(&mut b).map(|n| n == 0)
            });
            write_out(here, rx, (ends, true), |_| {});
            assert_eq!(reader.join().unwrap().ok(), Some(true), "the reader here is woken");
            far.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut got = Vec::new();
            assert_eq!(far.read_to_end(&mut got).map_err(|e| e.kind()), Err(std::io::ErrorKind::ConnectionReset));
        }
    }

    /// Where a forward leads may be an IPv6 address in brackets, as ssh writes it.
    #[test]
    fn an_ipv6_address_in_brackets_is_reached() {
        let Ok(l) = TcpListener::bind("[::1]:0") else { return };
        let port = l.local_addr().unwrap().port();
        let (host, at) = dest(&format!("[::1]:{port}")).unwrap();
        assert_eq!((host.as_str(), at), ("[::1]", port));
        assert!(reach(&host, at).is_ok());
        assert!(reach("::1", port).is_ok());
    }

    /// A connection let go of passes nothing more on, and its reader waits for no room.
    #[test]
    fn one_let_go_of_passes_nothing_on() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut far = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (here, _) = l.accept().unwrap();
        let (conn, _rx) = Conn::<Vec<u8>>::new(true);
        let (credit, ends) = (conn.credit.clone(), conn.ends.clone());
        let (tx, events) = mpsc::channel();
        let reader = std::thread::spawn(move || read_in((1, 2), here, (&credit, &ends), tx));
        far.write_all(b"before").unwrap();
        assert!(matches!(events.recv_timeout(Duration::from_secs(5)), Ok(Event::Data(1, 2, d)) if d == b"before"));
        drop(conn);
        far.write_all(&[1u8; 50_000]).unwrap();
        reader.join().unwrap();
        let rest: Vec<Event> = events.try_iter().collect();
        assert!(matches!(rest[..], [Event::Closed(1, 2)]), "nothing passed on after: {}", rest.len());
        // Held for room when let go of: it waits no more.
        let c = Credit::new(true);
        c.took(WINDOW);
        let waiting = {
            let c = c.clone();
            std::thread::spawn(move || c.wait(CHUNK))
        };
        std::thread::sleep(Duration::from_millis(100));
        assert!(c.free(), "it was held");
        assert_eq!(waiting.join().unwrap(), 0);
        let uncounted = Credit::new(false);
        uncounted.free();
        assert_eq!(uncounted.wait(CHUNK), 0);
        // At the agent: one held, let go of after the viewer's end, is broken off, its end unsaid.
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut far = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (here, _) = l.accept().unwrap();
        std::thread::spawn(move || far.write_all(&vec![5u8; 3 * WINDOW]));
        let (conn, wrx) = Conn::<Piece>::new(true);
        assert!(conn.end(Piece(Vec::new(), Arc::new(AtomicUsize::new(0)))));
        let (credit, ends) = (conn.credit.clone(), conn.ends.clone());
        let said = Arc::new(Mutex::new(Vec::new()));
        let carrier = {
            let (credit, ends, said) = (credit.clone(), ends.clone(), said.clone());
            std::thread::spawn(move || carry(7, here, wrx, (&AtomicBool::new(true), &credit, (ends, true)), |_| {}, move |m| {
                said.lock().unwrap().push(matches!(m, ToClient::PortEof { .. }));
                true
            }))
        };
        let since = Instant::now();
        while *credit.0.lock().unwrap() >= LEAST && since.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(10));
        }
        drop(conn);
        carrier.join().unwrap();
        assert!(!said.lock().unwrap().iter().any(|eof| *eof), "no end said");
        assert!(!ends.here.load(Ordering::Relaxed) && ends.broken());
    }

    /// A computer that took the word at the door is asked with it always; one that did not, for
    /// a day; one not heard of yet, at once.
    #[test]
    fn a_no_at_the_door_is_kept_a_day() {
        let now = 10 * NOT_AGAIN_FOR;
        assert_eq!(door_verdict(None, now), None);
        assert_eq!(door_verdict(Some((true, 0)), now), Some(true));
        assert_eq!(door_verdict(Some((false, now - 60)), now), Some(false));
        assert_eq!(door_verdict(Some((false, now - NOT_AGAIN_FOR - 1)), now), None);
    }
}
