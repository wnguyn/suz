//! Data Saver lookahead only. Run route and DNS checks off the UI thread.
use std::net::{IpAddr, ToSocketAddrs};

fn tailnet(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => matches!(ip.octets(), [100, 64..=127, _, _]),
        IpAddr::V6(ip) => ip.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
    }
}

pub(super) fn allows_prefetch(base: &str) -> bool {
    let Ok(url) = url::Url::parse(base) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    let name = host.trim_end_matches('.');
    let host = name.trim_matches(['[', ']']);
    if name.ends_with(".ts.net") || host.parse().is_ok_and(tailnet) || wifi() {
        return true;
    }
    // Also handle MagicDNS short names, literal addresses and custom DNS.
    (host, 0)
        .to_socket_addrs()
        .is_ok_and(|mut addrs| addrs.any(|addr| tailnet(addr.ip())))
}

#[cfg(target_os = "macos")]
fn wifi() -> bool {
    use std::process::Command;
    let Ok(route) = Command::new("/sbin/route")
        .args(["-n", "get", "default"])
        .output()
    else {
        return false;
    };
    let route = String::from_utf8_lossy(&route.stdout);
    let Some(device) = route
        .lines()
        .find_map(|line| line.trim().strip_prefix("interface: "))
    else {
        return false;
    };
    // en0 can also be Ethernet. Check the hardware port instead of guessing.
    let Ok(ports) = Command::new("/usr/sbin/networksetup")
        .arg("-listallhardwareports")
        .output()
    else {
        return false;
    };
    String::from_utf8_lossy(&ports.stdout)
        .split("\n\n")
        .any(|port| {
            port.lines().any(|line| line == "Hardware Port: Wi-Fi")
                && port
                    .lines()
                    .any(|line| line.strip_prefix("Device: ") == Some(device))
        })
}

#[cfg(target_os = "linux")]
fn wifi() -> bool {
    let Ok(routes) = std::fs::read_to_string("/proc/net/route") else {
        return false;
    };
    routes
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let device = fields.next()?;
            if fields.next()? != "00000000" {
                return None;
            }
            let metric = fields.nth(4)?.parse::<u32>().ok()?;
            Some((metric, device))
        })
        .min()
        .is_some_and(|(_, device)| {
            std::path::Path::new("/sys/class/net")
                .join(device)
                .join("wireless")
                .exists()
        })
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn wifi() -> bool {
    false
}

#[test]
fn recognizes_tailnet_ranges() {
    for host in ["100.64.0.1", "100.127.255.255", "fd7a:115c:a1e0::1"] {
        assert!(tailnet(host.parse().unwrap()));
    }
    for host in ["100.63.255.255", "100.128.0.0", "fd7a:115c:a1e1::1"] {
        assert!(!tailnet(host.parse().unwrap()));
    }
}
