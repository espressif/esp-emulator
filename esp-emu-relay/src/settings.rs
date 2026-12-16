//! The relay's configuration file, and what a relay that serves the public must and must not set.

use std::net::IpAddr;

use crate::server::Config;

// A DNS name: labels of letters, digits, '-' and '_', and an optional trailing dot
fn host_name(name: &str) -> bool {
    let name = name.strip_suffix('.').unwrap_or(name);
    name.parse::<IpAddr>().is_err()
        && !name.is_empty()
        && name.split('.').all(|l| !l.is_empty() && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'))
}

/// True for an origin a public relay may name: `https://HOST[:PORT]`, where HOST is a DNS name, or
/// `*.` and a DNS name of at least three labels. A pattern as wide as `https://*.com` would let every
/// matching site make its visitors' browsers use the relay.
pub fn public_origin(origin: &str) -> bool {
    let Some(rest) = origin.strip_prefix("https://") else { return false };
    let host = match rest.rsplit_once(':') {
        Some((host, port)) if port.parse::<u16>().is_ok_and(|p| p != 0) => host,
        Some(_) => return false,
        None => rest,
    };
    match host.strip_prefix("*.") {
        Some(base) => host_name(base) && base.split('.').count() >= 3,
        None => host_name(host),
    }
}

/// Options that take no value. In a file, `name` alone or `name = true` sets one, `name = false` leaves it off.
pub const SWITCHES: &[&str] = &["public", "allow-private"];

/// Options that take a value. A name in neither list is unknown, in a file and on the command line.
pub const VALUE_OPTIONS: &[&str] = &[
    "port", "bind", "allow-origin", "allow-host", "allow-port", "max-connections", "max-connections-per-ip",
    "max-flow-time", "max-mib-per-hour", "trusted-proxy", "idle-timeout", "tls-cert", "tls-key",
    "proxy-client-ca", "token", "forward",
];

/// The command-line arguments that configuration file `text` stands for. Each line is an option
/// without its leading `--`: `name = value`, or a switch alone. `#` starts a comment.
pub fn file_args(text: &str) -> Result<Vec<String>, String> {
    let mut args = Vec::new();
    for (index, raw) in text.lines().enumerate() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let at = index + 1;
        let (name, value) = match line.split_once('=') {
            Some((name, value)) => (name.trim(), Some(value.trim())),
            None => (line, None),
        };
        if name.is_empty() || name.starts_with('-') || name.contains(char::is_whitespace) {
            return Err(format!("line {at}: '{line}' is not 'name = value'"));
        }
        if name == "config" {
            return Err(format!("line {at}: a configuration file cannot name another"));
        }
        if !SWITCHES.contains(&name) && !VALUE_OPTIONS.contains(&name) {
            return Err(format!("line {at}: unknown option {name}"));
        }
        if SWITCHES.contains(&name) {
            match value {
                None | Some("true") => args.push(format!("--{name}")),
                Some("false") => {}
                Some(other) => return Err(format!("line {at}: {name} takes true or false, not '{other}'")),
            }
            continue;
        }
        match value {
            Some(value) if !value.is_empty() => {
                args.push(format!("--{name}"));
                args.push(value.to_string());
            }
            _ => return Err(format!("line {at}: {name} needs a value")),
        }
    }
    Ok(args)
}

/// Why `config` cannot serve the public; empty when nothing stops it. `allow_private` is the
/// `--allow-private` switch, which `config` holds only as a resolver function.
pub fn public_problems(config: &Config, allow_private: bool) -> Vec<&'static str> {
    let mut problems = Vec::new();
    if config.policy.origins.is_empty() {
        problems.push("--allow-origin: name the pages that may use the relay");
    }
    if !config.policy.origins.iter().all(|o| public_origin(o)) {
        problems.push("--allow-origin: use https://HOST origins, with '*' only as the first label of a name with three more labels, such as https://*.previews.example.com");
    }
    if config.policy.hosts.is_empty() {
        problems.push("--allow-host: name the hosts that the firmware may reach");
    }
    if config.policy.hosts.iter().any(|h| h.contains('*')) {
        problems.push("--allow-host: use exact names, because a '*' pattern also widens the TLS server names that the relay accepts");
    } else if !config.policy.hosts.iter().all(|h| host_name(h)) {
        problems.push("--allow-host: use host names, not addresses");
    }
    if config.policy.ports.is_empty() {
        problems.push("--allow-port: name the ports that the firmware may reach");
    }
    if allow_private {
        problems.push("no --allow-private: a public relay never reaches private addresses");
    }
    if !config.forwards.is_empty() {
        problems.push("no --forward: a public relay takes no connections to the firmware");
    }
    // With --proxy-client-ca none, the proxy serves wss:// and a firewall keeps its connection to the relay private
    if config.tls.is_none() && !config.proxy_by_network {
        problems.push("--tls-cert and --tls-key: serve wss://, also to a proxy in front of the relay");
    }
    if !config.trusted_proxies.is_empty() && !config.proxy_client_cert && !config.proxy_by_network {
        problems.push("--proxy-client-ca: a CDN's addresses serve all its customers, so a --trusted-proxy must show a certificate");
    }
    problems
}
