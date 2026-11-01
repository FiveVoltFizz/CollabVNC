# Themes

CollabVNC's colours come from themes: small TOML files. The desktop client and
the browser client read the same files and use the same colour names.

Two themes are built in:

- **Graphite** (default): near-black and grey, with a soft white accent.
- **Nebula**: the original blue-purple.

## Picking a theme

- **Desktop client**: open the **⋯** menu in the tab bar and pick a theme.
  The choice is remembered.
- **Browser client**: use the theme picker at the bottom of the collab panel.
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

- **Desktop client**: choose **Open themes folder…** in the **⋯** menu. That
  is the `themes` folder in the app's data folder; the first time, it also
  writes `example.toml.txt`, which lists every colour with Graphite's value.
  Reopen the menu to see a new or changed theme.
- **Server (browser client)**: `<data-dir>/themes/`, which is
  `./collabvnc-data/themes/` by default. The server reads it at startup.

A file with the same id as a built-in theme replaces it. A file with a mistake
in it (an unknown colour name, a value that isn't a colour, bad TOML) is
skipped: the desktop client says so in a message and its debug log, and the
server logs it.

Built-in themes live in `collabvnc-core/themes/`; add one there and to
`BUILTIN` in `collabvnc-core/src/theme.rs` to ship it.

## Colours

| Key | What it paints | Graphite | Nebula |
|---|---|---|---|
| `bg` | page background | `#0b0b0c` | `#0a0b14` |
| `bg-deep` | deepest background: title bar, behind the remote screen, text fields | `#070708` | `#07080f` |
| `glass` | not used since the flat redesign; still accepted | `rgba(24, 24, 27, 0.55)` | `rgba(22, 24, 44, 0.40)` |
| `glass-strong` | not used since the flat redesign; still accepted | `rgba(28, 28, 31, 0.80)` | `rgba(24, 26, 48, 0.66)` |
| `panel` | bars, side panels and tiles | `#141416` | `#10122a` |
| `menu` | menus, dialogs and toasts | `#1c1c1f` | `#1a1c30` |
| `border` | hairline borders | `rgba(255, 255, 255, 0.09)` | `rgba(140, 150, 255, 0.12)` |
| `border-strong` | borders that need to stand out | `rgba(255, 255, 255, 0.17)` | `rgba(150, 160, 255, 0.25)` |
| `text` | body text | `#ececee` | `#e9ebf5` |
| `text-dim` | secondary text | `#a1a1aa` | `#9aa1c0` |
| `text-faint` | hints and placeholders | `#63636b` | `#5b6080` |
| `accent` | buttons, selection and focus | `#e4e4e7` | `#6d8bff` |
| `accent2` | secondary accent: the wordmark's "VNC" and the emblem | `#9a9aa3` | `#a06bff` |
| `on-accent` | text and icons drawn on the accent | `#0b0b0c` | `#ffffff` |
| `glow` | the pulse around unread badges | `#ffffff` | `#8278ff` |
| `cursor` | remote pointer, top of its gradient | `#3f3f46` | `#7c9cff` |
| `cursor2` | remote pointer, bottom of its gradient | `#141416` | `#b07cff` |
| `green` | connected / success | `#3ddc97` | `#3ddc97` |
| `amber` | connecting / warning | `#fbbf24` | `#fbbf24` |
| `red` | errors, destructive actions and unread badges | `#ff7a8a` | `#ff7a8a` |
| `field1` | not used since the flat redesign; still accepted | `rgba(255, 255, 255, 0.045)` | `rgba(109, 139, 255, 0.32)` |
| `field2` | not used since the flat redesign; still accepted | `rgba(255, 255, 255, 0.03)` | `rgba(160, 107, 255, 0.28)` |
| `field3` | not used since the flat redesign; still accepted | `rgba(255, 255, 255, 0.025)` | `rgba(70, 150, 255, 0.22)` |
| `field4` | not used since the flat redesign; still accepted | `rgba(255, 255, 255, 0.02)` | `rgba(160, 107, 255, 0.18)` |

Translucent tints, such as the active tab's background or a hover highlight,
are mixed from these colours, so they follow the theme. White highlights and
black shadows are the same in every theme, and the themes are designed for
dark backgrounds.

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
