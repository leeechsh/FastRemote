//! Both ends of a session through FastPeer without a screen: a host that makes up a stream of the
//! size and rate it is asked for, and a viewer that checks every frame of it.
//!
//!   remote_node login DIR CLIENT_JSON NODE   the gateway login, and this end's name
//!   remote_node signin DIR [HOST_DIR]        an account's: prints ADDRESS, then waits for the
//!                                            browser. With HOST_DIR, that device's key signs in, as
//!                                            the Windows system host's does for its app
//!   remote_node signout DIR [HOST_DIR]
//!   remote_node host DIR [APP_DIR]           prints CODE and allows whoever asks to be paired;
//!                                            with APP_DIR it takes the login from there first, as
//!                                            the Windows system host does
//!   remote_node pair DIR NODE                reads the code from its input
//!   remote_node view DIR NODE SECONDS [KBPS] one line a minute, then what it all came to (after the
//!                                            first 5 s; with NO_FILES set, it sends none before)
//!   remote_node guess DIR NODE               six wrong passwords, then the right one
//!   remote_node trust DIR NODE               connects, takes the new key if it has one, connects
//!   remote_node lan  DIR ADDR SECONDS [KBPS] the same over the local network
//!
//! The engine library belongs next to the program. A DIR is one device: its key and pairings.
//! As the Windows system host and its app: a host with PROXY_FILE lends its engine and writes
//! there where; with VIA_FILE, pair and view call through the engine that file names.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use uulan_core::files::{self, FileEvent, FileLink};
use uulan_core::net::{self, now_us, Event, Params};
use uulan_core::proto::*;
use uulan_core::remote::{self, PairStep};
use uulan_host_core::*;

/// The host's screen: 4K, or 1080p with FULL_HD set.
fn screen() -> (u32, u32) {
    if std::env::var_os("FULL_HD").is_some() { (1920, 1080) } else { (3840, 2160) }
}
const PASSWORD: &str = "test";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let arg = |i: usize| args.get(i).map(String::as_str).unwrap_or_else(|| panic!("argument {i} is missing"));
    let dir = std::path::PathBuf::from(arg(1));
    std::fs::create_dir_all(&dir).unwrap();
    remote::set_dir(dir.clone());
    remote::set_device_name("Test device");
    let number = |i: usize, d: u64| args.get(i).map_or(d, |a| a.parse().unwrap());
    if let Ok(f) = std::env::var("VIA_FILE") {
        remote::set_proxy(Box::new(move || serde_json::from_slice(&std::fs::read(&f).ok()?).ok()));
    }
    match arg(0) {
        "login" => {
            remote::import_login(arg(2).as_ref()).unwrap();
            remote::update_book(|b| b.node = arg(3).into()).unwrap();
        }
        "signin" => {
            let host = args.get(2).map(|h| host_key(h.as_ref()));
            let open = |a: &str| {
                println!("ADDRESS {a}");
                Ok(())
            };
            let cancel = AtomicBool::new(false);
            match remote::sign_in("microsoft", &open, None, &cancel, host.as_ref().map(|h| h as _)) {
                Ok(a) => println!("SIGNED IN {} as {}", a.who(), a.node),
                Err(e) => println!("NOT SIGNED IN {e}"),
            }
        }
        "signout" => {
            let host = args.get(2).map(|h| host_key(h.as_ref()));
            match remote::sign_out(host.as_ref().map(|h| h as _)) {
                Ok(()) => println!("SIGNED OUT"),
                Err(e) => println!("NOT SIGNED OUT {e}"),
            }
        }
        "host" => {
            if let Some(app) = args.get(2) {
                remote::follow(app.as_ref()).unwrap();
            }
            host(&dir)
        }
        "devices" => match remote::refresh_mates(args.get(2).map(|h| host_key(h.as_ref())).as_ref().map(|h| h as _)) {
            Ok(list) => println!("DEVICES {}", serde_json::to_string(&list).unwrap()),
            Err(e) => println!("NO DEVICES {e}"),
        },
        "pair" => pair(arg(2)),
        "view" => view(&format!("fastpeer:{}", arg(2)), &dir, number(3, 60), number(4, 80_000) as u32),
        "trust" => trust(arg(2)),
        "guess" => guess(&format!("fastpeer:{}", arg(2))),
        "lan" => view(arg(2), &dir, number(3, 60), number(4, 80_000) as u32),
        a => panic!("what is {a}?"),
    }
}

/// The key of the device in `dir`, made if there is none (a file of 32 bytes, as on a Mac).
fn host_key(dir: &std::path::Path) -> uulan_core::account::Seed {
    let f = dir.join("remote-key");
    if !f.exists() {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(&f, uulan_core::engine::new_seed().unwrap()).unwrap();
    }
    uulan_core::account::Seed(std::fs::read(f).unwrap().try_into().unwrap())
}

fn pair(node: &str) {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for l in std::io::stdin().lines() {
            let _ = tx.send(l.unwrap());
        }
        std::thread::sleep(Duration::from_secs(60)); // the end of the input isn't giving up
    });
    let steps = |s: PairStep| println!("STEP {s:?}");
    match remote::pair(node, steps, rx) {
        Ok(()) => println!("PAIRED"),
        Err(e) => println!("NOT PAIRED {e}"),
    }
}

// ---- the host ---------------------------------------------------------------------

struct Fake {
    moves: Arc<AtomicU64>,
    dir: std::path::PathBuf,
}

fn host(dir: &std::path::Path) {
    let moves = Arc::new(AtomicU64::new(0));
    let port = std::env::var("PORT").map_or(0, |p| p.parse().unwrap());
    let opts = Options { port, password: PASSWORD.into(), discovery: false, telemetry_log: Some(dir.join("telemetry.jsonl")), ..Default::default() };
    let server = Server::start(Arc::new(Fake { moves: moves.clone(), dir: dir.join("received") }), opts).unwrap();
    server.set_on_status(|s| println!("STATUS {}", s.map_or("nobody".into(), |s| s.peer)));
    println!("PORT {}", server.port());
    if let Ok(f) = std::env::var("PROXY_FILE") {
        let via = uulan_core::proxy::serve().unwrap();
        std::fs::write(f, serde_json::to_vec(&via).unwrap()).unwrap();
        println!("PROXY {}", via.port);
    }
    server.set_remote(true);
    let (mut asked, mut online, mut minute) = (0, false, Instant::now());
    let answer = std::env::var("ANSWER").map_or(true, |a| a == "yes");
    loop {
        std::thread::sleep(Duration::from_millis(50));
        if let Some(r) = remote::pair_request().filter(|r| r.id != asked) {
            asked = r.id;
            println!("CODE {} from {} ({})", r.code, r.node, r.name);
            // As a person would, after the viewer says that the codes are the same.
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(2));
                remote::answer_pairing(r.id, answer)
            });
        }
        if remote::status().online != online {
            online = !online;
            println!("{}", if online { "ONLINE" } else { "OFFLINE" });
        }
        if minute.elapsed() >= Duration::from_secs(60) {
            minute = Instant::now();
            let s = &server.udp.stats;
            println!(
                "HOST frames {} sent, {} MB, {} resent, {} send errors, queue peak {} KB, backlog {} ms, {} moves",
                s.frames.load(Relaxed), s.bytes.load(Relaxed) / 1_000_000, s.retransmits.load(Relaxed), s.send_errors.load(Relaxed),
                server.udp.take_queue_peak() / 1024, server.udp.backlog_us() / 1000, moves.load(Relaxed)
            );
        }
    }
}

impl Host for Fake {
    fn os(&self) -> u8 {
        OS_MAC
    }
    fn caps(&self) -> u32 {
        CAP_SMALL_PACKETS
    }
    fn name(&self) -> String {
        "Test host".into()
    }
    fn displays(&self) -> Vec<DisplayInfo> {
        vec![DisplayInfo { id: 1, width: screen().0 as u16, height: screen().1 as u16, main: true, name: "Fake".into() }]
    }
    fn files(&self) -> Option<Arc<dyn Files>> {
        Some(Arc::new(Folder(self.dir.clone())))
    }
    fn open(&self, _: &DisplayRequest, link: Arc<SessionLink>, _: Option<Kept>) -> Result<Box<dyn HostSession>, Refusal> {
        Ok(Box::new(FakeSession { link, displays: self.displays(), moves: self.moves.clone() }))
    }
}

struct Folder(std::path::PathBuf);

impl Files for Folder {
    fn save_dir(&self) -> std::path::PathBuf {
        self.0.clone()
    }
    fn stage_dir(&self) -> std::path::PathBuf {
        self.0.clone()
    }
    fn browse(&self) -> Arc<files::Browse> {
        Arc::new(files::Browse::plain(Vec::new))
    }
    fn reveal(&self, _: &std::path::Path) {}
}

struct FakeSession {
    link: Arc<SessionLink>,
    displays: Vec<DisplayInfo>,
    moves: Arc<AtomicU64>,
}

struct Rate {
    info: Mutex<VideoInfo>,
    /// The next frame's.
    ids: AtomicU32,
    fps: AtomicU32,
    kbps: AtomicU32,
    key: AtomicBool,
    stop: AtomicBool,
    encoded: AtomicU32,
}

impl HostSession for FakeSession {
    fn displays(&self) -> Vec<DisplayInfo> {
        self.displays.clone()
    }
    fn display(&self) -> (u32, String) {
        (1, "Fake".into())
    }
    fn start_video(&self, spec: VideoSpec, out: FrameOut) -> anyhow::Result<Arc<dyn Video>> {
        let (fps, kbps) = (spec.rates)(screen(), screen());
        let info = VideoInfo { native: screen(), base: screen(), size: screen(), hevc: spec.hevc, encoder: "fake".into(), ..Default::default() };
        let v = Arc::new(Rate { info: Mutex::new(info), ids: 1.into(), fps: fps.into(), kbps: kbps.into(), key: true.into(), stop: false.into(), encoded: 0.into() });
        let (v2, link) = (v.clone(), self.link.clone());
        std::thread::spawn(move || {
            let mut next = Instant::now();
            while !v2.stop.load(Relaxed) && !link.stopped() {
                // As the encoders do: no new picture while the last ones still wait to be sent.
                if out.backlog_us() > udp::BACKLOG_HOLD_US {
                    std::thread::sleep(Duration::from_millis(1));
                    continue;
                }
                let id = v2.ids.fetch_add(1, Relaxed);
                let key = v2.key.swap(false, Relaxed) || id == 1;
                let (fps, kbps) = (v2.fps.load(Relaxed).max(1), v2.kbps.load(Relaxed));
                // Sizes go up and down around the rate, as an encoder's do; a keyframe is several times that.
                let mean = kbps as usize * 125 / fps as usize;
                let size = if key { mean * 6 } else { mean / 2 + mean * (id as usize * 7 % 11) / 10 }.max(64);
                let t = now_us();
                out.send_frame(frame(id, size), key, t, t, id);
                v2.encoded.fetch_add(1, Relaxed);
                next += Duration::from_nanos(1_000_000_000 / fps as u64);
                match next.checked_duration_since(Instant::now()) {
                    Some(d) => std::thread::sleep(d),
                    None => next = Instant::now(),
                }
            }
        });
        Ok(v)
    }
    fn input(&self) -> Option<Arc<dyn Input>> {
        Some(Arc::new(Counter(self.moves.clone())))
    }
    fn start_audio(&self, out: FrameOut) -> Option<Box<dyn Service>> {
        let on = Arc::new(AtomicBool::new(true));
        let go = on.clone();
        std::thread::spawn(move || {
            // 10 ms at a time: more than a datagram takes.
            let mut next = Instant::now();
            while go.load(Relaxed) {
                out.send_audio(&[100i16; 960], 2, 48_000, now_us());
                next += Duration::from_millis(10);
                std::thread::sleep(next.saturating_duration_since(Instant::now()));
            }
        });
        Some(Box::new(Sound(on)))
    }
    fn stop(&self) {}
}

struct Sound(Arc<AtomicBool>);
impl Service for Sound {
    fn stop(&self) {
        self.0.store(false, Relaxed);
    }
}

impl Video for Rate {
    fn info(&self) -> VideoInfo {
        self.info.lock().unwrap().clone()
    }
    fn set_rate(&self, fps: u32, kbps: u32) {
        println!("RATE {fps} fps {kbps} kbit/s");
        self.fps.store(fps, Relaxed);
        self.kbps.store(kbps, Relaxed);
    }
    fn resize(&self, size: (u32, u32), fps: u32, kbps: u32, announce: Box<dyn FnOnce(u32, bool) + Send>) -> anyhow::Result<()> {
        println!("RESIZE {}x{}", size.0, size.1);
        self.info.lock().unwrap().size = size;
        self.set_rate(fps, kbps);
        announce(self.ids.load(Relaxed), false);
        self.key.store(true, Relaxed);
        Ok(())
    }
    fn request_keyframe(&self) {
        self.key.store(true, Relaxed);
    }
    fn take_stats(&self) -> VideoStats {
        let n = self.encoded.swap(0, Relaxed);
        VideoStats { captured: n, encoded: n, ..Default::default() }
    }
    fn stop(&self) {
        self.stop.store(true, Relaxed);
    }
}

struct Counter(Arc<AtomicU64>);
impl Input for Counter {
    fn key(&self, _: u16, _: bool, _: bool) {}
    fn button(&self, _: u8, _: bool, _: u16, _: u16, _: bool) {}
    fn scroll(&self, _: i16, _: i16, _: ScrollKind) {}
    fn mouse_move(&self, _: u16, _: u16) {
        self.0.fetch_add(1, Relaxed);
    }
    fn mouse_rel(&self, _: i16, _: i16) {}
    fn release_all(&self) {}
}

/// Its number, then bytes that follow from it: any that are mixed up or missing show.
fn frame(id: u32, size: usize) -> Vec<u8> {
    let mut d = vec![0u8; size];
    d[..4].copy_from_slice(&id.to_le_bytes());
    let mut x = id as u64 ^ 0x9E37_79B9_7F4A_7C15;
    for c in d[4..].chunks_mut(8) {
        x = x.wrapping_mul(0x5851_F42D_4C95_7F2D).wrapping_add(1);
        c.copy_from_slice(&x.to_le_bytes()[..c.len()]);
    }
    d
}

// ---- the viewer -------------------------------------------------------------------

fn params(kbps: u32) -> Params {
    Params {
        width: 0,
        height: 0,
        fps: 60,
        bitrate_kbps: kbps,
        hevc: true,
        prefer_hevc: false,
        chroma_444: false,
        cursor_in_video: true,
        audio: true,
        clipboard: true,
        display_id: 0,
        password: PASSWORD.into(),
        keys: Default::default(),
        second_screen: None,
        viewport: None,
        screen: None,
        regions: false,
        sharp_pointer: false,
        resume_privacy: false,
    }
}

fn trust(node: &str) {
    let once = |what: &str| {
        let r = net::connect(&format!("fastpeer:{node}"), DEFAULT_PORT, &params(20_000));
        println!("{what} {} new keys {:?}", r.err().map_or("CONNECTED".into(), |e| e.to_string()), remote::new_keys());
    };
    once("FIRST");
    if !remote::new_keys().is_empty() {
        remote::trust_new_key(node).unwrap();
        once("TRUSTED");
    }
    println!("DONE");
}

/// Wrong passwords one after the other, then the right one.
fn guess(addr: &str) {
    remote::warm_up(Duration::from_secs(20));
    for i in 0..7 {
        let password = if i < 6 { "wrong" } else { PASSWORD };
        let r = net::connect(addr, DEFAULT_PORT, &Params { password: password.into(), ..params(20_000) });
        println!("GUESS {i} {}", r.err().map_or("accepted".into(), |e| e.to_string()));
    }
    println!("GUESSED");
}

fn view(addr: &str, dir: &std::path::Path, seconds: u64, kbps: u32) {
    let port = std::env::var("PORT").map_or(DEFAULT_PORT, |p| p.parse().unwrap());
    let p = params(kbps);
    let begin = Instant::now();
    if remote::node_of(addr).is_some() {
        remote::warm_up(Duration::from_secs(20));
        println!("LOGIN {} ms", begin.elapsed().as_millis());
    }
    let begin = Instant::now();
    let wrong = net::connect(addr, port, &Params { password: "wrong".into(), ..p.clone() });
    println!("WRONG PASSWORD {} ({} ms)", wrong.err().map_or("accepted".into(), |e| e.to_string()), begin.elapsed().as_millis());
    let begin = Instant::now();
    let c = match net::connect(addr, port, &p) {
        Ok(c) => c,
        Err(e) => return println!("NOT CONNECTED {e:#}"),
    };
    println!("CONNECTED {} ms", begin.elapsed().as_millis());
    if std::env::var_os("NO_FILES").is_none() {
        send_files(&c, dir);
    }
    c.signal_video_ready();
    let session = remote::live(c.info.token);
    let (begin, mut minute) = (Instant::now(), Instant::now());
    let (mut last, mut frames, mut bad, mut gaps, mut backwards) = (0u32, 0u64, 0u64, 0u64, 0u64);
    let mut late: BTreeMap<u64, u64> = BTreeMap::new();
    let (mut all, mut shown) = (0u64, (0u64, 0u64, 0u64));
    let mut moved = Instant::now();
    let mut over = false;
    // From 5 s on: how late frames were, how long the picture stood still in all, what was aimed at.
    let (mut settled, mut stuck, mut aim, mut aims, mut first) = (BTreeMap::<u64, u64>::new(), Duration::ZERO, kbps, Vec::new(), None);
    let (mut way, mut frame_at, mut gap) = ("", Instant::now(), Duration::ZERO);
    while !over {
        over = begin.elapsed() >= Duration::from_secs(seconds);
        if moved.elapsed() >= Duration::from_millis(8) {
            moved = Instant::now();
            c.input.mouse_move((all % 1000) as u16, 5);
        }
        if c.stats.path_label() != way {
            way = c.stats.path_label();
            println!("PATH {way} at {} s", begin.elapsed().as_secs());
        }
        while let Ok(e) = c.events.try_recv() {
            if let Event::Disconnected(why) = &e {
                return println!("DISCONNECTED after {} s: {why}", begin.elapsed().as_secs());
            }
            if let Event::Notice(text) = &e {
                println!("NOTICE {text} at {} s", begin.elapsed().as_secs());
            }
            if let Event::StreamTargets { fps, kbps, .. } = &e {
                aim = *kbps;
                println!("TARGET {fps} fps {kbps} kbit/s at {} s", begin.elapsed().as_secs());
            }
        }
        if let Ok(f) = c.frames.recv_timeout(Duration::from_millis(4)) {
            frames += 1;
            all += 1;
            first.get_or_insert(begin.elapsed());
            let settling = begin.elapsed() < Duration::from_secs(5);
            if !settling {
                stuck += frame_at.elapsed().checked_sub(Duration::from_millis(100)).unwrap_or_default();
                aims.push(aim as u64);
            }
            if last != 0 {
                gap = gap.max(frame_at.elapsed());
            }
            frame_at = Instant::now();
            bad += (f.data != frame(f.id, f.data.len())) as u64;
            backwards += (f.id <= last) as u64;
            gaps += (f.id.saturating_sub(last + 1) as u64) * (last != 0) as u64;
            last = f.id;
            if let Some(t) = f.capture_us {
                *late.entry(f.assembled_us.saturating_sub(t) / 1000).or_default() += 1;
                if !settling {
                    *settled.entry(f.assembled_us.saturating_sub(t) / 1000).or_default() += 1;
                }
            }
        }
        if minute.elapsed() >= Duration::from_secs(60) || over {
            let s = &c.stats;
            let now = (s.packets_missing(), s.nacks.load(Relaxed), s.bytes.load(Relaxed));
            let share = |q: f64| {
                let n = (late.values().sum::<u64>() as f64 * q) as u64;
                let mut sum = 0;
                late.iter().find(|(_, c)| { sum += **c; sum > n }).map_or(0, |(ms, _)| *ms)
            };
            let path = session.as_ref().map_or(String::new(), |s| {
                let (p, v) = (s.stats(), s.channel_stats(remote::CH_VIDEO));
                format!(
                    ", path {:?} rtt {:.1} ms, {}/{} B, dropped here {}, waiting {} KB, split {}",
                    p.path, p.rtt_us as f64 / 1000.0, p.datagram_efficient, net_unit(p.datagram_efficient), v.recv_dropped, v.recv_queued / 1024, v.split
                )
            });
            println!(
                "MIN {:>2}: {frames} frames, {:.0} Mbit/s, {bad} bad, {gaps} missing, {backwards} backwards, {} packets late or lost, {} NACKs, capture to here median {} 99% {} worst {} ms{path}",
                begin.elapsed().as_secs().div_ceil(60),
                (now.2 - shown.2) as f64 * 8.0 / 1e6 / minute.elapsed().as_secs_f64(),
                now.0 - shown.0, now.1 - shown.1, share(0.5), share(0.99), late.keys().last().unwrap_or(&0)
            );
            (shown, frames, bad, gaps, backwards, minute) = (now, 0, 0, 0, 0, Instant::now());
            late.clear();
        }
    }
    let n: u64 = settled.values().sum();
    let share = |q: f64| {
        let mut sum = 0;
        settled.iter().find(|(_, c)| { sum += **c; sum as f64 > n as f64 * q }).map_or(0, |(ms, _)| *ms)
    };
    println!(
        "PICTURE first after {} ms, {:.0} fps, late {} / {} / {} ms, stuck {} ms, aim {:.1} Mbit/s",
        first.unwrap_or_default().as_millis(), n as f64 / (seconds as f64 - 5.0).max(1.0), share(0.5), share(0.95), share(0.99),
        stuck.as_millis(), aims.iter().sum::<u64>() as f64 / 1000.0 / aims.len().max(1) as f64
    );
    println!("AUDIO lost {} dropouts {}", c.audio.lost.load(Relaxed), c.audio.dropouts.load(Relaxed));
    println!("DONE {all} frames in {seconds} s, last {last}, longest without one {} ms", gap.as_millis());
}

fn net_unit(whole: u32) -> usize {
    if whole as usize >= ENGINE_PAYLOAD + 30 { ENGINE_PAYLOAD } else { ENGINE_SMALL_PAYLOAD }
}

/// A file over a connection of its own, twice: the second needs a new one.
fn send_files(c: &net::Client, dir: &std::path::Path) {
    let path = dir.join("sent.bin");
    std::fs::write(&path, frame(9, 20 << 20)).unwrap();
    for round in 1..=2 {
        let begin = Instant::now();
        let done = Arc::new(Mutex::new(None));
        let d2 = done.clone();
        let ev: files::EventFn = Arc::new(move |e: FileEvent| match e {
            FileEvent::Done { .. } => *d2.lock().unwrap() = Some(true),
            FileEvent::Cancelled { .. } | FileEvent::Failed { .. } => *d2.lock().unwrap() = Some(false),
            _ => {}
        });
        let link = match FileLink::connect(c.info.addr, c.info.token, Arc::new(files::default_dest), ev) {
            Ok(l) => l,
            Err(e) => return println!("FILE {round} no connection: {e:#}"),
        };
        link.send(vec![path.clone()]);
        while done.lock().unwrap().is_none() && begin.elapsed() < Duration::from_secs(30) {
            std::thread::sleep(Duration::from_millis(10));
        }
        println!("FILE {round} {:?} in {} ms", done.lock().unwrap(), begin.elapsed().as_millis());
        link.close();
    }
}
