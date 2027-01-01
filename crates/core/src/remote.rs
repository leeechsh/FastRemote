//! Remote connections: this computer's login at a FastPeer gateway, its device key, and the
//! devices it is paired with. A device is known by its key, never by the name the gateway gives:
//! the first time, the people at both ends compare a six-digit code (`pair`), and from then on a
//! session only opens with that key.
//!
//! The address of a computer reached this way is `fastpeer:NODE`, wherever an IP address could be.
//!
//! The login is either an account's (`sign_in`: the login site gives this device's key a token) or
//! a FastPeer configuration someone picked (`import_login`), for a gateway of their own: the
//! built-in gateway takes accounts only.

use crate::account::{self, Grant, Mate, Signer};
use crate::config::SavedHost;
use crate::engine::{self, Engine, Key, Priority, Session, ON_OPEN, ON_PENDING};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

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
const SAY_PAIRED: Duration = Duration::from_millis(300);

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
    /// Signed in with an account, its other devices still have to be paired first.
    pub pair_only: bool,
    /// Computers that can be controlled from here.
    pub hosts: Vec<Paired>,
    /// Devices that may control this one.
    pub viewers: Vec<Paired>,
    /// Computers of the account connected to unpaired, with the key each had the first time: only
    /// the gateway says whose key it is, so another one is not taken without asking.
    pub seen: Vec<Paired>,
}

impl Book {
    pub fn host(&self, node: &str) -> Option<&Paired> {
        self.hosts.iter().find(|p| p.node == node)
    }

    /// The key `node` has to have, if it was met before.
    fn key_of(&self, node: &str) -> Option<Key> {
        let seen = self.seen.iter().find(|p| p.node == node);
        self.host(node).or(seen).and_then(|p| unhex(&p.key))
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
    app_side(from).map_or(Ok(()), follow_app)
}

const NO_HOST_LOGIN: &str = "FastRemote 登录账号时没有为后台服务领到凭据：请在 FastRemote 里退出登录，再重新登录";

/// What there is to take over.
pub struct AppSide {
    /// None: signed out.
    login: Result<Option<Login>, String>,
    book: Book,
}

/// The first half of `follow`, which only reads: for a thread that is that user. None: nothing new.
pub fn app_side(from: &Path) -> Option<AppSide> {
    type Times = [Option<std::time::SystemTime>; 3];
    static SEEN: Mutex<Option<Times>> = Mutex::new(None);
    let at = |f: &str| std::fs::metadata(from.join(f)).and_then(|m| m.modified()).ok();
    let now = [at("remote-login.json"), at("remote.json"), at(HOST_LOGIN)];
    let mut seen = SEEN.lock().unwrap();
    if *seen == Some(now) {
        return None;
    }
    *seen = Some(now);
    let host = from.join(HOST_LOGIN);
    let login = match now[0] {
        // An account's token is for the key of the app: the app got one for this host's.
        Some(_) if host.exists() => Login::read(&host, true).map(Some),
        Some(_) if read_login(&from.join("remote-login.json")).is_some_and(|l| l["account"].is_object()) => {
            Err(NO_HOST_LOGIN.into())
        }
        Some(_) => Login::read(&from.join("remote-login.json"), true).map(Some),
        None => Ok(None),
    };
    let book = std::fs::read(from.join("remote.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    Some(AppSide { login, book })
}

/// The other half, for the host itself.
pub fn follow_app(app: AppSide) -> Result<(), String> {
    match app.login {
        Ok(Some(l)) => l.keep(&dir()?)?,
        Ok(None) if gateway().is_some() => remove_login()?,
        Ok(None) => {}
        Err(why) => {
            // (What it had was of an earlier account.)
            if why == NO_HOST_LOGIN && gateway().is_some() {
                remove_login()?;
            }
            return Err(why);
        }
    }
    let (theirs, mine) = (app.book, book());
    if mine.allow != theirs.allow || mine.pair_only != theirs.pair_only || (check_node(&theirs.node).is_ok() && theirs.node != mine.node) {
        update_book(|b| (b.allow, b.pair_only, b.node) = (theirs.allow, theirs.pair_only, theirs.node))?;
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

type Proxy = Box<dyn Fn() -> Option<crate::proxy::Via> + Send + Sync>;
static PROXY: OnceLock<Proxy> = OnceLock::new();

/// Where another process of this computer lends its engine (the Windows system host, to the app),
/// while it does: this process then calls through it and logs in nowhere itself.
pub fn set_proxy(f: Proxy) {
    let _ = PROXY.set(f);
}

fn proxy() -> Option<crate::proxy::Via> {
    PROXY.get().and_then(|f| f())
}

/// Logs in now if this process would log in for a call, to say right away whether it works.
pub fn warm_up(wait: Duration) {
    if proxy().is_none() {
        let _ = engine().and_then(|e| e.online(wait));
    }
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
        if cfg!(any(target_os = "ios", target_os = "android")) {
            b.node = phone_node(&b.node);
        }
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

/// What the names of phones begin with. No computer's own name has a `_`, so the others of the
/// account know by it that there is nothing to control.
const PHONE: &str = "phone_";

fn is_phone(node: &str) -> bool {
    node.starts_with(PHONE)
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

/// Of a phone that would be called `node`. The digits at its end stay.
fn phone_node(node: &str) -> String {
    let over = (PHONE.len() + node.len()).saturating_sub(31);
    format!("{PHONE}{}", &node[over..])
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
    Login::read(from, beside)?.keep(dir)
}

/// A login's file, checked, and the certificate beside it.
struct Login {
    login: Value,
    ca: Option<Vec<u8>>,
}

impl Login {
    fn read(from: &Path, beside: bool) -> Result<Login, String> {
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
        // What this app got for the system host. A configuration of FastPeer's own may name its
        // account too, but its token is for FastPeer's key: no account of this app's.
        if let Some(a) = v["account"].as_object().filter(|a| beside && a.values().all(Value::is_string)) {
            login["account"] = Value::Object(a.clone());
        }
        if token_only(&login) {
            return Err(TOKEN_ONLY_TEXT.into());
        }
        let mut ca = None;
        if let Some(name) = v["CACertFile"].as_str().filter(|s| !s.is_empty()) {
            if beside && name != "remote-ca.pem" {
                return Err("登录配置里的 CA 证书不在它旁边，请重新导入登录配置".into());
            }
            let pem = std::fs::read(from.parent().unwrap_or(Path::new("")).join(name)).map_err(|e| format!("无法读取登录配置里的 CA 证书：{e}"))?;
            if !pem.windows(27).any(|w| w == b"-----BEGIN CERTIFICATE-----") {
                return Err("登录配置里的 CA 证书不是 PEM 证书".into());
            }
            login["CACertFile"] = "remote-ca.pem".into();
            ca = Some(pem);
        }
        Ok(Login { login, ca })
    }

    fn keep(&self, dir: &Path) -> Result<(), String> {
        if let Some(ca) = &self.ca {
            write_private(&dir.join("remote-ca.pem"), ca)?;
        }
        write_private(&dir.join("remote-login.json"), self.login.to_string().as_bytes())
    }
}

pub fn remove_login() -> Result<(), String> {
    stop();
    match std::fs::remove_file(dir()?.join("remote-login.json")) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
        _ => Ok(()),
    }
}

// ---- the account ------------------------------------------------------------------

/// The account this computer is signed in with.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AccountInfo {
    pub site: String,
    pub provider: String,
    pub label: String,
    /// The name the token is for.
    pub node: String,
    /// The key that signed in, in hex: this device's, or the system host's that vouched for it.
    pub key: String,
}

impl AccountInfo {
    /// "Ada（Microsoft）"
    pub fn who(&self) -> String {
        match (self.label.as_str(), account::provider_name(&self.provider)) {
            ("", p) => p.to_string(),
            (l, "") => l.to_string(),
            (l, p) => format!("{l}（{p}）"),
        }
    }
}

pub fn account_info() -> Option<AccountInfo> {
    serde_json::from_value(login()?.get("account")?.clone()).ok()
}

/// Where the other computers of the account are kept, with the key that asked: those of another
/// login are not shown.
const MATES: &str = "remote-devices.json";

/// Which of them were online when the site last answered, for whom (the key) and when. Not kept in
/// the file: it is soon out of date.
type Online = (String, SystemTime, Vec<(String, bool)>);
static ONLINE: Mutex<Option<Online>> = Mutex::new(None);

/// How long that counts. By the clock on the wall, which goes on while the device sleeps.
const ONLINE_FOR: Duration = Duration::from_secs(150);

/// Adds to `mates` what is known of them at `now`; nothing if that is too old or another login's.
fn with_online(mut mates: Vec<Mate>, key: &str, told: Option<&Online>, now: SystemTime) -> Vec<Mate> {
    let told = told.filter(|(k, at, _)| k == key && now.duration_since(*at).is_ok_and(|d| d < ONLINE_FOR));
    for m in &mut mates {
        m.online = told.and_then(|(_, _, all)| all.iter().find(|(node, _)| *node == m.node)).map(|(_, online)| *online);
    }
    mates
}

/// The other computers of this computer's account, as the login site last told: shown without
/// asking it each time, and when it cannot be reached.
pub fn mates() -> Vec<account::Mate> {
    let (Some(a), Ok(dir)) = (account_info(), dir()) else { return Vec::new() };
    let v: Value = std::fs::read(dir.join(MATES)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    if v["key"].as_str() != Some(a.key.as_str()) {
        return Vec::new();
    }
    let all: Vec<Mate> = serde_json::from_value(v["devices"].clone()).unwrap_or_default();
    let all = all.into_iter().filter(|m| !is_phone(&m.node)).collect();
    with_online(all, &a.key, ONLINE.lock().unwrap().as_ref(), SystemTime::now())
}

/// Asks the login site which other computers the account has, and keeps the answer. `host`: the
/// system host, if it signed in (Windows): only the key that signed in is known to the site.
pub fn refresh_mates(host: Option<&(dyn Signer + Send)>) -> Result<Vec<account::Mate>, String> {
    let a = account_info().ok_or("没有用账号登录")?;
    let me = account::Seed(seed()?);
    let signer: &dyn Signer = match host {
        Some(h) if h.key().is_ok_and(|k| hex(&k) == a.key) => h,
        _ if account::Signer::key(&me).is_ok_and(|k| hex(&k) == a.key) => &me,
        _ => return Err("登录时用的是后台服务的密钥，现在联系不上后台服务".into()),
    };
    let mine = [own_node(), book().node];
    let list: Vec<account::Mate> = account::devices(&a.site, signer)?.into_iter().filter(|m| check_node(&m.node).is_ok() && !is_phone(&m.node) && !mine.contains(&m.node)).collect();
    let online = list.iter().filter_map(|m| Some((m.node.clone(), m.online?))).collect();
    *ONLINE.lock().unwrap() = Some((a.key.clone(), SystemTime::now(), online));
    let known: Vec<Mate> = list.iter().map(|m| Mate { online: None, ..m.clone() }).collect();
    let (path, bytes) = (dir()?.join(MATES), json!({ "key": a.key, "devices": known }).to_string().into_bytes());
    // (Asked often, and seldom anything new.)
    if std::fs::read(&path).ok().as_ref() != Some(&bytes) {
        write_private(&path, &bytes)?;
    }
    Ok(list)
}

/// One of 我的设备 on 首页.
#[derive(Clone, Debug, Serialize)]
pub struct Mine {
    pub node: String,
    /// "": nobody gave it one.
    pub name: String,
    pub saved: Option<SavedHost>,
    pub paired: bool,
    /// The account has it.
    pub mate: bool,
    /// Logged in at the gateway (`Mate::online`). None: not known, as of one that is only paired.
    pub online: Option<bool>,
}

/// The computers reached through the gateway, each once: paired ones, those of the account
/// (`mates`), and those connected to before (`hosts`). The one used last comes first, those that are
/// offline after the others. `me`: what this device is called.
pub fn my_devices(book: &Book, mates: &[Mate], hosts: &[SavedHost], me: &[&str]) -> Vec<Mine> {
    let mut all: Vec<Mine> = Vec::new();
    let mut add = |node: &str, name: &str, paired: bool, mate: bool| {
        let i = all.iter().position(|d| d.node == node).unwrap_or_else(|| {
            let saved = hosts.iter().find(|h| node_of(&h.addr) == Some(node)).cloned();
            all.push(Mine { node: node.into(), name: String::new(), saved, paired: false, mate: false, online: None });
            all.len() - 1
        });
        let d = &mut all[i];
        if d.name.is_empty() {
            d.name = name.into();
        }
        (d.paired, d.mate) = (d.paired | paired, d.mate | mate);
    };
    book.hosts.iter().for_each(|p| add(&p.node, &p.name, true, false));
    mates.iter().filter(|m| !me.contains(&m.node.as_str())).for_each(|m| add(&m.node, &m.name, false, true));
    hosts.iter().filter_map(|h| Some((node_of(&h.addr)?, h))).for_each(|(node, h)| add(node, &h.name, false, false));
    for d in &mut all {
        d.online = mates.iter().find(|m| m.node == d.node).and_then(|m| m.online);
    }
    all.sort_by_key(|d| (d.online == Some(false), std::cmp::Reverse(d.saved.as_ref().map_or(0, |h| h.last_used))));
    all
}

/// Whether the devices of this computer's account may control it unpaired. Signed in with an
/// account, the gateway lets a FastRemote device find and call only those of the same account,
/// so whoever reaches this one is one of them. A FastPeer configuration's network is anybody's.
pub fn admits_account() -> bool {
    account_info().is_some() && !book().pair_only
}

/// Nodes that turned away a call because they want to be paired first: the next connect pairs.
static WANTS_PAIRING: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Whether connecting to `node` has to pair first: not with a computer of this account, unless it
/// said so.
pub fn needs_pairing(node: &str) -> bool {
    book().host(node).is_none() && (account_info().is_none() || WANTS_PAIRING.lock().unwrap().iter().any(|n| n == node))
}

/// Nodes that turned up with another key than they had before, and weren't connected to.
static NEW_KEYS: Mutex<Vec<String>> = Mutex::new(Vec::new());

pub fn new_keys() -> Vec<String> {
    NEW_KEYS.lock().unwrap().clone()
}

/// The person says that it is their computer, with a new key (installed again, say): the next
/// connect takes the one it has then.
pub fn trust_new_key(node: &str) -> Result<(), String> {
    update_book(|b| b.seen.retain(|p| p.node != node))?;
    NEW_KEYS.lock().unwrap().retain(|n| n != node);
    Ok(())
}

/// Where an account signs in: the login site, the gateway that takes its tokens and that
/// gateway's CA. Others than the built-in ones are for tests.
fn account_service() -> Result<(String, String, u16, Option<Vec<u8>>), String> {
    let var = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
    let site = account::site(&var("FASTREMOTE_LOGIN_URL").unwrap_or_else(|| account::DEFAULT_SITE.into()))?;
    let Some(gateway) = var("FASTREMOTE_LOGIN_GATEWAY") else {
        let (host, port) = account::DEFAULT_GATEWAY;
        return Ok((site, host.into(), port, Some(account::DEFAULT_CA.as_bytes().to_vec())));
    };
    let (host, port) = gateway.rsplit_once(':').and_then(|(h, p)| Some((h.to_string(), p.parse().ok()?))).ok_or("FASTREMOTE_LOGIN_GATEWAY 要写成 主机:端口")?;
    let ca = match var("FASTREMOTE_LOGIN_CA") {
        Some(f) => Some(std::fs::read(f).map_err(|e| format!("无法读取 FASTREMOTE_LOGIN_CA：{e}"))?),
        None => None,
    };
    Ok((site, host, port, ca))
}

/// The login file of a token, with the CA beside it.
fn write_account(dir: &Path, file: &str, g: &Grant, site: &str, gateway: &(String, u16, Option<Vec<u8>>), key: &str) -> Result<(), String> {
    let mut login = json!({
        "network": { "ServerHost": gateway.0, "ServerPort": gateway.1, "Token": g.token },
        "account": { "site": site, "provider": g.provider, "label": g.label, "node": g.node, "key": key },
    });
    // Tests on this computer's address: no probes of the outside world.
    let extra = std::env::var("FASTREMOTE_LOGIN_NETWORK").ok().filter(|_| cfg!(debug_assertions));
    if let (Some(Value::Object(extra)), Some(net)) = (extra.and_then(|e| serde_json::from_str(&e).ok()), login["network"].as_object_mut()) {
        net.extend(extra);
    }
    if let Some(pem) = &gateway.2 {
        write_private(&dir.join("remote-ca.pem"), pem)?;
        login["CACertFile"] = "remote-ca.pem".into();
    }
    write_private(&dir.join(file), login.to_string().as_bytes())
}

/// Signs this computer in with an account (`provider`: empty to choose on the site), and logs in
/// to the gateway with the token. `host`: a system host of this computer, which takes the sessions
/// from other devices (Windows): it is the one signed in, under this computer's name, and this app
/// gets a token of its own from it.
pub fn sign_in(
    provider: &str,
    open: &dyn Fn(&str) -> Result<(), String>,
    paste: Option<&dyn Fn() -> Result<String, String>>,
    cancel: &AtomicBool,
    host: Option<&(dyn Signer + Send)>,
) -> Result<AccountInfo, String> {
    let (site, gw_host, gw_port, ca) = account_service()?;
    let gateway = (gw_host, gw_port, ca);
    let me = account::Seed(seed()?);
    let device = DEVICE_NAME.get().cloned().unwrap_or_default();
    let mut node = book().node;
    let signer: &dyn Signer = match host {
        Some(h) => h,
        None => &me,
    };
    let l = account::Login { site: &site, provider, device: &device, node: &node, open, paste, cancel };
    let g = account::sign_in(&l, signer)?;
    let key = hex(&signer.key()?);
    let dir = dir()?;
    let mine = match host {
        Some(h) => {
            let viewer = viewer_node(&g.node);
            let mine = account::vouch(&site, h, &me, &viewer, &device).map_err(|e| format!("已登录，但没能为本程序领到凭据：{e}"))?;
            write_account(&dir, HOST_LOGIN, &g, &site, &gateway, &key)?;
            Grant { provider: g.provider.clone(), label: g.label.clone(), ..mine }
        }
        None => {
            let _ = std::fs::remove_file(dir.join(HOST_LOGIN));
            g.clone()
        }
    };
    stop();
    write_account(&dir, "remote-login.json", &mine, &site, &gateway, &key)?;
    node.clone_from(&g.node);
    update_book(|b| b.node = node)?;
    *REFUSED.lock().unwrap() = None;
    account_info().ok_or_else(|| "登录信息没有保存下来".into())
}

/// The name of an app beside a system host of the same computer.
fn viewer_node(node: &str) -> String {
    let mut n = node.to_string();
    n.truncate(29);
    n + "-v"
}

/// Takes this computer out of its account: the login site first, so that it is not left in the
/// account with nobody to take it out. `host`: the system host, if it signed in.
pub fn sign_out(host: Option<&(dyn Signer + Send)>) -> Result<(), String> {
    let Some(a) = account_info() else {
        return remove_login();
    };
    let me = account::Seed(seed()?);
    let signer: &dyn Signer = match host {
        Some(h) if h.key().is_ok_and(|k| hex(&k) == a.key) => h,
        _ if account::Signer::key(&me).is_ok_and(|k| hex(&k) == a.key) => &me,
        _ => return Err("登录时用的是后台服务的密钥，现在联系不上后台服务。请确认 FastRemote 的后台服务在运行".into()),
    };
    account::sign_out(&a.site, signer).map_err(|e| format!("没有退出登录：{e}"))?;
    let _ = std::fs::remove_file(dir()?.join(HOST_LOGIN));
    remove_login()
}

/// For an app beside this process (the Windows system host): this device's key signs a message
/// of the login site, and nothing else.
pub fn sign_for_app(message: &[u8]) -> Result<[u8; 64], String> {
    account::Seed(seed()?).sign(message)
}

/// The login in use. One with a copied token at the built-in gateway, kept from an earlier version, is none.
fn login() -> Option<Value> {
    saved_login().filter(|l| !token_only(l))
}

fn saved_login() -> Option<Value> {
    read_login(&dir().ok()?.join("remote-login.json"))
}

const TOKEN_ONLY_TEXT: &str = "这是 FastPeer 内置网关的登录配置，不能再用它登录：请使用 Microsoft 账号登录。登录配置只用于自建网关";

/// A login at the built-in gateway without an account: only gateways of one's own take a token
/// that somebody copied.
fn token_only(login: &Value) -> bool {
    let host = login["network"]["ServerHost"].as_str().unwrap_or_default().trim().trim_end_matches('.');
    host.eq_ignore_ascii_case(account::DEFAULT_GATEWAY.0) && !login["account"].is_object()
}

/// This computer has such a login from an earlier version, which is not used any more.
pub fn token_login_ended() -> bool {
    saved_login().is_some_and(|l| token_only(&l))
}

fn read_login(path: &Path) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// What an app that signs in for the Windows system host leaves it: that host's own token.
pub const HOST_LOGIN: &str = "remote-login-host.json";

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
    // An account's token is for one name.
    if let Some(a) = account_info().filter(|a| check_node(&a.node).is_ok()) {
        return a.node;
    }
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
        return Err("还没有登录：先在「设置」的「远程连接」里用 Microsoft 账号登录".into());
    };
    let node = own_node();
    config["network"]["Node"] = node.as_str().into();
    config["network"]["AutoNode"] = false.into();
    if let Some(ca) = config["CACertFile"].as_str() {
        config["CACertFile"] = dir()?.join(ca).to_string_lossy().into_owned().into();
    }
    config["apps"] = json!([]);
    if let Some(a) = config.as_object_mut() {
        a.remove("account");
    }
    let config = config.to_string();
    let mut e = ENGINE.lock().unwrap();
    refused(&mut e);
    if let Some((with, until)) = REFUSED.lock().unwrap().as_ref() {
        if *with == config && Instant::now() < *until {
            return Err(REFUSED_TEXT.into());
        }
    }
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

const REFUSED_TEXT: &str = "网关拒绝了本机的登录：账号可能已退出登录或被停用。请在「设置」的「远程连接」里重新登录";
/// After the gateway turned an account's device away, it is not asked again for this long.
const REFUSED_FOR: Duration = Duration::from_secs(60);
static REFUSED: Mutex<Option<(String, Instant)>> = Mutex::new(None);

/// The gateway turned this device away: its sessions end, not only new ones. It was signed out
/// elsewhere, or its account turned off, and none of the computers it is paired with are to be
/// reached through it any more. Only for an account: a token somebody copied stays as it was.
fn refused(e: &mut Option<(String, Arc<Engine>)>) {
    let Some((config, running)) = e.as_ref() else { return };
    if running.status().1.as_deref() != Some("gateway rejected login") || !login().is_some_and(|l| l["account"].is_object()) {
        return;
    }
    crate::crumb("remote: the gateway turned this device away; its sessions end");
    *REFUSED.lock().unwrap() = Some((config.clone(), Instant::now() + REFUSED_FOR));
    let old = e.take();
    // Not while the caller waits: the other ends are told first.
    let _ = std::thread::Builder::new().name("remote-end".into()).spawn(move || {
        end_sessions(ENDED_REFUSED);
        drop(old);
    });
}

const ENDED_REFUSED: &str = "那台电脑已不在账号里，连接已结束";
const ENDED_SIGNED_OUT: &str = "那台电脑已退出登录，连接已结束";

/// Every session of this process, so that they end with its login.
static SESSIONS: Mutex<Vec<Session>> = Mutex::new(Vec::new());

pub fn note_session(s: &Session) {
    let mut l = SESSIONS.lock().unwrap();
    l.retain(|s| !s.info().closed);
    l.push(s.clone());
}

/// Ends them, and gives the other ends a moment to hear why: a session is between the two
/// computers, and the engine going away alone would leave the other one waiting for a timeout.
fn end_sessions(why: &str) {
    let open: Vec<Session> = std::mem::take(&mut *SESSIONS.lock().unwrap()).into_iter().filter(|s| !s.info().closed).collect();
    for s in &open {
        s.close(CLOSE_OFF, why, Duration::from_millis(500));
    }
    if !open.is_empty() {
        std::thread::sleep(Duration::from_millis(600));
    }
}

/// Logs out: every session over the engine ends.
pub fn stop() {
    let old = ENGINE.lock().unwrap().take();
    if old.is_some() {
        end_sessions(ENDED_SIGNED_OUT);
    }
    drop(old);
}

/// The phone's app is about to be suspended: the engine goes, since its connections would be dead
/// when the app comes back, and nobody could tell. A session then breaks off like one that lost its
/// network, and is taken up again.
pub fn rest() {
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

impl Status {
    /// For the person.
    pub fn text(&self) -> String {
        match (self.online, self.running, &self.error) {
            (true, ..) => "已连上网关".into(),
            (false, true, Some(e)) => format!("没有连上网关，正在重试：{e}"),
            (false, true, None) => "正在连接网关…".into(),
            (false, false, Some(e)) => format!("没有连上网关：{e}"),
            (false, false, None) => "连接远程电脑时会自动登录".into(),
        }
    }
}

pub fn status() -> Status {
    if let Some(via) = proxy() {
        retire();
        return via.login;
    }
    let mut e = ENGINE.lock().unwrap();
    refused(&mut e);
    match e.as_ref() {
        Some((_, e)) => {
            let (online, error, ended) = e.status();
            Status { running: !ended, online, error }
        }
        None if REFUSED.lock().unwrap().is_some() && account_info().is_some() => Status { error: Some(REFUSED_TEXT.into()), ..Default::default() },
        None => Status::default(),
    }
}

// ---- sessions ---------------------------------------------------------------------

/// Calls go through another process's engine now: this one's logs out once no session needs it
/// (it logged in before the other one was there).
fn retire() {
    let open = SESSIONS.lock().unwrap().iter().any(|s| !s.info().closed);
    if !open {
        let old = ENGINE.lock().unwrap().take();
        if old.is_some() {
            crate::crumb("remote: calls go through the system host now; this process logs out");
        }
        drop(old);
    }
}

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
        engine::EUNREACH if reason.contains("offline") => {
            format!("「{node}」不在线：请确认那台电脑开着，上面的 FastRemote 在运行并且已经登录")
        }
        engine::EUNREACH => format!("连不上「{node}」：两边的网络之间打不通直连，也没有可用的中继。请稍后再试，或换个网络"),
        engine::EUNSUPPORTED if reason.contains("gateway") => {
            "登录的 FastPeer 网关版本太旧，这个版本的 FastRemote 用不了：请先升级网关".into()
        }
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
    let Some(via) = proxy() else { return call_here(node, expected, &hello(purpose)) };
    let s = crate::proxy::call(&via, node, expected, &hello(purpose))?;
    note_session(&s);
    Ok(s)
}

/// Through this process's engine (for another process too: proxy).
pub(crate) fn call_here(node: &str, expected: Option<&Key>, hello: &[u8]) -> Result<Session, String> {
    if node == own_node() {
        return Err("这是本机自己的设备名，不能控制自己".into());
    }
    check_node(node)?;
    let e = engine()?;
    e.online(LOGIN_WAIT)?;
    let s = e.connect(node, SERVICE, expected, hello).map_err(|c| explain(node, c, ""))?;
    note_session(&s);
    Ok(s)
}

/// Opens a session with a paired computer to control it: the session and its control stream.
/// One of this account's computers needs no pairing: the gateway gives its key, and it lets in the
/// devices of its account (unless it was set to want pairing, and says so). That key is kept, and
/// has to be the same from then on.
pub fn dial(node: &str) -> Result<(Session, engine::Stream), String> {
    let known = book();
    let (paired, key) = (known.host(node).is_some(), known.key_of(node));
    if !paired && needs_pairing(node) {
        return Err(format!("还没有和「{node}」配对"));
    }
    // (Said at once, or by the session's end. In words by then, also from another process's engine.)
    let checked = |why: String| {
        if paired || why != explain(node, engine::EKEY, "") {
            return why;
        }
        let mut l = NEW_KEYS.lock().unwrap();
        if !l.iter().any(|n| n == node) {
            l.push(node.into());
        }
        format!("「{node}」的设备密钥和以前不同，连接已中止，密码没有发出去。那台电脑重装过 FastRemote 的话，在「首页」点「信任新密钥」再连；否则可能有人冒充它")
    };
    let s = call(node, key.as_ref(), Purpose::Control).map_err(checked)?;
    let control = open_channels(&s).map_err(|c| explain(node, c, ""))?;
    if let Err(why) = reached(node, &s, ON_OPEN, Duration::from_secs(30)) {
        if s.info().close_code == CLOSE_UNPAIRED {
            let _ = update_book(|b| b.hosts.retain(|p| p.node != node));
            if !paired {
                WANTS_PAIRING.lock().unwrap().push(node.into());
                return Err(format!("「{node}」设置了同一账号的设备也要先配对。请再点一次连接，先配对"));
            }
        }
        return Err(checked(why));
    }
    WANTS_PAIRING.lock().unwrap().retain(|n| n != node);
    NEW_KEYS.lock().unwrap().retain(|n| n != node);
    if let (None, Some(k)) = (key, s.info().peer_key) {
        if let Err(e) = update_book(|b| put(&mut b.seen, Paired { key: hex(&k), node: node.into(), name: String::new(), added: crate::config::unix_now() })) {
            crate::crumb(&format!("remote: the key of {node} was not kept: {e}"));
        }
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
    let noted = update_book(|b| {
        b.seen.retain(|p| p.node != node);
        put(&mut b.hosts, Paired { key: hex(&key), node: node.into(), name: String::new(), added: crate::config::unix_now() })
    });
    if let Err(e) = noted {
        s.close(CLOSE_CODE, "not saved", Duration::from_millis(300));
        return Err(e);
    }
    NEW_KEYS.lock().unwrap().retain(|n| n != node);
    s.close(0, "paired", SAY_PAIRED);
    // A program that ends right after this would take the news with it.
    std::thread::sleep(SAY_PAIRED);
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
    /// Its device key, in hex: an app signs in for a system host with it.
    pub key: String,
    pub login: Status,
    pub request: Option<PairRequest>,
    pub viewers: Vec<Paired>,
}

/// Of this process.
pub fn host_state() -> HostState {
    let b = book();
    let key = seed().ok().and_then(|s| account::Seed(s).key().ok()).map(|k| hex(&k)).unwrap_or_default();
    HostState { node: b.node, key, login: status(), request: pair_request(), viewers: b.viewers }
}

/// A paired viewer may no longer control this computer: a session it has ends.
pub fn unpair_viewer(key: &str) -> Result<(), String> {
    update_book(|b| b.viewers.retain(|p| p.key != key))
}

/// A device was turned down: not asked about again for this long.
const TURNED_DOWN_FOR: Duration = Duration::from_secs(60);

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
            d.refused.push((key, Instant::now() + TURNED_DOWN_FOR));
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
                i if i.closed && !gave_up(i.close_code) => Ok(p),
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

/// Whether the viewer said that the code was not typed. If the session ended by itself (a code of
/// the engine, below 0) it may well have been, and the viewer then has this computer among its own.
/// The person here allowed that device, so it stays.
fn gave_up(close_code: i32) -> bool {
    close_code > 0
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
    fn only_the_viewers_word_undoes_a_pairing() {
        assert!(gave_up(CLOSE_CODE));
        for ended in [0, engine::ECLOSED, engine::EUNREACH, engine::ETIMEDOUT] {
            assert!(!gave_up(ended), "{ended}");
        }
    }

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
    fn a_phone_is_told_by_its_name() {
        for name in ["", "iPhone", "Somebody's very long iPhone name"] {
            let n = phone_node(&default_node(name, "0123456789"));
            assert!(check_node(&n).is_ok() && is_phone(&n) && n.ends_with("-012345"), "{n}");
        }
        assert_eq!(phone_node("iPhone-012345"), "phone_iPhone-012345");
        assert!(!is_phone(&default_node("phone_1", "0123456789")));
    }

    #[test]
    fn every_computer_of_mine_once() {
        let paired = |node: &str| Paired { node: node.into(), ..Default::default() };
        let mate = |node: &str, name: &str| Mate { node: node.into(), name: name.into(), online: None };
        let saved = |addr: &str, name: &str, last_used| SavedHost { addr: addr.into(), name: name.into(), last_used, ..Default::default() };
        let book = Book { node: "This-Mac-1".into(), hosts: vec![paired("Office-1")], ..Default::default() };
        let mates = [mate("This-Mac-1", "me"), mate("Office-1", "办公室"), mate("Studio-1", "")];
        let hosts = [saved("192.0.2.4", "nas", 9), saved("fastpeer:Old-PC-1", "旧电脑", 1), saved("fastpeer:Studio-1", "studio", 5)];
        let got = my_devices(&book, &mates, &hosts, &["This-Mac-1"]);
        let short: Vec<_> = got.iter().map(|d| (d.node.as_str(), d.name.as_str(), d.paired, d.mate, d.saved.is_some())).collect();
        assert_eq!(short, [("Studio-1", "studio", false, true, true), ("Old-PC-1", "旧电脑", false, false, true), ("Office-1", "办公室", true, true, false)]);

        // One that is offline goes last, however lately it was used; nothing is known of one the
        // account does not have.
        let now = SystemTime::now();
        let told = ("k".to_string(), now, vec![("Studio-1".to_string(), false), ("Office-1".to_string(), true)]);
        let at = |now, key| {
            let mates = with_online(mates.to_vec(), key, Some(&told), now);
            my_devices(&book, &mates, &hosts, &["This-Mac-1"]).into_iter().map(|d| (d.node, d.online)).collect::<Vec<_>>()
        };
        let is = |node: &str, online| (node.to_string(), online);
        assert_eq!(at(now, "k"), [is("Old-PC-1", None), is("Office-1", Some(true)), is("Studio-1", Some(false))]);
        for (now, key) in [(now + ONLINE_FOR, "k"), (now - Duration::from_secs(9), "k"), (now, "other")] {
            assert!(at(now, key).iter().all(|(_, online)| online.is_none()));
        }
    }

    #[test]
    fn why_nothing_came_about() {
        let why = |code, reason| explain("Office-PC-1", code, reason);
        assert!(why(engine::EUNREACH, "peer offline").contains("不在线"));
        assert!(why(engine::EUNREACH, "could not reach the peer").contains("中继"));
        assert!(why(engine::EUNSUPPORTED, "update the gateway").contains("升级网关"));
        assert!(why(engine::EUNSUPPORTED, "update the peer device").contains("更新到最新版"));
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

        // The account comes along only to the system host, from the app beside it.
        let account = json!({ "site": "https://s.test", "provider": "microsoft", "label": "Ada", "node": "Office-PC-1", "key": "ab" });
        let v = json!({ "network": { "ServerHost": "gw.test", "Token": "t" }, "CACertFile": "remote-ca.pem", "account": account });
        std::fs::write(&file, v.to_string()).unwrap();
        take_login(&file, &to, false).unwrap();
        let got: Value = serde_json::from_slice(&std::fs::read(to.join("remote-login.json")).unwrap()).unwrap();
        assert!(got.get("account").is_none());
        take_login(&file, &to, true).unwrap();
        let got: Value = serde_json::from_slice(&std::fs::read(to.join("remote-login.json")).unwrap()).unwrap();
        assert_eq!(got["account"], account);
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
    fn the_built_in_gateway_takes_no_copied_token() {
        let d = std::env::temp_dir().join(format!("fr-token-{}", std::process::id()));
        let (from, to) = (d.join("from"), d.join("to"));
        std::fs::create_dir_all(&from).unwrap();
        std::fs::create_dir_all(&to).unwrap();
        let file = from.join("client.json");
        let account = json!({ "site": "https://s.test", "provider": "microsoft", "label": "Ada", "node": "Office-PC-1", "key": "ab" });
        let take = |host: &str, account: Option<&Value>, beside| {
            let mut v = json!({ "network": { "ServerHost": host, "Token": "t" } });
            if let Some(a) = account {
                v["account"] = a.clone();
            }
            std::fs::write(&file, v.to_string()).unwrap();
            take_login(&file, &to, beside)
        };
        let built_in = account::DEFAULT_GATEWAY.0;
        take("gw.test", None, false).unwrap();
        let before = std::fs::read(to.join("remote-login.json")).unwrap();
        for host in [built_in.to_string(), built_in.to_uppercase(), format!(" {built_in}. ")] {
            for beside in [false, true] {
                assert_eq!(take(&host, None, beside).unwrap_err(), TOKEN_ONLY_TEXT, "{host}");
            }
            // FastPeer's own configuration, signed in with an account: its token is for another key.
            assert_eq!(take(&host, Some(&account), false).unwrap_err(), TOKEN_ONLY_TEXT);
        }
        // Turned away, it leaves the login there was.
        assert_eq!(std::fs::read(to.join("remote-login.json")).unwrap(), before);
        // The system host still takes the account's login from the app beside it.
        take(built_in, Some(&account), true).unwrap();
        assert!(!token_only(&read_login(&to.join("remote-login.json")).unwrap()));
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn an_app_beside_a_system_host_has_a_name_of_its_own() {
        assert_eq!(viewer_node("Office-PC-1"), "Office-PC-1-v");
        let long = "A".repeat(31);
        assert_eq!(viewer_node(&long).len(), 31);
        assert!(check_node(&viewer_node(&long)).is_ok());
    }

    #[test]
    fn a_computer_keeps_the_key_it_was_met_with() {
        let p = |key: [u8; 32], node: &str| Paired { key: hex(&key), node: node.into(), ..Default::default() };
        let mut b = Book { hosts: vec![p([1; 32], "NodeNumber1")], ..Default::default() };
        put(&mut b.seen, p([2; 32], "NodeNumber2"));
        put(&mut b.seen, p([3; 32], "NodeNumber1"));
        assert_eq!(b.key_of("NodeNumber1"), Some([1; 32]), "the one that people compared a code for");
        assert_eq!(b.key_of("NodeNumber2"), Some([2; 32]));
        assert_eq!(b.key_of("NodeNumber3"), None);
        // A file from before has none, and is read all the same.
        assert_eq!(serde_json::from_str::<Book>(r#"{"node":"NodeNumber1"}"#).unwrap().seen, []);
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
