//! 首页 on a phone: the account it is signed in with, the computers of that account and those it is
//! paired with (`uulan_core::remote`). A computer picked there is connected to like any other, at the
//! address `fastpeer:NODE` (`uulan_net_connect`). The C side is in include/fastremote_mobile.h.
//!
//! What takes its time (the login site, the person at the other computer) blocks here: the app calls
//! it from a thread of its own.

use crate::{c_string, str_arg};
use serde_json::{json, Value};
use std::ffi::{c_char, c_void};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use uulan_core::config::{SavedHost, SCHEME};
use uulan_core::remote::{self, PairStep};
use uulan_core::{account, engine};

type HttpCb = extern "C" fn(address: *const c_char, body: *const c_char, reply: *mut c_void);
type OpenCb = extern "C" fn(ctx: *mut c_void, address: *const c_char);
type StepCb = extern "C" fn(ctx: *mut c_void, step: u32, wrong: u32);

pub(crate) const STEP_CALLING: u32 = 0;
pub(crate) const STEP_TYPE_CODE: u32 = 1;
pub(crate) const STEP_WAITING: u32 = 2;

type Reply = Option<Result<(u16, String), String>>;

static SIGNING_IN: Mutex<Option<Arc<AtomicBool>>> = Mutex::new(None);
static PAIRING: Mutex<Option<Sender<String>>> = Mutex::new(None);

/// Whether this build knows 设备码 (外网直连).
#[no_mangle]
pub extern "C" fn fastremote_codes() -> bool {
    cfg!(feature = "p2p")
}

fn error(r: Result<(), String>) -> *mut c_char {
    r.map_or_else(|e| c_string(&e), |()| std::ptr::null_mut())
}

#[no_mangle]
pub unsafe extern "C" fn fastremote_init(dir: *const c_char, device_name: *const c_char, http: HttpCb) {
    let dir = PathBuf::from(str_arg(dir));
    let _ = std::fs::create_dir_all(&dir);
    remote::set_dir(dir);
    remote::set_device_name(&str_arg(device_name));
    account::set_http(Box::new(move |address, body| {
        let (address, body) = (c_string(address), c_string(body));
        let mut reply: Reply = None;
        http(address, body, (&mut reply as *mut Reply).cast());
        crate::uulan_free_string(address);
        crate::uulan_free_string(body);
        reply.unwrap_or_else(|| Err("没有回答".into()))
    }));
}

#[no_mangle]
pub unsafe extern "C" fn fastremote_http_answer(reply: *mut c_void, status: u16, text: *const c_char) {
    let text = str_arg(text);
    *reply.cast::<Reply>() = Some(if status == 0 { Err(text) } else { Ok((status, text)) });
}

fn home(hosts: &str) -> Value {
    let hosts: Vec<SavedHost> = serde_json::from_str(hosts).unwrap_or_default();
    let (book, account, login) = (remote::book(), remote::account_info(), remote::status());
    let new_keys = remote::new_keys();
    let devices: Vec<Value> = remote::my_devices(&book, &remote::mates(), &hosts, &[&book.node])
        .into_iter()
        .map(|d| {
            json!({
                "node": d.node,
                "addr": format!("{SCHEME}{}", d.node),
                "name": d.name,
                "paired": d.paired,
                "mate": d.mate,
                "online": d.online,
                "new_key": new_keys.contains(&d.node),
                "saved": d.saved,
            })
        })
        .collect();
    json!({
        "unavailable": engine::available().err(),
        "account": account.as_ref().map(|a| json!({
            "label": if a.label.is_empty() { a.who() } else { a.label.clone() },
            "provider": account::provider_name(&a.provider),
        })),
        "node": book.node,
        "online": login.online,
        "running": login.running,
        "failed": login.error.is_some(),
        "status": login.text(),
        "devices": devices,
        "paired": book.hosts.iter().map(|p| json!({ "node": p.node, "name": p.name })).collect::<Vec<_>>(),
    })
}

#[no_mangle]
pub unsafe extern "C" fn fastremote_home(hosts: *const c_char) -> *mut c_char {
    c_string(&home(&str_arg(hosts)).to_string())
}

fn sign_in(open: &dyn Fn(&str) -> Result<(), String>) -> Result<(), String> {
    let cancel = Arc::new(AtomicBool::new(false));
    if let Some(before) = SIGNING_IN.lock().unwrap().replace(cancel.clone()) {
        before.store(true, Relaxed);
    }
    let r = remote::sign_in(account::DEFAULT_PROVIDER, open, None, &cancel, None);
    SIGNING_IN.lock().unwrap().take_if(|c| Arc::ptr_eq(c, &cancel));
    r.map(drop).map_err(|e| if e == account::CANCELLED { String::new() } else { e })
}

#[no_mangle]
pub extern "C" fn fastremote_sign_in(ctx: *mut c_void, open: OpenCb) -> *mut c_char {
    error(sign_in(&|address| {
        let a = c_string(address);
        open(ctx, a);
        unsafe { crate::uulan_free_string(a) };
        Ok(())
    }))
}

#[no_mangle]
pub extern "C" fn fastremote_sign_in_cancel() {
    if let Some(c) = SIGNING_IN.lock().unwrap().take() {
        c.store(true, Relaxed);
    }
}

#[no_mangle]
pub extern "C" fn fastremote_sign_out() -> *mut c_char {
    error(remote::sign_out(None))
}

#[no_mangle]
pub extern "C" fn fastremote_refresh() -> *mut c_char {
    error(remote::refresh_mates(None).map(drop))
}

#[no_mangle]
pub extern "C" fn fastremote_warm_up(wait_ms: u32) {
    if remote::gateway().is_some() {
        remote::warm_up(Duration::from_millis(wait_ms.into()));
    }
}

#[no_mangle]
pub extern "C" fn fastremote_rest() {
    remote::rest();
}

#[no_mangle]
pub extern "C" fn fastremote_woke() {
    account::woke();
}

/// What was typed as a device's name: with or without `fastpeer:`.
fn node(typed: &str) -> Value {
    let typed = typed.trim();
    match remote::check_node(remote::node_of(typed).unwrap_or(typed)) {
        Ok(n) => json!({ "node": n, "addr": format!("{SCHEME}{n}") }),
        Err(e) => json!({ "error": e }),
    }
}

#[no_mangle]
pub unsafe extern "C" fn fastremote_node(typed: *const c_char) -> *mut c_char {
    c_string(&node(&str_arg(typed)).to_string())
}

#[no_mangle]
pub unsafe extern "C" fn fastremote_trust_new_key(node: *const c_char) -> *mut c_char {
    error(remote::trust_new_key(&str_arg(node)))
}

#[no_mangle]
pub unsafe extern "C" fn fastremote_unpair(node: *const c_char) -> *mut c_char {
    let node = str_arg(node);
    error(remote::update_book(|b| b.hosts.retain(|p| p.node != node)))
}

#[no_mangle]
pub unsafe extern "C" fn fastremote_needs_pairing(node: *const c_char) -> bool {
    remote::needs_pairing(&str_arg(node))
}

#[no_mangle]
pub unsafe extern "C" fn fastremote_pair(node: *const c_char, ctx: *mut c_void, on_step: StepCb) -> *mut c_char {
    let (typed, codes) = channel();
    // One at a time: the one before is given up.
    *PAIRING.lock().unwrap() = Some(typed);
    let r = remote::pair(
        &str_arg(node),
        |s| match s {
            PairStep::Calling => on_step(ctx, STEP_CALLING, 0),
            PairStep::TypeCode(wrong) => on_step(ctx, STEP_TYPE_CODE, wrong.into()),
            PairStep::Waiting => on_step(ctx, STEP_WAITING, 0),
        },
        codes,
    );
    error(r)
}

#[no_mangle]
pub unsafe extern "C" fn fastremote_pair_code(code: *const c_char) {
    if let Some(p) = &*PAIRING.lock().unwrap() {
        let _ = p.send(str_arg(code));
    }
}

#[no_mangle]
pub extern "C" fn fastremote_pair_cancel() {
    PAIRING.lock().unwrap().take();
}

// (Not on Windows: a key is encrypted there, and these write one as phones keep it.)
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::sync::atomic::AtomicUsize;

    /// The login site, as the app's HTTP callback has it.
    extern "C" fn site(address: *const c_char, body: *const c_char, reply: *mut c_void) {
        static ASKED: AtomicUsize = AtomicUsize::new(0);
        let (address, body) = (str_arg(address), str_arg(body));
        let body: Value = serde_json::from_str(&body).unwrap();
        let answer = match address.strip_prefix(account::DEFAULT_SITE).unwrap() {
            "/api/token" => {
                assert_eq!(body["name"], "iPhone");
                json!({ "space": "s", "app": "fastremote", "node": body["node"], "token": "4815162342108000",
                        "account": { "provider": "microsoft", "label": "ada@example.com" } })
            }
            // The first time, this phone's clock is said to be off.
            "/api/devices" if ASKED.fetch_add(1, Relaxed) == 0 => json!({ "error": "wrong_time", "time": 1_700_000_000 }),
            "/api/devices" => {
                assert_eq!(body["time"], 1_700_000_000);
                json!({ "devices": [{ "node": "Office-PC-1", "name": "办公室", "online": true }, { "node": "phone_iPad-abcdef", "name": "iPad" }] })
            }
            "/api/logout" => json!({}),
            other => panic!("{other}"),
        };
        let status = if answer["error"].is_string() { 400 } else { 200 };
        let text = CString::new(answer.to_string()).unwrap();
        unsafe { fastremote_http_answer(reply, status, text.as_ptr()) };
    }
    use std::ffi::CString;

    fn browser(address: &str) {
        let query = address.split_once('?').unwrap().1;
        let get = |k: &str| query.split('&').find_map(|p| p.strip_prefix(k)?.strip_prefix('=')).unwrap().to_string();
        let mut c = std::net::TcpStream::connect(("127.0.0.1", get("port").parse::<u16>().unwrap())).unwrap();
        write!(c, "GET /callback?code=abcdefghijklmnopqrstuvwxyz012345&state={} HTTP/1.1\r\n\r\n", get("state")).unwrap();
        c.read_to_end(&mut Vec::new()).unwrap();
    }

    #[test]
    fn from_signing_in_to_signing_out() {
        let dir = std::env::temp_dir().join(format!("fr-home-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // (Made by the engine otherwise.)
        std::fs::write(dir.join("remote-key"), [7u8; 32]).unwrap();
        let (d, name) = (CString::new(dir.to_str().unwrap()).unwrap(), CString::new("iPhone").unwrap());
        unsafe { fastremote_init(d.as_ptr(), name.as_ptr(), site) };

        assert_eq!(home("")["account"], Value::Null);
        assert_eq!(home("")["devices"], json!([]));

        let given_up = sign_in(&|_| {
            fastremote_sign_in_cancel();
            Ok(())
        });
        assert_eq!(given_up, Err(String::new()));
        assert_eq!(home("")["account"], Value::Null);

        sign_in(&|address| {
            let a = address.to_string();
            std::thread::spawn(move || browser(&a));
            Ok(())
        })
        .unwrap();
        let hosts = r#"[{"addr":"fastpeer:Office-PC-1","port":47800,"password":"pw","os":1},{"addr":"192.0.2.4","port":47800}]"#;
        assert_eq!(home("")["account"], json!({ "label": "ada@example.com", "provider": "Microsoft" }));
        remote::refresh_mates(None).unwrap();
        let h = home(hosts);
        let d = h["devices"].as_array().unwrap();
        assert_eq!(d.len(), 1, "neither the other phone nor what is on the local network: {h}");
        assert_eq!((&d[0]["name"], &d[0]["addr"], &d[0]["mate"], &d[0]["saved"]["password"]), (&json!("办公室"), &json!("fastpeer:Office-PC-1"), &json!(true), &json!("pw")));
        assert_eq!(d[0]["online"], true);
        assert!(!std::fs::read_to_string(dir.join("remote-devices.json")).unwrap().contains("online"), "soon out of date");
        assert!(!h.to_string().contains("4815162342108000"), "the token stays here");
        assert!(!remote::needs_pairing("Office-PC-1"));

        remote::sign_out(None).unwrap();
        assert_eq!(home("")["account"], Value::Null);
        assert!(!dir.join("remote-login.json").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn what_was_typed() {
        assert_eq!(node(" FastPeer:Office-PC-1 "), json!({ "node": "Office-PC-1", "addr": "fastpeer:Office-PC-1" }));
        assert_eq!(node("Office-PC-1")["node"], "Office-PC-1");
        assert!(node("pc")["error"].is_string());
    }
}
