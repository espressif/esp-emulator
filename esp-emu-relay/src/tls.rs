//! The server name (SNI) in the TLS ClientHello that opens a flow.

/// The most ClientHello bytes the relay holds before it gives up on a flow.
pub const MAX_HELLO: usize = 32 * 1024;

const RECORD_HANDSHAKE: u8 = 0x16;
const CLIENT_HELLO: u8 = 0x01;
const EXT_SERVER_NAME: u16 = 0;
const HOST_NAME: u8 = 0;

/// What the first bytes of a flow say about its server name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sni {
    /// More bytes are needed.
    Incomplete,
    /// A ClientHello with this server name.
    Name(String),
    /// A ClientHello with no server name.
    NoName,
    /// Not a TLS ClientHello, or over `MAX_HELLO`.
    NotTls,
}

/// The server name in `buf`, the first bytes that the client sent.
pub fn client_hello_sni(buf: &[u8]) -> Sni {
    // The handshake message, joined from as many records as it takes
    let mut msg = Vec::new();
    let mut at = 0;
    loop {
        if msg.len() >= 4 {
            let len = 4 + (usize::from(msg[1]) << 16 | usize::from(msg[2]) << 8 | usize::from(msg[3]));
            if msg[0] != CLIENT_HELLO || len > MAX_HELLO {
                return Sni::NotTls;
            }
            if msg.len() >= len {
                return parse_hello(&msg[4..len]).unwrap_or(Sni::NotTls);
            }
        }
        let Some(head) = buf.get(at..at + 5) else {
            let not_handshake = buf.get(at).is_some_and(|b| *b != RECORD_HANDSHAKE);
            return if not_handshake || buf.len() > MAX_HELLO { Sni::NotTls } else { Sni::Incomplete };
        };
        if head[0] != RECORD_HANDSHAKE || head[1] != 3 {
            return Sni::NotTls;
        }
        let len = usize::from(u16::from_be_bytes([head[3], head[4]]));
        let Some(fragment) = buf.get(at + 5..at + 5 + len) else {
            return if len > 1 << 14 { Sni::NotTls } else { Sni::Incomplete };
        };
        msg.extend_from_slice(fragment);
        at += 5 + len;
    }
}

fn parse_hello(body: &[u8]) -> Option<Sni> {
    let mut r = Bytes(body);
    r.take(2 + 32)?;
    let session = r.u8()?;
    r.take(session.into())?;
    let suites = r.u16()?;
    r.take(suites.into())?;
    let compression = r.u8()?;
    r.take(compression.into())?;
    if r.0.is_empty() {
        return Some(Sni::NoName);
    }
    let ext_len = r.u16()?;
    let mut exts = Bytes(r.take(ext_len.into())?);
    while !exts.0.is_empty() {
        let (kind, len) = (exts.u16()?, exts.u16()?);
        let mut data = Bytes(exts.take(len.into())?);
        if kind != EXT_SERVER_NAME {
            continue;
        }
        let list_len = data.u16()?;
        let mut list = Bytes(data.take(list_len.into())?);
        while !list.0.is_empty() {
            let (name_type, len) = (list.u8()?, list.u16()?);
            let name = list.take(len.into())?;
            if name_type == HOST_NAME {
                return std::str::from_utf8(name).ok().map(|n| Sni::Name(n.to_string()));
            }
        }
    }
    Some(Sni::NoName)
}

struct Bytes<'a>(&'a [u8]);

impl<'a> Bytes<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = (self.0.get(..n)?, self.0.get(n..)?);
        self.0 = rest;
        Some(head)
    }

    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }

    fn u16(&mut self) -> Option<u16> {
        self.take(2).map(|b| u16::from_be_bytes([b[0], b[1]]))
    }
}
