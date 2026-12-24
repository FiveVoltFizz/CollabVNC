# Themes

CollabVNC's colours come from themes: small TOML files. The desktop client and
the browser client read the same files and use the same colour names.

Six themes are built in:

- **Graphite** (default): near-black and grey, with a soft white accent.
- **Nebula**: the original blue-purple.
- **Emerald**: deep green-black, with an emerald accent.
- **Abyss**: deep-sea navy, with an aqua-blue accent.
- **Chalk**: Graphite turned light: light grey and white, with a graphite accent.
- **Scarlet**: oxblood-black, with a scarlet accent.

## Picking a theme

- **Desktop client**: open **Settings** (the gear button in the tab bar) and
  pick a theme under **Appearance**. The choice is remembered.
- **Browser client**: open **Settings** (the gear button at the end of the
  session bar) and pick a theme under **Appearance**.
  Each browser remembers its own choice. Until a viewer picks one, they get the
  host's default, which you set with `collabvnc-server --theme <id>` (default
  `graphite`).

## Making a theme

A theme is a file called `<id>.toml`. The id is the file name, e.g.
`ocean.toml` is the theme `ocean`. Ids may use letters, digits, `-` and `_`.

```toml
name = "Ocean"
description = "Graphite with a sea-blue accent"

[colors]
accent    = "#38bdf8"
accent2   = "#0ea5e9"
on-accent = "#04121a"
```

Any colour you leave out comes from Graphite, so a theme can be as small as
one line. A colour is any CSS colour: `#rrggbb`, `rgba(r, g, b, a)`,
`hsl(...)`, or a name like `black`.

Where to put it:

- **Desktop client**: choose **Open themes folder…** in **Settings →
  Appearance**. That
  is the `themes` folder in the app's data folder; the first time, it also
  writes `example.toml.txt`, which lists every colour with Graphite's value.
  Reopen Settings to see a new or changed theme.
- **Server (browser client)**: `<data-dir>/themes/`, which is
  `./collabvnc-data/themes/` by default. The server reads it at startup.

A file with the same id as a built-in theme replaces it. A file with a mistake
in it (an unknown colour name, a value that isn't a colour, bad TOML) is
skipped: the desktop client says so in a message and its debug log, and the
server logs it.

Built-in themes live in `collabvnc-core/themes/`; add one there and to
`BUILTIN` in `collabvnc-core/src/theme.rs` to ship it.

## Colours

| Key | What it paints | Graphite | Nebula | Emerald | Abyss | Chalk | Scarlet |
|---|---|---|---|---|---|---|---|
| `bg` | page background | `#0b0b0c` | `#0a0b14` | `#070f0c` | `#060c16` | `#f4f4f5` | `#100809` |
| `bg-deep` | deepest background: title bar, behind the remote screen, text fields | `#070708` | `#07080f` | `#040a07` | `#040810` | `#e7e7ea` | `#0a0506` |
| `glass` | not used since the flat redesign; still accepted | `rgba(24, 24, 27, 0.55)` | `rgba(22, 24, 44, 0.40)` | `rgba(12, 25, 19, 0.55)` | `rgba(10, 20, 38, 0.55)` | `rgba(255, 255, 255, 0.55)` | `rgba(30, 12, 14, 0.55)` |
| `glass-strong` | not used since the flat redesign; still accepted | `rgba(28, 28, 31, 0.80)` | `rgba(24, 26, 48, 0.66)` | `rgba(19, 36, 28, 0.80)` | `rgba(16, 29, 51, 0.80)` | `rgba(255, 255, 255, 0.80)` | `rgba(36, 15, 18, 0.80)` |
| `panel` | bars, side panels and tiles | `#141416` | `#10122a` | `#0c1913` | `#0a1628` | `#fbfbfc` | `#1a0d0f` |
| `menu` | menus, dialogs and toasts | `#1c1c1f` | `#1a1c30` | `#13241c` | `#101e35` | `#ffffff` | `#241215` |
| `border` | hairline borders | `rgba(255, 255, 255, 0.09)` | `rgba(140, 150, 255, 0.12)` | `rgba(110, 231, 183, 0.10)` | `rgba(96, 165, 250, 0.11)` | `rgba(0, 0, 0, 0.10)` | `rgba(255, 120, 120, 0.10)` |
| `border-strong` | borders that need to stand out | `rgba(255, 255, 255, 0.17)` | `rgba(150, 160, 255, 0.25)` | `rgba(110, 231, 183, 0.22)` | `rgba(96, 165, 250, 0.24)` | `rgba(0, 0, 0, 0.19)` | `rgba(255, 120, 120, 0.22)` |
| `text` | body text | `#ececee` | `#e9ebf5` | `#e3f3ea` | `#e4eefa` | `#18181b` | `#f6e9ea` |
| `text-dim` | secondary text | `#a1a1aa` | `#9aa1c0` | `#95b3a4` | `#93a8c4` | `#55555e` | `#c3a0a4` |
| `text-faint` | hints and placeholders | `#63636b` | `#5b6080` | `#557064` | `#546884` | `#8b8b94` | `#7f5e62` |
| `accent` | buttons, selection and focus | `#e4e4e7` | `#6d8bff` | `#34d399` | `#3b9eff` | `#27272a` | `#ef3340` |
| `accent2` | secondary accent: the wordmark's "VNC" and the emblem | `#9a9aa3` | `#a06bff` | `#6ee7b7` | `#2dd4bf` | `#6b6b74` | `#ff8a65` |
| `on-accent` | text and icons drawn on the accent | `#0b0b0c` | `#ffffff` | `#03140d` | `#04101f` | `#fafafa` | `#fff5f5` |
| `glow` | the pulse around unread badges | `#ffffff` | `#8278ff` | `#34d399` | `#3b9eff` | `#3f3f46` | `#ef3340` |
| `cursor` | remote pointer, top of its gradient | `#3f3f46` | `#7c9cff` | `#34d399` | `#3b9eff` | `#52525b` | `#ef3340` |
| `cursor2` | remote pointer, bottom of its gradient | `#141416` | `#b07cff` | `#047857` | `#0e7490` | `#18181b` | `#9f1239` |
| `green` | connected / success | `#3ddc97` | `#3ddc97` | `#4ade80` | `#3ddc97` | `#16a34a` | `#3ddc97` |
| `amber` | connecting / warning | `#fbbf24` | `#fbbf24` | `#fbbf24` | `#fbbf24` | `#d97706` | `#fbbf24` |
| `red` | errors, destructive actions and unread badges | `#ff7a8a` | `#ff7a8a` | `#ff7a8a` | `#ff7a8a` | `#dc2626` | `#ff7a8a` |
| `in-use` | a session someone besides you is using (their mouse or keyboard, lately): its tile's slowly glowing warning border | `#c98c62` | `#df9d9d` | `#cf9a68` | `#df9891` | `#b8773f` | `#d6a26e` |
| `agent` | AI agents: their mark and pointer, and the border of a tile one is working on (it pulses with white) | `#ada2dc` | `#c7aae6` | `#9dcddb` | `#b9afe6` | `#7b6cc4` | `#b9afe6` |
| `field1` | not used since the flat redesign; still accepted | `rgba(255, 255, 255, 0.045)` | `rgba(109, 139, 255, 0.32)` | `rgba(52, 211, 153, 0.20)` | `rgba(59, 158, 255, 0.20)` | `rgba(0, 0, 0, 0.045)` | `rgba(239, 51, 64, 0.20)` |
| `field2` | not used since the flat redesign; still accepted | `rgba(255, 255, 255, 0.03)` | `rgba(160, 107, 255, 0.28)` | `rgba(110, 231, 183, 0.14)` | `rgba(45, 212, 191, 0.14)` | `rgba(0, 0, 0, 0.03)` | `rgba(255, 138, 101, 0.14)` |
| `field3` | not used since the flat redesign; still accepted | `rgba(255, 255, 255, 0.025)` | `rgba(70, 150, 255, 0.22)` | `rgba(16, 185, 129, 0.12)` | `rgba(37, 99, 235, 0.14)` | `rgba(0, 0, 0, 0.025)` | `rgba(190, 18, 60, 0.12)` |
| `field4` | not used since the flat redesign; still accepted | `rgba(255, 255, 255, 0.02)` | `rgba(160, 107, 255, 0.18)` | `rgba(110, 231, 183, 0.10)` | `rgba(45, 212, 191, 0.10)` | `rgba(0, 0, 0, 0.02)` | `rgba(255, 138, 101, 0.10)` |

Translucent tints, such as the active tab's background or a hover highlight,
are mixed from these colours, so they follow the theme; hover and fill tints
come from `text`, so they lighten a dark theme and darken a light one. Black
shadows are the same in every theme, and so are the white-edged controls drawn
over the remote screen (the people pill, the on-screen keyboard).

## How it works

- `collabvnc-core/src/theme.rs` loads and checks theme files. Both clients'
  stylesheets start with Graphite's colours as CSS custom properties
  (`--bg`, `--accent`, …), so the first paint is right; a test keeps those in
  step with `graphite.toml`.
- The desktop client gets the themes from the `list_themes` command and sets
  the chosen one's colours on the page. The browser client gets them from
  `GET /themes.json`, and the server writes the host's default theme into the
  page.
- Each client caches the chosen theme's colours, so the next start paints in
  them before the theme list has loaded.
