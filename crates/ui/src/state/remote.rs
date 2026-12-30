//! Remote connections (FastPeer): the login, pairing with a computer to control, and this computer
//! as one that paired devices can control.

use super::*;
use std::sync::mpsc::{channel, Sender};
use std::time::Instant;
pub use uulan_core::remote::Mine;
use uulan_core::remote::{self, AccountInfo, Book, HostState, PairStep, Status};

/// What the pages show, read once a second (state files, the engine, on Windows the service).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RemoteView {
    /// This build has the engine: otherwise nothing of this is shown.
    pub available: bool,
    pub gateway: Option<String>,
    /// An earlier version logged in to the built-in gateway with a token: that has ended.
    pub token_ended: bool,
    /// Signed in with an account (otherwise a FastPeer configuration, if `gateway`).
    pub account: Option<AccountInfo>,
    pub book: Book,
    /// This process's login (a viewer logs in when it first connects).
    pub login: Status,
    pub host: HostState,
    /// The other computers of the account, as the login site last told.
    pub mates: Vec<uulan_core::account::Mate>,
    /// Those that came with another key than before: the person has to say that it is all right.
    pub new_keys: Vec<String>,
}

/// How often the login site is asked again which computers the account has and which are online:
/// with the window in front, and otherwise.
const MATES_AGAIN: Duration = Duration::from_secs(15);
const MATES_AGAIN_BEHIND: Duration = Duration::from_secs(60);

/// Pairing with a computer to control; it is connected to right after.
pub struct Pairing {
    /// Tells it from one given up before.
    pub(super) id: u64,
    pub node: String,
    pub step: PairStep,
    typed: Sender<String>,
    target: (String, u16),
    password: String,
    replaces: Option<(String, u16)>,
}

/// The node in what a host says of its viewer ("name（fastpeer:NODE） · …"): of the computer, not
/// of the name its app logs in with beside a system host.
pub(super) fn peer_node(status: &str) -> Option<String> {
    let (_, rest) = status.split_once(SCHEME)?;
    let node = rest.split('）').next()?;
    Some(node.strip_suffix("-v").unwrap_or(node).to_string())
}

impl AppState {
    fn read_remote(host: Option<&Arc<dyn HostBackend>>) -> RemoteView {
        RemoteView {
            available: true,
            gateway: remote::gateway(),
            token_ended: remote::token_login_ended(),
            account: remote::account_info(),
            book: remote::book(),
            login: remote::status(),
            host: host.map(|h| h.remote_state()).unwrap_or_default(),
            mates: remote::mates(),
            new_keys: remote::new_keys(),
        }
    }

    /// Asks the login site for the account's computers: at once after a sign-in, then now and then.
    fn watch_mates(host: Option<Arc<dyn HostBackend>>, kick: Arc<AtomicBool>, in_front: Arc<AtomicBool>) {
        let _ = std::thread::Builder::new().name("account-devices".into()).spawn(move || {
            let (mut asked, mut failed): (Option<(String, Instant)>, Option<String>) = (None, None);
            loop {
                let key = remote::account_info().map(|a| a.key);
                let again = if in_front.load(Relaxed) { MATES_AGAIN } else { MATES_AGAIN_BEHIND };
                let due = match (&key, &asked) {
                    (None, _) => false,
                    (Some(k), Some((was, at))) => k != was || at.elapsed() >= again,
                    (Some(_), None) => true,
                };
                if let (true, Some(k)) = (due, key) {
                    let signer = host.as_ref().and_then(|h| h.host_signer());
                    match remote::refresh_mates(signer.as_deref()) {
                        Ok(_) => {
                            failed = None;
                            kick.store(true, Relaxed);
                        }
                        Err(e) if failed.as_ref() != Some(&e) => {
                            eprintln!("remote: the account's devices: {e}");
                            failed = Some(e);
                        }
                        Err(_) => {}
                    }
                    asked = Some((k, Instant::now()));
                }
                std::thread::sleep(Duration::from_secs(2));
            }
        });
    }

    pub(super) fn watch_remote(&mut self) {
        remote::set_device_name(&self.platform.device_name);
        if uulan_core::engine::available().is_err() {
            return;
        }
        self.page = Page::Home;
        let (host, tx, kick) = (self.host(), self.tx.clone(), self.remote_kick.clone());
        Self::watch_mates(host.clone(), kick.clone(), self.in_front.clone());
        let _ = std::thread::Builder::new().name("remote-state".into()).spawn(move || {
            let mut last = RemoteView::default();
            loop {
                let now = Self::read_remote(host.as_ref());
                if now != last {
                    last = now.clone();
                    if tx.unbounded_send(Msg::Remote(now)).is_err() {
                        return;
                    }
                }
                for _ in 0..10 {
                    if kick.swap(false, Relaxed) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        });
    }

    /// Someone asks to be paired: the window comes up with the code, on whatever page.
    pub(super) fn remote_changed(&mut self, now: RemoteView, cx: &mut Context<Self>) {
        let id = |v: &RemoteView| v.host.request.as_ref().map(|r| r.id);
        let asked = id(&now).is_some() && id(&now) != id(&self.remote);
        self.remote = now;
        if asked {
            let state = cx.entity();
            cx.defer(move |cx| crate::view::open_main_window(&state, cx));
        }
    }

    /// Changes something kept about remote connections; the pages show it once read again.
    fn change_remote(&mut self, r: Result<(), String>, cx: &mut Context<Self>) {
        self.remote_error = r.err();
        self.remote_kick.store(true, Relaxed);
        cx.notify();
    }

    /// Before connecting to `node`: false when it has to be paired with first, which begins here.
    pub(super) fn pair_first(
        &mut self,
        node: &str,
        (addr, port): (&str, u16),
        password: &str,
        replaces: &Option<(String, u16)>,
        cx: &mut Context<Self>,
    ) -> bool {
        let ready = uulan_core::engine::available().and_then(|()| remote::check_node(node).map(|_| ()).map_err(String::from));
        if let Err(why) = ready {
            self.set_message(true, why);
            return false;
        }
        if !remote::needs_pairing(node) {
            return true;
        }
        if self.pairing.is_some() {
            return false;
        }
        let (typed, codes) = channel();
        let id = self.next_session;
        self.next_session += 1;
        let (tx, n) = (self.tx.clone(), node.to_string());
        let spawned = std::thread::Builder::new().name("pair".into()).spawn(move || {
            let step = |s| {
                let _ = tx.unbounded_send(Msg::PairStep(id, s));
            };
            let r = remote::pair(&n, step, codes);
            let _ = tx.unbounded_send(Msg::Paired(id, r));
        });
        self.message = None;
        match spawned {
            Ok(_) => {
                self.pairing = Some(Pairing {
                    id,
                    node: node.into(),
                    step: PairStep::Calling,
                    typed,
                    target: (addr.into(), port),
                    password: password.into(),
                    replaces: replaces.clone(),
                })
            }
            Err(e) => self.set_message(true, format!("无法开始配对：{e}")),
        }
        cx.notify();
        false
    }

    /// For the UI preview.
    pub fn show_pairing(&mut self, node: &str, step: PairStep) {
        let (typed, _) = channel();
        self.pairing = Some(Pairing { id: 0, node: node.into(), step, typed, target: Default::default(), password: String::new(), replaces: None });
    }

    /// The code typed for the pairing that is going on.
    pub fn type_code(&mut self, code: &str) {
        if let Some(p) = &self.pairing {
            let _ = p.typed.send(code.into());
        }
    }

    pub fn cancel_pairing(&mut self) {
        self.pairing = None;
    }

    pub(super) fn paired(&mut self, id: u64, r: Result<(), String>, cx: &mut Context<Self>) {
        // Another, or none: the person gave up on this one, and knows how it ended.
        let Some(p) = self.pairing.take_if(|p| p.id == id) else { return };
        match r {
            Ok(()) => self.connect(p.target, &p.password, p.replaces, cx),
            Err(why) => self.set_message(true, why),
        }
        self.remote_kick.store(true, Relaxed);
    }

    // ---- login ----

    pub fn remote_login(&mut self, file: &std::path::Path, cx: &mut Context<Self>) {
        let r = remote::import_login(file);
        if r.is_ok() {
            // Says right away whether it works.
            let kick = self.remote_kick.clone();
            let _ = std::thread::Builder::new().name("remote-login".into()).spawn(move || {
                remote::warm_up(Duration::from_secs(20));
                kick.store(true, Relaxed);
            });
        }
        self.change_remote(r, cx);
    }

    /// Signs in with an account in the browser (`provider`: empty to choose there). The page that
    /// opens says what to do; this computer waits for it to come back.
    pub fn remote_sign_in(&mut self, provider: &str, cx: &mut Context<Self>) {
        if self.signing_in.is_some() {
            return;
        }
        let id = self.next_session;
        self.next_session += 1;
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, give_up, provider, host) = (self.tx.clone(), cancel.clone(), provider.to_string(), self.host());
        let spawned = std::thread::Builder::new().name("sign-in".into()).spawn(move || {
            let signer = host.and_then(|h| h.host_signer());
            let r = remote::sign_in(&provider, &uulan_core::account::open_browser, None, &give_up, signer.as_deref());
            if r.is_ok() {
                // Says right away whether it works.
                remote::warm_up(Duration::ZERO);
            }
            let _ = tx.unbounded_send(Msg::SignedIn(id, r));
        });
        match spawned {
            Ok(_) => {
                self.signing_in = Some((id, cancel));
                (self.remote_error, self.remote_note) = (None, Some("已在浏览器中打开登录页面，完成后回到这里".into()));
            }
            Err(e) => self.remote_error = Some(format!("无法开始登录：{e}")),
        }
        cx.notify();
    }

    pub fn cancel_sign_in(&mut self, cx: &mut Context<Self>) {
        if let Some((_, cancel)) = self.signing_in.take() {
            cancel.store(true, Relaxed);
        }
        self.remote_note = None;
        cx.notify();
    }

    pub(super) fn signed_in(&mut self, id: u64, r: Result<AccountInfo, String>, cx: &mut Context<Self>) {
        // Given up: the person knows.
        if self.signing_in.take_if(|(i, _)| *i == id).is_none() {
            return;
        }
        self.remote_note = r.as_ref().ok().map(|a| format!("已登录 {}", a.who()));
        self.apply_remote();
        self.change_remote(r.map(drop).map_err(|e| if e == uulan_core::account::CANCELLED { String::new() } else { e }), cx);
        if self.remote_error.as_deref() == Some("") {
            self.remote_error = None;
        }
    }

    /// Takes this computer out of its account (or forgets the FastPeer configuration). The login
    /// site may be slow: in the background.
    pub fn remote_logout(&mut self, cx: &mut Context<Self>) {
        if remote::account_info().is_none() {
            self.remote_note = None;
            return self.change_remote(remote::remove_login(), cx);
        }
        let (tx, host, id) = (self.tx.clone(), self.host(), self.next_session);
        self.next_session += 1;
        self.remote_note = Some("正在退出登录…".into());
        let _ = std::thread::Builder::new().name("sign-out".into()).spawn(move || {
            let signer = host.and_then(|h| h.host_signer());
            let r = remote::sign_out(signer.as_deref());
            let _ = tx.unbounded_send(Msg::SignedOut(id, r));
        });
        cx.notify();
    }

    pub(super) fn signed_out(&mut self, r: Result<(), String>, cx: &mut Context<Self>) {
        self.remote_note = r.is_ok().then(|| "已退出登录".into());
        self.change_remote(r, cx);
    }

    /// This computer's name at the gateway. Err: what is wrong with it.
    pub fn set_remote_node(&mut self, name: &str, cx: &mut Context<Self>) -> Result<(), &'static str> {
        if remote::account_info().is_some() {
            return Err("登录账号时，设备名由账号登记，不能改。要改名，先退出登录");
        }
        let name = remote::check_node(name)?.to_string();
        self.change_remote(remote::update_book(|b| b.node = name), cx);
        Ok(())
    }

    /// No longer to be controlled from here without pairing again.
    pub fn unpair_host(&mut self, node: &str, cx: &mut Context<Self>) {
        self.stop_session(&format!("{SCHEME}{node}"), DEFAULT_PORT);
        self.change_remote(remote::update_book(|b| b.hosts.retain(|p| p.node != node)), cx);
    }

    pub fn my_devices(&self) -> Vec<Mine> {
        let r = &self.remote;
        remote::my_devices(&r.book, &r.mates, &self.cfg.hosts, &[&r.book.node, &r.host.node])
    }

    /// The person says that the other key is their computer's.
    pub fn trust_new_key(&mut self, node: &str, cx: &mut Context<Self>) {
        self.remote.new_keys.retain(|n| n != node);
        self.message = None;
        self.change_remote(remote::trust_new_key(node), cx);
    }

    /// The next connection to it asks for the password again.
    pub fn forget_password(&mut self, addr: &str, cx: &mut Context<Self>) {
        self.cfg.hosts.iter_mut().filter(|h| h.addr == addr).for_each(|h| h.password.clear());
        self.cfg.save();
        cx.notify();
    }

    // ---- this computer as a host ----

    /// 首页 › 允许我的设备控制这台电脑: all that it takes. Off, those on the same network still can.
    pub fn set_reachable_by_mine(&mut self, on: bool, cx: &mut Context<Self>) {
        self.set_remote_allowed(on, cx);
        if on {
            self.set_host_enabled(true, cx);
        }
    }

    pub fn set_remote_allowed(&mut self, on: bool, cx: &mut Context<Self>) {
        self.remote.book.allow = on;
        let r = remote::update_book(|b| b.allow = on);
        self.apply_remote();
        self.change_remote(r, cx);
    }

    pub fn set_pair_only(&mut self, on: bool, cx: &mut Context<Self>) {
        self.remote.book.pair_only = on;
        let r = remote::update_book(|b| b.pair_only = on);
        self.change_remote(r, cx);
    }

    pub(super) fn apply_remote(&mut self) {
        let on = self.host_on && uulan_core::engine::available().is_ok() && remote::book().allow;
        if let Some(h) = self.host() {
            h.set_remote(on);
        }
    }

    pub fn answer_pairing(&mut self, id: u64, allow: bool, cx: &mut Context<Self>) {
        if let Some(h) = self.host() {
            h.answer_pairing(id, allow);
        }
        self.remote.host.request = None;
        cx.notify();
    }

    pub fn unpair_viewer(&mut self, key: &str, cx: &mut Context<Self>) {
        if let Some(h) = self.host() {
            h.unpair(key);
        }
        self.change_remote(Ok(()), cx);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_controlling_computers_node() {
        assert_eq!(super::peer_node("书房（fastpeer:Study-PC） · 1920×1080 · DELL").as_deref(), Some("Study-PC"));
        assert_eq!(super::peer_node("书房（fastpeer:Study-PC-v） · 1920×1080").as_deref(), Some("Study-PC"));
        assert_eq!(super::peer_node("192.0.2.4 · 1920×1080 · DELL"), None);
        assert_eq!(super::super::parse_target("FastPeer: Study-PC"), Some(("fastpeer:Study-PC".into(), 47800)));
    }
}
