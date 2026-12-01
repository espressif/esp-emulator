//! Which origins, hosts, ports and addresses the relay accepts.

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// A refused request: the HTTP status and the reason that the page reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Refusal {
    pub status: u16,
    pub reason: &'static str,
}

impl Refusal {
    pub const BAD_REQUEST: Refusal = Refusal { status: 400, reason: "bad request" };
    pub const BAD_HOST: Refusal = Refusal { status: 400, reason: "bad host" };
    pub const BAD_PORT: Refusal = Refusal { status: 400, reason: "bad port" };
    pub const ORIGIN: Refusal = Refusal { status: 403, reason: "origin not allowed" };
    pub const HOST: Refusal = Refusal { status: 403, reason: "host not allowed" };
    pub const PORT: Refusal = Refusal { status: 403, reason: "port not allowed" };
    pub const UDP: Refusal = Refusal { status: 403, reason: "udp not allowed" };
    pub const TOKEN: Refusal = Refusal { status: 401, reason: "token required" };
    /// The host does not resolve, or resolves only to addresses that the relay does not connect to;
    /// one answer for both, so that a page cannot learn which private names exist.
    pub const NOT_PUBLIC: Refusal = Refusal { status: 403, reason: "no public address" };
    pub const TOO_MANY: Refusal = Refusal { status: 429, reason: "too many flows" };
    pub const BUDGET: Refusal = Refusal { status: 429, reason: "byte budget used" };
    pub const LOOKUP: Refusal = Refusal { status: 502, reason: "lookup failed" };
    pub const CONNECT: Refusal = Refusal { status: 502, reason: "connect failed" };
    pub const GONE: Refusal = Refusal { status: 404, reason: "no such connection" };
    pub const NO_FORWARDS: Refusal = Refusal { status: 404, reason: "no port forwards" };
}

/// True when `text` matches `pattern`, where `*` stands for exactly one DNS label. Case-insensitive.
pub fn pattern_matches(pattern: &str, text: &str) -> bool {
    fn label_char(c: u8) -> bool {
        c.is_ascii_alphanumeric() || c == b'-'
    }
    fn go(p: &[u8], t: &[u8]) -> bool {
        match p.split_first() {
            None => t.is_empty(),
            Some((b'*', rest)) => {
                let n = t.iter().take_while(|&&c| label_char(c)).count();
                (1..=n).any(|k| go(rest, &t[k..]))
            }
            Some((c, rest)) => t.first() == Some(c) && go(rest, &t[1..]),
        }
    }
    go(pattern.to_ascii_lowercase().as_bytes(), text.to_ascii_lowercase().as_bytes())
}

const V4_BLOCKED: [(Ipv4Addr, u8); 15] = [
    (Ipv4Addr::new(0, 0, 0, 0), 8),
    (Ipv4Addr::new(10, 0, 0, 0), 8),
    (Ipv4Addr::new(100, 64, 0, 0), 10),
    (Ipv4Addr::new(127, 0, 0, 0), 8),
    (Ipv4Addr::new(169, 254, 0, 0), 16),
    (Ipv4Addr::new(172, 16, 0, 0), 12),
    (Ipv4Addr::new(192, 0, 0, 0), 24),
    (Ipv4Addr::new(192, 0, 2, 0), 24),
    (Ipv4Addr::new(192, 168, 0, 0), 16),
    (Ipv4Addr::new(198, 18, 0, 0), 15),
    (Ipv4Addr::new(198, 51, 100, 0), 24),
    (Ipv4Addr::new(203, 0, 113, 0), 24),
    (Ipv4Addr::new(224, 0, 0, 0), 4),
    (Ipv4Addr::new(240, 0, 0, 0), 4),
    (Ipv4Addr::new(168, 63, 129, 16), 32),
];

const V6_BLOCKED: [(Ipv6Addr, u8); 10] = [
    (Ipv6Addr::new(0, 0, 0, 0, 0, 0, 0, 0), 96),
    (Ipv6Addr::new(0, 0, 0, 0, 0, 0xffff, 0, 0), 96),
    (Ipv6Addr::new(0x64, 0xff9b, 0, 0, 0, 0, 0, 0), 96),
    (Ipv6Addr::new(0x64, 0xff9b, 1, 0, 0, 0, 0, 0), 48),
    (Ipv6Addr::new(0x100, 0, 0, 0, 0, 0, 0, 0), 64),
    (Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 0), 32),
    (Ipv6Addr::new(0x2002, 0, 0, 0, 0, 0, 0, 0), 16),
    (Ipv6Addr::new(0xfc00, 0, 0, 0, 0, 0, 0, 0), 7),
    (Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 0), 10),
    (Ipv6Addr::new(0xff00, 0, 0, 0, 0, 0, 0, 0), 8),
];

fn in_net(addr: u128, net: u128, prefix: u8, bits: u8) -> bool {
    let shift = bits - prefix;
    shift >= bits || (addr >> shift) == (net >> shift)
}

/// True for a public unicast address; false for loopback, private, link-local, CGNAT, metadata and the like.
pub fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => !V4_BLOCKED
            .iter()
            .any(|&(net, p)| in_net(u32::from(a) as u128, u32::from(net) as u128, p, 32)),
        IpAddr::V6(a) => !V6_BLOCKED.iter().any(|&(net, p)| in_net(u128::from(a), u128::from(net), p, 128)),
    }
}

/// A network on one of this computer's interfaces, as an address and a prefix length.
pub type LocalNet = (IpAddr, u8);

/// How long the relay keeps the interface list; a laptop changes networks.
const LOCAL_NETS_TTL: Duration = Duration::from_secs(30);
static LOCAL_NETS: Mutex<Option<(Instant, Vec<LocalNet>)>> = Mutex::new(None);

/// The network of an interface address: a broken mask wider than /8 or /32 is narrowed, so that it
/// cannot refuse most of the internet.
pub fn local_net(ip: IpAddr, prefix: u8) -> LocalNet {
    match ip {
        IpAddr::V4(_) => (ip, prefix.clamp(8, 32)),
        IpAddr::V6(_) => (ip, prefix.clamp(32, 128)),
    }
}

/// `ip` is on `net`.
pub fn on_net(ip: IpAddr, (net, prefix): LocalNet) -> bool {
    match (ip, net) {
        (IpAddr::V4(a), IpAddr::V4(n)) => in_net(u32::from(a) as u128, u32::from(n) as u128, prefix, 32),
        (IpAddr::V6(a), IpAddr::V6(n)) => in_net(u128::from(a), u128::from(n), prefix, 128),
        _ => false,
    }
}

// The public networks on this computer's interfaces, read again after LOCAL_NETS_TTL
fn local_nets() -> Vec<LocalNet> {
    let mut cache = LOCAL_NETS.lock().unwrap();
    if let Some((_, nets)) = cache.as_ref().filter(|(read_at, _)| read_at.elapsed() < LOCAL_NETS_TTL) {
        return nets.clone();
    }
    let nets: Vec<LocalNet> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter(|i| is_public(i.ip()))
        .map(|i| match i.addr {
            if_addrs::IfAddr::V4(a) => local_net(IpAddr::V4(a.ip), a.prefixlen),
            if_addrs::IfAddr::V6(a) => local_net(IpAddr::V6(a.ip), a.prefixlen),
        })
        .collect();
    *cache = Some((Instant::now(), nets.clone()));
    nets
}

/// `is_public`, and not on a network of this computer's interfaces: a global IPv6 address of this
/// computer or of a device on its LAN is public, but a page must not reach it without `--allow-private`.
pub fn is_public_here(ip: IpAddr) -> bool {
    is_public(ip) && !local_nets().into_iter().any(|net| on_net(ip, net))
}

/// Accepts every address, for `--allow-private`.
pub fn any_address(_: IpAddr) -> bool {
    true
}

/// The system resolver, IPv4 addresses first.
pub fn system_lookup(host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
    let mut addrs: Vec<SocketAddr> = (host, port).to_socket_addrs()?.collect();
    addrs.sort_by_key(|a| a.is_ipv6());
    Ok(addrs)
}

/// How the relay resolves a host and which addresses it connects to.
#[derive(Clone, Copy)]
pub struct Resolver {
    pub lookup: fn(&str, u16) -> io::Result<Vec<SocketAddr>>,
    pub address_ok: fn(IpAddr) -> bool,
}

impl Default for Resolver {
    fn default() -> Self {
        Resolver { lookup: system_lookup, address_ok: is_public_here }
    }
}

impl Resolver {
    /// The relay connects to private addresses (`--allow-private`), so a failed lookup hides nothing.
    pub fn private_ok(&self) -> bool {
        (self.address_ok)(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)))
    }
}

/// The optional allowlists. An empty list allows everything of its kind.
#[derive(Debug, Clone, Default)]
pub struct Policy {
    pub origins: Vec<String>,
    pub hosts: Vec<String>,
    pub ports: Vec<u16>,
}

impl Policy {
    pub fn origin_allowed(&self, origin: Option<&str>) -> bool {
        self.origins.is_empty() || origin.is_some_and(|o| self.origins.iter().any(|p| pattern_matches(p, o)))
    }

    /// `host` in lowercase without its trailing dot, if it is valid and the host allowlist accepts it.
    pub fn host(&self, host: &str) -> Result<String, Refusal> {
        let name = host.strip_suffix('.').unwrap_or(host).to_ascii_lowercase();
        let literal = name.parse::<IpAddr>().is_ok();
        let valid = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_');
        if name.is_empty() || name.len() > 253 || !(literal || name.chars().all(valid)) {
            return Err(Refusal::BAD_HOST);
        }
        if !self.hosts.is_empty() && (literal || !self.hosts.iter().any(|p| pattern_matches(p, &name))) {
            return Err(Refusal::HOST);
        }
        Ok(name)
    }

    /// The address to connect to for `host:port`, or why the relay refuses it.
    pub fn check(&self, host: &str, port: u16, resolver: &Resolver) -> Result<SocketAddr, Refusal> {
        if port == 0 {
            return Err(Refusal::BAD_PORT);
        }
        let name = self.host(host)?;
        if !self.ports.is_empty() && !self.ports.contains(&port) {
            return Err(Refusal::PORT);
        }
        let failed = if resolver.private_ok() { Refusal::LOOKUP } else { Refusal::NOT_PUBLIC };
        let addrs = (resolver.lookup)(&name, port).map_err(|_| failed)?;
        if addrs.is_empty() {
            return Err(failed);
        }
        addrs.into_iter().find(|a| (resolver.address_ok)(a.ip())).ok_or(Refusal::NOT_PUBLIC)
    }
}
