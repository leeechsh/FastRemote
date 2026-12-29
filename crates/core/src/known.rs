//! The devices this one has had encrypted sessions with (`known_devices.json`): where they were, so
//! that nobody there can make it send the password in the clear by posing as an older uulan; and
//! their addresses on the private network they share with this one (Tailscale and the like), so that
//! they are found away from home too.

use serde::{Deserialize, Serialize};
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::Mutex;

const KEEP: usize = 64;
const KEEP_ADDRS: usize = 6;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Device {
    /// `device::id()`.
    id: String,
    port: u16,
    /// Where it answered, the last first.
    addrs: Vec<Ipv4Addr>,
    /// The names it was connected to by, if not by address.
    names: Vec<String>,
    /// Its addresses on private networks that reach beyond the LAN, as it told them.
    far: Vec<Ipv4Addr>,
}

/// Newest first.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
struct Devices(Vec<Device>);

impl Devices {
    fn met(&mut self, host: &str, addr: Ipv4Addr, port: u16, id: &str, far: &[Ipv4Addr]) {
        let was = self.0.iter().position(|d| d.port == port && if id.is_empty() { d.addrs.contains(&addr) } else { d.id == id });
        let mut d = was.map(|i| self.0.remove(i)).unwrap_or_default();
        // The address is this one's now.
        for x in self.0.iter_mut().filter(|x| x.port == port) {
            x.addrs.retain(|a| *a != addr);
        }
        d.id = id.to_string();
        d.port = port;
        d.addrs.retain(|a| *a != addr);
        d.addrs.insert(0, addr);
        d.addrs.truncate(KEEP_ADDRS);
        if host.parse::<Ipv4Addr>().is_err() && !d.names.iter().any(|n| n == host) {
            d.names.insert(0, host.to_string());
            d.names.truncate(KEEP_ADDRS);
        }
        d.far = far.iter().copied().take(KEEP_ADDRS).collect();
        self.0.insert(0, d);
        self.0.truncate(KEEP);
    }

    fn encrypts(&self, host: &str, addr: Ipv4Addr, port: u16) -> bool {
        let here = |d: &Device| d.addrs.contains(&addr) || d.far.contains(&addr) || d.names.iter().any(|n| n == host);
        self.0.iter().any(|d| d.port == port && here(d))
    }

    /// (A device that only moved keeps its other addresses.)
    fn forget(&mut self, host: &str, port: u16) {
        match host.parse::<Ipv4Addr>() {
            Ok(addr) => {
                for d in self.0.iter_mut().filter(|d| d.port == port) {
                    d.addrs.retain(|a| *a != addr);
                    d.far.retain(|a| *a != addr);
                }
                self.0.retain(|d| !d.addrs.is_empty());
            }
            Err(_) => self.0.retain(|d| d.port != port || !d.names.iter().any(|n| n == host)),
        }
    }
}

static LOCK: Mutex<()> = Mutex::new(());

fn path() -> Option<PathBuf> {
    Some(crate::config::data_dir()?.join("known_devices.json"))
}

fn load() -> Devices {
    path().and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn update(f: impl FnOnce(&mut Devices)) {
    let _g = LOCK.lock().unwrap();
    let before = load();
    let mut now = before.clone();
    f(&mut now);
    if now == before {
        return;
    }
    if let (Some(p), Ok(b)) = (path(), serde_json::to_vec_pretty(&now)) {
        if let Err(e) = crate::config::write_atomic(&p, &b) {
            crate::crumb(&format!("known devices: {e}"));
        }
    }
}

/// An encrypted session with the device `id` at `addr` (`host` as the user has it) began; `far`: its
/// addresses beyond the LAN. (Nothing on this computer itself is kept: tests, tunnels.)
pub fn met(host: &str, addr: Ipv4Addr, port: u16, id: &str, far: &[Ipv4Addr]) {
    if !addr.is_loopback() {
        update(|d| d.met(host, addr, port, id, far));
    }
}

/// Whether the device there was known to encrypt: then it is never spoken to without.
pub fn encrypts(host: &str, addr: Ipv4Addr, port: u16) -> bool {
    load().encrypts(host, addr, port)
}

/// These were removed from the list of devices (`Config::save`).
pub fn forget(hosts: &[(String, u16)]) {
    if !hosts.is_empty() {
        update(|d| hosts.iter().for_each(|(h, port)| d.forget(h, *port)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn devices_are_known_where_they_are_now() {
        let at = |n| Ipv4Addr::new(10, 0, 0, n);
        let far = [Ipv4Addr::new(100, 64, 0, 9)];
        let mut d = Devices::default();
        d.met("10.0.0.1", at(1), 47800, "mac", &far);
        assert!(d.encrypts("", at(1), 47800) && d.encrypts("", far[0], 47800));
        assert!(!d.encrypts("", at(1), 47900) && !d.encrypts("", at(2), 47800));
        // It got another address, and another device its old one.
        d.met("10.0.0.2", at(2), 47800, "mac", &far);
        d.met("pc.local", at(1), 47800, "pc", &[]);
        assert_eq!(d.0.iter().map(|d| (d.id.as_str(), d.addrs.clone())).collect::<Vec<_>>(), [("pc", vec![at(1)]), ("mac", vec![at(2)])]);
        // By its name, whatever address that leads to now.
        assert!(d.encrypts("pc.local", at(7), 47800));
        d.forget("10.0.0.2", 47800);
        assert!(!d.encrypts("", at(2), 47800) && d.encrypts("", at(1), 47800));
        d.forget("pc.local", 47800);
        assert!(!d.encrypts("pc.local", at(1), 47800));
        assert_eq!(serde_json::from_slice::<Devices>(&serde_json::to_vec(&d).unwrap()).unwrap(), d);
    }
}
