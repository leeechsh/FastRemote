#!/usr/bin/env python3
"""Sessions through FastPeer while their network fails and changes: two devices
(crates/host-core/examples/remote_node.rs) with the real engine, on this computer.

    cargo build -p uulan-host-core --example remote_node
    tools/test-remote.py ENGINE target/debug/examples/remote_node [CASE]

ENGINE: libfastp2p built from the fastwire submodule, whose tests have the
gateway, the relay site and the network that is cut here.
The cases run at the same time, or only those that contain CASE. Everything
stays on 127.0.0.1 and needs no privileges.
"""
import json, os, random, re, shutil, socket, ssl, subprocess, sys, tempfile, threading, time
from collections import deque
from pathlib import Path

if len(sys.argv) < 3:
    raise SystemExit(__doc__)
if not ssl.HAS_TLSv1_3:
    raise SystemExit("this Python has no TLS 1.3, which the relay site needs: use another one")
WIRE = Path(__file__).resolve().parent.parent / "fastwire"
ENGINE, NODE = (Path(a).resolve() for a in sys.argv[1:3])
sys.path.insert(0, str(WIRE / "tests"))
from e2e import Between, TOKEN, alpha, bravo, without_direct  # noqa: E402
from gateway import Gateway, Probes, certificate  # noqa: E402
from relay_site import Site  # noqa: E402

OPENSSL = os.environ.get("OPENSSL_EXE") or shutil.which("openssl")


class Bad(Exception):
    pass


class Slow(Between):
    """Once `link` is set, (round trip in ms, % lost, Mbit/s), UDP between the two goes over one like that."""
    link = None

    def edit(self, sub, body):
        if self.bench.gateway.live[body["id"]][3]:
            return None  # no TCP
        without_direct(sub, body)
        if sub == 1:
            here, there = (socket.socket(socket.AF_INET, socket.SOCK_DGRAM) for _ in range(2))
            for s in (here, there):
                s.bind(("127.0.0.1", 0))
            real = {here: None, there: body["coneNatPort"]}
            self.pairs[body["id"]] = here, there, real
            for a, b in ((here, there), (there, here)):
                threading.Thread(target=self.carry, args=(a, b, real), daemon=True).start()
            body["coneNatPort"] = here.getsockname()[1]
        elif body.get("coneNatPort") and body["id"] in self.pairs:
            here, there, real = self.pairs[body["id"]]
            real[here] = body["coneNatPort"]
            body["coneNatPort"] = there.getsockname()[1]
        return body

    def carry(self, a, b, real):
        way, there = deque(), threading.Semaphore(0)

        def deliver():
            while True:
                there.acquire()
                at, data = way.popleft()
                time.sleep(max(0, at - time.monotonic()))
                if real[b]:
                    b.sendto(data, ("127.0.0.1", real[b]))
        threading.Thread(target=deliver, daemon=True).start()
        free = 0
        while True:
            data, _ = a.recvfrom(4096)
            now = at = time.monotonic()
            if self.link:
                rtt, lost, mbit = self.link
                start = max(now, free)
                if start - now > .15:
                    continue  # a router holds that much
                free = start + (len(data) + 28) * 8 / (mbit * 1e6)
                if random.random() * 100 < lost:
                    continue
                at = free + rtt / 2000
            way.append((at, data))
            there.release()


class Pair:
    """alpha controls bravo. Their packets go through `net`."""

    def __init__(self, d, direct=True, sites=0, net=Between):
        self.d, self.processes = d, {}
        d.mkdir()
        self.key, self.cert = certificate(d, OPENSSL)
        self.gateway = Gateway(self.key, self.cert, TOKEN)
        self.sites = self.gateway.sites = [Site(self.key, self.cert) for _ in range(sites)]
        self.net = net(self)
        self.net.direct = direct
        for name in (alpha, bravo):
            folder = d / f"login-{name}"
            folder.mkdir()
            shutil.copy(self.cert, folder / "ca.pem")
            (folder / "client.json").write_text(json.dumps({"CACertFile": "ca.pem", "network": {
                "ServerHost": "127.0.0.1", "ServerPort": self.net.ports[name], "Token": TOKEN, "AutoPortMapping": False,
                "UDPSTUNServers": [], "TCPSTUNServers": [], "TCPNatProbe": ""}}))
            subprocess.run([NODE, "login", d / name, folder / "client.json", name], check=True, env=self.env(), timeout=20)

    def env(self, **more):
        return {**os.environ, "FASTREMOTE_ENGINE": str(ENGINE), "FASTPEER_SITE_CA": str(self.cert), **more}

    def run(self, what, *args, **env):
        with open(self.d / f"{what}.log", "wb") as out:
            self.processes[what] = subprocess.Popen([NODE, *map(str, args)], cwd=self.d, stdin=subprocess.PIPE, stdout=out,
                                                    stderr=subprocess.STDOUT, env=self.env(**env))
        return self.processes[what]

    def text(self, what):
        f = self.d / f"{what}.log"
        return f.read_text(errors="replace") if f.exists() else ""

    def until(self, what, pattern, seconds):
        """The match, once it is there."""
        end = time.time() + seconds
        while time.time() < end:
            if m := re.search(pattern, self.text(what), re.M):
                return m
            time.sleep(.05)
        raise Bad(f"{what}: no {pattern!r} in {seconds} s")

    def host(self, name=bravo, **env):
        self.run(name, "host", self.d / name, **env)
        self.until(name, "^ONLINE", 20)

    def pair(self, **env):
        p = self.run("pair", "pair", self.d / alpha, bravo, **env)
        code = self.until(bravo, r"^CODE (\d{6})", 40)[1]
        self.until("pair", "TypeCode", 10)
        p.stdin.write(code.encode() + b"\n")
        p.stdin.flush()
        self.until("pair", "^PAIRED", 20)
        # (It leaves the gateway before the viewer takes its name there.)
        p.wait(20)

    def view(self, seconds, **env):
        self.run("view", "view", self.d / alpha, bravo, seconds, 15_000, **env)

    def picture(self):
        self.until("view", "^FILE 2 Some.true", 90)
        self.until("view", "^PATH ", 5)
        time.sleep(2)

    def done(self, gap):
        """It went on to its end, with every frame whole and none missing for longer than `gap` ms."""
        found = self.until("view", r"^DONE (\d+) frames.* (\d+) ms|^DISCONNECTED.*", 60)
        if not found[1]:
            raise Bad(found[0])
        if int(found[2]) > gap:
            raise Bad(f"no picture for {found[2]} ms")
        for bad, back in re.findall(r"(\d+) bad, \d+ missing, (\d+) backwards", self.text("view")):
            if bad != "0" or back != "0":
                raise Bad(f"{bad} bad frames, {back} backwards")
        if any(s.wrong for s in self.sites):
            raise Bad("a wrong packet at the relay site")
        return int(found[2])

    def kbps(self):
        """What the host aims at in the end."""
        return int(([15_000] + re.findall(r"^RATE \d+ fps (\d+)", self.text(bravo), re.M))[-1])

    def end(self):
        for p in self.processes.values():
            p.kill()
            p.wait()
        self.gateway.stop()


def direct(p):
    p.host()
    p.pair()
    p.view(5)
    p.picture()
    p.until("view", "^PATH (直连|局域网)", 1)
    return f"longest gap {p.done(1000)} ms"


def relayed(p):
    p.host()
    p.pair()
    p.view(5)
    p.picture()
    p.until("view", "^PATH 中继", 1)
    return f"longest gap {p.done(1000)} ms"


def cut(p, **env):
    p.host()
    p.pair(**env)
    p.view(20, **env)
    p.picture()
    for n in p.net.networks.values():
        n.down = True
    p.until("view", "^NOTICE 网络中断", 8)
    p.until(bravo, "path to the viewer is gone", 8)
    time.sleep(3)
    for n in p.net.networks.values():
        n.down = False
    p.until("view", "^NOTICE 连接已恢复", 8)
    gap = p.done(12_000)
    if p.kbps() < 10_000:
        raise Bad(f"the bitrate is down to {p.kbps()}")
    return f"longest gap {gap} ms, then {p.kbps()} kbit/s"


def proxied(p):
    """The viewer goes through the engine of a host on its own computer, as the Windows app does."""
    via = p.d / "via.json"
    p.host(alpha, PROXY_FILE=str(via))
    return cut(p, VIA_FILE=str(via))


def to_relay(p):
    p.host()
    p.pair()
    p.view(20)
    p.picture()
    p.net.direct = False
    p.until("view", "^PATH 中继", 12)
    return f"longest gap {p.done(8000)} ms"


def to_direct(p):
    p.host()
    p.pair()
    p.view(40)
    p.picture()
    p.until("view", "^PATH 中继", 1)
    p.net.direct = True
    p.until("view", "^PATH 直连", 45)
    return f"longest gap {p.done(1500)} ms"


def slow(p):
    """More is asked for than the path carries, and some gets lost."""
    p.host(FULL_HD="1")
    p.pair()
    p.net.link = 60, 1, 10
    p.view(25, NO_FILES="1")
    p.done(1000)
    said = p.until("view", r"^PICTURE first after \d+ ms, (\d+) fps, late \d+ / (\d+) / \d+ ms, stuck (\d+) ms.*", 1)
    fps, late, stuck = map(int, said.groups())
    # (A frame that has to be asked for again comes after more than 100 ms.)
    if fps < 28 or late > 130 or stuck > 1000:
        raise Bad(said[0])
    return said[0]


def lost(p):
    p.host()
    p.pair()
    p.view(60)
    p.picture()
    for n in p.net.networks.values():
        n.down = True
    begin = time.time()
    why = p.until("view", r"^DISCONNECTED.*?: (.*)", 25)[1]
    took = time.time() - begin
    if "失去联系" not in why or not 13 < took < 20:
        raise Bad(f"after {took:.1f} s: {why}")
    p.until(bravo, "^STATUS nobody", 8)
    return f"ended after {took:.1f} s"


def unheard(p):
    """The code is typed while the network is down, and the viewer leaves: the host never hears that
    it was right. They are paired all the same."""
    p.host()
    v = p.run("pair", "pair", p.d / alpha, bravo)
    code = p.until(bravo, r"^CODE (\d{6})", 40)[1]
    time.sleep(4)  # the host allows it after 2 s
    for n in p.net.networks.values():
        n.down = True
    v.stdin.write(code.encode() + b"\n")
    v.stdin.flush()
    p.until("pair", "^PAIRED", 20)
    v.wait(20)
    for n in p.net.networks.values():
        n.down = False
    said = p.until(bravo, "^remote: (?:not )?paired with .*", 25)[0]
    p.view(5)
    p.picture()
    p.done(1000)
    return said


def another_code(p):
    """Typed wrong to the end: the host forgets that it allowed this device."""
    p.host()
    v = p.run("pair", "pair", p.d / alpha, bravo)
    code = int(p.until(bravo, r"^CODE (\d{6})", 40)[1])
    time.sleep(4)
    v.stdin.write(f"{(code + 1) % 1000000:06}\n".encode() * 3)
    v.stdin.flush()
    p.until("pair", "^NOT PAIRED .*配对码不一致", 20)
    said = p.until(bravo, "^remote: (?:not )?paired with .*", 20)[0]
    book = json.loads((p.d / bravo / "remote.json").read_text())
    if "not paired" not in said or book["viewers"]:
        raise Bad([said, book["viewers"]])
    return said


def refused(words):
    def case(p):
        p.run("pair", "pair", p.d / alpha, bravo)
        return p.until("pair", f"^NOT PAIRED .*{words}.*", 40)[0]
    return case


def guessing(p):
    p.host()
    p.pair()
    p.run("guess", "guess", p.d / alpha, bravo)
    p.until("guess", "^GUESSED", 60)
    said = re.findall(r"^GUESS \d (.*)", p.text("guess"), re.M)
    # Five are free; then not even the right one gets in for a while.
    if [("太多次" in s, "密码不对" in s) for s in said] != [(False, True)] * 5 + [(True, False)] * 2:
        raise Bad(said)
    return said[-1]


def another_key(p):
    """Two computers of one account need no pairing, but one that comes back with another key is asked about."""
    for name in (alpha, bravo):
        f = p.d / name / "remote-login.json"
        login = json.loads(f.read_text())
        login["account"] = {"site": "", "provider": "", "label": "", "node": name, "key": ""}
        f.write_text(json.dumps(login))

    def connect(what):
        p.run(what, "trust", p.d / alpha, bravo).wait(60)
        return re.findall("^(?:FIRST|TRUSTED) .*", p.text(what), re.M)
    p.host()
    if [connect(f"trust{i}") for i in range(2)] != [["FIRST CONNECTED new keys []"]] * 2:
        raise Bad(p.text("trust0") + p.text("trust1"))
    p.processes[bravo].kill()
    p.processes[bravo].wait()
    (p.d / bravo / "remote-key").unlink()
    p.host()
    first, then = connect("trust2")
    if "密钥和以前不同" not in first or bravo not in first or then != "TRUSTED CONNECTED new keys []":
        raise Bad([first, then])
    if len(connect("trust3")) != 1:
        raise Bad(p.text("trust3"))
    return first


def old_gateway(p):
    p.gateway.knows_meetings = False
    return refused("升级网关")(p)


CASES = {
    "a direct path": (direct, {}),
    "a relay site": (relayed, dict(direct=False, sites=1)),
    "the network fails for a while": (cut, {}),
    "the same through another process's engine": (proxied, {}),
    "from a direct path to the relay": (to_relay, dict(sites=1)),
    "from the relay to a direct path": (to_direct, dict(direct=False, sites=1)),
    "a slow path that loses packets": (slow, dict(net=Slow)),
    "the network fails for good": (lost, {}),
    "guessing the password": (guessing, {}),
    "the end of pairing gets lost": (unheard, {}),
    "another code is typed": (another_code, {}),
    "a computer of the account with another key": (another_key, {}),
    "the other device is offline": (refused("不在线"), {}),
    "no path at all": (lambda p: (p.host(), refused("没有可用的中继")(p))[1], dict(direct=False)),
    "an old gateway": (old_gateway, {}),
}


def main():
    Probes()
    failed, lock = [], threading.Lock()
    with tempfile.TemporaryDirectory(prefix="fr-remote-") as top:
        def one(i, what, case, how):
            p, begin = None, time.time()
            try:
                p = Pair(Path(top) / str(i), **how)
                said = case(p)
                with lock:
                    print(f"PASS {what}: {said} ({time.time() - begin:.0f} s)", flush=True)
            except Exception as e:
                with lock:
                    failed.append(what)
                    print(f"FAIL {what}: {type(e).__name__} {e}", flush=True)
                    for f in sorted(p.d.glob("*.log")) if p else ():
                        print(f"--- {f.name}\n{f.read_text(errors='replace')[-3000:]}")
            finally:
                if p:
                    p.end()
        threads = [threading.Thread(target=one, args=(i, what, *c)) for i, (what, c) in enumerate(CASES.items())
                   if "".join(sys.argv[3:4]) in what]
        for t in threads:
            t.start()
            time.sleep(.3)
        for t in threads:
            t.join()
    raise SystemExit(f"{len(failed)} failed" if failed else 0)


if __name__ == "__main__":
    main()
