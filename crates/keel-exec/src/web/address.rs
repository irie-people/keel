//! Which addresses a fetch may reach: public unicast only, unless the user
//! opened this machine. The ranges are IANA's special-purpose registries.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// Why `ip` may not be reached; `None` when it may. `allow_local` opens
/// loopback and nothing else.
pub(super) fn refusal(ip: IpAddr, allow_local: bool) -> Option<&'static str> {
    let why = match ip {
        IpAddr::V4(ip) => v4(ip),
        IpAddr::V6(ip) => v6(ip),
    };
    why.filter(|w| !(allow_local && *w == LOOPBACK))
}

const LOOPBACK: &str = "loopback";

fn v4(ip: Ipv4Addr) -> Option<&'static str> {
    let [a, b, c, _] = ip.octets();
    // Azure's host address, a public one that answers only from inside.
    if ip == Ipv4Addr::new(168, 63, 129, 16) {
        return Some("cloud host");
    }
    Some(match (a, b, c) {
        (127, ..) => LOOPBACK,
        (0, ..) => "unspecified",
        (10, ..) | (192, 168, _) => "private",
        (172, 16..=31, _) => "private",
        (169, 254, _) => "link-local",
        (100, 64..=127, _) => "shared",
        (224..=239, ..) => "multicast",
        (240..=255, ..)
        | (192, 0, 0 | 2)
        | (192, 88, 99)
        | (198, 18 | 19, _)
        | (198, 51, 100)
        | (203, 0, 113) => "reserved",
        _ => return None,
    })
}

fn v6(ip: Ipv6Addr) -> Option<&'static str> {
    if ip.is_loopback() {
        return Some(LOOPBACK);
    }
    let s = ip.segments();
    let tail = || {
        let [.., a, b, c, d] = ip.octets();
        Ipv4Addr::new(a, b, c, d)
    };
    // IPv4-mapped, and the translation prefix an IPv6-only network answers
    // with: each is as good as the IPv4 address inside.
    if let Some(inner) = ip.to_ipv4_mapped() {
        return v4(inner);
    }
    if s[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
        return v4(tail());
    }
    Some(match s[0] {
        _ if ip.is_unspecified() => "unspecified",
        0xfc00..=0xfdff => "private",
        0xfe80..=0xfebf => "link-local",
        0xff00..=0xffff => "multicast",
        // Global unicast, less IETF's own block (Teredo among them), 6to4,
        // which wraps any IPv4 address, and the documentation blocks.
        0x2001 if s[1] < 0x200 || s[1] == 0x0db8 => "reserved",
        0x2002 => "reserved",
        0x3fff if s[1] < 0x1000 => "reserved",
        0x2000..=0x3fff => return None,
        _ => "reserved",
    })
}
