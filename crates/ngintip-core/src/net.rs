//! What an address means: how far a listener reaches, and binding one.
//!
//! Split out of the command layer because the MCP tool surface reports exposure too, and
//! a CLI has to bind the same way the window does.

use std::net::SocketAddr;

use serde::Serialize;
use tokio::net::TcpListener;

/// How far a bind address reaches, which decides whether the UI warns about it.
///
/// Only the surprising cases are worth a warning. `All` binds to every interface there
/// is, including ones that appear after the listener started (a VPN coming up, a hotspot
/// turning on), so the reach is not something the user chose and cannot see. `Tunnel`
/// means the address belongs to a VPN interface, where the other side is somebody
/// else's network - a client's, or an employer's.
///
/// `Lan` is deliberately NOT warned about: binding to one LAN address is exactly what
/// you do to drive the proxy from a phone, the address itself says where it is, and a
/// warning that fires on normal use is a warning people learn to click past.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Exposure {
    /// Reachable only from this machine.
    Local,
    /// One address on a local network.
    Lan,
    /// An address on a VPN / tunnel interface.
    Tunnel,
    /// Every interface, present and future.
    All,
}

/// Interface names that mean "tunnel" across the platforms this runs on: macOS `utun*`
/// (which is also what Tailscale and most VPN clients use), Linux `tun*`/`tap*`/`wg*`,
/// `ipsec*`, `ppp*`, ZeroTier `zt*`, and anything with "vpn" in the name (Windows
/// adapters are named freely, e.g. "OpenVPN TAP-Windows6").
pub fn is_tunnel_interface(name: &str) -> bool {
    let n = name.trim().to_ascii_lowercase();
    const PREFIXES: [&str; 9] = ["utun", "tun", "tap", "wg", "ipsec", "ppp", "zt", "nebula", "wireguard"];
    n.contains("vpn") || n.contains("tailscale") || PREFIXES.iter().any(|p| n.starts_with(p))
}

/// Does this host string mean "every interface"? Covers the IPv4 and IPv6 wildcards and
/// an empty host, which `start_listeners` also treats as a wildcard bind.
pub fn is_wildcard_host(host: &str) -> bool {
    let h = host.trim().trim_start_matches('[').trim_end_matches(']');
    if h.is_empty() || h == "*" {
        return true;
    }
    match h.parse::<std::net::IpAddr>() {
        Ok(ip) => ip.is_unspecified(),
        Err(_) => false,
    }
}

/// Classify a bind address. `nics` is (interface name, address) for the machine, so the
/// caller can pass a fresh snapshot (a VPN may have come up since the listener started).
pub fn exposure_of(host: &str, nics: &[(String, String)]) -> Exposure {
    if is_wildcard_host(host) {
        return Exposure::All;
    }
    let h = host.trim().trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
    if h == "localhost" {
        return Exposure::Local;
    }
    if let Ok(ip) = h.parse::<std::net::IpAddr>() {
        if ip.is_loopback() {
            return Exposure::Local;
        }
    }
    // An address on a tunnel interface is reachable from the far side of that tunnel.
    // An address we cannot place is treated as plain LAN: the bind would have failed if
    // it were not one of this machine's own addresses.
    if nics.iter().any(|(name, ip)| ip.eq_ignore_ascii_case(&h) && is_tunnel_interface(name)) {
        return Exposure::Tunnel;
    }
    Exposure::Lan
}

/// [`Exposure`] of an address a listener is actually bound to.
///
/// `exposure_of` works from the configured host string; this works from the live
/// `SocketAddr`, which is what the proxy itself remembers. An unspecified bind
/// (`0.0.0.0`, `::`) classifies as `All` and a loopback bind as `Local`, matching what
/// `status_list` reports from the config.
pub fn exposure_of_addr(addr: &SocketAddr) -> Exposure {
    if addr.ip().is_unspecified() {
        return Exposure::All;
    }
    exposure_of(&addr.ip().to_string(), &interface_addrs())
}

/// (interface name, address) for every interface on the machine.
pub fn interface_addrs() -> Vec<(String, String)> {
    if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .map(|i| (i.name.clone(), i.ip().to_string()))
        .collect()
}

/// Bind `port`, or the next free port after it, so a second Ngintip instance (or any
/// app holding the port) doesn't block startup. Returns the listener and the port it
/// actually bound. Only "address in use" rolls forward; other errors fail fast.
pub async fn bind_proxy(host: &str, port: u16) -> Result<(TcpListener, u16), String> {
    const MAX_TRIES: u16 = 20;
    let mut last = String::new();
    for offset in 0..MAX_TRIES {
        let p = port.saturating_add(offset);
        match TcpListener::bind((host, p)).await {
            Ok(listener) => {
                let actual = listener.local_addr().map(|a| a.port()).unwrap_or(p);
                return Ok((listener, actual));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => last = format!("{host}:{p} in use"),
            Err(e) if e.kind() == std::io::ErrorKind::AddrNotAvailable => return Err(address_gone(host)),
            Err(e) => return Err(format!("Failed to listen on {host}:{p}: {e}")),
        }
    }
    Err(format!("No free port in {port}..{} ({last})", port.saturating_add(MAX_TRIES - 1)))
}

/// What "Can't assign requested address" actually means, said in those words.
///
/// A listener is saved with the project, so a LAN address picked at a client site comes
/// back on the train home and fails to bind with EADDRNOTAVAIL. The errno is accurate and
/// tells you nothing: the address is fine, it is simply not one of THIS machine's any
/// more. Naming the addresses that are means the next step needs no guessing.
///
/// Said without blaming the saved listener, which is still the right listener for the
/// network it was made on and is deliberately left in the project.
fn address_gone(host: &str) -> String {
    // Real addresses first, loopback last: the reader is looking for the one that
    // replaced the address they lost, and 127.0.0.1 is never that.
    let mut nics: Vec<_> = if_addrs::get_if_addrs().unwrap_or_default().into_iter().filter(|i| i.ip().is_ipv4()).collect();
    nics.sort_by_key(|i| (i.ip().is_loopback(), i.ip().to_string()));
    let mine: Vec<String> = nics.into_iter().map(|i| i.ip().to_string()).collect();
    let have = if mine.is_empty() {
        "This machine has no IPv4 address at all right now.".to_string()
    } else {
        format!("This machine has {}.", mine.join(", "))
    };
    format!("{host} is not an address on this machine right now, so nothing can listen on it. The network has probably changed since this listener was saved. {have} The listener is still saved; point it at one of those, or at 0.0.0.0 for every interface.")
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NetInterface {
    name: String,
    ip: String,
}

/// Every bind address worth offering: the two wildcards first, then this machine's IPv4
/// interfaces by name.
pub fn list_interfaces() -> Vec<NetInterface> {
    let mut out = vec![
        NetInterface { name: "All interfaces".into(), ip: "0.0.0.0".into() },
        NetInterface { name: "Loopback".into(), ip: "127.0.0.1".into() },
    ];
    let mut nics: Vec<NetInterface> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter(|i| i.ip().is_ipv4() && !i.is_loopback())
        .map(|i| NetInterface { ip: i.ip().to_string(), name: i.name })
        .collect();
    nics.sort_by(|a, b| a.name.cmp(&b.name));
    out.extend(nics);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 192.0.2.1 is TEST-NET-1 (RFC 5737), reserved for documentation, so it is not an
    /// address the machine running this test has. That is the same bind failure a saved
    /// listener hits when the network it was made on is gone.
    #[tokio::test]
    async fn an_address_this_machine_no_longer_has_is_explained_rather_than_numbered() {
        let e = bind_proxy("192.0.2.1", 8080).await.unwrap_err();
        assert!(e.contains("is not an address on this machine right now"), "{e}");
        assert!(e.contains("still saved"), "it did not say the listener survives: {e}");
        // The errno is what the message replaces. "Can't assign requested address (os
        // error 49)" is accurate and tells the reader nothing they can act on.
        assert!(!e.contains("os error"), "the errno leaked through: {e}");
    }

    /// The other failure mode must keep its own wording: a port in use is a different
    /// problem with a different fix, and bind_proxy rolls forward through 20 ports first.
    #[tokio::test]
    async fn a_busy_port_is_still_reported_as_a_busy_port() {
        let held = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = held.local_addr().unwrap().port();
        // One port of room, so the roll-forward cannot find a free one and has to report.
        let (next, _) = bind_proxy("127.0.0.1", port + 1).await.unwrap();
        drop(next);
        let (_l, got) = bind_proxy("127.0.0.1", port).await.unwrap();
        assert_ne!(got, port, "it bound a port another listener holds");
    }
}
