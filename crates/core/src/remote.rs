//! Remote connections: this computer's login at a FastPeer gateway, its device key, and the
//! devices it is paired with. A device is known by its key, never by the name the gateway gives:
//! the first time, the people at both ends compare a six-digit code (`pair`), and from then on a
//! session only opens with that key.
//!
//! The address of a computer reached this way is `fastpeer:NODE`, wherever an IP address could be.

use crate::engine::{self, Engine, Key, Priority, Session, ON_OPEN, ON_PENDING};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

pub use crate::config::{node_of, SCHEME};
pub const SERVICE: &str = "fastremote.desktop";

/// The channels of a session (both ends open them).
pub const CH_CONTROL: u8 = 1;
/// Video, and the heartbeat that says a frame is out: in one channel, so that they stay in order.
pub const CH_VIDEO: u8 = 2;
pub const CH_SOUND: u8 = 3;
/// Mouse, NACKs, pings: the packets that must not wait behind the picture.
pub const CH_INPUT: u8 = 4;
/// File connections, one channel each, from here up.
pub const CH_FILES: u8 = 5;

/// What the host keeps of video that the path doesn't take yet: little, so that it notices.
const VIDEO_QUEUE: u32 = 256 << 10;
const FILE_QUEUE: u32 = 256 << 10;

/// Why the host ended a session before it began (its close code).
pub const CLOSE_UNPAIRED: i32 = 1;
pub const CLOSE_REFUSED: i32 = 2;
pub const CLOSE_BUSY: i32 = 3;
/// With the reason to show.
pub const CLOSE_OFF: i32 = 4;
/// The viewer's person typed another code.
pub const CLOSE_CODE: i32 = 5;

const HELLO_VERSION: u8 = 1;
const LOGIN_WAIT: Duration = Duration::from_secs(20);
/// The engine turns a request down that nobody answered for a minute.
const ANSWER_WAIT: Duration = Duration::from_secs(65);
/// How long the host, once it has allowed a device, waits for the code to be typed there.
const CODE_WAIT: Duration = Duration::from_secs(120);

/// 8 to 31 letters, digits, `-` and `_`: what a gateway takes as a name.
pub fn check_node(name: &str) -> Result<&str, &'static str> {
    let n = name.trim();
    if !(8..=31).contains(&n.len()) {
        return Err("设备名要 8 到 31 个字符");
    }
    if !n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return Err("设备名只能用英文字母、数字、- 和 _");
    }
    Ok(n)
}

// ---- what is kept -----------------------------------------------------------------

/// A device this one is paired with.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Paired {
    /// Its public key, in hex.
    pub key: String,
    pub node: String,
    pub name: String,
    pub added: u64,
}

/// remote.json.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Book {
    /// This computer's name at the gateway.
    pub node: String,
    /// Paired devices may control this computer over FastPeer (while 允许被控 is on).
    pub allow: bool,
    /// Computers that can be controlled from here.
    pub hosts: Vec<Paired>,
    /// Devices that may control this one.
    pub viewers: Vec<Paired>,
}

impl Book {
    pub fn host(&self, node: &str) -> Option<&Paired> {
        self.hosts.iter().find(|p| p.node == node)
    }

    pub fn viewer(&self, key: &Key) -> Option<&Paired> {
        let k = hex(key);
        self.viewers.iter().find(|p| p.key == k)
    }
}

/// What the app in `from` keeps for this user, taken over by a host that runs for the whole
/// computer (the Windows system host, which has a folder, a key and paired devices of its own):
/// the login, the name, and whether remote connections are allowed.
pub fn follow(from: &Path) -> Result<(), String> {
    type Times = [Option<std::time::SystemTime>; 2];
    static SEEN: Mutex<Option<Times>> = Mutex::new(None);
    let at = |f: &str| std::fs::metadata(from.join(f)).and_then(|m| m.modified()).ok();
    let now = [at("remote-login.json"), at("remote.json")];
    let mut seen = SEEN.lock().unwrap();
    if *seen == Some(now) {
        return Ok(());
    }
    *seen = Some(now);
    match now[0] {
        Some(_) => take_login(&from.join("remote-login.json"), &dir()?, true)?,
        None if gateway().is_some() => remove_login()?,
        None => {}
    }
    let theirs: Book = std::fs::read(from.join("remote.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let mine = book();
    if mine.allow != theirs.allow || (check_node(&theirs.node).is_ok() && theirs.node != mine.node) {
        update_book(|b| (b.allow, b.node) = (theirs.allow, theirs.node))?;
    }
    Ok(())
}

/// Replaces what was known of this device.
fn put(list: &mut Vec<Paired>, p: Paired) {
    list.retain(|o| o.key != p.key && o.node != p.node);
    list.push(p);
}

static DIR: OnceLock<PathBuf> = OnceLock::new();
static VIEWER_ONLY: AtomicBool = AtomicBool::new(false);
static DEVICE_NAME: OnceLock<String> = OnceLock::new();
static BOOK_LOCK: Mutex<()> = Mutex::new(());

/// Another folder than the app's for the login, key and paired devices (the Windows system host's).
pub fn set_dir(dir: PathBuf) {
    let _ = DIR.set(dir);
}

/// The name this computer shows to people at the other end.
pub fn set_device_name(name: &str) {
    let _ = DEVICE_NAME.set(name.to_string());
}

/// Another process of this computer is the host (the Windows system service): this one logs in
/// under a name of its own, since a gateway takes each name once.
pub fn set_viewer_only(on: bool) {
    VIEWER_ONLY.store(on, Relaxed);
}

fn dir() -> Result<PathBuf, String> {
    DIR.get().cloned().or_else(crate::config::data_dir).ok_or_else(|| "找不到 FastRemote 的数据文件夹".into())
}

pub fn book() -> Book {
    let _g = BOOK_LOCK.lock().unwrap();
    read_book()
}

fn read_book() -> Book {
    let mut b: Book = dir()
        .ok()
        .and_then(|d| std::fs::read(d.join("remote.json")).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    if check_node(&b.node).is_err() {
        b.node = default_node(DEVICE_NAME.get().map_or("", String::as_str), crate::device::id());
    }
    b
}

pub fn update_book(f: impl FnOnce(&mut Book)) -> Result<(), String> {
    let _g = BOOK_LOCK.lock().unwrap();
    let mut b = read_book();
    f(&mut b);
    let bytes = serde_json::to_vec_pretty(&b).map_err(|e| e.to_string())?;
    write_private(&dir()?.join("remote.json"), &bytes)
}

/// From the computer's name, with a few digits of its id: names must differ within a network, and
/// from the one FastPeer itself uses here.
fn default_node(name: &str, id: &str) -> String {
    let mut n = String::new();
    for c in name.chars() {
        let c = if c.is_ascii_alphanumeric() { c } else { '-' };
        if c != '-' || !(n.is_empty() || n.ends_with('-')) {
            n.push(c);
        }
    }
    n.truncate(20);
    let n = n.trim_matches('-');
    format!("{}-{}", if n.is_empty() { "FastRemote" } else { n }, &id[..6])
}

/// Written whole or not at all, for this user only.
fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    let fail = |e: std::io::Error| format!("无法写入 {}：{e}", path.display());
    let dir = path.parent().unwrap();
    std::fs::create_dir_all(dir).map_err(fail)?;
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    let written = o.open(&tmp).and_then(|mut f| f.write_all(bytes).and_then(|()| f.sync_all())).and_then(|()| std::fs::rename(&tmp, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written.map_err(fail)
}

/// The gateway login from a FastPeer configuration (its client.json), kept in the data folder.
/// Only the part about the gateway: forwards and networks stay FastPeer's.
pub fn import_login(from: &Path) -> Result<(), String> {
    take_login(from, &dir()?, false)
}

/// `beside`: the CA certificate has to lie next to the file. The system host reads what a user
/// wrote, and mustn't open whatever (or whoever's network share) that names with its own rights.
fn take_login(from: &Path, dir: &Path, beside: bool) -> Result<(), String> {
    let bytes = std::fs::read(from).map_err(|e| format!("无法读取登录配置：{e}"))?;
    let v: Value = serde_json::from_slice(&bytes).map_err(|_| "这不是 FastPeer 的登录配置（client.json）".to_string())?;
    let mut net = v["network"].as_object().cloned().unwrap_or_default();
    let has = |k: &str| net.get(k).is_some_and(|x| x.as_str().map_or(x.is_number(), |s| !s.is_empty()));
    if !has("ServerHost") || !has("Token") {
        return Err("这个文件里没有网关地址和登录凭据，请选择 FastPeer 的登录配置（client.json）".into());
    }
    for k in ["Node", "AutoNode"] {
        net.remove(k);
    }
    let mut login = json!({ "network": net });
    if let Some(ca) = v["CACertFile"].as_str().filter(|s| !s.is_empty()) {
        if beside && ca != "remote-ca.pem" {
            return Err("登录配置里的 CA 证书不在它旁边，请重新导入登录配置".into());
        }
        let pem = std::fs::read(from.parent().unwrap_or(Path::new("")).join(ca)).map_err(|e| format!("无法读取登录配置里的 CA 证书：{e}"))?;
        if !pem.windows(27).any(|w| w == b"-----BEGIN CERTIFICATE-----") {
            return Err("登录配置里的 CA 证书不是 PEM 证书".into());
        }
        write_private(&dir.join("remote-ca.pem"), &pem)?;
        login["CACertFile"] = "remote-ca.pem".into();
    }
    write_private(&dir.join("remote-login.json"), login.to_string().as_bytes())
}

pub fn remove_login() -> Result<(), String> {
    stop();
    match std::fs::remove_file(dir()?.join("remote-login.json")) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
        _ => Ok(()),
    }
}

fn login() -> Option<Value> {
    serde_json::from_slice(&std::fs::read(dir().ok()?.join("remote-login.json")).ok()?).ok()
}

/// The gateway's address, if there is a login.
pub fn gateway() -> Option<String> {
    login()?["network"]["ServerHost"].as_str().map(String::from)
}

/// This computer's key: made the first time.
fn seed() -> Result<Key, String> {
    static LOCK: Mutex<()> = Mutex::new(());
    let _g = LOCK.lock().unwrap();
    let path = dir()?.join("remote-key");
    match std::fs::read(&path) {
        Ok(b) => unprotect(&b)
            .and_then(|b| Key::try_from(b).ok())
            // Not replaced: every paired device would take this one for another.
            .ok_or_else(|| format!("本机的设备密钥读不出来（{}）。删除它会生成新的，之后要重新配对", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let k = engine::new_seed()?;
            write_private(&path, &protect(&k).ok_or("无法保护本机的设备密钥")?)?;
            Ok(k)
        }
        Err(e) => Err(format!("本机的设备密钥读不出来：{e}")),
    }
}

/// Windows: encrypted for this user (DPAPI). Elsewhere the file's mode keeps others out.
#[cfg(not(windows))]
fn protect(b: &[u8]) -> Option<Vec<u8>> {
    Some(b.to_vec())
}
#[cfg(not(windows))]
fn unprotect(b: &[u8]) -> Option<Vec<u8>> {
    Some(b.to_vec())
}

#[cfg(windows)]
fn dpapi(b: &[u8], seal: bool) -> Option<Vec<u8>> {
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::Security::Cryptography::{CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB};
    let input = CRYPT_INTEGER_BLOB { cbData: b.len() as u32, pbData: b.as_ptr() as *mut u8 };
    let mut out = CRYPT_INTEGER_BLOB::default();
    unsafe {
        if seal {
            CryptProtectData(&input, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out).ok()?;
        } else {
            CryptUnprotectData(&input, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out).ok()?;
        }
        let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        let _ = LocalFree(HLOCAL(out.pbData.cast()));
        Some(v)
    }
}
#[cfg(windows)]
fn protect(b: &[u8]) -> Option<Vec<u8>> {
    dpapi(b, true)
}
#[cfg(windows)]
fn unprotect(b: &[u8]) -> Option<Vec<u8>> {
    dpapi(b, false)
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Option<Key> {
    let mut k = [0u8; 32];
    if s.len() != 64 || !s.is_ascii() {
        return None;
    }
    for (i, b) in k.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(k)
}

// ---- the login --------------------------------------------------------------------

/// This process's engine, and what it was started with.
static ENGINE: Mutex<Option<(String, Arc<Engine>)>> = Mutex::new(None);

/// The name this process logs in with.
pub fn own_node() -> String {
    let mut n = book().node;
    if VIEWER_ONLY.load(Relaxed) {
        n.truncate(29);
        n.push_str("-v");
    }
    n
}

/// This process's engine: started now if it isn't running, or runs with another login.
pub fn engine() -> Result<Arc<Engine>, String> {
    engine::available()?;
    let Some(mut config) = login() else {
        return Err("还没有登录 FastPeer 网关：先在「设置」的「远程连接」里选择登录配置".into());
    };
    let node = own_node();
    config["network"]["Node"] = node.as_str().into();
    config["network"]["AutoNode"] = false.into();
    if let Some(ca) = config["CACertFile"].as_str() {
        config["CACertFile"] = dir()?.join(ca).to_string_lossy().into_owned().into();
    }
    config["apps"] = json!([]);
    let config = config.to_string();
    let mut e = ENGINE.lock().unwrap();
    if let Some((with, running)) = e.as_ref() {
        if *with == config && !running.status().2 {
            return Ok(running.clone());
        }
    }
    // The old one leaves first: the gateway takes a name once.
    *e = None;
    let seed = seed()?;
    let setup = engine::Setup {
        config: config.clone(),
        seed,
        device_name: DEVICE_NAME.get().cloned().unwrap_or(node),
    };
    let new = Engine::start(setup).map_err(|e| format!("无法启动远程连接：{e}"))?;
    *e = Some((config, new.clone()));
    Ok(new)
}

/// Logs out: every session over the engine ends.
pub fn stop() {
    let old = ENGINE.lock().unwrap().take();
    drop(old);
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Status {
    /// Its engine runs, and is logged in.
    pub running: bool,
    pub online: bool,
    pub error: Option<String>,
}

pub fn status() -> Status {
    match ENGINE.lock().unwrap().as_ref() {
        Some((_, e)) => {
            let (online, error, ended) = e.status();
            Status { running: !ended, online, error }
        }
        None => Status::default(),
    }
}

// ---- sessions ---------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    Pair = 1,
    Control = 2,
}

/// What a viewer sends along: why it calls, and its name for people. No password: the engine
/// sends it before anyone compared codes.
fn hello(purpose: Purpose) -> Vec<u8> {
    let name = DEVICE_NAME.get().map_or("", String::as_str);
    let mut end = name.len().min(120);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    [&[HELLO_VERSION, purpose as u8], &name.as_bytes()[..end]].concat()
}

/// The name is the caller's own claim: control characters and line breaks are left out.
pub fn read_hello(b: &[u8]) -> Option<(Purpose, String)> {
    let (&[version, purpose], name) = b.split_first_chunk::<2>()?;
    let purpose = match purpose {
        1 => Purpose::Pair,
        2 => Purpose::Control,
        _ => return None,
    };
    let name = String::from_utf8_lossy(name).chars().filter(|c| !c.is_control()).take(60).collect::<String>();
    (version == HELLO_VERSION).then(|| (purpose, name.trim().to_string()))
}

/// Opens the channels: before the session is, so that nothing sent early is lost. The control
/// stream comes back.
pub fn open_channels(s: &Session) -> Result<engine::Stream, i32> {
    s.open_datagrams(CH_VIDEO, Priority::Media, VIDEO_QUEUE, 4 << 20)?;
    s.open_datagrams(CH_SOUND, Priority::Media, 64 << 10, 0)?;
    s.open_datagrams(CH_INPUT, Priority::Realtime, 128 << 10, 0)?;
    s.open_stream(CH_CONTROL, Priority::Realtime, 0, true)
}

pub fn open_files(s: &Session, id: u8) -> Result<engine::Stream, i32> {
    s.open_stream(id, Priority::Bulk, FILE_QUEUE, false)
}

/// Why no session came about, for the person who connects.
fn explain(node: &str, code: i32, reason: &str) -> String {
    match code {
        CLOSE_UNPAIRED => format!("「{node}」没有和这台设备配对（可能在那边移除了）。请再点一次连接，重新配对"),
        CLOSE_REFUSED => format!("「{node}」那边拒绝了配对"),
        CLOSE_BUSY => format!("「{node}」正在处理另一个配对请求，请稍后再试"),
        CLOSE_OFF if !reason.is_empty() => reason.to_string(),
        engine::EKEY => format!(
            "「{node}」的设备密钥和配对时不同，连接已中止。那台电脑重装过 FastRemote 的话，先在「设置」的「远程连接」里移除它，再重新配对；否则可能有人冒充它"
        ),
        engine::EUNREACH => format!("连不上「{node}」：它不在线，或两边的网络之间打不通直连（这个版本还不能中继）"),
        engine::EUNSUPPORTED => format!("「{node}」不支持远程连接：请把那边的 FastRemote 更新到最新版"),
        engine::EDENIED => format!("「{node}」没有接受连接：请确认那边的 FastRemote 开着，并打开了「允许被控」和远程连接"),
        engine::ETIMEDOUT => format!("「{node}」没有回应，请稍后再试"),
        c => format!("连不上「{node}」：{}", if reason.is_empty() { engine::strerror(c) } else { reason.to_string() }),
    }
}

/// Waits for `event`; the session's end is an error in words.
fn reached(node: &str, s: &Session, event: u32, timeout: Duration) -> Result<(), String> {
    let end = Instant::now() + timeout;
    loop {
        let got = s.wait(event, end.saturating_duration_since(Instant::now()));
        let i = s.info();
        if i.closed {
            return Err(explain(node, i.close_code, &i.close_reason));
        }
        if got & event != 0 {
            return Ok(());
        }
        if Instant::now() >= end {
            return Err(explain(node, engine::ETIMEDOUT, ""));
        }
    }
}

fn call(node: &str, expected: Option<&Key>, purpose: Purpose) -> Result<Session, String> {
    if node == own_node() || node == book().node {
        return Err("这是本机自己的设备名，不能控制自己".into());
    }
    check_node(node)?;
    let e = engine()?;
    e.online(LOGIN_WAIT)?;
    e.connect(node, SERVICE, expected, &hello(purpose)).map_err(|c| explain(node, c, ""))
}

/// Opens a session with a paired computer to control it: the session and its control stream.
pub fn dial(node: &str) -> Result<(Session, engine::Stream), String> {
    let Some(key) = book().host(node).and_then(|p| unhex(&p.key)) else {
        return Err(format!("还没有和「{node}」配对"));
    };
    let s = call(node, Some(&key), Purpose::Control)?;
    let control = open_channels(&s).map_err(|c| explain(node, c, ""))?;
    if let Err(why) = reached(node, &s, ON_OPEN, Duration::from_secs(30)) {
        if s.info().close_code == CLOSE_UNPAIRED {
            let _ = update_book(|b| b.hosts.retain(|p| p.node != node));
        }
        return Err(why);
    }
    Ok((s, control))
}

/// Where pairing is, for the person at the viewer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PairStep {
    Calling,
    /// The other computer shows the code now: it has to be typed here. How often it was wrong.
    TypeCode(u8),
    /// It was right: the person there has to allow it.
    Waiting,
}

const CODE_TRIES: u8 = 3;

/// Pairs with a computer to control. The code its screen shows comes through `typed`: this
/// device's own is never shown, so nobody can take it for the other one. When `typed` closes, the
/// person gave up.
pub fn pair(node: &str, step: impl Fn(PairStep), typed: Receiver<String>) -> Result<(), String> {
    step(PairStep::Calling);
    let s = call(node, None, Purpose::Pair)?;
    reached(node, &s, ON_PENDING | ON_OPEN, Duration::from_secs(30))?;
    let info = s.info();
    let (Some(key), 6) = (info.peer_key, info.pairing_code.len()) else {
        return Err(explain(node, engine::EUNSUPPORTED, ""));
    };
    let mut wrong = 0;
    step(PairStep::TypeCode(wrong));
    loop {
        match typed.recv_timeout(Duration::from_millis(200)) {
            Ok(t) if same_code(&t, &info.pairing_code) => break,
            Ok(_) if wrong + 1 < CODE_TRIES => {
                wrong += 1;
                step(PairStep::TypeCode(wrong));
            }
            Ok(_) => {
                s.close(CLOSE_CODE, "wrong code", Duration::from_millis(300));
                return Err("配对码不一致，已中止配对。确认看的是那台电脑现在显示的配对码；一直不一致的话，可能有人在中间冒充它".into());
            }
            Err(RecvTimeoutError::Timeout) => reached_so_far(node, &s)?,
            Err(RecvTimeoutError::Disconnected) => {
                s.close(CLOSE_CODE, "cancelled", Duration::from_millis(300));
                return Err("已取消配对".into());
            }
        }
    }
    step(PairStep::Waiting);
    let end = Instant::now() + ANSWER_WAIT;
    while s.wait(ON_OPEN, Duration::from_millis(200)) & ON_OPEN == 0 {
        reached_so_far(node, &s)?;
        if matches!(typed.try_recv(), Err(TryRecvError::Disconnected)) {
            s.close(CLOSE_CODE, "cancelled", Duration::from_millis(300));
            return Err("已取消配对".into());
        }
        if Instant::now() >= end {
            return Err(explain(node, engine::ETIMEDOUT, ""));
        }
    }
    update_book(|b| put(&mut b.hosts, Paired { key: hex(&key), node: node.into(), name: String::new(), added: crate::config::unix_now() }))?;
    s.close(0, "paired", Duration::from_millis(300));
    Ok(())
}

fn reached_so_far(node: &str, s: &Session) -> Result<(), String> {
    match s.info() {
        i if i.closed => Err(explain(node, i.close_code, &i.close_reason)),
        _ => Ok(()),
    }
}

/// Spaces between the digits don't count.
fn same_code(typed: &str, code: &str) -> bool {
    typed.chars().filter(|c| !c.is_whitespace()).eq(code.chars())
}

// ---- the host's side of pairing ---------------------------------------------------

/// A device that wants to be allowed to control this computer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairRequest {
    pub id: u64,
    pub node: String,
    /// What it calls itself.
    pub name: String,
    pub code: String,
}

#[derive(Default)]
struct Desk {
    request: Option<PairRequest>,
    answer: Option<bool>,
    count: u64,
    /// Keys turned down, and until when.
    refused: Vec<(Key, Instant)>,
}

static DESK: Mutex<Desk> = Mutex::new(Desk { request: None, answer: None, count: 0, refused: Vec::new() });

/// The device waiting for an answer.
pub fn pair_request() -> Option<PairRequest> {
    DESK.lock().unwrap().request.clone()
}

/// What the person at this computer said to request `id`.
pub fn answer_pairing(id: u64, allow: bool) {
    let mut d = DESK.lock().unwrap();
    if d.request.as_ref().is_some_and(|r| r.id == id) {
        d.answer = Some(allow);
    }
}

/// This computer as a host reached through FastPeer.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HostState {
    pub node: String,
    pub login: Status,
    pub request: Option<PairRequest>,
    pub viewers: Vec<Paired>,
}

/// Of this process.
pub fn host_state() -> HostState {
    let b = book();
    HostState { node: b.node, login: status(), request: pair_request(), viewers: b.viewers }
}

/// A paired viewer may no longer control this computer: a session it has ends.
pub fn unpair_viewer(key: &str) -> Result<(), String> {
    update_book(|b| b.viewers.retain(|p| p.key != key))
}

/// A device was turned down: not asked about again for this long.
const REFUSED_FOR: Duration = Duration::from_secs(60);

/// Shows a pairing session to the person here and does what they say. One at a time.
pub fn host_pair(s: &Session, name: &str) -> Result<Paired, String> {
    let i = s.info();
    let refuse = |code, why: &str| {
        s.close(code, why, Duration::from_millis(300));
        Err(why.to_string())
    };
    let (Some(key), 6) = (i.peer_key, i.pairing_code.len()) else {
        return refuse(CLOSE_REFUSED, "no device key");
    };
    let id = {
        let mut d = DESK.lock().unwrap();
        d.refused.retain(|(_, until)| *until > Instant::now());
        if d.refused.iter().any(|(k, _)| *k == key) {
            return refuse(CLOSE_REFUSED, "refused a moment ago");
        }
        if d.request.is_some() {
            return refuse(CLOSE_BUSY, "another pairing request is open");
        }
        d.count += 1;
        let r = PairRequest { id: d.count, node: i.peer_node.clone(), name: name.into(), code: i.pairing_code };
        (d.request, d.answer) = (Some(r), None);
        d.count
    };
    let answer = loop {
        let ended = s.wait(0, Duration::from_millis(100)) != 0 || s.info().closed;
        let d = DESK.lock().unwrap();
        if d.answer.is_some() || ended {
            break d.answer.filter(|_| !ended);
        }
    };
    {
        let mut d = DESK.lock().unwrap();
        debug_assert!(d.request.as_ref().is_some_and(|r| r.id == id));
        (d.request, d.answer) = (None, None);
        if answer == Some(false) {
            d.refused.push((key, Instant::now() + REFUSED_FOR));
        }
    }
    match answer {
        None => Err("the viewer gave up".into()),
        Some(false) => refuse(CLOSE_REFUSED, "refused"),
        Some(true) => {
            let p = Paired { key: hex(&key), node: i.peer_node, name: name.into(), added: crate::config::unix_now() };
            // Saved first: accepted means it can come back.
            let mut before = None;
            let saved = update_book(|b| {
                before = b.viewers.iter().find(|v| v.key == p.key).cloned();
                put(&mut b.viewers, p.clone())
            });
            if let Err(e) = saved {
                s.close(CLOSE_OFF, "对方无法保存配对", Duration::from_millis(300));
                return Err(e);
            }
            s.accept().map_err(engine::strerror)?;
            // The viewer ends it once it has noted this computer. The person there may still be
            // typing the code, if the one here was quicker.
            let end = Instant::now() + CODE_WAIT;
            while !s.info().closed && Instant::now() < end {
                s.wait(0, Duration::from_millis(200));
            }
            match s.info() {
                i if i.closed && i.close_code == 0 => Ok(p),
                i => {
                    s.close(CLOSE_REFUSED, "no code", Duration::from_millis(300));
                    // As it was: a device that was paired already stays so.
                    match before {
                        Some(old) => update_book(|b| put(&mut b.viewers, old))?,
                        None => unpair_viewer(&p.key)?,
                    }
                    Err(if i.closed { "the viewer gave up or typed another code".into() } else { "no code was typed at the viewer".into() })
                }
            }
        }
    }
}

// ---- file connections of the viewer -----------------------------------------------

/// The viewer's open sessions: a file connection finds its own by the token.
static LIVE: Mutex<Vec<(u32, Session, u8)>> = Mutex::new(Vec::new());

pub(crate) fn note_live(token: u32, s: &Session) {
    let mut l = LIVE.lock().unwrap();
    l.retain(|(_, s, _)| !s.info().closed);
    l.push((token, s.clone(), CH_FILES));
}

pub(crate) fn forget_live(s: &Session) {
    LIVE.lock().unwrap().retain(|(_, o, _)| !o.same(s));
}

/// The session with `token`, for what the statistics say of its path.
pub fn live(token: u32) -> Option<Session> {
    LIVE.lock().unwrap().iter().find(|(t, _, _)| *t == token).map(|(_, s, _)| s.clone())
}

/// The next file connection of the session with `token`.
pub(crate) fn file_stream(token: u32) -> Option<engine::Stream> {
    let mut l = LIVE.lock().unwrap();
    let (_, s, next) = l.iter_mut().find(|(t, s, _)| *t == token && !s.info().closed)?;
    let id = *next;
    *next = next.checked_add(1)?;
    open_files(s, id).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_and_names() {
        assert_eq!(node_of("fastpeer:Office-PC-1"), Some("Office-PC-1"));
        assert_eq!(node_of(" FastPeer: Office-PC-1 "), Some("Office-PC-1"));
        assert_eq!(node_of("192.0.2.1"), None);
        assert_eq!(node_of("地址"), None);
        assert!(check_node("short").is_err());
        assert!(check_node("has space in it").is_err());
        assert_eq!(check_node(" Office-PC-1 "), Ok("Office-PC-1"));
        for name in ["", "小明的电脑", "Jane's MacBook Pro (work, 16-inch)", "a"] {
            let n = default_node(name, "0123456789abcdef0123456789abcdef");
            assert!(check_node(&n).is_ok(), "{n}");
        }
        assert_eq!(default_node("Jane's Mac", "0123456789"), "Jane-s-Mac-012345");
    }

    #[test]
    fn hellos_and_codes() {
        assert_eq!(read_hello(&[1, 1, b'M', b'\n', b'a', b'c']), Some((Purpose::Pair, "Mac".into())));
        assert_eq!(read_hello(&[1, 2]), Some((Purpose::Control, String::new())));
        assert_eq!(read_hello(&[2, 2]), None);
        assert_eq!(read_hello(&[1, 9]), None);
        assert_eq!(read_hello(&[1]), None);
        assert!(same_code("123 456", "123456"));
        assert!(!same_code("12345", "123456"));
        assert!(!same_code("", "123456"));
        assert_eq!(unhex(&hex(&[7u8; 32])), Some([7u8; 32]));
        assert_eq!(unhex("zz"), None);
    }

    #[test]
    fn a_login_is_taken_without_the_rest_of_the_file() {
        let d = std::env::temp_dir().join(format!("fr-login-{}", std::process::id()));
        let (from, to) = (d.join("from"), d.join("to"));
        std::fs::create_dir_all(&from).unwrap();
        let file = from.join("client.json");
        let take = |ca: &str, beside| {
            let v = json!({ "network": { "ServerHost": "gw.test", "Token": "t", "Node": "SomeoneElse" }, "CACertFile": ca, "apps": [1] });
            std::fs::write(&file, v.to_string()).unwrap();
            take_login(&file, &to, beside)
        };
        let pem = "-----BEGIN CERTIFICATE-----\nAA==\n-----END CERTIFICATE-----\n";
        for f in ["remote-ca.pem", "other.pem"] {
            std::fs::write(from.join(f), pem).unwrap();
        }
        std::fs::write(from.join("secret"), "not a certificate").unwrap();

        take("other.pem", false).unwrap();
        let got: Value = serde_json::from_slice(&std::fs::read(to.join("remote-login.json")).unwrap()).unwrap();
        assert_eq!(got, json!({ "network": { "ServerHost": "gw.test", "Token": "t" }, "CACertFile": "remote-ca.pem" }));
        assert_eq!(std::fs::read_to_string(to.join("remote-ca.pem")).unwrap(), pem);
        assert!(take("secret", false).is_err());

        // On a user's word the system host opens nothing but the file next to the login.
        take("remote-ca.pem", true).unwrap();
        for ca in ["other.pem", "../from/remote-ca.pem", "//192.0.2.1/share/remote-ca.pem"] {
            assert!(take(ca, true).is_err(), "{ca}");
        }
        std::fs::write(&file, "{}").unwrap();
        assert!(take_login(&file, &to, false).is_err());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn a_device_paired_again_replaces_itself() {
        let p = |key: &str, node: &str| Paired { key: key.into(), node: node.into(), ..Default::default() };
        let mut l = vec![p("a", "NodeNumber1"), p("b", "NodeNumber2")];
        put(&mut l, p("c", "NodeNumber1"));
        put(&mut l, p("b", "NodeNumber3"));
        assert_eq!(l, [p("c", "NodeNumber1"), p("b", "NodeNumber3")]);
    }
}
