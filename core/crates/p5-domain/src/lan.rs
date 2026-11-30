//! Which networks to look for consoles on, and which addresses that means
//! asking. Pure arithmetic: the machine's own addresses come from
//! `p5_console::lan`, the user may name one, and the rules for turning those
//! into a list of addresses are here. The twin of `localSubnets` in
//! `backend/src/routes/ps5control.js`.

/// A network to sweep: its first address and how many bits it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Net {
    pub network: u32,
    pub prefix: u8,
}

/// Interfaces that are never the LAN a console sits on.
const VIRTUAL: &[&str] = &[
    "lo",
    "docker",
    "br-",
    "veth",
    "virbr",
    "vmnet",
    "vboxnet",
    "tailscale",
    "tun",
    "tap",
    "wg",
    "zt",
    "utun",
    "llw",
    "awdl",
];

pub fn is_virtual(interface: &str) -> bool {
    let name = interface.to_ascii_lowercase();
    VIRTUAL.iter().any(|prefix| name.starts_with(prefix))
}

/// An address this machine holds, as the network to sweep around it. Anything
/// larger than a /24 is narrowed to the /24 it sits in: asking 65 thousand
/// addresses is neither quick nor polite.
pub fn around(address: u32, prefix: u8) -> Net {
    let prefix = prefix.clamp(24, 30);
    Net {
        network: address & mask(prefix),
        prefix,
    }
}

fn mask(prefix: u8) -> u32 {
    if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - u32::from(prefix))
    }
}

/// `10.0.0.0/24`, as the user types it in Settings. A bare address is a /24.
pub fn parse_cidr(text: &str) -> Option<Net> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let (address, prefix) = match text.split_once('/') {
        Some((address, prefix)) => (address, prefix.parse::<u8>().ok()?),
        None => (text, 24),
    };
    if !(16..=30).contains(&prefix) {
        return None;
    }
    Some(around(to_u32(address)?, prefix))
}

pub fn to_u32(address: &str) -> Option<u32> {
    let parts: Vec<&str> = address.trim().split('.').collect();
    if parts.len() != 4 {
        return None;
    }
    let mut value: u32 = 0;
    for part in parts {
        value = (value << 8) | u32::from(part.parse::<u8>().ok()?);
    }
    Some(value)
}

pub fn to_text(address: u32) -> String {
    format!(
        "{}.{}.{}.{}",
        address >> 24,
        (address >> 16) & 0xff,
        (address >> 8) & 0xff,
        address & 0xff
    )
}

impl Net {
    pub fn broadcast(&self) -> u32 {
        self.network | !mask(self.prefix)
    }

    /// Every address in it that a console could have, and the broadcast that
    /// reaches the ones which only answer those.
    pub fn targets(&self) -> Vec<String> {
        let mut targets: Vec<String> = ((self.network + 1)..self.broadcast()).map(to_text).collect();
        targets.push(to_text(self.broadcast()));
        targets
    }

    pub fn label(&self) -> String {
        format!("{}/{}", to_text(self.network), self.prefix)
    }
}

/// How many bits a netmask is, which is what an interface gives instead.
pub fn prefix_of(netmask: u32) -> u8 {
    netmask.count_ones() as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_network_larger_than_a_24_is_narrowed_to_one() {
        // 192.0.2.10/16 is swept as 192.0.2.0/24.
        let net = around(to_u32("192.0.2.10").unwrap(), 16);
        assert_eq!(net.label(), "192.0.2.0/24");
        assert_eq!(to_text(net.broadcast()), "192.0.2.255");
        // Every address a console could have, and the broadcast after them.
        let targets = net.targets();
        assert_eq!(targets.len(), 255);
        assert_eq!(targets[0], "192.0.2.1");
        assert_eq!(targets[253], "192.0.2.254");
        assert_eq!(targets[254], "192.0.2.255");

        // A smaller one is kept: a /29 is eight addresses.
        let small = around(to_u32("192.168.4.10").unwrap(), 29);
        assert_eq!(small.label(), "192.168.4.8/29");
        assert_eq!(
            small.targets(),
            vec![
                "192.168.4.9",
                "192.168.4.10",
                "192.168.4.11",
                "192.168.4.12",
                "192.168.4.13",
                "192.168.4.14",
                "192.168.4.15"
            ]
        );
    }

    #[test]
    fn what_the_user_may_type_as_a_subnet() {
        assert_eq!(parse_cidr("192.0.2.0/24").unwrap().label(), "192.0.2.0/24");
        // A bare address is the /24 around it.
        assert_eq!(parse_cidr("192.0.2.5").unwrap().label(), "192.0.2.0/24");
        // Out of range, or not an address at all.
        assert!(parse_cidr("192.0.2.0/8").is_none());
        assert!(parse_cidr("192.0.2.0/31").is_none());
        assert!(parse_cidr("not an address").is_none());
        assert!(parse_cidr("").is_none());
        assert!(parse_cidr("192.0.2.300").is_none());
    }

    #[test]
    fn a_netmask_is_the_same_thing_as_a_prefix() {
        assert_eq!(prefix_of(to_u32("255.255.255.0").unwrap()), 24);
        assert_eq!(prefix_of(to_u32("255.255.0.0").unwrap()), 16);
    }

    #[test]
    fn nothing_virtual_is_a_lan_a_console_sits_on() {
        for name in ["lo", "docker0", "br-abc123", "veth1", "tailscale0", "wg0"] {
            assert!(is_virtual(name), "{name}");
        }
        for name in ["eth0", "enp3s0", "wlan0", "en0"] {
            assert!(!is_virtual(name), "{name}");
        }
    }
}
