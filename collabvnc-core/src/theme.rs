//! Colour themes, written as TOML files.
//!
//! A theme names a colour for each of the [`KEYS`]; both clients turn them
//! into CSS custom properties (`bg = "#0b0b0c"` becomes `--bg: #0b0b0c`).
//! Theme files are small:
//!
//! ```toml
//! name = "Graphite"
//! description = "Near-black and grey, with a soft white accent"
//!
//! [colors]
//! bg     = "#0b0b0c"
//! accent = "#e4e4e7"
//! ```
//!
//! Any key a theme leaves out comes from the default theme, Graphite, so a
//! theme can change just the accent. The built-in themes live in
//! `collabvnc-core/themes/`; users add their own as `<id>.toml` in a
//! `themes` folder (the desktop client's app-data folder, or the server's
//! `--data-dir`), and a file whose id matches a built-in one replaces it.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

/// The theme both clients start with.
pub const DEFAULT: &str = "graphite";

/// Every colour a theme sets, with what it paints.
pub const KEYS: &[(&str, &str)] = &[
    ("bg", "page background"),
    ("bg-deep", "deepest background: title bar, behind the remote screen, text fields"),
    ("glass", "not used since the flat redesign; still accepted"),
    ("glass-strong", "not used since the flat redesign; still accepted"),
    ("panel", "bars, side panels and tiles"),
    ("menu", "menus, dialogs and toasts"),
    ("border", "hairline borders"),
    ("border-strong", "borders that need to stand out"),
    ("text", "body text"),
    ("text-dim", "secondary text"),
    ("text-faint", "hints and placeholders"),
    ("accent", "buttons, selection and focus"),
    ("accent2", "secondary accent: the wordmark's \"VNC\" and the emblem"),
    ("on-accent", "text and icons drawn on the accent"),
    ("glow", "the pulse around unread badges"),
    ("cursor", "remote pointer, top of its gradient"),
    ("cursor2", "remote pointer, bottom of its gradient"),
    ("green", "connected / success"),
    ("amber", "connecting / warning"),
    ("red", "errors, destructive actions and unread badges"),
    ("in-use", "a session someone besides you is using: its tile's glowing warning border"),
    ("agent", "AI agents: their mark and pointer, and the pulsing border of a tile one works on"),
    ("field1", "not used since the flat redesign; still accepted"),
    ("field2", "not used since the flat redesign; still accepted"),
    ("field3", "not used since the flat redesign; still accepted"),
    ("field4", "not used since the flat redesign; still accepted"),
];

/// The themes that ship inside the binaries, default first.
const BUILTIN: &[(&str, &str)] = &[
    ("graphite", include_str!("../themes/graphite.toml")),
    ("nebula", include_str!("../themes/nebula.toml")),
    ("emerald", include_str!("../themes/emerald.toml")),
    ("abyss", include_str!("../themes/abyss.toml")),
    ("chalk", include_str!("../themes/chalk.toml")),
    ("scarlet", include_str!("../themes/scarlet.toml")),
];

/// A loaded theme. `colors` holds every one of the [`KEYS`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Theme {
    /// The file name without `.toml`, e.g. "graphite".
    pub id: String,
    pub name: String,
    pub description: String,
    pub colors: BTreeMap<String, String>,
    /// Whether it ships with the app rather than coming from the themes folder.
    pub builtin: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ThemeFile {
    name: Option<String>,
    #[serde(default)]
    description: String,
    #[serde(default)]
    colors: BTreeMap<String, String>,
}

/// The themes on offer and the theme files that couldn't be loaded.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Themes {
    pub themes: Vec<Theme>,
    /// One line per rejected file, e.g. "ocean.toml: unknown colour \"bgg\"".
    pub errors: Vec<String>,
}

impl Theme {
    /// The colours as CSS declarations: `--bg: #0b0b0c; --bg-deep: ...;`.
    pub fn css_vars(&self) -> String {
        self.colors
            .iter()
            .map(|(k, v)| format!("--{k}: {v};"))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// A starting point for a new theme: every colour, commented out and set to
/// the default theme's value, with what it paints.
pub fn example() -> String {
    let base = default_theme();
    let mut out = String::from(
        "# A CollabVNC theme. Copy this file to <id>.toml in this folder (the id is
         # what the file is called, e.g. ocean.toml), give it a name, and uncomment
         # the colours you want to change; the rest come from Graphite. Colours are
         # any CSS colour: #rrggbb, rgba(r, g, b, a), hsl(...), or a name.

         name = \"My theme\"
         description = \"\"

         [colors]
",
    );
    for (key, what) in KEYS {
        out.push_str(&format!("# {:<26} # {what}
", format!("{key} = \"{}\"", base.colors[*key])));
    }
    out
}

/// The default theme.
pub fn default_theme() -> Theme {
    let (id, src) = BUILTIN[0];
    parse_with(id, src, None, true).expect("the default theme is valid")
}

/// Parse a theme file. Colours it leaves out come from the default theme.
pub fn parse(id: &str, src: &str) -> Result<Theme> {
    parse_with(id, src, Some(&default_theme()), false)
}

fn parse_with(id: &str, src: &str, base: Option<&Theme>, builtin: bool) -> Result<Theme> {
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        bail!("theme ids may only use letters, digits, '-' and '_'");
    }
    let file: ThemeFile = toml::from_str(src).context("not a valid theme file")?;
    let mut colors = base.map(|b| b.colors.clone()).unwrap_or_default();
    for (key, value) in file.colors {
        if !KEYS.iter().any(|(k, _)| *k == key) {
            bail!("unknown colour {key:?} (see THEMES.md for the list)");
        }
        let value = value.trim().to_string();
        check_value(&key, &value)?;
        colors.insert(key, value);
    }
    if let Some((missing, _)) = KEYS.iter().find(|(k, _)| !colors.contains_key(*k)) {
        bail!("missing colour {missing:?}");
    }
    Ok(Theme {
        id: id.to_string(),
        name: file.name.unwrap_or_else(|| id.to_string()),
        description: file.description,
        colors,
        builtin,
    })
}

/// A colour is any CSS colour: `#rgb`, `#rrggbb`, `rgba(...)`, `hsl(...)`, a
/// name like `black`. Only the characters those need are allowed, so a value
/// can't break out of the CSS declaration it's placed in.
fn check_value(key: &str, value: &str) -> Result<()> {
    let ok = !value.is_empty()
        && value.len() <= 64
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || " #(),.%/-".contains(c));
    if !ok {
        bail!("colour {key:?} = {value:?} isn't a CSS colour");
    }
    Ok(())
}

/// The built-in themes plus any `*.toml` in `dir`, sorted by name with the
/// default first. A file whose id matches a built-in theme replaces it.
pub fn load(dir: Option<&Path>) -> Themes {
    let mut out = Themes::default();
    let base = default_theme();
    for (id, src) in BUILTIN {
        let theme = if *id == DEFAULT {
            base.clone()
        } else {
            parse_with(id, src, Some(&base), true).expect("built-in themes are valid")
        };
        out.themes.push(theme);
    }

    if let Some(entries) = dir.and_then(|d| std::fs::read_dir(d).ok()) {
        let mut paths: Vec<_> = entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("toml")))
            .collect();
        paths.sort();
        for path in paths {
            let file = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let id = path.file_stem().unwrap_or_default().to_string_lossy().to_lowercase();
            let theme = std::fs::read_to_string(&path)
                .context("can't read it")
                .and_then(|src| parse(&id, &src));
            match theme {
                Ok(theme) => {
                    out.themes.retain(|t| t.id != theme.id);
                    out.themes.push(theme);
                }
                Err(e) => out.errors.push(format!("{file}: {e:#}")),
            }
        }
    }

    out.themes.sort_by(|a, b| {
        (a.id != DEFAULT, a.name.to_lowercase()).cmp(&(b.id != DEFAULT, b.name.to_lowercase()))
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtins_are_complete() {
        let themes = load(None);
        assert!(themes.errors.is_empty(), "{:?}", themes.errors);
        assert_eq!(themes.themes[0].id, DEFAULT);
        for (id, src) in BUILTIN {
            // Built-in themes set every colour themselves, so they don't
            // silently pick up the default's.
            let own = parse_with(id, src, None, true).unwrap_or_else(|e| panic!("{id}: {e:#}"));
            assert_eq!(own.colors.len(), KEYS.len(), "{id}");
        }
    }

    #[test]
    fn missing_colours_come_from_the_default() {
        let t = parse("ocean", "name = \"Ocean\"\n[colors]\naccent = \"#38bdf8\"\n").unwrap();
        assert_eq!(t.name, "Ocean");
        assert_eq!(t.colors["accent"], "#38bdf8");
        assert_eq!(t.colors["bg"], default_theme().colors["bg"]);
        assert!(!t.builtin);
    }

    #[test]
    fn rejects_bad_files() {
        assert!(parse("x", "[colors]\nbgg = \"#000\"\n").is_err());
        assert!(parse("x", "[colors]\nbg = \"#000; } body { display: none\"\n").is_err());
        assert!(parse("x", "[colors]\nbg = \"\"\n").is_err());
        assert!(parse("x", "colour = 1\n").is_err());
        assert!(parse("bad id", "").is_err());
    }

    #[test]
    fn example_uncommented_is_the_default() {
        let src: String = example()
            .lines()
            .map(|l| match l.strip_prefix("# ") {
                Some(rest) if rest.contains(" = \"") => rest.split(" #").next().unwrap().to_string(),
                _ => l.to_string(),
            })
            .collect::<Vec<_>>()
            .join("
");
        let t = parse("mine", &src).unwrap();
        assert_eq!(t.name, "My theme");
        assert_eq!(t.colors, default_theme().colors);
    }

    #[test]
    fn css_vars() {
        let t = parse("x", "[colors]\nbg = \"black\"\n").unwrap();
        assert!(t.css_vars().contains("--bg: black;"));
        assert!(t.css_vars().contains("--accent: #e4e4e7;"));
    }

    #[test]
    fn user_themes_load_and_override() {
        let dir = std::env::temp_dir().join(format!("collabvnc-themes-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Ocean.toml"), "name = \"Ocean\"\n[colors]\naccent = \"#38bdf8\"\n").unwrap();
        std::fs::write(dir.join("nebula.toml"), "name = \"My Nebula\"\n").unwrap();
        std::fs::write(dir.join("broken.toml"), "[colors]\nnope = \"#000\"\n").unwrap();
        std::fs::write(dir.join("notes.txt"), "ignored").unwrap();
        let themes = load(Some(&dir));
        std::fs::remove_dir_all(&dir).ok();

        let ids: Vec<&str> = themes.themes.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["graphite", "abyss", "chalk", "emerald", "nebula", "ocean", "scarlet"]);
        assert_eq!(themes.themes[4].name, "My Nebula");
        assert!(!themes.themes[4].builtin);
        assert_eq!(themes.errors.len(), 1);
        assert!(themes.errors[0].starts_with("broken.toml: unknown colour"), "{:?}", themes.errors);
    }

    /// The stylesheets carry the default theme's colours for the first paint,
    /// before the theme is loaded; keep them in step with graphite.toml.
    #[test]
    fn stylesheets_start_with_the_default_theme() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let theme = default_theme();
        for file in ["dist/styles.css", "collabvnc-server/web/index.html"] {
            let src = std::fs::read_to_string(root.join(file)).unwrap();
            let start = src.find("/* theme:default */").unwrap_or_else(|| panic!("{file}: no theme block"));
            let block = &src[start..start + src[start..].find('}').unwrap()];
            for (key, value) in &theme.colors {
                let decl = format!("--{key}: {value};");
                assert!(block.contains(&decl), "{file} should declare {decl}");
            }
        }
    }
}
