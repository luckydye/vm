//! What a VM's guest is asked, the same way on this machine and on a node:
//! a [`Target`] opens a control socket either way, and [`node::request`]
//! speaks the same protocol over it.

use crate::{
    node::{self, Target},
    protocol::{self, Request, Session, kind},
    serve::{Network, Port},
};
use serde_json::Value;
use std::time::Duration;

/// How long the guest has to answer a short command such as `ss`.
const OUTPUT_TIMEOUT: Duration = Duration::from_secs(5);

/// Loopback ports of the guest's own services: the DNS resolver, and the
/// agent's registry mirror and store (`REGISTRY_PORT`, `STORE_PORT` in `guest/tools/src/agent`).
const INTERNAL_PORTS: [u16; 3] = [53, 5100, 5101];

/// Asks the guest of VM `name` for its addresses and listening TCP ports.
pub(crate) fn network(name: &str) -> Result<Network, String> {
    let target = Target::resolve(name)?;
    let addresses = output(&target, &["ip", "-j", "-4", "addr", "show", "scope", "global"])?;
    let addresses: Vec<Value> =
        serde_json::from_str(&addresses).map_err(|error| format!("unreadable ip output: {error}"))?;
    let addresses = addresses
        .iter()
        .filter_map(|interface| interface["addr_info"].as_array())
        .flatten()
        .filter_map(|address| address["local"].as_str().map(str::to_owned))
        .collect();

    let sockets = output(&target, &["ss", "-H", "-t", "-l", "-n"])?;
    let mut ports: Vec<Port> = sockets
        .lines()
        .filter_map(|line| line.split_whitespace().nth(3))
        .filter_map(|local| local.rsplit_once(':'))
        .filter_map(|(host, port)| {
            Some(Port {
                port: port.parse().ok()?,
                loopback: host.starts_with("127.") || host.starts_with("[::1]"),
                forwarded: None,
            })
        })
        .filter(|port| !(port.loopback && INTERNAL_PORTS.contains(&port.port)))
        .collect();
    ports.sort();
    // A port open on all addresses and on loopback counts once, as reachable.
    ports.dedup_by(|later, earlier| {
        let same = later.port == earlier.port;
        if same {
            earlier.loopback &= later.loopback;
        }
        same
    });
    Ok(Network { addresses, ports })
}

/// Runs `argv` in the guest of `target` and returns its stdout.
fn output(target: &Target, argv: &[&str]) -> Result<String, String> {
    let session = Session::Exec {
        argv: argv.iter().map(|arg| (*arg).to_owned()).collect(),
    };
    let mut control = node::request(target, &Request::Open { session })?;
    control.set_timeout(Some(OUTPUT_TIMEOUT)).map_err(|error| error.to_string())?;
    let name = target.qualified_name();
    let mut output = Vec::new();
    loop {
        let frame = protocol::read_frame(&mut control.reader)
            .map_err(|error| format!("failed to ask VM {name} for its network: {error}"))?
            .ok_or_else(|| format!("VM {name} closed the connection"))?;
        match frame.kind {
            kind::DATA => output.extend_from_slice(&frame.payload),
            kind::EXIT => {
                return match <[u8; 4]>::try_from(frame.payload.as_slice()).map(i32::from_le_bytes) {
                    Ok(0) => Ok(String::from_utf8_lossy(&output).into_owned()),
                    _ => Err(format!("{} failed in VM {name}", argv[0])),
                };
            }
            _ => {}
        }
    }
}
