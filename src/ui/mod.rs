//! The user interface.

pub mod app;
pub mod folders;
mod format;
pub mod frame;
pub mod fuzzy;
pub mod letterbox;
pub mod os_media;
pub mod output;
pub mod perf;
pub mod presenter;
pub mod session;
pub mod tree;
mod widgets;

// The palette and icons every Airsplice app shares.
pub use airsplice_ui::{icons, theme};
