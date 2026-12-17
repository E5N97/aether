//! Addresses a client can reach this host on: Tailscale (IPv4 100.64/10, IPv6 fd7a:115c:a1e0::/48)
//! and LAN (private IPv4, global/ULA IPv6). Loopback, link-local and virtual-switch adapters
//! (Hyper-V, WSL, VirtualBox, VMware) are left out.

use std::net::IpAddr;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Tailscale,
    Lan,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Tailscale => "tailscale",
            Kind::Lan => "lan",
        }
    }
}

#[derive(Clone, Debug)]
pub struct HostAddr {
    pub kind: Kind,
    pub ip: IpAddr,
    pub interface: String,
    /// The adapter's hardware address (LAN only): what a sleeping PC's network card wakes to.
    pub mac: Option<String>,
}

pub fn is_tailscale(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.octets()[0] == 100 && (v4.octets()[1] & 0xC0) == 64,
        IpAddr::V6(v6) => v6.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
    }
}

/// Every reachable address, Tailscale first, IPv4 before IPv6.
pub fn list() -> Vec<HostAddr> {
    const SKIP: [&str; 6] = ["vethernet", "wsl", "virtualbox", "vmware", "loopback", "docker"];
    let mut out: Vec<HostAddr> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter(|i| !i.is_loopback())
        .filter(|i| !SKIP.iter().any(|s| i.name.to_lowercase().contains(s)))
        .filter_map(|i| {
            let ip = i.ip();
            let kind = if is_tailscale(&ip) {
                Kind::Tailscale
            } else {
                match ip {
                    IpAddr::V4(v4) if v4.is_private() => Kind::Lan,
                    // Global unicast (2000::/3) or unique-local (fc00::/7); not link-local.
                    IpAddr::V6(v6) if (v6.segments()[0] & 0xe000) == 0x2000 || (v6.segments()[0] & 0xfe00) == 0xfc00 => Kind::Lan,
                    _ => return None,
                }
            };
            let mac = if kind == Kind::Lan { mac_of(&i.name) } else { None };
            Some(HostAddr { kind, ip, interface: i.name, mac })
        })
        .collect();
    out.sort_by_key(|a| (a.kind, a.ip.is_ipv6()));
    out.dedup_by_key(|a| a.ip);
    out
}

/// How to write an address for a client: IPv6 in brackets so `:port` can follow.
pub fn display(ip: &IpAddr) -> String {
    match ip {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => format!("[{v6}]"),
    }
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
fn mac_of(interface: &str) -> Option<String> {
    mac_address::mac_address_by_name(interface).ok().flatten().map(|m| m.to_string().to_lowercase())
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
fn mac_of(_: &str) -> Option<String> {
    None
}
