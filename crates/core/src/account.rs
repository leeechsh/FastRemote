//! Signing in with an account (Microsoft by default) at the login site that FastPeer uses too.
//!
//! The browser goes to the site, which sends it back to a port on 127.0.0.1 with a code. The code is
//! bound to this login (PKCE), and is traded for the gateway token of this device: signed with its
//! key, which the gateway then checks with every login. A computer without a browser shows the
//! address, and the person types the code the site shows into this program.
//!
//! The requests go out with the system's curl, as the update check's do; a phone has none, and its
//! app sends them (`set_http`).

use ed25519_dalek::{Signer as _, SigningKey};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// A test deployment: it changes to the public domain before release.
pub const DEFAULT_SITE: &str = "https://fastremote.cslee.cc";
/// The gateway that takes the site's tokens: FastPeer's built-in one.
pub const DEFAULT_GATEWAY: (&str, u16) = ("fastpeer.cslee.cc", 27183);
/// Its CA, as FastPeer carries it (common/bootstrap.json). Public.
pub const DEFAULT_CA: &str = include_str!("gateway-ca.pem");
pub const DEFAULT_PROVIDER: &str = "microsoft";
/// What this program is to the site: the devices it can reach are FastRemote's.
pub const APP: &str = "fastremote";

const WAIT: Duration = Duration::from_secs(300);

pub type Key = [u8; 32];

/// Signs for one device key. Only the account messages below.
pub trait Signer {
    fn key(&self) -> Result<Key, String>;
    fn sign(&self, message: &[u8]) -> Result<[u8; 64], String>;
}

/// A key this process holds.
pub struct Seed(pub Key);

impl Signer for Seed {
    fn key(&self) -> Result<Key, String> {
        Ok(SigningKey::from_bytes(&self.0).verifying_key().to_bytes())
    }
    fn sign(&self, message: &[u8]) -> Result<[u8; 64], String> {
        signable(message)?;
        Ok(SigningKey::from_bytes(&self.0).sign(message).to_bytes())
    }
}

const HEADINGS: [&str; 4] = ["FastP2P login v1\n", "FastP2P logout v1\n", "FastP2P vouch v1\n", "FastP2P devices v1\n"];

/// Nothing but what the login site takes: a key that signs for another program (the Windows
/// system host's) is never made to sign a gateway login, or anything else.
pub fn signable(message: &[u8]) -> Result<(), String> {
    if message.len() > 1024 || message.contains(&0) || !HEADINGS.iter().any(|h| message.starts_with(h.as_bytes())) {
        return Err("不支持签名这条消息".into());
    }
    Ok(())
}

pub fn token_message(site: &str, code: &str, key: &str, node: &str, name: &str) -> String {
    format!("FastP2P login v1\n{site}\n{code}\n{key}\n{node}\n{name}")
}

pub fn logout_message(site: &str, key: &str, at: i64) -> String {
    format!("FastP2P logout v1\n{site}\n{key}\n{at}")
}

pub fn devices_message(site: &str, key: &str, at: i64) -> String {
    format!("FastP2P devices v1\n{site}\n{key}\n{at}")
}

pub fn vouch_message(site: &str, key: &str, other: &str, node: &str, name: &str, at: i64) -> String {
    format!("FastP2P vouch v1\n{site}\n{key}\n{other}\n{node}\n{name}\n{at}")
}

/// What the site gives a device.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Grant {
    pub space: String,
    /// Its name at the gateway: maybe not the one it asked for, if that was taken.
    pub node: String,
    /// Kept in the login file only: never logged.
    pub token: String,
    pub provider: String,
    /// The account as people know it (an address, a name).
    pub label: String,
}

impl std::fmt::Display for Grant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}（{}）", self.label, provider_name(&self.provider))
    }
}

pub fn provider_name(p: &str) -> &str {
    match p {
        "microsoft" => "Microsoft",
        "github" => "GitHub",
        "google" => "Google",
        "apple" => "Apple",
        p => p,
    }
}

/// The site's address as it signs it: https, or http on this computer for tests; no path.
pub fn site(address: &str) -> Result<String, String> {
    let a = address.trim().trim_end_matches('/');
    let rest = a.strip_prefix("https://").or_else(|| a.strip_prefix("http://").filter(|r| local(r)));
    match rest {
        Some(r) if !r.is_empty() && !r.contains(['/', '?', '#', '@', ' ']) => Ok(a.to_string()),
        _ => Err(format!("登录网站的地址无效：{address}")),
    }
}

fn local(host_port: &str) -> bool {
    let host = host_port.rsplit_once(':').map_or(host_port, |(h, _)| h);
    host == "localhost" || host == "127.0.0.1"
}

/// 8 to 31 letters, digits, `-` and `_`.
pub fn valid_node(n: &str) -> bool {
    (8..=31).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// What a person types: the code the site showed.
pub fn valid_code(c: &str) -> bool {
    (20..=200).contains(&c.len()) && c.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn valid_token(t: &str) -> bool {
    t.len() == 16 && t.bytes().all(|b| b.is_ascii_digit())
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

fn random(n: usize) -> Result<String, String> {
    let mut b = vec![0u8; n];
    getrandom::getrandom(&mut b).map_err(|e| format!("无法取得随机数：{e}"))?;
    Ok(base64url(&b))
}

fn base64url(b: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut s = String::new();
    for c in b.chunks(3) {
        let n = c.iter().enumerate().fold(0u32, |n, (i, &x)| n | (x as u32) << (16 - 8 * i));
        for i in 0..=c.len() {
            s.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    s
}

fn challenge(verifier: &str) -> String {
    base64url(&Sha256::digest(verifier.as_bytes()))
}

fn escape(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => o.push(b as char),
            _ => o.push_str(&format!("%{b:02X}")),
        }
    }
    o
}

fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut o = Vec::new();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() && b[i + 1].is_ascii_hexdigit() && b[i + 2].is_ascii_hexdigit() => {
                o.push(u8::from_str_radix(&s[i + 1..i + 3], 16).unwrap_or(b'%'));
                i += 2;
            }
            b'+' => o.push(b' '),
            c => o.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&o).into_owned()
}

/// Where the browser goes. `port` 0: no browser here, the site shows a code.
pub fn address(site: &str, provider: &str, port: u16, challenge: &str, state: &str, device: &str) -> String {
    let path = if provider.is_empty() { "/login".to_string() } else { format!("/login/{}", escape(provider)) };
    format!("{site}{path}?app={APP}&port={port}&challenge={challenge}&state={state}&device={}", escape(device))
}

/// This computer's name, as the site shows it and stores it.
pub fn device_name(name: &str) -> String {
    let n: String = name.chars().filter(|c| !c.is_control()).take(60).collect();
    match n.trim() {
        "" => "FastRemote".into(),
        n => n.into(),
    }
}

/// How the person takes part.
pub struct Login<'a> {
    pub site: &'a str,
    /// Empty: they choose on the site.
    pub provider: &'a str,
    pub device: &'a str,
    /// The name this device would like at the gateway.
    pub node: &'a str,
    /// Shows the address: opens the browser, or prints it.
    pub open: &'a dyn Fn(&str) -> Result<(), String>,
    /// No browser here: the code the site shows, as the person typed it.
    pub paste: Option<&'a dyn Fn() -> Result<String, String>>,
    /// Set when the person gives up.
    pub cancel: &'a AtomicBool,
}

pub const CANCELLED: &str = "已取消登录";

/// Signs this device (`signer`'s key) in, and returns its token.
pub fn sign_in(l: &Login, signer: &dyn Signer) -> Result<Grant, String> {
    let site = site(l.site)?;
    let key = hex(&signer.key()?);
    let (verifier, state) = (random(32)?, random(24)?);
    let device = device_name(l.device);
    let code = match l.paste {
        Some(paste) => {
            (l.open)(&address(&site, l.provider, 0, &challenge(&verifier), &state, &device))?;
            let c = paste()?;
            let c = c.trim().to_string();
            if !valid_code(&c) {
                return Err("代码不完整，请复制网页上的整段代码".into());
            }
            c
        }
        None => {
            WOKE.store(false, Relaxed);
            let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("无法等待浏览器回来：{e}"))?;
            let port = listener.local_addr().map_err(|e| e.to_string())?.port();
            (l.open)(&address(&site, l.provider, port, &challenge(&verifier), &state, &device))?;
            wait_for_code(listener, &state, l.cancel, WAIT)?
        }
    };
    if l.cancel.load(Relaxed) {
        return Err(CANCELLED.into());
    }
    let node = if valid_node(l.node) { l.node.to_string() } else { "FastRemote-device".to_string() };
    let message = token_message(&site, &code, &key, &node, &device);
    let signature = hex(&signer.sign(message.as_bytes())?);
    let body = json!({ "code": code, "verifier": verifier, "key": key, "node": node, "name": device, "signature": signature });
    let v = post(&site, "/api/token", &body)?;
    grant(&v, &v["account"])
}

fn grant(v: &Value, account: &Value) -> Result<Grant, String> {
    let s = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let g = Grant {
        space: s(&v["space"]),
        node: s(&v["node"]),
        token: s(&v["token"]),
        provider: s(&account["provider"]),
        label: s(&account["label"]),
    };
    if s(&v["app"]) != APP || !valid_node(&g.node) || !valid_token(&g.token) {
        return Err("登录网站的回答不完整，请更新 FastRemote 后重试".into());
    }
    Ok(g)
}

/// Gives `other`, a second program of this computer that is signed in by `main`, a token of its own.
pub fn vouch(site_address: &str, main: &dyn Signer, other: &dyn Signer, node: &str, device: &str) -> Result<Grant, String> {
    let site = site(site_address)?;
    let (key, other_key, device) = (hex(&main.key()?), hex(&other.key()?), device_name(device));
    timed(&site, "/api/vouch", |at| {
        let m = vouch_message(&site, &key, &other_key, node, &device, at);
        Ok(json!({
            "key": key, "signature": hex(&main.sign(m.as_bytes())?),
            "other": other_key, "otherSignature": hex(&other.sign(m.as_bytes())?),
            "node": node, "name": device, "time": at,
        }))
    })
    .and_then(|v| grant(&v, &Value::Null))
}

/// Takes the device out of its account, with the tokens vouched for by it.
pub fn sign_out(site_address: &str, signer: &dyn Signer) -> Result<(), String> {
    let site = site(site_address)?;
    let key = hex(&signer.key()?);
    timed(&site, "/api/logout", |at| {
        let m = logout_message(&site, &key, at);
        Ok(json!({ "key": key, "time": at, "signature": hex(&signer.sign(m.as_bytes())?) }))
    })
    .map(drop)
}

/// Another computer of the account, as the login site tells it: what it may be called by.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Mate {
    pub node: String,
    /// Its name for people, if it gave one.
    pub name: String,
    /// The gateway has it logged in: not that a connection to it succeeds. None: not told.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub online: Option<bool>,
}

/// The other computers of the signer's account and app (FastRemote's): the site leaves out the
/// signer's own computer and the programs that answer beside one.
pub fn devices(site_address: &str, signer: &dyn Signer) -> Result<Vec<Mate>, String> {
    let site = site(site_address)?;
    let key = hex(&signer.key()?);
    let v = timed(&site, "/api/devices", |at| {
        let m = devices_message(&site, &key, at);
        Ok(json!({ "key": key, "time": at, "signature": hex(&signer.sign(m.as_bytes())?) }))
    })?;
    serde_json::from_value(v["devices"].clone()).map_err(|_| "登录网站的回答看不懂，请更新 FastRemote".to_string())
}

/// A signed request with the time in it: once more with the site's time if this clock is off.
fn timed(site: &str, path: &str, body: impl Fn(i64) -> Result<Value, String>) -> Result<Value, String> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    match post(site, path, &body(now)?) {
        Err(e) if e.starts_with(WRONG_TIME) => {
            let at = e[WRONG_TIME.len()..].parse().map_err(|_| refusal("wrong_time"))?;
            post(site, path, &body(at)?)
        }
        r => r,
    }
}

const WRONG_TIME: &str = "wrong_time ";

fn refusal(why: &str) -> String {
    match why {
        "invalid_grant" => "授权码已失效，请重新登录",
        "invalid_request" => "登录网站拒绝了请求，请更新 FastRemote 后重试",
        "signed_out" => "账号已退出登录，请重新登录",
        "too_many_devices" => "这个账号的设备已达上限，请先在其他设备上退出登录",
        "account_off" => "这个账号已被停用",
        "wrong_time" => "本机时间不准，请校准后重试",
        "slow_down" => "请求太频繁，请稍后重试",
        "server_error" => "登录网站出错，请稍后重试",
        _ => return format!("登录网站拒绝了请求（{why}）"),
    }
    .into()
}

fn curl() -> Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let system = std::env::var_os("SystemRoot")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| "C:\\Windows".into())
            .join("System32\\curl.exe");
        let mut c = Command::new(if system.exists() { system.into_os_string() } else { "curl.exe".into() });
        // CREATE_NO_WINDOW: no console window flashing up.
        c.creation_flags(0x0800_0000);
        // Schannel's certificate revocation check fails behind many proxies and firewalls.
        c.arg("--ssl-no-revoke");
        c
    }
    #[cfg(target_os = "macos")]
    return Command::new("/usr/bin/curl");
    #[cfg(not(any(windows, target_os = "macos")))]
    Command::new("curl")
}

/// Sends a JSON request (address, body), and returns the HTTP status and the answer.
type Http = Box<dyn Fn(&str, &str) -> Result<(u16, String), String> + Send + Sync>;
static HTTP: OnceLock<Http> = OnceLock::new();

/// A phone's app sends the requests, with what its system has for it. It must not log them.
pub fn set_http(f: Http) {
    let _ = HTTP.set(f);
}

fn send(address: &str, body: &str) -> Result<(u16, String), String> {
    if let Some(http) = HTTP.get() {
        return http(address, body);
    }
    let mut child = curl()
        .args(["--silent", "--show-error", "--max-time", "30", "--noproxy", "localhost,127.0.0.1"])
        .args(["--header", "Content-Type: application/json", "--user-agent", "FastRemote"])
        // The body holds the code and signatures: through the pipe, not the command line.
        .args(["--data-binary", "@-", "--write-out", "\n%{http_code}"])
        .arg(address)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("运行 curl 失败：{e}"))?;
    let _ = child.stdin.take().map(|mut i| i.write_all(body.as_bytes()));
    let out = child.wait_with_output().map_err(|e| format!("运行 curl 失败：{e}"))?;
    let text = String::from_utf8_lossy(&out.stdout);
    let (answer, status) = text.rsplit_once('\n').unwrap_or(("", &text));
    let status: u16 = status.trim().parse().unwrap_or(0);
    if !out.status.success() || status == 0 {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok((status, answer.to_string()))
}

/// The answer of a JSON request: 200, or the site's reason in words.
fn post(site: &str, path: &str, body: &Value) -> Result<Value, String> {
    let (status, answer) = send(&format!("{site}{path}"), &body.to_string()).map_err(|e| format!("连不上登录网站（{e}）"))?;
    let v: Value = serde_json::from_str(&answer).unwrap_or(Value::Null);
    match (status, v["error"].as_str()) {
        (200, None) => Ok(v),
        (_, Some("wrong_time")) if v["time"].is_i64() => Err(format!("{WRONG_TIME}{}", v["time"])),
        (_, Some(why)) => Err(refusal(why)),
        (s, None) => Err(format!("登录网站出错（HTTP {s}），请稍后重试")),
    }
}

// ---- the browser coming back ------------------------------------------------------

static WOKE: AtomicBool = AtomicBool::new(false);

/// The phone's app was asleep, for the person to look up a code in another one, say: a login that
/// waits for the browser listens anew, since the system may have taken its port away.
pub fn woke() {
    WOKE.store(true, Relaxed);
}

/// The code from the browser that comes back with `state`. Other requests are answered and
/// forgotten: they are no part of this login.
fn wait_for_code(mut listener: TcpListener, state: &str, cancel: &AtomicBool, wait: Duration) -> Result<String, String> {
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let end = Instant::now() + wait;
    loop {
        if cancel.load(Relaxed) {
            return Err(CANCELLED.into());
        }
        if Instant::now() >= end {
            return Err("登录超时，请重新登录".into());
        }
        if WOKE.swap(false, Relaxed) {
            drop(listener);
            listener = TcpListener::bind(("127.0.0.1", port)).map_err(|e| format!("无法等待浏览器回来：{e}"))?;
            listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        }
        match listener.accept() {
            Ok((c, _)) => {
                if let Some(r) = callback(c, state) {
                    return r;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => return Err(format!("无法等待浏览器回来：{e}")),
        }
    }
}

/// None: not the browser of this login.
fn callback(mut c: TcpStream, state: &str) -> Option<Result<String, String>> {
    let _ = c.set_nonblocking(false);
    let _ = c.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = c.set_write_timeout(Some(Duration::from_secs(5)));
    let mut head = Vec::new();
    let mut b = [0u8; 1024];
    while !head.windows(4).any(|w| w == b"\r\n\r\n") && head.len() < 8192 {
        match c.read(&mut b) {
            Ok(0) | Err(_) => break,
            Ok(n) => head.extend_from_slice(&b[..n]),
        }
    }
    let head = String::from_utf8_lossy(&head);
    let target = head.lines().next().and_then(|l| l.strip_prefix("GET ")).and_then(|l| l.split(' ').next()).unwrap_or("");
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if path != "/callback" {
        page(&mut c, 404, "找不到这个页面。");
        return None;
    }
    let get = |k: &str| query.split('&').filter_map(|p| p.split_once('=')).find(|(n, _)| *n == k).map(|(_, v)| unescape(v));
    if get("state").as_deref() != Some(state) {
        page(&mut c, 400, "这不是 FastRemote 正在等待的登录。请回到 FastRemote 重新登录。");
        return None;
    }
    // Shown before FastRemote goes on, so that it reaches the browser.
    Some(match (get("code"), get("error")) {
        (Some(code), None) if valid_code(&code) => {
            page(&mut c, 200, "登录完成，可以关闭这个页面，回到 FastRemote。");
            Ok(code)
        }
        (_, Some(e)) if e == "access_denied" => {
            page(&mut c, 200, "已取消登录。可以关闭这个页面。");
            Err(CANCELLED.into())
        }
        _ => {
            page(&mut c, 400, "登录没有完成。请回到 FastRemote 重新登录。");
            Err("登录没有完成，请重新登录".into())
        }
    })
}

fn page(c: &mut TcpStream, status: u16, text: &str) {
    let body = format!(
        "<!doctype html><meta charset=utf-8><meta name=viewport content=\"width=device-width\"><title>FastRemote</title>\
         <body style=\"font:16px system-ui,sans-serif;margin:3em auto;max-width:32em;padding:0 1em\"><p>{text}</p>"
    );
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        _ => "Not Found",
    };
    let _ = write!(
        c,
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\n\
         Content-Security-Policy: default-src 'none'; style-src 'unsafe-inline'\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = c.flush();
}

/// Opens the default browser.
pub fn open_browser(address: &str) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    let mut c = Command::new("/usr/bin/open");
    #[cfg(windows)]
    let mut c = {
        let mut c = Command::new("rundll32");
        c.arg("url.dll,FileProtocolHandler");
        c
    };
    #[cfg(not(any(windows, target_os = "macos")))]
    let mut c = Command::new("xdg-open");
    c.arg(address).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    match c.status() {
        Ok(s) if s.success() || cfg!(windows) => Ok(()),
        _ => Err("无法打开浏览器".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn encodings() {
        assert_eq!(base64url(b""), "");
        assert_eq!(base64url(b"f"), "Zg");
        assert_eq!(base64url(b"fo"), "Zm8");
        assert_eq!(base64url(b"foo"), "Zm9v");
        assert_eq!(base64url(&[0xfb, 0xff]), "-_8");
        // As Python's hashlib and base64 make it.
        assert_eq!(challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWXOEjXk"), "ixTXRNjcs2t268cvWnWX5VszIOQVHn11amyq8l3uFfA");
        assert_eq!(random(32).unwrap().len(), 43);
        assert_eq!(escape("Jane's Mac 电脑"), "Jane%27s%20Mac%20%E7%94%B5%E8%84%91");
        assert_eq!(unescape("a%20b+c%E7%94%B5%2"), "a b c电%2");
        assert_eq!(unescape("%电%zz"), "%电%zz");
    }

    #[test]
    fn sites_and_names() {
        assert_eq!(site("https://login.example/").unwrap(), "https://login.example");
        assert_eq!(site("http://localhost:8080").unwrap(), "http://localhost:8080");
        for bad in ["http://login.example", "https://login.example/x", "https://a@login.example", "ftp://x", "https://"] {
            assert!(site(bad).is_err(), "{bad}");
        }
        assert!(valid_node("Office-PC-1") && !valid_node("short") && !valid_node("has space"));
        assert_eq!(device_name(" \n"), "FastRemote");
        assert_eq!(device_name("书房\u{7}电脑"), "书房电脑");
        let a = address("https://s.example", "microsoft", 4711, "C", "S", "书房");
        assert_eq!(a, "https://s.example/login/microsoft?app=fastremote&port=4711&challenge=C&state=S&device=%E4%B9%A6%E6%88%BF");
        assert!(address("https://s.example", "", 0, "C", "S", "x").starts_with("https://s.example/login?app=fastremote&port=0&"));
    }

    #[test]
    fn only_account_messages_are_signed() {
        let s = Seed([7; 32]);
        let m = token_message("https://s.example", "code", &hex(&s.key().unwrap()), "Office-PC-1", "书房");
        let sig = s.sign(m.as_bytes()).unwrap();
        let k = ed25519_dalek::VerifyingKey::from_bytes(&s.key().unwrap()).unwrap();
        assert!(k.verify_strict(m.as_bytes(), &ed25519_dalek::Signature::from_bytes(&sig)).is_ok());
        assert!(s.sign(logout_message("https://s.example", "k", 1).as_bytes()).is_ok());
        assert!(s.sign(vouch_message("https://s.example", "k", "o", "n", "d", 1).as_bytes()).is_ok());
        for bad in [&b"FastPeer enrollment v2\n"[..], b"hello", b"FastP2P login v1\n\0", &[b'F'; 2000]] {
            assert!(s.sign(bad).is_err());
        }
    }

    fn get(port: u16, path: &str) -> String {
        let mut c = TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(c, "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").unwrap();
        let mut s = String::new();
        let _ = c.read_to_string(&mut s);
        s
    }

    fn waiting() -> (u16, std::thread::JoinHandle<Result<String, String>>, Arc<AtomicBool>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let cancel = Arc::new(AtomicBool::new(false));
        let c = cancel.clone();
        (port, std::thread::spawn(move || wait_for_code(l, "the-state-0123456789", &c, Duration::from_secs(10))), cancel)
    }

    #[test]
    fn the_browser_comes_back() {
        let code = "abcdefghijklmnopqrstuvwxyz012345";
        let (port, t, _) = waiting();
        assert!(get(port, "/favicon.ico").starts_with("HTTP/1.1 404"));
        assert!(get(port, &format!("/callback?code={code}&state=another-state-000")).starts_with("HTTP/1.1 400"));
        let r = get(port, &format!("/callback?code={code}&state=the-state-0123456789"));
        assert!(r.starts_with("HTTP/1.1 200") && r.contains("登录完成") && r.contains("no-store"), "{r}");
        assert_eq!(t.join().unwrap(), Ok(code.into()));

        let (port, t, _) = waiting();
        assert!(get(port, "/callback?error=access_denied&state=the-state-0123456789").contains("已取消"));
        assert_eq!(t.join().unwrap(), Err(CANCELLED.into()));

        let (port, t, _) = waiting();
        woke();
        std::thread::sleep(Duration::from_millis(300));
        assert!(get(port, &format!("/callback?code={code}&state=the-state-0123456789")).starts_with("HTTP/1.1 200"));
        assert_eq!(t.join().unwrap(), Ok(code.into()));

        let (_, t, cancel) = waiting();
        cancel.store(true, Relaxed);
        assert_eq!(t.join().unwrap(), Err(CANCELLED.into()));
    }

    #[test]
    fn answers_are_checked() {
        let ok = json!({ "space": "s", "app": "fastremote", "node": "Office-PC-1", "token": "4815162342108000" });
        let account = json!({ "provider": "microsoft", "label": "Ada" });
        let g = grant(&ok, &account).unwrap();
        assert_eq!((g.node.as_str(), g.to_string().as_str()), ("Office-PC-1", "Ada（Microsoft）"));
        for (k, v) in [("app", "fastpeer"), ("token", "12"), ("node", "x")] {
            let mut bad = ok.clone();
            bad[k] = v.into();
            assert!(grant(&bad, &account).is_err(), "{k}");
        }
    }
}
