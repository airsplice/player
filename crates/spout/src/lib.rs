//! A Spout 2 sender: a picture shared with other apps on this PC through a
//! Direct3D 11 texture, with only the system's Direct3D and Win32 calls (no
//! Spout SDK). The protocol is named Win32 objects (the Spout SDK by Lynn
//! Jarvis, BSD 2-Clause, is the reference):
//!
//! - `SpoutSenderNames`: shared memory listing every sender's name in
//!   256-byte slots, sorted, ended by an empty slot; locked by
//!   `SpoutSenderNames_mutex`. `ActiveSenderName` names the one receivers
//!   pick when they are not told which.
//! - A 280-byte block named after the sender (and its `_mutex`): the
//!   texture's legacy shared handle (32 bits), width, height, DXGI format
//!   (87, BGRA), usage 0, the exe's path, partner id 0.
//! - The texture: BGRA, shared with a legacy handle (no keyed mutex, which
//!   DirectX 9 receivers cannot open). Each frame is written while holding
//!   `<name>_SpoutAccessMutex`, then `<name>_Count_Semaphore` goes up by
//!   one so receivers know it is new.
//!
//! The info block is made before the name is listed, so no other app can
//! see the name without its block and take it off the list. A mutex left
//! by a receiver that crashed counts as taken (it is ours), never as busy.

#[cfg(windows)]
mod windows_sender;
#[cfg(windows)]
pub use windows_sender::Spout;

/// Slot size in the sender list, and the most slots it has.
pub const NAME_LEN: usize = 256;
pub const MAX_SENDERS: usize = 64;

/// The bytes of the sender list for `names`: each in a 256-byte slot, an
/// empty slot after the last unless it is full. `slots` is how many fit.
pub fn list_bytes(names: &std::collections::BTreeSet<String>, slots: usize) -> Vec<u8> {
    let mut out = vec![0u8; slots * NAME_LEN];
    for (i, name) in names.iter().take(slots).enumerate() {
        let b = name.as_bytes();
        let n = b.len().min(NAME_LEN - 1);
        out[i * NAME_LEN..i * NAME_LEN + n].copy_from_slice(&b[..n]);
    }
    out
}

/// The names in a sender list: slots up to the first empty one.
pub fn list_names(bytes: &[u8]) -> std::collections::BTreeSet<String> {
    bytes
        .chunks(NAME_LEN)
        .take_while(|slot| slot.first().is_some_and(|&b| b != 0))
        .map(|slot| {
            let end = slot.iter().position(|&b| b == 0).unwrap_or(slot.len());
            String::from_utf8_lossy(&slot[..end]).into_owned()
        })
        .collect()
}

/// The 280-byte info block.
pub fn info_bytes(handle: u32, width: u32, height: u32, description: &str) -> [u8; 280] {
    let mut out = [0u8; 280];
    out[0..4].copy_from_slice(&handle.to_le_bytes());
    out[4..8].copy_from_slice(&width.to_le_bytes());
    out[8..12].copy_from_slice(&height.to_le_bytes());
    out[12..16].copy_from_slice(&87u32.to_le_bytes());
    // usage (16..20) and partner id (276..280) stay 0.
    let d = description.as_bytes();
    let n = d.len().min(255);
    out[20..20 + n].copy_from_slice(&d[..n]);
    out
}

/// A name for a sender that no other sender has: `name`, or `name_1`,
/// `name_2` and so on.
pub fn free_name(name: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(name) {
        return name.to_string();
    }
    (1..).map(|i| format!("{name}_{i}")).find(|n| !taken(n)).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn the_sender_list_is_sorted_slots_ended_by_an_empty_one() {
        let names: BTreeSet<String> = ["Resolume", "AirSplice Player", "OBS"].map(String::from).into();
        let bytes = list_bytes(&names, 4);
        assert_eq!(bytes.len(), 4 * 256);
        assert_eq!(&bytes[..16], b"AirSplice Player");
        assert_eq!(&bytes[256..259], b"OBS");
        assert_eq!(bytes[3 * 256], 0, "an empty slot ends it");
        assert_eq!(list_names(&bytes), names);
        // A full list has no empty slot; reading stops at the end.
        assert_eq!(list_names(&list_bytes(&names, 2)).len(), 2);
    }

    #[test]
    fn the_info_block_is_as_receivers_read_it() {
        let b = info_bytes(0x1234, 1920, 1080, r"C:\Program Files\AirSplice\airsplice-player.exe");
        assert_eq!(u32::from_le_bytes(b[0..4].try_into().unwrap()), 0x1234);
        assert_eq!(u32::from_le_bytes(b[4..8].try_into().unwrap()), 1920);
        assert_eq!(u32::from_le_bytes(b[12..16].try_into().unwrap()), 87, "BGRA");
        assert_eq!(&b[16..20], &[0; 4], "usage");
        assert_eq!(&b[20..23], b"C:\\");
        assert_eq!(&b[276..280], &[0; 4], "partner id");
    }

    #[test]
    fn a_name_in_use_gets_a_number() {
        assert_eq!(free_name("AirSplice Player", |_| false), "AirSplice Player");
        let taken = ["AirSplice Player", "AirSplice Player_1"];
        assert_eq!(free_name("AirSplice Player", |n| taken.contains(&n)), "AirSplice Player_2");
    }
}
