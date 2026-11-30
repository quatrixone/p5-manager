//! This machine's own addresses, which is how "find my consoles" knows what
//! to ask without the user naming a subnet. The rules for turning them into
//! addresses are `p5_domain::lan`.

use network_interface::{Addr, NetworkInterface, NetworkInterfaceConfig};
use p5_domain::lan::{self as rules, Net};

/// The networks a console could be on: every address this machine holds on a
/// real interface, as the network around it.
pub fn local_nets() -> Vec<Net> {
    let Ok(interfaces) = NetworkInterface::show() else {
        return Vec::new();
    };
    let mut nets: Vec<Net> = Vec::new();
    for interface in interfaces {
        if rules::is_virtual(&interface.name) {
            continue;
        }
        for address in interface.addr {
            let Addr::V4(v4) = address else { continue };
            let text = v4.ip.to_string();
            // A link-local address means no network was ever handed out.
            if v4.ip.is_loopback() || text.starts_with("169.254.") {
                continue;
            }
            let Some(ip) = rules::to_u32(&text) else { continue };
            let prefix = v4
                .netmask
                .and_then(|mask| rules::to_u32(&mask.to_string()))
                .map(rules::prefix_of)
                .unwrap_or(24);
            let net = rules::around(ip, prefix);
            if !nets.contains(&net) {
                nets.push(net);
            }
        }
    }
    nets
}
