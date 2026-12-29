//! Sessions through FastPeer: from devices paired with this computer, once the engine has proven
//! their key. The rest of a session is the same as on the local network, the password included.

use crate::server::Server;
use crate::session;
use crate::udp::Caller;
use crate::log;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Weak};
use std::time::Duration;
use uulan_core::engine::{Listener, Session};
use uulan_core::link::Stream;
use uulan_core::net::read_msg;
use uulan_core::proto::FILE_HELLO;
use uulan_core::remote::{self, Purpose};

const LOOK: Duration = Duration::from_millis(500);
const LINGER: Duration = Duration::from_millis(500);

impl Server {
    /// Takes sessions from paired devices through FastPeer, or no longer.
    pub fn set_remote(self: &Arc<Self>, on: bool) {
        let mut r = self.remote.lock().unwrap();
        if on == r.is_some() {
            return;
        }
        if let Some(stop) = r.take() {
            stop.store(true, Relaxed);
            drop(r);
            log("remote: off");
            return self.end_remote("remote connections were turned off");
        }
        let stop = Arc::new(AtomicBool::new(false));
        let (server, s2) = (Arc::downgrade(self), stop.clone());
        if std::thread::Builder::new().name("host-remote".into()).spawn(move || serve(server, &s2)).is_ok() {
            *r = Some(stop);
        }
    }

    /// Ends the current session if it came through FastPeer.
    fn end_remote(&self, why: &str) {
        if let Some(s) = self.current().filter(|s| matches!(s.caller, Caller::Engine(_))) {
            s.stop(why, uulan_core::proto::BYE_CLOSED_ON_HOST, false);
        }
    }

    /// The person here may have removed the device from the list.
    fn check_paired(&self) {
        let gone = |c: &Caller| match c {
            Caller::Engine(s) => s.info().peer_key.is_none_or(|k| remote::book().viewer(&k).is_none() && !remote::admits_account()),
            Caller::Lan(_) => false,
        };
        if self.current().is_some_and(|s| gone(&s.caller)) {
            self.end_remote("the device was removed from the paired ones, or this computer from its account");
        }
    }
}

fn serve(server: Weak<Server>, stop: &AtomicBool) {
    let mut told = String::new();
    while !stop.load(Relaxed) && server.strong_count() > 0 {
        let listening = remote::engine().and_then(|e| {
            e.online(Duration::from_secs(10))?;
            let l = e.listen(remote::SERVICE).map_err(|c| format!("listen: {}", uulan_core::engine::strerror(c)))?;
            Ok((e, l))
        });
        match listening {
            Ok((e, l)) => {
                told.clear();
                log(format!("remote: taking sessions as {}", remote::own_node()));
                // Until another login takes this one's place.
                listen(&server, stop, &l, || remote::engine().is_ok_and(|now| Arc::ptr_eq(&now, &e)));
            }
            Err(why) => {
                if why != told {
                    log(format!("remote: {why}"));
                    told = why;
                }
                for _ in 0..6 {
                    if !stop.load(Relaxed) {
                        std::thread::sleep(LOOK);
                    }
                }
            }
        }
    }
}

fn listen(server: &Weak<Server>, stop: &AtomicBool, l: &Listener, current: impl Fn() -> bool) {
    let mut looks = 0;
    while !stop.load(Relaxed) {
        match l.next(LOOK) {
            Ok(Some(s)) => {
                remote::note_session(&s);
                let server = server.clone();
                let _ = std::thread::Builder::new().name("host-session".into()).spawn(move || {
                    if let Some(server) = server.upgrade() {
                        call(server, &s);
                    }
                    s.close(0, "", LINGER);
                });
            }
            Ok(None) => {
                let Some(server) = server.upgrade() else { return };
                server.check_paired();
                looks += 1;
                if looks % 4 == 0 && !current() {
                    return;
                }
            }
            Err(_) => return,
        }
    }
}

/// One session from its request to its end.
fn call(server: Arc<Server>, s: &Session) {
    let i = s.info();
    let node = i.peer_node.clone();
    let Some((purpose, name)) = remote::read_hello(&s.hello()) else {
        log(format!("remote: {node} speaks another version"));
        return s.close(remote::CLOSE_OFF, "两边的 FastRemote 版本不一致，请都更新到最新版", LINGER);
    };
    let off = server.refusal();
    match purpose {
        Purpose::Pair if off.is_some() => s.close(remote::CLOSE_OFF, &short(&off.unwrap_or_default()), LINGER),
        Purpose::Pair => {
            log(format!("remote: {node} asks to be paired"));
            match remote::host_pair(s, &name) {
                Ok(_) => log(format!("remote: paired with {node}")),
                Err(why) => log(format!("remote: not paired with {node}: {why}")),
            }
        }
        Purpose::Control => {
            // Paired, or of this computer's account (who else the gateway lets call here).
            let paired = i.peer_key.and_then(|k| {
                let account = remote::admits_account().then(|| remote::Paired { key: remote::hex(&k), node: node.clone(), name: name.clone(), added: 0 });
                remote::book().viewer(&k).cloned().or(account)
            });
            let Some(paired) = paired else {
                log(format!("remote: {node} is not paired: refused"));
                return s.close(remote::CLOSE_UNPAIRED, "not paired", LINGER);
            };
            if paired.added == 0 {
                log(format!("remote: {node} is of this account"));
            }
            let opened = remote::open_channels(s).and_then(|c| {
                let files = remote::open_files(s, remote::CH_FILES)?;
                s.accept()?;
                Ok((Stream::from(c), files))
            });
            let (control, files) = match opened {
                Ok(o) => o,
                Err(c) => return log(format!("remote: session from {node}: {}", uulan_core::engine::strerror(c))),
            };
            if let Some(why) = off {
                return session::refuse_off(control, &why);
            }
            let caller = Caller::Engine(s.clone());
            let path = s.stats();
            log(format!("remote: session from {node}, {}, {} byte packets", path.path.label(), path.datagram_efficient));
            {
                let (server, s, caller) = (server.clone(), s.clone(), caller.clone());
                let _ = std::thread::Builder::new().name("host-files".into()).spawn(move || serve_files(&server, &s, &caller, files));
            }
            {
                let (udp, s) = (server.udp.clone(), s.clone());
                let _ = std::thread::Builder::new().name("host-engine-rx".into()).spawn(move || udp.serve_engine(&s));
            }
            let who = if paired.name.is_empty() { "FastPeer".into() } else { paired.name };
            session::run(server, control, caller, format!("{who}（{}{}）", remote::SCHEME, i.peer_node), None, None);
        }
    }
}

/// What fits a close reason (127 bytes).
fn short(why: &str) -> String {
    let mut end = why.len().min(120);
    while !why.is_char_boundary(end) {
        end -= 1;
    }
    why[..end].into()
}

/// The session's file connections: the viewer opens one after the other, each on the next channel.
fn serve_files(server: &Server, s: &Session, caller: &Caller, first: uulan_core::engine::Stream) {
    let mut stream = first;
    for id in remote::CH_FILES + 1..=u8::MAX {
        let Ok(next) = remote::open_files(s, id) else { return };
        let mut rd: Stream = std::mem::replace(&mut stream, next).into();
        let Ok((ty, body)) = read_msg(&mut rd) else { return };
        if ty != FILE_HELLO {
            return;
        }
        session::files_connect(server, rd, caller, &body);
    }
}
