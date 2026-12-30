//! The host's UDP side, written once: video/audio out (paced, with a NACK history), mouse, NACK,
//! ping and telemetry in. Only packets carrying the current session token *and* coming from the
//! TCP-authenticated peer IP are accepted. A viewer that came through FastPeer sends and gets the
//! same packets over its engine session instead of the socket.

use crate::adapt::far::Train;
use crate::log;
use crate::stats::{StageSampler, StageSummary};
use crate::telemetry::ClientTelemetry;
use anyhow::{Context, Result};
use uulan_core::engine::{self, Session, ON_WRITABLE};
use uulan_core::net::now_us;
use uulan_core::opus;
use uulan_core::proto::*;
use uulan_core::remote::{CH_INPUT, CH_SOUND, CH_VIDEO};
use uulan_core::secure::{Opener, Sealer};
use std::collections::{HashMap, VecDeque};
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::rc::Rc;
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::{Duration, Instant};

const VIDEO_HEADER: usize = 24;
const HISTORY: usize = 32;
/// On a far link frames are kept until the viewer can't want them any more, but not more than this.
const FAR_HISTORY: usize = 256;
/// Sound packets kept for the viewer to ask for again: about half a second.
const SOUND_HISTORY: usize = 100;
pub const DEFAULT_PACE_MBPS: u64 = 750;
const MIN_PACE_MBPS: u64 = 2;
const MAX_EXTRA_ROWS: f64 = 4.0;
/// The Mac encoders hold new captures while more than this waits to be sent ([`Udp::backlog_us`];
/// `VideoEncoder.backlogLimitUs` in Swift): a slow link gets the freshest capture once it drains.
pub const BACKLOG_HOLD_US: u64 = 25_000;

/// Per-session callbacks for input that arrives over UDP. They run on the receiving thread, which
/// pings, reports and NACKs wait for too: none may take long.
pub struct Handlers {
    pub mouse_move: Box<dyn Fn(u16, u16) + Send + Sync>,
    pub mouse_rel: Box<dyn Fn(i16, i16) + Send + Sync>,
    /// The client's UDP endpoint is known (first UdpHello, or it changed): it needs a keyframe.
    pub ready: Box<dyn Fn() + Send + Sync>,
    /// A telemetry report (sessions that granted F_TELEMETRY).
    pub telemetry: Box<dyn Fn(ClientTelemetry) + Send + Sync>,
    /// How a train of packets arrived (`send_train`).
    pub train: Box<dyn Fn(Train) + Send + Sync>,
}

/// Who a session is with: the viewer's address on the local network, or its engine session, which
/// has proven its device key.
#[derive(Clone)]
pub enum Caller {
    Lan(Ipv4Addr),
    Engine(Session),
}

impl PartialEq for Caller {
    fn eq(&self, other: &Caller) -> bool {
        match (self, other) {
            (Caller::Lan(a), Caller::Lan(b)) => a == b,
            (Caller::Engine(a), Caller::Engine(b)) => a.same(b),
            _ => false,
        }
    }
}

impl std::fmt::Display for Caller {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Caller::Lan(ip) => ip.fmt(f),
            Caller::Engine(s) => write!(f, "{}{}", uulan_core::remote::SCHEME, s.info().peer_node),
        }
    }
}

/// Where packets go to and come from.
#[derive(Clone)]
pub(crate) enum Way {
    Udp(SocketAddr),
    Engine(Session),
}

impl Way {
    /// Whether this is a way to `c`.
    fn is(&self, c: &Caller) -> bool {
        match (self, c) {
            (Way::Udp(SocketAddr::V4(a)), Caller::Lan(ip)) => a.ip() == ip,
            (Way::Engine(a), Caller::Engine(b)) => a.same(b),
            _ => false,
        }
    }

    fn same(&self, other: &Way) -> bool {
        match (self, other) {
            (Way::Udp(a), Way::Udp(b)) => a == b,
            (Way::Engine(a), Way::Engine(b)) => a.same(b),
            _ => false,
        }
    }
}

#[derive(Default)]
struct Peer {
    token: u32,
    /// Where its packets must come from, unless they are encrypted (then being able to open them is
    /// what counts: behind some routers the media comes from another address than the connection).
    allowed: Option<Caller>,
    /// An encrypted session's keys.
    open: Option<Opener>,
    seal: Option<Arc<Sealer>>,
    addr: Option<Way>,
    telemetry: bool,
    last_mouse_seq: u32,
    /// When the last packet of this session arrived (now_us).
    last_rx_us: u64,
    handlers: Option<Arc<Handlers>>,
}

/// Where to send, and how.
#[derive(Clone)]
struct Target {
    way: Way,
    seal: Option<Arc<Sealer>>,
}

struct VideoJob {
    data: Vec<u8>,
    /// VIDEO_F_KEY, VIDEO_F_REGION.
    flags: u8,
    capture_us: u64,
    encode_done_us: u64,
    frame_id: u32,
    token: u32,
}

#[derive(Default)]
struct Queues {
    nacks: Vec<(u32, Vec<u16>, u32)>,
    /// Packets with their sequence number, for this session.
    audio: Vec<(u32, Vec<u8>, u32)>,
    audio_nacks: Vec<(u32, u32)>,
    video: VecDeque<VideoJob>,
    /// A train to send once nothing else is waiting: its number, and how fast (kbit/s).
    train: Option<(u32, u32)>,
    gen: u64,
    wake: bool,
}

impl Queues {
    /// Something to send before video.
    fn has_high(&self) -> bool {
        !self.nacks.is_empty() || !self.audio.is_empty() || !self.audio_nacks.is_empty()
    }
}

/// Cumulative counters (for logs and tests).
#[derive(Default)]
pub struct Stats {
    pub frames: AtomicU64,
    pub bytes: AtomicU64,
    pub retransmits: AtomicU64,
    /// NACKed fragments not resent because they just went out (RTX_DEDUPE_US, RTX_DEDUPE_MAX_US).
    pub retx_deduped: AtomicU64,
    pub send_errors: AtomicU64,
    pub repair_bytes: AtomicU64,
    /// Sent once more, each time counted.
    pub resent_bytes: AtomicU64,
    pub cap_to_tx_sum_us: AtomicU64,
}

/// What the sender did since the last `take_interval` (the metrics tick).
#[derive(Clone, Copy, Debug, Default)]
pub struct IntervalStats {
    pub frames: u64,
    pub bytes: u64,
    pub retransmits: u64,
    pub send_errors: u64,
    /// Repair packets (U_FEC).
    pub repair_bytes: u64,
    pub resent_bytes: u64,
    /// `HostInterval::waited_us`.
    pub waited_us: (u64, u64),
    /// Encoder done -> first packet out.
    pub send_queue: StageSummary,
    /// First packet -> last packet of a frame (pacing).
    pub tx_pace: StageSummary,
    /// Capture -> first packet out.
    pub cap_to_tx: StageSummary,
}

#[derive(Default)]
struct Samplers {
    send_queue: StageSampler,
    tx_pace: StageSampler,
    cap_to_tx: StageSampler,
    waited_us: Option<(u64, u64)>,
    base: [u64; 6],
}

pub struct Udp {
    sock: UdpSocket,
    pub port: u16,
    peer: RwLock<Peer>,
    q: Mutex<Queues>,
    cv: Condvar,
    backlog: AtomicI64,
    pace_mbps: AtomicU64,
    /// The smallest round trip in the viewer's last report (0: none yet).
    rtt_us: AtomicU64,
    audio_seq: AtomicU64,
    /// The session's viewer is far away (`set_far`): the round trip without queues, 0 = it isn't.
    far_rtt_us: AtomicU64,
    /// How many packets get lost, in millionths.
    loss_ppm: AtomicU64,
    pad_ppm: AtomicU64,
    full: AtomicBool,
    far_kbps: AtomicU64,
    /// `Sender::extra_rows`.
    extra_ppm: AtomicU64,
    /// It takes sound as Opus (CAP_OPUS), and what packs it while the viewer is far away.
    opus: AtomicBool,
    encoder: Mutex<Option<opus::Encoder>>,
    /// It takes repair packets (CAP_FEC).
    fec: AtomicBool,
    /// Nothing gets lost on the way there (`engine::Stats::lossless`): there is nothing to repair.
    lossless: AtomicBool,
    /// The session's viewer asked for small video packets (T_SMALL_PACKETS).
    small: AtomicBool,
    /// An engine session's queue: the most that waited there since the last look (`take_queue_peak`).
    queue_peak: AtomicU64,
    /// `close`d: the threads end (tests; a real host keeps its socket for the process).
    closed: AtomicBool,
    pub stats: Stats,
    samplers: Mutex<Samplers>,
}

/// A NACK for a fragment resent less than this long ago is a duplicate (several NACKs queued in
/// the viewer's Wi-Fi radio during a stall arrive together): don't send it again.
const RTX_DEDUPE_US: u64 = 5_000;
/// The same within the round trip the viewer reports, up to this: the resent fragment can't have
/// arrived yet. On a full link that takes a quarter of a second, and the viewer asks again every
/// 60 ms meanwhile: answering each time put several times the video's own traffic into the queue,
/// which then never drained.
const RTX_DEDUPE_MAX_US: u64 = 300_000;

/// SO_EXCLUSIVEADDRUSE: nobody else gets this port while we have it, not even with SO_REUSEADDR
/// (which uulan up to 0.5.0 sets). On Windows SO_REUSEADDR lets two sockets hold the same UDP
/// port, and all packets then go to one of them (the older): a second host must fail to bind,
/// not stream into nothing.
#[cfg(windows)]
fn exclusive(s: &socket2::Socket) {
    use std::os::windows::io::AsRawSocket;
    use windows::Win32::Networking::WinSock::{setsockopt, SOCKET, SOL_SOCKET, SO_EXCLUSIVEADDRUSE};
    let on = 1i32.to_ne_bytes();
    if unsafe { setsockopt(SOCKET(s.as_raw_socket() as usize), SOL_SOCKET, SO_EXCLUSIVEADDRUSE, Some(&on)) } != 0 {
        log(format!("udp: SO_EXCLUSIVEADDRUSE: {}", std::io::Error::last_os_error()));
    }
}

/// Elsewhere SO_REUSEADDR only lets a restarted host bind again at once.
#[cfg(not(windows))]
fn exclusive(s: &socket2::Socket) {
    let _ = s.set_reuse_address(true);
}

impl Udp {
    pub fn bind(port: u16) -> Result<Arc<Udp>> {
        let s = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::DGRAM, Some(socket2::Protocol::UDP))?;
        exclusive(&s);
        let _ = s.set_send_buffer_size(4 << 20);
        let _ = s.set_recv_buffer_size(1 << 20);
        let _ = s.set_tos(0xB8);
        s.bind(&SocketAddr::from(([0, 0, 0, 0], port)).into())
            .with_context(|| format!("UDP 端口 {port} 已被占用：另一个 FastRemote（或别的程序）正在用它，退出它后再打开「允许被控」"))?;
        let sock: UdpSocket = s.into();
        let port = sock.local_addr().map(|a| a.port()).unwrap_or(port);
        Ok(Arc::new(Udp {
            sock,
            port,
            peer: RwLock::new(Peer::default()),
            q: Mutex::new(Queues::default()),
            cv: Condvar::new(),
            backlog: AtomicI64::new(0),
            pace_mbps: AtomicU64::new(DEFAULT_PACE_MBPS),
            rtt_us: AtomicU64::new(0),
            audio_seq: AtomicU64::new(0),
            far_rtt_us: AtomicU64::new(0),
            loss_ppm: AtomicU64::new(0),
            pad_ppm: AtomicU64::new(0),
            full: AtomicBool::new(false),
            far_kbps: AtomicU64::new(0),
            extra_ppm: AtomicU64::new(0),
            opus: AtomicBool::new(false),
            encoder: Mutex::new(None),
            fec: AtomicBool::new(false),
            lossless: AtomicBool::new(false),
            small: AtomicBool::new(false),
            queue_peak: AtomicU64::new(0),
            closed: AtomicBool::new(false),
            stats: Stats::default(),
            samplers: Mutex::new(Samplers::default()),
        }))
    }

    pub fn start(self: &Arc<Self>) {
        let me = self.clone();
        std::thread::Builder::new()
            .name("host-udp-rx".into())
            .spawn(move || {
                #[cfg(target_os = "macos")]
                raise_priority();
                me.recv_loop()
            })
            .unwrap();
        let me = self.clone();
        std::thread::Builder::new()
            .name("host-udp-tx".into())
            .spawn(move || {
                raise_priority();
                Sender::new(me).run()
            })
            .unwrap();
    }

    /// Ends the receive and send threads.
    pub fn close(&self) {
        self.closed.store(true, Relaxed);
        self.wake();
        // Unblock recv_from with a datagram to ourselves.
        if let Ok(s) = UdpSocket::bind(("127.0.0.1", 0)) {
            let _ = s.send_to(&[0], ("127.0.0.1", self.port));
        }
    }

    /// `keys`: of an encrypted session.
    pub fn begin_session(&self, token: u32, caller: Caller, telemetry: bool, keys: Option<(Sealer, Opener)>, h: Handlers) {
        let (seal, open) = keys.unzip();
        {
            let mut p = self.peer.write().unwrap();
            *p = Peer {
                token,
                allowed: Some(caller),
                open,
                seal: seal.map(Arc::new),
                addr: None,
                telemetry,
                last_mouse_seq: 0,
                last_rx_us: now_us(),
                handlers: Some(Arc::new(h)),
            };
        }
        self.small.store(false, Relaxed);
        self.fec.store(false, Relaxed);
        self.lossless.store(false, Relaxed);
        self.set_far(0, 0.0, 0.0, false, 0);
        self.rtt_us.store(0, Relaxed);
        self.reset_queues();
    }

    /// T_SMALL_PACKETS of session `token`: for the frames from here on (one already sent keeps
    /// its fragments, so it can still be repaired).
    pub fn set_small_packets(&self, token: u32, on: bool) {
        if self.peer.read().unwrap().token == token {
            self.small.store(on, Relaxed);
        }
    }

    /// The viewer takes repair packets.
    pub(crate) fn set_fec(&self, on: bool) {
        self.fec.store(on, Relaxed);
    }

    /// The viewer takes sound as Opus.
    pub(crate) fn set_opus(&self, on: bool) {
        self.opus.store(on, Relaxed);
        *self.encoder.lock().unwrap() = None;
    }

    /// The viewer is this round trip away and loses `loss` (0..1) of the packets; 0: it is close, and
    /// asking again for what was lost is quick. `pad`: repair packets on top of what that calls for, for
    /// each packet of the picture; `full`: none but those, the link can't carry what it gets.
    ///
    /// `kbps`: the bitrate, for how much of it goes to sending things again.
    pub(crate) fn set_far(&self, rtt_us: u64, loss: f64, pad: f64, full: bool, kbps: u32) {
        self.far_kbps.store(kbps as u64, Relaxed);
        self.full.store(full, Relaxed);
        self.pad_ppm.store((pad * 1e6) as u64, Relaxed);
        self.far_rtt_us.store(rtt_us, Relaxed);
        self.loss_ppm.store((loss * 1e6) as u64, Relaxed);
    }

    /// The viewer takes repair packets (and answers trains), and is far enough away.
    pub(crate) fn sends_repair(&self) -> bool {
        self.takes_trains() && !self.lossless.load(Relaxed)
    }

    /// Whether a train of packets (`send_train`) gets an answer.
    pub(crate) fn takes_trains(&self) -> bool {
        self.far_rtt_us.load(Relaxed) != 0 && self.fec.load(Relaxed)
    }

    /// The repair packets each frame gets because others weren't enough lately.
    pub(crate) fn extra_rows(&self) -> f64 {
        self.extra_ppm.load(Relaxed) as f64 / 1e6
    }

    /// Sends a train of packets at `kbps`, once the viewer's address is known and no video waits.
    pub(crate) fn send_train(&self, id: u32, kbps: u32) {
        let mut q = self.q.lock().unwrap();
        q.train = Some((id, kbps));
        q.wake = true;
        self.cv.notify_one();
    }

    pub fn end_session(&self, token: u32) {
        {
            let mut p = self.peer.write().unwrap();
            if p.token != token {
                return;
            }
            *p = Peer::default();
        }
        self.reset_queues();
    }

    /// How long the viewer of session `token` has sent nothing (None: not the current session).
    pub fn client_silence_us(&self, token: u32) -> Option<u64> {
        let p = self.peer.read().unwrap();
        (p.token == token && token != 0).then(|| now_us().saturating_sub(p.last_rx_us))
    }

    /// Sender statistics since the last call.
    pub fn take_interval(&self) -> IntervalStats {
        let mut s = self.samplers.lock().unwrap();
        let now = [
            self.stats.frames.load(Relaxed),
            self.stats.bytes.load(Relaxed),
            self.stats.retransmits.load(Relaxed),
            self.stats.send_errors.load(Relaxed),
            self.stats.repair_bytes.load(Relaxed),
            self.stats.resent_bytes.load(Relaxed),
        ];
        let d: Vec<u64> = now.iter().zip(s.base.iter()).map(|(a, b)| a.wrapping_sub(*b)).collect();
        s.base = now;
        IntervalStats {
            frames: d[0],
            bytes: d[1],
            retransmits: d[2],
            send_errors: d[3],
            repair_bytes: d[4],
            resent_bytes: d[5],
            waited_us: s.waited_us.take().unwrap_or_default(),
            send_queue: s.send_queue.take(),
            tx_pace: s.tx_pace.take(),
            cap_to_tx: s.cap_to_tx.take(),
        }
    }

    fn reset_queues(&self) {
        let mut q = self.q.lock().unwrap();
        q.nacks.clear();
        q.audio.clear();
        q.audio_nacks.clear();
        q.video.clear();
        q.train = None;
        q.gen += 1;
        q.wake = true;
        self.backlog.store(0, Relaxed);
        self.cv.notify_one();
    }

    pub fn pace_mbps(&self) -> u64 {
        self.pace_mbps.load(Relaxed)
    }

    pub fn set_pace_mbps(&self, mbps: u64) {
        self.pace_mbps.store(mbps.clamp(MIN_PACE_MBPS, 2000), Relaxed);
    }

    /// How long the video bytes still waiting to be sent take at the current pacing rate. The Mac
    /// encoders hold new captures while it is over [`BACKLOG_HOLD_US`].
    pub fn backlog_us(&self) -> u64 {
        let mut b = self.backlog.load(Relaxed).max(0) as u64;
        let mut mbps = self.pace_mbps.load(Relaxed).max(MIN_PACE_MBPS);
        if let (Some(Target { way: Way::Engine(s), .. }), _) = self.target() {
            b += s.channel_stats(CH_VIDEO).send_queued as u64;
            let st = s.stats();
            // Data waits for the path: what arrived lately is what it takes.
            if st.send_waiting_percent >= 50 && st.delivery_rate_bps > 0 {
                mbps = mbps.min((st.delivery_rate_bps / 1_000_000).max(1));
            }
        }
        b * 8 / mbps
    }

    /// The most video that waited in the engine session since the last call, in bytes.
    pub fn take_queue_peak(&self) -> u64 {
        self.queue_peak.swap(0, Relaxed)
    }

    /// One encoded access unit; `token` is captured by the caller so frames never leak across sessions.
    /// `encode_done_us`: when the encoder finished it (0: unknown).
    /// `flags`: VIDEO_F_KEY, VIDEO_F_REGION.
    pub fn send_frame(&self, data: Vec<u8>, flags: u8, capture_us: u64, encode_done_us: u64, frame_id: u32, token: u32) {
        self.backlog.fetch_add(data.len() as i64, Relaxed);
        let mut q = self.q.lock().unwrap();
        let flags = flags & (VIDEO_F_KEY | VIDEO_F_REGION);
        q.video.push_back(VideoJob { data, flags, capture_us, encode_done_us, frame_id, token });
        q.wake = true;
        self.cv.notify_one();
    }

    /// Interleaved s16 PCM, sent ahead of video, and again when the viewer asks (U_AUDIO_NACK).
    pub fn send_audio(&self, pcm: &[i16], channels: u8, rate: u32, capture_us: u64, token: u32) {
        if channels == 0 || token == 0 {
            return;
        }
        let mut encoder = self.encoder.lock().unwrap();
        if self.far_rtt_us.load(Relaxed) == 0 || !self.opus.load(Relaxed) {
            *encoder = None;
        } else if encoder.as_ref().is_none_or(|e| e.channels() != channels || rate != opus::RATE) {
            *encoder = opus::Encoder::new(rate, channels);
        }
        if let Some(e) = &mut *encoder {
            e.push(pcm, capture_us, |packet, us| {
                self.queue_audio(channels | AUDIO_OPUS, rate, us, opus::FRAMES, token, |w| {
                    w.u16(packet.len() as u16).bytes(packet);
                });
            });
            return;
        }
        // One datagram each: an engine's holds less than what the platforms capture at once.
        let engine = matches!(self.peer.read().unwrap().allowed, Some(Caller::Engine(_)));
        let most = if engine { (engine::DATAGRAM_MAX - 32) / 2 / channels as usize } else { pcm.len().max(1) };
        for (i, part) in pcm.chunks(most * channels as usize).enumerate() {
            let later = (i * most) as u64 * 1_000_000 / rate.max(1) as u64;
            self.queue_audio(channels, rate, capture_us + later, part.len() / channels as usize, token, |w| {
                for &v in part {
                    w.i16(v);
                }
            });
        }
    }

    fn queue_audio(&self, channels: u8, rate: u32, capture_us: u64, frames: usize, token: u32, sound: impl FnOnce(&mut Writer)) {
        let seq = self.audio_seq.fetch_add(1, Relaxed) as u32 + 1;
        let mut w = Writer::with_capacity(32 + frames * 4);
        w.udp_header(U_AUDIO, 0, token).u32(seq).u64(capture_us).u32(rate).u8(channels).u16(frames as u16);
        sound(&mut w);
        let mut q = self.q.lock().unwrap();
        q.audio.push((seq, w.0, token));
        q.wake = true;
        self.cv.notify_one();
    }

    fn recv_loop(&self) {
        let mut buf = [0u8; 2048];
        let mut errors = crate::server::Errors::default();
        loop {
            let Ok((n, from)) = self.sock.recv_from(&mut buf) else {
                if self.closed.load(Relaxed) {
                    return;
                }
                errors.another();
                continue;
            };
            errors = Default::default();
            if self.closed.load(Relaxed) {
                return;
            }
            let recv_us = now_us();
            if n >= 8 {
                self.received(&mut buf[..n], from, recv_us);
            }
        }
    }

    /// A packet from the socket: opened first if the session is encrypted.
    fn received(&self, p: &mut [u8], from: SocketAddr, recv_us: u64) {
        let mut pr = self.peer.write().unwrap();
        let ours = p[4..8] == pr.token.to_le_bytes();
        let (p, opened) = match &mut pr.open {
            Some(open) if ours => match open.packet(p) {
                Some(p) => (p, true),
                None => return,
            },
            _ => (&*p, false),
        };
        drop(pr);
        self.handle(p, &Way::Udp(from), recv_us, opened);
    }

    /// Takes the packets of an engine session until it ends.
    pub fn serve_engine(&self, s: &Session) {
        raise_priority();
        let mut batch = engine::Batch::new(32);
        let from = Way::Engine(s.clone());
        while s.recv(CH_INPUT, &mut batch, Duration::from_millis(500)).is_ok() {
            let recv_us = now_us();
            for p in batch.iter() {
                self.handle(p, &from, recv_us, false);
            }
        }
    }

    /// `opened`: it was encrypted, with this session's key.
    fn handle(&self, p: &[u8], from: &Way, recv_us: u64, opened: bool) {
        let mut r = Reader::new(p);
        let (Some(MAGIC), Some(ty), Some(_), Some(tok)) = (r.u16(), r.u8(), r.u8(), r.u32()) else { return };
        let (cur, telem, handlers, to) = {
            let mut pr = self.peer.write().unwrap();
            if pr.token == 0 || tok != pr.token {
                return;
            }
            let right = match pr.open {
                Some(_) => opened,
                None => pr.allowed.as_ref().is_some_and(|c| from.is(c)),
            };
            if !right {
                return;
            }
            // (The viewer pings from the socket it receives on. A router on the way gave it another port.)
            if let (U_PING, true, Way::Udp(a)) = (ty, opened, from) {
                if pr.addr.as_ref().is_some_and(|old| !old.same(from)) {
                    log(format!("client UDP endpoint now {a}"));
                    pr.addr = Some(from.clone());
                }
            }
            pr.last_rx_us = recv_us;
            (pr.token, pr.telemetry, pr.handlers.clone(), Target { way: from.clone(), seal: pr.seal.clone() })
        };
        let mut r = Reader::new(&p[8..]);
        match ty {
            U_HELLO => {
                let is_new = {
                    let mut pr = self.peer.write().unwrap();
                    let new = !pr.addr.as_ref().is_some_and(|a| a.same(from));
                    pr.addr = Some(from.clone());
                    new
                };
                if is_new {
                    match from {
                        Way::Udp(a) => log(format!("client UDP endpoint {a}")),
                        Way::Engine(_) => log("client ready for video over FastPeer"),
                    }
                    if let Some(h) = handlers {
                        (h.ready)();
                    }
                }
                self.wake();
            }
            U_MOUSE_MOVE => {
                let (Some(seq), Some(x), Some(y)) = (r.u32(), r.u16(), r.u16()) else { return };
                {
                    let mut pr = self.peer.write().unwrap();
                    // Drop reordered (older) moves; tolerate wrap-around.
                    if seq.wrapping_sub(pr.last_mouse_seq) > 1 << 31 || seq == pr.last_mouse_seq {
                        return;
                    }
                    pr.last_mouse_seq = seq;
                }
                if let Some(h) = handlers {
                    (h.mouse_move)(x, y);
                }
            }
            U_MOUSE_REL => {
                // Deltas add up: never drop these as "old".
                let (Some(_), Some(dx), Some(dy)) = (r.u32(), r.u16(), r.u16()) else { return };
                if let Some(h) = handlers {
                    (h.mouse_rel)(dx as i16, dy as i16);
                }
            }
            U_NACK => {
                let (Some(fid), Some(n)) = (r.u32(), r.u16()) else { return };
                let mut idx = Vec::with_capacity(n as usize);
                for _ in 0..n {
                    let Some(i) = r.u16() else { return };
                    idx.push(i);
                }
                let mut q = self.q.lock().unwrap();
                q.nacks.push((fid, idx, cur));
                q.wake = true;
                self.cv.notify_one();
            }
            U_AUDIO_NACK => {
                let mut q = self.q.lock().unwrap();
                while let Some(seq) = r.u32() {
                    q.audio_nacks.push((seq, cur));
                }
                q.wake = true;
                self.cv.notify_one();
            }
            U_PING => {
                let Some(t0) = r.u64() else { return };
                let mut w = Writer::with_capacity(32);
                w.udp_header(U_PONG, 0, cur).u64(t0);
                if telem {
                    w.u64(recv_us);
                }
                w.u64(now_us());
                self.send_raw(&w.0, &to);
            }
            U_PROBE_ANSWER => {
                let (Some(id), Some(got), Some(count), Some(bytes), Some(span_us)) = (r.u32(), r.u16(), r.u16(), r.u32(), r.u32()) else { return };
                if let Some(h) = handlers {
                    (h.train)(Train { id, got: got as u32, count: count as u32, bytes, span_us });
                }
            }
            U_TELEMETRY if telem => {
                if let (Some(t), Some(h)) = (ClientTelemetry::parse(&p[8..]), handlers) {
                    if t.rtt_min_us > 0 {
                        self.rtt_us.store(t.rtt_min_us as u64, Relaxed);
                    }
                    (h.telemetry)(t);
                }
            }
            _ => {}
        }
    }

    fn wake(&self) {
        let mut q = self.q.lock().unwrap();
        q.wake = true;
        self.cv.notify_one();
    }

    fn target(&self) -> (Option<Target>, u32) {
        let p = self.peer.read().unwrap();
        (p.addr.clone().map(|way| Target { way, seal: p.seal.clone() }), p.token)
    }

    /// One packet, now or not at all.
    fn send_raw(&self, pkt: &[u8], to: &Target) {
        thread_local!(static SEALED: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) });
        match (&to.way, &to.seal) {
            (Way::Udp(a), Some(seal)) => SEALED.with_borrow_mut(|out| {
                seal.packet(pkt, out);
                self.send_bytes(out, *a);
            }),
            (Way::Udp(a), None) => self.send_bytes(pkt, *a),
            (Way::Engine(s), _) => {
                let ch = match pkt[2] {
                    U_VIDEO | U_HEARTBEAT | U_FEC | U_PROBE => CH_VIDEO,
                    U_AUDIO | U_AUDIO_FEC => CH_SOUND,
                    _ => CH_INPUT,
                };
                // (While it looks for another path nothing goes, which is no sign of a slow one.)
                if s.send(ch, pkt, &[]).is_err() && !s.info().recovering {
                    self.stats.send_errors.fetch_add(1, Relaxed);
                }
            }
        }
    }

    fn send_bytes(&self, pkt: &[u8], to: SocketAddr) {
        for attempt in 0..4 {
            match self.sock.send_to(pkt, to) {
                Ok(_) => return,
                Err(e) if attempt < 3 && send_buffer_full(&e) => std::thread::sleep(Duration::from_micros(50)),
                Err(_) => break,
            }
        }
        self.stats.send_errors.fetch_add(1, Relaxed);
    }
}

/// The socket's send buffer is full for now (macOS says ENOBUFS when Wi-Fi is busy): worth a
/// few short retries rather than a lost packet that reads as loss.
fn send_buffer_full(e: &std::io::Error) -> bool {
    #[cfg(unix)]
    if e.raw_os_error() == Some(libc::ENOBUFS) {
        return true;
    }
    e.kind() == std::io::ErrorKind::WouldBlock
}

/// The send thread paces sub-millisecond: it must not wait behind encoder or UI threads.
#[cfg(windows)]
pub fn raise_priority() {
    unsafe {
        use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }
}

/// macOS: the user-interactive QoS class, as the host's UDP threads always had there.
#[cfg(target_os = "macos")]
pub fn raise_priority() {
    unsafe {
        let _ = libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE, 0);
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn raise_priority() {}

/// An access unit kept for NACK retransmits.
struct Entry {
    data: Vec<u8>,
    flags: u8,
    capture_us: u64,
    frame_id: u32,
    token: u32,
    count: usize,
    /// Bytes per fragment.
    unit: usize,
    /// VIDEO_F_SMALL, if the unit is the smaller one of the two.
    small: u8,
    sent: Cell<usize>,
    /// When the first went out.
    sent_us: u64,
    /// When each fragment was last retransmitted (now_us, 0 = never).
    rtx_at: Vec<Cell<u64>>,
}

/// State owned by the send thread.
struct Sender {
    udp: Arc<Udp>,
    gen: u64,
    history: HashMap<u32, Rc<Entry>>,
    order: VecDeque<u32>,
    /// The last sound packets, with their sequence numbers.
    sound: VecDeque<(u32, Vec<u8>)>,
    /// Repair packets per block beyond what the loss calls for: more while the viewer has to ask for
    /// packets all the same (they get lost in bunches).
    extra_rows: f64,
    /// Bytes that may be sent again now (`may_resend`), and when that was.
    resend: (f64, u64),
    /// Of the padding (`Udp::set_far`), what didn't make a whole row yet.
    pad: f64,
    /// Waits for the viewer's address, and for the first frame to go out before it.
    train: Option<(u32, u32)>,
    last_frame_id: u32,
    last_send: Option<Instant>,
    pace_next: Option<Instant>,
    mbps: u64,
    scratch: Vec<u8>,
    /// The path fell behind, or is gone (an engine session): frames are left out until a keyframe comes.
    /// When one was last asked for.
    skipping: Option<Instant>,
    /// The engine session had no room for a packet since the last frame began.
    blocked: bool,
}

/// A frame that waited longer than this for an engine session is not worth sending any more: it
/// and those after it would only arrive later and later.
const STALE_US: u64 = 300_000;
/// How long a fragment waits for room in an engine session. The path has broken down then.
const STUCK: Duration = Duration::from_millis(500);

impl Sender {
    fn new(udp: Arc<Udp>) -> Self {
        Sender {
            udp,
            gen: 0,
            history: HashMap::new(),
            order: VecDeque::new(),
            sound: VecDeque::new(),
            extra_rows: 0.0,
            resend: (0.0, 0),
            pad: 0.0,
            train: None,
            last_frame_id: 0,
            last_send: None,
            pace_next: None,
            mbps: DEFAULT_PACE_MBPS,
            scratch: vec![0u8; VIDEO_HEADER + MAX_PAYLOAD],
            skipping: None,
            blocked: false,
        }
    }

    fn run(mut self) {
        while !self.udp.closed.load(Relaxed) {
            let mut video = None;
            let mut has_high;
            {
                let mut q = self.udp.q.lock().unwrap();
                if q.gen != self.gen {
                    self.gen = q.gen;
                    self.history.clear();
                    self.order.clear();
                    self.sound.clear();
                    self.extra_rows = 0.0;
                    self.train = None;
                    self.last_frame_id = 0;
                    self.last_send = None;
                    self.pace_next = None;
                    self.skipping = None;
                    self.blocked = false;
                }
                has_high = q.has_high();
                if !has_high {
                    video = q.video.pop_front();
                }
                self.train = q.train.take().or(self.train);
                if !has_high && video.is_none() {
                    // Idle: wait for work or the next heartbeat.
                    let wait = match self.last_send {
                        Some(t) if self.last_frame_id != 0 => {
                            Duration::from_millis(20).saturating_sub(t.elapsed()).max(Duration::from_millis(1))
                        }
                        _ => Duration::from_millis(50),
                    };
                    if !q.wake {
                        q = self.udp.cv.wait_timeout(q, wait).unwrap().0;
                    }
                    q.wake = false;
                    has_high = false;
                }
            }
            self.mbps = self.udp.pace_mbps.load(Relaxed).max(MIN_PACE_MBPS);
            if has_high {
                self.drain_high();
            }
            if let Some(job) = video {
                self.process_video(job);
            } else if let (Some((id, kbps)), true, (Some(to), cur)) = (self.train, self.last_frame_id != 0, self.udp.target()) {
                self.train = None;
                self.process_train(id, kbps, &to, cur);
            }
            if self.last_frame_id != 0 && self.last_send.is_some_and(|t| t.elapsed() >= Duration::from_millis(20)) {
                self.heartbeat();
            }
        }
    }

    /// Absolute byte-based schedule with 16 KB of burst credit. Windows spins for short waits (its
    /// sleeps are too coarse for sub-millisecond pacing); macOS sleeps up to 2 ms, its timers are
    /// fine enough and a spin costs a core.
    fn charge(&mut self, wire: usize, allow_wait: bool) {
        let now = Instant::now();
        let burst = Duration::from_nanos(16_384 * 8_000 / self.mbps);
        let floor = now.checked_sub(burst).unwrap_or(now);
        let next = match self.pace_next {
            Some(t) if t >= floor => t,
            _ => floor,
        };
        let next = next + Duration::from_nanos(wire as u64 * 8_000 / self.mbps);
        self.pace_next = Some(next);
        if !allow_wait || next <= now {
            return;
        }
        let wait = next - now;
        if wait >= Duration::from_micros(80) {
            #[cfg(windows)]
            {
                if wait > Duration::from_millis(2) {
                    std::thread::sleep(wait - Duration::from_millis(1));
                }
                while Instant::now() < next {
                    std::hint::spin_loop();
                }
            }
            #[cfg(not(windows))]
            std::thread::sleep(wait.min(Duration::from_millis(2)));
        }
    }

    fn send_fragment(&mut self, e: &Entry, idx: usize, to: &Target) -> usize {
        let start = idx * e.unit;
        let end = (start + e.unit).min(e.data.len());
        let n = end.saturating_sub(start);
        let s = &mut self.scratch;
        s[0..2].copy_from_slice(&MAGIC.to_le_bytes());
        s[2] = U_VIDEO;
        s[3] = e.flags | e.small;
        s[4..8].copy_from_slice(&e.token.to_le_bytes());
        s[8..12].copy_from_slice(&e.frame_id.to_le_bytes());
        s[12..14].copy_from_slice(&(idx as u16).to_le_bytes());
        s[14..16].copy_from_slice(&(e.count as u16).to_le_bytes());
        s[16..24].copy_from_slice(&e.capture_us.to_le_bytes());
        s[VIDEO_HEADER..VIDEO_HEADER + n].copy_from_slice(&e.data[start..end]);
        let len = VIDEO_HEADER + n;
        let pkt = std::mem::take(&mut self.scratch);
        self.send_picture(&pkt[..len], to);
        self.scratch = pkt;
        len
    }

    /// A packet of the picture, or one that repairs it.
    fn send_picture(&mut self, pkt: &[u8], to: &Target) {
        match &to.way {
            Way::Udp(_) => self.udp.send_raw(pkt, to),
            Way::Engine(s) => self.send_waiting(s, pkt, to),
        }
    }

    /// A video packet, once the engine session has room for it. The kernel does the same for a
    /// socket: what the path doesn't take has to be noticed here, where frames can be left out.
    fn send_waiting(&mut self, s: &Session, pkt: &[u8], to: &Target) {
        let mut since = None;
        loop {
            match s.send(CH_VIDEO, pkt, &[]) {
                Ok(()) => return,
                // Its path is gone: the rest of the frame would only come late.
                Err(engine::EAGAIN) if s.info().recovering => return,
                Err(engine::EAGAIN) => {
                    let since = *since.get_or_insert_with(Instant::now);
                    if since.elapsed() >= STUCK || self.udp.target().1 == 0 {
                        break;
                    }
                    self.blocked = true;
                    // The sound has a queue of its own there.
                    self.send_sound(to);
                    s.wait(ON_WRITABLE, Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
        self.udp.stats.send_errors.fetch_add(1, Relaxed);
    }

    /// Whether `bytes` more may be sent again: half the bitrate at most, and no more at once than a fifth
    /// of a second of it. A full link loses that too. (The viewer asks again.)
    fn may_resend(&mut self, bytes: usize) -> bool {
        let per_us = self.udp.far_kbps.load(Relaxed) as f64 / 8_000.0;
        if self.udp.far_rtt_us.load(Relaxed) == 0 || per_us == 0.0 {
            return true;
        }
        let (now, most) = (now_us(), (per_us * 200_000.0).max(20_000.0));
        let (left, then) = self.resend;
        self.resend = ((left + now.saturating_sub(then) as f64 * per_us * 0.5).min(most), now);
        self.resend.0 >= bytes as f64
    }

    /// The repair packets of a frame just sent.
    fn send_repair(&mut self, e: &Entry, to: &Target) {
        let blocks = uulan_core::fec::blocks(e.count);
        let loss = self.udp.loss_ppm.load(Relaxed) as f64 / 1e6;
        let k = e.count.div_ceil(blocks);
        let key = e.flags & VIDEO_F_KEY != 0;
        let mut rows = uulan_core::fec::rows_for(k, loss, key, self.udp.far_rtt_us.load(Relaxed));
        if !self.udp.full.load(Relaxed) {
            rows = (rows + self.extra_rows.round() as usize).min(uulan_core::fec::most_rows(k, loss));
        }
        self.pad = (self.pad + k as f64 * self.udp.pad_ppm.load(Relaxed) as f64 / 1e6).min(8.0);
        let rows = (rows + self.pad as usize).min(k.max(2)).min(uulan_core::fec::MAX_ROWS);
        self.pad = self.pad.fract();
        // One frame in 250 asked for is fine; fewer where that takes long.
        let far = uulan_core::fec::trips(self.udp.far_rtt_us.load(Relaxed));
        self.extra_rows = (self.extra_rows - 0.002 / (far * far)).max(0.0);
        self.udp.extra_ppm.store((self.extra_rows * 1e6) as u64, Relaxed);
        if blocks > u8::MAX as usize || e.data.is_empty() {
            return;
        }
        let flags = e.flags | e.small;
        for (i, p) in uulan_core::fec::repair(&e.data, e.unit, rows).iter().enumerate() {
            let mut w = Writer::with_capacity(32 + p.len());
            w.udp_header(U_FEC, flags, e.token)
                .u32(e.frame_id)
                .u16(i as u16)
                .u16(e.count as u16)
                .u64(e.capture_us)
                .u8(blocks as u8)
                .u8(rows as u8)
                .u32(e.data.len() as u32)
                .bytes(p);
            self.send_picture(&w.0, to);
            self.udp.stats.repair_bytes.fetch_add(p.len() as u64, Relaxed);
            self.charge(w.0.len() + 42, true);
        }
    }

    /// 20 ms of packets at `kbps`, one after the other. Over a link that carries less they arrive
    /// further apart.
    fn process_train(&mut self, id: u32, kbps: u32, to: &Target, token: u32) {
        self.mbps = (kbps as u64).div_ceil(1000).max(MIN_PACE_MBPS);
        // (In one piece on every path of an engine session.)
        let size = if matches!(to.way, Way::Engine(_)) { ENGINE_SMALL_PAYLOAD } else { PROBE_BYTES };
        let count = (kbps as usize * 20 / (size * 8)).clamp(15, 160);
        // (No burst at the start.)
        self.pace_next = Some(Instant::now());
        for i in 0..count {
            let mut w = Writer::with_capacity(size);
            w.udp_header(U_PROBE, 0, token).u32(id).u16(i as u16).u16(count as u16);
            w.0.resize(size, 0);
            self.send_picture(&w.0, to);
            self.charge(size + 42, i + 1 < count);
        }
    }

    /// After each AUDIO_GROUP sound packets: one to replace any of them.
    fn send_sound_repair(&mut self, to: &Target, token: u32) {
        let Some(&(last, _)) = self.sound.back() else { return };
        if last as usize % AUDIO_GROUP != 0 || self.sound.len() < AUDIO_GROUP {
            return;
        }
        let group = self.sound.range(self.sound.len() - AUDIO_GROUP..);
        let first = last.wrapping_sub(AUDIO_GROUP as u32 - 1);
        if group.clone().next().is_some_and(|(s, _)| *s != first) {
            return;
        }
        let mut sum = vec![0u8; group.clone().map(|(_, p)| p.len() - 8).max().unwrap_or(0)];
        for (_, p) in group {
            sum.iter_mut().zip(&p[8..]).for_each(|(s, b)| *s ^= b);
        }
        let mut w = Writer::with_capacity(16 + sum.len());
        w.udp_header(U_AUDIO_FEC, 0, token).u32(first).u8(AUDIO_GROUP as u8).bytes(&sum);
        self.udp.send_raw(&w.0, to);
    }

    /// New sound packets, and those asked for again.
    fn send_sound(&mut self, to: &Target) {
        let (audio, audio_nacks) = {
            let mut q = self.udp.q.lock().unwrap();
            (std::mem::take(&mut q.audio), std::mem::take(&mut q.audio_nacks))
        };
        let cur = self.udp.target().1;
        for (seq, tok) in audio_nacks {
            if let Some((_, pkt)) = self.sound.iter().find(|(s, _)| *s == seq && tok == cur) {
                self.udp.send_raw(pkt, to);
            }
        }
        for (seq, pkt, tok) in audio {
            if tok == cur {
                self.udp.send_raw(&pkt, to);
                if self.sound.len() == SOUND_HISTORY {
                    self.sound.pop_front();
                }
                self.sound.push_back((seq, pkt));
                if self.udp.sends_repair() {
                    self.send_sound_repair(to, cur);
                }
            }
        }
    }

    fn drain_high(&mut self) {
        let nacks = std::mem::take(&mut self.udp.q.lock().unwrap().nacks);
        let (Some(to), cur) = self.udp.target() else {
            let mut q = self.udp.q.lock().unwrap();
            q.audio.clear();
            q.audio_nacks.clear();
            return;
        };
        if cur == 0 {
            return;
        }
        self.send_sound(&to);
        let mut retrans = 0u64;
        let mut deduped = 0u64;
        let mut bytes = 0usize;
        let now = now_us();
        let dedupe = self.udp.rtt_us.load(Relaxed).clamp(RTX_DEDUPE_US, RTX_DEDUPE_MAX_US);
        let fresh = |e: &Entry, i: usize, deduped: &mut u64| {
            let t = e.rtx_at[i].get();
            if t != 0 && now.saturating_sub(t) < dedupe {
                *deduped += 1;
                return false;
            }
            e.rtx_at[i].set(now);
            true
        };
        for (fid, idx, tok) in nacks {
            if tok != cur {
                continue;
            }
            let Some(e) = self.history.get(&fid).cloned() else { continue };
            if e.token != cur {
                continue;
            }
            let limit = e.sent.get();
            if limit == 0 {
                continue;
            }
            if idx.is_empty() {
                for i in 0..limit {
                    if !self.may_resend(e.unit) {
                        break;
                    }
                    if !fresh(&e, i, &mut deduped) {
                        continue;
                    }
                    let len = self.send_fragment(&e, i, &to);
                    (retrans, bytes) = (retrans + 1, bytes + len);
                    self.resend.0 -= len as f64;
                    self.charge(len + 42, limit > 4);
                }
            } else {
                let pace = idx.len() > 4;
                // On a far link one that gets lost again costs another round trip: a few go twice.
                let twice = self.udp.far_rtt_us.load(Relaxed) != 0 && idx.len() <= 8;
                if twice && e.rtx_at.iter().all(|t| t.get() == 0) {
                    self.extra_rows = (self.extra_rows + 0.5).min(MAX_EXTRA_ROWS);
                }
                let mut again = Vec::new();
                for i in idx {
                    if !self.may_resend(e.unit) {
                        break;
                    }
                    if (i as usize) < limit && fresh(&e, i as usize, &mut deduped) {
                        let len = self.send_fragment(&e, i as usize, &to);
                        (retrans, bytes) = (retrans + 1, bytes + len);
                        self.resend.0 -= len as f64;
                        self.charge(len + 42, pace);
                        if twice {
                            again.push(i as usize);
                        }
                    }
                }
                for i in again {
                    if !self.may_resend(e.unit) {
                        break;
                    }
                    let len = self.send_fragment(&e, i, &to);
                    bytes += len;
                    self.resend.0 -= len as f64;
                    self.charge(len + 42, false);
                }
            }
        }
        if retrans > 0 {
            self.udp.stats.retransmits.fetch_add(retrans, Relaxed);
            self.udp.stats.resent_bytes.fetch_add(bytes as u64, Relaxed);
        }
        if deduped > 0 {
            self.udp.stats.retx_deduped.fetch_add(deduped, Relaxed);
        }
    }

    /// Whether a frame isn't sent because the engine session fell too far behind.
    fn leave_out(&mut self, job: &VideoJob, s: &Session) -> bool {
        if s.info().recovering {
            // The next frame that goes is a keyframe: asked for once there is a path again.
            self.skipping = Some(Instant::now());
            return true;
        }
        self.udp.queue_peak.fetch_max(s.channel_stats(CH_VIDEO).send_queued as u64, Relaxed);
        if job.flags & VIDEO_F_KEY != 0 {
            self.skipping = None;
            return false;
        }
        let waited = match job.encode_done_us {
            0 => 0,
            t => now_us().saturating_sub(t),
        };
        if self.skipping.is_none() && waited < STALE_US {
            return false;
        }
        if self.skipping.is_none_or(|t| t.elapsed() >= Duration::from_millis(500)) {
            if self.skipping.is_none() {
                log(format!("the path is {} ms behind: leaving frames out until a keyframe", waited / 1000));
            }
            self.skipping = Some(Instant::now());
            let h = self.udp.peer.read().unwrap().handlers.clone();
            if let Some(h) = h {
                (h.ready)();
            }
        }
        true
    }

    /// How long this frame waits for the engine session's path: for what is before it in the queue, and
    /// behind frames that found no room there.
    fn note_wait(&mut self, job: &VideoJob, s: &Session, delivered_bps: u64) {
        let kbps = (delivered_bps / 1000).max(self.udp.far_kbps.load(Relaxed)).max(1);
        let mut us = s.channel_stats(CH_VIDEO).send_queued as u64 * 8_000 / kbps;
        if std::mem::take(&mut self.blocked) && job.encode_done_us != 0 {
            us += now_us().saturating_sub(job.encode_done_us);
        }
        let mut sm = self.udp.samplers.lock().unwrap();
        let (least, most) = sm.waited_us.unwrap_or((us, us));
        sm.waited_us = Some((least.min(us), most.max(us)));
    }

    fn process_video(&mut self, job: VideoJob) {
        let total = job.data.len() as i64;
        let (to, cur) = self.udp.target();
        let (Some(to), true) = (to, cur != 0 && job.token == cur) else {
            self.udp.backlog.fetch_sub(total, Relaxed);
            return;
        };
        let (unit, small) = match &to.way {
            Way::Engine(s) => {
                if self.leave_out(&job, s) {
                    self.udp.backlog.fetch_sub(total, Relaxed);
                    return;
                }
                let st = s.stats();
                self.note_wait(&job, s, st.delivery_rate_bps);
                // What the path takes in one piece may change with the path: looked up per frame.
                self.udp.lossless.store(st.lossless, Relaxed);
                match st.datagram_efficient as usize {
                    n if n >= VIDEO_HEADER + ENGINE_PAYLOAD => (ENGINE_PAYLOAD, 0),
                    _ => (ENGINE_SMALL_PAYLOAD, VIDEO_F_SMALL),
                }
            }
            Way::Udp(_) if self.udp.small.load(Relaxed) => (SMALL_PAYLOAD, VIDEO_F_SMALL),
            Way::Udp(_) => (MAX_PAYLOAD, 0),
        };
        let count = job.data.len().div_ceil(unit).max(1);
        if count > u16::MAX as usize {
            self.udp.backlog.fetch_sub(total, Relaxed);
            return;
        }
        let tx_start = now_us();
        let encode_done_us = job.encode_done_us;
        let e = Rc::new(Entry {
            data: job.data,
            flags: job.flags,
            capture_us: job.capture_us,
            frame_id: job.frame_id,
            token: job.token,
            count,
            unit,
            small,
            sent: Cell::new(0),
            sent_us: tx_start,
            rtx_at: vec![Cell::new(0); count],
        });
        if e.flags & VIDEO_F_KEY != 0 && self.udp.full.load(Relaxed) {
            // The picture goes on from here: over a full link nothing from before is sent again.
            self.history.clear();
            self.order.clear();
        }
        // In the history before packet 0, so mid-frame NACKs for sent fragments are served.
        self.history.insert(e.frame_id, e.clone());
        self.order.push_back(e.frame_id);
        let far_rtt = self.udp.far_rtt_us.load(Relaxed);
        // (The viewer asks up to three times.)
        let keep_us = if far_rtt == 0 { 0 } else { (4 * far_rtt + 200_000).min(2_000_000) };
        while self.order.len() > HISTORY {
            let old = self.order[0];
            let wanted = self.history.get(&old).is_some_and(|o| tx_start.saturating_sub(o.sent_us) < keep_us);
            if wanted && self.order.len() <= FAR_HISTORY {
                break;
            }
            self.order.pop_front();
            self.history.remove(&old);
        }
        // A far link's narrowest part may be slow: nothing goes out faster than the rate for it.
        let paced = count > 16 || far_rtt != 0;
        let mut unsent = total;
        for i in 0..count {
            let len = self.send_fragment(&e, i, &to);
            e.sent.set(i + 1);
            let payload = (len - VIDEO_HEADER) as i64;
            unsent -= payload;
            self.udp.backlog.fetch_sub(payload, Relaxed);
            if paced {
                if (i + 1) % 4 == 0 && i + 1 < count {
                    let has_high = {
                        let q = self.udp.q.lock().unwrap();
                        q.has_high()
                    };
                    if has_high {
                        self.drain_high();
                    }
                }
                self.charge(len + 42, i + 1 < count);
            } else {
                self.charge(len + 42, false);
            }
        }
        if unsent != 0 {
            self.udp.backlog.fetch_sub(unsent, Relaxed);
        }
        if self.udp.sends_repair() {
            self.send_repair(&e, &to);
        }
        self.last_frame_id = e.frame_id;
        // The viewer then knows the whole frame is sent and NACKs a lost last fragment at once,
        // not a frame interval later when the next frame shows up.
        self.heartbeat();
        let tx_done = now_us();
        {
            let mut sm = self.udp.samplers.lock().unwrap();
            if encode_done_us != 0 {
                sm.send_queue.record(tx_start.saturating_sub(encode_done_us));
            }
            sm.tx_pace.record(tx_done.saturating_sub(tx_start));
            sm.cap_to_tx.record(tx_start.saturating_sub(e.capture_us));
        }
        let s = &self.udp.stats;
        s.frames.fetch_add(1, Relaxed);
        s.bytes.fetch_add(total as u64, Relaxed);
        s.cap_to_tx_sum_us.fetch_add(tx_start.saturating_sub(e.capture_us), Relaxed);
    }

    /// U_HEARTBEAT with the last frame sent: right after each frame, and every 20 ms when idle.
    fn heartbeat(&mut self) {
        self.last_send = Some(Instant::now());
        let (Some(to), cur) = self.udp.target() else { return };
        if cur == 0 {
            return;
        }
        let mut w = Writer::with_capacity(12);
        w.udp_header(U_HEARTBEAT, 0, cur).u32(self.last_frame_id);
        self.udp.send_raw(&w.0, &to);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: u32 = 7;

    fn session() -> (Arc<Udp>, UdpSocket) {
        let udp = Udp::bind(0).unwrap();
        udp.start();
        let handlers = Handlers {
            ready: Box::new(|| {}),
            mouse_move: Box::new(|_, _| {}),
            mouse_rel: Box::new(|_, _| {}),
            telemetry: Box::new(|_| {}),
            train: Box::new(|_| {}),
        };
        udp.begin_session(TOKEN, Caller::Lan(Ipv4Addr::LOCALHOST), true, None, handlers);
        let viewer = UdpSocket::bind(("127.0.0.1", 0)).unwrap();
        viewer.connect(("127.0.0.1", udp.port)).unwrap();
        (udp, viewer)
    }

    fn send(viewer: &UdpSocket, ty: u8, body: &[u8]) {
        let mut w = Writer::with_capacity(8 + body.len());
        w.udp_header(ty, 0, TOKEN);
        viewer.send(&[&w.0[..], body].concat()).unwrap();
    }

    fn hello(udp: &Udp, viewer: &UdpSocket) {
        send(viewer, U_HELLO, &[]);
        let t = Instant::now();
        while udp.target().0.is_none() {
            assert!(t.elapsed() < Duration::from_secs(5), "no hello");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn lost_sound_is_sent_again() {
        let (udp, viewer) = session();
        hello(&udp, &viewer);
        viewer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let next = || {
            let mut buf = [0u8; 2048];
            loop {
                let n = viewer.recv(&mut buf).expect("sound");
                if buf[2] == U_AUDIO {
                    return (u32::from_le_bytes(buf[8..12].try_into().unwrap()), buf[..n].to_vec());
                }
            }
        };
        let sent: Vec<_> = (0..120i16)
            .map(|i| {
                udp.send_audio(&[i; 512], 2, 48_000, i as u64, TOKEN);
                next()
            })
            .collect();
        assert_eq!(sent.iter().map(|(seq, _)| *seq).collect::<Vec<_>>(), (1..=120).collect::<Vec<_>>());
        // Too old, recent, never sent, the last one.
        let ask: Vec<u8> = [1u32, 100, 500, 120].iter().flat_map(|s| s.to_le_bytes()).collect();
        send(&viewer, U_AUDIO_NACK, &ask);
        assert_eq!([next(), next()], [sent[99].clone(), sent[119].clone()]);
        udp.close();
    }

    #[test]
    fn sound_for_a_far_viewer_is_packed() {
        let (udp, viewer) = session();
        hello(&udp, &viewer);
        viewer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        // The channel count, frames, capture time and length of the next packet.
        let next = || {
            let mut buf = [0u8; 2048];
            loop {
                let n = viewer.recv(&mut buf).expect("sound");
                if buf[2] == U_AUDIO {
                    let us = u64::from_le_bytes(buf[12..20].try_into().unwrap());
                    return (buf[24], u16::from_le_bytes([buf[25], buf[26]]), us, n);
                }
            }
        };
        udp.set_far(50_000, 0.01, 0.0, false, 8_000);
        udp.send_audio(&[7; 512], 2, 48_000, 0, TOKEN);
        assert_eq!(next(), (2, 256, 0, 8 + AUDIO_HEADER + 1024), "an older viewer");
        udp.set_opus(true);
        for i in 0..15u64 {
            udp.send_audio(&[7; 512], 2, 48_000, 1_000_000 + i * 256_000 / 48, TOKEN);
        }
        for i in 0..16u64 {
            let (ch, frames, us, n) = next();
            assert!(ch == 2 | AUDIO_OPUS && frames == 240 && n < 450, "{ch} {frames} {n}");
            assert!(us.abs_diff(1_000_000 + i * 5_000) < 10, "packet {i} at {us}");
        }
        udp.set_far(0, 0.0, 0.0, false, 0);
        udp.send_audio(&[7; 512], 2, 48_000, 2_000_000, TOKEN);
        assert_eq!(next(), (2, 256, 2_000_000, 8 + AUDIO_HEADER + 1024), "close again");
        udp.close();
    }

    /// A frame that got lost whole over a narrow far link: not all of it at once on top of the picture.
    #[test]
    fn resending_leaves_room_for_the_picture() {
        let resent = |kbps: u32| {
            let (udp, viewer) = session();
            hello(&udp, &viewer);
            udp.set_far(if kbps > 0 { 50_000 } else { 0 }, 0.01, 0.0, false, kbps);
            viewer.set_read_timeout(Some(Duration::from_millis(10))).unwrap();
            // Those that arrive within 200 ms.
            let count = || {
                let (end, mut n, mut buf) = (Instant::now() + Duration::from_millis(200), 0, [0u8; 2048]);
                while Instant::now() < end {
                    n += (viewer.recv(&mut buf).is_ok() && buf[2] == U_VIDEO) as usize;
                }
                n
            };
            udp.send_frame(vec![1; 73 * MAX_PAYLOAD], VIDEO_F_KEY, now_us(), 0, 1, TOKEN);
            assert_eq!(count(), 73);
            send(&viewer, U_NACK, &[1, 0, 0, 0, 0, 0, 0, 0]);
            let n = count();
            udp.close();
            n
        };
        assert_eq!([resent(0), resent(20_000)], [73, 73], "close by, and where there is room");
        let few = resent(500);
        assert!((10..25).contains(&few), "{few}");
    }

    /// A viewer on a full link asks for the same fragment again and again before the first copy
    /// can have arrived: one copy per round trip.
    #[test]
    fn a_fragment_is_resent_once_per_round_trip() {
        let (udp, viewer) = session();
        let send = |ty: u8, body: &[u8]| send(&viewer, ty, body);
        // Copies of the video packet that arrive within `ms`.
        let copies = |ms: u64| {
            let (end, mut n, mut buf) = (Instant::now() + Duration::from_millis(ms), 0, [0u8; 2048]);
            while let Some(left) = end.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()) {
                viewer.set_read_timeout(Some(left)).unwrap();
                if viewer.recv(&mut buf).is_ok_and(|len| len > 2 && buf[2] == U_VIDEO) {
                    n += 1;
                }
            }
            n
        };
        // Asks for fragment 0 of frame 1 five times, 20 ms apart.
        let ask = || (0..5).map(|_| { send(U_NACK, &[1, 0, 0, 0, 1, 0, 0, 0]); copies(20) }).sum::<u32>();
        let report = |rtt_us: u32| {
            let mut b = vec![0u8; 112];
            b[0] = 2;
            b[12..16].copy_from_slice(&rtt_us.to_le_bytes());
            send(U_TELEMETRY, &b);
        };

        hello(&udp, &viewer);
        udp.send_frame(vec![1; 500], VIDEO_F_KEY, now_us(), 0, 1, TOKEN);
        assert_eq!(copies(100), 1);

        report(3_000);
        assert_eq!(ask(), 5, "a fast link: every request is for a copy that was lost");
        std::thread::sleep(Duration::from_millis(10));
        report(250_000);
        std::thread::sleep(Duration::from_millis(260));
        assert_eq!(ask(), 1, "a full link: the first copy is still on its way");
        std::thread::sleep(Duration::from_millis(260));
        assert_eq!(ask(), 1, "a round trip later it is lost");
        udp.close();
    }
}
