//! The FastP2P engine (fastp2p_session.h): encrypted sessions between two devices that know each
//! other by key, over whatever path a gateway helps them find. The library is loaded when it is
//! first needed, from next to the program: a build without it works on the local network as before. In an
//! iOS app it is linked in (build.rs).

use std::ffi::{c_char, c_int, c_uint, c_void, CStr, CString};
use std::io::{self, Read, Write};
#[cfg(not(engine_linked))]
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

pub const EAGAIN: i32 = -6;
pub const ETIMEDOUT: i32 = -7;
pub const ECLOSED: i32 = -9;
pub const EDENIED: i32 = -10;
pub const EUNSUPPORTED: i32 = -11;
pub const EKEY: i32 = -12;
pub const EUNREACH: i32 = -13;

pub const ON_OPEN: u32 = 1;
pub const ON_CLOSED: u32 = 2;
/// The path changed.
pub const ON_PATH: u32 = 4;
pub const ON_READABLE: u32 = 8;
pub const ON_WRITABLE: u32 = 16;
pub const ON_PENDING: u32 = 32;
/// It lost its path, or has one again (`Info::recovering`).
pub const ON_RECOVERY: u32 = 64;

/// The longest datagram.
pub const DATAGRAM_MAX: usize = 1280;
const REQUIRE_KEY_CONNECT: c_uint = 2;
const REQUIRE_KEY_LISTEN: c_uint = 1;
const EVENT_STATE: c_int = 0;
const EVENT_ERROR: c_int = 1;
const STATE_ONLINE: c_int = 2;
const STATE_OPEN: c_int = 2;
const STATE_CLOSED: c_int = 3;
const STATE_RECOVERING: c_int = 4;

pub type Key = [u8; 32];

// ---- the C interface --------------------------------------------------------------

#[repr(C)]
struct CEvent {
    struct_size: usize,
    ty: c_int,
    state: c_int,
    id: u64,
    code: c_int,
    message: *const c_char,
}

type EventFn = extern "C" fn(*mut c_void, *const CEvent, *mut c_void);

#[repr(C)]
struct CConnect {
    struct_size: usize,
    peer_node: *const c_char,
    service: *const c_char,
    expected_key: *const u8,
    flags: c_uint,
    timeout_ms: c_uint,
    recover_ms: c_uint,
    hello: *const c_void,
    hello_size: usize,
}

#[repr(C)]
struct CListen {
    struct_size: usize,
    service: *const c_char,
    backlog: c_uint,
    flags: c_uint,
}

#[repr(C)]
struct CInfo {
    struct_size: usize,
    state: c_int,
    incoming: c_int,
    peer_node: [c_char; 32],
    peer_key: Key,
    key_status: c_int,
    pairing_code: [c_char; 8],
    service: [c_char; SERVICE_MAX],
    close_code: c_int,
    close_reason: [c_char; REASON_MAX],
}

#[repr(C)]
struct CStats {
    struct_size: usize,
    path_epoch: u64,
    path: c_int,
    transport: c_int,
    datagrams_native: c_int,
    datagram_efficient: u32,
    rtt_us: u32,
    rtt_min_us: u32,
    rtt_var_us: u32,
    delivery_rate_bps: u64,
    send_waiting_percent: u32,
    packets_sent: u64,
    packets_lost: u64,
    bytes_sent: u64,
    bytes_received: u64,
}

#[repr(C)]
struct CChannel {
    struct_size: usize,
    id: u8,
    kind: c_int,
    priority: c_int,
    send_queue_bytes: u32,
    recv_queue_bytes: u32,
    max_age_ms: u32,
}

#[repr(C)]
struct CSlice {
    head: *const c_void,
    head_size: usize,
    body: *const c_void,
    body_size: usize,
}

#[repr(C)]
struct CDatagram {
    data: *mut c_void,
    capacity: usize,
    size: usize,
    received_us: u64,
}

#[repr(C)]
struct CChannelStats {
    struct_size: usize,
    send_queued_bytes: u32,
    recv_queued_bytes: u32,
    sent: u64,
    received: u64,
    expired: u64,
    discarded: u64,
    recv_dropped: u64,
    split: u64,
}

const SERVICE_MAX: usize = 32;
const REASON_MAX: usize = 128;

type P = *mut c_void;

macro_rules! api {
    ($($name:ident($($t:ty),*) $(-> $r:ty)?;)*) => {
        #[allow(non_snake_case)]
        struct Api { $($name: unsafe extern "C" fn($($t),*) $(-> $r)?,)* }
        impl Api {
            #[cfg(engine_linked)]
            fn linked() -> Api {
                extern "C" {
                    $(#[link_name = concat!("fastp2p_", stringify!($name))] fn $name($(_: $t),*) $(-> $r)?;)*
                }
                Api { $($name,)* }
            }
            #[cfg(not(engine_linked))]
            fn from(lib: &Library) -> Result<Api, String> {
                Ok(Api { $($name: unsafe {
                    std::mem::transmute::<*mut c_void, unsafe extern "C" fn($($t),*) $(-> $r)?>(lib.symbol(concat!("fastp2p_", stringify!($name)))?)
                },)* })
            }
        }
    };
}

api! {
    client_create_json(*const c_char, *const c_char, *const c_char, EventFn, P, *mut P) -> c_int;
    client_set_embedded(P, c_uint) -> c_int;
    client_set_display(P, *const c_char, *const c_char) -> c_int;
    client_set_enrollment_seed(P, *const u8, usize) -> c_int;
    client_start(P) -> c_int;
    client_run(P) -> c_int;
    client_request_stop(P) -> c_int;
    client_destroy(P);
    client_last_error(P) -> *const c_char;
    identity_generate(*mut u8) -> c_int;
    identity_public(*const u8, *mut u8) -> c_int;
    session_connect(P, *const CConnect, *mut P) -> c_int;
    listen(P, *const CListen, *mut P) -> c_int;
    listener_next(P, c_int, *mut P) -> c_int;
    listener_release(P);
    session_hello(P, P, *mut usize) -> c_int;
    session_accept(P) -> c_int;
    session_wait(P, c_uint, c_int) -> c_int;
    session_get_info(P, *mut CInfo) -> c_int;
    session_get_stats(P, *mut CStats) -> c_int;
    session_close(P, c_int, *const c_char, c_uint) -> c_int;
    session_release(P);
    channel_open(P, *const CChannel) -> c_int;
    channel_finish(P, u8) -> c_int;
    channel_get_stats(P, u8, *mut CChannelStats) -> c_int;
    datagram_send(P, u8, *const CSlice, usize, *mut usize) -> c_int;
    datagram_recv(P, u8, *mut CDatagram, usize, c_int) -> c_int;
    stream_write(P, u8, *const c_void, usize, *mut usize, c_int) -> c_int;
    stream_read(P, u8, *mut c_void, usize, *mut usize, c_int) -> c_int;
    strerror(c_int) -> *const c_char;
}

/// The loaded library. Never unloaded.
#[cfg(not(engine_linked))]
struct Library(*mut c_void);

#[cfg(all(unix, not(engine_linked)))]
impl Library {
    fn open(path: &std::path::Path) -> Result<Library, String> {
        use std::os::unix::ffi::OsStrExt;
        let p = CString::new(path.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
        let h = unsafe { libc::dlopen(p.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if h.is_null() {
            let e = unsafe { libc::dlerror() };
            return Err(if e.is_null() { "dlopen".into() } else { unsafe { CStr::from_ptr(e) }.to_string_lossy().into_owned() });
        }
        Ok(Library(h))
    }

    fn symbol(&self, name: &str) -> Result<*mut c_void, String> {
        let n = CString::new(name).unwrap();
        let p = unsafe { libc::dlsym(self.0, n.as_ptr()) };
        if p.is_null() { Err(format!("no {name}")) } else { Ok(p) }
    }
}

#[cfg(windows)]
impl Library {
    fn open(path: &std::path::Path) -> Result<Library, String> {
        use std::os::windows::ffi::OsStrExt;
        use windows::Win32::System::LibraryLoader::{LoadLibraryExW, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32};
        let p: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        // What it needs comes from its own folder or Windows', never from the current one.
        let flags = LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32;
        let h = unsafe { LoadLibraryExW(windows::core::PCWSTR(p.as_ptr()), None, flags) }.map_err(|e| e.to_string())?;
        Ok(Library(h.0))
    }

    fn symbol(&self, name: &str) -> Result<*mut c_void, String> {
        use windows::Win32::{Foundation::HMODULE, System::LibraryLoader::GetProcAddress};
        let n = CString::new(name).unwrap();
        let p = unsafe { GetProcAddress(HMODULE(self.0), windows::core::PCSTR(n.as_ptr().cast())) };
        p.map(|f| f as *mut c_void).ok_or_else(|| format!("no {name}"))
    }
}

#[cfg(not(engine_linked))]
const LIBRARY: &str = if cfg!(windows) { "fastp2p.dll" } else if cfg!(target_vendor = "apple") { "libfastp2p.dylib" } else { "libfastp2p.so" };

/// Next to the program (in a Mac app also in Frameworks). Debug builds take another file with
/// `FASTREMOTE_ENGINE`; a released one must not run code from wherever the environment says.
#[cfg(not(engine_linked))]
fn places() -> Vec<PathBuf> {
    let mut all = Vec::new();
    if let Some(p) = std::env::var_os("FASTREMOTE_ENGINE").map(PathBuf::from).filter(|p| cfg!(debug_assertions) && p.is_absolute()) {
        all.push(p);
    }
    if let Some(dir) = std::env::current_exe().ok().and_then(|p| p.canonicalize().ok()).and_then(|p| p.parent().map(PathBuf::from)) {
        if cfg!(target_os = "macos") {
            all.push(dir.join("../Frameworks").join(LIBRARY));
        }
        all.push(dir.join(LIBRARY));
    }
    all
}

#[cfg(engine_linked)]
fn api() -> Result<&'static Api, String> {
    static API: OnceLock<Api> = OnceLock::new();
    Ok(API.get_or_init(Api::linked))
}

#[cfg(not(engine_linked))]
fn api() -> Result<&'static Api, String> {
    static API: OnceLock<Result<Api, String>> = OnceLock::new();
    API.get_or_init(|| {
        let Some(path) = places().into_iter().find(|p| p.exists()) else {
            return Err("这个版本的 FastRemote 没有带远程连接组件".into());
        };
        Library::open(&path).and_then(|l| Api::from(&l)).map_err(|e| format!("无法加载远程连接组件：{e}"))
    })
    .as_ref()
    .map_err(Clone::clone)
}

/// Whether remote connections can work in this build; if not, why.
pub fn available() -> Result<(), String> {
    api().map(|_| ())
}

/// `api` for objects that only exist because it was loaded.
fn lib() -> &'static Api {
    api().expect("engine library")
}

pub fn strerror(code: i32) -> String {
    match api() {
        Ok(a) => unsafe { text((a.strerror)(code)) },
        Err(e) => e,
    }
}

unsafe fn text(p: *const c_char) -> String {
    if p.is_null() { String::new() } else { CStr::from_ptr(p).to_string_lossy().into_owned() }
}

fn field(s: &[c_char]) -> String {
    let b: Vec<u8> = s.iter().map(|c| *c as u8).take_while(|c| *c != 0).collect();
    String::from_utf8_lossy(&b).into_owned()
}

fn check(rc: c_int) -> Result<(), i32> {
    if rc < 0 { Err(rc) } else { Ok(()) }
}

fn ms(t: Option<Duration>) -> c_int {
    t.map_or(-1, |t| (t.as_micros().div_ceil(1000)).min(c_int::MAX as u128) as c_int)
}

/// A new device key (its 32-byte seed), from the system's random source.
pub fn new_seed() -> Result<Key, String> {
    let a = api()?;
    let mut seed = [0u8; 32];
    check(unsafe { (a.identity_generate)(seed.as_mut_ptr()) }).map_err(strerror)?;
    Ok(seed)
}

pub fn public_key(seed: &Key) -> Result<Key, String> {
    let a = api()?;
    let mut key = [0u8; 32];
    check(unsafe { (a.identity_public)(seed.as_ptr(), key.as_mut_ptr()) }).map_err(strerror)?;
    Ok(key)
}

// ---- the engine -------------------------------------------------------------------

/// What an engine starts with. The configuration holds the gateway login: never logged.
pub struct Setup {
    pub config: String,
    pub seed: Key,
    pub device_name: String,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default, Clone)]
struct State {
    online: bool,
    /// The last error it reported.
    error: Option<String>,
    /// The engine thread has ended.
    ended: bool,
}

/// One login at the gateway. It runs on a thread of its own until dropped.
pub struct Engine {
    client: Arc<RwLock<Option<Client>>>,
    shared: Arc<Shared>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

#[derive(Clone, Copy)]
struct Client(P);
// The calls made through it from other threads are those the header allows from any thread.
unsafe impl Send for Client {}
unsafe impl Sync for Client {}

extern "C" fn on_event(_: *mut c_void, e: *const CEvent, user: *mut c_void) {
    let (e, shared) = unsafe { (&*e, &*(user as *const Shared)) };
    let mut s = shared.state.lock().unwrap();
    match e.ty {
        EVENT_STATE => {
            let online = e.state == STATE_ONLINE;
            if online != s.online {
                s.online = online;
                crate::crumb(if online { "engine: online" } else { "engine: offline" });
            }
            if online {
                s.error = None;
            }
        }
        EVENT_ERROR => {
            let why = unsafe { text(e.message) };
            if s.error.as_deref() != Some(&why) {
                crate::crumb(&format!("engine: {why}"));
            }
            s.error = Some(why);
        }
        _ => return,
    }
    shared.changed.notify_all();
}

impl Engine {
    /// Starts it: `online` tells when it is logged in.
    pub fn start(setup: Setup) -> Result<Arc<Engine>, String> {
        let a = api()?;
        let c = |s: &str| CString::new(s).map_err(|_| "登录配置里有无效字符".to_string());
        let (config, device) = (c(&setup.config)?, c(&setup.device_name)?);
        let seed = setup.seed;
        let shared = Arc::new(Shared::default());
        let slot: Arc<RwLock<Option<Client>>> = Arc::default();
        let (tx, rx) = std::sync::mpsc::channel();
        let (own, own_slot) = (shared.clone(), slot.clone());
        // The thread that creates it is the one that runs and destroys it.
        let thread = std::thread::Builder::new()
            .name("engine".into())
            .spawn(move || {
                let mut client = null_mut();
                let user = Arc::as_ptr(&own) as *mut c_void;
                let app = c"FastRemote";
                let mut start = || unsafe {
                    check((a.client_create_json)(config.as_ptr(), null(), null(), on_event, user, &mut client)).map_err(strerror)?;
                    // For the gateway's page only: a name it can't show is no reason to fail.
                    let _ = (a.client_set_display)(client, app.as_ptr(), device.as_ptr());
                    let started = check((a.client_set_embedded)(client, 0))
                        .and_then(|()| check((a.client_set_enrollment_seed)(client, seed.as_ptr(), 32)))
                        .and_then(|()| check((a.client_start)(client)));
                    started.map_err(|rc| {
                        let why = text((a.client_last_error)(client));
                        (a.client_destroy)(client);
                        if why.is_empty() { strerror(rc) } else { why }
                    })
                };
                let started = start();
                let failed = started.is_err();
                if !failed {
                    *own_slot.write().unwrap() = Some(Client(client));
                }
                let _ = tx.send(started);
                if failed {
                    return;
                }
                let rc = unsafe { (a.client_run)(client) };
                // Nobody calls it any more once this is written.
                *own_slot.write().unwrap() = None;
                crate::crumb(&format!("engine: ended ({rc})"));
                unsafe { (a.client_destroy)(client) };
                let mut s = own.state.lock().unwrap();
                (s.online, s.ended) = (false, true);
                own.changed.notify_all();
            })
            .map_err(|e| e.to_string())?;
        rx.recv().unwrap_or_else(|_| Err("engine thread".into()))?;
        Ok(Arc::new(Engine { client: slot, shared, thread: Mutex::new(Some(thread)) }))
    }

    /// Waits until it is logged in.
    pub fn online(&self, timeout: Duration) -> Result<(), String> {
        let end = Instant::now() + timeout;
        let mut s = self.shared.state.lock().unwrap();
        while !s.online {
            let left = end.saturating_duration_since(Instant::now());
            if s.ended || left.is_zero() {
                return Err(match &s.error {
                    Some(e) => format!("没能登录 FastPeer 网关：{e}"),
                    None => "没能登录 FastPeer 网关：网关没有回应，请检查网络和登录配置".into(),
                });
            }
            s = self.shared.changed.wait_timeout(s, left).unwrap().0;
        }
        Ok(())
    }

    /// Logged in now; what last went wrong; whether it has ended for good.
    pub fn status(&self) -> (bool, Option<String>, bool) {
        let s = self.shared.state.lock().unwrap().clone();
        (s.online, s.error, s.ended)
    }

    /// Asks `peer` for a session that needs both devices' keys (`expected`: the one it must have).
    pub fn connect(&self, peer: &str, service: &str, expected: Option<&Key>, hello: &[u8]) -> Result<Session, i32> {
        let (Ok(peer), Ok(service)) = (CString::new(peer), CString::new(service)) else { return Err(-1) };
        let o = CConnect {
            struct_size: size_of::<CConnect>(),
            peer_node: peer.as_ptr(),
            service: service.as_ptr(),
            expected_key: expected.map_or(null(), |k| k.as_ptr()),
            flags: REQUIRE_KEY_CONNECT,
            timeout_ms: 0,
            // The usual 15 s: less than the host waits for a viewer that says nothing.
            recover_ms: 0,
            hello: hello.as_ptr().cast(),
            hello_size: hello.len(),
        };
        let mut s = null_mut();
        self.with(|c| unsafe { (lib().session_connect)(c, &o, &mut s) })?;
        Ok(Session(Arc::new(Inner::Here(Raw(s)))))
    }

    /// Takes sessions from devices that prove their key.
    pub fn listen(&self, service: &str) -> Result<Listener, i32> {
        let Ok(service) = CString::new(service) else { return Err(-1) };
        let o = CListen { struct_size: size_of::<CListen>(), service: service.as_ptr(), backlog: 0, flags: REQUIRE_KEY_LISTEN };
        let mut l = null_mut();
        self.with(|c| unsafe { (lib().listen)(c, &o, &mut l) })?;
        Ok(Listener(l))
    }

    fn with(&self, f: impl FnOnce(P) -> c_int) -> Result<(), i32> {
        let c = self.client.read().unwrap();
        match *c {
            Some(c) => check(f(c.0)),
            None => Err(ECLOSED),
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.with(|c| unsafe { (lib().client_request_stop)(c) });
        if let Some(t) = self.thread.lock().unwrap().take() {
            let _ = t.join();
        }
    }
}

pub struct Listener(P);
unsafe impl Send for Listener {}
unsafe impl Sync for Listener {}

impl Listener {
    /// The next session, waiting for its accept or close. None: nothing came in time.
    pub fn next(&self, timeout: Duration) -> Result<Option<Session>, i32> {
        let mut s = null_mut();
        match unsafe { (lib().listener_next)(self.0, ms(Some(timeout)), &mut s) } {
            0 => Ok(Some(Session(Arc::new(Inner::Here(Raw(s)))))),
            ETIMEDOUT | EAGAIN => Ok(None),
            e => Err(e),
        }
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        unsafe { (lib().listener_release)(self.0) }
    }
}

// ---- sessions ---------------------------------------------------------------------

struct Raw(P);
unsafe impl Send for Raw {}
unsafe impl Sync for Raw {}

impl Drop for Raw {
    fn drop(&mut self) {
        unsafe { (lib().session_release)(self.0) }
    }
}

/// Of this process's engine, or of another's (proxy: the Windows system host's, for the app).
enum Inner {
    Here(Raw),
    Proxied(crate::proxy::Remote),
}

/// A session with another device. It ends with `close`, or when the last clone goes.
#[derive(Clone)]
pub struct Session(Arc<Inner>);

#[derive(Clone, Debug, Default)]
pub struct Info {
    pub closed: bool,
    /// Also while it is recovering.
    pub open: bool,
    /// Its path is gone and the engine looks for another: streams wait, datagrams are turned away
    /// (`EAGAIN`). It goes on as it was, or closes with `EUNREACH`.
    pub recovering: bool,
    /// How it gets there, once it is open.
    pub path: Path,
    pub peer_node: String,
    /// Proven by the peer.
    pub peer_key: Option<Key>,
    /// Six digits, the same at both ends unless someone sits between them.
    pub pairing_code: String,
    pub close_code: i32,
    pub close_reason: String,
}

/// How a session's packets get to the other device.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Path {
    #[default]
    Unknown = 0,
    Lan = 1,
    Direct = 2,
    /// Between the two devices, but over TCP: what is lost holds up what comes after it.
    DirectTcp = 3,
    /// Through a relay site, which can't read it.
    Relay = 4,
}

impl Path {
    pub fn from_code(c: u8) -> Path {
        match c {
            1 => Path::Lan,
            2 => Path::Direct,
            3 => Path::DirectTcp,
            4 => Path::Relay,
            _ => Path::Unknown,
        }
    }

    fn of(s: &CStats) -> Path {
        match s.path {
            1 => Path::Lan,
            2 if s.datagrams_native == 0 => Path::DirectTcp,
            2 => Path::Direct,
            // (3 was another device: engines don't relay for each other any more.)
            3 | 4 => Path::Relay,
            _ => Path::Unknown,
        }
    }

    /// For the person at the viewer; empty: nothing to say.
    pub fn label(self) -> &'static str {
        match self {
            Path::Unknown => "",
            Path::Lan => "局域网",
            Path::Direct => "直连",
            Path::DirectTcp => "直连（TCP）",
            Path::Relay => "中继",
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Stats {
    /// Counts the changes of path.
    pub path_epoch: u64,
    pub path: Path,
    /// Datagrams go over TCP there: none gets lost, one that is late holds up those after it.
    pub lossless: bool,
    /// The longest datagram that goes out in one piece.
    pub datagram_efficient: u32,
    pub rtt_us: u32,
    /// The shortest on this path.
    pub rtt_min_us: u32,
    pub delivery_rate_bps: u64,
    /// How much of the last second data waited for the path.
    pub send_waiting_percent: u32,
    pub packets_sent: u64,
    pub packets_lost: u64,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ChannelStats {
    pub send_queued: u32,
    pub recv_queued: u32,
    pub sent: u64,
    pub received: u64,
    pub expired: u64,
    pub recv_dropped: u64,
    pub split: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Priority {
    Realtime = 0,
    Media = 1,
    Bulk = 2,
}

/// Room for the datagrams one `Session::recv` brings.
pub struct Batch {
    data: Vec<[u8; DATAGRAM_MAX]>,
    len: Vec<usize>,
    n: usize,
}

impl Batch {
    pub fn new(count: usize) -> Batch {
        Batch { data: vec![[0; DATAGRAM_MAX]; count], len: vec![0; count], n: 0 }
    }

    pub fn iter(&self) -> impl Iterator<Item = &[u8]> {
        self.data.iter().zip(&self.len).take(self.n).map(|(d, n)| &d[..*n])
    }

    pub(crate) fn capacity(&self) -> usize {
        self.data.len()
    }

    pub(crate) fn put(&mut self, i: usize, d: &[u8]) {
        let n = d.len().min(DATAGRAM_MAX);
        self.data[i][..n].copy_from_slice(&d[..n]);
        self.len[i] = n;
    }

    pub(crate) fn set_count(&mut self, n: usize) {
        self.n = n;
    }
}

fn c_stats(session: P) -> CStats {
    let mut s: CStats = unsafe { std::mem::zeroed() };
    s.struct_size = size_of::<CStats>();
    unsafe { (lib().session_get_stats)(session, &mut s) };
    s
}

impl Session {
    pub(crate) fn proxied(r: crate::proxy::Remote) -> Session {
        Session(Arc::new(Inner::Proxied(r)))
    }

    /// This process's engine's, else None (`proxied`).
    fn raw(&self) -> Result<P, &crate::proxy::Remote> {
        match &*self.0 {
            Inner::Here(r) => Ok(r.0),
            Inner::Proxied(p) => Err(p),
        }
    }

    pub fn info(&self) -> Info {
        let s = match self.raw() {
            Ok(s) => s,
            Err(p) => return p.info(),
        };
        let mut i: CInfo = unsafe { std::mem::zeroed() };
        i.struct_size = size_of::<CInfo>();
        unsafe { (lib().session_get_info)(s, &mut i) };
        let open = matches!(i.state, STATE_OPEN | STATE_RECOVERING);
        Info {
            closed: i.state == STATE_CLOSED,
            open,
            recovering: i.state == STATE_RECOVERING,
            path: if open { Path::of(&c_stats(s)) } else { Path::Unknown },
            peer_node: field(&i.peer_node),
            peer_key: (i.key_status != 0).then_some(i.peer_key),
            pairing_code: field(&i.pairing_code),
            close_code: i.close_code,
            close_reason: field(&i.close_reason),
        }
    }

    /// Through a proxy: none (`Info::path` is there).
    pub fn stats(&self) -> Stats {
        let Ok(raw) = self.raw() else { return Stats::default() };
        let s = c_stats(raw);
        Stats {
            path_epoch: s.path_epoch,
            path: Path::of(&s),
            lossless: s.path != 0 && s.datagrams_native == 0,
            datagram_efficient: s.datagram_efficient,
            rtt_us: s.rtt_us,
            rtt_min_us: s.rtt_min_us,
            delivery_rate_bps: s.delivery_rate_bps,
            send_waiting_percent: s.send_waiting_percent,
            packets_sent: s.packets_sent,
            packets_lost: s.packets_lost,
        }
    }

    pub fn channel_stats(&self, id: u8) -> ChannelStats {
        let Ok(raw) = self.raw() else { return ChannelStats::default() };
        let mut s: CChannelStats = unsafe { std::mem::zeroed() };
        s.struct_size = size_of::<CChannelStats>();
        unsafe { (lib().channel_get_stats)(raw, id, &mut s) };
        ChannelStats {
            send_queued: s.send_queued_bytes,
            recv_queued: s.recv_queued_bytes,
            sent: s.sent,
            received: s.received,
            expired: s.expired,
            recv_dropped: s.recv_dropped,
            split: s.split,
        }
    }

    /// Waits for one of `events` (ON_*; ON_CLOSED always counts). 0: nothing came in time.
    pub fn wait(&self, events: u32, timeout: Duration) -> u32 {
        match self.raw() {
            Ok(s) => unsafe { (lib().session_wait)(s, events | ON_CLOSED, ms(Some(timeout))) }.max(0) as u32,
            Err(p) => p.wait(events | ON_CLOSED, ms(Some(timeout))),
        }
    }

    /// What the caller sent along.
    pub fn hello(&self) -> Vec<u8> {
        let Ok(s) = self.raw() else { return Vec::new() };
        let mut b = vec![0u8; 1024];
        let mut n = b.len();
        if unsafe { (lib().session_hello)(s, b.as_mut_ptr().cast(), &mut n) } != 0 {
            return Vec::new();
        }
        b.truncate(n);
        b
    }

    pub fn accept(&self) -> Result<(), i32> {
        // Only calls go through a proxy.
        let s = self.raw().map_err(|_| -1)?;
        check(unsafe { (lib().session_accept)(s) })
    }

    /// Ends it. What was written to its streams has `linger` to arrive.
    pub fn close(&self, code: i32, reason: &str, linger: Duration) {
        let s = match self.raw() {
            Ok(s) => s,
            Err(p) => return p.close(code, reason, linger),
        };
        let reason = CString::new(reason).unwrap_or_default();
        unsafe { (lib().session_close)(s, code, reason.as_ptr(), linger.as_millis() as c_uint) };
    }

    fn open(&self, id: u8, kind: c_int, priority: Priority, send: u32, recv: u32) -> Result<(), i32> {
        let s = match self.raw() {
            Ok(s) => s,
            Err(p) => return p.open(id, kind as u8, priority, send, recv),
        };
        let o = CChannel {
            struct_size: size_of::<CChannel>(),
            id,
            kind,
            priority: priority as c_int,
            send_queue_bytes: send,
            recv_queue_bytes: recv,
            max_age_ms: 0,
        };
        check(unsafe { (lib().channel_open)(s, &o) })
    }

    /// Opens a channel of datagrams with room for `send` and `recv` bytes (0: the usual).
    pub fn open_datagrams(&self, id: u8, priority: Priority, send: u32, recv: u32) -> Result<(), i32> {
        self.open(id, 2, priority, send, recv)
    }

    /// Opens a channel that is a byte stream. `whole`: closing the stream ends the session.
    pub fn open_stream(&self, id: u8, priority: Priority, send: u32, whole: bool) -> Result<Stream, i32> {
        // (A proxy is told `whole` in place of the receive queue, which streams don't have.)
        self.open(id, 1, priority, send, if self.raw().is_err() { whole as u32 } else { 0 })?;
        Ok(Stream { session: self.clone(), id, whole, shared: Arc::default() })
    }

    /// Queues a datagram: `EAGAIN` when the queue is full, or the session is recovering.
    pub fn send(&self, id: u8, head: &[u8], body: &[u8]) -> Result<(), i32> {
        let raw = match self.raw() {
            Ok(s) => s,
            Err(p) => return p.send_datagram(id, head, body),
        };
        let s = CSlice { head: head.as_ptr().cast(), head_size: head.len(), body: body.as_ptr().cast(), body_size: body.len() };
        check(unsafe { (lib().datagram_send)(raw, id, &s, 1, null_mut()) })
    }

    /// Fills `b` with the datagrams that are there, waiting up to `timeout` for the first one.
    /// How many; Err: the session has ended.
    pub fn recv(&self, id: u8, b: &mut Batch, timeout: Duration) -> Result<usize, i32> {
        let s = match self.raw() {
            Ok(s) => s,
            Err(p) => return p.recv(id, b, timeout),
        };
        const MOST: usize = 64;
        let count = b.data.len().min(MOST);
        let mut d: [CDatagram; MOST] = std::array::from_fn(|_| CDatagram { data: null_mut(), capacity: 0, size: 0, received_us: 0 });
        for (d, room) in d.iter_mut().zip(&mut b.data) {
            (d.data, d.capacity) = (room.as_mut_ptr().cast(), DATAGRAM_MAX);
        }
        b.n = 0;
        match unsafe { (lib().datagram_recv)(s, id, d.as_mut_ptr(), count, ms(Some(timeout))) } {
            ETIMEDOUT | EAGAIN => Ok(0),
            e if e < 0 => Err(e),
            n => {
                b.n = n as usize;
                for (len, d) in b.len.iter_mut().zip(&d[..b.n]) {
                    *len = d.size;
                }
                Ok(b.n)
            }
        }
    }

    pub fn same(&self, other: &Session) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// A byte-stream channel, used like a TCP connection.
#[derive(Clone)]
pub struct Stream {
    pub session: Session,
    id: u8,
    whole: bool,
    shared: Arc<StreamShared>,
}

/// Shared by the clones, as the options of a socket are.
#[derive(Default)]
struct StreamShared {
    /// Milliseconds, 0 = none.
    read_timeout: AtomicU32,
    write_timeout: AtomicU32,
    closed: AtomicBool,
}

/// The library can't be woken for one end of a single stream: how often a call that waits looks
/// whether the stream was closed here.
const LOOK: Duration = Duration::from_millis(100);

impl Stream {
    pub fn set_read_timeout(&self, t: Option<Duration>) {
        self.shared.read_timeout.store(ms(t).max(0) as u32, Relaxed);
    }

    pub fn set_write_timeout(&self, t: Option<Duration>) {
        self.shared.write_timeout.store(ms(t).max(0) as u32, Relaxed);
    }

    /// Sends no more: the other end reads what was written, then the end.
    pub fn finish(&self) {
        match self.session.raw() {
            Ok(s) => {
                unsafe { (lib().channel_finish)(s, self.id) };
            }
            Err(p) => p.finish(self.id),
        }
    }

    pub fn shutdown(&self) {
        self.shared.closed.store(true, Relaxed);
        if self.whole {
            self.session.close(0, "", Duration::from_millis(500));
        } else {
            self.finish();
        }
    }

    /// Runs `call(timeout)` until it is done, the stream is closed here (None) or `limit` is up.
    fn patiently(&self, limit: &AtomicU32, mut call: impl FnMut(c_int) -> c_int) -> Option<c_int> {
        let limit = Some(limit.load(Relaxed)).filter(|t| *t != 0).map(|t| Instant::now() + Duration::from_millis(t as u64));
        loop {
            if self.shared.closed.load(Relaxed) {
                return None;
            }
            let left = limit.map(|e| e.saturating_duration_since(Instant::now()));
            match call(ms(Some(left.unwrap_or(LOOK).min(LOOK)))) {
                ETIMEDOUT | EAGAIN if left.is_none_or(|l| !l.is_zero()) => {}
                rc => return Some(rc),
            }
        }
    }

    fn error(&self, rc: c_int) -> io::Error {
        let kind = match rc {
            ETIMEDOUT | EAGAIN => io::ErrorKind::TimedOut,
            ECLOSED => io::ErrorKind::ConnectionAborted,
            _ => io::ErrorKind::Other,
        };
        io::Error::new(kind, strerror(rc))
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let mut n = 0usize;
        let rc = self.patiently(&self.shared.read_timeout, |t| match self.session.raw() {
            Ok(s) => unsafe { (lib().stream_read)(s, self.id, buf.as_mut_ptr().cast(), buf.len(), &mut n, t) },
            Err(p) => p.stream_read(self.id, buf, t, &mut n),
        });
        match rc {
            None => Ok(0),
            Some(0) => Ok(n),
            // The end as the peer meant it, or the path went away.
            Some(ECLOSED) => match self.session.info() {
                i if i.closed && i.close_code < 0 && i.close_code != ECLOSED => {
                    Err(io::Error::new(io::ErrorKind::NetworkUnreachable, i.close_reason))
                }
                // Ended with words for the person here (signed out, say).
                i if i.closed && i.close_code == crate::remote::CLOSE_OFF && !i.close_reason.is_empty() => {
                    Err(io::Error::other(i.close_reason))
                }
                _ => Ok(0),
            },
            Some(rc) => Err(self.error(rc)),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let mut n = 0usize;
        let rc = self.patiently(&self.shared.write_timeout, |t| {
            let rc = match self.session.raw() {
                Ok(s) => unsafe { (lib().stream_write)(s, self.id, buf.as_ptr().cast(), buf.len(), &mut n, t) },
                Err(p) => p.stream_write(self.id, buf, t, &mut n),
            };
            // Some of it went: that much is done.
            if n > 0 { 0 } else { rc }
        });
        match rc {
            None => Err(io::ErrorKind::BrokenPipe.into()),
            Some(0) => Ok(n),
            Some(rc) => Err(self.error(rc)),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The layouts the header's compiler gives (64-bit): a field added there must be added here.
    #[test]
    #[cfg(target_pointer_width = "64")]
    fn the_structs_are_laid_out_as_in_the_header() {
        assert_eq!(size_of::<CConnect>(), 64);
        assert_eq!(size_of::<CListen>(), 24);
        assert_eq!(size_of::<CInfo>(), 256);
        assert_eq!(size_of::<CStats>(), 96);
        assert_eq!(size_of::<CChannel>(), 32);
        assert_eq!(size_of::<CChannelStats>(), 64);
        assert_eq!(size_of::<CDatagram>(), 32);
    }

    #[test]
    fn timeouts_round_up() {
        assert_eq!(ms(None), -1);
        assert_eq!(ms(Some(Duration::ZERO)), 0);
        assert_eq!(ms(Some(Duration::from_micros(300))), 1);
        assert_eq!(ms(Some(Duration::from_millis(2))), 2);
    }
}
