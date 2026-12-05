# Benchmarks for the MCP server

Two tools to measure `collabvnc-server --mcp` and find what to improve.

- **`mcp_bench.py`**: how fast each tool answers, and how much an agent costs
  the video stream. It takes a minute and needs only Python.
- **`tasks/run_suite.py`**: real agent tasks with checked results, in Windows
  Sandbox. It shows whether agents get the job done, and where they struggle.

Both work from the server's trace: `--mcp-trace <file>` writes one JSON line
per tool call, with the tool, its arguments, how long it took, any error, and
how much text and image came back.

## Latency and stream impact

```bash
python bench/mcp_bench.py
```

This starts its own server from `target/release`, on spare ports with a fresh
data folder, so a server you already run is left alone. It then:

- **Latency:** calls each read-only tool 15 times and prints the min, median,
  p95 and max time, and how many bytes came back. `--input` adds
  `move_mouse` and `key`, which move your mouse and press Shift.
- **Stream impact:** opens a small 60 fps animation and counts the frames a
  VNC viewer gets. It does this first with no agent, then while an agent calls
  `screenshot`, `zoom` or `find_elements` in a loop. It also reports the
  server's CPU use for each phase.

Useful options:

- `--only latency` or `--only stream` runs one part.
- `--repeat 30` makes more calls per tool.
- `--load-rate 1` makes the agent call once a second instead of back to back.
- `--out results.json` saves the numbers to compare across builds.
- `--url`, `--vnc` and `--token` test a server that's already running.

Stream numbers are lower while another server or viewer captures the same
screen. Close them for clean numbers, or compare runs made the same way.

## Agent task suite

```bash
python bench/tasks/run_suite.py --list
python bench/tasks/run_suite.py
python bench/tasks/run_suite.py --tasks visitor-form,setup-wizard --repeat 3 --model claude-sonnet-5-5
```

Each run takes these steps:

1. Start a fresh Windows Sandbox running the server with `--mcp`,
   `--allow-commands` and `--mcp-trace`.
2. Set the task up through MCP.
3. Run Claude Code (`claude -p`) with only the CollabVNC tools. For "gui"
   tasks, the command and file tools are left out as well, so the screen is
   the only way to do the job.
4. Check the result with the task's `verify.ps1`.

Results go to `bench/results/<time>/`:

- **Per run:** the agent's transcript, the server's trace, and `result.json`,
  which says pass or fail and why, with time, turns, cost and tool calls.
- **`summary.md`:** a table per run, plus tool use and tool errors across all
  runs.

| Task | What it exercises |
|---|---|
| `explorer-new-folder` | File Explorer's New menu and renaming in place; hidden extensions (`summary.txt.txt`) |
| `rename-files` | Renaming several files; hidden extensions; leaving another file alone |
| `registry-value` | Registry Editor: tree, context menu, edit dialog; possibly a UAC prompt |
| `read-report` | Edge, scrolling a long table, reading small text, not counting look-alike rows |
| `visitor-form` | A form: text fields, a drop-down, radio buttons, a check box |
| `preferences-tabs` | Tabs, a number box, OK versus Apply, leaving other settings alone |
| `ask-user-order` | `ask_user`: the harness answers "Teal, please" in the chat |
| `setup-wizard` | A multi-page wizard, a 15-second install to wait through, reading a code |

### What it needs

- **Windows Sandbox** (Windows Pro, Enterprise or Education). Turn it on once,
  as administrator, then restart:

  ```powershell
  Enable-WindowsOptionalFeature -Online -FeatureName Containers-DisposableClientVM -All
  ```

- **Claude Code**, signed in for headless use. Either sign in once in a
  terminal (`claude`, then `/login`), or set `ANTHROPIC_API_KEY`, or make a
  token with `claude setup-token` and set `CLAUDE_CODE_OAUTH_TOKEN`. The suite
  checks this before it starts. It finds `claude` on PATH or the copy that
  comes with the desktop app; `--claude` names another one.
- **A release build of the server:** `cargo build --release -p collabvnc-server`.

Leave the sandbox window open and don't move the mouse over it while the
suite runs. Your input there counts as someone at the computer.

### Other machines

`--target http://host:8080/mcp --token <t>` runs the tasks on a machine you
set up yourself, such as a VM with a snapshot, whose server runs with
`--mcp --allow-commands`. The setups change that machine's Desktop and
`HKCU\Software\CollabBench`, so use a test machine, not your own.

`--no-agent` runs only the setups and checks. Every task should fail; it tests
the harness and the tasks without spending anything.

### Adding a task

Make a folder with these files:

- **`task.json`:**
  - `prompt`
  - `title`
  - `tools`: `"gui"`, or `"all"` to allow commands and files
  - `answer: true` when the agent's reply is checked
  - `chat_reply: {match, text}` to answer an `ask_user` question
  - `timeout_minutes`
- **`setup.ps1`:** starts from a clean state.
- **`verify.ps1`:** prints one line, `{"pass": true|false, "detail": "..."}`.
  It finds the agent's reply in `..\answer.txt` and what test apps saved in
  `..\out\`.

The files are uploaded to `C:\bench\work\<task>\`. `start-app.ps1` starts a
WinForms test app and waits for its window.
