//! Platform-neutral parts of uulan: wire protocol, settings, LAN discovery, the viewer's
//! network session (reassembly, NACK, input) and what the launcher hands to a session.

#![cfg_attr(not(windows), allow(dead_code))]
// A browser has no sockets, files or threads: what needs them is there, but never used.
#![cfg_attr(target_arch = "wasm32", allow(unused))]

/// Whether 外网直连 by a code (设备码) is built in: see client/Cargo.toml.
pub const P2P: bool = cfg!(feature = "p2p");

#[cfg(not(target_arch = "wasm32"))]
pub mod account;
pub mod audio;
pub mod clip_watch;
pub mod code;
pub mod config;
pub mod device;
pub mod devices;
pub mod keymap;
pub mod known;
mod crypt;
pub mod discovery;
#[cfg(not(target_arch = "wasm32"))]
pub mod engine;
pub mod fec;
pub mod files;
pub mod headless;
pub mod link;
#[cfg(not(target_arch = "wasm32"))]
pub mod logfile;
pub mod net;
#[cfg(not(target_arch = "wasm32"))]
pub mod opus;
pub mod overlay;
pub mod password;
pub mod pc_keyboard;
pub mod placement;
pub mod proto;
#[cfg(not(target_arch = "wasm32"))]
pub mod proxy;
pub mod regions;
#[cfg(not(target_arch = "wasm32"))]
pub mod remote;
pub mod secure;
pub mod second_screen;
pub mod session;
pub mod session_ui;
#[cfg(feature = "pictures")]
pub mod srgb;
#[cfg(not(target_arch = "wasm32"))]
pub mod testlink;
pub mod tunnel;
pub mod update;
#[cfg(target_arch = "wasm32")]
pub mod wasm;
pub mod wetype;
pub mod wire;
pub mod work;

use std::sync::OnceLock;

static LOG_HOOK: OnceLock<fn(&str)> = OnceLock::new();

/// Where diagnostic one-liners go (the Windows client writes them to client.log, the Mac to host.log).
pub fn set_log_hook(f: fn(&str)) {
    let _ = LOG_HOOK.set(f);
}

/// A line for the log.
pub fn crumb(msg: &str) {
    match LOG_HOOK.get() {
        Some(f) => f(msg),
        #[cfg(target_arch = "wasm32")]
        None => wasm::log(msg),
        #[cfg(not(target_arch = "wasm32"))]
        None => eprintln!("{msg}"),
    }
}
