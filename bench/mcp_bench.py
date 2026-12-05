#!/usr/bin/env python3
"""Benchmark collabvnc-server's MCP endpoint: how fast each tool answers, and
whether an agent using it slows the VNC stream for the people watching.

Three parts, all on by default, and a fourth on its own:

  hold      With no viewer connected, the server's CPU before a screenshot,
            just after one, and 12-17 s after (only for a server it starts).

  latency   Calls each read-only tool N times and reports min / median / p95 /
            max milliseconds and how much came back (text, image bytes).
            Input tools (move_mouse, key) only with --input: they move the
            mouse and press Shift on the host.

  stream    A small VNC client counts the frames the server sends while a
            window animates (60 fps, opened by this script), first with no
            agent, then while an agent calls one tool after another. The
            difference is what the agent costs the stream.

  idle      (--only idle) What MCP costs when nobody uses it. Starts servers
            in turn with MCP off, on but never called, and on after an agent
            used it and went quiet (--idle-wait seconds, default 65), several
            rounds (--rounds), and measures each one's CPU with no viewer and
            then its stream. The three should match.

By default it starts its own server (target/release/collabvnc-server.exe, or
--server) on spare ports with --mcp, a fresh data folder and a trace, and
stops it at the end; it leaves any server you already run alone. Or point it
at a running one with --url and --vnc (and --token).

Standard library only (Python 3.8+). Examples:

  python bench/mcp_bench.py
  python bench/mcp_bench.py --only latency --repeat 30 --out results.json
  python bench/mcp_bench.py --only stream --seconds 15 --load screenshot,zoom
  python bench/mcp_bench.py --url http://127.0.0.1:8080/mcp --vnc 127.0.0.1:5900 \\
      --token "$(collabvnc-server --mcp-token)"
"""

import argparse
import base64
import http.client
import json
import os
import socket
import statistics
import struct
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

# ---------------------------------------------------------------- MCP client


class Mcp:
    """MCP's Streamable HTTP transport, one keep-alive connection."""

    def __init__(self, url, token, name="collabvnc-bench"):
        u = urllib.parse.urlparse(url)
        self.host, self.port, self.path = u.hostname, u.port or 80, u.path or "/mcp"
        self.token = token
        self.conn = None
        self.session = None
        self.next_id = 0
        self.rpc("initialize", {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": {"name": name, "version": "1"},
        })
        self.rpc("notifications/initialized", notify=True)

    def _post(self, body):
        for attempt in (1, 2):
            try:
                if self.conn is None:
                    self.conn = http.client.HTTPConnection(self.host, self.port, timeout=180)
                headers = {
                    "Authorization": "Bearer " + self.token,
                    "Content-Type": "application/json",
                    "Accept": "application/json, text/event-stream",
                }
                if self.session:
                    headers["Mcp-Session-Id"] = self.session
                self.conn.request("POST", self.path, body=body, headers=headers)
                r = self.conn.getresponse()
                self.session = r.getheader("Mcp-Session-Id") or self.session
                return r.status, r.read()
            except (ConnectionError, http.client.HTTPException, OSError):
                self.conn = None
                if attempt == 2:
                    raise

    def rpc(self, method, params=None, notify=False):
        msg = {"jsonrpc": "2.0", "method": method}
        if params is not None:
            msg["params"] = params
        if not notify:
            self.next_id += 1
            msg["id"] = self.next_id
        status, data = self._post(json.dumps(msg).encode())
        if status == 401:
            sys.exit("MCP refused the token (401). Pass --token, or --data-dir of the server.")
        if notify:
            return None
        if status != 200:
            raise RuntimeError(f"MCP {method}: HTTP {status}: {data[:200]!r}")
        reply = json.loads(data)
        if "error" in reply:
            raise RuntimeError(f"MCP {method}: {reply['error']}")
        return reply["result"]

    def call(self, tool, args=None):
        """(milliseconds, result) for one tool call."""
        t = time.perf_counter()
        r = self.rpc("tools/call", {"name": tool, "arguments": args or {}})
        return (time.perf_counter() - t) * 1000, r


def result_sizes(r):
    text = "\n".join(c.get("text", "") for c in r.get("content", []) if c.get("type") == "text")
    imgs = [c for c in r.get("content", []) if c.get("type") == "image"]
    return len(text.encode()), sum(len(c["data"]) * 3 // 4 for c in imgs), text, imgs


def image_size(img):
    """Width, height of a base64 PNG or JPEG."""
    b = base64.b64decode(img["data"])
    if b[:8] == b"\x89PNG\r\n\x1a\n":
        return struct.unpack(">II", b[16:24])
    i = 2
    while i < len(b):
        if b[i] != 0xFF:
            i += 1
            continue
        marker = b[i + 1]
        if marker in (0xC0, 0xC1, 0xC2):
            h, w = struct.unpack(">HH", b[i + 5:i + 9])
            return w, h
        i += 2 + struct.unpack(">H", b[i + 2:i + 4])[0]
    return None

# ---------------------------------------------------------------- VNC client


class Rfb:
    """Just enough RFB to count what the server sends: no password, Tight and
    Raw rectangles (what collabvnc-server sends), nothing decoded."""

    def __init__(self, host, port):
        self.sock = socket.create_connection((host, port), timeout=10)
        self.sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        self.f = self.sock.makefile("rb", buffering=1 << 20)
        ver = self.read(12)
        if not ver.startswith(b"RFB "):
            raise RuntimeError(f"not a VNC server: {ver!r}")
        self.sock.sendall(b"RFB 003.008\n")
        n = self.read(1)[0]
        if n == 0:
            raise RuntimeError("the VNC server refused: " + self.read(struct.unpack(">I", self.read(4))[0]).decode(errors="replace"))
        types = self.read(n)
        if 1 not in types:
            raise RuntimeError("the VNC server needs a password; benchmark a server without one")
        self.sock.sendall(b"\x01")
        if struct.unpack(">I", self.read(4))[0] != 0:
            raise RuntimeError("VNC security handshake failed")
        self.sock.sendall(b"\x01")  # ClientInit: shared
        self.w, self.h = struct.unpack(">HH", self.read(4))
        self.bpp = self.read(16)[0] // 8
        self.read(struct.unpack(">I", self.read(4))[0])  # name
        # SetEncodings: Tight, Raw, DesktopSize.
        encs = [7, 0, -223]
        self.sock.sendall(struct.pack(">BxH", 2, len(encs)) + b"".join(struct.pack(">i", e) for e in encs))
        self.sock.settimeout(None)
        self.updates = []  # (time, bytes, rects)
        self.stop = False
        self.error = None

    def read(self, n):
        b = self.f.read(n)
        if b is None or len(b) < n:
            raise ConnectionError("the VNC server closed the connection")
        return b

    def compact_len(self):
        b = self.read(1)[0]
        n = b & 0x7F
        if b & 0x80:
            b = self.read(1)[0]
            n |= (b & 0x7F) << 7
            if b & 0x80:
                n |= self.read(1)[0] << 14
        return n

    def tight(self, w, h):
        c = self.read(1)[0]
        kind = c >> 4
        if kind == 8:  # fill
            return 1 + len(self.read(3))
        if kind == 9:  # JPEG
            n = self.compact_len()
            self.read(n)
            return n + 3
        if kind > 9:
            raise RuntimeError(f"unknown Tight control byte {c:#x}")
        if c & 0x40 and self.read(1)[0] != 0:
            raise RuntimeError("Tight filters other than copy aren't handled")
        size = w * h * 3
        if size < 12:
            self.read(size)
            return size + 1
        n = self.compact_len()
        self.read(n)
        return n + 3

    def request(self, incremental=True):
        self.sock.sendall(struct.pack(">BBHHHH", 3, int(incremental), 0, 0, self.w, self.h))

    def run(self):
        try:
            self.request(False)
            while not self.stop:
                t = self.read(1)[0]
                if t == 0:  # FramebufferUpdate
                    self.read(1)
                    n = struct.unpack(">H", self.read(2))[0]
                    size = 4
                    for _ in range(n):
                        x, y, w, h, enc = struct.unpack(">HHHHi", self.read(12))
                        size += 12
                        if enc == 0:
                            size += len(self.read(w * h * self.bpp))
                        elif enc == 7:
                            size += self.tight(w, h)
                        elif enc == -223:
                            self.w, self.h = w, h
                        else:
                            raise RuntimeError(f"unexpected encoding {enc}")
                    self.updates.append((time.perf_counter(), size, n))
                    self.request(True)
                elif t == 2:  # Bell
                    pass
                elif t == 3:  # ServerCutText
                    self.read(3)
                    self.read(struct.unpack(">I", self.read(4))[0])
                else:
                    raise RuntimeError(f"unexpected server message {t}")
        except Exception as e:  # noqa: BLE001
            if not self.stop:
                self.error = e

    def close(self):
        self.stop = True
        try:
            self.sock.shutdown(socket.SHUT_RDWR)
        except OSError:
            pass
        self.sock.close()

# ---------------------------------------------------------------- helpers


ANIMATION = r"""
import tkinter as tk, time
root = tk.Tk()
root.title("collabvnc-bench animation")
root.geometry("640x400+120+120")
root.attributes("-topmost", True)
c = tk.Canvas(root, width=640, height=400, highlightthickness=0)
c.pack()
box = c.create_rectangle(0, 150, 100, 250, fill="#e44", width=0)
label = c.create_text(320, 40, fill="white", font=("Segoe UI", 20))
t0 = time.perf_counter()
def tick():
    t = time.perf_counter() - t0
    x = (t * 400) % 540
    c.coords(box, x, 150, x + 100, 250)
    g = int(127 + 127 * ((t * 0.7) % 1))
    c.configure(bg="#%02x%02x%02x" % (20, g // 3, 60))
    c.itemconfigure(label, text="collabvnc-bench %.2f s" % t)
    root.after(16, tick)
tick()
root.mainloop()
"""


def start_animation():
    return subprocess.Popen([sys.executable, "-c", ANIMATION])


def pct(values, p):
    if not values:
        return float("nan")
    v = sorted(values)
    k = (len(v) - 1) * p / 100
    lo = int(k)
    hi = min(lo + 1, len(v) - 1)
    return v[lo] + (v[hi] - v[lo]) * (k - lo)


class CpuMeter:
    """CPU seconds a process has used (Windows: GetProcessTimes; Linux: /proc)."""

    def __init__(self, pid):
        self.pid = pid
        self.handle = None
        if pid and os.name == "nt":
            import ctypes
            self.k32 = ctypes.windll.kernel32
            self.handle = self.k32.OpenProcess(0x1000, False, pid)  # QUERY_LIMITED_INFORMATION

    def seconds(self):
        if not self.pid:
            return None
        if os.name == "nt":
            if not self.handle:
                return None
            import ctypes
            ft = [ctypes.c_ulonglong() for _ in range(4)]
            if not self.k32.GetProcessTimes(self.handle, *[ctypes.byref(f) for f in ft]):
                return None
            return (ft[2].value + ft[3].value) / 1e7
        try:
            fields = Path(f"/proc/{self.pid}/stat").read_text().rsplit(")", 1)[1].split()
            return (int(fields[11]) + int(fields[12])) / os.sysconf("SC_CLK_TCK")
        except OSError:
            return None


def free_port_block(n):
    """A base port with n free ports after it."""
    for base in range(5950, 6400, 10):
        ok = True
        for p in range(base, base + n):
            s = socket.socket()
            try:
                s.bind(("127.0.0.1", p))
            except OSError:
                ok = False
            finally:
                s.close()
            if not ok:
                break
        if ok:
            return base
    sys.exit("no free ports for the benchmark server")


def start_server(exe, trace, extra, mcp=True):
    base = free_port_block(5)
    data = Path(tempfile.mkdtemp(prefix="collabvnc-bench-"))
    vnc, collab, video, web, ws = base, base + 1, base + 2, base + 3, base + 4
    token = subprocess.run([exe, "--mcp-token", "--data-dir", str(data)], capture_output=True, text=True, check=True).stdout.strip()
    log = open(data / "server.log", "w")
    args = [exe, "--listen", f"127.0.0.1:{vnc}", "--collab", f"127.0.0.1:{collab}",
            "--video-listen", f"127.0.0.1:{video}", "--web-port", str(web), "--web-ws-port", str(ws),
            "--data-dir", str(data)] + (["--mcp", "--mcp-trace", str(trace)] if mcp else []) + extra
    proc = subprocess.Popen(args, stdout=log, stderr=subprocess.STDOUT)
    url = f"http://127.0.0.1:{web}/mcp"
    for _ in range(100):
        if proc.poll() is not None:
            log.close()
            sys.exit("the server stopped:\n" + (data / "server.log").read_text(errors="replace")[-2000:])
        try:
            socket.create_connection(("127.0.0.1", web), timeout=0.2).close()
            socket.create_connection(("127.0.0.1", vnc), timeout=0.2).close()
            break
        except OSError:
            time.sleep(0.1)
    return proc, url, f"127.0.0.1:{vnc}", token, data

# ---------------------------------------------------------------- latency


def latency(mcp, repeat, with_input):
    print(f"\n== Tool latency ({repeat} calls each) ==")
    _, shot = mcp.call("screenshot")
    imgs = result_sizes(shot)[3]
    w, h = (image_size(imgs[0]) if imgs else None) or (1280, 800)
    cases = [
        ("server_info", {}),
        ("who_is_using", {}),
        ("read_chat", {}),
        ("screenshot", {}),
        ("screenshot", {"display": 1}),
        ("zoom", {"x": w // 4, "y": h // 4, "width": w // 4, "height": h // 4}),
        ("list_windows", {}),
        ("find_elements", {}),
        ("find_elements", {"role": "Button", "limit": 20}),
        ("get_clipboard", {}),
        ("list_directory", {"path": "C:\\Windows" if os.name == "nt" else "/"}),
        ("wait_for_screen", {"until": "change", "timeout_seconds": 5, "screenshot_after": False}),
        ("run_command", {"command": "echo hi"}),
    ]
    if with_input:
        cases += [
            ("move_mouse", {"x": w // 2, "y": h // 2, "screenshot_after": False}),
            ("move_mouse", {"x": w // 2 + 5, "y": h // 2 + 5}),
            ("key", {"keys": "shift", "screenshot_after": False}),
        ]
    rows = []
    print(f"{'tool':<16}{'args':<34}{'min':>8}{'p50':>8}{'p95':>8}{'max':>8}  {'text':>7} {'image':>8}  note")
    for tool, args in cases:
        times, text_b, img_b, err = [], 0, 0, None
        for _ in range(repeat):
            ms, r = mcp.call(tool, args)
            times.append(ms)
            text_b, img_b, text, _ = result_sizes(r)
            if r.get("isError"):
                err = text.splitlines()[0][:60] if text else "error"
                break
        a = json.dumps(args, separators=(",", ":"))
        a = a if len(a) <= 32 else a[:29] + "..."
        note = "ERROR: " + err if err else ""
        print(f"{tool:<16}{a:<34}{min(times):>8.1f}{pct(times, 50):>8.1f}{pct(times, 95):>8.1f}{max(times):>8.1f}"
              f"  {text_b:>7} {img_b:>8}  {note}")
        rows.append({"tool": tool, "args": args, "n": len(times), "min": min(times), "p50": pct(times, 50),
                     "p95": pct(times, 95), "max": max(times), "text_bytes": text_b, "image_bytes": img_b, "error": err})
    print("(milliseconds; text and image are bytes per call)")
    return rows

# ---------------------------------------------------------------- hold


def hold_cost(mcp, cpu):
    """What one screenshot costs afterwards with no viewer connected: the
    server keeps the frame current for the agent a while, copying every frame
    to the CPU, which it otherwise skips (with no viewers, or video only)."""
    if cpu.seconds() is None:
        print("\n== After a screenshot: skipped (no CPU reading for the server) ==")
        return None

    def cpu_over(seconds):
        c0, t0 = cpu.seconds(), time.perf_counter()
        time.sleep(seconds)
        return (cpu.seconds() - c0) / (time.perf_counter() - t0) * 100

    print("\n== After a screenshot, no viewers (60 fps animation on screen) ==")
    idle = cpu_over(5)
    t = time.perf_counter()
    mcp.call("screenshot")
    soon = cpu_over(5)
    time.sleep(max(0.0, 12 - (time.perf_counter() - t)))
    later = cpu_over(5)
    print(f"server cpu %: before any screenshot {idle:.0f}, 0-5 s after one {soon:.0f}, 12-17 s after {later:.0f}")
    return {"idle_cpu": idle, "after_0_5s_cpu": soon, "after_12_17s_cpu": later}

def idle_cost(exe, extra, seconds, rounds, wait):
    """The server with MCP off, on and unused, and on after an agent went
    quiet: CPU with no viewer, then the stream. Alternating, `rounds` times."""
    modes = ["off", "on, unused", "on, after use"]
    print(f"\n== What MCP costs unused ({rounds} rounds; {seconds:g} s per measurement) ==")
    print(f"{'MCP':<16}{'cpu, no viewer':>16}{'stream fps':>12}{'cpu, streaming':>16}")
    rows = []
    for r in range(rounds):
        for mode in modes:
            trace = Path(tempfile.gettempdir()) / f"collabvnc-idle-trace-{int(time.time())}.jsonl"
            proc, url, vnc, token, data = start_server(exe, trace, extra, mcp=mode != "off")
            try:
                time.sleep(2)
                if mode == "on, after use":
                    m = Mcp(url, token, name="collabvnc-bench-idle")
                    for tool, args in [("screenshot", {}), ("find_elements", {}), ("system", {}),
                                       ("processes", {"limit": 3}), ("zoom", {"x": 0, "y": 0, "width": 300, "height": 200})]:
                        m.call(tool, args)
                    m.conn = None
                    time.sleep(wait)  # past the frame hold and the agent's presence
                cpu = CpuMeter(proc.pid)
                c0, t0 = cpu.seconds(), time.perf_counter()
                time.sleep(seconds)
                quiet = (cpu.seconds() - c0) / (time.perf_counter() - t0) * 100
                st = stream_phase(vnc, seconds, None, url, token, cpu)
            finally:
                proc.terminate()
                try:
                    proc.wait(5)
                except subprocess.TimeoutExpired:
                    proc.kill()
            row = {"round": r + 1, "mcp": mode, "idle_cpu": quiet, "fps": st["fps"], "stream_cpu": st["cpu"]}
            rows.append(row)
            print(f"{mode:<16}{quiet:>16.1f}{st['fps']:>12.1f}{st['cpu'] or 0:>16.0f}")
    print("Averages:")
    for mode in modes:
        rs = [x for x in rows if x["mcp"] == mode]
        avg = lambda k: sum(x[k] or 0 for x in rs) / len(rs)
        print(f"  {mode:<16}cpu with no viewer {avg('idle_cpu'):.1f}%, stream {avg('fps'):.1f} fps at {avg('stream_cpu'):.0f}% cpu")
    print("(cpu: the server process, 100 = one core)")
    return rows

# ---------------------------------------------------------------- stream


def stream_phase(vnc, seconds, load_tool, mcp_url, token, cpu, rate=0.0, warmup=1.5):
    host, port = vnc.rsplit(":", 1)
    rfb = Rfb(host, int(port))
    th = threading.Thread(target=rfb.run, daemon=True)
    th.start()
    time.sleep(warmup)
    stop = threading.Event()
    calls = []

    def hammer():
        m = Mcp(mcp_url, token, name="collabvnc-bench-load")
        args = {"screenshot": {}, "zoom": {"x": 100, "y": 100, "width": 400, "height": 300},
                "find_elements": {}, "list_windows": {}}.get(load_tool, {})
        if load_tool == "zoom":
            m.call("screenshot")
        while not stop.is_set():
            ms, _ = m.call(load_tool, args)
            calls.append(ms)
            if rate > 0:
                stop.wait(max(0.0, 1 / rate - ms / 1000))

    loader = None
    if load_tool:
        loader = threading.Thread(target=hammer, daemon=True)
        loader.start()
    c0 = cpu.seconds()
    t0 = time.perf_counter()
    n0 = len(rfb.updates)
    time.sleep(seconds)
    t1 = time.perf_counter()
    c1 = cpu.seconds()
    ups = [u for u in rfb.updates[n0:] if t0 <= u[0] <= t1]
    stop.set()
    rfb.close()
    if loader:
        loader.join(timeout=10)
    if rfb.error:
        raise RuntimeError(f"VNC client: {rfb.error}")
    times = [u[0] for u in ups]
    gaps = [(b - a) * 1000 for a, b in zip(times, times[1:])]
    dur = t1 - t0
    return {
        "load": load_tool or "none",
        "fps": len(ups) / dur,
        "kbps": sum(u[1] for u in ups) * 8 / 1000 / dur,
        "gap_p50": pct(gaps, 50),
        "gap_p95": pct(gaps, 95),
        "gap_max": max(gaps) if gaps else float("nan"),
        "cpu": (c1 - c0) / dur * 100 if c0 is not None and c1 is not None else None,
        "load_calls_per_s": len(calls) / dur if load_tool else None,
        "load_p50_ms": pct(calls, 50) if calls else None,
    }


def stream(vnc, seconds, loads, mcp_url, token, cpu, rate=0.0):
    pace = f"{rate:g} calls/s" if rate > 0 else "calls back to back"
    print(f"\n== Stream impact ({seconds:g} s per phase; agent load: {pace}) ==")
    rows = []
    print(f"{'agent load':<16}{'fps':>7}{'kbit/s':>10}{'gap p50':>9}{'p95':>8}{'max':>8}{'cpu %':>8}  {'agent calls/s':>13}{'call p50':>10}")
    for load in [None] + loads:
        r = stream_phase(vnc, seconds, load, mcp_url, token, cpu, rate)
        rows.append(r)
        cpu_s = f"{r['cpu']:.0f}" if r["cpu"] is not None else "-"
        lc = f"{r['load_calls_per_s']:.1f}" if r["load_calls_per_s"] is not None else "-"
        lp = f"{r['load_p50_ms']:.0f} ms" if r["load_p50_ms"] is not None else "-"
        print(f"{r['load']:<16}{r['fps']:>7.1f}{r['kbps']:>10.0f}{r['gap_p50']:>9.1f}{r['gap_p95']:>8.1f}{r['gap_max']:>8.1f}{cpu_s:>8}  {lc:>13}{lp:>10}")
    base = rows[0]["fps"]
    for r in rows[1:]:
        change = (r["fps"] - base) / base * 100 if base else float("nan")
        r["fps_change_pct"] = change
        print(f"  with {r['load']} in a loop: stream fps {change:+.1f}% vs no agent")
    print("(gap: milliseconds between frames; cpu: the server process, 100 = one core)")
    return rows

# ---------------------------------------------------------------- main


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--only", choices=["hold", "latency", "stream", "idle"], help="run just one part")
    ap.add_argument("--rounds", type=int, default=2, help="idle: rounds of the three servers (default 2)")
    ap.add_argument("--idle-wait", type=float, default=65,
                    help="idle: seconds after the agent's last call before measuring (default 65)")
    ap.add_argument("--server", help="collabvnc-server to start (default: target/release/collabvnc-server[.exe])")
    ap.add_argument("--server-arg", action="append", default=[], help="extra argument for the started server (repeatable)")
    ap.add_argument("--url", help="a running server's MCP URL instead, e.g. http://127.0.0.1:8080/mcp")
    ap.add_argument("--vnc", help="that server's VNC address, e.g. 127.0.0.1:5900")
    ap.add_argument("--token", help="its MCP token (default: --data-dir's mcp-token.txt)")
    ap.add_argument("--data-dir", default="collabvnc-data", help="where a running server keeps its token")
    ap.add_argument("--pid", type=int, help="a running server's process id, for its CPU use")
    ap.add_argument("--repeat", type=int, default=15, help="calls per tool for latency (default 15)")
    ap.add_argument("--input", action="store_true", help="also time move_mouse and key (moves the mouse, presses Shift)")
    ap.add_argument("--seconds", type=float, default=8, help="seconds per stream phase (default 8)")
    ap.add_argument("--load", default="screenshot,zoom,find_elements", help="tools to loop during the stream test")
    ap.add_argument("--load-rate", type=float, default=0,
                    help="agent calls per second during the stream test (default: back to back, the worst case)")
    ap.add_argument("--no-animate", action="store_true", help="don't open the animation window (play a video instead)")
    ap.add_argument("--trace", help="where the started server writes its MCP trace (default: in its data folder)")
    ap.add_argument("--out", help="write the results as JSON here")
    a = ap.parse_args()

    if a.only == "idle":
        if a.url:
            sys.exit("--only idle starts its own servers; leave out --url")
        exe = str(Path(a.server or ROOT / "target" / "release" / ("collabvnc-server.exe" if os.name == "nt" else "collabvnc-server")).resolve())
        anim = None if a.no_animate else start_animation()
        try:
            time.sleep(1.5)
            rows = idle_cost(exe, a.server_arg, a.seconds, a.rounds, a.idle_wait)
        finally:
            if anim:
                anim.kill()
        if a.out:
            Path(a.out).write_text(json.dumps({"when": time.strftime("%Y-%m-%d %H:%M:%S"), "idle": rows}, indent=2))
            print(f"\nResults: {a.out}")
        return

    proc = data = None
    if a.url:
        if not a.vnc and a.only != "latency":
            sys.exit("--url needs --vnc for the stream test (or --only latency)")
        token = a.token or Path(a.data_dir, "mcp-token.txt").read_text().strip()
        url, vnc, pid = a.url, a.vnc, a.pid
    else:
        exe = a.server or str(ROOT / "target" / "release" / ("collabvnc-server.exe" if os.name == "nt" else "collabvnc-server"))
        exe = str(Path(exe).resolve())
        if not Path(exe).exists():
            sys.exit(f"no server at {exe}: build it (cargo build --release -p collabvnc-server) or pass --server")
        trace = Path(a.trace) if a.trace else None
        if trace is None:
            trace = Path(tempfile.gettempdir()) / f"collabvnc-bench-trace-{int(time.time())}.jsonl"
        proc, url, vnc, token, data = start_server(exe, trace, a.server_arg)
        pid = proc.pid
        print(f"Started {exe}\n  MCP {url}, VNC {vnc}, data {data}\n  trace {trace}")

    anim = None
    results = {"when": time.strftime("%Y-%m-%d %H:%M:%S"), "url": url}
    try:
        mcp = Mcp(url, token)
        info = mcp.call("server_info")[1]
        results["server_info"] = result_sizes(info)[2]
        print(results["server_info"].splitlines()[0] if results["server_info"] else "")
        if not a.no_animate:
            anim = start_animation()
            time.sleep(1.5)
        if a.only in (None, "hold") and not a.url:
            # First, before any screenshot of this fresh server.
            results["hold"] = hold_cost(mcp, CpuMeter(pid))
        if a.only in (None, "latency"):
            results["latency"] = latency(mcp, a.repeat, a.input)
        if a.only in (None, "stream"):
            loads = [x.strip() for x in a.load.split(",") if x.strip()]
            results["stream"] = stream(vnc, a.seconds, loads, url, token, CpuMeter(pid), a.load_rate)
    finally:
        if anim:
            anim.kill()
        if proc:
            proc.terminate()
            try:
                proc.wait(5)
            except subprocess.TimeoutExpired:
                proc.kill()
    if a.out:
        Path(a.out).write_text(json.dumps(results, indent=2))
        print(f"\nResults: {a.out}")


if __name__ == "__main__":
    main()
