//! OMT (Open Media Transport): video and sound over the network, open and
//! royalty free. Sending, receiving and discovery, written against the
//! protocol (libomtnet, MIT, Copyright (c) 2025 Open Media Transport
//! Contributors, is the reference), and the VMX codec ([`vmx`], from
//! libvmx).
//!
//! - Discovery: DNS-SD `_omt._tcp`, sources named `HOSTNAME (Source)`.
//!   Receivers can also connect to `omt://host:port` directly.
//! - TCP, senders on the first free port from 6400. See [`wire`] for the
//!   frames and [`sender`] / [`receiver`] for the two ends.

pub mod discovery;
pub mod receiver;
pub mod sender;
pub mod vmx;
pub mod wire;

pub use discovery::{Discovery, Source};
pub use receiver::{Received, Receiver};
pub use sender::{Image, Sender};

/// The ports senders listen on, first free one taken.
pub const PORTS: std::ops::RangeInclusive<u16> = 6400..=6600;
pub const SERVICE: &str = "_omt._tcp.local.";

/// The hostname as OMT shows it: without its domain.
pub fn host() -> String {
    let mut buf = [0u8; 256];
    let name = if unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) } == 0 {
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        String::from_utf8_lossy(&buf[..end]).into_owned()
    } else {
        "AIRSPLICE".into()
    };
    name.split('.').next().unwrap_or("AIRSPLICE").to_string()
}

/// The name receivers list for a source called `name`: `HOSTNAME (name)`,
/// the hostname upper case, at most 63 characters.
pub fn source_name(name: &str) -> String {
    let full = format!("{} ({name})", host().to_uppercase());
    full.chars().take(63).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_names_are_as_receivers_expect() {
        let n = source_name("AirSplice Player");
        assert!(n.ends_with(" (AirSplice Player)") && n.len() <= 63);
        assert_eq!(n, n.to_uppercase().replace("(AIRSPLICE PLAYER)", "(AirSplice Player)"));
    }
}
