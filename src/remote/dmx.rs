//! DMX512 levels from the network: Art-Net's ArtDmx packets and sACN's
//! (ANSI E1.31) data packets. Only what a receiver needs is read; every
//! other packet (polls, sync, discovery, other start codes) is ignored.

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Art-Net's UDP port. Fixed by the protocol: desks always send to it.
pub const ARTNET_PORT: u16 = 6454;
/// sACN's UDP port, also fixed.
pub const SACN_PORT: u16 = 5568;

/// One universe's levels from a packet.
#[derive(Debug, PartialEq)]
pub struct Universe<'a> {
    /// In the protocol's own numbering: Art-Net's 15-bit port-address
    /// (from 0), or sACN's universe (from 1).
    pub number: u16,
    /// Slot 1 first. Packets may carry fewer than 512 slots; the rest are
    /// read as 0.
    pub slots: &'a [u8],
    /// sACN's source id and priority, for choosing between sources;
    /// `None` for Art-Net.
    pub source: Option<([u8; 16], u8)>,
}

/// The levels in an Art-Net ArtDmx packet; `None` for anything else.
pub fn parse_artnet(packet: &[u8]) -> Option<Universe<'_>> {
    if packet.len() < 18 || &packet[..8] != b"Art-Net\0" {
        return None;
    }
    // OpDmx, sent low byte first.
    if u16::from_le_bytes([packet[8], packet[9]]) != 0x5000 {
        return None;
    }
    // The port-address: Net (7 bits) then SubUni (sub-net and universe).
    let number = u16::from_be_bytes([packet[15] & 0x7f, packet[14]]);
    let length = u16::from_be_bytes([packet[16], packet[17]]) as usize;
    let slots = packet.get(18..18 + length.min(512))?;
    Some(Universe { number, slots, source: None })
}

/// sACN's root layer packet identifier.
const ACN_ID: &[u8; 12] = b"ASC-E1.17\0\0\0";

/// The levels in an sACN data packet; `None` for anything else, and for
/// preview data (meant for visualisers, not the stage) and a source's
/// stream-terminated notice.
pub fn parse_sacn(packet: &[u8]) -> Option<Universe<'_>> {
    if packet.len() < 126 || packet[0..2] != [0x00, 0x10] || &packet[4..16] != ACN_ID {
        return None;
    }
    // Root vector: E1.31 data. Framing vector: a data packet (not sync or
    // discovery). DMP vector: set property.
    if packet[18..22] != [0, 0, 0, 4] || packet[40..44] != [0, 0, 0, 2] || packet[117] != 0x02 {
        return None;
    }
    let options = packet[112];
    if options & 0xc0 != 0 {
        return None;
    }
    // A start code other than 0 is not levels (text, test packets, RDM).
    if packet[125] != 0 {
        return None;
    }
    let number = u16::from_be_bytes([packet[113], packet[114]]);
    // The count includes the start code.
    let count = u16::from_be_bytes([packet[123], packet[124]]) as usize;
    let slots = packet.get(126..126 + count.saturating_sub(1).min(512))?;
    let mut cid = [0; 16];
    cid.copy_from_slice(&packet[22..38]);
    Some(Universe { number, slots, source: Some((cid, packet[108])) })
}

/// How long an sACN source is heard after its last packet (the standard's
/// network data loss timeout).
const SOURCE_TIMEOUT: Duration = Duration::from_millis(2500);

/// Picks which sACN sources to follow, as the standard asks: the highest
/// priority one heard lately. A backup desk at a lower priority takes over
/// when the main one goes quiet. Sources at the same priority are not
/// merged; the latest packet wins.
#[derive(Default)]
pub struct Sources {
    heard: HashMap<[u8; 16], (u8, Instant)>,
}

impl Sources {
    /// Whether to follow a packet from `cid` at `priority`, received `now`.
    pub fn follow(&mut self, cid: [u8; 16], priority: u8, now: Instant) -> bool {
        self.heard.retain(|_, (_, at)| now.duration_since(*at) < SOURCE_TIMEOUT);
        self.heard.insert(cid, (priority, now));
        self.heard.values().all(|(p, _)| *p <= priority)
    }
}

/// The sACN multicast group for `universe`: 239.255.hi.lo.
pub fn sacn_group(universe: u16) -> std::net::Ipv4Addr {
    let [hi, lo] = universe.to_be_bytes();
    std::net::Ipv4Addr::new(239, 255, hi, lo)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn artnet(port_address: u16, slots: &[u8]) -> Vec<u8> {
        let mut p = b"Art-Net\0".to_vec();
        p.extend([0x00, 0x50, 0, 14, 0, 0]);
        p.extend([(port_address & 0xff) as u8, (port_address >> 8) as u8]);
        p.extend((slots.len() as u16).to_be_bytes());
        p.extend(slots);
        p
    }

    pub fn sacn(universe: u16, cid: u8, priority: u8, options: u8, slots: &[u8]) -> Vec<u8> {
        let mut p = vec![0x00, 0x10, 0x00, 0x00];
        p.extend(ACN_ID);
        p.extend([0x72, 0x00, 0, 0, 0, 4]);
        p.extend([cid; 16]);
        p.extend([0x72, 0x00, 0, 0, 0, 2]);
        p.extend([0u8; 64]);
        p.extend([priority, 0, 0, 0, options]);
        p.extend(universe.to_be_bytes());
        p.extend([0x72, 0x00, 0x02, 0xa1, 0, 0, 0, 1]);
        p.extend((slots.len() as u16 + 1).to_be_bytes());
        p.push(0);
        p.extend(slots);
        p
    }

    #[test]
    fn artnet_levels_and_their_port_address() {
        let packet = artnet(0x0123, &[10, 20, 30, 40]);
        let u = parse_artnet(&packet).unwrap();
        assert_eq!((u.number, u.slots), (0x0123, &[10, 20, 30, 40][..]));
        assert_eq!(u.source, None);
        // Not ArtDmx (an ArtPoll), not Art-Net, cut short.
        let mut poll = packet.clone();
        poll[9] = 0x20;
        assert_eq!(parse_artnet(&poll), None);
        assert_eq!(parse_artnet(b"hello"), None);
        assert_eq!(parse_artnet(&packet[..20]), None);
    }

    #[test]
    fn sacn_levels_and_what_is_not_levels() {
        let packet = sacn(7, 1, 100, 0, &[1, 2, 3]);
        let u = parse_sacn(&packet).unwrap();
        assert_eq!((u.number, u.slots, u.source), (7, &[1, 2, 3][..], Some(([1; 16], 100))));
        assert_eq!(parse_sacn(&sacn(7, 1, 100, 0x80, &[1])), None, "preview data");
        assert_eq!(parse_sacn(&sacn(7, 1, 100, 0x40, &[1])), None, "stream terminated");
        let mut text = packet.clone();
        text[125] = 0x17;
        assert_eq!(parse_sacn(&text), None, "another start code");
        assert_eq!(parse_sacn(&packet[..127]), None, "cut short");
        assert_eq!(sacn_group(1), std::net::Ipv4Addr::new(239, 255, 0, 1));
        assert_eq!(sacn_group(0x0203), std::net::Ipv4Addr::new(239, 255, 2, 3));
    }

    #[test]
    fn the_highest_priority_sacn_source_is_followed_until_it_goes_quiet() {
        let mut sources = Sources::default();
        let t = Instant::now();
        assert!(sources.follow([1; 16], 100, t), "main desk");
        assert!(!sources.follow([2; 16], 50, t), "backup, lower");
        assert!(sources.follow([1; 16], 100, t + Duration::from_secs(1)));
        // The main desk stops sending.
        assert!(sources.follow([2; 16], 50, t + Duration::from_secs(4)), "backup takes over");
        assert!(sources.follow([1; 16], 100, t + Duration::from_secs(5)), "main is back");
        assert!(!sources.follow([2; 16], 50, t + Duration::from_secs(5)));
    }
}
