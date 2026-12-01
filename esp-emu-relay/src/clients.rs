//! What each client address uses: open connections, open flows and its hourly byte budget.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::policy::Refusal;

/// The time over which `--max-mib-per-hour` counts a client's bytes.
pub const BUDGET_WINDOW: Duration = Duration::from_secs(3600);
const SWEEP: Duration = Duration::from_secs(60);

/// The address that the limits count against: an IPv6 client by its /56 prefix, the usual
/// delegation to one home or site, so that one subscriber cannot count as 256 clients.
pub fn client_key(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(_) => ip,
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(Ipv6Addr::from(u128::from(v6) & !0u128 << 72)),
        },
    }
}

/// An address range, such as `130.176.0.0/16`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cidr {
    net: IpAddr,
    len: u8,
}

impl std::str::FromStr for Cidr {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        let (addr, len) = s.split_once('/').map_or((s, None), |(a, l)| (a, Some(l)));
        let net: IpAddr = addr.parse().map_err(|_| format!("'{addr}' is not an address"))?;
        let max = if net.is_ipv4() { 32 } else { 128 };
        let len = match len {
            Some(l) => l.parse::<u8>().ok().filter(|l| *l <= max).ok_or(format!("'/{l}' is not a prefix length"))?,
            None => max,
        };
        Ok(Cidr { net, len })
    }
}

impl Cidr {
    /// True when the whole range is loopback, such as a reverse proxy on the same host.
    pub fn is_loopback(&self) -> bool {
        match self.net {
            IpAddr::V4(n) => n.is_loopback() && self.len >= 8,
            IpAddr::V6(n) => n.is_loopback() && self.len == 128,
        }
    }

    /// True when `ip` is in the range; an IPv4-mapped IPv6 address counts as its IPv4 address.
    pub fn contains(&self, ip: IpAddr) -> bool {
        let ip = match ip {
            IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
            v4 => v4,
        };
        let mask = |bits: u32| if self.len == 0 { 0 } else { !0u128 << (bits - u32::from(self.len)) };
        match (self.net, ip) {
            (IpAddr::V4(n), IpAddr::V4(a)) => (u128::from(u32::from(n)) ^ u128::from(u32::from(a))) & mask(32) == 0,
            (IpAddr::V6(n), IpAddr::V6(a)) => (u128::from(n) ^ u128::from(a)) & mask(128) == 0,
            _ => false,
        }
    }
}

/// `secs` since the Unix epoch as `YYYY-MM-DDTHH:MM:SSZ`.
pub fn format_utc(secs: u64) -> String {
    let (days, rem) = ((secs / 86_400) as i64, secs % 86_400);
    // Civil date from a day count (H. Hinnant's algorithm)
    let z = days + 719_468;
    let (era, doe) = (z.div_euclid(146_097), z.rem_euclid(146_097));
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem / 60 % 60, rem % 60)
}

/// One log line: the UTC time, the client address if known, and `msg`.
pub(crate) fn log(client: Option<IpAddr>, msg: &str) {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    match client {
        Some(ip) => println!("{} {ip} {msg}", format_utc(now)),
        None => println!("{} {msg}", format_utc(now)),
    }
}

/// The bytes that one client moved in the current window, shared by its flows.
pub(crate) struct Budget {
    epoch: Instant,
    limit: u64,
    window_ms: AtomicU64,
    used: AtomicU64,
}

impl Budget {
    fn new(epoch: Instant, limit: u64) -> Self {
        let now = epoch.elapsed().as_millis() as u64;
        Budget { epoch, limit, window_ms: AtomicU64::new(now), used: AtomicU64::new(0) }
    }

    // Start a new window when the current one is over
    fn roll(&self) {
        let now = self.epoch.elapsed().as_millis() as u64;
        let start = self.window_ms.load(Ordering::Acquire);
        if now.saturating_sub(start) >= BUDGET_WINDOW.as_millis() as u64
            && self.window_ms.compare_exchange(start, now, Ordering::AcqRel, Ordering::Acquire).is_ok()
        {
            self.used.store(0, Ordering::Release);
        }
    }

    /// Counts `n` bytes; false once the client has used up its budget.
    pub(crate) fn charge(&self, n: usize) -> bool {
        if self.limit == u64::MAX {
            return true;
        }
        self.roll();
        self.used.fetch_add(n as u64, Ordering::AcqRel).saturating_add(n as u64) <= self.limit
    }

    fn used_up(&self) -> bool {
        self.roll();
        self.used.load(Ordering::Acquire) >= self.limit
    }

    // True when the entry holds nothing that a later connection needs
    fn forgettable(&self) -> bool {
        self.limit == u64::MAX || {
            self.roll();
            self.used.load(Ordering::Acquire) == 0
        }
    }
}

struct Client {
    conns: usize,
    flows: usize,
    budget: Arc<Budget>,
}

struct State {
    map: HashMap<IpAddr, Client>,
    total: usize,
    last_sweep: Instant,
}

/// The limits that `Clients` enforces.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub max_connections: usize,
    pub max_connections_per_ip: usize,
    pub max_flows_per_ip: usize,
    /// Bytes per client in each `BUDGET_WINDOW`, up and down together.
    pub max_bytes_per_ip: Option<u64>,
}

pub(crate) struct Clients {
    state: Mutex<State>,
    epoch: Instant,
    limits: Limits,
}

impl Clients {
    pub(crate) fn new(limits: Limits) -> Arc<Self> {
        let epoch = Instant::now();
        let state = State { map: HashMap::new(), total: 0, last_sweep: epoch };
        Arc::new(Clients { state: Mutex::new(state), epoch, limits })
    }

    fn client<'a>(&self, map: &'a mut HashMap<IpAddr, Client>, key: IpAddr) -> &'a mut Client {
        let limit = self.limits.max_bytes_per_ip.unwrap_or(u64::MAX);
        map.entry(key).or_insert_with(|| Client { conns: 0, flows: 0, budget: Arc::new(Budget::new(self.epoch, limit)) })
    }

    // Counts one connection of `key`; false above the per-client cap
    fn take_connection(&self, state: &mut State, key: IpAddr) -> bool {
        let client = self.client(&mut state.map, key);
        if client.conns >= self.limits.max_connections_per_ip {
            return false;
        }
        client.conns += 1;
        true
    }

    /// A slot for one connection, or `None` above the total or the per-client cap of `ip`.
    /// With no `ip`, the connection counts against a client only after `ConnSlot::assign`.
    pub(crate) fn connection(self: &Arc<Self>, ip: Option<IpAddr>) -> Option<ConnSlot> {
        let key = ip.map(client_key);
        let mut state = self.state.lock().unwrap();
        if state.last_sweep.elapsed() >= SWEEP {
            state.last_sweep = Instant::now();
            state.map.retain(|_, c| c.conns > 0 || !c.budget.forgettable());
        }
        if state.total >= self.limits.max_connections || key.is_some_and(|k| !self.take_connection(&mut state, k)) {
            return None;
        }
        state.total += 1;
        Some(ConnSlot { clients: self.clone(), key })
    }

    /// A slot for one flow of `ip`, or why the client cannot open one.
    pub(crate) fn flow(self: &Arc<Self>, ip: IpAddr) -> Result<FlowSlot, Refusal> {
        let key = client_key(ip);
        let mut state = self.state.lock().unwrap();
        let client = self.client(&mut state.map, key);
        if client.budget.used_up() {
            return Err(Refusal::BUDGET);
        }
        if client.flows >= self.limits.max_flows_per_ip {
            return Err(Refusal::TOO_MANY);
        }
        client.flows += 1;
        Ok(FlowSlot { clients: self.clone(), key, budget: client.budget.clone() })
    }

    /// Why `ip` cannot open a flow now, if it cannot.
    pub(crate) fn refusal(&self, ip: IpAddr) -> Option<Refusal> {
        let state = self.state.lock().unwrap();
        let client = state.map.get(&client_key(ip))?;
        if client.budget.used_up() {
            Some(Refusal::BUDGET)
        } else if client.flows >= self.limits.max_flows_per_ip {
            Some(Refusal::TOO_MANY)
        } else {
            None
        }
    }
}

/// One open connection, counted until it drops.
pub(crate) struct ConnSlot {
    clients: Arc<Clients>,
    key: Option<IpAddr>,
}

impl ConnSlot {
    /// Counts the connection against `ip` from now on; false above the per-client cap.
    pub(crate) fn assign(&mut self, ip: IpAddr) -> bool {
        debug_assert!(self.key.is_none());
        let key = client_key(ip);
        let mut state = self.clients.state.lock().unwrap();
        if !self.clients.take_connection(&mut state, key) {
            return false;
        }
        self.key = Some(key);
        true
    }
}

impl Drop for ConnSlot {
    fn drop(&mut self) {
        let mut state = self.clients.state.lock().unwrap();
        state.total -= 1;
        let Some(key) = self.key else { return };
        if let Some(client) = state.map.get_mut(&key) {
            client.conns -= 1;
            if client.conns == 0 && client.flows == 0 && client.budget.forgettable() {
                state.map.remove(&key);
            }
        }
    }
}

/// One open flow, counted until it drops; its bytes count against the client's budget.
pub(crate) struct FlowSlot {
    clients: Arc<Clients>,
    key: IpAddr,
    pub(crate) budget: Arc<Budget>,
}

impl Drop for FlowSlot {
    fn drop(&mut self) {
        if let Some(client) = self.clients.state.lock().unwrap().map.get_mut(&self.key) {
            client.flows -= 1;
        }
    }
}
