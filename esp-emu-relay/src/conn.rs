//! The page's connection, plain TCP or TLS: one reader thread, writers from any thread.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, BufReader, ErrorKind, Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use rustls::server::WebPkiClientVerifier;
use rustls::{RootCertStore, ServerConfig, ServerConnection};
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, PrivateKeyDer};

fn open(path: &Path) -> Result<BufReader<File>, String> {
    File::open(path).map(BufReader::new).map_err(|e| format!("{}: {e}", path.display()))
}

fn pem_certs(path: &Path) -> Result<Vec<CertificateDer<'static>>, String> {
    let certs = CertificateDer::pem_reader_iter(open(path)?)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if certs.is_empty() {
        return Err(format!("{}: no certificate", path.display()));
    }
    Ok(certs)
}

/// The TLS server setup from a PEM certificate chain and its PEM private key. With `client_ca`,
/// a client certificate is optional, but one that is shown must chain to a CA in that PEM file.
pub fn tls_config(cert: &Path, key: &Path, client_ca: Option<&Path>) -> Result<Arc<ServerConfig>, String> {
    let certs = pem_certs(cert)?;
    let key = PrivateKeyDer::from_pem_reader(open(key)?).map_err(|e| format!("{}: {e}", key.display()))?;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = ServerConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?;
    let builder = match client_ca {
        None => builder.with_no_client_auth(),
        Some(path) => {
            let mut roots = RootCertStore::empty();
            for ca in pem_certs(path)? {
                roots.add(ca).map_err(|e| format!("{}: {e}", path.display()))?;
            }
            let verifier = WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider)
                .allow_unauthenticated()
                .build()
                .map_err(|e| format!("{}: {e}", path.display()))?;
            builder.with_client_cert_verifier(verifier)
        }
    };
    let mut config = builder.with_single_cert(certs, key).map_err(|e| format!("{}: {e}", cert.display()))?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}

/// How long one blocked socket write waits before the writer checks its overall deadline. A peer
/// that takes in a few bytes now and then restarts the kernel's timeout on each send, so the
/// deadline for a whole write is kept here instead.
pub const WRITE_POLL: Duration = Duration::from_secs(1);

fn retry(e: &io::Error) -> bool {
    matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted)
}

/// Writes all of `data` to `w`, a socket with `WRITE_POLL` as its write timeout, or fails once that
/// takes longer than `limit` in all.
pub fn write_all_within(w: &mut impl Write, mut data: &[u8], limit: Duration) -> io::Result<()> {
    let start = Instant::now();
    while !data.is_empty() {
        match w.write(data) {
            Ok(0) => return Err(ErrorKind::WriteZero.into()),
            Ok(n) => data = &data[n..],
            Err(e) if retry(&e) => {}
            Err(e) => return Err(e),
        }
        if !data.is_empty() && start.elapsed() > limit {
            return Err(ErrorKind::TimedOut.into());
        }
    }
    Ok(())
}

struct Out {
    sock: TcpStream,
    write_timeout: Duration,
    tls: Option<ServerConnection>,
    client: Option<IpAddr>,
    /// A write failed or timed out: the page is gone, so later writes fail at once instead of each
    /// waiting out the write timeout again.
    dead: bool,
}

impl Out {
    fn flush_tls(&mut self) -> io::Result<()> {
        let start = Instant::now();
        if let Some(tls) = &mut self.tls {
            while tls.wants_write() {
                match tls.write_tls(&mut self.sock) {
                    Ok(_) => {}
                    Err(e) if retry(&e) => {}
                    Err(e) => return Err(e),
                }
                if tls.wants_write() && start.elapsed() > self.write_timeout {
                    return Err(ErrorKind::TimedOut.into());
                }
            }
        }
        Ok(())
    }
}

/// The writing side; clones share the connection.
#[derive(Clone)]
pub struct Writer(Arc<Mutex<Out>>);

impl Writer {
    pub fn write_all(&self, data: &[u8]) -> io::Result<()> {
        let mut out = self.0.lock().unwrap();
        if out.dead {
            return Err(ErrorKind::BrokenPipe.into());
        }
        let result = match &mut out.tls {
            Some(tls) => tls.writer().write_all(data).and_then(|_| out.flush_tls()),
            None => {
                let limit = out.write_timeout;
                write_all_within(&mut out.sock, data, limit)
            }
        };
        if result.is_err() {
            // Also wakes the reading thread, which then sees the connection end
            out.dead = true;
            let _ = out.sock.shutdown(Shutdown::Both);
        }
        result
    }

    /// The client address: the TCP peer, or the address that a trusted proxy names.
    pub fn client_ip(&self) -> Option<IpAddr> {
        self.0.lock().unwrap().client
    }

    pub fn set_client_ip(&self, ip: IpAddr) {
        self.0.lock().unwrap().client = Some(ip);
    }

    /// The page showed a TLS client certificate, which the TLS setup verified in the handshake.
    pub fn has_client_cert(&self) -> bool {
        self.0.lock().unwrap().tls.as_ref().is_some_and(|tls| tls.peer_certificates().is_some())
    }

    /// Ends the page's side: a TLS close_notify, then a TCP FIN.
    pub fn shutdown(&self) {
        let mut out = self.0.lock().unwrap();
        if out.dead {
            return;
        }
        if let Some(tls) = &mut out.tls {
            tls.send_close_notify();
            let _ = out.flush_tls();
        }
        let _ = out.sock.shutdown(Shutdown::Write);
    }
}

/// The reading side; only one thread reads.
pub struct Reader {
    sock: TcpStream,
    out: Writer,
    /// Fixed at `split`, so a plain read takes no lock.
    tls: bool,
    plain: VecDeque<u8>,
    tls_eof: bool,
}

impl Reader {
    pub fn set_read_timeout(&self, timeout: Duration) -> io::Result<()> {
        self.sock.set_read_timeout(Some(timeout))
    }

    pub fn peer_addr(&self) -> io::Result<SocketAddr> {
        self.sock.peer_addr()
    }

    pub fn set_nodelay(&self) -> io::Result<()> {
        self.sock.set_nodelay(true)
    }

    // Decrypts `raw`, keeps the plaintext, and sends what TLS wants to send back
    fn take_tls(&mut self, raw: &[u8]) -> io::Result<()> {
        let mut out = self.out.0.lock().unwrap();
        let Some(tls) = &mut out.tls else { return Ok(()) };
        let mut rest = raw;
        // After close_notify, read_tls takes no bytes, so the rest is dropped
        while !rest.is_empty() && !self.tls_eof {
            if tls.read_tls(&mut rest)? == 0 {
                break;
            }
            let state = tls.process_new_packets().map_err(|e| io::Error::new(ErrorKind::InvalidData, e))?;
            let mut chunk = vec![0u8; state.plaintext_bytes_to_read()];
            tls.reader().read_exact(&mut chunk)?;
            self.plain.extend(chunk);
            self.tls_eof |= state.peer_has_closed();
        }
        out.flush_tls()
    }
}

impl Read for Reader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if !self.tls {
            return self.sock.read(buf);
        }
        let mut raw = [0u8; 16 * 1024];
        if self.plain.is_empty() && !self.tls_eof {
            let n = self.sock.read(&mut raw)?;
            if n == 0 {
                return Ok(0);
            }
            self.take_tls(&raw[..n])?;
            // Bytes that complete no record: return, so the caller's deadline holds against a trickle
            if self.plain.is_empty() && !self.tls_eof {
                return Err(ErrorKind::WouldBlock.into());
            }
        }
        let n = buf.len().min(self.plain.len());
        for (dst, src) in buf.iter_mut().zip(self.plain.drain(..n)) {
            *dst = src;
        }
        Ok(n)
    }
}

/// The TLS setup for new connections. `reload_on_change` replaces it when its files change, so a
/// renewed certificate needs no restart; open connections keep the setup they started with.
#[derive(Clone)]
pub struct Tls(Arc<RwLock<Arc<ServerConfig>>>);

impl Tls {
    pub fn new(config: Arc<ServerConfig>) -> Self {
        Tls(Arc::new(RwLock::new(config)))
    }

    /// The setup that a connection accepted now uses.
    pub fn current(&self) -> Arc<ServerConfig> {
        self.0.read().unwrap().clone()
    }
}

// The modification times of the files, or None while one cannot be read
fn stamp(files: &[&Path]) -> Option<Vec<SystemTime>> {
    files.iter().map(|f| std::fs::metadata(f).and_then(|m| m.modified()).ok()).collect()
}

/// Checks the certificate, key and client CA files every `every`, and loads them into `tls` when
/// one changed. A setup that does not load, such as a key written after its certificate, is
/// logged; the old one stays, and the next check tries again.
pub fn reload_on_change(tls: Tls, cert: PathBuf, key: PathBuf, client_ca: Option<PathBuf>, every: Duration) {
    thread::spawn(move || {
        let mut files = vec![cert.as_path(), key.as_path()];
        files.extend(client_ca.as_deref());
        let mut loaded = stamp(&files);
        loop {
            thread::sleep(every);
            let now = stamp(&files);
            if now.is_none() || now == loaded {
                continue;
            }
            match tls_config(&cert, &key, client_ca.as_deref()) {
                Ok(config) => {
                    *tls.0.write().unwrap() = config;
                    loaded = now;
                    crate::clients::log(None, &format!("TLS: loaded {} again", cert.display()));
                }
                Err(e) => crate::clients::log(None, &format!("TLS: {e}; the previous certificate stays in use")),
            }
        }
    });
}


/// Splits an accepted socket into its reader and writer, with TLS when `tls` is set.
pub fn split(sock: TcpStream, tls: Option<&Tls>, write_timeout: Duration) -> io::Result<(Reader, Writer)> {
    let tls = tls.map(|t| ServerConnection::new(t.current())).transpose().map_err(io::Error::other)?;
    // A page that stops reading would otherwise block its writers, and its flow's time checks, forever
    sock.set_write_timeout(Some(WRITE_POLL))?;
    let is_tls = tls.is_some();
    let client = sock.peer_addr().ok().map(|a| a.ip());
    let out = Writer(Arc::new(Mutex::new(Out { sock: sock.try_clone()?, write_timeout, tls, client, dead: false })));
    Ok((Reader { sock, out: out.clone(), tls: is_tls, plain: VecDeque::new(), tls_eof: false }, out))
}
