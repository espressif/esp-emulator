//! Port forwards to the firmware. A page holds one `/listen` WebSocket, which gets a message
//! for each connection to a forward port; the page claims the connection with `/accept?id=N&session=K`.

use std::collections::HashMap;
use std::io::Read;
use std::net::{TcpListener, TcpStream};
use std::str::FromStr;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::clients::{log, Clients};
use crate::conn::{Reader, Writer};
use crate::http::Request;
use crate::policy::Refusal;
use crate::server::{bridge, credit, hex, random_bytes, refuse, same_bytes, timed_out, Config, Host, POLL};
use crate::ws::{self, Frame, FrameReader};

/// `[1][host port: u16 BE][firmware port: u16 BE]`, one per forward when `/listen` opens.
pub const MSG_FORWARD: u8 = 1;
/// `[2][id: u32 BE][firmware port: u16 BE]`, one per connection to a forward port.
pub const MSG_CONNECTION: u8 = 2;
/// `[3][session key: 16 bytes]`, the first message when `/listen` opens. `/accept` sends the key in
/// hex as `session`, so only the page that got a connection can claim it.
pub const MSG_SESSION: u8 = 3;
/// The close code for a `/listen` WebSocket that a newer one replaced.
pub const CLOSE_REPLACED: u16 = 4000;
/// A connection that no page claims in this time is closed.
pub const CLAIM_TIMEOUT: Duration = Duration::from_secs(10);

/// Connections to `host_port` on the relay's address go to `guest_port` on the firmware.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Forward {
    pub host_port: u16,
    pub guest_port: u16,
}

impl FromStr for Forward {
    type Err = String;

    /// `HPORT:FPORT`, such as `8080:80`.
    fn from_str(s: &str) -> Result<Self, String> {
        let port = |p: &str| p.trim().parse::<u16>().ok().filter(|&p| p != 0);
        match s.split_once(':').map(|(h, g)| (port(h), port(g))) {
            Some((Some(host_port), Some(guest_port))) => Ok(Forward { host_port, guest_port }),
            _ => Err(format!("'{s}' is not HPORT:FPORT")),
        }
    }
}

struct Pending {
    stream: TcpStream,
    forward: Forward,
    since: Instant,
    /// The `/listen` session that the connection was offered to.
    page: u64,
}

/// The `/listen` WebSocket that takes the connections.
struct Page {
    id: u64,
    key: [u8; 16],
    writer: Writer,
}

/// The page that takes the connections, and the connections that it did not claim yet.
#[derive(Default)]
pub(crate) struct Inbound {
    page: Mutex<Option<Page>>,
    pending: Mutex<HashMap<u32, Pending>>,
    next_id: AtomicU32,
    next_page: AtomicU64,
}

impl Inbound {
    // Connection `id`, if `session` is the key of the page that it was offered to and that page still listens
    fn claim(&self, id: u32, session: &str) -> Option<Pending> {
        let page = self.page.lock().unwrap();
        let page = page.as_ref().filter(|p| same_bytes(hex(&p.key).as_bytes(), session.as_bytes()))?;
        let mut pending = self.pending.lock().unwrap();
        pending.get(&id).filter(|c| c.page == page.id)?;
        pending.remove(&id)
    }

    // True while `id` is the page that takes the connections
    fn listening(&self, id: u64) -> bool {
        self.page.lock().unwrap().as_ref().is_some_and(|p| p.id == id)
    }

    fn expire(&self) {
        self.pending.lock().unwrap().retain(|_, p| p.since.elapsed() < CLAIM_TIMEOUT);
    }

    // Tell the page about `stream`; with no page, dropping `stream` closes it
    fn offer(&self, stream: TcpStream, forward: Forward) {
        self.expire();
        let page = self.page.lock().unwrap();
        let Some(Page { id: page_id, writer, .. }) = page.as_ref() else {
            let client = stream.peer_addr().ok().map(|a| a.ip());
            log(client, &format!("inbound :{} closed: no page listens", forward.host_port));
            return;
        };
        let id = self.next_id.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        let mut msg = vec![MSG_CONNECTION];
        msg.extend_from_slice(&id.to_be_bytes());
        msg.extend_from_slice(&forward.guest_port.to_be_bytes());
        self.pending.lock().unwrap().insert(id, Pending { stream, forward, since: Instant::now(), page: *page_id });
        if writer.write_all(&ws::encode(ws::OP_BINARY, &msg)).is_err() {
            self.pending.lock().unwrap().remove(&id);
        }
    }
}

pub(crate) fn accept_loop(listener: TcpListener, forward: Forward, inbound: &Inbound) {
    for stream in listener.incoming().flatten() {
        inbound.offer(stream, forward);
    }
}

/// The page's `/listen` WebSocket: it replaces an earlier one, and stays until the page closes it.
pub(crate) fn listen(mut reader: Reader, writer: Writer, req: &Request, head: Vec<u8>, config: &Config, inbound: &Inbound) {
    let Some(key) = ws::upgrade_key(req) else { return refuse(writer, Refusal::BAD_REQUEST, "listen", 0) };
    if !config.policy.origin_allowed(req.header("origin")) {
        return refuse(writer, Refusal::ORIGIN, "listen", 0);
    }
    if writer.write_all(&ws::accept_response(key)).is_err() {
        return;
    }
    let session = random_bytes();
    let mut msg = vec![MSG_SESSION];
    msg.extend_from_slice(&session);
    if writer.write_all(&ws::encode(ws::OP_BINARY, &msg)).is_err() {
        return;
    }
    for f in &config.forwards {
        let mut msg = vec![MSG_FORWARD];
        msg.extend_from_slice(&f.host_port.to_be_bytes());
        msg.extend_from_slice(&f.guest_port.to_be_bytes());
        if writer.write_all(&ws::encode(ws::OP_BINARY, &msg)).is_err() {
            return;
        }
    }
    let id = inbound.next_page.fetch_add(1, Ordering::Relaxed);
    if let Some(old) = inbound.page.lock().unwrap().replace(Page { id, key: session, writer: writer.clone() }) {
        let _ = old.writer.write_all(&ws::encode_close(CLOSE_REPLACED));
        old.writer.shutdown();
    }
    log(writer.client_ip(), "A page takes the inbound connections");
    let _ = reader.set_read_timeout(POLL);
    let mut frames = FrameReader::default();
    frames.push(&head);
    let mut buf = [0u8; 1024];
    'page: loop {
        loop {
            match frames.next() {
                Ok(Some(Frame::Ping(payload))) => {
                    let _ = writer.write_all(&ws::encode(ws::OP_PONG, &payload));
                }
                Ok(Some(Frame::Data(_) | Frame::Text(_) | Frame::Pong)) => {}
                Ok(Some(Frame::Close(code))) | Err(code) => {
                    let reply = if code == ws::CLOSE_NO_STATUS { ws::CLOSE_NORMAL } else { code };
                    let _ = writer.write_all(&ws::encode_close(reply));
                    writer.shutdown();
                    break 'page;
                }
                Ok(None) => break,
            }
        }
        match reader.read(&mut buf) {
            Ok(n) if n > 0 => frames.push(&buf[..n]),
            Err(e) if timed_out(&e) => {
                inbound.expire();
                // A newer /listen replaced this one: its close frame went out, so stop holding the connection
                if !inbound.listening(id) {
                    break;
                }
            }
            _ => break,
        }
    }
    let mut page = inbound.page.lock().unwrap();
    if page.as_ref().is_some_and(|p| p.id == id) {
        *page = None;
    }
}

/// The page's `/accept?id=N` WebSocket: carries connection N as a TCP flow, as `/tcp` does.
pub(crate) fn accept(
    reader: Reader,
    writer: Writer,
    req: &Request,
    head: Vec<u8>,
    config: &Config,
    clients: &Arc<Clients>,
    inbound: &Inbound,
) {
    let Some(key) = ws::upgrade_key(req) else { return refuse(writer, Refusal::BAD_REQUEST, "accept", 0) };
    if !config.policy.origin_allowed(req.header("origin")) {
        return refuse(writer, Refusal::ORIGIN, "accept", 0);
    }
    let id = req.param("id").and_then(|id| id.parse::<u32>().ok());
    let Some(pending) = id.and_then(|id| inbound.claim(id, req.param("session").unwrap_or(""))) else {
        return refuse(writer, Refusal::GONE, "accept", 0);
    };
    let host_port = pending.forward.host_port;
    let slot = match writer.client_ip().ok_or(Refusal::BAD_REQUEST).and_then(|ip| clients.flow(ip)) {
        Ok(slot) => slot,
        Err(r) => return refuse(writer, r, "inbound", host_port),
    };
    if writer.write_all(&ws::accept_response(key)).is_err() {
        return;
    }
    let label = format!("inbound :{host_port} -> firmware :{}", pending.forward.guest_port);
    let _ = pending.stream.set_nodelay(true);
    bridge(reader, writer, head, Host::Open(pending.stream), config, &slot, credit(req), &label);
}
