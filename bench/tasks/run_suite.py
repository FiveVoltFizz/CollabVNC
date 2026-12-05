#!/usr/bin/env python3
"""Run AI-agent tasks against collabvnc-server's MCP endpoint and check the
results: does the agent get the job done, how long does it take, how many
tool calls, what goes wrong.

Each task is a folder here: task.json (the prompt and options), setup.ps1,
verify.ps1, and whatever they need (a small WinForms app, a web page). For
every run the harness:

  1. starts a fresh Windows Sandbox running collabvnc-server with --mcp,
     --allow-commands and --mcp-trace (or uses --target, a machine you set up),
  2. uploads the task's files and runs setup.ps1 there, through MCP,
  3. runs Claude Code (claude -p) with only the collabvnc MCP tools: no
     built-in tools, and for "gui" tasks no commands or file tools either,
  4. answers the chat if the task expects a question (ask_user),
  5. runs verify.ps1 there, which says pass or fail and why,
  6. keeps the agent's transcript, the server's trace and a summary.

Results go to bench/results/<time>/: one folder per run, summary.json and
summary.md (a table per task and tool use across runs).

  python bench/tasks/run_suite.py                         every task, once
  python bench/tasks/run_suite.py --tasks visitor-form,setup-wizard --repeat 3
  python bench/tasks/run_suite.py --model claude-sonnet-5-5 --budget-usd 2
  python bench/tasks/run_suite.py --target http://10.0.0.7:8080/mcp --token <t>
  python bench/tasks/run_suite.py --no-agent              setup and verify only

Needs Windows Sandbox (Windows Pro/Enterprise: turn on the "Windows Sandbox"
feature) unless --target is given, and Claude Code (claude on PATH, or
--claude). Don't touch the sandbox window while it runs: your mouse there
counts as someone at the computer.

--target runs the tasks on a machine you already have, whose server runs with
--mcp --allow-commands. The setups change its Desktop and registry
(HKCU\\Software\\CollabBench): use a test machine or VM, not your own.
"""

import argparse
import glob
import json
import os
import re
import shutil
import subprocess
import sys
import threading
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
sys.path.insert(0, str(HERE.parent))
from mcp_bench import Mcp, result_sizes  # noqa: E402

WORK = "C:\\bench\\work"
HARNESS = "bench-harness"
# Tools a "gui" task may not use: they'd do the job without the screen.
NOT_GUI = ["run_command", "read_file", "write_file", "list_directory"]
SANDBOX_PROCS = ["WindowsSandbox.exe", "WindowsSandboxClient.exe", "WindowsSandboxRemoteSession.exe",
                 "WindowsSandboxServer.exe"]
SYSTEM = ("You are operating a remote Windows computer through the collabvnc MCP tools. "
          "Do the task on that computer, then reply with a short final answer saying what you did "
          "(and the answer, if the task asks a question).")


def log(*a):
    print(time.strftime("%H:%M:%S"), *a, flush=True)


def load_tasks(names):
    tasks = []
    for d in sorted(p for p in HERE.iterdir() if (p / "task.json").exists()):
        if names and d.name not in names:
            continue
        t = json.loads((d / "task.json").read_text(encoding="utf-8"))
        t["id"] = d.name
        t["dir"] = d
        tasks.append(t)
    missing = set(names or []) - {t["id"] for t in tasks}
    if missing:
        sys.exit("no such task: " + ", ".join(sorted(missing)))
    return tasks


def find_claude(given):
    if given:
        return given
    found = shutil.which("claude")
    if found:
        return found
    # The copy that comes with the Claude desktop app, newest first.
    local = os.environ.get("LOCALAPPDATA", "")
    copies = glob.glob(os.path.join(local, "Claude-Data", "*", "claude-code", "*", "*", "claude.exe"))
    copies.sort(key=os.path.getmtime, reverse=True)
    if copies:
        return copies[0]
    sys.exit("can't find Claude Code: put claude on PATH or pass --claude")


def check_claude(claude, model):
    """Stop now, not eight runs later, if Claude Code can't work headless."""
    cmd = [claude, "-p", "Reply with OK.", "--output-format", "json", "--tools", "", "--strict-mcp-config",
           "--no-session-persistence"] + (["--model", model] if model else [])
    try:
        r = subprocess.run(cmd, capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=120,
                           cwd=Path.home())
    except (OSError, subprocess.TimeoutExpired) as e:
        sys.exit(f"Claude Code didn't run: {e}")
    try:
        out = json.loads(r.stdout)
    except ValueError:
        sys.exit(f"Claude Code didn't answer:\n{(r.stdout + r.stderr)[-800:]}")
    if out.get("is_error"):
        why = str(out.get("result", ""))
        hint = ""
        if "log" in why.lower():
            hint = ("\nSign in once in a terminal (claude, then /login), or set ANTHROPIC_API_KEY, or make a "
                    "token with `claude setup-token` and set CLAUDE_CODE_OAUTH_TOKEN.")
        sys.exit(f"Claude Code can't run headless: {why}{hint}")


# ---------------------------------------------------------------- the target


def run_ps(mcp, command, timeout=120):
    """Run PowerShell there: (ok, output)."""
    _, r = mcp.call("run_command", {"command": command, "timeout_seconds": timeout})
    text = result_sizes(r)[2]
    return (not r.get("isError")) and text.startswith("exit code 0\n"), text


def upload_task(mcp, task, work):
    files = [HERE / "start-app.ps1"] + [p for p in task["dir"].iterdir() if p.is_file() and p.name != "task.json"]
    for p in files:
        dest = f"{work}\\{p.name}" if p.parent == HERE else f"{work}\\{task['id']}\\{p.name}"
        _, r = mcp.call("write_file", {"path": dest, "content": p.read_text(encoding="utf-8")})
        if r.get("isError"):
            raise RuntimeError(f"upload {p.name}: {result_sizes(r)[2]}")
    mcp.call("run_command", {"command": f"Remove-Item -Force -ErrorAction SilentlyContinue '{work}\\answer.txt'"})


def verdict(text):
    for line in reversed(text.splitlines()):
        line = line.strip()
        if line.startswith("{") and '"pass"' in line:
            try:
                v = json.loads(line)
                return bool(v.get("pass")), str(v.get("detail", ""))
            except ValueError:
                pass
    return False, "verify.ps1 said nothing usable: " + text[-300:]


class Sandbox:
    """One Windows Sandbox running collabvnc-server, from a .wsb file."""

    def __init__(self, run_dir, server_dir):
        self.dir = run_dir / "sandbox"
        self.dir.mkdir(parents=True, exist_ok=True)
        shutil.copy(HERE / "sandbox-logon.ps1", self.dir / "logon.ps1")
        self.wsb = self.dir / "collabvnc-bench.wsb"
        self.wsb.write_text(f"""<Configuration>
  <Networking>Enable</Networking>
  <vGPU>Enable</vGPU>
  <MemoryInMB>6144</MemoryInMB>
  <MappedFolders>
    <MappedFolder><HostFolder>{server_dir}</HostFolder><SandboxFolder>C:\\collabvnc</SandboxFolder><ReadOnly>true</ReadOnly></MappedFolder>
    <MappedFolder><HostFolder>{self.dir}</HostFolder><SandboxFolder>C:\\bench\\run</SandboxFolder><ReadOnly>false</ReadOnly></MappedFolder>
  </MappedFolders>
  <LogonCommand><Command>powershell -NoProfile -ExecutionPolicy Bypass -File C:\\bench\\run\\logon.ps1</Command></LogonCommand>
</Configuration>
""", encoding="utf-8")

    @staticmethod
    def running():
        out = subprocess.run(["tasklist"], capture_output=True, text=True).stdout.lower()
        return [p for p in SANDBOX_PROCS if p.lower() in out]

    def start(self, wait=300):
        if self.running():
            sys.exit("Windows Sandbox is already running (only one can): close it first")
        os.startfile(str(self.wsb))  # noqa: S606 - opens with Windows Sandbox
        log("  sandbox starting...")
        deadline = time.time() + wait
        while time.time() < deadline:
            if (self.dir / "ready.txt").exists():
                break
            time.sleep(2)
        else:
            raise RuntimeError("the sandbox didn't start the server in time (see " + str(self.dir) + ")")
        ip = (self.dir / "ip.txt").read_text().strip()
        token = (self.dir / "token.txt").read_text().strip()
        url = f"http://{ip}:8080/mcp"
        while time.time() < deadline:
            try:
                Mcp(url, token, name=HARNESS)
                return url, token
            except Exception:  # noqa: BLE001 - not up yet
                time.sleep(2)
        raise RuntimeError(f"no MCP at {url}")

    def stop(self):
        wsb = shutil.which("wsb")
        if wsb:
            out = subprocess.run([wsb, "list"], capture_output=True, text=True).stdout
            for sid in re.findall(r"[0-9a-fA-F-]{36}", out):
                subprocess.run([wsb, "stop", "--id", sid], capture_output=True)
        for p in SANDBOX_PROCS:
            subprocess.run(["taskkill", "/IM", p, "/F"], capture_output=True)
        for _ in range(30):
            if not self.running():
                return
            time.sleep(1)


# ---------------------------------------------------------------- the agent


def run_agent(claude, task, url, token, run_dir, model, budget):
    cfg = run_dir / "mcp.json"
    cfg.write_text(json.dumps({"mcpServers": {"collabvnc": {
        "type": "http", "url": url, "headers": {"Authorization": f"Bearer {token}"}}}}), encoding="utf-8")
    cmd = [claude, "-p", task["prompt"], "--output-format", "stream-json", "--verbose",
           "--tools", "", "--strict-mcp-config", "--mcp-config", str(cfg),
           "--allowedTools", "mcp__collabvnc", "--no-session-persistence",
           "--append-system-prompt", SYSTEM]
    if task.get("tools", "gui") == "gui":
        cmd += ["--disallowedTools", ",".join("mcp__collabvnc__" + t for t in NOT_GUI)]
    if model:
        cmd += ["--model", model]
    if budget:
        cmd += ["--max-budget-usd", str(budget)]
    # An empty folder: no project settings, CLAUDE.md or memory of this repo.
    cwd = run_dir / "agent-cwd"
    cwd.mkdir(exist_ok=True)
    timeout = task.get("timeout_minutes", 10) * 60
    started = time.time()
    final, calls, events = None, [], 0
    with open(run_dir / "transcript.jsonl", "w", encoding="utf-8") as tf:
        p = subprocess.Popen(cmd, cwd=cwd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
                             encoding="utf-8", errors="replace")
        killer = threading.Timer(timeout, p.kill)
        killer.start()
        try:
            for line in p.stdout:
                tf.write(line)
                events += 1
                try:
                    ev = json.loads(line)
                except ValueError:
                    continue
                if ev.get("type") == "assistant":
                    for c in ev.get("message", {}).get("content", []):
                        if c.get("type") == "tool_use":
                            calls.append(c.get("name", "").replace("mcp__collabvnc__", ""))
                elif ev.get("type") == "result":
                    final = ev
            p.wait()
        finally:
            killer.cancel()
        err = p.stderr.read()
    if err.strip():
        (run_dir / "agent-stderr.txt").write_text(err, encoding="utf-8")
    timed_out = final is None and time.time() - started >= timeout - 1
    return {
        "agent_seconds": round(time.time() - started, 1),
        "timed_out": timed_out,
        "answer": (final or {}).get("result", ""),
        "agent_error": (final or {}).get("is_error", final is None),
        "stop": (final or {}).get("subtype", "no result" if not timed_out else "timeout"),
        "turns": (final or {}).get("num_turns"),
        "cost_usd": (final or {}).get("total_cost_usd"),
        "usage": (final or {}).get("usage"),
        "tool_calls": calls,
        "stderr_tail": err.strip()[-500:],
    }


def chat_responder(url, token, reply, stop):
    """Answer the agent's question in the chat, once, as a person would."""
    m = Mcp(url, token, name=HARNESS)
    pattern = re.compile(reply["match"])
    while not stop.is_set():
        try:
            _, r = m.call("read_chat", {"count": 30})
            for line in result_sizes(r)[2].splitlines():
                if HARNESS in line.split(":", 1)[0]:
                    continue
                if "\u2753" in line and pattern.search(line):
                    time.sleep(3)  # someone reading and typing
                    m.call("send_chat", {"text": reply["text"]})
                    return
        except Exception:  # noqa: BLE001 - keep trying until stopped
            pass
        stop.wait(1)


# ---------------------------------------------------------------- the trace


def read_trace(path, since_ms):
    """The agent's tool calls from the server's trace (not the harness's)."""
    out = []
    if not path or not Path(path).exists():
        return out
    for line in Path(path).read_text(encoding="utf-8", errors="replace").splitlines():
        try:
            e = json.loads(line)
        except ValueError:
            continue
        if e.get("tool") and e.get("ts", 0) >= since_ms and HARNESS not in e.get("agent", ""):
            out.append(e)
    return out


def trace_summary(entries):
    by_tool = {}
    for e in entries:
        t = by_tool.setdefault(e["tool"], {"calls": 0, "ms": 0.0, "errors": 0, "image_bytes": 0})
        t["calls"] += 1
        t["ms"] += e.get("ms", 0)
        t["errors"] += 0 if e.get("ok") else 1
        t["image_bytes"] += e.get("image_bytes", 0)
    errors = [f"{e['tool']}: {e.get('error', '')[:200]}" for e in entries if not e.get("ok")]
    return {
        "calls": len(entries),
        "tool_ms": round(sum(e.get("ms", 0) for e in entries)),
        "screenshots": sum(1 for e in entries if e.get("images")),
        "image_mb": round(sum(e.get("image_bytes", 0) for e in entries) / 1e6, 2),
        "errors": len(errors),
        "error_samples": errors[:8],
        "by_tool": by_tool,
    }


# ---------------------------------------------------------------- one run


def run_task(task, n, args, claude, results, server_dir, target):
    run_dir = results / f"{task['id']}-{n}"
    run_dir.mkdir(parents=True, exist_ok=True)
    log(f"{task['id']} (run {n}): {task['title']}")
    sandbox = None
    rec = {"task": task["id"], "run": n, "title": task["title"]}
    t0 = time.time()
    try:
        if target:
            url, token = target
        else:
            sandbox = Sandbox(run_dir, server_dir)
            url, token = sandbox.start()
        rec["url"] = url
        mcp = Mcp(url, token, name=HARNESS)
        upload_task(mcp, task, args.work_dir)
        ok, out = run_ps(mcp, f"& '{args.work_dir}\\{task['id']}\\setup.ps1'")
        if not ok:
            raise RuntimeError("setup.ps1 failed:\n" + out[-800:])
        time.sleep(2)

        since = int(time.time() * 1000)
        if args.no_agent:
            agent = {"answer": "", "tool_calls": [], "stop": "no agent"}
        else:
            stop = threading.Event()
            responder = None
            if task.get("chat_reply"):
                responder = threading.Thread(target=chat_responder, args=(url, token, task["chat_reply"], stop), daemon=True)
                responder.start()
            log("  agent working...")
            agent = run_agent(claude, task, url, token, run_dir, args.model, args.budget_usd)
            stop.set()
        rec.update(agent)

        if task.get("answer"):
            mcp.call("write_file", {"path": f"{args.work_dir}\\answer.txt", "content": agent.get("answer") or ""})
        _, out = run_ps(mcp, f"& '{args.work_dir}\\{task['id']}\\verify.ps1'")
        rec["pass"], rec["detail"] = verdict(out)

        trace_path = (sandbox.dir / "trace.jsonl") if sandbox else args.target_trace_copy
        if trace_path and Path(trace_path).exists():
            shutil.copy(trace_path, run_dir / "trace.jsonl")
        rec["trace"] = trace_summary(read_trace(run_dir / "trace.jsonl", since))
    except Exception as e:  # noqa: BLE001 - one run failing shouldn't stop the suite
        rec["pass"] = False
        rec["detail"] = f"harness error: {e}"
    finally:
        if sandbox:
            if sandbox.dir.joinpath("server.log").exists():
                shutil.copy(sandbox.dir / "server.log", run_dir / "server.log")
            if not args.keep_sandbox:
                sandbox.stop()
    rec["wall_seconds"] = round(time.time() - t0, 1)
    (run_dir / "result.json").write_text(json.dumps(rec, indent=2), encoding="utf-8")
    t = rec.get("trace", {})
    log(f"  {'PASS' if rec['pass'] else 'FAIL'}: {rec['detail']}"
        + (f"  ({rec.get('agent_seconds', 0):.0f} s, {t.get('calls', 0)} tool calls, "
           f"{t.get('errors', 0)} errors, ${rec.get('cost_usd') or 0:.2f})" if not args.no_agent else ""))
    return rec


def write_summary(results, recs):
    (results / "summary.json").write_text(json.dumps(recs, indent=2), encoding="utf-8")
    lines = ["# MCP task suite", "",
             f"{sum(r['pass'] for r in recs)} of {len(recs)} runs passed.", "",
             "| Task | Run | Result | Agent s | Turns | Tool calls | Screenshots | Tool errors | Cost $ | Detail |",
             "|---|---|---|---|---|---|---|---|---|---|"]
    for r in recs:
        t = r.get("trace", {})
        lines.append(f"| {r['task']} | {r['run']} | {'pass' if r['pass'] else 'FAIL'} | {r.get('agent_seconds', '')} | "
                     f"{r.get('turns', '')} | {t.get('calls', len(r.get('tool_calls', [])))} | {t.get('screenshots', '')} | "
                     f"{t.get('errors', '')} | {r.get('cost_usd') or ''} | {str(r.get('detail', '')).replace('|', '/')} |")
    tools = {}
    for r in recs:
        for name, s in r.get("trace", {}).get("by_tool", {}).items():
            a = tools.setdefault(name, {"calls": 0, "ms": 0.0, "errors": 0})
            a["calls"] += s["calls"]
            a["ms"] += s["ms"]
            a["errors"] += s["errors"]
    if tools:
        lines += ["", "## Tool use across runs", "", "| Tool | Calls | Mean ms | Errors |", "|---|---|---|---|"]
        for name, a in sorted(tools.items(), key=lambda kv: -kv[1]["calls"]):
            lines.append(f"| {name} | {a['calls']} | {a['ms'] / a['calls']:.0f} | {a['errors']} |")
    errs = [(r["task"], e) for r in recs for e in r.get("trace", {}).get("error_samples", [])]
    if errs:
        lines += ["", "## Tool errors (samples)", ""] + [f"- {t}: {e}" for t, e in errs[:40]]
    (results / "summary.md").write_text("\n".join(lines) + "\n", encoding="utf-8")


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--tasks", help="comma-separated task folders (default: all)")
    ap.add_argument("--repeat", type=int, default=1, help="runs per task (default 1)")
    ap.add_argument("--list", action="store_true", help="list the tasks and exit")
    ap.add_argument("--claude", help="the claude executable")
    ap.add_argument("--model", help="model for the agent (default: Claude Code's)")
    ap.add_argument("--budget-usd", type=float, help="stop an agent run that spends more than this")
    ap.add_argument("--server", help="collabvnc-server.exe for the sandbox (default: target/release)")
    ap.add_argument("--target", help="a running server's MCP URL instead of a sandbox")
    ap.add_argument("--token", help="that server's MCP token")
    ap.add_argument("--target-trace-copy", help="with --target: a local copy of its --mcp-trace file, if you have one")
    ap.add_argument("--work-dir", default=WORK, help=f"where the task files go on the target (default {WORK})")
    ap.add_argument("--no-agent", action="store_true", help="only setup and verify (every task should fail)")
    ap.add_argument("--keep-sandbox", action="store_true", help="leave the sandbox open after the run (one task only)")
    ap.add_argument("--results", help="results folder (default bench/results/<time>)")
    args = ap.parse_args()

    tasks = load_tasks([t.strip() for t in args.tasks.split(",")] if args.tasks else None)
    if args.list:
        for t in tasks:
            print(f"{t['id']:<22}{t['title']}")
        return
    claude = None if args.no_agent else find_claude(args.claude)
    if claude:
        check_claude(claude, args.model)
    target = None
    server_dir = None
    results = Path(args.results) if args.results else ROOT / "bench" / "results" / time.strftime("%Y%m%d-%H%M%S")
    results.mkdir(parents=True, exist_ok=True)
    if args.target:
        if not args.token:
            sys.exit("--target needs --token")
        target = (args.target, args.token)
    else:
        if os.name != "nt":
            sys.exit("Windows Sandbox needs Windows; use --target for another machine")
        exe = Path(args.server or ROOT / "target" / "release" / "collabvnc-server.exe").resolve()
        if not exe.exists():
            sys.exit(f"no server at {exe}: cargo build --release -p collabvnc-server")
        # A copy, so rebuilding while the suite runs doesn't fight the sandbox.
        server_dir = results / "_server"
        server_dir.mkdir(exist_ok=True)
        shutil.copy(exe, server_dir / "collabvnc-server.exe")
        if args.keep_sandbox and (len(tasks) > 1 or args.repeat > 1):
            sys.exit("--keep-sandbox is for one task, once")
        if not (shutil.which("WindowsSandbox") or Path(os.environ.get("WINDIR", "C:\\Windows"), "System32", "WindowsSandbox.exe").exists()
                or shutil.which("wsb")):
            sys.exit("Windows Sandbox isn't installed. As administrator:\n"
                     "  Enable-WindowsOptionalFeature -Online -FeatureName Containers-DisposableClientVM -All\n"
                     "then restart. Or use --target with a VM.")
    log(f"{len(tasks)} task(s) x {args.repeat}; results in {results}")
    if claude:
        log(f"agent: {claude}" + (f" ({args.model})" if args.model else ""))
    recs = []
    for task in tasks:
        for n in range(1, args.repeat + 1):
            recs.append(run_task(task, n, args, claude, results, server_dir, target))
            write_summary(results, recs)
    log(f"{sum(r['pass'] for r in recs)} of {len(recs)} passed. Summary: {results / 'summary.md'}")


if __name__ == "__main__":
    main()
