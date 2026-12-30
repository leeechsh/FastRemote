//! The engine of another process of this computer, used from this one: the Windows app beside the
//! system host calls other devices through the host's engine, so that the computer logs in to the
//! gateway once, under its own name, and both directions share one path.
//!
//! The host listens on 127.0.0.1 and tells the app the port and a key through a file only this
//! user (and SYSTEM) can read; each end proves it knows the key before anything else is said, so
//! another user of the computer can't use the host's device key, and nothing that took the port
//! can pass for the host. Each session is a connection of its own. Only calls: the host's engine
//! takes sessions from others itself.
//!
//! What the engine reports is mirrored as the C interface has it (session_wait's events, the
//! close code and reason), so that a session from here is used as one of this process's.
//! Datagrams go as they come and are dropped when the other side's queue is full, as the engine
//! drops them; streams take turns with a window, so that a file being sent can't hold up the
//! picture behind it.

use crate::engine::{self, Batch, Info, Key, Path, Priority, Session, ECLOSED, ETIMEDOUT, ON_CLOSED, ON_OPEN, ON_PATH, ON_PENDING, ON_READABLE, ON_RECOVERY};
use crate::link::Stream;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Where the host's proxy is, as it tells the app.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Via {
    pub port: u16,
    /// 32 bytes, in hex.
    pub key: String,
    /// The host's login at the gateway, for the app to show.
    pub login: crate::remote::Status,
}

const MAGIC: &[u8; 8] = b"FRPROXY1";
const MAX_FRAME: usize = 1 << 20;
/// A stream's bytes on their way at most, each way.
const WINDOW: u32 = 1 << 20;
const CHUNK: usize = 64 << 10;
/// A datagram channel's queue here when its opener said 0.
const DGRAM_ROOM: usize = 1 << 20;
const HANDSHAKE: Duration = Duration::from_secs(5);
/// The engine logs in (20 s at most) before it calls.
const CONNECT: Duration = Duration::from_secs(40);

// From the app.
const C_CONNECT: u8 = 1;
const C_OPEN: u8 = 2;
const C_SEND: u8 = 3;
const C_WRITE: u8 = 4;
const C_FINISH: u8 = 5;
const C_CLOSE: u8 = 6;
const C_CREDIT: u8 = 7;
// From the host.
const S_CONNECTED: u8 = 101;
const S_OPENED: u8 = 102;
const S_STATE: u8 = 103;
const S_DGRAMS: u8 = 104;
const S_DATA: u8 = 105;
const S_END: u8 = 106;
const S_WROTE: u8 = 107;

// ---- frames -----------------------------------------------------------------------

fn write_frame(w: &mut impl Write, ty: u8, parts: &[&[u8]]) -> io::Result<()> {
    let len = 1 + parts.iter().map(|p| p.len()).sum::<usize>();
    let mut b = Vec::with_capacity(4 + len);
    b.extend_from_slice(&(len as u32).to_le_bytes());
    b.push(ty);
    for p in parts {
        b.extend_from_slice(p);
    }
    w.write_all(&b)
}

fn read_frame(r: &mut impl Read) -> io::Result<(u8, Vec<u8>)> {
    let mut h = [0u8; 5];
    r.read_exact(&mut h)?;
    let len = u32::from_le_bytes([h[0], h[1], h[2], h[3]]) as usize;
    if len == 0 || len > MAX_FRAME {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "proxy: bad frame"));
    }
    let mut b = vec![0u8; len - 1];
    r.read_exact(&mut b)?;
    Ok((h[4], b))
}

/// Reads the fields of a frame; None when it is cut short.
struct Fields<'a>(&'a [u8]);

impl<'a> Fields<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        if self.0.len() < n {
            return None;
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Some(a)
    }
    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }
    fn u16(&mut self) -> Option<u16> {
        self.take(2).map(|b| u16::from_le_bytes([b[0], b[1]]))
    }
    fn u32(&mut self) -> Option<u32> {
        self.take(4).map(|b| u32::from_le_bytes(b.try_into().unwrap()))
    }
    fn i32(&mut self) -> Option<i32> {
        self.u32().map(|v| v as i32)
    }
    fn short(&mut self) -> Option<String> {
        let n = self.u8()? as usize;
        self.take(n).map(|b| String::from_utf8_lossy(b).into_owned())
    }
    fn rest(&mut self) -> &'a [u8] {
        std::mem::take(&mut self.0)
    }
}

fn short(s: &str) -> Vec<u8> {
    let mut end = s.len().min(255);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    [&[end as u8], &s.as_bytes()[..end]].concat()
}

// ---- proving the key --------------------------------------------------------------

fn proof(key: &Key, who: u8, a: &[u8; 16], b: &[u8; 16]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(MAGIC);
    h.update(key);
    h.update([who]);
    h.update(a);
    h.update(b);
    h.finalize().into()
}

fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

fn nonce() -> io::Result<[u8; 16]> {
    let mut n = [0u8; 16];
    getrandom::getrandom(&mut n).map_err(|e| io::Error::other(e.to_string()))?;
    Ok(n)
}

fn refused() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, "proxy: wrong key")
}

fn prove_as_app(tcp: &mut TcpStream, key: &Key) -> io::Result<()> {
    let mine = nonce()?;
    tcp.write_all(&[&MAGIC[..], &mine].concat())?;
    let mut b = [0u8; 48];
    tcp.read_exact(&mut b)?;
    let theirs: [u8; 16] = b[..16].try_into().unwrap();
    if !same(&b[16..], &proof(key, b'h', &mine, &theirs)) {
        return Err(refused());
    }
    tcp.write_all(&proof(key, b'a', &mine, &theirs))
}

fn prove_as_host(tcp: &mut TcpStream, key: &Key) -> io::Result<()> {
    let mut b = [0u8; 24];
    tcp.read_exact(&mut b)?;
    if &b[..8] != MAGIC {
        return Err(refused());
    }
    let theirs: [u8; 16] = b[8..].try_into().unwrap();
    let mine = nonce()?;
    tcp.write_all(&[&mine[..], &proof(key, b'h', &theirs, &mine)].concat())?;
    let mut p = [0u8; 32];
    tcp.read_exact(&mut p)?;
    if !same(&p, &proof(key, b'a', &theirs, &mine)) {
        return Err(refused());
    }
    Ok(())
}

// ---- the host's side --------------------------------------------------------------

/// Starts taking the app's calls: where, for the app. Runs as long as the process.
pub fn serve() -> io::Result<Via> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let port = listener.local_addr()?.port();
    let mut key = [0u8; 32];
    getrandom::getrandom(&mut key).map_err(|e| io::Error::other(e.to_string()))?;
    std::thread::Builder::new().name("proxy".into()).spawn(move || {
        for tcp in listener.incoming().flatten() {
            let _ = std::thread::Builder::new().name("proxy-session".into()).spawn(move || {
                if let Err(e) = serve_one(tcp, &key) {
                    crate::crumb(&format!("proxy: {e}"));
                }
            });
        }
    })?;
    Ok(Via { port, key: hex(&key), ..Default::default() })
}

struct Served {
    s: Session,
    out: Mutex<Stream>,
    /// The connection to the app is gone.
    gone: AtomicBool,
    /// The sticky events seen (PENDING, OPEN, CLOSED).
    seen: AtomicU32,
    streams: Mutex<HashMap<u8, Arc<Pipe>>>,
}

/// One stream of a session, at the host.
struct Pipe {
    /// How much the app has room for.
    credit: Mutex<u32>,
    more: Condvar,
    to_engine: mpsc::Sender<Option<Vec<u8>>>,
}

impl Served {
    fn send(&self, ty: u8, parts: &[&[u8]]) {
        if self.gone.load(Relaxed) {
            return;
        }
        let mut out = self.out.lock().unwrap();
        if write_frame(&mut *out, ty, parts).is_err() {
            self.gone.store(true, Relaxed);
            let _ = out.shutdown(Shutdown::Both);
        }
    }

    fn state(&self) {
        let i = self.s.info();
        let mut seen = self.seen.load(Relaxed);
        if i.closed {
            seen |= ON_CLOSED;
        }
        if i.open {
            seen |= ON_OPEN;
        }
        self.seen.fetch_or(seen, Relaxed);
        self.send(S_STATE, &[&encode_info(seen, &i)]);
    }

    fn over(&self) -> bool {
        self.gone.load(Relaxed) || self.seen.load(Relaxed) & ON_CLOSED != 0
    }
}

fn encode_info(seen: u32, i: &Info) -> Vec<u8> {
    let mut b = Vec::with_capacity(128);
    b.extend_from_slice(&seen.to_le_bytes());
    b.push(i.closed as u8);
    // Open, and then: whether it is recovering, and its path. (It was only
    // the first bit once: an app that still reads it so takes any of them for open.)
    b.push(if i.open { 1 | (i.recovering as u8) << 1 | (i.path as u8) << 2 } else { 0 });
    b.push(i.peer_key.is_some() as u8);
    b.extend_from_slice(&i.peer_key.unwrap_or_default());
    b.extend_from_slice(&i.close_code.to_le_bytes());
    b.extend(short(&i.peer_node));
    b.extend(short(&i.pairing_code));
    b.extend_from_slice(i.close_reason.as_bytes());
    b
}

fn decode_info(b: &[u8]) -> Option<(u32, Info)> {
    let mut f = Fields(b);
    let seen = f.u32()?;
    let (closed, how, has_key) = (f.u8()? != 0, f.u8()?, f.u8()? != 0);
    let (open, recovering, path) = (how != 0, how & 2 != 0, Path::from_code(how >> 2));
    let key: Key = f.take(32)?.try_into().ok()?;
    let close_code = f.i32()?;
    let peer_node = f.short()?;
    let pairing_code = f.short()?;
    let close_reason = String::from_utf8_lossy(f.rest()).into_owned();
    Some((seen, Info { closed, open, recovering, path, peer_node, peer_key: has_key.then_some(key), pairing_code, close_code, close_reason }))
}

fn serve_one(mut tcp: TcpStream, key: &Key) -> io::Result<()> {
    tcp.set_nodelay(true)?;
    tcp.set_read_timeout(Some(HANDSHAKE))?;
    prove_as_host(&mut tcp, key)?;
    let (ty, b) = read_frame(&mut tcp)?;
    if ty != C_CONNECT {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "proxy: no call"));
    }
    let mut f = Fields(&b);
    let bad = || io::Error::new(io::ErrorKind::InvalidData, "proxy: bad call");
    let expected: Option<Key> = match f.u8().ok_or_else(bad)? {
        0 => None,
        _ => Some(f.take(32).ok_or_else(bad)?.try_into().unwrap()),
    };
    let node = f.short().ok_or_else(bad)?;
    let hello = f.rest().to_vec();
    let s = match crate::remote::call_here(&node, expected.as_ref(), &hello) {
        Ok(s) => s,
        Err(why) => return write_frame(&mut tcp, S_CONNECTED, &[&[1], why.as_bytes()]),
    };
    write_frame(&mut tcp, S_CONNECTED, &[&[0]])?;
    tcp.set_read_timeout(None)?;
    let tcp = Stream::from(tcp);
    let mut from_app = tcp.try_clone()?;
    let c = Arc::new(Served { s, out: Mutex::new(tcp), gone: AtomicBool::new(false), seen: AtomicU32::new(0), streams: Mutex::default() });
    {
        let c = c.clone();
        std::thread::Builder::new().name("proxy-state".into()).spawn(move || watch(&c))?;
    }
    let done = (|| -> io::Result<()> {
        loop {
            let (ty, b) = read_frame(&mut from_app)?;
            take(&c, ty, &b).ok_or_else(bad)?;
        }
    })();
    // The app closed it or went away: so does the session.
    c.gone.store(true, Relaxed);
    if !c.s.info().closed {
        c.s.close(0, "", Duration::from_millis(500));
    }
    for p in c.streams.lock().unwrap().values() {
        p.more.notify_all();
    }
    let _ = c.out.lock().unwrap().shutdown(Shutdown::Both);
    match done {
        Err(e) if e.kind() != io::ErrorKind::UnexpectedEof && e.kind() != io::ErrorKind::ConnectionReset => Err(e),
        _ => Ok(()),
    }
}

/// The session's state, to the app whenever it changes.
fn watch(c: &Served) {
    let mut last = Vec::new();
    loop {
        let seen = c.seen.load(Relaxed);
        let got = c.s.wait((ON_PENDING | ON_OPEN) & !seen | ON_PATH | ON_RECOVERY, Duration::from_millis(250));
        c.seen.fetch_or(got & (ON_PENDING | ON_OPEN | ON_CLOSED), Relaxed);
        let seen = c.seen.load(Relaxed);
        let now = encode_info(seen, &c.s.info());
        if now != last {
            c.send(S_STATE, &[&now]);
            last = now;
        }
        if c.gone.load(Relaxed) {
            return;
        }
        if seen & ON_CLOSED != 0 {
            // What the streams still had, and how they ended, go first; then the connection, so
            // that its thread here doesn't wait for the app to let go of the session.
            std::thread::sleep(Duration::from_secs(2));
            let _ = c.out.lock().unwrap().shutdown(Shutdown::Both);
            return;
        }
    }
}

/// One frame from the app. None: it made no sense.
fn take(c: &Arc<Served>, ty: u8, b: &[u8]) -> Option<()> {
    let mut f = Fields(b);
    match ty {
        C_OPEN => {
            let (id, kind, priority, send, recv) = (f.u8()?, f.u8()?, f.u8()?, f.u32()?, f.u32()?);
            let priority = match priority {
                0 => Priority::Realtime,
                1 => Priority::Media,
                _ => Priority::Bulk,
            };
            let rc = match kind {
                1 => c.s.open_stream(id, priority, send, recv != 0).map(|st| pipe(c, id, st)),
                _ => c.s.open_datagrams(id, priority, send, recv).map(|()| datagrams(c, id)),
            };
            c.send(S_OPENED, &[&[id], &rc.err().unwrap_or(0).to_le_bytes()]);
        }
        C_SEND => {
            let id = f.u8()?;
            // A full queue: late, it is worth nothing (as at net.rs).
            let _ = c.s.send(id, f.rest(), &[]);
        }
        C_WRITE | C_FINISH => {
            let id = f.u8()?;
            let p = c.streams.lock().unwrap().get(&id).cloned()?;
            let _ = p.to_engine.send((ty == C_WRITE).then(|| f.rest().to_vec()));
        }
        C_CLOSE => {
            let (code, linger) = (f.i32()?, f.u32()?);
            let reason = String::from_utf8_lossy(f.rest()).into_owned();
            c.s.close(code, &reason, Duration::from_millis(linger as u64));
        }
        C_CREDIT => {
            let (id, n) = (f.u8()?, f.u32()?);
            if let Some(p) = c.streams.lock().unwrap().get(&id) {
                *p.credit.lock().unwrap() += n;
                p.more.notify_all();
            }
        }
        _ => return None,
    }
    Some(())
}

/// What comes on a datagram channel goes to the app, a batch to a frame.
fn datagrams(c: &Arc<Served>, id: u8) {
    let c = c.clone();
    let _ = std::thread::Builder::new().name("proxy-datagrams".into()).spawn(move || {
        let mut batch = Batch::new(64);
        let mut frame = Vec::new();
        while !c.gone.load(Relaxed) {
            match c.s.recv(id, &mut batch, Duration::from_millis(250)) {
                Err(_) => return,
                Ok(0) => {}
                Ok(_) => {
                    frame.clear();
                    frame.push(id);
                    for d in batch.iter() {
                        frame.extend_from_slice(&(d.len() as u16).to_le_bytes());
                        frame.extend_from_slice(d);
                    }
                    c.send(S_DGRAMS, &[&frame]);
                }
            }
        }
    });
}

/// A stream: what the app writes goes in, in order, and what comes out goes to the app as far
/// as it has room.
fn pipe(c: &Arc<Served>, id: u8, st: engine::Stream) {
    let (tx, rx) = mpsc::channel::<Option<Vec<u8>>>();
    let p = Arc::new(Pipe { credit: Mutex::new(WINDOW), more: Condvar::new(), to_engine: tx });
    c.streams.lock().unwrap().insert(id, p.clone());
    let (c1, mut w) = (c.clone(), st.clone());
    let _ = std::thread::Builder::new().name("proxy-write".into()).spawn(move || {
        for m in rx {
            match m {
                Some(d) => {
                    if w.write_all(&d).is_err() {
                        return;
                    }
                    c1.send(S_WROTE, &[&[id], &(d.len() as u32).to_le_bytes()]);
                }
                None => w.finish(),
            }
        }
    });
    let (c, mut r) = (c.clone(), st);
    let _ = std::thread::Builder::new().name("proxy-read".into()).spawn(move || {
        let mut buf = vec![0u8; CHUNK];
        loop {
            let room = {
                let mut credit = p.credit.lock().unwrap();
                while *credit == 0 && !c.over() {
                    credit = p.more.wait_timeout(credit, Duration::from_millis(250)).unwrap().0;
                }
                *credit as usize
            };
            if c.gone.load(Relaxed) {
                return;
            }
            let end = match r.read(&mut buf[..room.clamp(1, CHUNK)]) {
                Ok(0) => 0,
                Ok(n) => {
                    *p.credit.lock().unwrap() -= n as u32;
                    c.send(S_DATA, &[&[id], &buf[..n]]);
                    continue;
                }
                // The app reads the reason from the session's state, which goes first.
                Err(e) if matches!(e.kind(), io::ErrorKind::NetworkUnreachable | io::ErrorKind::Other) && c.s.info().closed => ECLOSED,
                Err(_) => -1,
            };
            c.state();
            c.send(S_END, &[&[id], &end.to_le_bytes()]);
            return;
        }
    });
}

// ---- the app's side ---------------------------------------------------------------

/// Calls `node` through the host's engine.
pub fn call(via: &Via, node: &str, expected: Option<&Key>, hello: &[u8]) -> Result<Session, String> {
    let key = unhex(&via.key).ok_or("FastRemote 的后台服务给的密钥无效")?;
    let unreachable = |e: io::Error| format!("联系不上 FastRemote 的后台服务：{e}");
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, via.port));
    let mut tcp = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).map_err(unreachable)?;
    tcp.set_nodelay(true).map_err(unreachable)?;
    tcp.set_read_timeout(Some(HANDSHAKE)).map_err(unreachable)?;
    prove_as_app(&mut tcp, &key).map_err(unreachable)?;
    let flag: &[u8] = if expected.is_some() { &[1] } else { &[0] };
    let expected = expected.map_or(&[][..], |k| &k[..]);
    write_frame(&mut tcp, C_CONNECT, &[flag, expected, &short(node), hello]).map_err(unreachable)?;
    tcp.set_read_timeout(Some(CONNECT)).map_err(unreachable)?;
    let (ty, b) = read_frame(&mut tcp).map_err(unreachable)?;
    match (ty, b.split_first()) {
        (S_CONNECTED, Some((0, _))) => {}
        (S_CONNECTED, Some((_, why))) => return Err(String::from_utf8_lossy(why).into_owned()),
        _ => return Err(unreachable(io::Error::new(io::ErrorKind::InvalidData, "bad answer"))),
    }
    tcp.set_read_timeout(None).map_err(unreachable)?;
    let shared = Arc::new(Shared::default());
    let tcp = Stream::from(tcp);
    let mut from_host = tcp.try_clone().map_err(unreachable)?;
    let sh = shared.clone();
    std::thread::Builder::new()
        .name("proxy-in".into())
        .spawn(move || {
            while let Ok((ty, b)) = read_frame(&mut from_host) {
                if sh.take(ty, &b).is_none() {
                    break;
                }
            }
            sh.lost();
        })
        .map_err(|e| e.to_string())?;
    Ok(Session::proxied(Remote { out: Mutex::new(tcp), shared }))
}

/// A session of the host's engine, as this process sees it.
pub struct Remote {
    out: Mutex<Stream>,
    shared: Arc<Shared>,
}

#[derive(Default)]
struct Shared {
    st: Mutex<St>,
    changed: Condvar,
}

#[derive(Default)]
struct St {
    seen: u32,
    readable: bool,
    info: Info,
    /// The connection to the host is gone.
    lost: bool,
    datagrams: HashMap<u8, Queue>,
    streams: HashMap<u8, Flow>,
    opened: HashMap<u8, i32>,
}

#[derive(Default)]
struct Queue {
    q: VecDeque<Vec<u8>>,
    bytes: usize,
    room: usize,
}

#[derive(Default)]
struct Flow {
    inbox: VecDeque<u8>,
    /// How it ended (0: the end the peer wrote, else a code), once the inbox is empty.
    end: Option<i32>,
    /// Read here, not yet given back to the host.
    read: u32,
    /// Written here, not yet into the engine there.
    unwritten: u32,
}

impl Shared {
    fn take(&self, ty: u8, b: &[u8]) -> Option<()> {
        let mut f = Fields(b);
        let mut st = self.st.lock().unwrap();
        match ty {
            S_STATE => {
                let (seen, info) = decode_info(b)?;
                st.seen |= seen;
                st.info = info;
            }
            S_OPENED => {
                let (id, rc) = (f.u8()?, f.i32()?);
                st.opened.insert(id, rc);
            }
            S_DGRAMS => {
                let id = f.u8()?;
                let Some(q) = st.datagrams.get_mut(&id) else { return Some(()) };
                while let Some(n) = f.u16() {
                    let d = f.take(n as usize)?;
                    // As the engine does when its queue is full: the new ones go.
                    if q.bytes + d.len() <= q.room {
                        q.bytes += d.len();
                        q.q.push_back(d.to_vec());
                    }
                }
                st.readable = true;
            }
            S_DATA => {
                let id = f.u8()?;
                st.streams.entry(id).or_default().inbox.extend(f.rest());
                st.readable = true;
            }
            S_END => {
                let (id, rc) = (f.u8()?, f.i32()?);
                st.streams.entry(id).or_default().end = Some(rc);
            }
            S_WROTE => {
                let (id, n) = (f.u8()?, f.u32()?);
                let fl = st.streams.entry(id).or_default();
                fl.unwritten = fl.unwritten.saturating_sub(n);
            }
            _ => return None,
        }
        drop(st);
        self.changed.notify_all();
        Some(())
    }

    fn lost(&self) {
        let mut st = self.st.lock().unwrap();
        st.lost = true;
        st.seen |= ON_CLOSED;
        if !st.info.closed {
            st.info.closed = true;
            st.info.open = false;
            st.info.close_code = ECLOSED;
            st.info.close_reason = "FastRemote 的后台服务断开了".into();
        }
        drop(st);
        self.changed.notify_all();
    }
}

fn deadline(timeout_ms: i32) -> Option<Instant> {
    (timeout_ms >= 0).then(|| Instant::now() + Duration::from_millis(timeout_ms as u64))
}

impl Remote {
    fn send(&self, ty: u8, parts: &[&[u8]]) -> Result<(), i32> {
        let mut out = self.out.lock().unwrap();
        write_frame(&mut *out, ty, parts).map_err(|_| ECLOSED)
    }

    /// Waits on the state until `ready` says something, or `until`. None: the time is up.
    fn wait_for<T>(&self, until: Option<Instant>, mut ready: impl FnMut(&mut St) -> Option<T>) -> Option<T> {
        let mut st = self.shared.st.lock().unwrap();
        loop {
            if let Some(t) = ready(&mut st) {
                return Some(t);
            }
            match until {
                None => st = self.shared.changed.wait(st).unwrap(),
                Some(end) => {
                    let left = end.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return None;
                    }
                    st = self.shared.changed.wait_timeout(st, left).unwrap().0;
                }
            }
        }
    }

    pub(crate) fn info(&self) -> Info {
        self.shared.st.lock().unwrap().info.clone()
    }

    /// As session_wait: the events of `mask` that happened, 0 when none came in time.
    pub(crate) fn wait(&self, mask: u32, timeout_ms: i32) -> u32 {
        self.wait_for(deadline(timeout_ms), |st| {
            let mut got = st.seen & mask & (ON_OPEN | ON_PENDING | ON_CLOSED);
            if mask & ON_READABLE != 0 && st.readable {
                st.readable = false;
                got |= ON_READABLE;
            }
            (got != 0).then_some(got)
        })
        .unwrap_or(0)
    }

    pub(crate) fn close(&self, code: i32, reason: &str, linger: Duration) {
        let _ = self.send(C_CLOSE, &[&code.to_le_bytes(), &(linger.as_millis() as u32).to_le_bytes(), reason.as_bytes()]);
    }

    /// `kind`: 1 a stream (`recv` != 0: closing it ends the session), 2 datagrams.
    pub(crate) fn open(&self, id: u8, kind: u8, priority: Priority, send: u32, recv: u32) -> Result<(), i32> {
        {
            let mut st = self.shared.st.lock().unwrap();
            st.opened.remove(&id);
            match kind {
                1 => {
                    st.streams.insert(id, Flow::default());
                }
                _ => {
                    let room = if recv == 0 { DGRAM_ROOM } else { recv as usize };
                    st.datagrams.insert(id, Queue { room, ..Default::default() });
                }
            }
        }
        self.send(C_OPEN, &[&[id, kind, priority as u8], &send.to_le_bytes(), &recv.to_le_bytes()])?;
        let rc = self.wait_for(Some(Instant::now() + HANDSHAKE), |st| match st.opened.get(&id) {
            Some(rc) => Some(*rc),
            None if st.lost => Some(ECLOSED),
            None => None,
        });
        match rc.unwrap_or(ETIMEDOUT) {
            0 => Ok(()),
            rc => Err(rc),
        }
    }

    pub(crate) fn send_datagram(&self, id: u8, head: &[u8], body: &[u8]) -> Result<(), i32> {
        self.send(C_SEND, &[&[id], head, body])
    }

    pub(crate) fn recv(&self, id: u8, b: &mut Batch, timeout: Duration) -> Result<usize, i32> {
        let got = self.wait_for(Some(Instant::now() + timeout), |st| {
            let q = st.datagrams.get_mut(&id)?;
            if q.q.is_empty() {
                return (st.lost || st.info.closed).then_some(Err(ECLOSED));
            }
            let mut n = 0;
            while n < b.capacity() {
                let Some(d) = q.q.pop_front() else { break };
                q.bytes -= d.len();
                b.put(n, &d);
                n += 1;
            }
            Some(Ok(n))
        });
        let n = got.unwrap_or(Ok(0))?;
        b.set_count(n);
        Ok(n)
    }

    /// As stream_read: 0 with `n` bytes (none at the end), or a code.
    pub(crate) fn stream_read(&self, id: u8, buf: &mut [u8], timeout_ms: i32, n: &mut usize) -> i32 {
        let mut give_back = 0;
        let rc = self.wait_for(deadline(timeout_ms), |st| {
            let lost = st.lost;
            let fl = st.streams.get_mut(&id)?;
            if fl.inbox.is_empty() {
                return match fl.end {
                    Some(rc) => Some(rc),
                    None if lost => Some(ECLOSED),
                    None => None,
                };
            }
            let k = buf.len().min(fl.inbox.len());
            for (o, i) in buf.iter_mut().zip(fl.inbox.drain(..k)) {
                *o = i;
            }
            *n = k;
            fl.read += k as u32;
            // Given back in pieces: a frame for each small read would be many.
            if fl.read >= WINDOW / 4 || fl.inbox.is_empty() {
                give_back = std::mem::take(&mut fl.read);
            }
            Some(0)
        });
        if give_back > 0 {
            let _ = self.send(C_CREDIT, &[&[id], &give_back.to_le_bytes()]);
        }
        rc.unwrap_or(ETIMEDOUT)
    }

    /// As stream_write: 0 with how much of `buf` went (some), or a code.
    pub(crate) fn stream_write(&self, id: u8, buf: &[u8], timeout_ms: i32, n: &mut usize) -> i32 {
        let room = self.wait_for(deadline(timeout_ms), |st| {
            if st.lost || st.info.closed {
                return Some(Err(ECLOSED));
            }
            let fl = st.streams.get_mut(&id)?;
            if fl.unwritten >= WINDOW {
                return None;
            }
            let k = buf.len().min((WINDOW - fl.unwritten) as usize).min(CHUNK);
            fl.unwritten += k as u32;
            Some(Ok(k))
        });
        match room {
            None => ETIMEDOUT,
            Some(Err(rc)) => rc,
            Some(Ok(k)) => match self.send(C_WRITE, &[&[id], &buf[..k]]) {
                Ok(()) => {
                    *n = k;
                    0
                }
                Err(rc) => rc,
            },
        }
    }

    pub(crate) fn finish(&self, id: u8) {
        let _ = self.send(C_FINISH, &[&[id]]);
    }
}

impl Drop for Remote {
    /// The host closes the session when the connection ends; what was sent before arrives first.
    fn drop(&mut self) {
        let _ = self.out.lock().unwrap().shutdown(Shutdown::Write);
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Option<Key> {
    if s.len() != 64 {
        return None;
    }
    let mut k = [0u8; 32];
    for (i, b) in k.iter_mut().enumerate() {
        *b = u8::from_str_radix(s.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(k)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_go_and_come_whole() {
        let mut b = Vec::new();
        write_frame(&mut b, S_DATA, &[&[7], b"abc"]).unwrap();
        let (ty, body) = read_frame(&mut &b[..]).unwrap();
        assert_eq!((ty, &body[..]), (S_DATA, &[7, b'a', b'b', b'c'][..]));
        let mut huge = Vec::new();
        huge.extend_from_slice(&((MAX_FRAME + 1) as u32).to_le_bytes());
        huge.push(0);
        assert!(read_frame(&mut &huge[..]).is_err());
    }

    #[test]
    fn the_state_goes_as_it_was() {
        let i = Info {
            closed: true,
            open: false,
            recovering: false,
            path: Path::Unknown,
            peer_node: "Office-PC-1".into(),
            peer_key: Some([9; 32]),
            pairing_code: "123456".into(),
            close_code: -42,
            close_reason: "那台电脑已退出登录，连接已结束".into(),
        };
        let (seen, back) = decode_info(&encode_info(ON_OPEN | ON_CLOSED, &i)).unwrap();
        assert_eq!(seen, ON_OPEN | ON_CLOSED);
        assert_eq!(format!("{back:?}"), format!("{i:?}"));
        let i = Info { closed: false, open: true, recovering: true, path: Path::Relay, ..i };
        let (_, back) = decode_info(&encode_info(ON_OPEN, &i)).unwrap();
        assert_eq!(format!("{back:?}"), format!("{i:?}"));
    }

    fn pair_up(app_key: Key, host_key: Key) -> (io::Result<()>, io::Result<()>) {
        let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = l.local_addr().unwrap().port();
        let host = std::thread::spawn(move || {
            let (mut t, _) = l.accept().unwrap();
            t.set_read_timeout(Some(HANDSHAKE)).unwrap();
            prove_as_host(&mut t, &host_key)
        });
        let mut t = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        t.set_read_timeout(Some(HANDSHAKE)).unwrap();
        let app = prove_as_app(&mut t, &app_key);
        drop(t);
        (app, host.join().unwrap())
    }

    #[test]
    fn only_the_same_key_gets_in() {
        let (a, h) = pair_up([1; 32], [1; 32]);
        assert!(a.is_ok() && h.is_ok());
        // The app finds out first that the other end is not the host, and says nothing more.
        let (a, h) = pair_up([1; 32], [2; 32]);
        assert!(a.is_err() && h.is_err());
    }

    #[test]
    fn a_key_goes_as_hex() {
        let k = [0xab; 32];
        assert_eq!(unhex(&hex(&k)), Some(k));
        assert_eq!(unhex("ab"), None);
    }
}
