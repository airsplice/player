//! Syphon on macOS, with no Syphon framework: only the system's
//! CoreFoundation, IOSurface and Foundation. A [`Server`] shares pictures
//! with other apps; a [`Client`] receives a server's, and the [`Directory`]
//! lists the servers there are.
//!
//! The wire protocol has not changed since 2010; Syphon's own source (BSD)
//! is the reference. See `server.rs` for how it works.

#[cfg(target_os = "macos")]
pub mod ffi;
#[cfg(target_os = "macos")]
mod client;
#[cfg(target_os = "macos")]
mod server;

#[cfg(target_os = "macos")]
pub use client::{Client, Description, Directory};
#[cfg(target_os = "macos")]
pub use server::Server;
