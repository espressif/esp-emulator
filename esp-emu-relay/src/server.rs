//! Accepts connections: a WebSocket upgrade opens one TCP or UDP flow, or carries the port
//! forwards; `GET /dns` answers a DNS query, and any other GET reports the verdict for a flow.

use std::io::{self, ErrorKind, Read};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};


use crate::clients::{log, Budget, Cidr, Clients, ConnSlot, FlowSlot, Limits};
use crate::conn::{self, Reader, Writer};
use crate::dns;
use crate::http::{self, Request};
use crate::inbound::{self, Forward, Inbound};
use crate::policy::{Policy, Refusal, Resolver};
use crate::tls::{self, Sni};
use crate::udp;
use crate::ws::{self, Frame, FrameReader};

pub(crate) const POLL: Duration = Duration::from_millis(250);
const ACCEPT_RETRY: Duration = Duration::from_millis(100);
const CHUNK: usize = 16 * 1024;
/// With `credit=1`, the host bytes that the page has not credited yet; the relay stops reading at this.
pub const WINDOW: u64 = 256 * 1024;

#[derive(Clone)]
pub struct Config {
    pub policy: Policy,
    pub resolver: Resolver,
    /// Open flows per client; an IPv6 client counts by its /56 prefix, as for every per-client limit.
    /// The command line sets it to `max_connections_per_ip`.
    pub max_flows_per_ip: usize,
    /// Open page connections, flows included; the relay closes a new one above this.
    pub max_connections: usize,
    /// Open page connections per client.
    pub max_connections_per_ip: usize,
    /// The longest time that one flow stays open.
    pub max_flow_time: Option<Duration>,
    /// Bytes per client in each `clients::BUDGET_WINDOW`, up and down together.
    pub max_bytes_per_ip: Option<u64>,
    /// A TCP flow must open with a TLS ClientHello whose server name passes the host policy; no UDP flows.
    pub require_sni: bool,
    /// Proxies whose `X-Forwarded-For` names the client, such as a CDN in front of the relay.
    pub trusted_proxies: Vec<Cidr>,
    /// A connection from `trusted_proxies` must also show a TLS client certificate that `tls` verifies.
    pub proxy_client_cert: bool,
    /// `trusted_proxies` show no certificate: a firewall lets only the proxy reach the relay.
    pub proxy_by_network: bool,
    /// Serve only connections from `trusted_proxies`; any other closes at once.
    pub proxy_only: bool,
    /// Every request but `GET /version` must carry this as its `token` parameter.
    pub token: Option<String>,
    /// The time a page has to send its request head, and with `require_sni` its ClientHello.
    pub head_timeout: Duration,
    pub idle: Duration,
    /// A write to the page or the host that makes no progress for this long fails and ends the flow,
    /// so a peer that stops reading cannot hold a flow past its limits.
    pub write_timeout: Duration,
    pub connect_timeout: Duration,
    /// Serve `wss://` and `https://` with this setup instead of plain `ws://` and `http://`.
    pub tls: Option<crate::conn::Tls>,
    /// Ports on the relay's address whose connections go to the firmware.
    pub forwards: Vec<Forward>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            policy: Policy::default(),
            resolver: Resolver::default(),
            max_flows_per_ip: 16,
            max_connections: 256,
            max_connections_per_ip: 64,
            max_flow_time: None,
            max_bytes_per_ip: None,
            require_sni: false,
            trusted_proxies: Vec::new(),
            proxy_client_cert: false,
            proxy_by_network: false,
            proxy_only: false,
            token: None,
            head_timeout: Duration::from_secs(10),
            idle: Duration::from_secs(300),
            write_timeout: Duration::from_secs(30),
            connect_timeout: Duration::from_secs(10),
            tls: None,
            forwards: Vec::new(),
        }
    }
}

impl Config {
    fn limits(&self) -> Limits {
        Limits {
            max_connections: self.max_connections,
            max_connections_per_ip: self.max_connections_per_ip,
            max_flows_per_ip: self.max_flows_per_ip,
            max_bytes_per_ip: self.max_bytes_per_ip,
        }
    }

    fn is_proxy(&self, peer: IpAddr) -> bool {
        self.trusted_proxies.iter().any(|c| c.contains(peer))
    }

    fn token_ok(&self, req: &Request) -> bool {
        self.token.as_ref().is_none_or(|t| req.param("token").is_some_and(|sent| same_bytes(sent.as_bytes(), t.as_bytes())))
    }
}

// Takes the same time wherever the first difference is, so a reply time tells nothing about a secret
pub(crate) fn same_bytes(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |d, (x, y)| d | (x ^ y)) == 0
}

/// A token for a relay that is started without `--token` or `--allow-origin`: 128 random bits in hex.
pub fn random_token() -> String {
    hex(&random_bytes())
}

/// 128 bits from the system random source.
pub(crate) fn random_bytes() -> [u8; 16] {
    let mut bytes = [0u8; 16];
    rustls::crypto::ring::default_provider().secure_random.fill(&mut bytes).expect("the system random source");
    bytes
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A token that `--token` takes: 16 to 128 letters, digits, `-` or `_`, so that it goes in a URL as it is.
pub fn token_valid(token: &str) -> bool {
    (16..=128).contains(&token.len()) && token.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// The client that a request from `peer` comes from: the last `X-Forwarded-For` entry when `peer`
/// is a trusted proxy, because a proxy adds the address it sees after the ones the client sent.
pub fn client_of(peer: IpAddr, req: &Request, trusted: &[Cidr]) -> IpAddr {
    if !trusted.iter().any(|c| c.contains(peer)) {
        return peer;
    }
    // A client can send its own lines; the proxy's entry is the last one of all of them
    let last = req.header_values("x-forwarded-for").flat_map(|v| v.split(',')).last().map(str::trim);
    last.and_then(|a| a.parse().ok()).unwrap_or(peer)
}

fn printable(text: &str) -> String {
    text.chars().take(253).map(|c| if c.is_ascii_alphanumeric() || "_.:-".contains(c) { c } else { '?' }).collect()
}

fn target(req: &Request) -> (&str, u16) {
    (req.param("host").unwrap_or(""), req.param("port").and_then(|p| p.parse().ok()).unwrap_or(0))
}

/// Serves `listener`, one thread per connection; returns only when a forward cannot bind. Each
/// forward listens on the address of `listener`.
pub fn serve(listener: TcpListener, config: Config) -> io::Result<()> {
    let forwards = bind_forwards(listener.local_addr()?.ip(), &config.forwards)?;
    serve_bound(listener, forwards, config)
}

/// A listener for each forward on `ip`; the error names the port that cannot bind.
pub fn bind_forwards(ip: IpAddr, forwards: &[Forward]) -> io::Result<Vec<(TcpListener, Forward)>> {
    forwards
        .iter()
        .map(|f| match TcpListener::bind((ip, f.host_port)) {
            Ok(bound) => Ok((bound, *f)),
            Err(e) => Err(io::Error::new(e.kind(), format!("forward port {}: {e}", f.host_port))),
        })
        .collect()
}

/// `serve` with the forward listeners already bound; they replace `config.forwards`.
pub fn serve_bound(listener: TcpListener, forwards: Vec<(TcpListener, Forward)>, mut config: Config) -> io::Result<()> {
    config.forwards = forwards.iter().map(|(_, f)| *f).collect();
    let config = Arc::new(config);
    let clients = Clients::new(config.limits());
    let inbound = Arc::new(Inbound::default());
    for (bound, forward) in forwards {
        let inbound = inbound.clone();
        thread::spawn(move || inbound::accept_loop(bound, forward, &inbound));
    }
    loop {
        let stream = match listener.accept() {
            Ok((stream, _)) => stream,
            // Out of file descriptors lasts until a connection closes, so wait instead of a busy loop
            Err(e) => {
                log(None, &format!("accept: {e}"));
                thread::sleep(ACCEPT_RETRY);
                continue;
            }
        };
        let Ok(peer) = stream.peer_addr().map(|a| a.ip()) else { continue };
        if config.proxy_only && !config.is_proxy(peer) {
            continue;
        }
        // A proxy carries many clients, so its connections count against a client after the head
        let Some(mut slot) = clients.connection((!config.is_proxy(peer)).then_some(peer)) else { continue };
        let (config, clients, inbound) = (config.clone(), clients.clone(), inbound.clone());
        // Out of threads lasts until connections close; the connection and its slot go with the closure
        if let Err(e) = thread::Builder::new().spawn(move || handle(stream, peer, &mut slot, &config, &clients, &inbound)) {
            log(None, &format!("thread: {e}"));
            thread::sleep(ACCEPT_RETRY);
        }
    }
}

fn handle(stream: TcpStream, peer: IpAddr, slot: &mut ConnSlot, config: &Config, clients: &Arc<Clients>, inbound: &Inbound) {
    let Ok((mut reader, writer)) = conn::split(stream, config.tls.as_ref(), config.write_timeout) else { return };
    let _ = reader.set_read_timeout(POLL);
    let Ok((req, head)) = http::read_request(&mut reader, config.head_timeout) else { return };
    // All customers of a CDN share its addresses, so only the certificate shows that the proxy is ours
    if config.is_proxy(peer) && config.proxy_client_cert && !writer.has_client_cert() {
        return;
    }
    let client = client_of(peer, &req, &config.trusted_proxies);
    if config.is_proxy(peer) && !slot.assign(client) {
        return;
    }
    writer.set_client_ip(client);
    let token_ok = config.token_ok(&req);
    if !token_ok && req.path != "/version" {
        log(Some(client), &format!("refused {} ({})", printable(&req.path), Refusal::TOKEN.reason));
        let origin = req.header("origin").unwrap_or("");
        let cors = [("Access-Control-Allow-Origin", origin), ("Vary", "Origin")];
        let _ = writer.write_all(&http::response(Refusal::TOKEN.status, &cors, Refusal::TOKEN.reason));
        writer.shutdown();
        return;
    }
    if req.header("upgrade").is_some() {
        match req.path.as_str() {
            // With no forwards there is nothing to listen for, and a public relay has none
            "/listen" | "/accept" if config.forwards.is_empty() => refuse(writer, Refusal::NO_FORWARDS, req.path.trim_start_matches('/'), 0),
            "/listen" => inbound::listen(reader, writer, &req, head, config, inbound),
            "/accept" => inbound::accept(reader, writer, &req, head, config, clients, inbound),
            _ => upgrade(reader, writer, &req, head, config, clients),
        }
        return;
    }
    let limit = clients.refusal(client);
    let reply = match req.path.as_str() {
        "/dns" => dns_query(&req, config),
        "/version" => version(token_ok),
        _ => verdict(&req, config, limit),
    };
    let _ = writer.write_all(&reply);
    writer.shutdown();
}

// For any page: the version says nothing about this computer, and a page checks it before it connects.
// `token` is whether this request may use the relay, so a page with the wrong token can say so.
fn version(token: bool) -> Vec<u8> {
    let headers = [("Access-Control-Allow-Origin", "*"), ("Content-Type", "application/json")];
    let body = format!("{{\"name\":\"esp-emu-relay\",\"version\":\"{}\",\"token\":{token}}}", crate::VERSION);
    http::response(200, &headers, &body)
}

fn dns_query(req: &Request, config: &Config) -> Vec<u8> {
    let origin = req.header("origin").unwrap_or("");
    let cors = [("Access-Control-Allow-Origin", origin), ("Vary", "Origin")];
    if req.method != "GET" || !config.policy.origin_allowed(req.header("origin")) {
        return http::response(403, &cors, Refusal::ORIGIN.reason);
    }
    match req.param("dns").and_then(dns::base64url_decode).and_then(|q| dns::resolve(&q, &config.policy, &config.resolver)) {
        Some(answer) => http::binary_response(200, &[cors[0], cors[1], ("Content-Type", "application/dns-message")], &answer),
        None => http::response(400, &cors, Refusal::BAD_REQUEST.reason),
    }
}

// Why the relay refuses a flow, for the page; `limit` when the page's client limits refuse one
fn verdict(req: &Request, config: &Config, limit: Option<Refusal>) -> Vec<u8> {
    let origin = req.header("origin");
    let flow_path = req.path == "/tcp" || req.path == "/udp";
    let Some(origin) = origin.filter(|_| req.method == "GET" && flow_path) else {
        return http::response(403, &[], "");
    };
    let (host, port) = target(req);
    let result = if !config.policy.origin_allowed(Some(origin)) {
        Err(Refusal::ORIGIN)
    } else if let Some(refusal) = limit {
        Err(refusal)
    } else if config.require_sni && req.path == "/udp" {
        Err(Refusal::UDP)
    } else {
        config.policy.check(host, port, &config.resolver).map(|_| ())
    };
    let (status, reason) = match result {
        Ok(()) => (204, ""),
        Err(r) => (r.status, r.reason),
    };
    let cors = [("Access-Control-Allow-Origin", origin), ("Vary", "Origin")];
    http::response(status, &cors, reason)
}

pub(crate) fn refuse(writer: Writer, refusal: Refusal, host: &str, port: u16) {
    log(writer.client_ip(), &format!("refused {}:{port} ({})", printable(host), refusal.reason));
    let _ = writer.write_all(&http::response(refusal.status, &[], ""));
    writer.shutdown();
}

fn upgrade(reader: Reader, writer: Writer, req: &Request, head: Vec<u8>, config: &Config, clients: &Arc<Clients>) {
    let (host, port) = target(req);
    let udp = req.path == "/udp";
    let Some(key) = ws::upgrade_key(req).filter(|_| udp || req.path == "/tcp") else {
        return refuse(writer, Refusal::BAD_REQUEST, host, port);
    };
    if !config.policy.origin_allowed(req.header("origin")) {
        return refuse(writer, Refusal::ORIGIN, host, port);
    }
    if udp && config.require_sni {
        return refuse(writer, Refusal::UDP, host, port);
    }
    let slot = match writer.client_ip().ok_or(Refusal::BAD_REQUEST).and_then(|ip| clients.flow(ip)) {
        Ok(slot) => slot,
        Err(r) => return refuse(writer, r, host, port),
    };
    let addr = match config.policy.check(host, port, &config.resolver) {
        Ok(addr) => addr,
        Err(r) => return refuse(writer, r, host, port),
    };
    if udp {
        let unspecified: IpAddr = if addr.is_ipv4() { [0u8; 4].into() } else { [0u16; 8].into() };
        let Ok(sock) = UdpSocket::bind((unspecified, 0)).and_then(|s| s.connect(addr).map(|_| s)) else {
            return refuse(writer, Refusal::CONNECT, host, port);
        };
        if writer.write_all(&ws::accept_response(key)).is_ok() {
            udp::bridge(reader, writer, head, sock, config, &slot, &format!("udp {}:{port}", printable(host)));
        }
        return;
    }
    let host_end = if config.require_sni {
        Host::AfterHello(addr, config.policy.clone())
    } else {
        let Ok(tcp) = TcpStream::connect_timeout(&addr, config.connect_timeout) else {
            return refuse(writer, Refusal::CONNECT, host, port);
        };
        Host::Open(tcp)
    };
    if writer.write_all(&ws::accept_response(key)).is_err() {
        return;
    }
    let label = format!("{}:{port}", printable(host));
    bridge(reader, writer, head, host_end, config, &slot, credit(req), &label);
}

/// The host end of a TCP flow.
pub(crate) enum Host {
    Open(TcpStream),
    /// Connect to this address once the page's ClientHello names a host that the policy allows.
    AfterHello(SocketAddr, Policy),
}

pub(crate) struct WsOut {
    writer: Writer,
    pub(crate) closed: bool,
    /// The page sent its FIN (an empty message).
    page_fin: bool,
    /// The host sent its FIN, and the page got it as an empty message.
    host_fin: bool,
}

impl WsOut {
    /// False once the WebSocket is closed or its socket fails.
    pub(crate) fn send(&mut self, opcode: u8, payload: &[u8]) -> bool {
        !self.closed && self.writer.write_all(&ws::encode(opcode, payload)).is_ok()
    }

    /// Record one side's FIN; the flow closes normally when both sides sent one.
    fn fin(&mut self, page: bool) {
        if page {
            self.page_fin = true;
        } else {
            self.host_fin = self.send(ws::OP_BINARY, &[]);
        }
        if self.page_fin && self.host_fin {
            self.close(ws::CLOSE_NORMAL);
        }
    }

    pub(crate) fn close(&mut self, code: u16) {
        if !self.closed {
            self.closed = true;
            let _ = self.writer.write_all(&ws::encode_close(code));
            self.writer.shutdown();
        }
    }
}

/// True when the page asked for flow control with `credit=1`.
pub(crate) fn credit(req: &Request) -> bool {
    req.param("credit") == Some("1")
}

/// Why a flow ended, for its log line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum End {
    Normal,
    Idle,
    TimeLimit,
    /// No whole ClientHello within the head timeout.
    NoHello,
    /// The connect to the host failed after the ClientHello.
    Connect,
}

pub(crate) struct Shared {
    pub(crate) out: Mutex<WsOut>,
    /// The page credits the host bytes that it took, in text messages.
    credit: bool,
    /// The longest one write to the host may take.
    write_timeout: Duration,
    acked: AtomicU64,
    /// Wakes `wait_credit` when the page credits bytes.
    credited: Condvar,
    budget: Arc<Budget>,
    over_budget: AtomicBool,
    /// The server name of a ClientHello that the host policy refuses.
    refused_sni: Mutex<Option<String>>,
    max_time: Option<Duration>,
    pub(crate) started: Instant,
    last_active_ms: AtomicU64,
    pub(crate) up: AtomicU64,
    pub(crate) down: AtomicU64,
    pub(crate) done: AtomicBool,
}

impl Shared {
    pub(crate) fn new(writer: Writer, slot: &FlowSlot, config: &Config, credit: bool) -> Self {
        Shared {
            out: Mutex::new(WsOut { writer, closed: false, page_fin: false, host_fin: false }),
            credit,
            write_timeout: config.write_timeout,
            acked: AtomicU64::new(0),
            credited: Condvar::new(),
            budget: slot.budget.clone(),
            over_budget: AtomicBool::new(false),
            refused_sni: Mutex::new(None),
            max_time: config.max_flow_time,
            started: Instant::now(),
            last_active_ms: AtomicU64::new(0),
            up: AtomicU64::new(0),
            down: AtomicU64::new(0),
            done: AtomicBool::new(false),
        }
    }

    pub(crate) fn touch(&self) {
        self.last_active_ms.store(self.started.elapsed().as_millis() as u64, Ordering::Relaxed);
    }

    pub(crate) fn idle_for(&self) -> Duration {
        self.started.elapsed().saturating_sub(Duration::from_millis(self.last_active_ms.load(Ordering::Relaxed)))
    }

    /// True once the flow is open longer than `--max-flow-time`.
    pub(crate) fn expired(&self) -> bool {
        self.max_time.is_some_and(|t| self.started.elapsed() >= t)
    }

    /// Counts `n` bytes in one direction; false, and the flow is over, once the client's budget is used up.
    pub(crate) fn count(&self, up: bool, n: usize) -> bool {
        (if up { &self.up } else { &self.down }).fetch_add(n as u64, Ordering::Relaxed);
        self.touch();
        let ok = self.budget.charge(n);
        if !ok {
            self.over_budget.store(true, Ordering::Relaxed);
        }
        ok
    }

    /// Takes a credit message from the page; false when the flow has no flow control or the text is not a number.
    fn take_credit(&self, text: &[u8]) -> bool {
        let Some(n) = std::str::from_utf8(text).ok().and_then(|t| t.parse::<u64>().ok()).filter(|_| self.credit) else {
            return false;
        };
        self.add_credit(n);
        true
    }

    fn add_credit(&self, n: u64) {
        // Under the lock that `wait_credit` checks with, so its wait cannot miss the wake
        let out = self.out.lock().unwrap();
        self.acked.fetch_add(n, Ordering::Relaxed);
        drop(out);
        self.credited.notify_all();
        self.touch();
    }

    /// Logs the end of the flow for `client`.
    pub(crate) fn log_end(&self, client: Option<IpAddr>, label: &str, end: End) {
        let refused = self.refused_sni.lock().unwrap().as_ref().map(|n| format!(", SNI {n} not allowed"));
        let note = refused.unwrap_or_else(|| {
            match end {
                _ if self.over_budget.load(Ordering::Relaxed) => ", byte budget",
                End::Normal => "",
                End::Idle => ", idle",
                End::TimeLimit => ", time limit",
                End::NoHello => ", no ClientHello in time",
                End::Connect => ", connect failed",
            }
            .to_string()
        });
        log(
            client,
            &format!(
                "{label} up {} B, down {} B, {:.1} s{note}",
                self.up.load(Ordering::Relaxed),
                self.down.load(Ordering::Relaxed),
                self.started.elapsed().as_secs_f64()
            ),
        );
    }
}

pub(crate) fn timed_out(e: &io::Error) -> bool {
    matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn bridge(
    mut ws: Reader,
    writer: Writer,
    head: Vec<u8>,
    host: Host,
    config: &Config,
    slot: &FlowSlot,
    credit: bool,
    label: &str,
) {
    let client = writer.client_ip();
    let _ = ws.set_nodelay();
    let _ = ws.set_read_timeout(POLL);
    let shared = Arc::new(Shared::new(writer, slot, config, credit));
    let mut frames = FrameReader::default();
    frames.push(&head);
    let tcp = match host {
        Host::Open(tcp) => tcp,
        Host::AfterHello(addr, policy) => match connect_after_hello(&mut ws, &mut frames, &shared, &policy, addr, config) {
            Ok(tcp) => tcp,
            Err(end) => return shared.log_end(client, label, end),
        },
    };
    let Ok(tcp_in) = tcp.try_clone() else { return };
    let _ = tcp.set_nodelay(true);
    let _ = tcp.set_read_timeout(Some(POLL));
    // A host that stops reading would otherwise hold the flow past its limits
    let _ = tcp.set_write_timeout(Some(conn::WRITE_POLL));
    let upstream = {
        let shared = shared.clone();
        thread::Builder::new().spawn(move || ws_to_tcp(ws, frames, tcp, &shared))
    };
    let Ok(upstream) = upstream else {
        shared.out.lock().unwrap().close(ws::CLOSE_ERROR);
        return shared.log_end(client, label, End::Normal);
    };
    let end = tcp_to_ws(tcp_in, &shared, config.idle);
    shared.done.store(true, Ordering::Relaxed);
    let _ = upstream.join();
    shared.log_end(client, label, end);
}

// Reads the page's ClientHello within the head timeout, then connects to `addr` and sends it there
fn connect_after_hello(
    ws: &mut Reader,
    frames: &mut FrameReader,
    shared: &Shared,
    policy: &Policy,
    addr: SocketAddr,
    config: &Config,
) -> Result<TcpStream, End> {
    let hello = read_hello(ws, frames, shared, policy, config.head_timeout)?;
    let tcp = TcpStream::connect_timeout(&addr, config.connect_timeout)
        .and_then(|mut tcp| {
            tcp.set_write_timeout(Some(conn::WRITE_POLL))?;
            conn::write_all_within(&mut tcp, &hello, config.write_timeout).map(|_| tcp)
        });
    tcp.map_err(|_| {
        shared.out.lock().unwrap().close(ws::CLOSE_ERROR);
        End::Connect
    })
}

// The page's ClientHello once it is whole and `policy` allows its server name; the flow is closed on `Err`
fn read_hello(ws: &mut Reader, frames: &mut FrameReader, shared: &Shared, policy: &Policy, timeout: Duration) -> Result<Vec<u8>, End> {
    let mut held = Vec::new();
    let mut buf = vec![0u8; CHUNK];
    loop {
        let close = |code| {
            shared.out.lock().unwrap().close(code);
            Err(End::Normal)
        };
        match frames.next() {
            Ok(Some(Frame::Data(data))) if data.is_empty() => return close(ws::CLOSE_NORMAL),
            Ok(Some(Frame::Data(data))) => {
                if !shared.count(true, data.len()) {
                    return close(ws::CLOSE_POLICY);
                }
                held.extend_from_slice(&data);
                let refused = match tls::client_hello_sni(&held) {
                    Sni::Incomplete => continue,
                    Sni::Name(name) if policy.host(&name).is_ok() => return Ok(held),
                    Sni::Name(name) => printable(&name),
                    Sni::NoName => "(none)".into(),
                    Sni::NotTls => "(not TLS)".into(),
                };
                *shared.refused_sni.lock().unwrap() = Some(refused);
                return close(ws::CLOSE_POLICY);
            }
            Ok(Some(Frame::Ping(payload))) => {
                shared.out.lock().unwrap().send(ws::OP_PONG, &payload);
            }
            Ok(Some(Frame::Pong)) => {}
            Ok(Some(Frame::Text(text))) if shared.take_credit(&text) => {}
            Ok(Some(Frame::Text(_))) => return close(ws::CLOSE_UNSUPPORTED),
            Ok(Some(Frame::Close(code))) | Err(code) => {
                return close(if code == ws::CLOSE_NO_STATUS { ws::CLOSE_NORMAL } else { code });
            }
            Ok(None) => {
                if shared.started.elapsed() >= timeout {
                    shared.out.lock().unwrap().close(ws::CLOSE_POLICY);
                    return Err(End::NoHello);
                }
                match ws.read(&mut buf) {
                    Ok(n) if n > 0 => frames.push(&buf[..n]),
                    Err(e) if timed_out(&e) => {}
                    _ => {
                        shared.out.lock().unwrap().closed = true;
                        return Err(End::Normal);
                    }
                }
            }
        }
    }
}

fn ws_to_tcp(mut ws: Reader, mut reader: FrameReader, mut tcp: TcpStream, shared: &Shared) {
    let mut buf = vec![0u8; CHUNK];
    loop {
        loop {
            match reader.next() {
                Ok(Some(Frame::Data(data))) if data.is_empty() => {
                    let _ = tcp.shutdown(Shutdown::Write);
                    shared.out.lock().unwrap().fin(true);
                }
                Ok(Some(Frame::Data(data))) => {
                    if !shared.count(true, data.len()) {
                        shared.out.lock().unwrap().close(ws::CLOSE_POLICY);
                        let _ = tcp.shutdown(Shutdown::Both);
                        return;
                    }
                    if conn::write_all_within(&mut tcp, &data, shared.write_timeout).is_err() {
                        let _ = tcp.shutdown(Shutdown::Both);
                        return;
                    }
                }
                Ok(Some(Frame::Ping(payload))) => {
                    shared.out.lock().unwrap().send(ws::OP_PONG, &payload);
                }
                Ok(Some(Frame::Pong)) => {}
                Ok(Some(Frame::Text(text))) => {
                    if !shared.take_credit(&text) {
                        shared.out.lock().unwrap().close(ws::CLOSE_UNSUPPORTED);
                        let _ = tcp.shutdown(Shutdown::Both);
                        return;
                    }
                }
                Ok(Some(Frame::Close(ws::CLOSE_NORMAL))) => {
                    shared.out.lock().unwrap().close(ws::CLOSE_NORMAL);
                    let _ = tcp.shutdown(Shutdown::Write);
                    return;
                }
                Ok(Some(Frame::Close(code))) | Err(code) => {
                    // Any other close aborts the flow
                    let reply = if code == ws::CLOSE_NO_STATUS { ws::CLOSE_NORMAL } else { code };
                    shared.out.lock().unwrap().close(reply);
                    let _ = tcp.shutdown(Shutdown::Both);
                    return;
                }
                Ok(None) => break,
            }
        }
        if shared.done.load(Ordering::Relaxed) {
            return;
        }
        match ws.read(&mut buf) {
            Ok(n) if n > 0 => reader.push(&buf[..n]),
            Err(e) if timed_out(&e) => {}
            _ => {
                // The page vanished without a close frame: reset the host side
                shared.out.lock().unwrap().closed = true;
                let _ = tcp.shutdown(Shutdown::Both);
                return;
            }
        }
    }
}

fn tcp_to_ws(mut tcp: TcpStream, shared: &Shared, idle: Duration) -> End {
    let mut buf = vec![0u8; CHUNK];
    loop {
        if let Some(end) = wait_credit(shared, idle) {
            let _ = tcp.shutdown(Shutdown::Both);
            return end;
        }
        if shared.expired() {
            shared.out.lock().unwrap().close(ws::CLOSE_POLICY);
            let _ = tcp.shutdown(Shutdown::Both);
            return End::TimeLimit;
        }
        match tcp.read(&mut buf) {
            Ok(0) => {
                shared.out.lock().unwrap().fin(false);
                return wait_close(shared, idle);
            }
            Ok(n) => {
                if !shared.count(false, n) {
                    shared.out.lock().unwrap().close(ws::CLOSE_POLICY);
                    let _ = tcp.shutdown(Shutdown::Both);
                    return End::Normal;
                }
                if !shared.out.lock().unwrap().send(ws::OP_BINARY, &buf[..n]) {
                    let _ = tcp.shutdown(Shutdown::Both);
                    return End::Normal;
                }
            }
            Err(e) if timed_out(&e) => {
                let closed = shared.out.lock().unwrap().closed;
                let was_idle = shared.idle_for() > idle;
                if closed || was_idle {
                    shared.out.lock().unwrap().close(ws::CLOSE_ERROR);
                    let _ = tcp.shutdown(Shutdown::Both);
                    return if was_idle { End::Idle } else { End::Normal };
                }
            }
            Err(_) => {
                shared.out.lock().unwrap().close(ws::CLOSE_ERROR);
                return End::Normal;
            }
        }
    }
}

// Wait until the page's credit leaves room in the window; `Some(end)` when the flow ends instead
fn wait_credit(shared: &Shared, idle: Duration) -> Option<End> {
    let mut out = shared.out.lock().unwrap();
    while shared.credit && shared.down.load(Ordering::Relaxed) >= shared.acked.load(Ordering::Relaxed).saturating_add(WINDOW) {
        if out.closed {
            return Some(End::Normal);
        }
        if shared.expired() {
            out.close(ws::CLOSE_POLICY);
            return Some(End::TimeLimit);
        }
        if shared.idle_for() > idle {
            out.close(ws::CLOSE_ERROR);
            return Some(End::Idle);
        }
        out = shared.credited.wait_timeout(out, POLL).unwrap().0;
    }
    None
}

// After the host's FIN: wait for the page's FIN or close
fn wait_close(shared: &Shared, idle: Duration) -> End {
    loop {
        let mut out = shared.out.lock().unwrap();
        if out.closed {
            return End::Normal;
        }
        if shared.expired() {
            out.close(ws::CLOSE_POLICY);
            return End::TimeLimit;
        }
        if shared.idle_for() > idle {
            out.close(ws::CLOSE_ERROR);
            return End::Idle;
        }
        drop(out);
        thread::sleep(POLL);
    }
}
