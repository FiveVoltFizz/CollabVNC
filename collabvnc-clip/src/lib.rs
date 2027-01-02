//! The clipboard, shared between two computers: text, pictures and files.
//!
//! [`Engine`] owns this computer's clipboard, on a thread of its own. Text
//! goes in and out as plain strings, for VNC's cut text. Pictures and files
//! are published as a [`Clip`], and a [`Peer`] per connection copies them to
//! the other side over the collaboration channel (`ClipMsg`).
//!
//! Files are copied whole into a folder of ours before they go on the
//! clipboard, so pasting them is an ordinary paste everywhere.

mod engine;
mod files;
mod history;
mod os;
mod peer;

pub use engine::{Body, Clip, Engine, State};
pub use history::{History, Keep, View};
pub use peer::{Event, Peer, Policy};

/// The most one copy may hold, all files together.
pub const MAX_BYTES: u64 = 100 * 1024 * 1024;
/// The most files and folders in one copy.
pub const MAX_ENTRIES: usize = 5000;

/// A test is running this program with a made-up clipboard (`os::Fake`).
pub fn is_fake() -> bool {
    cfg!(debug_assertions) && std::env::var_os("COLLABVNC_FAKE_CLIPBOARD").is_some()
}

/// `problem` of an offer over [`MAX_BYTES`] or [`MAX_ENTRIES`].
pub const TOO_BIG: &str = "too_big";

#[cfg(test)]
mod tests;
