//! The application's version, in one place.
//!
//! The number is the workspace version in the root `Cargo.toml` (every crate
//! inherits it), kept to plain `MAJOR.MINOR.PATCH` because the Windows MSI
//! bundler rejects pre-release tags. The release channel lives here instead.
//! Together they make the label the apps show: "Alpha 0.0.1".
//!
//! To release: bump `version` in the root `Cargo.toml` and in
//! `collabvnc-tauri/tauri.conf.json`, change [`CHANNEL`] when moving to beta
//! (or empty it for 1.0), and tag the commit `v<version>-<channel>`.

/// The release channel: "alpha", then "beta", then "" for a stable release.
pub const CHANNEL: &str = "alpha";

/// The version number, e.g. "0.0.1".
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// What the apps show and `--version` prints, e.g. "Alpha 0.0.1".
pub fn label() -> String {
    let mut chars = CHANNEL.chars();
    match chars.next() {
        Some(first) => format!("{}{} {}", first.to_uppercase(), chars.as_str(), VERSION),
        None => VERSION.to_string(),
    }
}

/// The matching git tag, e.g. "v0.0.1-alpha".
pub fn tag() -> String {
    if CHANNEL.is_empty() {
        format!("v{VERSION}")
    } else {
        format!("v{VERSION}-{CHANNEL}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_is_plain_semver() {
        let parts: Vec<&str> = VERSION.split('.').collect();
        assert_eq!(parts.len(), 3, "{VERSION}");
        assert!(parts.iter().all(|p| p.parse::<u32>().is_ok()), "{VERSION}");
    }

    #[test]
    fn label_and_tag() {
        assert_eq!(label(), format!("Alpha {VERSION}"));
        assert_eq!(tag(), format!("v{VERSION}-alpha"));
    }
}
